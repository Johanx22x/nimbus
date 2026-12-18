// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! EPUB books: image-based, fixed layout, and the reflowable-text policy.

mod common;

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
    let names: Vec<_> = source.pages().iter().map(|p| p.name.as_str()).collect();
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
    assert_eq!(source.pages()[0].name, "ok.png");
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
