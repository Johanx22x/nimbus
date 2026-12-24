// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! PDF reading: scanned pages taken out as stored, vector pages rendered,
//! and the limits against hostile files. Every PDF is written by the test.

mod common;

use std::time::Instant;

use common::pdf::{PdfOptions, PdfPage, pdf, raw, stream, zlib};
use common::{jpeg, pattern_rgb};
use reader::{
    BookLimits, DecodeError, ImageLimits, PageSource, PdfLimits, PdfSource, ReaderError,
    TargetSize, decode,
};

fn open(bytes: Vec<u8>) -> Result<PdfSource, ReaderError> {
    PdfSource::from_bytes(bytes, BookLimits::default())
}

fn with_pdf(pdf: PdfLimits) -> BookLimits {
    BookLimits {
        pdf,
        ..BookLimits::default()
    }
}

fn jpeg_page(width: u32, height: u32) -> (PdfPage, Vec<u8>) {
    let data = jpeg(width, height);
    (
        PdfPage::Jpeg {
            width,
            height,
            channels: 3,
            data: data.clone(),
        },
        data,
    )
}

fn decoded(bytes: &[u8]) -> reader::DecodedPage {
    decode(bytes, None, &ImageLimits::default()).expect("decodes")
}

#[test]
fn a_scanned_jpeg_page_passes_through_unchanged() {
    let (page, data) = jpeg_page(160, 240);
    let book = open(pdf(&[page], PdfOptions::default())).unwrap();
    assert_eq!(book.len(), 1);
    assert!(book.is_extracted(0).unwrap());
    assert_eq!(book.read_page(0).unwrap(), data);
    // Zoom asks for more, but a scan has no more to give.
    let big = TargetSize {
        max_width: 6400,
        max_height: 9600,
    };
    assert_eq!(book.read_page_at(0, big).unwrap(), data);
}

#[test]
fn flate_samples_come_out_lossless() {
    let rgb = pattern_rgb(64, 96);
    let gray: Vec<u8> = (0..48u16 * 32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let book = open(pdf(
        &[
            PdfPage::Flate {
                width: 64,
                height: 96,
                channels: 3,
                samples: rgb.as_raw().clone(),
            },
            PdfPage::Flate {
                width: 48,
                height: 32,
                channels: 1,
                samples: gray.clone(),
            },
        ],
        PdfOptions::default(),
    ))
    .unwrap();
    assert!(book.is_extracted(0).unwrap() && book.is_extracted(1).unwrap());
    let page = decoded(&book.read_page(0).unwrap());
    assert_eq!((page.width, page.height), (64, 96));
    let back: Vec<u8> = page
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    assert_eq!(&back, rgb.as_raw());
    let page = decoded(&book.read_page(1).unwrap());
    let back: Vec<u8> = page.rgba.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
    assert_eq!(back, gray);
}

#[test]
fn a_vector_page_is_rendered_into_the_page_box() {
    let book = open(pdf(&[PdfPage::Vector], PdfOptions::default())).unwrap();
    assert!(!book.is_extracted(0).unwrap());
    let page = decoded(&book.read_page(0).unwrap());
    // 360 × 540 points fill 1600 × 2400 exactly.
    assert_eq!((page.width, page.height), (1600, 2400));
    let at = |x: u32, y: u32| {
        let i = ((y * page.width + x) * 4) as usize;
        [page.rgba[i], page.rgba[i + 1], page.rgba[i + 2]]
    };
    // The red square sits at the bottom left, the blue band at the top,
    // and the rest is the white page.
    assert_eq!(at(50, 2350), [255, 0, 0]);
    assert_eq!(at(800, 50), [0, 0, 255]);
    assert_eq!(at(800, 1200), [255, 255, 255]);

    let zoomed = decoded(
        &book
            .read_page_at(
                0,
                TargetSize {
                    max_width: 3200,
                    max_height: 4800,
                },
            )
            .unwrap(),
    );
    assert_eq!((zoomed.width, zoomed.height), (3200, 4800));
}

#[test]
fn the_render_pixel_limit_holds_whatever_is_asked() {
    let limits = with_pdf(PdfLimits {
        max_render_pixels: 100_000,
        ..PdfLimits::default()
    });
    let book =
        PdfSource::from_bytes(pdf(&[PdfPage::Vector], PdfOptions::default()), limits).unwrap();
    let huge = TargetSize {
        max_width: u32::MAX,
        max_height: u32::MAX,
    };
    let page = decoded(&book.read_page_at(0, huge).unwrap());
    assert!(u64::from(page.width) * u64::from(page.height) <= 100_000);
}

#[test]
fn pages_keep_the_order_of_the_file_and_open_by_content_or_name() {
    let (first, data) = jpeg_page(40, 60);
    let bytes = pdf(
        &[first, PdfPage::Vector, jpeg_page(30, 50).0],
        PdfOptions::default(),
    );
    let dir = tempfile::tempdir().unwrap();
    // A PDF is found by its header whatever it is called...
    let odd = dir.path().join("fictional-volume.bin");
    std::fs::write(&odd, &bytes).unwrap();
    let book = reader::open(&odd, BookLimits::default()).unwrap();
    let names: Vec<&str> = book.pages().iter().map(|p| &*p.name).collect();
    assert_eq!(names, ["page 1", "page 2", "page 3"]);
    assert_eq!(book.read_page(0).unwrap(), data);
    assert_eq!(decoded(&book.read_page(2).unwrap()).width, 30);
    // ...and by its name when the header is missing, to say why.
    let headless = dir.path().join("Example Manga v01.pdf");
    std::fs::write(&headless, b"not a PDF at all").unwrap();
    assert!(matches!(
        reader::open(&headless, BookLimits::default()),
        Err(ReaderError::MalformedPdf(_))
    ));
}

#[test]
fn an_encrypted_pdf_is_protected() {
    let bytes = pdf(
        &[jpeg_page(20, 30).0],
        PdfOptions {
            encrypted: true,
            ..PdfOptions::default()
        },
    );
    assert!(matches!(open(bytes), Err(ReaderError::Protected)));
}

#[test]
fn a_broken_cross_reference_table_is_repaired_and_garbage_refused() {
    let (page, data) = jpeg_page(20, 30);
    let bytes = pdf(
        &[page],
        PdfOptions {
            broken_xref: true,
            ..PdfOptions::default()
        },
    );
    let book = open(bytes).unwrap();
    assert_eq!(book.read_page(0).unwrap(), data);

    for garbage in [
        b"%PDF-1.7\n".to_vec(),
        b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\n%%EOF".to_vec(),
        b"no header here".to_vec(),
        Vec::new(),
    ] {
        assert!(
            matches!(open(garbage), Err(ReaderError::MalformedPdf(_))),
            "garbage opened"
        );
    }
}

#[test]
fn file_size_and_page_count_are_limited() {
    let pages: Vec<PdfPage> = (0..6).map(|_| PdfPage::Vector).collect();
    let bytes = pdf(&pages, PdfOptions::default());
    let few = with_pdf(PdfLimits {
        max_pages: 5,
        ..PdfLimits::default()
    });
    assert!(matches!(
        PdfSource::from_bytes(bytes.clone(), few),
        Err(ReaderError::TooManyPages { count: 6, limit: 5 })
    ));
    let small = with_pdf(PdfLimits {
        max_file_size: 100,
        ..PdfLimits::default()
    });
    assert!(matches!(
        PdfSource::from_bytes(bytes.clone(), small),
        Err(ReaderError::FileTooLarge { .. })
    ));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fictional.pdf");
    std::fs::write(&path, bytes).unwrap();
    assert!(matches!(
        PdfSource::open(&path, small),
        Err(ReaderError::FileTooLarge { .. })
    ));
}

#[test]
fn a_decompression_bomb_is_refused_before_parsing() {
    let mut content = b"q ".to_vec();
    content.extend(std::iter::repeat_n(b' ', 8 << 20));
    content.extend_from_slice(b" Q");
    let bytes = pdf(
        &[PdfPage::Content {
            content,
            extra: String::new(),
        }],
        PdfOptions::default(),
    );
    let limits = with_pdf(PdfLimits {
        max_stream_size: 1 << 20,
        ..PdfLimits::default()
    });
    let started = Instant::now();
    assert!(matches!(
        PdfSource::from_bytes(bytes.clone(), limits),
        Err(ReaderError::DecompressionBomb { .. })
    ));
    assert!(started.elapsed().as_secs() < 5);
    // Within the default limits the same page is only blank.
    assert!(open(bytes).unwrap().read_page(0).is_ok());
}

#[test]
fn an_image_larger_than_the_limits_fails_its_page_only() {
    // A page that draws a huge image and a square: rendered, not taken out.
    let image = stream(
        "/Type /XObject /Subtype /Image /Width 100000 /Height 100000 \
         /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &zlib(&[0; 16]),
    );
    let content = b"q 100 0 0 100 0 0 cm /Big Do Q 0 0 10 10 re f".to_vec();
    let mut bytes = pdf(
        &[
            PdfPage::Content {
                content,
                extra: "/XObject << /Big 99 0 R >>".to_owned(),
            },
            PdfPage::Vector,
        ],
        PdfOptions {
            broken_xref: true,
            ..PdfOptions::default()
        },
    );
    // The image is object 99, after the end of the file: the library finds
    // it as it repairs the broken cross-reference table.
    let mut object = b"99 0 obj\n".to_vec();
    object.extend_from_slice(&image);
    object.extend_from_slice(b"\nendobj\n");
    bytes.extend_from_slice(&object);
    let book = open(bytes).unwrap();
    let error = book.read_page(0).unwrap_err();
    assert!(
        matches!(
            error,
            ReaderError::Decode {
                index: 0,
                source: DecodeError::TooManyPixels { .. }
            }
        ),
        "{error:?}"
    );
    assert!(book.read_page(1).is_ok());
}

#[test]
fn a_render_past_its_time_limit_fails_the_page() {
    let limits = with_pdf(PdfLimits {
        render_timeout_ms: 0,
        ..PdfLimits::default()
    });
    let book =
        PdfSource::from_bytes(pdf(&[PdfPage::Vector], PdfOptions::default()), limits).unwrap();
    assert!(matches!(
        book.read_page(0),
        Err(ReaderError::RenderTimeout { index: 0, .. })
    ));
}

#[test]
fn the_first_page_is_the_cover() {
    let (page, data) = jpeg_page(90, 135);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Example Manga v02.pdf");
    std::fs::write(&path, pdf(&[page, PdfPage::Vector], PdfOptions::default())).unwrap();
    let book = reader::open(&path, BookLimits::default()).unwrap();
    assert_eq!(book.read_page(0).unwrap(), data);
}

/// Open and first page of a 200-page volume of 1600 × 2400 JPEG scans.
/// Run with `cargo test --release -p reader --test pdf -- --ignored`.
#[test]
#[ignore = "a measurement, run in release by hand"]
fn measure_a_scanned_volume() {
    let scan = jpeg(1600, 2400);
    let pages: Vec<PdfPage> = (0..200)
        .map(|_| PdfPage::Jpeg {
            width: 1600,
            height: 2400,
            channels: 3,
            data: scan.clone(),
        })
        .collect();
    let bytes = pdf(&pages, PdfOptions::default());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Example Manga v03.pdf");
    std::fs::write(&path, &bytes).unwrap();

    let started = Instant::now();
    let book = reader::open(&path, BookLimits::default()).unwrap();
    let opened = started.elapsed();
    let first = book.read_page(0).unwrap();
    let read = started.elapsed();
    let page = decoded(&first);
    let shown = started.elapsed();
    let last = Instant::now();
    let _ = book.read_page(199).unwrap();
    let later = last.elapsed();

    let vector = PdfSource::from_bytes(
        pdf(&[PdfPage::Vector], PdfOptions::default()),
        BookLimits::default(),
    )
    .unwrap();
    let render = Instant::now();
    let _ = vector.read_page(0).unwrap();
    let rendered = render.elapsed();
    println!(
        "file {} MB, {} pages: open {opened:?}, first page bytes {read:?}, \
         decoded {}x{} at {shown:?}; page 200 bytes {later:?}; \
         a vector page rendered to 1600x2400 and encoded {rendered:?}",
        bytes.len() / 1_000_000,
        book.len(),
        page.width,
        page.height,
    );
}

#[test]
fn a_long_chain_of_references_does_not_overflow_the_render_stack() {
    // A vector page whose resources lead through 9,990 dictionaries, one
    // inside the next: checking them must not recurse once per object,
    // or the render thread's stack overflows and the process aborts.
    let links = 9_990;
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 54] \
          /Resources << /ExtGState 5 0 R >> /Contents 4 0 R >>"
            .to_vec(),
        stream("", b"0 0 10 10 re f"),
    ];
    for i in 0..links {
        objects.push(format!("<< /Next {} 0 R >>", 6 + i).into_bytes());
    }
    objects.push(b"<< >>".to_vec());
    let book = open(raw(&objects)).unwrap();
    assert!(book.read_page(0).is_ok());
    // Past the object limit the page fails, still without overflowing.
    let limits = with_pdf(PdfLimits {
        max_page_objects: 100,
        ..PdfLimits::default()
    });
    let book = PdfSource::from_bytes(raw(&objects), limits).unwrap();
    assert!(matches!(
        book.read_page(0),
        Err(ReaderError::MalformedPdf(_))
    ));
}

#[test]
fn a_page_with_more_operators_than_a_scan_is_rendered() {
    // Looking for the one image goes through the content once, keeping a
    // transform per `q`: 256 MiB of `q` would keep gigabytes. A scan's
    // page has a handful of operators; one with many is rendered.
    let page = |nesting: usize| {
        let mut content = "q ".repeat(nesting);
        content.push_str("36 0 0 54 0 0 cm /Im0 Do ");
        content.push_str(&"Q ".repeat(nesting));
        raw(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 54] \
              /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
            stream("", content.as_bytes()),
            stream(
                "/Type /XObject /Subtype /Image /Width 2 /Height 3 \
                 /ColorSpace /DeviceGray /BitsPerComponent 8",
                &[0, 50, 100, 150, 200, 250],
            ),
        ])
    };
    assert!(open(page(1)).unwrap().is_extracted(0).unwrap());
    let nested = open(page(1_000)).unwrap();
    assert!(!nested.is_extracted(0).unwrap());
    assert!(nested.read_page(0).is_ok());
}

/// A one-page PDF, the page 36 × 54 points, drawing `content` with
/// `resources`; `more` are objects 5, 6, … after the content stream.
fn one_page(content: &str, resources: &str, more: &[Vec<u8>]) -> Vec<u8> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 54] \
             /Resources << {resources} >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
    ];
    objects.extend_from_slice(more);
    raw(&objects)
}

/// A 2 × 3 gray image stream with `extra` in its dictionary.
fn gray_image(extra: &str) -> Vec<u8> {
    stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width 2 /Height 3 \
             /ColorSpace /DeviceGray /BitsPerComponent 8 {extra}"
        ),
        &[0, 50, 100, 150, 200, 250],
    )
}

fn extracted(content: &str, image: Vec<u8>) -> bool {
    let book = open(one_page(content, "/XObject << /Im0 5 0 R >>", &[image])).unwrap();
    let taken = book.is_extracted(0).unwrap();
    assert!(book.read_page(0).is_ok(), "{content}");
    taken
}

#[test]
fn only_an_upright_image_covering_the_page_is_taken_out() {
    let plain = || gray_image("");
    assert!(extracted("36 0 0 54 0 0 cm /Im0 Do", plain()));
    // Transforms compose: scaled twice, or moved then scaled.
    assert!(extracted(
        "2 0 0 2 0 0 cm 18 0 0 27 0 0 cm /Im0 Do",
        plain()
    ));
    // Within the tolerance of each edge, and past it.
    assert!(extracted(
        "1 0 0 1 1 1 cm 34 0 0 52 0 0 cm /Im0 Do",
        plain()
    ));
    assert!(!extracted(
        "1 0 0 1 2 2 cm 32 0 0 50 0 0 cm /Im0 Do",
        plain()
    ));
    // Short of an edge, past it, or turned.
    assert!(!extracted("18 0 0 54 0 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 0 0 27 0 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 0 0 54 18 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 0 0 54 0 27 cm /Im0 Do", plain()));
    assert!(!extracted("0 54 -36 0 36 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 1 0 54 0 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 0 1 54 0 0 cm /Im0 Do", plain()));
    assert!(!extracted("-36 0 0 54 36 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 0 0 -54 0 54 cm /Im0 Do", plain()));
    // A clip to the whole page changes nothing; a smaller one does.
    assert!(extracted(
        "0 0 36 54 re W n 36 0 0 54 0 0 cm /Im0 Do",
        plain()
    ));
    assert!(!extracted(
        "0 0 18 54 re W n 36 0 0 54 0 0 cm /Im0 Do",
        plain()
    ));
    // Anything else drawn, or the image twice: rendered.
    assert!(!extracted("0 0 1 1 re f 36 0 0 54 0 0 cm /Im0 Do", plain()));
    assert!(!extracted("36 0 0 54 0 0 cm /Im0 Do /Im0 Do", plain()));
    // State that does not paint is allowed.
    assert!(extracted(
        "1 w 0 g /DeviceGray cs 36 0 0 54 0 0 cm /Im0 Do",
        plain()
    ));
    // Masks and decode arrays change what shows: rendered.
    let full = "36 0 0 54 0 0 cm /Im0 Do";
    for extra in [
        "/Decode [1 0]",
        "/SMaskInData 1",
        "/Mask [0 10]",
        "/SMask 5 0 R",
    ] {
        assert!(!extracted(full, gray_image(extra)), "{extra}");
    }
    assert!(extracted(full, gray_image("/SMaskInData 0")));
    let mask = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 3 /ImageMask true",
        &[0, 0, 0],
    );
    assert!(!extracted(full, mask));
}

#[test]
fn one_bit_and_profiled_gray_scans_are_taken_out() {
    let full = "36 0 0 54 0 0 cm /Im0 Do";
    // Three rows of two pixels, each row padded to a byte; 0 is black.
    let bilevel = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 3 \
         /ColorSpace /DeviceGray /BitsPerComponent 1",
        &[0b1000_0000, 0b0100_0000, 0b1100_0000],
    );
    let book = open(one_page(full, "/XObject << /Im0 5 0 R >>", &[bilevel])).unwrap();
    assert!(book.is_extracted(0).unwrap());
    let page = decoded(&book.read_page(0).unwrap());
    let gray: Vec<u8> = page.rgba.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
    assert_eq!(gray, [255, 0, 0, 255, 255, 255]);
    // An ICC profile with one or three components is read as gray or RGB.
    let profiled = |n: u8| {
        let image = stream(
            "/Type /XObject /Subtype /Image /Width 2 /Height 3 \
             /ColorSpace [/ICCBased 6 0 R] /BitsPerComponent 8",
            &[0; 18],
        );
        let profile = stream(&format!("/N {n}"), b"profile");
        open(one_page(
            full,
            "/XObject << /Im0 5 0 R >>",
            &[image, profile],
        ))
        .unwrap()
        .is_extracted(0)
        .unwrap()
    };
    assert!(profiled(1) && profiled(3));
    assert!(!profiled(4));
    let other = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 3 \
         /ColorSpace [/CalGray << >>] /BitsPerComponent 8",
        &[0; 6],
    );
    assert!(!extracted(full, other));
}

/// What reading the page fails with when `content` and `resources`
/// reach a huge image, given in `more` (objects 5, …).
fn huge(content: &str, resources: &str, more: &[Vec<u8>]) -> Result<Vec<u8>, ReaderError> {
    open(one_page(content, resources, more))
        .unwrap()
        .read_page(0)
}

fn too_many_pixels(result: &Result<Vec<u8>, ReaderError>) -> bool {
    matches!(
        result,
        Err(ReaderError::Decode {
            source: DecodeError::TooManyPixels { .. },
            ..
        })
    )
}

#[test]
fn every_way_a_page_reaches_an_image_is_checked() {
    let big = stream(
        "/Type /XObject /Subtype /Image /Width 20000 /Height 20000 \
         /ColorSpace /DeviceGray /BitsPerComponent 8",
        &[0; 4],
    );
    let inline = "BI /W 20000 /H 20000 /BPC 8 /CS /G ID \x00 EI";
    // Through an array in the resources.
    assert!(too_many_pixels(&huge(
        "0 0 1 1 re f",
        "/ExtGState << /A [5 0 R] >>",
        &[big]
    )));
    // An inline image in the page, a form, a tiling pattern, a glyph.
    assert!(too_many_pixels(&huge(inline, "", &[])));
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 1 1]",
        inline.as_bytes(),
    );
    assert!(too_many_pixels(&huge(
        "/Fm0 Do",
        "/XObject << /Fm0 5 0 R >>",
        &[form]
    )));
    let pattern = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1",
        inline.as_bytes(),
    );
    assert!(too_many_pixels(&huge(
        "0 0 1 1 re f",
        "/Pattern << /P0 5 0 R >>",
        &[pattern]
    )));
    let font = b"<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] \
        /FontMatrix [1 0 0 1 0 0] /CharProcs << /a 6 0 R >> \
        /Encoding << /Differences [97 /a] >> /FirstChar 97 /LastChar 97 /Widths [1] >>"
        .to_vec();
    let glyph = stream("", inline.as_bytes());
    assert!(too_many_pixels(&huge(
        "0 0 1 1 re f",
        "/Font << /F0 5 0 R >>",
        &[font, glyph]
    )));
    // A stream that draws nothing is not read for inline images.
    let data = stream("", inline.as_bytes());
    assert!(huge("0 0 1 1 re f", "/ExtGState << /A 5 0 R >>", &[data]).is_ok());
}

#[test]
fn an_inline_image_is_held_to_the_stream_cap() {
    let mut content = b"BI /W 1 /H 1 /BPC 8 /CS /G /F /Fl ID ".to_vec();
    content.extend_from_slice(&zlib(&vec![0; 2 << 20]));
    content.extend_from_slice(b" EI");
    let bytes = raw(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 54] /Contents 4 0 R >>".to_vec(),
        stream("", &content),
    ]);
    let limits = |cap| {
        with_pdf(PdfLimits {
            max_stream_size: cap,
            ..PdfLimits::default()
        })
    };
    let book = PdfSource::from_bytes(bytes.clone(), limits(1 << 20)).unwrap();
    assert!(matches!(
        book.read_page(0),
        Err(ReaderError::DecompressionBomb { .. })
    ));
    let book = PdfSource::from_bytes(bytes, limits(4 << 20)).unwrap();
    assert!(book.read_page(0).is_ok());
}

/// A page tree `depth` levels deep where every level is one array of
/// `width` direct dictionaries, all of them pointing at the next level's
/// array: `width ^ depth` leaves from a file of a few kilobytes. The
/// leaves are `leaf`.
fn shared_kids(width: usize, depth: usize, leaf: &str) -> Vec<u8> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids 3 0 R /Count 1 >>".to_vec(),
    ];
    for level in 0..depth {
        let item = if level + 1 == depth {
            leaf.to_owned()
        } else {
            format!("<< /Type /Pages /Kids {} 0 R >>", objects.len() + 2)
        };
        objects.push(format!("[{}]", vec![item; width].join(" ")).into_bytes());
    }
    raw(&objects)
}

#[test]
fn page_tree_nodes_sharing_one_array_are_refused_before_they_multiply() {
    // The shape works: three levels of two are eight pages.
    let page = "<< /Type /Page /MediaBox [0 0 1 1] >>";
    assert_eq!(open(shared_kids(2, 3, page)).unwrap().len(), 8);
    assert!(matches!(
        open(shared_kids(2, 3, "0")),
        Err(ReaderError::NoPages)
    ));

    // Ten levels of ten: ten billion pages upstream would try to list.
    let bytes = shared_kids(10, 10, page);
    assert!(bytes.len() < 4_096, "{} bytes", bytes.len());
    let started = Instant::now();
    assert!(matches!(
        open(bytes),
        Err(ReaderError::TooManyPages {
            count: 5_001,
            limit: 5_000
        })
    ));
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());

    // Leaves that are not pages: the node and kid limits stop the walk.
    let bytes = shared_kids(10, 10, "0");
    let started = Instant::now();
    assert!(matches!(open(bytes), Err(ReaderError::MalformedPdf(_))));
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}

/// A PDF whose page tree's kids are object 4, stored in an object stream
/// (object 3) as an array of `kid` `times` over; the cross-reference is a
/// stream (object 5). Written in place, so a large array is in memory once.
fn kids_in_an_object_stream(kid: &[u8], times: usize) -> Vec<u8> {
    use std::io::Write as _;

    let header = b"4 0 ";
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (id, body) in [
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids 4 0 R /Count 1 >>".to_vec()),
    ] {
        offsets.push(out.len());
        let _ = writeln!(out, "{id} 0 obj");
        out.extend_from_slice(&body);
        out.extend_from_slice(b"\nendobj\n");
    }
    offsets.push(out.len());
    let _ = write!(
        out,
        "3 0 obj\n<< /Type /ObjStm /N 1 /First {} /Length {} >>\nstream\n",
        header.len(),
        header.len() + 2 + kid.len() * times
    );
    out.reserve(kid.len() * times + 1024);
    out.extend_from_slice(header);
    out.push(b'[');
    for _ in 0..times {
        out.extend_from_slice(kid);
    }
    out.push(b']');
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let xref = out.len();
    // Type, field 2 (4 bytes), field 3 (2 bytes), for objects 0 to 5.
    let mut entries = vec![0, 0, 0, 0, 0, 0xff, 0xff];
    for &offset in &offsets {
        entries.push(1);
        entries.extend_from_slice(&u32::try_from(offset).unwrap().to_be_bytes());
        entries.extend_from_slice(&[0, 0]);
    }
    entries.extend_from_slice(&[2, 0, 0, 0, 3, 0, 0]);
    entries.push(1);
    entries.extend_from_slice(&u32::try_from(xref).unwrap().to_be_bytes());
    entries.extend_from_slice(&[0, 0]);
    let _ = write!(
        out,
        "5 0 obj\n<< /Type /XRef /Size 6 /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
        entries.len()
    );
    out.extend_from_slice(&entries);
    let _ = write!(out, "\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n");
    out
}

#[test]
fn an_object_stream_of_empty_dictionaries_is_refused_at_the_page_limit() {
    // The shape works: two empty dictionaries are two pages.
    let book = open(kids_in_an_object_stream(b"<<>> ", 2)).unwrap();
    assert_eq!(book.len(), 2);

    // 256 MiB of `<<>>`, 64M pages upstream would list, held as stored so
    // the test spends no time compressing it.
    let bytes = kids_in_an_object_stream(b"<<>>", (256 << 20) / 4 - 16);
    let started = Instant::now();
    assert!(matches!(
        open(bytes),
        Err(ReaderError::TooManyPages {
            count: 5_001,
            limit: 5_000
        })
    ));
    assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
}

#[test]
fn pages_found_without_a_page_tree_are_limited_too() {
    // No page tree: the library looks through every object for pages.
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 99 0 R >>".to_vec(),
        stream("", b""),
    ];
    for _ in 0..6 {
        objects.push(b"<< /Type /Page /MediaBox [0 0 1 1] /Contents 2 0 R >>".to_vec());
    }
    assert_eq!(open(raw(&objects)).unwrap().len(), 6);
    let few = with_pdf(PdfLimits {
        max_pages: 5,
        ..PdfLimits::default()
    });
    assert!(matches!(
        PdfSource::from_bytes(raw(&objects), few),
        Err(ReaderError::TooManyPages { count: 6, limit: 5 })
    ));
}

#[test]
fn a_normal_two_hundred_page_volume_still_opens() {
    let pages: Vec<PdfPage> = (0..200).map(|_| PdfPage::Vector).collect();
    let book = open(pdf(&pages, PdfOptions::default())).unwrap();
    assert_eq!(book.len(), 200);
    assert!(book.read_page(199).is_ok());
}

#[test]
fn a_page_says_it_renders_once_it_was_rendered() {
    let (scan, _) = jpeg_page(160, 240);
    let book = open(pdf(&[scan, PdfPage::Vector], PdfOptions::default())).unwrap();
    // Nothing is known before a read, and nothing is read to know.
    assert!(!book.renders_page(0));
    assert!(!book.renders_page(1));
    book.read_page(0).unwrap();
    book.read_page(1).unwrap();
    assert!(!book.renders_page(0), "a scan is taken out as stored");
    assert!(book.renders_page(1), "a vector page is drawn");
    assert!(!book.renders_page(2), "past the end");
}
