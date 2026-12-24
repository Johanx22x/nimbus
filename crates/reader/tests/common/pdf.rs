// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A tiny PDF writer for tests: pages of one scanned image, vector pages,
//! and the broken and hostile variants the reader must refuse. Every PDF
//! is made at test time; none is read from disk.

use std::fmt::Write as _;
use std::io::Write as _;

/// One page of a test PDF.
pub enum PdfPage {
    /// A JPEG covering the page, 300 dpi.
    Jpeg {
        width: u32,
        height: u32,
        channels: u8,
        data: Vec<u8>,
    },
    /// Flate-compressed samples covering the page, 8 bits per channel.
    Flate {
        width: u32,
        height: u32,
        channels: u8,
        samples: Vec<u8>,
    },
    /// Shapes only, on a 360 × 540 point page: a red square at the
    /// bottom left and a blue band across the top.
    Vector,
    /// A vector page whose content stream is `content`, as given.
    Content { content: Vec<u8>, extra: String },
}

/// How to write the file.
#[derive(Default, Clone, Copy)]
pub struct PdfOptions {
    /// Add an encryption dictionary to the trailer.
    pub encrypted: bool,
    /// Write every cross-reference offset wrong.
    pub broken_xref: bool,
}

/// Writes a PDF with `pages`, in order.
// One fixture, read top to bottom like the file it writes.
#[allow(clippy::too_many_lines)]
pub fn pdf(pages: &[PdfPage], options: PdfOptions) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1: catalog, 2: page tree; pages follow.
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(Vec::new());
    let mut kids = Vec::new();
    for page in pages {
        let page_id = objects.len() + 1;
        kids.push(page_id);
        objects.push(Vec::new());
        let (media, content, resources) = match page {
            PdfPage::Jpeg {
                width,
                height,
                channels,
                data,
            } => {
                let image = objects.len() + 1;
                objects.push(stream(
                    &format!(
                        "/Type /XObject /Subtype /Image /Width {width} /Height {height} \
                         /ColorSpace /{} /BitsPerComponent 8 /Filter /DCTDecode",
                        space(*channels)
                    ),
                    data,
                ));
                let (w, h) = points(*width, *height);
                (
                    (w, h),
                    format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q").into_bytes(),
                    format!("<< /XObject << /Im0 {image} 0 R >> >>"),
                )
            }
            PdfPage::Flate {
                width,
                height,
                channels,
                samples,
            } => {
                let image = objects.len() + 1;
                objects.push(stream(
                    &format!(
                        "/Type /XObject /Subtype /Image /Width {width} /Height {height} \
                         /ColorSpace /{} /BitsPerComponent 8 /Filter /FlateDecode",
                        space(*channels)
                    ),
                    &zlib(samples),
                ));
                let (w, h) = points(*width, *height);
                (
                    (w, h),
                    format!("q\n{w} 0 0 {h} 0 0 cm\n/Im0 Do\nQ\n").into_bytes(),
                    format!("<< /XObject << /Im0 {image} 0 R >> >>"),
                )
            }
            PdfPage::Vector => (
                (360.0, 540.0),
                b"1 0 0 rg 0 0 100 100 re f 0 0 1 rg 0 480 360 60 re f".to_vec(),
                "<< >>".to_owned(),
            ),
            PdfPage::Content { content, extra } => {
                ((360.0, 540.0), content.clone(), format!("<< {extra} >>"))
            }
        };
        let content_id = objects.len() + 1;
        objects.push(stream("/Filter /FlateDecode", &zlib(&content)));
        objects[page_id - 1] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources {resources} \
             /Contents {content_id} 0 R >>",
            media.0, media.1
        )
        .into_bytes();
    }
    let kids_list: String = kids.iter().fold(String::new(), |mut s, k| {
        let _ = write!(s, "{k} 0 R ");
        s
    });
    objects[1] = format!(
        "<< /Type /Pages /Kids [{kids_list}] /Count {} >>",
        kids.len()
    )
    .into_bytes();
    let encrypt = options.encrypted.then(|| {
        objects.push(
            format!(
                "<< /Filter /Standard /V 1 /R 2 /Length 40 /P -4 /O <{}> /U <{}> >>",
                "28bf4e5e4e758a4164004e56fffa0108", "28bf4e5e4e758a4164004e56fffa0108"
            )
            .into_bytes(),
        );
        objects.len()
    });

    let mut out = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = writeln!(out, "{} 0 obj", i + 1);
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let _ = writeln!(out, "xref\n0 {}\n0000000000 65535 f ", objects.len() + 1);
    for offset in offsets {
        let offset = if options.broken_xref {
            offset + 7
        } else {
            offset
        };
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let mut trailer = format!("/Size {} /Root 1 0 R", objects.len() + 1);
    if let Some(id) = encrypt {
        let _ = write!(
            trailer,
            " /Encrypt {id} 0 R /ID [<0123456789abcdef0123456789abcdef> \
             <0123456789abcdef0123456789abcdef>]"
        );
    }
    let _ = writeln!(out, "trailer\n<< {trailer} >>\nstartxref\n{xref}\n%%EOF");
    out
}

/// A stream object's body: its dictionary and data.
pub fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

pub fn zlib(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).expect("compress");
    encoder.finish().expect("compress")
}

fn space(channels: u8) -> &'static str {
    if channels == 1 {
        "DeviceGray"
    } else {
        "DeviceRGB"
    }
}

/// A page's size in points for an image scanned at 300 dpi.
fn points(width: u32, height: u32) -> (f64, f64) {
    (
        f64::from(width) * 72.0 / 300.0,
        f64::from(height) * 72.0 / 300.0,
    )
}

/// Writes `objects` as objects 1, 2, … with a cross-reference table, and
/// object 1 as the catalog.
pub fn raw(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = writeln!(out, "{} 0 obj", i + 1);
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let _ = writeln!(out, "xref\n0 {}\n0000000000 65535 f ", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = writeln!(
        out,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF",
        objects.len() + 1
    );
    out
}
