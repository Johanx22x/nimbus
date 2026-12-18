// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Merging scans: idempotence, renames, missing files and validation.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, at, chapter, library, sample, work};
use domain::library::Number;
use domain::progress::ChapterProgress;
use domain::tracker::{RemoteId, TrackerKey, TrackerLink};
use storage::Error;

const FOLDER: &str = "/library/manga";

fn folder() -> &'static Path {
    Path::new(FOLDER)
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
    assert_eq!(folders[0].path, PathBuf::from(FOLDER));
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
fn a_file_moved_to_another_work_follows_its_content() {
    let f = Fixture::new();
    f.store.upsert_library(sample(folder()), at(10)).unwrap();
    let works = f.store.works(None).unwrap();
    let (series, other) = (works[0].id, works[1].id);
    let ch2 = f.store.chapters(series).unwrap()[1].id;
    f.store.set_progress(ch2, read(5, false, 100)).unwrap();

    let mut scan = sample(folder());
    let file = scan.works[0].chapters.pop().unwrap();
    let mut moved = file.clone();
    moved.file.path = "見本の物語/extra.cbz".into();
    scan.works[1].chapters.push(moved);
    let report = f.store.upsert_library(scan, at(20)).unwrap();
    assert_eq!(report.chapters_moved, 1, "{report:?}");

    let chapter = f.store.chapter(ch2).unwrap().unwrap();
    assert_eq!(chapter.work, other);
    assert_eq!(f.store.progress(ch2).unwrap().unwrap().page, 5);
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
fn identical_files_get_one_record_each() {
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

    // Renaming one twin moves exactly one record.
    let mut renamed = twins;
    renamed.works[0].chapters[1].file.path = "Example Series/c.cbz".into();
    let report = f.store.upsert_library(renamed, at(30)).unwrap();
    assert_eq!(report.chapters_moved, 1);
    assert_eq!(report.chapters_missing, 0);
    let after: Vec<_> = f
        .store
        .chapters(series)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(after, ids);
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
    let other = Path::new("/library/other");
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

#[test]
fn identical_files_renamed_in_two_works_stay_in_their_own_work() {
    let f = Fixture::new();
    let scan = |a: &str, b: &str, a_first: bool| {
        let a = work("Series A", "Series A", vec![chapter(a, Some("1"), "same")]);
        let b = work("Series B", "Series B", vec![chapter(b, Some("1"), "same")]);
        library(folder(), if a_first { vec![a, b] } else { vec![b, a] })
    };
    // B's record is the older one.
    f.store
        .upsert_library(scan("Series A/1.cbz", "Series B/1.cbz", false), at(10))
        .unwrap();
    let before: Vec<_> = f
        .store
        .works(None)
        .unwrap()
        .iter()
        .map(|w| (w.id, f.store.chapters(w.id).unwrap()[0].id))
        .collect();

    let report = f
        .store
        .upsert_library(scan("Series A/01.cbz", "Series B/01.cbz", true), at(20))
        .unwrap();
    assert_eq!(report.chapters_moved, 2);
    let after: Vec<_> = f
        .store
        .works(None)
        .unwrap()
        .iter()
        .map(|w| (w.id, f.store.chapters(w.id).unwrap()[0].id))
        .collect();
    assert_eq!(after, before);
}
