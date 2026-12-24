// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An image from arbitrary bytes, through both decoders the app uses: the
//! reader's (pages) and the app's (covers and banners), each under its
//! default limits.

#![no_main]

use libfuzzer_sys::fuzz_target;
use reader::{ImageLimits, TargetSize};

fuzz_target!(|data: &[u8]| {
    let limits = ImageLimits::default();
    let target = TargetSize {
        max_width: 1200,
        max_height: 1800,
    };
    if let Ok(page) = reader::decode(data, Some(target), &limits) {
        assert!(page.width <= target.max_width && page.height <= target.max_height);
        assert_eq!(
            page.rgba.len() as u64,
            u64::from(page.width) * u64::from(page.height) * 4
        );
        assert!(u64::from(page.source_width) * u64::from(page.source_height) <= limits.max_pixels);
    }
    let app_limits = app::images::decode::DecodeLimits::default();
    let _ = app::images::decode::decode(data, app_limits);
});
