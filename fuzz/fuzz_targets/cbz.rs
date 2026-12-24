// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A CBZ (ZIP of images) from arbitrary bytes, under the default limits:
//! open, list the pages, read each one.

#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use reader::{ArchiveSource, BookLimits, PageSource};

/// Most pages read per input, so one input stays fast.
const MAX_READS: usize = 64;

fuzz_target!(|data: &[u8]| {
    let limits = BookLimits::default();
    let Ok(book) = ArchiveSource::from_reader(Box::new(Cursor::new(data.to_vec())), limits) else {
        return;
    };
    let pages = book.pages();
    assert!(!pages.is_empty());
    for page in pages {
        let name: &str = &page.name;
        assert!(
            !name.is_empty() && !name.starts_with(['/', '\\']),
            "{name:?}"
        );
        assert!(!name.split(['/', '\\']).any(|p| p == ".."), "{name:?}");
    }
    for index in 0..pages.len().min(MAX_READS) {
        if let Ok(bytes) = book.read_page(index) {
            assert!(bytes.len() as u64 <= limits.max_entry_size);
        }
    }
    assert!(book.read_page(pages.len()).is_err());
});
