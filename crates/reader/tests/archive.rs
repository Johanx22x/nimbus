// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! CBZ reading, and the archive limits against hostile files.

mod common;

use std::io::Cursor;
use std::time::Instant;

use common::{central_headers, deflated, local_headers, patch, png, stored, zeros_zip, zip};
use reader::{ArchiveSource, BookLimits, PageSource, ReaderError};

fn open(bytes: Vec<u8>) -> Result<ArchiveSource, ReaderError> {
    open_with(bytes, BookLimits::default())
}

fn open_with(bytes: Vec<u8>, limits: BookLimits) -> Result<ArchiveSource, ReaderError> {
    ArchiveSource::from_reader(Box::new(Cursor::new(bytes)), limits)
}

#[test]
fn pages_come_in_natural_order() {
    let archive = zip(&[
        stored("page10.png", png(1, 1)),
        deflated("page2.png", png(2, 2)),
        stored("page1.png", png(3, 3)),
        stored("Page3.PNG", png(4, 4)),
    ]);
    let source = open(archive).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["page1.png", "page2.png", "Page3.PNG", "page10.png"]);
    assert_eq!(source.read_page(1).unwrap(), png(2, 2));
    assert_eq!(source.read_page(3).unwrap(), png(1, 1));
}

#[test]
fn subfolders_sort_as_paths_and_non_pages_are_ignored() {
    let archive = zip(&[
        stored("ch10/p1.jpg", png(1, 1)),
        stored("ch2/p2.jpg", png(1, 1)),
        stored("ch2/p1.jpg", png(1, 1)),
        stored("ComicInfo.xml", b"<x/>".to_vec()),
        stored("__MACOSX/ch2/._p1.jpg", vec![0; 4]),
        stored(".hidden.png", png(1, 1)),
        stored("extras/inner.cbz", zip(&[stored("x.png", png(1, 1))])),
        stored("notes.txt", b"fictional notes".to_vec()),
    ]);
    let source = open(archive).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["ch2/p1.jpg", "ch2/p2.jpg", "ch10/p1.jpg"]);
}

#[test]
fn dot_slash_entries_are_pages() {
    let archive = zip(&[
        stored("./002.jpg", png(1, 1)),
        stored("./001.jpg", png(1, 1)),
    ]);
    let source = open(archive).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["./001.jpg", "./002.jpg"]);
}

#[test]
fn an_archive_without_images_has_no_pages() {
    let archive = zip(&[stored("readme.txt", b"none".to_vec())]);
    assert!(matches!(open(archive), Err(ReaderError::NoPages)));
}

#[test]
fn out_of_range_pages_are_an_error() {
    let source = open(zip(&[stored("a.png", png(1, 1))])).unwrap();
    assert!(matches!(
        source.read_page(1),
        Err(ReaderError::PageOutOfRange { index: 1, count: 1 })
    ));
}

#[test]
fn garbage_is_a_malformed_archive() {
    assert!(matches!(
        open(b"PK\x03\x04 but nothing else".to_vec()),
        Err(ReaderError::MalformedArchive(_))
    ));
    assert!(matches!(
        open(Vec::new()),
        Err(ReaderError::MalformedArchive(_))
    ));
}

#[test]
fn zip_bomb_is_refused_by_ratio() {
    // 200 MiB of zeros deflate to about 200 KiB: a 1000:1 ratio.
    let bomb = zeros_zip("page1.png", 200 << 20);
    assert!(bomb.len() < 1 << 20, "fixture is {} bytes", bomb.len());
    let err = open(bomb).expect_err("bomb opened");
    assert!(
        matches!(err, ReaderError::CompressionRatio { limit: 100, .. }),
        "{err:?}"
    );
}

#[test]
fn zip_bomb_with_a_lying_size_is_caught_while_reading() {
    // Declare 1000 bytes for an entry that inflates to 2 MiB; the ratio
    // check then sees nothing wrong, so the read itself must stop.
    let mut bomb = zeros_zip("page1.png", 2 << 20);
    let real: u32 = 2 << 20;
    for offset in central_headers(&bomb) {
        let at = offset + 24;
        assert_eq!(bomb[at..at + 4], real.to_le_bytes());
        bomb[at..at + 4].copy_from_slice(&1000u32.to_le_bytes());
    }
    let source = open(bomb).expect("headers look fine");
    let err = source.read_page(0).expect_err("read the whole bomb");
    assert!(
        matches!(
            err,
            ReaderError::SizeMismatch { .. } | ReaderError::MalformedArchive(_)
        ),
        "{err:?}"
    );
}

#[test]
fn total_uncompressed_size_is_capped() {
    let limits = BookLimits {
        max_total_uncompressed: 1000,
        ..BookLimits::default()
    };
    let archive = zip(&[stored("a.png", vec![1; 600]), stored("b.png", vec![1; 600])]);
    assert!(matches!(
        open_with(archive, limits),
        Err(ReaderError::TotalSizeTooLarge { limit: 1000, .. })
    ));
}

#[test]
fn one_large_entry_is_refused() {
    let limits = BookLimits {
        max_entry_size: 100,
        ..BookLimits::default()
    };
    let archive = zip(&[stored("a.png", vec![1; 101])]);
    assert!(matches!(
        open_with(archive, limits),
        Err(ReaderError::EntryTooLarge { size: 101, .. })
    ));
}

#[test]
fn parent_directory_entries_are_refused() {
    for name in ["../escape.png", "pages/../../escape.png", "/abs/page.png"] {
        let archive = zip(&[stored("ok.png", png(1, 1)), stored(name, png(1, 1))]);
        let err = open(archive).expect_err("traversal opened");
        assert!(
            matches!(&err, ReaderError::PathTraversal { name: n } if n == name),
            "{name}: {err:?}"
        );
    }
}

#[test]
fn backslash_traversal_is_refused() {
    // The writer would normalise a backslash, so patch it in afterwards.
    let mut archive = zip(&[stored("xx/escape.png", png(1, 1))]);
    assert_eq!(patch(&mut archive, b"xx/escape", b"..\\escape"), 2);
    assert!(matches!(
        open(archive),
        Err(ReaderError::PathTraversal { .. })
    ));
}

#[test]
fn hundred_thousand_entries_are_refused_fast() {
    let items: Vec<_> = (0..100_000)
        .map(|i| (format!("p{i}.png"), Vec::new()))
        .collect();
    let entries: Vec<_> = items
        .iter()
        .map(|(name, data)| stored(name, data.clone()))
        .collect();
    let archive = zip(&entries);
    let started = Instant::now();
    let err = open(archive).expect_err("100k entries opened");
    assert!(
        matches!(
            err,
            ReaderError::TooManyEntries {
                count: 100_000,
                limit: 10_000
            }
        ),
        "{err:?}"
    );
    // Listing is cheap; the check must not read any entry.
    assert!(started.elapsed().as_secs() < 5);
}

/// A lone end of central directory record declaring `entries` and `size`.
fn eocd_only(entries: u16, size: u32) -> Vec<u8> {
    let mut bytes = b"PK\x05\x06\0\0\0\0".to_vec();
    bytes.extend_from_slice(&entries.to_le_bytes());
    bytes.extend_from_slice(&entries.to_le_bytes());
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes
}

#[test]
fn the_declared_entry_count_is_checked_before_parsing() {
    let err = open(eocd_only(50_000, 46 * 50_000)).expect_err("opened");
    assert!(
        matches!(
            err,
            ReaderError::TooManyEntries {
                count: 50_000,
                limit: 10_000
            }
        ),
        "{err:?}"
    );
}

#[test]
fn the_declared_directory_size_is_checked_before_parsing() {
    let err = open(eocd_only(10, 100 << 20)).expect_err("opened");
    assert!(
        matches!(err, ReaderError::DirectoryTooLarge { size, limit } if size == 100 << 20 && limit == 16 << 20),
        "{err:?}"
    );
}

#[test]
fn invalid_utf8_under_the_utf8_flag_is_refused() {
    // A non-ASCII name sets the UTF-8 flag; then break its bytes.
    let mut archive = zip(&[stored("pé.png", png(1, 1))]);
    assert_eq!(patch(&mut archive, "é".as_bytes(), b"\xff\xfe"), 2);
    assert!(matches!(
        open(archive),
        Err(ReaderError::NonUtf8Name { .. })
    ));
}

#[test]
fn legacy_cp437_names_are_read() {
    // Without the UTF-8 flag a high byte is CP437: 0x81 is "ü".
    let mut archive = zip(&[stored("pX.png", png(1, 1))]);
    assert_eq!(patch(&mut archive, b"pX.png", b"p\x81.png"), 2);
    let source = open(archive).unwrap();
    assert_eq!(source.pages()[0].name, "pü.png");
}

#[test]
fn unsupported_compression_is_a_typed_error() {
    let mut archive = zip(&[stored("a.png", png(1, 1))]);
    // Compression method 12 (bzip2), which this build does not include.
    for at in central_headers(&archive) {
        archive[at + 10..at + 12].copy_from_slice(&12u16.to_le_bytes());
    }
    for at in local_headers(&archive) {
        archive[at + 8..at + 10].copy_from_slice(&12u16.to_le_bytes());
    }
    let source = open(archive).unwrap();
    let err = source.read_page(0).expect_err("read bzip2");
    assert!(
        matches!(err, ReaderError::UnsupportedCompression { .. }),
        "{err:?}"
    );
}

#[test]
fn corrupt_deflate_data_is_an_error_not_a_panic() {
    let data: Vec<u8> = (0..20_000u32).flat_map(u32::to_le_bytes).collect();
    let mut archive = zip(&[deflated("a.png", data)]);
    let start = local_headers(&archive)[0] + 30 + "a.png".len();
    for b in &mut archive[start + 10..start + 200] {
        *b = 0xff;
    }
    let source = open(archive).unwrap();
    assert!(source.read_page(0).is_err());
}

mod fuzz {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Random bytes after a ZIP signature never panic.
        #[test]
        fn random_bytes_never_panic(tail in prop::collection::vec(any::<u8>(), 0..512)) {
            let mut bytes = b"PK\x03\x04".to_vec();
            bytes.extend(tail);
            if let Ok(source) = open(bytes) {
                for i in 0..source.len() {
                    let _ = source.read_page(i);
                }
            }
        }

        /// Flipping bytes of a valid archive never panics.
        #[test]
        fn mutated_archives_never_panic(
            flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16)
        ) {
            let mut bytes = zip(&[
                stored("p1.png", png(2, 2)),
                deflated("p2.png", png(3, 3)),
                deflated("dir/p3.png", png(1, 1)),
            ]);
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
