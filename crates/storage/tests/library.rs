// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Merging scans: idempotence, renames, missing files and validation.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, at, chapter, library, sample, work};
use domain::ids::WorkId;
use domain::library::Number;
use domain::outbox::ProgressUpdate;
use domain::progress::ChapterProgress;
use domain::tracker::{RemoteId, TrackerKey, TrackerLink};
use storage::Error;

const FOLDER: &str = "/library/manga";

fn folder() -> &'static Path {
    static FOLDER_PATH: std::sync::LazyLock<PathBuf> =
        std::sync::LazyLock::new(|| common::abs(FOLDER));
    &FOLDER_PATH
}

fn read(page: u32, completed: bool, when: i64) -> ChapterProgress {
    ChapterProgress {
        page,
        completed,
        updated_at: at(when),
    }
}

/// Every stored work and chapter, including ids, as one comparable value.
fn snapshot(f: &Fixture) -> Vec<(domain::library::Work, Vec<domain::library::Chapter>)> {
    f.store
        .works(None)
        .unwrap()
        .into_iter()
        .map(|w| {
            let chapters = f.store.chapters(w.id).unwrap();
            (w, chapters)
        })
        .collect()
}

#[test]
fn first_scan_adds_everything() {
    let f = Fixture::new();
    let report = f.store.upsert_library(sample(folder()), at(10)).unwrap();
    assert_eq!(report.works_added, 2);
    assert_eq!(report.chapters_added, 3);
    let folders = f.store.folders().unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].path, common::abs(FOLDER));
    assert_eq!(Some(folders[0].id), report.folder);

    let works = f.store.works(None).unwrap();
    let titles: Vec<&str> = works.iter().map(|w| w.title.as_str()).collect();
    assert_eq!(titles, ["Example Series", "見本の物語"]);
    let chapters = f.store.chapters(works[0].id).unwrap();
    let numbers: Vec<String> = chapters
        .iter()
        .map(|c| c.number.unwrap().to_string())
        .collect();
    assert_eq!(numbers, ["1", "2"]);
    assert_eq!(
        chapters[0].file.path,
        PathBuf::from("Example Series/ch1.cbz")
    );
    assert_eq!(chapters[0].file.hash, common::hash("ex-1"));
}

#[test]
fn rescanning_the_same_files_changes_nothing() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let before = snapshot(&f);
    for when in [20, 30] {
        let report = f.store.upsert_library(sample(folder()), at(when)).unwrap();
        assert!(report.is_unchanged(), "{report:?}");
    }
    assert_eq!(snapshot(&f), before);
    assert_eq!(f.store.folders().unwrap().len(), 1);
}

#[test]
fn a_renamed_file_keeps_its_id_and_progress() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch1 = f.store.chapters(series).unwrap()[0].id;
    f.store.set_progress(ch1, read(12, false, 100)).unwrap();

    let mut renamed = sample(folder());
    renamed.works[0].chapters[0].file.path = "Example Series/Chapter 001.cbz".into();
    let report = f.store.upsert_library(renamed, at(20)).unwrap();
    assert_eq!(report.chapters_moved, 1);
    assert_eq!(report.chapters_added, 0);
    assert_eq!(report.chapters_missing, 0);

    let moved = f.store.chapter(ch1).unwrap().unwrap();
    assert_eq!(
        moved.file.path,
        PathBuf::from("Example Series/Chapter 001.cbz")
    );
    assert_eq!(moved.missing_since, None);
    assert_eq!(f.store.progress(ch1).unwrap(), Some(read(12, false, 100)));
    assert_eq!(f.store.chapters(series).unwrap().len(), 2);
}

#[test]
fn a_renamed_work_folder_keeps_the_work_its_progress_and_links() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch2 = f.store.chapters(series).unwrap()[1].id;
    f.store.set_progress(ch2, read(3, true, 100)).unwrap();
    let tracker = TrackerKey::new("example").unwrap();
    f.store
        .set_link(TrackerLink {
            work: series,
            tracker: tracker.clone(),
            remote_id: RemoteId::new("101").unwrap(),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();

    let mut renamed = sample(folder());
    renamed.works[0] = work(
        "Example Series (complete)",
        "Example Series",
        vec![
            chapter("Example Series (complete)/ch1.cbz", Some("1"), "ex-1"),
            chapter("Example Series (complete)/ch2.cbz", Some("2"), "ex-2"),
        ],
    );
    let report = f.store.upsert_library(renamed, at(20)).unwrap();
    assert_eq!(report.works_moved, 1);
    assert_eq!(report.works_added, 0);
    assert_eq!(report.works_missing, 0);
    assert_eq!(report.chapters_moved, 2);

    let moved = f.store.work(series).unwrap().unwrap();
    assert_eq!(moved.path, PathBuf::from("Example Series (complete)"));
    assert_eq!(f.store.works(None).unwrap().len(), 2);
    assert_eq!(f.store.progress(ch2).unwrap(), Some(read(3, true, 100)));
    assert!(f.store.link(series, &tracker).unwrap().is_some());
}

#[test]
fn missing_files_keep_their_records_until_they_return() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch1 = f.store.chapters(series).unwrap()[0].id;
    f.store.set_progress(ch1, read(7, false, 100)).unwrap();

    // The drive is unmounted: the scan finds nothing.
    let report = f
        .store
        .upsert_library(library(folder(), vec![]), at(20))
        .unwrap();
    assert_eq!(report.works_missing, 2);
    assert_eq!(report.chapters_missing, 3);
    assert_eq!(f.store.works(None).unwrap(), []);
    assert_eq!(
        f.store.work(series).unwrap().unwrap().missing_since,
        Some(at(20))
    );
    assert_eq!(
        f.store.chapter(ch1).unwrap().unwrap().missing_since,
        Some(at(20))
    );

    // A second empty scan does not move the date.
    let again = f
        .store
        .upsert_library(library(folder(), vec![]), at(30))
        .unwrap();
    assert!(again.is_unchanged(), "{again:?}");
    assert_eq!(
        f.store.chapter(ch1).unwrap().unwrap().missing_since,
        Some(at(20))
    );

    // It comes back: same ids, progress intact.
    let report = f.store.upsert_library(sample(folder()), at(40)).unwrap();
    assert_eq!(report.works_added + report.chapters_added, 0, "{report:?}");
    assert_eq!(f.store.works(None).unwrap()[0].id, series);
    assert_eq!(f.store.chapter(ch1).unwrap().unwrap().missing_since, None);
    assert_eq!(f.store.progress(ch1).unwrap().unwrap().page, 7);
}

#[test]
fn a_file_replaced_in_place_is_updated_not_duplicated() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch1 = f.store.chapters(series).unwrap()[0].id;

    let mut scan = sample(folder());
    scan.works[0].chapters[0].file.hash = common::hash("ex-1-fixed");
    scan.works[0].chapters[0].file.size = 4242;
    let report = f.store.upsert_library(scan, at(20)).unwrap();
    assert_eq!(report.chapters_changed, 1);
    assert_eq!(report.chapters_added, 0);
    let stored = f.store.chapter(ch1).unwrap().unwrap();
    assert_eq!(stored.file.size, 4242);
    assert_eq!(stored.file.hash, common::hash("ex-1-fixed"));
}

#[test]
fn volumes_are_created_and_pruned() {
    let f = Fixture::new();
    let mut scan = sample(folder());
    scan.works[0].chapters[0].volume = Some(Number::whole(1).unwrap());
    scan.works[0].chapters[1].volume = Some(Number::whole(2).unwrap());
    f.store.upsert_library(scan.clone(), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let volumes = f.store.volumes(series).unwrap();
    assert_eq!(volumes.len(), 2);
    let chapters = f.store.chapters(series).unwrap();
    assert_eq!(chapters[0].volume, Some(volumes[0].id));
    assert_eq!(chapters[1].volume, Some(volumes[1].id));

    scan.works[0].chapters[1].volume = Some(Number::whole(1).unwrap());
    f.store.upsert_library(scan, at(20)).unwrap();
    let volumes = f.store.volumes(series).unwrap();
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].number, Number::whole(1).unwrap());
}

#[test]
fn folders_are_kept_apart() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let other = &common::abs("/library/other");
    f.store.upsert_library(sample(other), at(10)).unwrap();
    assert_eq!(f.store.works(None).unwrap().len(), 4);

    // Emptying one folder leaves the other alone, even with equal hashes.
    f.store
        .upsert_library(library(other, vec![]), at(20))
        .unwrap();
    let first = f.store.folders().unwrap()[0].id;
    assert_eq!(f.store.works(Some(first)).unwrap().len(), 2);
    assert_eq!(f.store.works(None).unwrap().len(), 2);
}

#[test]
fn removing_a_folder_removes_what_it_held() {
    let f = Fixture::new();
    let report = f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ch1 = f.store.chapters(series).unwrap()[0].id;
    f.store.set_progress(ch1, read(1, false, 100)).unwrap();

    assert!(f.store.remove_folder(report.folder.unwrap()).unwrap());
    assert_eq!(f.store.folders().unwrap(), []);
    assert_eq!(f.store.works(None).unwrap(), []);
    assert_eq!(f.store.progress(ch1).unwrap(), None);
    assert_eq!(f.store.search("Example", 10).unwrap(), []);
    assert!(!f.store.remove_folder(report.folder.unwrap()).unwrap());
}

#[test]
fn scans_with_bad_paths_are_rejected() {
    let f = Fixture::new();
    let relative_folder = library(Path::new("relative"), vec![]);
    assert!(matches!(
        f.store.upsert_library(relative_folder, at(1)),
        Err(Error::Invalid(_))
    ));
    for bad in ["../outside.cbz", "/etc/absolute.cbz", ""] {
        let scan = library(
            folder(),
            vec![work(
                "Example Series",
                "Example Series",
                vec![chapter(bad, None, "x")],
            )],
        );
        assert!(
            matches!(f.store.upsert_library(scan, at(1)), Err(Error::Invalid(_))),
            "{bad:?} accepted"
        );
    }
    let twice = library(
        folder(),
        vec![work(
            "Example Series",
            "Example Series",
            vec![
                chapter("Example Series/a.cbz", None, "a"),
                chapter("Example Series/a.cbz", None, "b"),
            ],
        )],
    );
    assert!(matches!(
        f.store.upsert_library(twice, at(1)),
        Err(Error::Invalid(_))
    ));
    assert!(
        f.store.folders().unwrap().is_empty(),
        "a rejected scan wrote something"
    );
}

#[cfg(unix)]
#[test]
fn file_names_that_are_not_utf8_survive() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let f = Fixture::new();
    let name = Path::new(OsStr::from_bytes(b"Example Series/ch\xff.cbz"));
    let mut c = chapter("placeholder", None, "raw");
    c.file.path = name.to_owned();
    let scan = library(
        folder(),
        vec![work("Example Series", "Example Series", vec![c])],
    );
    f.store.upsert_library(scan.clone(), at(1)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    assert_eq!(f.store.chapters(series).unwrap()[0].file.path, name);
    assert!(f.store.upsert_library(scan, at(2)).unwrap().is_unchanged());
}

/// Links a work to a tracker entry and queues an update for it.
fn link_and_queue(f: &Fixture, work: WorkId, remote: &str) {
    let tracker = TrackerKey::new("example").unwrap();
    f.store
        .set_link(TrackerLink {
            work,
            tracker: tracker.clone(),
            remote_id: RemoteId::new(remote).unwrap(),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
    let update = ProgressUpdate {
        chapters: 1,
        volumes: None,
        status: None,
    };
    f.store
        .outbox_enqueue(work, &tracker, update, at(5))
        .unwrap();
}

fn remote_of(f: &Fixture, work: WorkId) -> Option<String> {
    let tracker = TrackerKey::new("example").unwrap();
    f.store
        .link(work, &tracker)
        .unwrap()
        .map(|l| l.remote_id.to_string())
}

fn queued_works(f: &Fixture) -> Vec<WorkId> {
    let tracker = TrackerKey::new("example").unwrap();
    f.store
        .outbox_dequeue(&tracker, 10)
        .unwrap()
        .iter()
        .map(|e| e.work().unwrap())
        .collect()
}

fn empty(path: &str) -> domain::library::ScannedChapter {
    let mut c = chapter(path, None, "");
    c.file.size = 0;
    c
}

#[test]
fn a_file_moved_to_another_work_does_not_carry_its_progress() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let works = f.store.works(None).unwrap();
    let (series, other) = (works[0].id, works[1].id);
    let ch2 = f.store.chapters(series).unwrap()[1].id;
    f.store.set_progress(ch2, read(5, true, 100)).unwrap();

    let mut scan = sample(folder());
    let mut moved = scan.works[0].chapters.pop().unwrap();
    moved.file.path = "見本の物語/extra.cbz".into();
    scan.works[1].chapters.push(moved);
    let report = f.store.upsert_library(scan, at(20)).unwrap();
    assert_eq!(
        (report.chapters_added, report.chapters_missing),
        (1, 1),
        "{report:?}"
    );

    // The old record stays with its work, missing; the new one starts fresh.
    assert_eq!(f.store.chapter(ch2).unwrap().unwrap().work, series);
    assert_eq!(
        f.store.chapter(ch2).unwrap().unwrap().missing_since,
        Some(at(20))
    );
    let fresh = f.store.chapters(other).unwrap();
    assert_eq!(fresh.len(), 2);
    assert!(
        fresh
            .iter()
            .all(|c| f.store.progress(c.id).unwrap().is_none())
    );
    assert_eq!(f.store.work_progress(other).unwrap().chapters_completed, 0);
}

#[test]
fn identical_files_are_not_used_to_match() {
    let f = Fixture::new();
    let twins = library(
        folder(),
        vec![work(
            "Example Series",
            "Example Series",
            vec![
                chapter("Example Series/a.cbz", Some("1"), "same"),
                chapter("Example Series/b.cbz", Some("2"), "same"),
            ],
        )],
    );
    f.store.upsert_library(twins.clone(), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ids: Vec<_> = f
        .store
        .chapters(series)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(
        f.store
            .upsert_library(twins.clone(), at(20))
            .unwrap()
            .is_unchanged()
    );

    // Which twin was renamed is a guess, so neither record is reused.
    let mut renamed = twins;
    renamed.works[0].chapters[1].file.path = "Example Series/c.cbz".into();
    let report = f.store.upsert_library(renamed, at(30)).unwrap();
    assert_eq!(report.chapters_moved, 0, "{report:?}");
    assert_eq!((report.chapters_added, report.chapters_missing), (1, 1));
    let after = f.store.chapters(series).unwrap();
    assert_eq!(
        after[0].id, ids[0],
        "the file at an unchanged path keeps its record"
    );
    assert!(!ids.contains(&after[1].id));
}

#[test]
fn the_same_folder_spelled_differently_is_one_folder() {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(&common::abs("/lib")), at(10))
        .unwrap();
    for spelling in ["/lib/", "/lib/.", "/lib//", "/./lib/./"] {
        let report = f
            .store
            .upsert_library(sample(&common::abs(spelling)), at(20))
            .unwrap();
        assert!(report.is_unchanged(), "{spelling}: {report:?}");
    }
    let folders = f.store.folders().unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].path, common::abs("/lib"));
    assert_eq!(f.store.works(None).unwrap().len(), 2);

    // Paths inside the folder are normalised the same way.
    let mut scan = sample(&common::abs("/lib"));
    scan.works[0].path = "Example Series/".into();
    scan.works[0].chapters[0].file.path = "./Example Series/./ch1.cbz".into();
    assert!(f.store.upsert_library(scan, at(30)).unwrap().is_unchanged());

    // `..` is not resolved, because a symbolic link would change its meaning.
    let err = f
        .store
        .upsert_library(sample(&common::abs("/a/../lib")), at(40))
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err}");
}

#[test]
fn an_empty_shared_file_does_not_hand_over_a_work() {
    let f = Fixture::new();
    let old = library(
        folder(),
        vec![work(
            "Old Series",
            "Old Series",
            vec![
                empty("Old Series/extras.cbz"),
                chapter("Old Series/1.cbz", Some("1"), "old-1"),
                chapter("Old Series/2.cbz", Some("2"), "old-2"),
            ],
        )],
    );
    f.store.upsert_library(old, at(10)).unwrap();
    let old_id = f.store.works(None).unwrap()[0].id;
    link_and_queue(&f, old_id, "101");

    // The old series is gone; an unrelated one has an equal, empty file.
    let new = library(
        folder(),
        vec![work(
            "New Series",
            "New Series",
            vec![
                empty("New Series/extras.cbz"),
                chapter("New Series/1.cbz", Some("1"), "new-1"),
            ],
        )],
    );
    let report = f.store.upsert_library(new, at(20)).unwrap();
    assert_eq!(
        (report.works_added, report.works_moved),
        (1, 0),
        "{report:?}"
    );
    let new_id = f.store.works(None).unwrap()[0].id;
    assert_ne!(new_id, old_id);
    assert_eq!(remote_of(&f, new_id), None);
    assert_eq!(remote_of(&f, old_id).as_deref(), Some("101"));
    assert_eq!(queued_works(&f), [old_id]);
    assert!(
        f.store
            .work(old_id)
            .unwrap()
            .unwrap()
            .missing_since
            .is_some()
    );
}

#[test]
fn a_minority_of_shared_files_does_not_hand_over_a_work() {
    let f = Fixture::new();
    let old = library(
        folder(),
        vec![work(
            "Old Series",
            "Old Series",
            (1..=4)
                .map(|i| chapter(&format!("Old Series/{i}.cbz"), None, &format!("old-{i}")))
                .collect(),
        )],
    );
    f.store.upsert_library(old, at(10)).unwrap();
    let old_id = f.store.works(None).unwrap()[0].id;

    // Two of four files is not more than half.
    let new = library(
        folder(),
        vec![work(
            "New Series",
            "New Series",
            vec![
                chapter("New Series/1.cbz", None, "old-1"),
                chapter("New Series/2.cbz", None, "old-2"),
                chapter("New Series/3.cbz", None, "new-3"),
            ],
        )],
    );
    let report = f.store.upsert_library(new, at(20)).unwrap();
    assert_eq!(report.works_added, 1, "{report:?}");
    assert_ne!(f.store.works(None).unwrap()[0].id, old_id);
}

/// Series A moved to "Series A (old)", and Series B under A's old name,
/// with file names that collide with A's old ones.
fn reused_name_layout() -> domain::library::ScannedLibrary {
    let files = |dir: &str, seed: &str, count: u32| -> Vec<_> {
        (1..=count)
            .map(|i| {
                chapter(
                    &format!("{dir}/{i}.cbz"),
                    Some(&i.to_string()),
                    &format!("{seed}-{i}"),
                )
            })
            .collect()
    };
    library(
        folder(),
        vec![
            work("Series A", "Series B", files("Series A", "b", 2)),
            work(
                "Series A (old)",
                "Series A",
                files("Series A (old)", "a", 3),
            ),
        ],
    )
}

#[test]
fn a_renamed_folder_whose_old_name_is_reused_keeps_its_id() {
    let f = Fixture::new();
    let first = library(
        folder(),
        vec![work(
            "Series A",
            "Series A",
            (1..=3)
                .map(|i| {
                    chapter(
                        &format!("Series A/{i}.cbz"),
                        Some(&i.to_string()),
                        &format!("a-{i}"),
                    )
                })
                .collect(),
        )],
    );
    f.store.upsert_library(first, at(10)).unwrap();
    let a = f.store.works(None).unwrap()[0].id;
    let a_chapters: Vec<_> = f.store.chapters(a).unwrap().iter().map(|c| c.id).collect();
    f.store
        .set_progress(a_chapters[0], read(9, true, 100))
        .unwrap();
    link_and_queue(&f, a, "101");

    let report = f
        .store
        .upsert_library(reused_name_layout(), at(20))
        .unwrap();
    assert_eq!(
        (report.works_added, report.works_moved),
        (1, 1),
        "{report:?}"
    );

    // The id, chapters, progress, link and queued update follow the content.
    let moved = f.store.work(a).unwrap().unwrap();
    assert_eq!(moved.path, PathBuf::from("Series A (old)"));
    let now: Vec<_> = f.store.chapters(a).unwrap().iter().map(|c| c.id).collect();
    assert_eq!(now, a_chapters);
    assert_eq!(f.store.progress(a_chapters[0]).unwrap().unwrap().page, 9);
    assert_eq!(remote_of(&f, a).as_deref(), Some("101"));
    assert_eq!(queued_works(&f), [a]);

    // The newcomer at the old path starts clean.
    let works = f.store.works(None).unwrap();
    let newcomer = works.iter().find(|w| w.title == "Series B").unwrap();
    assert_ne!(newcomer.id, a);
    assert_eq!(remote_of(&f, newcomer.id), None);
    let b_chapters = f.store.chapters(newcomer.id).unwrap();
    assert_eq!(b_chapters.len(), 2);
    assert!(b_chapters.iter().all(|c| !a_chapters.contains(&c.id)));
    assert!(
        b_chapters
            .iter()
            .all(|c| f.store.progress(c.id).unwrap().is_none())
    );

    let again = f
        .store
        .upsert_library(reused_name_layout(), at(30))
        .unwrap();
    assert!(again.is_unchanged(), "{again:?}");
}
#[test]
fn a_hash_held_twice_on_either_side_matches_nothing() {
    let one = |path: &str, seed: &str| {
        library(
            folder(),
            vec![work(
                "Example Series",
                "Example Series",
                vec![chapter(path, None, seed)],
            )],
        )
    };

    // Two records share the content; one file remains under a new name.
    let f = Fixture::new();
    let twins = library(
        folder(),
        vec![work(
            "Example Series",
            "Example Series",
            vec![
                chapter("Example Series/a.cbz", None, "same"),
                chapter("Example Series/b.cbz", None, "same"),
            ],
        )],
    );
    f.store.upsert_library(twins, at(10)).unwrap();
    let report = f
        .store
        .upsert_library(one("Example Series/c.cbz", "same"), at(20))
        .unwrap();
    assert_eq!(
        (report.chapters_moved, report.chapters_added),
        (0, 1),
        "{report:?}"
    );
    assert_eq!(report.chapters_missing, 2);

    // One record; the scan finds two copies under new names.
    let f = Fixture::new();
    f.store
        .upsert_library(one("Example Series/a.cbz", "solo"), at(10))
        .unwrap();
    let copies = library(
        folder(),
        vec![work(
            "Example Series",
            "Example Series",
            vec![
                chapter("Example Series/a2.cbz", None, "solo"),
                chapter("Example Series/a3.cbz", None, "solo"),
            ],
        )],
    );
    let report = f.store.upsert_library(copies, at(20)).unwrap();
    assert_eq!(
        (report.chapters_moved, report.chapters_added),
        (0, 2),
        "{report:?}"
    );
    assert_eq!(report.chapters_missing, 1);
}

#[test]
fn an_empty_file_alone_is_not_content() {
    let f = Fixture::new();
    // A series folder that holds only an empty placeholder so far.
    let old = library(
        folder(),
        vec![work(
            "Old Series",
            "Old Series",
            vec![empty("Old Series/extras.cbz")],
        )],
    );
    f.store.upsert_library(old, at(10)).unwrap();
    let old_id = f.store.works(None).unwrap()[0].id;
    link_and_queue(&f, old_id, "101");

    let new = library(
        folder(),
        vec![work(
            "New Series",
            "New Series",
            vec![
                empty("New Series/extras.cbz"),
                chapter("New Series/1.cbz", None, "new-1"),
            ],
        )],
    );
    let report = f.store.upsert_library(new, at(20)).unwrap();
    assert_eq!(
        (report.works_added, report.works_moved),
        (1, 0),
        "{report:?}"
    );
    let new_id = f.store.works(None).unwrap()[0].id;
    assert_ne!(new_id, old_id);
    assert_eq!(remote_of(&f, new_id), None);
    assert_eq!(queued_works(&f), [old_id]);
}

#[test]
fn a_work_that_was_missing_can_return_under_a_new_name() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    f.store
        .upsert_library(library(folder(), vec![]), at(20))
        .unwrap();

    let mut renamed = sample(folder());
    renamed.works[0].path = "Example Series v2".into();
    for c in &mut renamed.works[0].chapters {
        c.file.path = Path::new("Example Series v2").join(c.file.path.file_name().unwrap());
    }
    let report = f.store.upsert_library(renamed, at(30)).unwrap();
    assert_eq!(
        (report.works_moved, report.works_added),
        (1, 0),
        "{report:?}"
    );
    let back = f.store.work(series).unwrap().unwrap();
    assert_eq!(
        (back.path, back.missing_since),
        (PathBuf::from("Example Series v2"), None)
    );
    assert_eq!(f.store.chapters(series).unwrap().len(), 2);
}

#[test]
fn a_missing_works_folder_reused_by_other_content_gets_a_new_id() {
    let f = Fixture::new();
    let unsorted = |seed: &str| {
        library(
            folder(),
            vec![work(
                "Unsorted",
                "Unsorted",
                (1..=2)
                    .map(|i| {
                        chapter(
                            &format!("Unsorted/ch{i}.cbz"),
                            Some(&i.to_string()),
                            &format!("{seed}-{i}"),
                        )
                    })
                    .collect(),
            )],
        )
    };
    f.store.upsert_library(unsorted("x"), at(10)).unwrap();
    let x = f.store.works(None).unwrap()[0].id;
    let x_ch1 = f.store.chapters(x).unwrap()[0].id;
    f.store.set_progress(x_ch1, read(4, true, 100)).unwrap();
    link_and_queue(&f, x, "101");

    // Series X goes away, then another series appears at the same path,
    // with the same file names.
    f.store
        .upsert_library(library(folder(), vec![]), at(20))
        .unwrap();
    let report = f.store.upsert_library(unsorted("y"), at(30)).unwrap();
    assert_eq!(report.works_added, 1, "{report:?}");
    let y = f.store.works(None).unwrap()[0].id;
    assert_ne!(y, x);
    assert_eq!(remote_of(&f, y), None);
    assert_eq!(queued_works(&f), [x]);
    let y_chapters = f.store.chapters(y).unwrap();
    assert!(
        y_chapters
            .iter()
            .all(|c| f.store.progress(c.id).unwrap().is_none())
    );
    assert!(f.store.work(x).unwrap().unwrap().missing_since.is_some());
}

#[test]
fn a_present_work_whose_files_all_changed_keeps_its_id() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let ids: Vec<_> = f
        .store
        .chapters(series)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    link_and_queue(&f, series, "101");

    // Every file re-encoded: no hash in common, same paths.
    let mut reencoded = sample(folder());
    for (i, c) in reencoded.works[0].chapters.iter_mut().enumerate() {
        c.file.hash = common::hash(&format!("re-{i}"));
    }
    let report = f.store.upsert_library(reencoded, at(20)).unwrap();
    assert_eq!(
        (report.works_added, report.chapters_changed),
        (0, 2),
        "{report:?}"
    );
    assert_eq!(f.store.works(None).unwrap()[0].id, series);
    let now: Vec<_> = f
        .store
        .chapters(series)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(now, ids);
    assert_eq!(remote_of(&f, series).as_deref(), Some("101"));
}

/// A link keeps the tracker's cover address while it points at the same
/// entry, a stale entry or an oversized address writes nothing, and
/// moving the link to another entry forgets the old cover.
#[test]
fn a_link_keeps_its_cover_until_it_moves_to_another_entry() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let tracker = TrackerKey::new("example").unwrap();
    let cover = "https://img.example.test/cover/101.jpg".to_owned();
    link_and_queue(&f, series, "101");
    assert_eq!(f.store.link_covers(&tracker).unwrap(), []);
    let id = |s: &str| RemoteId::new(s).unwrap();
    let set = |remote: &str, url: Option<String>| {
        f.store
            .set_link_covers(&tracker, vec![(series, id(remote), url)])
            .unwrap()
    };
    assert_eq!(set("101", Some(cover.clone())), 1);
    assert_eq!(set("101", Some(cover.clone())), 0, "unchanged: no write");
    assert_eq!(set("202", Some("https://img.example.test/x".into())), 0);
    assert_eq!(set("101", Some("x".repeat(2049))), 1, "too long: cleared");
    assert_eq!(f.store.link_covers(&tracker).unwrap(), []);
    set("101", Some(cover.clone()));
    assert_eq!(
        f.store.link_covers(&tracker).unwrap(),
        [(series, cover.clone())]
    );

    // Linked again to the same entry, as sync does: the cover stays.
    link_and_queue(&f, series, "101");
    assert_eq!(f.store.link_covers(&tracker).unwrap(), [(series, cover)]);
    // To another entry: it goes.
    link_and_queue(&f, series, "202");
    assert_eq!(f.store.link_covers(&tracker).unwrap(), []);
    let other = TrackerKey::new("example-2").unwrap();
    assert_eq!(f.store.link_covers(&other).unwrap(), []);
}

/// A user's unlink is remembered for that tracker only, until the work
/// is linked to it again; an unknown work is refused.
#[test]
fn a_users_unlink_holds_until_the_work_is_linked_again() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let tracker = TrackerKey::new("example").unwrap();
    let other = TrackerKey::new("example-2").unwrap();
    link_and_queue(&f, series, "101");
    assert!(f.store.auto_link_off(&tracker).unwrap().is_empty());
    assert!(f.store.unlink_by_user(series, &tracker).unwrap());
    assert_eq!(f.store.link(series, &tracker).unwrap(), None);
    assert_eq!(
        f.store
            .auto_link_off(&tracker)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [series]
    );
    assert!(f.store.auto_link_off(&other).unwrap().is_empty());
    assert!(
        !f.store.unlink_by_user(series, &tracker).unwrap(),
        "no link left"
    );
    link_and_queue(&f, series, "202");
    assert!(
        f.store.auto_link_off(&tracker).unwrap().is_empty(),
        "linked again"
    );
    assert!(matches!(
        f.store.unlink_by_user(WorkId::from_raw(9999), &tracker),
        Err(storage::Error::NotFound { .. })
    ));
}

/// This device's side of the sync base belongs to the entry it was
/// taken against: relinking the same entry keeps it, moving the link to
/// another entry starts without one.
#[test]
fn a_link_moved_to_another_entry_forgets_the_device_base() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let tracker = TrackerKey::new("example").unwrap();
    link_and_queue(&f, series, "101");
    f.store
        .set_device_bases(&tracker, vec![(series, RemoteId::new("101").unwrap(), 7)])
        .unwrap();
    // A base taken against another entry is not kept.
    f.store
        .set_device_bases(&tracker, vec![(series, RemoteId::new("202").unwrap(), 9)])
        .unwrap();
    link_and_queue(&f, series, "101");
    assert_eq!(
        f.store.device_bases(&tracker).unwrap().get(&series),
        Some(&7)
    );
    link_and_queue(&f, series, "202");
    assert_eq!(f.store.device_bases(&tracker).unwrap().get(&series), None);
}

/// A pass writes what a link mirrors only while the work is still linked
/// to the entry it read: a link moved or removed since stays as it is.
#[test]
fn refreshing_a_link_never_moves_or_restores_it() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let series = f.store.works(None).unwrap()[0].id;
    let tracker = TrackerKey::new("example").unwrap();
    link_and_queue(&f, series, "101");
    let mirrored = |remote: &str| TrackerLink {
        work: series,
        tracker: tracker.clone(),
        remote_id: RemoteId::new(remote).unwrap(),
        status: Some(domain::tracker::ListStatus::Current),
        score: Some(domain::tracker::Score::new(70).unwrap()),
        remote_progress: Some(4),
        synced_at: Some(at(20)),
    };
    assert!(f.store.refresh_link(mirrored("101")).unwrap());
    assert_eq!(
        f.store.link(series, &tracker).unwrap(),
        Some(mirrored("101"))
    );
    assert_eq!(f.store.outbox_dequeue(&tracker, 10).unwrap().len(), 1);

    assert!(!f.store.refresh_link(mirrored("202")).unwrap(), "moved");
    assert_eq!(
        f.store.link(series, &tracker).unwrap(),
        Some(mirrored("101"))
    );
    assert!(f.store.remove_link(series, &tracker).unwrap());
    assert!(!f.store.refresh_link(mirrored("101")).unwrap(), "removed");
    assert_eq!(f.store.link(series, &tracker).unwrap(), None);
}
