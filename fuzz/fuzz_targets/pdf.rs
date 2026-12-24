// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A PDF from arbitrary bytes, under small limits: open (the stream guard,
//! the parser, the page tree), list the pages, then take out or render the
//! first page and decode what comes back.

#![no_main]

use libfuzzer_sys::fuzz_target;
use reader::{BookLimits, ImageLimits, PageSource, PdfLimits, PdfSource, TargetSize};

fuzz_target!(|data: &[u8]| {
    let pdf = PdfLimits {
        max_file_size: 1 << 20,
        max_pages: 64,
        max_stream_size: 4 << 20,
        max_total_streams: 16 << 20,
        max_streams: 10_000,
        render_width: 160,
        render_height: 240,
        max_render_pixels: 64 * 1024,
        render_timeout_ms: 2_000,
        max_page_objects: 2_000,
    };
    let limits = BookLimits {
        pdf,
        ..BookLimits::default()
    };
    let images = ImageLimits {
        max_pixels: 1 << 20,
        max_side: 4096,
        max_alloc: 64 << 20,
    };
    let Ok(book) = PdfSource::from_bytes(data.to_vec(), limits) else {
        return;
    };
    let book = book.with_image_limits(images);
    let pages = book.pages();
    assert!(!pages.is_empty() && pages.len() <= pdf.max_pages);
    assert!(book.read_page(pages.len()).is_err());
    let _ = book.is_extracted(0);
    if let Ok(bytes) = book.read_page(0) {
        let _ = reader::decode(&bytes, None, &images);
    }
    let small = TargetSize {
        max_width: 40,
        max_height: 60,
    };
    let _ = book.read_page_at(0, small);
});
