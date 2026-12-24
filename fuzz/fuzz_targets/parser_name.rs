// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! File and folder names: one name per line, the first line being the
//! series folder for the group parse.

#![no_main]

use libfuzzer_sys::fuzz_target;
use parser::manga::{parse_group, parse_name};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let mut lines = text.split('\n');
    let folder = lines.next().unwrap_or_default();
    let names: Vec<&str> = lines.collect();
    for name in std::iter::once(folder).chain(names.iter().copied()) {
        let parsed = parse_name(name);
        if let Some(title) = &parsed.title {
            assert!(!title.is_empty(), "an empty title is None");
        }
    }
    let group = parse_group(folder, &names);
    assert_eq!(group.len(), names.len());
});
