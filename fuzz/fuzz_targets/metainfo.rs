// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A .torrent file or fetched metadata from arbitrary bytes, through the
//! bencode pass and the metainfo checks: whatever passes has only safe
//! names, stays within the limits, and rebuilds into the same metainfo.

#![no_main]

use std::collections::HashSet;

use domain::magnet::{MAX_TRACKERS, check_tracker};
use libfuzzer_sys::fuzz_target;
use torrent::metainfo::{Limits, MAX_PIECE_LENGTH, MIN_PIECE_LENGTH, Metainfo, MetainfoError};
use torrent::names::check_component;

fn check(meta: &Metainfo) {
    let limits = Limits::DEFAULT;
    assert_eq!(
        check_component(meta.name.as_bytes()),
        Ok(meta.name.as_str())
    );
    assert!(meta.piece_length.is_power_of_two());
    assert!((MIN_PIECE_LENGTH..=MAX_PIECE_LENGTH).contains(&meta.piece_length));
    assert!(!meta.files.is_empty() && meta.files.len() <= limits.max_files);
    assert!(meta.multi_file || meta.files.len() == 1);
    let total: u64 = meta.files.iter().map(|f| f.length).sum();
    assert_eq!(total, meta.total_size);
    assert!(total > 0 && total <= limits.max_total_size);
    let mut paths = HashSet::new();
    for (i, file) in meta.files.iter().enumerate() {
        assert_eq!(file.index, i);
        assert!(!file.path.is_empty());
        assert!(file.path.len() + usize::from(meta.multi_file) <= limits.max_depth);
        for part in &file.path {
            // Never `..`, `.`, empty, or with a separator: nothing that
            // leaves the torrent's folder or makes a path absolute.
            assert_eq!(check_component(part.as_bytes()), Ok(part.as_str()));
            assert!(part != ".." && part != "." && !part.contains(['/', '\\']));
        }
        if !meta.multi_file {
            assert_eq!(file.path, [meta.name.clone()]);
        }
        assert!(paths.insert(file.path.clone()), "{:?} twice", file.path);
    }
    assert!(meta.trackers.len() <= MAX_TRACKERS);
    let mut seen = HashSet::new();
    for tracker in &meta.trackers {
        assert!(check_tracker(tracker));
        assert!(seen.insert(tracker));
    }
}

/// What the engine is handed, and saves, reads back the same: as a file
/// unless it needs the `piece layers` it does not keep, and always as the
/// engine reads its saved state.
fn rebuilds(meta: &Metainfo) {
    let rebuilt = meta.to_torrent();
    let needs_layers =
        meta.info_hashes.v2().is_some() && meta.selectable().any(|f| f.length > meta.piece_length);
    let as_file = Metainfo::from_torrent(&rebuilt);
    if needs_layers {
        assert_eq!(as_file, Err(MetainfoError::Missing("piece layers")));
    } else {
        assert_eq!(as_file.as_ref(), Ok(meta));
    }
    assert_eq!(
        torrent::fuzzing::read_saved_torrent(&rebuilt).as_ref(),
        Some(meta)
    );
}

fuzz_target!(|data: &[u8]| {
    if let Ok(meta) = Metainfo::from_torrent(data) {
        check(&meta);
        rebuilds(&meta);
    }
    if let Ok(meta) = Metainfo::from_info(data) {
        check(&meta);
        assert_eq!(meta.info_bytes(), data);
        assert!(meta.trackers.is_empty());
        rebuilds(&meta);
    }
});
