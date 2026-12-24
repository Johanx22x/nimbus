// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading progress per chapter and per work.

mod common;

use std::path::Path;

use common::{Fixture, at, chapter, library, sample, work};
use domain::ids::{ChapterId, WorkId};
use domain::progress::ChapterProgress;
use storage::Error;

fn read(page: u32, completed: bool, when: i64) -> ChapterProgress {
    ChapterProgress {
        page,
        completed,
        updated_at: at(when),
    }
}

#[test]
fn progress_is_stored_and_older_writes_are_ignored() {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(Path::new("/lib")), at(1))
        .unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch1 = f.store.chapters(series).unwrap()[0].id;

    assert_eq!(f.store.progress(ch1).unwrap(), None);
    assert!(f.store.set_progress(ch1, read(4, false, 100)).unwrap());
    assert!(f.store.set_progress(ch1, read(9, true, 200)).unwrap());
    // A late write from before the newest one does not undo it.
    assert!(!f.store.set_progress(ch1, read(2, false, 150)).unwrap());
    assert_eq!(f.store.progress(ch1).unwrap(), Some(read(9, true, 200)));
    // Going back a page later in time is a real change.
    assert!(f.store.set_progress(ch1, read(8, true, 300)).unwrap());
    assert_eq!(f.store.progress(ch1).unwrap().unwrap().page, 8);
}

#[test]
fn reading_keeps_a_completed_chapter_completed_and_the_plain_write_does_not() {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(Path::new("/lib")), at(1))
        .unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch1 = f.store.chapters(series).unwrap()[0].id;

    f.store.set_progress(ch1, read(9, true, 100)).unwrap();
    let (written, _) = f
        .store
        .record_reading_progress(ch1, read(2, false, 200), None)
        .unwrap();
    assert!(written);
    assert_eq!(
        f.store.progress(ch1).unwrap(),
        Some(read(2, true, 200)),
        "the page moves, the chapter stays read"
    );
    // A chapter never read is stored as it comes.
    let ch2 = f.store.chapters(series).unwrap()[1].id;
    f.store
        .record_reading_progress(ch2, read(1, false, 200), None)
        .unwrap();
    assert!(!f.store.progress(ch2).unwrap().unwrap().completed);
    // Marking unread on purpose still works through the plain write.
    f.store.set_progress(ch1, read(0, false, 300)).unwrap();
    assert!(!f.store.progress(ch1).unwrap().unwrap().completed);
}

#[test]
fn unknown_records_are_reported() {
    let f = Fixture::new();
    let err = f
        .store
        .set_progress(ChapterId::from_raw(99), read(1, false, 1))
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::NotFound {
                what: "chapter",
                id: 99
            }
        ),
        "{err}"
    );
    let err = f.store.work_progress(WorkId::from_raw(5)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::NotFound {
                what: "work",
                id: 5
            }
        ),
        "{err}"
    );
}

#[test]
fn work_progress_sums_present_chapters() {
    let f = Fixture::new();
    let scan = library(
        Path::new("/lib"),
        vec![work(
            "Example Series",
            "Example Series",
            vec![
                chapter("Example Series/1.cbz", Some("1"), "a"),
                chapter("Example Series/2.cbz", Some("2"), "b"),
                chapter("Example Series/2.5.cbz", Some("2.5"), "c"),
                chapter("Example Series/extra.cbz", None, "d"),
            ],
        )],
    );
    f.store.upsert_library(scan.clone(), at(1)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ids: Vec<_> = f
        .store
        .chapters(series)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();

    let empty = f.store.work_progress(series).unwrap();
    assert_eq!((empty.chapters_total, empty.chapters_completed), (4, 0));
    assert_eq!(
        (empty.highest_completed, empty.last_read, empty.updated_at),
        (None, None, None)
    );

    f.store.set_progress(ids[0], read(20, true, 100)).unwrap();
    f.store.set_progress(ids[2], read(15, true, 300)).unwrap(); // 2.5
    f.store.set_progress(ids[1], read(3, false, 200)).unwrap();
    let p = f.store.work_progress(series).unwrap();
    assert_eq!(p.chapters_total, 4);
    assert_eq!(p.chapters_completed, 2);
    assert_eq!(p.highest_completed, Some("2.5".parse().unwrap()));
    assert_eq!(p.last_read, Some(ids[2]));
    assert_eq!(p.updated_at, Some(at(300)));

    // A read chapter deleted from disk leaves the counts but not what was
    // read: progress sent to a tracker must not go down.
    let mut without = scan;
    without.works[0].chapters.remove(2);
    f.store.upsert_library(without, at(2)).unwrap();
    let p = f.store.work_progress(series).unwrap();
    assert_eq!((p.chapters_total, p.chapters_completed), (3, 1));
    assert_eq!(p.highest_completed, Some("2.5".parse().unwrap()));
    assert_eq!(p.last_read, Some(ids[2]));
    assert_eq!(p.updated_at, Some(at(300)));

    // All of them deleted: nothing on disk, progress intact.
    f.store
        .upsert_library(library(Path::new("/lib"), vec![]), at(3))
        .unwrap();
    let p = f.store.work_progress(series).unwrap();
    assert_eq!((p.chapters_total, p.chapters_completed), (0, 0));
    assert_eq!(p.highest_completed, Some("2.5".parse().unwrap()));
}

#[test]
fn only_chapters_finished_since_a_moment_count_as_read_since_then() {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(Path::new("/lib")), at(1))
        .unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let chapters = f.store.chapters(series).unwrap();
    let (ch1, ch2) = (chapters[0].id, chapters[1].id);
    let number = |c: usize| chapters[c].number;

    f.store.set_progress(ch2, read(9, true, 100)).unwrap();
    assert_eq!(
        f.store.highest_completed_since(series, at(50)).unwrap(),
        number(1)
    );
    assert_eq!(
        f.store.highest_completed_since(series, at(150)).unwrap(),
        None
    );
    // Opening a finished chapter again keeps it finished, not finished now.
    f.store
        .record_reading_progress(ch2, read(2, false, 200), None)
        .unwrap();
    assert_eq!(
        f.store.highest_completed_since(series, at(150)).unwrap(),
        None
    );
    // Finishing one now counts.
    f.store.set_progress(ch1, read(9, true, 300)).unwrap();
    assert_eq!(
        f.store.highest_completed_since(series, at(150)).unwrap(),
        number(0)
    );
    // Finishing the second again counts too.
    f.store
        .record_reading_progress(ch2, read(9, true, 400), None)
        .unwrap();
    assert_eq!(
        f.store.highest_completed_since(series, at(150)).unwrap(),
        number(1)
    );
    // Marked unread on purpose: no longer finished at all.
    f.store.set_progress(ch2, read(0, false, 500)).unwrap();
    assert_eq!(
        f.store.highest_completed_since(series, at(0)).unwrap(),
        number(0)
    );
}
