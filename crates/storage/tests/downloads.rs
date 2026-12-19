// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads and their files, with fictional torrents only.

mod common;

use std::path::PathBuf;

use common::{Fixture, at, chapter, library, work};
use domain::download::{
    DownloadSource, DownloadState, DownloadTarget, FileStatus, InfoHash, NewDownload, NewFile,
    Placement, VolumeRange,
};
use domain::ids::{DownloadId, WorkId};
use domain::library::{MediaKind, Number};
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
        added_at: at(1_000),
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
    }
}

fn two_files() -> Vec<NewFile> {
    vec![
        file(0, "Example Series/v01.cbz", 100, true),
        file(1, "Example Series/v02.cbz", 50, true),
        file(2, "Example Series/extra.txt", 7, false),
    ]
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
    assert!(files.iter().all(|f| f.placed_path.is_none()));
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
    let mut d = torrent(4);
    d.release_title = "x".repeat(513);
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
        (0..10_001).map(|i| file(i, "a.cbz", 1, false)).collect(),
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
    s.download_mark_file(
        id,
        0,
        Placement::Placed("Example Series/Example Series v01.cbz".into()),
    )
    .unwrap();
    s.download_mark_file(id, 1, Placement::Unreadable).unwrap();
    let files = s.download_files(id).unwrap();
    assert_eq!(files[0].status, FileStatus::Placed);
    assert_eq!(
        files[0].placed_path.as_deref(),
        Some(std::path::Path::new(
            "Example Series/Example Series v01.cbz"
        ))
    );
    assert_eq!(files[1].status, FileStatus::Unreadable);
    assert_eq!(files[1].placed_path, None);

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
        s.download_mark_file(id, 1, Placement::Placed("../x.cbz".into())),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_set_files(id, two_files()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(s.download_files(id).unwrap(), files, "nothing changed");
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
    let path = || Placement::Placed("Example Series/Example Series v01.cbz".into());
    let first = add(s, &torrent(12), two_files());
    let second = add(s, &torrent(13), two_files());
    s.download_mark_file(first, 0, path()).unwrap();
    // Recording it again for the same file is harmless.
    s.download_mark_file(first, 0, path()).unwrap();
    // Neither another file of the same download nor another download
    // may claim it: deleting one library copy would take the other's.
    assert!(matches!(
        s.download_mark_file(first, 1, path()),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.download_mark_file(second, 0, path()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        s.download_files(second).unwrap()[0].status,
        FileStatus::Pending
    );

    // Anime has its own folder, so the same relative path is another file.
    let mut anime = torrent(14);
    anime.kind = MediaKind::Anime;
    let third = add(s, &anime, two_files());
    assert_eq!(s.download(third).unwrap().unwrap().kind, MediaKind::Anime);
    s.download_mark_file(third, 0, path()).unwrap();

    // Once the first download is purged, its path is free again.
    s.download_remove(first, false).unwrap();
    s.download_purge(first).unwrap();
    s.download_mark_file(second, 0, path()).unwrap();
}
