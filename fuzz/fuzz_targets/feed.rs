// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A feed or capabilities document from arbitrary bytes, under small
//! limits so the caps are reached often: whatever parses stays within
//! them.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sources::Limits;
use sources::feed::{parse, parse_caps};

fuzz_target!(|data: &[u8]| {
    let limits = Limits {
        max_items: 16,
        max_field_bytes: 256,
        max_depth: 16,
        max_attributes: 8,
        ..Limits::default()
    };
    if let Ok(feed) = parse(data, "fuzz", &limits) {
        assert!(feed.items.len() <= limits.max_items);
        for item in &feed.items {
            assert!(item.title.len() <= limits.max_field_bytes);
            assert!(item.attributes.len() <= limits.max_attributes);
            assert!(item.link.as_deref().is_none_or(|l| l.starts_with("http")));
            if let (Some(magnet), Some(hash)) = (&item.magnet, item.infohash) {
                assert!(magnet.info_hashes().contains(hash));
            }
            assert!(
                !item
                    .title
                    .chars()
                    .any(|c| c.is_control() || domain::text::is_invisible(c))
            );
        }
    }
    if let Ok(caps) = parse_caps(data, &limits) {
        let total: usize = caps
            .categories
            .iter()
            .map(|c| 1 + c.subcategories.len())
            .sum();
        assert!(total <= limits.max_items);
    }
});
