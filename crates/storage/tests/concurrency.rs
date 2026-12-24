// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Readers and writers at the same time, through the public API.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use common::{Fixture, at, chapter, library, work};
use domain::library::ScannedLibrary;
use domain::progress::ChapterProgress;

/// One work with `count` chapters; the first 50 never change.
fn scan(count: usize) -> ScannedLibrary {
    let chapters = (0..count)
        .map(|i| {
            chapter(
                &format!("Example Series/{i:03}.cbz"),
                Some(&i.to_string()),
                &format!("c{i}"),
            )
        })
        .collect();
    library(
        Path::new("/lib"),
        vec![work("Example Series", "Example Series", chapters)],
    )
}

#[test]
fn readers_never_see_half_a_scan() {
    let f = Fixture::new();
    f.store.upsert_library(scan(50), at(0)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let done = Arc::new(AtomicBool::new(false));

    let readers: Vec<_> = (0..4)
        .map(|_| {
            let store = f.store.clone();
            let done = done.clone();
            thread::spawn(move || {
                let mut reads = 0u32;
                while !done.load(Ordering::Relaxed) || reads < 20 {
                    let n = store.chapters(series).unwrap().len();
                    assert!(n == 50 || n == 100, "a reader saw {n} chapters");
                    reads += 1;
                }
                reads
            })
        })
        .collect();

    // Each scan adds or marks missing 50 chapters in one transaction.
    for round in 1..=40 {
        let count = if round % 2 == 0 { 50 } else { 100 };
        f.store.upsert_library(scan(count), at(round)).unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for reader in readers {
        assert!(reader.join().unwrap() >= 20);
    }
    assert_eq!(f.store.chapters(series).unwrap().len(), 50);
}

#[test]
fn writes_from_many_threads_are_all_applied() {
    let f = Fixture::new();
    f.store.upsert_library(scan(64), at(0)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ids: Vec<_> = f
        .store
        .chapters(series)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();

    let writers: Vec<_> = ids
        .chunks(8)
        .map(|chunk| {
            let store = f.store.clone();
            let chunk = chunk.to_vec();
            thread::spawn(move || {
                for id in chunk {
                    let progress = ChapterProgress {
                        page: u32::try_from(id.raw()).unwrap(),
                        completed: true,
                        updated_at: at(1),
                    };
                    assert!(store.set_progress(id, progress).unwrap());
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let progress = f.store.work_progress(series).unwrap();
    assert_eq!(progress.chapters_completed, 64);
    for id in ids {
        assert_eq!(
            f.store.progress(id).unwrap().unwrap().page,
            u32::try_from(id.raw()).unwrap()
        );
    }
}
