// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads and their files, with fictional torrents only.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, at, chapter, library, work};
use domain::download::{
    DownloadPurpose, DownloadSource, DownloadState, DownloadTarget, FileStatus, InfoHash,
    NewDownload, NewFile, PlacedFile, Placement, VolumeRange,
};
use domain::ids::{DownloadId, WorkId};
use domain::library::{ContentHash, MediaKind, Number};
use domain::tracker::{RemoteId, TrackerKey};
use storage::{Error, Store};

fn new(seed: u8, source: DownloadSource) -> NewDownload {
    NewDownload {
        info_hash: InfoHash::V1([seed; 20]),
        kind: MediaKind::Manga,
        name: "Example Series v01-v02".into(),
        source,
        feed: Some("f-0001".into()),
        release_title: "[Group A] Example Series v01-v02".into(),
        target: Some(DownloadTarget {
            tracker: TrackerKey::new("example").unwrap(),
            remote_id: RemoteId::new("101").unwrap(),
        }),
        work: None,
        work_title: Some("Example Series".into()),
        added_at: at(1_000),
        purpose: DownloadPurpose::Download,
    }
}

fn torrent(seed: u8) -> NewDownload {
    new(
        seed,
        DownloadSource::Torrent(b"d4:infod4:name1:aee".to_vec()),
    )
}

fn magnet(seed: u8) -> NewDownload {
    new(
        seed,
        DownloadSource::Magnet(
            "magnet:?xt=urn:btih:0000000000000000000000000000000000000000".into(),
        ),
    )
}

fn volume(n: u32) -> VolumeRange {
    VolumeRange::single(Number::whole(n).unwrap())
}

fn file(index: u32, path: &str, size: u64, selected: bool) -> NewFile {
    NewFile {
        index,
        rel_path: PathBuf::from(path),
        size,
        selected,
        volumes: Some(volume(index + 1)),
        anime: None,
    }
}

fn two_files() -> Vec<NewFile> {
    vec![
        file(0, "Example Series/v01.cbz", 100, true),
        file(1, "Example Series/v02.cbz", 50, true),
        file(2, "Example Series/extra.txt", 7, false),
    ]
}

fn placed(path: &str) -> Placement {
    Placement::Placed(PlacedFile {
        path: path.into(),
        modified: at(50),
        hash: ContentHash::from_bytes([7; 32]),
    })
}

/// Places a file as the service does: intent first, then the record.
fn place(store: &Store, id: DownloadId, index: u32, path: &str) {
    store
        .download_intend_placement(id, index, Path::new(path))
        .unwrap();
    store.download_mark_file(id, index, placed(path)).unwrap();
}

fn add(store: &Store, new: &NewDownload, files: Vec<NewFile>) -> DownloadId {
    let added = store.download_add(new, files).unwrap();
    assert!(added.created);
    added.id
}

#[test]
fn a_torrent_is_queued_with_its_files_and_selected_bytes() {
    let fx = Fixture::new();
    let id = add(&fx.store, &torrent(1), two_files());
    let d = fx.store.download(id).unwrap().unwrap();
    assert_eq!(d.state, DownloadState::Queued);
    assert!(d.has_torrent);
    assert_eq!(d.magnet, None);
    assert_eq!(d.selected_bytes, 150, "the skipped file does not count");
    assert_eq!((d.downloaded, d.uploaded), (0, 0));
    assert_eq!(d.info_hash, InfoHash::V1([1; 20]));
    assert_eq!(d.target.unwrap().remote_id.as_str(), "101");
    assert_eq!(d.work_title.as_deref(), Some("Example Series"));
    assert_eq!(
        fx.store.download_torrent(id).unwrap().unwrap(),
        b"d4:infod4:name1:aee"
    );

    let files = fx.store.download_files(id).unwrap();
    let statuses: Vec<_> = files.iter().map(|f| f.status).collect();
    assert_eq!(
        statuses,
        [
            FileStatus::Pending,
            FileStatus::Pending,
            FileStatus::Skipped
        ]
    );
    assert_eq!(files[1].volumes, Some(volume(2)));
    assert_eq!(files[0].rel_path, PathBuf::from("Example Series/v01.cbz"));
    assert!(
        files
            .iter()
            .all(|f| f.placed.is_none() && f.intent.is_none())
    );
}

#[test]
fn a_magnet_waits_for_metadata_then_takes_its_torrent_and_files() {
    let fx = Fixture::new();
    let id = add(&fx.store, &magnet(2), Vec::new());
    let d = fx.store.download(id).unwrap().unwrap();
    assert_eq!(d.state, DownloadState::Metadata);
    assert!(!d.has_torrent);
    assert!(d.magnet.is_some());
    assert_eq!(fx.store.download_torrent(id).unwrap(), None);
    assert_eq!(d.selected_bytes, 0);

    fx.store
        .download_set_torrent(id, b"d4:infod4:name1:bee".to_vec())
        .unwrap();
    fx.store.download_set_files(id, two_files()).unwrap();
    let d = fx.store.download(id).unwrap().unwrap();
    assert!(d.has_torrent);
    assert_eq!(d.selected_bytes, 150);

    // The user picks again before anything was placed.
    fx.store
        .download_set_files(id, vec![file(0, "Example Series/v01.cbz", 100, true)])
        .unwrap();
    assert_eq!(fx.store.download(id).unwrap().unwrap().selected_bytes, 100);
    assert_eq!(fx.store.download_files(id).unwrap().len(), 1);
}

#[test]
fn the_same_torrent_is_added_once() {
    let fx = Fixture::new();
    let id = add(&fx.store, &torrent(3), two_files());
    let again = fx.store.download_add(&magnet(3), Vec::new()).unwrap();
    assert_eq!(again.id, id);
    assert!(!again.created);
    let d = fx.store.download(id).unwrap().unwrap();
    assert!(d.magnet.is_none(), "the first download is left as it was");
    assert_eq!(fx.store.downloads().unwrap().len(), 1);

    // A v2 hash is another torrent, even with the same leading bytes.
    let mut v2 = torrent(3);
    v2.info_hash = InfoHash::V2([3; 32]);
    assert!(fx.store.download_add(&v2, Vec::new()).unwrap().created);
}

#[test]
fn bad_input_is_refused_before_it_is_stored() {
    let fx = Fixture::new();
    let mut cases: Vec<(NewDownload, Vec<NewFile>)> = Vec::new();
    let mut d = torrent(4);
    d.name = String::new();
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.name = "Example\u{202e}Series".into();
    cases.push((d, Vec::new()));
    // Zero-width characters hide text too.
    let mut d = torrent(4);
    d.name = "Example\u{200b}Series".into();
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.release_title = "Example\u{feff} Series".into();
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.work_title = Some("Example\u{202e} Series".into());
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.work_title = Some(String::new());
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.feed = Some("f".repeat(65));
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.source = DownloadSource::Torrent(vec![0; 8 * 1024 * 1024 + 1]);
    cases.push((d, Vec::new()));
    let mut d = torrent(4);
    d.source = DownloadSource::Magnet("m".repeat(8 * 1024 + 1));
    cases.push((d, Vec::new()));
    cases.push((torrent(4), vec![file(0, "../escape.cbz", 1, true)]));
    cases.push((torrent(4), vec![file(0, "/abs/v01.cbz", 1, true)]));
    cases.push((
        torrent(4),
        vec![file(0, "a.cbz", 1, true), file(0, "b.cbz", 1, true)],
    ));
    cases.push((
        torrent(4),
        (0..10_001)
            .map(|i| file(i, &format!("{i}.cbz"), 1, false))
            .collect(),
    ));
    // The same file twice, spelled the same or not.
    cases.push((
        torrent(4),
        vec![file(0, "a/v01.cbz", 1, true), file(1, "a/v01.cbz", 1, true)],
    ));
    cases.push((
        torrent(4),
        vec![
            file(0, "a/v01.cbz", 1, true),
            file(1, "a/./v01.cbz", 1, false),
        ],
    ));
    for (d, files) in cases {
        let err = fx.store.download_add(&d, files).unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err}");
    }
    let mut d = torrent(4);
    d.work = Some(WorkId::from_raw(99));
    assert!(matches!(
        fx.store.download_add(&d, Vec::new()),
        Err(Error::NotFound { what: "work", .. })
    ));
    assert!(
        fx.store.downloads().unwrap().is_empty(),
        "nothing was stored"
    );
}

#[test]
fn transfer_counters_never_go_backwards() {
    let fx = Fixture::new();
    let id = add(&fx.store, &torrent(5), two_files());
    fx.store.download_record_transfer(id, 100, 10).unwrap();
    // An engine that restarted its own count reports less.
    fx.store.download_record_transfer(id, 40, 5).unwrap();
    let d = fx.store.download(id).unwrap().unwrap();
    assert_eq!((d.downloaded, d.uploaded), (100, 10));
    fx.store.download_record_transfer(id, 90, 30).unwrap();
    let d = fx.store.download(id).unwrap().unwrap();
    assert_eq!(
        (d.downloaded, d.uploaded),
        (100, 30),
        "each counter on its own"
    );
    assert!(matches!(
        fx.store.download_record_transfer(id, u64::MAX, 0),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn only_a_failed_download_has_an_error_and_completion_is_set_once() {
    let fx = Fixture::new();
    let id = add(&fx.store, &torrent(6), two_files());
    let s = &fx.store;
    assert!(matches!(
        s.download_set_state(id, DownloadState::Failed, None, at(1)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_set_state(id, DownloadState::Failed, Some("  "), at(1)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_set_state(id, DownloadState::Paused, Some("why"), at(1)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_set_state(id, DownloadState::Removed, None, at(1)),
        Err(Error::Invalid(_))
    ));

    let long = "e".repeat(5_000);
    s.download_set_state(id, DownloadState::Failed, Some(&long), at(2))
        .unwrap();
    let d = s.download(id).unwrap().unwrap();
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(d.error.unwrap().chars().count(), 1024, "cut, not refused");
    assert_eq!(d.completed_at, None);

    s.download_set_state(id, DownloadState::Downloading, None, at(3))
        .unwrap();
    assert_eq!(s.download(id).unwrap().unwrap().error, None, "cleared");
    s.download_set_state(id, DownloadState::Placing, None, at(4))
        .unwrap();
    s.download_set_state(id, DownloadState::Seeding, None, at(5))
        .unwrap();
    s.download_set_seed_until(id, Some(at(9_000))).unwrap();
    s.download_set_state(id, DownloadState::Done, None, at(6))
        .unwrap();
    let d = s.download(id).unwrap().unwrap();
    assert_eq!(d.completed_at, Some(at(4)), "the first completion counts");
    assert_eq!(d.seed_until, Some(at(9_000)));
    assert!(matches!(
        s.download_set_state(DownloadId::from_raw(99), DownloadState::Paused, None, at(1)),
        Err(Error::NotFound { .. })
    ));
}

#[test]
fn placement_is_recorded_per_selected_file_and_freezes_the_list() {
    let fx = Fixture::new();
    let s = &fx.store;
    let id = add(s, &torrent(7), two_files());
    place(s, id, 0, "Example Series/Example Series v01.cbz");
    s.download_mark_file(id, 1, Placement::Unreadable).unwrap();
    let files = s.download_files(id).unwrap();
    assert_eq!(files[0].status, FileStatus::Placed);
    let record = files[0].placed.as_ref().unwrap();
    assert_eq!(
        record.path,
        Path::new("Example Series/Example Series v01.cbz")
    );
    assert_eq!(record.modified, at(50));
    assert_eq!(record.hash, ContentHash::from_bytes([7; 32]));
    assert_eq!(files[0].intent, None, "the intent became the record");
    assert_eq!(files[1].status, FileStatus::Unreadable);
    assert_eq!(files[1].placed, None);

    // A skipped file, a missing one, a path out of the folder.
    assert!(matches!(
        s.download_mark_file(id, 2, Placement::Unreadable),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_mark_file(id, 9, Placement::Unreadable),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(
        s.download_mark_file(id, 1, placed("../x.cbz")),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_set_files(id, two_files()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(s.download_files(id).unwrap(), files, "nothing changed");
}

#[test]
fn a_placed_file_keeps_its_record() {
    let fx = Fixture::new();
    let s = &fx.store;
    let id = add(s, &torrent(20), two_files());
    place(s, id, 0, "Example Series/Example Series v01.cbz");
    let before = s.download_files(id).unwrap();

    // Recording the same placement again is harmless.
    s.download_mark_file(id, 0, placed("Example Series/Example Series v01.cbz"))
        .unwrap();
    // Anything else would lose the only record of a file on disk.
    let mut other_hash = PlacedFile {
        path: "Example Series/Example Series v01.cbz".into(),
        modified: at(50),
        hash: ContentHash::from_bytes([8; 32]),
    };
    for change in [
        Placement::Unreadable,
        placed("Example Series/elsewhere.cbz"),
        Placement::Placed(other_hash.clone()),
    ] {
        assert!(matches!(
            s.download_mark_file(id, 0, change),
            Err(Error::Invalid(_))
        ));
    }
    other_hash.hash = ContentHash::from_bytes([7; 32]);
    other_hash.modified = at(51);
    assert!(
        s.download_mark_file(id, 0, Placement::Placed(other_hash))
            .is_err()
    );
    assert!(matches!(
        s.download_intend_placement(id, 0, Path::new("Example Series/again.cbz")),
        Err(Error::Invalid(_))
    ));
    // So the file list cannot be replaced either, even after an
    // attempt to mark the placed file unreadable.
    assert!(matches!(
        s.download_set_files(id, Vec::new()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(s.download_files(id).unwrap(), before, "nothing changed");
}

#[test]
fn placement_records_its_intent_before_the_file_exists() {
    let fx = Fixture::new();
    let s = &fx.store;
    let id = add(s, &torrent(21), two_files());
    let other = add(s, &torrent(22), two_files());
    let path = "Example Series/Example Series v01.cbz";

    // Confirming a path that was never announced is refused.
    assert!(matches!(
        s.download_mark_file(id, 0, placed(path)),
        Err(Error::Invalid(_))
    ));
    s.download_intend_placement(id, 0, Path::new(path)).unwrap();
    // The intended path is taken: no other file may intend or place it.
    assert!(matches!(
        s.download_intend_placement(other, 0, Path::new(path)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_intend_placement(id, 1, Path::new(path)),
        Err(Error::Invalid(_))
    ));
    // Nor may the file confirm a different path than it announced.
    assert!(matches!(
        s.download_mark_file(id, 0, placed("Example Series/other.cbz")),
        Err(Error::Invalid(_))
    ));

    // A crash before the confirmation: the intent survives a restart.
    let db = fx.db_path();
    drop(fx.store);
    let s = Store::open(&db).unwrap();
    let files = s.download_files(id).unwrap();
    assert_eq!(files[0].status, FileStatus::Pending);
    assert_eq!(files[0].intent.as_deref(), Some(Path::new(path)));

    // Reconciling: nothing of ours there, so the intent goes...
    assert!(s.download_drop_intent(id, 0).unwrap());
    assert!(!s.download_drop_intent(id, 0).unwrap(), "already gone");
    // ...and the path is free for the other download.
    s.download_intend_placement(other, 0, Path::new(path))
        .unwrap();
    // After a clash the intent is replaced by the next name.
    s.download_intend_placement(other, 0, Path::new("Example Series/v01 (2).cbz"))
        .unwrap();
    s.download_intend_placement(id, 0, Path::new(path)).unwrap();
    s.download_mark_file(id, 0, placed(path)).unwrap();
    // An unreadable file drops its intent.
    s.download_intend_placement(id, 1, Path::new("Example Series/v02.cbz"))
        .unwrap();
    s.download_mark_file(id, 1, Placement::Unreadable).unwrap();
    assert_eq!(s.download_files(id).unwrap()[1].intent, None);
    assert!(matches!(
        s.download_intend_placement(id, 1, Path::new("Example Series/v02.cbz")),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn long_titles_are_cut_on_a_character_boundary() {
    let fx = Fixture::new();
    let mut d = torrent(23);
    // Two bytes a character, so a cut by bytes would split one.
    d.release_title = "é".repeat(600);
    d.name = "名".repeat(513);
    d.work_title = Some("題".repeat(700));
    let id = add(&fx.store, &d, Vec::new());
    let stored = fx.store.download(id).unwrap().unwrap();
    assert_eq!(stored.release_title, "é".repeat(512));
    assert_eq!(stored.name, "名".repeat(512));
    assert_eq!(stored.work_title, Some("題".repeat(512)));
}

#[test]
fn a_removed_download_can_be_added_again_before_it_is_purged() {
    let fx = Fixture::new();
    let s = &fx.store;
    let old = add(s, &torrent(24), two_files());
    place(s, old, 0, "Example Series/Example Series v01.cbz");
    s.download_remove(old, true).unwrap();

    // The user changes their mind before the cleanup finished.
    let again = s.download_add(&magnet(24), Vec::new()).unwrap();
    assert!(again.created, "a fresh download starts");
    assert_ne!(again.id, old);
    let fresh = s.download(again.id).unwrap().unwrap();
    assert_eq!(fresh.state, DownloadState::Metadata);
    assert!(!fresh.delete_library_copy);
    // Adding it a third time finds the live one.
    let third = s.download_add(&torrent(24), Vec::new()).unwrap();
    assert_eq!((third.id, third.created), (again.id, false));

    // The removed one keeps what its cleanup needs: the choice and the
    // record of each placed file.
    let removed = s.download(old).unwrap().unwrap();
    assert_eq!(removed.state, DownloadState::Removed);
    assert!(removed.delete_library_copy);
    assert!(s.download_files(old).unwrap()[0].placed.is_some());
    // Its placed path is still Nimbus's until then.
    s.download_set_files(again.id, two_files()).unwrap();
    assert!(matches!(
        s.download_intend_placement(
            again.id,
            0,
            Path::new("Example Series/Example Series v01.cbz")
        ),
        Err(Error::Invalid(_))
    ));

    assert!(s.download_purge(old).unwrap());
    assert_eq!(
        s.download(again.id).unwrap().unwrap().state,
        DownloadState::Metadata
    );
    assert_eq!(s.download_files(again.id).unwrap().len(), 3);
    place(s, again.id, 0, "Example Series/Example Series v01.cbz");
}

#[test]
fn the_folders_the_app_created_are_recorded() {
    let fx = Fixture::new();
    let s = &fx.store;
    let (root, other) = (common::abs("/srv/Manga"), common::abs("/srv/Other"));
    let (root, other) = (root.as_path(), other.as_path());
    assert_eq!(
        s.download_folders_created(MediaKind::Manga, root).unwrap(),
        Vec::<PathBuf>::new()
    );
    s.download_folder_created(MediaKind::Manga, root, Path::new("Example Series"), at(1))
        .unwrap();
    s.download_folder_created(MediaKind::Manga, root, Path::new("./Example Series"), at(2))
        .unwrap();
    s.download_folder_created(MediaKind::Manga, root, Path::new("Another Example"), at(3))
        .unwrap();
    assert_eq!(
        s.download_folders_created(MediaKind::Manga, root).unwrap(),
        [
            PathBuf::from("Another Example"),
            PathBuf::from("Example Series")
        ]
    );
    assert_eq!(
        s.download_folders_created(MediaKind::Anime, root).unwrap(),
        Vec::<PathBuf>::new()
    );
    for bad in ["../outside", "/abs", ""] {
        assert!(matches!(
            s.download_folder_created(MediaKind::Manga, root, Path::new(bad), at(4)),
            Err(Error::Invalid(_))
        ));
    }
    assert!(
        s.download_folder_forget(MediaKind::Manga, root, Path::new("Example Series"))
            .unwrap()
    );
    assert!(
        !s.download_folder_forget(MediaKind::Manga, root, Path::new("Example Series"))
            .unwrap()
    );
    assert_eq!(
        s.download_folders_created(MediaKind::Manga, root).unwrap(),
        [PathBuf::from("Another Example")]
    );
    // Each root keeps its own.
    assert_eq!(
        s.download_folders_created(MediaKind::Manga, other).unwrap(),
        Vec::<PathBuf>::new()
    );
    assert!(
        !s.download_folder_forget(MediaKind::Manga, other, Path::new("Another Example"))
            .unwrap()
    );
    assert!(matches!(
        s.download_folder_created(
            MediaKind::Manga,
            Path::new("relative"),
            Path::new("x"),
            at(5)
        ),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn the_library_root_is_set_once() {
    let fx = Fixture::new();
    let id = add(&fx.store, &torrent(40), two_files());
    assert_eq!(fx.store.download(id).unwrap().unwrap().library_root, None);
    let first = fx
        .store
        .download_set_library_root(id, &common::abs("/srv/Manga/"))
        .unwrap();
    assert_eq!(first, common::abs("/srv/Manga"));
    // A later setting never moves what was placed.
    let again = fx
        .store
        .download_set_library_root(id, &common::abs("/srv/Other"))
        .unwrap();
    assert_eq!(again, common::abs("/srv/Manga"));
    assert_eq!(
        fx.store
            .download(id)
            .unwrap()
            .unwrap()
            .library_root
            .as_deref(),
        Some(common::abs("/srv/Manga").as_path())
    );
    assert!(matches!(
        fx.store
            .download_set_library_root(id, Path::new("relative")),
        Err(Error::Invalid(_))
    ));
    fx.store.download_remove(id, true).unwrap();
    assert!(matches!(
        fx.store
            .download_set_library_root(id, &common::abs("/srv/Manga")),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn the_work_is_linked_after_the_rescan() {
    let fx = Fixture::new();
    let folder = fx.dir.path().join("Manga");
    fx.store
        .upsert_library(
            library(
                &folder,
                vec![work(
                    "Example Series",
                    "Example Series",
                    vec![chapter("Example Series v01.cbz", None, "v01")],
                )],
            ),
            at(10),
        )
        .unwrap();
    let work_id = fx.store.works(None).unwrap()[0].id;
    let id = add(&fx.store, &torrent(8), two_files());
    fx.store.download_set_work(id, work_id).unwrap();
    assert_eq!(fx.store.download(id).unwrap().unwrap().work, Some(work_id));
    assert!(matches!(
        fx.store.download_set_work(id, WorkId::from_raw(999)),
        Err(Error::NotFound { what: "work", .. })
    ));
}

#[test]
fn removal_is_final_and_purge_needs_it() {
    let fx = Fixture::new();
    let s = &fx.store;
    let id = add(s, &torrent(9), two_files());
    assert!(matches!(s.download_purge(id), Err(Error::Invalid(_))));
    s.download_set_state(id, DownloadState::Failed, Some("disk full"), at(2))
        .unwrap();

    s.download_remove(id, false).unwrap();
    let d = s.download(id).unwrap().unwrap();
    assert_eq!(d.state, DownloadState::Removed);
    assert_eq!(d.error, None);
    assert!(!d.delete_library_copy);
    // Asking again to delete the files too wins; asking to keep them
    // afterwards does not undo it.
    s.download_remove(id, true).unwrap();
    s.download_remove(id, false).unwrap();
    assert!(s.download(id).unwrap().unwrap().delete_library_copy);

    for result in [
        s.download_set_state(id, DownloadState::Queued, None, at(3)),
        s.download_record_transfer(id, 1, 1),
        s.download_set_seed_until(id, None),
        s.download_set_torrent(id, b"d1:ae".to_vec()),
        s.download_set_files(id, Vec::new()),
        s.download_mark_file(id, 0, Placement::Unreadable),
        s.download_intend_placement(id, 0, Path::new("a.cbz")),
        s.download_drop_intent(id, 0).map(|_| ()),
    ] {
        assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
    }

    assert!(s.download_purge(id).unwrap());
    assert!(!s.download_purge(id).unwrap(), "already gone");
    assert_eq!(s.download(id).unwrap(), None);
    assert_eq!(s.download_files(id).unwrap().len(), 0);
    assert!(matches!(
        s.download_remove(id, false),
        Err(Error::NotFound { .. })
    ));
    // Purged, the torrent can be added again.
    assert!(s.download_add(&torrent(9), Vec::new()).unwrap().created);
}

#[test]
fn downloads_survive_reopening_in_order() {
    let fx = Fixture::new();
    let mut later = magnet(10);
    later.added_at = at(5_000);
    let second = add(&fx.store, &later, Vec::new());
    let first = add(&fx.store, &torrent(11), two_files());
    fx.store.download_record_transfer(first, 7, 3).unwrap();
    let path = fx.db_path();
    drop(fx.store);

    let store = Store::open(&path).unwrap();
    let all = store.downloads().unwrap();
    let ids: Vec<_> = all.iter().map(|d| d.id).collect();
    assert_eq!(ids, [first, second], "oldest first");
    assert_eq!((all[0].downloaded, all[0].uploaded), (7, 3));
    assert_eq!(store.download_files(first).unwrap().len(), 3);
}

#[test]
fn two_downloads_of_one_kind_never_claim_the_same_placed_file() {
    let fx = Fixture::new();
    let s = &fx.store;
    let path = "Example Series/Example Series v01.cbz";
    let first = add(s, &torrent(12), two_files());
    let second = add(s, &torrent(13), two_files());
    place(s, first, 0, path);
    // Neither another file of the same download nor another download
    // may claim it: deleting one library copy would take the other's.
    assert!(matches!(
        s.download_intend_placement(first, 1, Path::new(path)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_intend_placement(second, 0, Path::new(path)),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        s.download_files(second).unwrap()[0].status,
        FileStatus::Pending
    );

    // Anime has its own folder, so the same relative path is another file.
    let mut anime = torrent(14);
    anime.kind = MediaKind::Anime;
    let episodes = two_files()
        .into_iter()
        .map(|f| NewFile { volumes: None, ..f })
        .collect();
    let third = add(s, &anime, episodes);
    assert_eq!(s.download(third).unwrap().unwrap().kind, MediaKind::Anime);
    place(s, third, 0, path);

    // Linux file names are case-sensitive: another spelling is another
    // file, compared as exact bytes.
    place(s, second, 1, "example series/example series v01.cbz");

    // Once the first download is purged, its path is free again.
    s.download_remove(first, false).unwrap();
    s.download_purge(first).unwrap();
    place(s, second, 0, path);
}

#[test]
fn a_link_conflict_is_kept_until_cleared() {
    let fx = Fixture::new();
    let id = add(&fx.store, &torrent(41), two_files());
    let stored = |fx: &Fixture| fx.store.download(id).unwrap().unwrap().link_conflict;
    assert!(!stored(&fx), "none at first");
    fx.store.download_set_link_conflict(id, true).unwrap();
    assert!(stored(&fx));
    fx.store.download_set_link_conflict(id, false).unwrap();
    assert!(!stored(&fx));
    fx.store.download_remove(id, false).unwrap();
    assert!(matches!(
        fx.store.download_set_link_conflict(id, true),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        fx.store
            .download_set_link_conflict(DownloadId::from_raw(99), true),
        Err(Error::NotFound { .. })
    ));
}
