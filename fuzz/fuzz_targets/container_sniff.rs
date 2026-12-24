// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Container sniffing on any first bytes: never a panic, only the prefix
//! is read, and a match always carries its magic.

#![no_main]

use domain::media::{Container, SNIFF_LEN, sniff};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let found = sniff(data);
    assert_eq!(
        sniff(&data[..data.len().min(SNIFF_LEN)]),
        found,
        "bytes past the prefix changed the answer"
    );
    match found {
        None => {}
        Some(Container::Mp4) => assert_eq!(&data[4..8], b"ftyp"),
        Some(Container::Matroska | Container::WebM) => {
            assert_eq!(&data[..4], &[0x1A, 0x45, 0xDF, 0xA3]);
        }
    }
    // Appending bytes past the prefix changes nothing either.
    if data.len() >= SNIFF_LEN {
        let mut longer = data.to_vec();
        longer.extend_from_slice(&[0xFF; 16]);
        assert_eq!(sniff(&longer), found);
    }
});
