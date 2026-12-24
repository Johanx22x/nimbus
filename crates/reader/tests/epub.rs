// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! EPUB books: image-based, fixed layout, and the reflowable-text policy.

mod common;

use std::fmt::Write as _;
use std::io::Cursor;

use common::{EpubStyle, deflated, epub, png, stored, zip};
use reader::{BookLimits, Direction, EpubSource, PageSource, ReaderError};

fn open(bytes: Vec<u8>) -> Result<EpubSource, ReaderError> {
    EpubSource::from_reader(Box::new(Cursor::new(bytes)), BookLimits::default())
}

fn three_pages() -> Vec<Vec<u8>> {
    vec![png(1, 1), png(2, 2), png(3, 3)]
}

fn check_pages(source: &EpubSource) {
    let names: Vec<_> = source.pages().iter().map(|p| &*p.name).collect();
    assert_eq!(
        names,
        [
            "OEBPS/images/page 001.png",
            "OEBPS/images/page 002.png",
            "OEBPS/images/page 003.png"
        ]
    );
    for (i, image) in three_pages().iter().enumerate() {
        assert_eq!(&source.read_page(i).unwrap(), image);
    }
}

#[test]
fn fixed_layout_xhtml_pages() {
    let source = open(epub(EpubStyle::FixedXhtml, &three_pages(), true)).unwrap();
    check_pages(&source);
    assert_eq!(source.direction(), Some(Direction::RightToLeft));
}

#[test]
fn fixed_layout_svg_pages() {
    let source = open(epub(EpubStyle::FixedSvg, &three_pages(), false)).unwrap();
    check_pages(&source);
    assert_eq!(source.direction(), None);
}

#[test]
fn reflowable_image_only_pages() {
    check_pages(&open(epub(EpubStyle::ReflowableImages, &three_pages(), false)).unwrap());
}

#[test]
fn images_directly_in_the_spine() {
    check_pages(&open(epub(EpubStyle::ImageSpine, &three_pages(), false)).unwrap());
}

#[test]
fn reflowable_text_is_refused() {
    assert!(matches!(
        open(epub(EpubStyle::ReflowableText, &three_pages(), false)),
        Err(ReaderError::ReflowableEpub)
    ));
}

#[test]
fn an_epub_without_a_package_is_unsupported() {
    let bytes = zip(&[
        stored("mimetype", b"application/epub+zip".to_vec()),
        stored("p1.png", png(1, 1)),
    ]);
    assert!(matches!(open(bytes), Err(ReaderError::UnsupportedEpub(_))));
}

#[test]
fn a_huge_package_document_is_refused() {
    // 5 MiB of spaces: under the entry limit, over the document limit. The
    // ratio check is lifted so the document limit is the one that fires.
    let bytes = zip(&[
        stored("mimetype", b"application/epub+zip".to_vec()),
        deflated("OEBPS/extra.opf", vec![b' '; 5 << 20]),
    ]);
    let limits = BookLimits {
        max_compression_ratio: u64::MAX,
        ..BookLimits::default()
    };
    let err =
        EpubSource::from_reader(Box::new(Cursor::new(bytes)), limits).expect_err("huge OPF read");
    assert!(
        matches!(err, ReaderError::EntryTooLarge { limit, .. } if limit == 4 << 20),
        "{err:?}"
    );
}

#[test]
fn package_files_share_one_budget() {
    let bytes = zip(&[
        stored("mimetype", b"application/epub+zip".to_vec()),
        stored("a.opf", vec![b' '; 3 << 20]),
        stored("b.opf", vec![b' '; 3 << 20]),
        stored("c.opf", vec![b' '; 3 << 20]),
    ]);
    let err = open(bytes).expect_err("9 MiB of package read");
    assert!(
        matches!(err, ReaderError::TotalSizeTooLarge { limit, .. } if limit == 8 << 20),
        "{err:?}"
    );
}

#[test]
fn image_references_outside_the_archive_are_skipped() {
    let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>T</dc:title>
<meta property="rendition:layout">pre-paginated</meta></metadata>
<manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
<item id="b" href="b.xhtml" media-type="application/xhtml+xml"/></manifest>
<spine><itemref idref="a"/><itemref idref="b"/></spine></package>"#;
    let bytes = zip(&[
        stored("mimetype", b"application/epub+zip".to_vec()),
        stored(
            "META-INF/container.xml",
            br#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
        ),
        stored("content.opf", opf.as_bytes().to_vec()),
        stored("a.xhtml", br#"<html><body><img src="../../etc/x.png"/></body></html>"#.to_vec()),
        stored("b.xhtml", br#"<html><body><img src="ok.png"/></body></html>"#.to_vec()),
        stored("ok.png", png(1, 1)),
    ]);
    let source = open(bytes).unwrap();
    assert_eq!(source.len(), 1);
    assert_eq!(&*source.pages()[0].name, "ok.png");
}

/// An EPUB 3 with the given manifest items, spine idrefs and files.
fn custom_epub(layout: &str, manifest: &str, spine: &str, files: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    let opf = format!(
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>T</dc:title>{layout}</metadata>
<manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
    );
    let mut items = vec![
        stored("mimetype", b"application/epub+zip".to_vec()),
        stored(
            "META-INF/container.xml",
            br#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
        ),
        deflated("content.opf", opf.into_bytes()),
    ];
    for (name, data) in files {
        items.push(deflated(name, data));
    }
    zip(&items)
}

const FIXED: &str = r#"<meta property="rendition:layout">pre-paginated</meta>"#;

#[test]
fn a_repeated_spine_item_repeats_the_page() {
    let manifest = r#"<item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
<item id="i" href="i.png" media-type="image/png"/>"#;
    let spine = r#"<itemref idref="a"/><itemref idref="i"/>"#.repeat(500);
    let bytes = custom_epub(
        FIXED,
        manifest,
        &spine,
        vec![
            (
                "a.xhtml",
                br#"<html><body><img src="i.png"/></body></html>"#.to_vec(),
            ),
            ("i.png", png(1, 1)),
        ],
    );
    let source = open(bytes).unwrap();
    assert_eq!(source.len(), 1000);
    assert!(source.pages().iter().all(|p| &*p.name == "i.png"));
}

#[test]
fn repeated_blank_pages_keep_spreads_aligned() {
    let manifest = r#"<item id="b" href="blank.png" media-type="image/png"/>
<item id="p1" href="p1.png" media-type="image/png"/>
<item id="p2" href="p2.png" media-type="image/png"/>"#;
    let spine =
        r#"<itemref idref="b"/><itemref idref="p1"/><itemref idref="b"/><itemref idref="p2"/>"#;
    let bytes = custom_epub(
        FIXED,
        manifest,
        spine,
        vec![
            ("blank.png", png(1, 1)),
            ("p1.png", png(2, 2)),
            ("p2.png", png(3, 3)),
        ],
    );
    let source = open(bytes).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| &*p.name).collect();
    assert_eq!(names, ["blank.png", "p1.png", "blank.png", "p2.png"]);
    assert_eq!(source.read_page(2).unwrap(), png(1, 1));
    assert_eq!(source.read_page(3).unwrap(), png(3, 3));
}

#[test]
fn a_spine_longer_than_the_entry_limit_is_refused() {
    let manifest = r#"<item id="i" href="i.png" media-type="image/png"/>"#;
    let spine = r#"<itemref idref="i"/>"#.repeat(10_001);
    let bytes = custom_epub(FIXED, manifest, &spine, vec![("i.png", png(1, 1))]);
    let err = open(bytes).expect_err("long spine opened");
    assert!(
        matches!(
            err,
            ReaderError::TooManyEntries {
                count: 10_001,
                limit: 10_000
            }
        ),
        "{err:?}"
    );
}

#[test]
fn a_document_repeated_in_the_spine_is_read_once() {
    // 40 itemrefs of one 900 KiB page: reading it each time would pass the
    // 16 MiB markup budget that these limits give.
    let limits = BookLimits {
        max_document_size: 1 << 20,
        max_compression_ratio: u64::MAX,
        ..BookLimits::default()
    };
    let padding = format!("<!--{}-->", " ".repeat(900 << 10));
    let page = format!(r#"<html><body>{padding}<img src="i.png"/></body></html>"#);
    let manifest = r#"<item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>"#;
    let spine = r#"<itemref idref="a"/>"#.repeat(40);
    let bytes = custom_epub(
        FIXED,
        manifest,
        &spine,
        vec![("a.xhtml", page.into_bytes()), ("i.png", png(1, 1))],
    );
    let source = EpubSource::from_reader(Box::new(Cursor::new(bytes)), limits).unwrap();
    assert_eq!(source.len(), 40);
}

#[test]
fn page_markup_has_a_budget() {
    let limits = BookLimits {
        max_document_size: 1 << 20,
        max_compression_ratio: u64::MAX,
        ..BookLimits::default()
    };
    let padding = format!("<!--{}-->", " ".repeat(900 << 10));
    let names: Vec<String> = (0..20).map(|i| format!("p{i}.xhtml")).collect();
    let mut manifest = String::new();
    let mut spine = String::new();
    for (i, n) in names.iter().enumerate() {
        let _ = write!(
            manifest,
            r#"<item id="p{i}" href="{n}" media-type="application/xhtml+xml"/>"#
        );
        let _ = write!(spine, r#"<itemref idref="p{i}"/>"#);
    }
    let page = format!(r#"<html><body>{padding}<img src="i.png"/></body></html>"#);
    let mut files: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|n| (n.as_str(), page.clone().into_bytes()))
        .collect();
    files.push(("i.png", png(1, 1)));
    let bytes = custom_epub(FIXED, &manifest, &spine, files);
    let err = EpubSource::from_reader(Box::new(Cursor::new(bytes)), limits)
        .expect_err("markup budget passed");
    assert!(
        matches!(err, ReaderError::TotalSizeTooLarge { limit, .. } if limit == 16 << 20),
        "{err:?}"
    );
}

#[test]
fn standalone_svg_pages_are_read_as_markup() {
    let manifest = r#"<item id="s1" href="p1.svg" media-type="image/svg+xml"/>
<item id="s2" href="p2.svg" media-type="image/svg+xml"/>"#;
    let svg = |image: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><image width="1" height="1" xlink:href="{image}"/></svg>"#
        )
        .into_bytes()
    };
    let bytes = custom_epub(
        FIXED,
        manifest,
        r#"<itemref idref="s1"/><itemref idref="s2"/>"#,
        vec![
            ("p1.svg", svg("img/1.png")),
            ("p2.svg", svg("img/2.png")),
            ("img/1.png", png(1, 1)),
            ("img/2.png", png(2, 2)),
        ],
    );
    let source = open(bytes).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| &*p.name).collect();
    assert_eq!(names, ["img/1.png", "img/2.png"]);
}

mod fuzz {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Flipping bytes of a valid EPUB never panics.
        #[test]
        fn mutated_epubs_never_panic(
            flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16)
        ) {
            let mut bytes = epub(EpubStyle::FixedXhtml, &[png(1, 1), png(2, 1)], true);
            for (index, value) in flips {
                let at = index.index(bytes.len());
                bytes[at] = value;
            }
            if let Ok(source) = open(bytes) {
                for i in 0..source.len() {
                    let _ = source.read_page(i);
                }
            }
        }
    }
}
