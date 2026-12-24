// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A magnet link from arbitrary text: whatever parses keeps only checked
//! trackers and a clean display name, and the link rebuilt from it is
//! within the cap and parses back to the same magnet.

#![no_main]

use domain::magnet::{MAX_DISPLAY_NAME, MAX_MAGNET_BYTES, MAX_TRACKERS, Magnet, check_tracker};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(magnet) = Magnet::parse(text) else {
        return;
    };
    assert!(magnet.trackers().len() <= MAX_TRACKERS);
    for (i, tracker) in magnet.trackers().iter().enumerate() {
        assert!(check_tracker(tracker));
        assert!(!magnet.trackers()[..i].contains(tracker));
    }
    if let Some(name) = magnet.display_name() {
        assert!(!name.is_empty() && name.chars().count() <= MAX_DISPLAY_NAME);
        assert!(
            !name
                .chars()
                .any(|c| c.is_control() || domain::text::is_hidden(c))
        );
    }
    let link = magnet.to_link();
    assert!(link.len() <= MAX_MAGNET_BYTES, "{} bytes", link.len());
    let again = Magnet::parse(&link).expect("a rebuilt link parses");
    assert_eq!(again.info_hashes(), magnet.info_hashes());
    assert_eq!(again.display_name(), magnet.display_name());
    assert_eq!(again.trackers(), magnet.trackers());
    assert_eq!(again.dropped(), 0);
    assert_eq!(again.to_link(), link);
});
