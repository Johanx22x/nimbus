// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A thumbnail file from arbitrary bytes: the header of either thumbnail format.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Some(thumb) = app::images::thumbs::fuzz_parse(data.to_vec()) {
        assert!(!thumb.bytes.is_empty());
        assert!(thumb.version.len() <= 255);
        assert!(thumb.bytes.len() < data.len());
        assert!(data.ends_with(&thumb.bytes));
    }
});
