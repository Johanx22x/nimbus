// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The names placement gives folders and files, from arbitrary text: a
//! work title and a torrent's file name, split at the first newline.
//! Every name made is one component the torrent crate's checks accept,
//! within its limit, and cleaning it again changes nothing.

#![no_main]

use app::services::placement::fuzzing::{
    MAX_FOLDER_BYTES, MAX_STEM_BYTES, MAX_SUFFIX, attempt, book_stem, clean, work_folder,
};
use libfuzzer_sys::fuzz_target;
use torrent::names::{MAX_COMPONENT_BYTES, check_component};

fn passes(name: &str, max: usize) {
    assert!(name.len() <= max, "{} bytes", name.len());
    assert!(name.len() <= MAX_COMPONENT_BYTES);
    assert_eq!(check_component(name.as_bytes()), Ok(name), "{name:?}");
}

fuzz_target!(|data: &[u8]| {
    let Some((&limit, rest)) = data.split_first() else {
        return;
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };
    let (title, original) = text.split_once('\n').unwrap_or((text, ""));
    for max in [usize::from(limit), MAX_COMPONENT_BYTES] {
        if let Some(name) = clean(title, max) {
            passes(&name, max);
            assert_eq!(clean(&name, max).as_deref(), Some(name.as_str()));
        }
    }
    let Some(work) = work_folder(title) else {
        return;
    };
    passes(&work, MAX_FOLDER_BYTES);
    let stem = book_stem(&work, original);
    passes(&stem, MAX_STEM_BYTES);
    for ext in ["", "cbz", "epub"] {
        for n in [1, 2, MAX_SUFFIX] {
            passes(&attempt(&stem, n, ext), MAX_COMPONENT_BYTES);
        }
    }
});
