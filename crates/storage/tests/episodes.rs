// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Episodes: scanned video files, playback, the handover from a download
//! to the library, the stream cache and track choices. Fictional data
//! only.

mod common;

use std::path::PathBuf;

use common::{Fixture, at, chapter, hash, library, sample};
use domain::download::{
    AnimeFile, CacheEntry, DownloadPurpose, DownloadSource, DownloadState, FileRole, InfoHash,
    NewDownload, NewFile, PlacedFile, Placement,
};
use domain::episode::{EpisodeNumber, EpisodeRange, PlaybackPosition, Season, Watched};
use domain::ids::{ChapterId, DownloadId, WorkId};
use domain::library::{
    Companion, CompanionRole, HashScheme, MediaKind, ScannedChapter, ScannedVideo, ScannedWork,
};
use domain::outbox::ProgressUpdate;
use domain::playback::{EpisodeProgress, TrackChoice, TrackPrefs, TrackPrefsOwner};
use domain::tracker::{RemoteId, TrackerKey};
use proptest::prelude::*;
use storage::{Error, Queue, Store};

const ROOT: &str = "/anime";
const SHOW: &str = "Example Show";

fn position(position: u64, duration: u64) -> PlaybackPosition {
    PlaybackPosition::from_millis(position, duration).unwrap()
}

fn played(pos: Option<u64>, watched: Option<i64>, when: i64) -> EpisodeProgress {
    EpisodeProgress {
        position: pos.map(|p| position(p, 1_440_000)),
        played_ms: None,
        watched: watched.map(|w| Watched { at: at(w) }),
        updated_at: at(when),
    }
}

fn episode_path(n: u32) -> PathBuf {
    PathBuf::from(format!("{SHOW}/{SHOW} - {n:02}.mkv"))
}

/// An episode file as the scanner reports it.
fn episode(n: u32, companions: Vec<Companion>) -> ScannedChapter {
    let mut c = chapter(
        episode_path(n).to_str().unwrap(),
        Some(&n.to_string()),
        &format!("show-{n}"),
    );
    c.video = Some(ScannedVideo {
        season: Some(Season::new(1)),
        companions,
    });
    c
}

fn subtitle(n: u32, language: &str) -> Companion {
    Companion {
        path: PathBuf::from(format!("{SHOW}/{SHOW} - {n:02}.{language}.ass")),
        role: CompanionRole::Subtitle,
        language: Some(language.to_owned()),
        label: Some("Full Subtitles".to_owned()),
    }
}

fn show(chapters: Vec<ScannedChapter>) -> ScannedWork {
    ScannedWork {
        path: PathBuf::from(SHOW),
        title: SHOW.to_owned(),
        kind: MediaKind::Anime,
        chapters,
    }
}

/// Scans the anime folder with `chapters`; returns the show and its
/// chapters by path.
fn scan(store: &Store, chapters: Vec<ScannedChapter>) -> (WorkId, Vec<(PathBuf, ChapterId)>) {
    store
        .upsert_library(library(&common::abs(ROOT), vec![show(chapters)]), at(5))
        .unwrap();
    let work = store
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.kind == MediaKind::Anime)
        .unwrap()
        .id;
    let chapters = store
        .chapters(work)
        .unwrap()
        .into_iter()
        .map(|c| (c.file.path, c.id))
        .collect();
    (work, chapters)
}

fn anime(role: FileRole, companion_of: Option<u32>, episode: Option<u32>) -> AnimeFile {
    AnimeFile {
        role,
        companion_of,
        season: Some(Season::new(1)),
        episodes: episode.map(|n| EpisodeRange::single(EpisodeNumber::whole(n).unwrap())),
    }
}

fn new_download(seed: u8, kind: MediaKind, purpose: DownloadPurpose) -> NewDownload {
    NewDownload {
        info_hash: InfoHash::V1([seed; 20]),
        kind,
        name: "Example Show 01-02".into(),
        source: DownloadSource::Torrent(b"d4:infod4:name1:aee".to_vec()),
        feed: None,
        release_title: "[Group A] Example Show 01-02".into(),
        target: None,
        work: None,
        work_title: Some(SHOW.into()),
        added_at: at(100 + i64::from(seed)),
        purpose,
    }
}

/// Two episodes, each with its subtitles, and a font; episode 2 and its
/// subtitles are not selected.
fn batch() -> Vec<NewFile> {
    let file = |index: u32, path: &str, size: u64, selected: bool, anime: AnimeFile| NewFile {
        index,
        rel_path: PathBuf::from(path),
        size,
        selected,
        volumes: None,
        anime: Some(anime),
    };
    vec![
        // Companions first, so the store has to put videos before them.
        file(
            1,
            "b/01.ass",
            10,
            true,
            anime(FileRole::Subtitle, Some(0), Some(1)),
        ),
        file(
            0,
            "b/01.mkv",
            1_000,
            true,
            anime(FileRole::Video, None, Some(1)),
        ),
        file(
            2,
            "b/02.mkv",
            2_000,
            false,
            anime(FileRole::Video, None, Some(2)),
        ),
        file(
            3,
            "b/02.ass",
            20,
            false,
            anime(FileRole::Subtitle, Some(2), Some(2)),
        ),
        file(
            4,
            "b/font.ttf",
            5,
            true,
            anime(FileRole::Font, Some(0), None),
        ),
    ]
}

fn add(store: &Store, seed: u8, purpose: DownloadPurpose) -> DownloadId {
    let added = store
        .download_add(&new_download(seed, MediaKind::Anime, purpose), batch())
        .unwrap();
    assert!(added.created);
    added.id
}

/// Places file 0 of `id` at episode 1's path in the library, as the
/// placement service does.
fn place_episode(store: &Store, id: DownloadId) {
    store
        .download_set_library_root(id, &common::abs(ROOT))
        .unwrap();
    store
        .download_intend_placement(id, 0, &episode_path(1))
        .unwrap();
    store
        .download_mark_file(
            id,
            0,
            Placement::Placed(PlacedFile {
                path: episode_path(1),
                modified: at(50),
                hash: hash("whole-1"),
            }),
        )
        .unwrap();
}

#[test]
fn a_scanned_episode_keeps_its_scheme_season_and_companions() {
    let f = Fixture::new();
    let (_, chapters) = scan(&f.store, vec![episode(1, vec![subtitle(1, "eng")])]);
    let (_, ep1) = chapters[0];
    let extras = f.store.chapter_extras(ep1).unwrap().unwrap();
    assert_eq!(extras.hash_scheme, HashScheme::Partial);
    assert_eq!(extras.season, Some(Season::new(1)));
    assert_eq!(extras.companions, [subtitle(1, "eng")]);

    // The same scan again changes nothing.
    let again = f
        .store
        .upsert_library(
            library(
                &common::abs(ROOT),
                vec![show(vec![episode(1, vec![subtitle(1, "eng")])])],
            ),
            at(6),
        )
        .unwrap();
    assert!(again.is_unchanged(), "{again:?}");

    // Another subtitle file is a change of the chapter, which keeps its id.
    let report = f
        .store
        .upsert_library(
            library(
                &common::abs(ROOT),
                vec![show(vec![episode(
                    1,
                    vec![subtitle(1, "spa"), subtitle(1, "eng")],
                )])],
            ),
            at(7),
        )
        .unwrap();
    assert_eq!(report.chapters_changed, 1);
    let extras = f.store.chapter_extras(ep1).unwrap().unwrap();
    assert_eq!(
        extras.companions,
        [subtitle(1, "eng"), subtitle(1, "spa")],
        "by path"
    );

    // A manga chapter hashed whole files, as every chapter did before.
    f.store
        .upsert_library(sample(&common::abs("/lib")), at(8))
        .unwrap();
    let manga = f.store.works(None).unwrap();
    let manga = manga.iter().find(|w| w.kind == MediaKind::Manga).unwrap();
    let ch = f.store.chapters(manga.id).unwrap()[0].id;
    let extras = f.store.chapter_extras(ch).unwrap().unwrap();
    assert_eq!(extras.hash_scheme, HashScheme::Whole);
    assert_eq!(extras.companions, []);
    assert_eq!(extras.season, None);
    assert_eq!(
        f.store.chapter_extras(ChapterId::from_raw(999)).unwrap(),
        None
    );
}

#[test]
fn a_hash_names_content_only_under_its_scheme() {
    let f = Fixture::new();
    let (_, chapters) = scan(&f.store, vec![episode(1, vec![])]);
    let (_, ep1) = chapters[0];
    // The same digest under the other scheme, at another path, is not the
    // same file: it is a new chapter, and the old one goes missing.
    let mut whole = episode(1, vec![]);
    whole.video = None;
    whole.file.path = PathBuf::from(format!("{SHOW}/renamed.mkv"));
    let report = f
        .store
        .upsert_library(library(&common::abs(ROOT), vec![show(vec![whole])]), at(9))
        .unwrap();
    assert_eq!((report.chapters_added, report.chapters_missing), (1, 1));
    assert!(
        f.store
            .chapter(ep1)
            .unwrap()
            .unwrap()
            .missing_since
            .is_some()
    );
    // Under its own scheme a renamed file keeps its record.
    let mut moved = episode(1, vec![]);
    moved.file.path = PathBuf::from(format!("{SHOW}/moved.mkv"));
    let report = f
        .store
        .upsert_library(library(&common::abs(ROOT), vec![show(vec![moved])]), at(10))
        .unwrap();
    assert_eq!(report.chapters_moved, 1);
    assert!(
        f.store
            .chapter(ep1)
            .unwrap()
            .unwrap()
            .missing_since
            .is_none()
    );
}

#[test]
fn a_scan_refuses_companions_it_cannot_store() {
    let f = Fixture::new();
    let bad = |companion: Companion| {
        let result = f.store.upsert_library(
            library(
                &common::abs(ROOT),
                vec![show(vec![episode(1, vec![companion])])],
            ),
            at(5),
        );
        assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
    };
    let good = subtitle(1, "eng");
    bad(Companion {
        language: Some(String::new()),
        ..good.clone()
    });
    bad(Companion {
        language: Some("a".repeat(17)),
        ..good.clone()
    });
    bad(Companion {
        label: Some("a\u{202e}b".into()),
        ..good.clone()
    });
    bad(Companion {
        label: Some("l".repeat(129)),
        ..good.clone()
    });
    bad(Companion {
        path: PathBuf::from("../outside.ass"),
        ..good.clone()
    });
    let twice = f.store.upsert_library(
        library(
            &common::abs(ROOT),
            vec![show(vec![episode(
                1,
                vec![
                    good.clone(),
                    Companion {
                        path: PathBuf::from(format!("{SHOW}/./{SHOW} - 01.eng.ass")),
                        ..good.clone()
                    },
                ],
            )])],
        ),
        at(5),
    );
    assert!(matches!(twice, Err(Error::Invalid(_))), "{twice:?}");
    assert!(
        f.store.works(None).unwrap().is_empty(),
        "nothing was written"
    );
    // At the edges, it is kept.
    f.store
        .upsert_library(
            library(
                &common::abs(ROOT),
                vec![show(vec![episode(
                    1,
                    vec![Companion {
                        language: Some("a".repeat(16)),
                        label: Some("l".repeat(128)),
                        ..good
                    }],
                )])],
            ),
            at(5),
        )
        .unwrap();
}

#[test]
fn playback_of_an_episode_merges_and_never_unwatches() {
    let f = Fixture::new();
    let (work, chapters) = scan(&f.store, vec![episode(1, vec![]), episode(2, vec![])]);
    let (ep1, ep2) = (chapters[0].1, chapters[1].1);
    assert_eq!(f.store.episode_progress(ep1).unwrap(), None);

    let (changed, queued) = f
        .store
        .record_playback(ep1, played(Some(10_000), None, 10), None)
        .unwrap();
    assert!(changed);
    assert_eq!(queued, None);
    assert_eq!(
        f.store.episode_progress(ep1).unwrap(),
        Some(played(Some(10_000), None, 10))
    );
    // The same write again changes nothing.
    assert!(
        !f.store
            .record_playback(ep1, played(Some(10_000), None, 10), None)
            .unwrap()
            .0
    );

    // Watched, then a later position before the end: still watched.
    f.store
        .record_playback(ep1, played(Some(1_300_000), Some(20), 20), None)
        .unwrap();
    f.store
        .record_playback(ep1, played(Some(5_000), None, 30), None)
        .unwrap();
    assert_eq!(
        f.store.episode_progress(ep1).unwrap(),
        Some(played(Some(5_000), Some(20), 30))
    );
    // An older write keeps the newer position.
    f.store
        .record_playback(ep1, played(Some(9_000), None, 25), None)
        .unwrap();
    assert_eq!(
        f.store.episode_progress(ep1).unwrap().unwrap().position,
        Some(position(5_000, 1_440_000))
    );

    // The work counts it as a finished chapter, so sync sends it.
    let progress = f.store.work_progress(work).unwrap();
    assert_eq!(progress.chapters_completed, 1);
    assert_eq!(
        progress.highest_completed,
        EpisodeNumber::whole(1).map(EpisodeNumber::number)
    );
    assert_eq!(
        f.store.highest_completed_since(work, at(20)).unwrap(),
        EpisodeNumber::whole(1).map(EpisodeNumber::number)
    );
    assert_eq!(f.store.highest_completed_since(work, at(21)).unwrap(), None);

    // A tracker update is queued with the write that changed something.
    let tracker = TrackerKey::new("example").unwrap();
    let queue = Queue {
        tracker: tracker.clone(),
        owner: None,
        update: ProgressUpdate {
            chapters: 2,
            volumes: None,
            status: None,
        },
        target: None,
    };
    let (changed, queued) = f
        .store
        .record_playback(
            ep2,
            played(Some(1_400_000), Some(40), 40),
            Some(queue.clone()),
        )
        .unwrap();
    assert!(changed);
    assert!(queued.unwrap().applied);
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].update.chapters, 2);
    let (changed, queued) = f
        .store
        .record_playback(ep2, played(Some(1_400_000), Some(40), 40), Some(queue))
        .unwrap();
    assert!(!changed);
    assert_eq!(queued, None, "nothing changed, nothing queued");

    // Marking it unwatched is a deliberate act, through set_progress; the
    // position stays.
    f.store
        .set_progress(
            ep2,
            domain::progress::ChapterProgress {
                page: 0,
                completed: false,
                updated_at: at(50),
            },
        )
        .unwrap();
    let after = f.store.episode_progress(ep2).unwrap().unwrap();
    assert_eq!(after.watched, None);
    assert_eq!(after.position, Some(position(1_400_000, 1_440_000)));
}

/// [`played`] with `credit` milliseconds of real played time.
fn credited(pos: u64, credit: u32, when: i64) -> EpisodeProgress {
    EpisodeProgress {
        played_ms: Some(credit),
        ..played(Some(pos), None, when)
    }
}

#[test]
fn played_time_only_grows_and_a_saved_position_is_no_credit() {
    let f = Fixture::new();
    let (_, chapters) = scan(&f.store, vec![episode(1, vec![])]);
    let ep1 = chapters[0].1;
    f.store
        .record_playback(ep1, credited(600_000, 590_000, 10), None)
        .unwrap();
    // A later session that resumed at 10 minutes and played 30 s more
    // reports less credit than the first: the larger stays, the newer
    // position wins.
    f.store
        .record_playback(ep1, credited(630_000, 30_000, 20), None)
        .unwrap();
    let stored = f.store.episode_progress(ep1).unwrap().unwrap();
    assert_eq!(stored.played_ms, Some(590_000));
    assert_eq!(stored.position, Some(position(630_000, 1_440_000)));
    // A write without played time keeps it, and one past the duration
    // is held to it.
    f.store
        .record_playback(ep1, played(Some(700_000), None, 30), None)
        .unwrap();
    assert_eq!(
        f.store.episode_progress(ep1).unwrap().unwrap().played_ms,
        Some(590_000)
    );
    f.store
        .record_playback(ep1, credited(1_440_000, 2_000_000, 40), None)
        .unwrap();
    assert_eq!(
        f.store.episode_progress(ep1).unwrap().unwrap().played_ms,
        Some(1_440_000)
    );
    // The same write again changes nothing, though it asked for more.
    assert!(
        !f.store
            .record_playback(ep1, credited(1_440_000, 2_000_000, 40), None)
            .unwrap()
            .0
    );
    // A first write past the duration is held too.
    let (_, chapters) = scan(&f.store, vec![episode(1, vec![]), episode(2, vec![])]);
    let ep2 = chapters[1].1;
    f.store
        .record_playback(ep2, credited(1_000, 9_000_000, 50), None)
        .unwrap();
    assert_eq!(
        f.store.episode_progress(ep2).unwrap().unwrap().played_ms,
        Some(1_440_000)
    );
}

#[test]
fn watched_episodes_carry_their_numbers_and_seasons() {
    let f = Fixture::new();
    let mut second = episode(3, vec![]);
    second.video = Some(ScannedVideo {
        season: Some(Season::new(2)),
        companions: vec![],
    });
    let (work, chapters) = scan(
        &f.store,
        vec![episode(1, vec![]), episode(2, vec![]), second],
    );
    let (ep1, ep2, ep3) = (chapters[0].1, chapters[1].1, chapters[2].1);
    let one = f.store.episode(ep1).unwrap().unwrap();
    assert_eq!(one.work, work);
    assert_eq!(
        one.number,
        EpisodeNumber::whole(1).map(EpisodeNumber::number)
    );
    assert_eq!(one.season, Some(Season::new(1)));
    assert_eq!(
        f.store.episode_seasons(work).unwrap(),
        [Season::new(1), Season::new(2)]
    );
    assert_eq!(f.store.episode(ChapterId::from_raw(999)).unwrap(), None);
    assert_eq!(f.store.watched_episodes(work, None).unwrap(), []);

    f.store
        .record_playback(ep1, played(Some(1_300_000), Some(20), 20), None)
        .unwrap();
    f.store
        .record_playback(ep2, played(Some(5_000), None, 25), None)
        .unwrap();
    f.store
        .record_playback(ep3, played(Some(1_300_000), Some(30), 30), None)
        .unwrap();
    let all: Vec<ChapterId> = f
        .store
        .watched_episodes(work, None)
        .unwrap()
        .iter()
        .map(|e| e.chapter)
        .collect();
    assert_eq!(all, [ep1, ep3], "only the watched ones");
    let since = f.store.watched_episodes(work, Some(at(21))).unwrap();
    assert_eq!(since.len(), 1);
    assert_eq!(since[0].chapter, ep3);
    assert_eq!(since[0].season, Some(Season::new(2)));
    assert_eq!(
        f.store.watched_episodes(work, Some(at(30))).unwrap().len(),
        1
    );
    assert_eq!(f.store.watched_episodes(work, Some(at(31))).unwrap(), []);

    // A manga chapter is no episode.
    f.store
        .upsert_library(sample(&common::abs("/lib")), at(1))
        .unwrap();
    let manga = f
        .store
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.kind == MediaKind::Manga)
        .unwrap()
        .id;
    let ch = f.store.chapters(manga).unwrap()[0].id;
    assert_eq!(f.store.episode(ch).unwrap(), None);
    assert_eq!(f.store.watched_episodes(manga, None).unwrap(), []);
}

#[test]
fn a_watched_episode_may_queue_for_another_entry() {
    let f = Fixture::new();
    let (work, chapters) = scan(&f.store, vec![episode(1, vec![]), episode(2, vec![])]);
    let tracker = TrackerKey::new("example").unwrap();
    let update = |chapters| ProgressUpdate {
        chapters,
        volumes: None,
        status: None,
    };
    let sequel = domain::outbox::OutboxTarget::Remote {
        kind: MediaKind::Anime,
        id: RemoteId::new("20").unwrap(),
    };
    let queue = |target, chapters| Queue {
        tracker: tracker.clone(),
        owner: None,
        update: update(chapters),
        target,
    };
    f.store
        .record_playback(
            chapters[0].1,
            played(Some(1_300_000), Some(20), 20),
            Some(queue(Some(sequel.clone()), 1)),
        )
        .unwrap();
    f.store
        .record_playback(
            chapters[1].1,
            played(Some(1_300_000), Some(30), 30),
            Some(queue(Some(domain::outbox::OutboxTarget::Work(work)), 2)),
        )
        .unwrap();
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].target, sequel);
    assert!(!pending[0].adds, "a progress change, never an add");
    assert_eq!(pending[0].update, update(1));
    assert_eq!(pending[1].work(), Some(work));
    // A work that does not exist is refused, and nothing is written.
    let missing = Some(domain::outbox::OutboxTarget::Work(WorkId::from_raw(999)));
    assert!(matches!(
        f.store.record_playback(
            chapters[0].1,
            played(Some(1), None, 40),
            Some(queue(missing, 3))
        ),
        Err(Error::NotFound { .. })
    ));
    assert_eq!(
        f.store
            .episode_progress(chapters[0].1)
            .unwrap()
            .unwrap()
            .updated_at,
        at(20)
    );
}

#[test]
fn playback_is_for_episodes_only() {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(&common::abs("/lib")), at(1))
        .unwrap();
    let manga = f.store.works(None).unwrap()[0].id;
    let ch = f.store.chapters(manga).unwrap()[0].id;
    assert!(matches!(
        f.store.record_playback(ch, played(Some(1), None, 1), None),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        f.store
            .record_playback(ChapterId::from_raw(999), played(Some(1), None, 1), None),
        Err(Error::NotFound {
            what: "chapter",
            ..
        })
    ));
}

#[test]
fn an_anime_download_keeps_what_the_parser_read_of_its_files() {
    let f = Fixture::new();
    let id = add(&f.store, 1, DownloadPurpose::Download);
    let d = f.store.download(id).unwrap().unwrap();
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(d.selected_bytes, 1_015);
    let files = f.store.download_files(id).unwrap();
    let expected: Vec<_> = {
        let mut b = batch();
        b.sort_by_key(|f| f.index);
        b.into_iter().map(|f| (f.index, f.anime)).collect()
    };
    let stored: Vec<_> = files.iter().map(|f| (f.index, f.anime)).collect();
    assert_eq!(stored, expected);
    assert!(
        files
            .iter()
            .all(|f| f.playback.is_none() && f.last_played_at.is_none())
    );
    assert!(files.iter().all(|f| f.volumes.is_none()));
}

#[test]
fn a_file_list_is_refused_when_its_fields_are_of_the_other_kind() {
    let f = Fixture::new();
    let refused = |kind: MediaKind, purpose: DownloadPurpose, files: Vec<NewFile>| {
        let result = f.store.download_add(&new_download(9, kind, purpose), files);
        assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
    };
    // A manga file with a role, an anime file with volumes.
    refused(MediaKind::Manga, DownloadPurpose::Download, batch());
    let mut with_volumes = batch();
    with_volumes[1].volumes = Some(domain::download::VolumeRange::single(
        domain::library::Number::whole(1).unwrap(),
    ));
    refused(MediaKind::Anime, DownloadPurpose::Download, with_volumes);
    // A companion of something that is not a video, or that is not there.
    let mut of_subtitle = batch();
    of_subtitle[4].anime = Some(anime(FileRole::Font, Some(1), None));
    refused(MediaKind::Anime, DownloadPurpose::Download, of_subtitle);
    let mut of_nothing = batch();
    of_nothing[4].anime = Some(anime(FileRole::Font, Some(7), None));
    refused(MediaKind::Anime, DownloadPurpose::Download, of_nothing);
    // A video, or another file, as a companion.
    let mut video_of = batch();
    video_of[2].anime = Some(anime(FileRole::Video, Some(0), Some(2)));
    refused(MediaKind::Anime, DownloadPurpose::Download, video_of);
    let mut other_of = batch();
    other_of[4].anime = Some(anime(FileRole::Other, Some(0), None));
    refused(MediaKind::Anime, DownloadPurpose::Download, other_of);
    // Manga is never cached.
    refused(MediaKind::Manga, DownloadPurpose::Cache, Vec::new());
    assert_eq!(f.store.downloads().unwrap(), []);
}

#[test]
fn playback_of_a_file_in_the_engine_is_kept_with_the_file() {
    let f = Fixture::new();
    let id = add(&f.store, 1, DownloadPurpose::Cache);
    assert!(
        f.store
            .download_record_playback(id, 0, played(Some(60_000), None, 200))
            .unwrap()
    );
    assert!(
        !f.store
            .download_record_playback(id, 0, played(Some(60_000), None, 200))
            .unwrap(),
        "the same write changes nothing"
    );
    f.store
        .download_record_playback(id, 0, played(Some(1_300_000), Some(210), 210))
        .unwrap();
    f.store
        .download_record_playback(id, 0, played(Some(2_000), None, 220))
        .unwrap();
    let file = &f.store.download_files(id).unwrap()[0];
    assert_eq!(file.playback, Some(played(Some(2_000), Some(210), 220)));
    assert_eq!(file.last_played_at, Some(at(220)));

    // Only a selected video plays.
    for index in [1, 2, 4] {
        assert!(matches!(
            f.store
                .download_record_playback(id, index, played(Some(1), None, 300)),
            Err(Error::Invalid(_))
        ));
    }
    assert!(matches!(
        f.store
            .download_record_playback(id, 9, played(Some(1), None, 300)),
        Err(Error::NotFound { .. })
    ));
    // A played file list is not replaced, which would lose it.
    assert!(matches!(
        f.store.download_set_files(id, batch()),
        Err(Error::Invalid(_))
    ));
    // A removed download plays no more.
    f.store.download_remove(id, false).unwrap();
    assert!(matches!(
        f.store
            .download_record_playback(id, 0, played(Some(1), None, 300)),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_streamed_episode_queues_its_tracker_update_with_its_playback() {
    let f = Fixture::new();
    let id = add(&f.store, 1, DownloadPurpose::Cache);
    let tracker = TrackerKey::new("example").unwrap();
    let remote = domain::outbox::OutboxTarget::Remote {
        kind: MediaKind::Anime,
        id: RemoteId::new("41").unwrap(),
    };
    let queue = |target| Queue {
        tracker: tracker.clone(),
        owner: None,
        update: ProgressUpdate {
            chapters: 1,
            volumes: None,
            status: None,
        },
        target,
    };
    let watched = played(Some(1_300_000), Some(210), 210);
    let (changed, queued) = f
        .store
        .download_record_playback_and_enqueue(id, 0, watched, Some(queue(Some(remote.clone()))))
        .unwrap();
    assert!(changed);
    assert!(queued.unwrap().applied);
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].target, remote);
    assert_eq!(pending[0].update.chapters, 1);
    assert_eq!(
        f.store.download_files(id).unwrap()[0].playback,
        Some(watched)
    );
    // The same write changes nothing and queues nothing.
    let (changed, queued) = f
        .store
        .download_record_playback_and_enqueue(id, 0, watched, Some(queue(Some(remote))))
        .unwrap();
    assert!(!changed);
    assert_eq!(queued, None);
    // With no target, the download's work; a download of none is refused,
    // and its playback with it.
    let later = played(Some(1_400_000), Some(210), 230);
    assert!(matches!(
        f.store
            .download_record_playback_and_enqueue(id, 0, later, Some(queue(None))),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        f.store.download_files(id).unwrap()[0].playback,
        Some(watched)
    );
}

#[test]
fn played_time_of_a_file_in_the_engine_only_grows() {
    let f = Fixture::new();
    let id = add(&f.store, 1, DownloadPurpose::Cache);
    f.store
        .download_record_playback(id, 0, credited(60_000, 55_000, 200))
        .unwrap();
    f.store
        .download_record_playback(id, 0, credited(70_000, 9_000, 210))
        .unwrap();
    let file = &f.store.download_files(id).unwrap()[0];
    let playback = file.playback.unwrap();
    assert_eq!(playback.played_ms, Some(55_000));
    assert_eq!(playback.position, Some(position(70_000, 1_440_000)));
    f.store
        .download_record_playback(id, 0, credited(70_000, 5_000_000, 220))
        .unwrap();
    assert_eq!(
        f.store.download_files(id).unwrap()[0]
            .playback
            .unwrap()
            .played_ms,
        Some(1_440_000),
        "held to the duration"
    );
}

#[test]
fn another_episode_of_a_cached_batch_is_selected_in_place() {
    let f = Fixture::new();
    let id = add(&f.store, 1, DownloadPurpose::Cache);
    f.store
        .download_record_playback(id, 0, played(Some(1), None, 200))
        .unwrap();
    f.store.download_select_files(id, &[2, 3, 0]).unwrap();
    let files = f.store.download_files(id).unwrap();
    assert!(files.iter().all(|f| f.selected));
    assert!(
        files
            .iter()
            .all(|f| f.status == domain::download::FileStatus::Pending)
    );
    assert_eq!(f.store.download(id).unwrap().unwrap().selected_bytes, 3_035);
    assert!(
        files[0].playback.is_some(),
        "the played file keeps its playback"
    );
    // Selecting again changes nothing.
    f.store.download_select_files(id, &[2]).unwrap();
    assert_eq!(f.store.download(id).unwrap().unwrap().selected_bytes, 3_035);
    assert!(matches!(
        f.store.download_select_files(id, &[9]),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(
        f.store
            .download_select_files(DownloadId::from_raw(99), &[0]),
        Err(Error::NotFound { .. })
    ));
}

#[test]
fn files_added_later_are_recorded_with_what_they_are() {
    let f = Fixture::new();
    // Episode 2 and its subtitles were not chosen: no role recorded.
    let mut files = batch();
    for file in &mut files {
        if matches!(file.index, 2 | 3) {
            file.anime = None;
        }
    }
    let id = f
        .store
        .download_add(
            &new_download(7, MediaKind::Anime, DownloadPurpose::Cache),
            files,
        )
        .unwrap()
        .id;
    // A companion naming a file that is no video: refused, nothing kept.
    assert!(matches!(
        f.store.download_select_anime_files(
            id,
            &[(3, Some(anime(FileRole::Subtitle, Some(2), Some(2))))]
        ),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        f.store
            .download_select_anime_files(id, &[(3, Some(anime(FileRole::Video, Some(0), None)))]),
        Err(Error::Invalid(_))
    ));
    let stored = f.store.download_files(id).unwrap();
    assert!(!stored[3].selected && stored[3].anime.is_none());
    assert_eq!(f.store.download(id).unwrap().unwrap().selected_bytes, 1_015);
    // The companion before its video: recorded after it.
    f.store
        .download_select_anime_files(
            id,
            &[
                (3, Some(anime(FileRole::Subtitle, Some(2), Some(2)))),
                (2, Some(anime(FileRole::Video, None, Some(2)))),
                // One recorded already keeps what it was.
                (0, Some(anime(FileRole::Audio, None, None))),
            ],
        )
        .unwrap();
    let stored = f.store.download_files(id).unwrap();
    assert!(stored.iter().all(|f| f.selected));
    assert_eq!(stored[0].anime, Some(anime(FileRole::Video, None, Some(1))));
    assert_eq!(stored[2].anime, Some(anime(FileRole::Video, None, Some(2))));
    assert_eq!(
        stored[3].anime,
        Some(anime(FileRole::Subtitle, Some(2), Some(2)))
    );
    assert_eq!(f.store.download(id).unwrap().unwrap().selected_bytes, 3_035);
    // A manga download has no roles.
    let manga = f
        .store
        .download_add(
            &new_download(8, MediaKind::Manga, DownloadPurpose::Download),
            vec![NewFile {
                index: 0,
                rel_path: PathBuf::from("v01.cbz"),
                size: 10,
                selected: false,
                volumes: None,
                anime: None,
            }],
        )
        .unwrap()
        .id;
    assert!(matches!(
        f.store
            .download_select_anime_files(manga, &[(0, Some(anime(FileRole::Video, None, None)))]),
        Err(Error::Invalid(_))
    ));
    f.store
        .download_select_anime_files(manga, &[(0, None)])
        .unwrap();
    assert!(f.store.download_files(manga).unwrap()[0].selected);
}

/// Each video of a batch of two seasons is recorded as an episode of
/// its own entry; the latest start that names one wins.
#[test]
fn a_video_keeps_the_entry_it_is_an_episode_of() {
    let f = Fixture::new();
    let mut new = new_download(9, MediaKind::Anime, DownloadPurpose::Cache);
    new.target = Some(domain::download::DownloadTarget {
        tracker: TrackerKey::new("example").unwrap(),
        remote_id: RemoteId::new("101").unwrap(),
    });
    let id = f.store.download_add(&new, batch()).unwrap().id;
    assert_eq!(f.store.download_entries(id).unwrap(), Vec::new());
    let (first, second) = (RemoteId::new("101").unwrap(), RemoteId::new("102").unwrap());
    f.store
        .download_set_entries(id, &[(0, first.clone()), (2, first.clone())])
        .unwrap();
    f.store
        .download_set_entries(id, &[(2, second.clone())])
        .unwrap();
    assert_eq!(
        f.store.download_entries(id).unwrap(),
        vec![(0, first.clone()), (2, second.clone())]
    );
    // Only a video has one, only a file of the torrent, all or nothing.
    assert!(matches!(
        f.store
            .download_set_entries(id, &[(0, second.clone()), (1, second.clone())]),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        f.store.download_set_entries(id, &[(9, second.clone())]),
        Err(Error::NotFound { .. })
    ));
    assert_eq!(f.store.download_entries(id).unwrap()[0], (0, first.clone()));
    // A download picked for no entry has none to name.
    let untargeted = add(&f.store, 10, DownloadPurpose::Cache);
    assert!(matches!(
        f.store
            .download_set_entries(untargeted, &[(0, first.clone())]),
        Err(Error::Invalid(_))
    ));
    // Nor one removed.
    f.store.download_remove(id, false).unwrap();
    assert!(matches!(
        f.store.download_set_entries(id, &[(0, first)]),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_cached_stream_is_never_placed_until_promoted() {
    let f = Fixture::new();
    let id = add(&f.store, 1, DownloadPurpose::Cache);
    assert!(
        f.store
            .download_intend_placement(id, 0, &episode_path(1))
            .is_err()
    );
    assert!(f.store.download_promote(id).unwrap());
    assert!(!f.store.download_promote(id).unwrap(), "once is enough");
    assert_eq!(
        f.store.download(id).unwrap().unwrap().purpose,
        DownloadPurpose::Download
    );
    place_episode(&f.store, id);
    let download = add(&f.store, 2, DownloadPurpose::Download);
    assert!(!f.store.download_promote(download).unwrap());
    assert!(matches!(
        f.store.download_promote(DownloadId::from_raw(99)),
        Err(Error::NotFound { .. })
    ));
    f.store.download_remove(download, false).unwrap();
    assert!(matches!(
        f.store.download_promote(download),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn the_cache_evicts_watched_then_oldest_and_never_the_one_playing() {
    let f = Fixture::new();
    let s = &f.store;
    assert_eq!(s.cache_size().unwrap(), 0);
    assert_eq!(s.cache_to_evict(0, &[]).unwrap(), []);
    // Four cached batches (1 015 selected bytes each) and a download.
    let first = add(s, 1, DownloadPurpose::Cache);
    let second = add(s, 2, DownloadPurpose::Cache);
    let third = add(s, 3, DownloadPurpose::Cache);
    let fourth = add(s, 4, DownloadPurpose::Cache);
    let kept = add(s, 5, DownloadPurpose::Download);
    for (id, got) in [
        (first, 500),
        (second, 5_000),
        (third, 1_000),
        (fourth, 0),
        (kept, 1_015),
    ] {
        s.download_record_transfer(id, got, 0).unwrap();
    }
    assert_eq!(
        s.cache_size().unwrap(),
        500 + 1_015 + 1_000,
        "received bytes, at most the selected ones; downloads are not the cache's"
    );
    // The first was played last at 300 and watched, the second at 250,
    // the third at 400, the fourth never (it was added at 104).
    s.download_record_playback(first, 0, played(Some(1), Some(300), 300))
        .unwrap();
    s.download_record_playback(second, 0, played(Some(1), None, 250))
        .unwrap();
    s.download_record_playback(third, 0, played(Some(1), None, 400))
        .unwrap();
    let entry = |id, bytes, watched, when| CacheEntry {
        id,
        bytes,
        watched,
        last_played_at: at(when),
    };
    assert_eq!(
        s.cache_eviction_order(&[]).unwrap(),
        [
            entry(first, 500, true, 300),
            entry(fourth, 0, false, 104),
            entry(second, 1_015, false, 250),
            entry(third, 1_000, false, 400),
        ]
    );
    // The one playing is never listed.
    assert_eq!(
        s.cache_eviction_order(&[first, third]).unwrap(),
        [
            entry(fourth, 0, false, 104),
            entry(second, 1_015, false, 250)
        ]
    );
    // Just enough is evicted, in that order.
    assert_eq!(s.cache_to_evict(2_515, &[]).unwrap(), []);
    let ids = |v: Vec<CacheEntry>| v.into_iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(ids(s.cache_to_evict(2_514, &[]).unwrap()), [first]);
    assert_eq!(ids(s.cache_to_evict(2_015, &[]).unwrap()), [first]);
    assert_eq!(
        ids(s.cache_to_evict(2_014, &[]).unwrap()),
        [first, fourth, second]
    );
    assert_eq!(
        ids(s.cache_to_evict(0, &[third]).unwrap()),
        [first, fourth, second]
    );
    // A batch is watched only when every video it selected is.
    s.download_select_files(third, &[2]).unwrap();
    s.download_record_playback(third, 0, played(Some(1), Some(410), 410))
        .unwrap();
    assert!(!s.cache_eviction_order(&[]).unwrap()[3].watched);
    s.download_record_playback(third, 2, played(Some(1), Some(420), 420))
        .unwrap();
    assert_eq!(
        s.cache_eviction_order(&[]).unwrap()[1],
        entry(third, 1_000, true, 420)
    );
    // Removed or promoted, first download is no longer the cache's.
    s.download_remove(first, false).unwrap();
    assert!(s.download_promote(second).unwrap());
    assert_eq!(ids(s.cache_eviction_order(&[]).unwrap()), [third, fourth]);
    assert_eq!(s.cache_size().unwrap(), 1_000);
}

#[test]
fn placing_a_watched_file_hands_its_playback_to_the_chapter() {
    let f = Fixture::new();
    let s = &f.store;
    let id = add(s, 1, DownloadPurpose::Cache);
    s.download_record_playback(id, 0, played(Some(1_300_000), Some(210), 220))
        .unwrap();
    s.download_promote(id).unwrap();
    place_episode(s, id);
    s.download_set_state(id, DownloadState::Seeding, None, at(230))
        .unwrap();
    let (work, chapters) = scan(s, vec![episode(1, vec![]), episode(2, vec![])]);
    let ep1 = chapters[0].1;
    assert_eq!(s.download_set_work(id, work).unwrap(), 1);
    assert_eq!(
        s.episode_progress(ep1).unwrap(),
        Some(played(Some(1_300_000), Some(210), 220))
    );
    let file = &s.download_files(id).unwrap()[0];
    assert_eq!(file.playback, None, "it moved");
    assert_eq!(
        file.last_played_at,
        Some(at(220)),
        "the cache's record stays"
    );
    assert_eq!(s.work_progress(work).unwrap().chapters_completed, 1);
    // Linking again moves nothing more, and changes nothing.
    assert_eq!(s.download_set_work(id, work).unwrap(), 0);
    assert_eq!(
        s.episode_progress(ep1).unwrap(),
        Some(played(Some(1_300_000), Some(210), 220))
    );
}

#[test]
fn placing_a_played_file_hands_its_played_time_over_too() {
    let f = Fixture::new();
    let s = &f.store;
    let id = add(s, 1, DownloadPurpose::Download);
    s.download_record_playback(id, 0, credited(700_000, 650_000, 220))
        .unwrap();
    place_episode(s, id);
    let (work, chapters) = scan(s, vec![episode(1, vec![])]);
    let ep1 = chapters[0].1;
    // The chapter already had a shorter credit from another copy.
    s.record_playback(ep1, credited(100_000, 90_000, 210), None)
        .unwrap();
    assert_eq!(s.download_set_work(id, work).unwrap(), 1);
    let moved = s.episode_progress(ep1).unwrap().unwrap();
    assert_eq!(moved.played_ms, Some(650_000));
    assert_eq!(moved.position, Some(position(700_000, 1_440_000)));
    assert_eq!(s.download_files(id).unwrap()[0].playback, None, "it moved");
}

#[test]
fn a_file_whose_chapter_is_not_there_keeps_its_playback() {
    let f = Fixture::new();
    let s = &f.store;
    let id = add(s, 1, DownloadPurpose::Download);
    s.download_record_playback(id, 0, played(Some(5_000), None, 220))
        .unwrap();
    place_episode(s, id);
    // The scan has not seen the file yet.
    let (work, _) = scan(s, vec![episode(2, vec![])]);
    assert_eq!(s.download_set_work(id, work).unwrap(), 0);
    assert!(s.download_files(id).unwrap()[0].playback.is_some());
    // Nor does a work in another folder take it.
    s.upsert_library(
        library(
            &common::abs("/elsewhere"),
            vec![show(vec![episode(1, vec![])])],
        ),
        at(6),
    )
    .unwrap();
    let other = s
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.id != work)
        .unwrap()
        .id;
    assert_eq!(s.download_set_work(id, other).unwrap(), 0);
    // Once scanned, it is handed over.
    let (work, chapters) = scan(s, vec![episode(1, vec![]), episode(2, vec![])]);
    assert_eq!(s.download_set_work(id, work).unwrap(), 1);
    let ep1 = chapters
        .iter()
        .find(|(p, _)| *p == episode_path(1))
        .unwrap()
        .1;
    assert_eq!(
        s.episode_progress(ep1).unwrap(),
        Some(played(Some(5_000), None, 220))
    );
}

#[test]
fn track_choices_belong_to_a_work_or_an_entry() {
    let f = Fixture::new();
    let s = &f.store;
    let (work, _) = scan(s, vec![episode(1, vec![])]);
    let local = TrackPrefsOwner::Work(work);
    let remote = TrackPrefsOwner::Remote {
        tracker: TrackerKey::new("example").unwrap(),
        remote_id: RemoteId::new("201").unwrap(),
    };
    assert_eq!(s.track_prefs(&local).unwrap(), None);
    let japanese = TrackPrefs {
        audio: TrackChoice {
            language: Some("jpn".into()),
            name: None,
        },
        subtitle: TrackChoice {
            language: Some("eng".into()),
            name: Some("Signs & Songs".into()),
        },
        subtitles_on: true,
    };
    let dubbed = TrackPrefs {
        audio: TrackChoice {
            language: Some("spa".into()),
            name: Some("Latino".into()),
        },
        subtitle: TrackChoice::default(),
        subtitles_on: false,
    };
    s.set_track_prefs(&local, &japanese, at(1)).unwrap();
    s.set_track_prefs(&remote, &dubbed, at(2)).unwrap();
    assert_eq!(s.track_prefs(&local).unwrap(), Some(japanese.clone()));
    assert_eq!(s.track_prefs(&remote).unwrap(), Some(dubbed.clone()));
    // A newer choice replaces the old one.
    s.set_track_prefs(&local, &dubbed, at(3)).unwrap();
    assert_eq!(s.track_prefs(&local).unwrap(), Some(dubbed.clone()));
    assert_eq!(s.track_prefs(&remote).unwrap(), Some(dubbed.clone()));
    // Another tracker's entry with the same id is another owner.
    let other = TrackPrefsOwner::Remote {
        tracker: TrackerKey::new("other").unwrap(),
        remote_id: RemoteId::new("201").unwrap(),
    };
    assert_eq!(s.track_prefs(&other).unwrap(), None);

    // What cannot be stored is refused.
    let bad = |prefs: TrackPrefs| {
        let result = s.set_track_prefs(&local, &prefs, at(4));
        assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
    };
    let with_audio = |language: Option<&str>, name: Option<&str>| TrackPrefs {
        audio: TrackChoice {
            language: language.map(str::to_owned),
            name: name.map(str::to_owned),
        },
        ..japanese.clone()
    };
    bad(with_audio(Some(""), None));
    bad(with_audio(Some(&"a".repeat(17)), None));
    bad(with_audio(Some("e\u{200b}ng"), None));
    bad(with_audio(None, Some("")));
    bad(with_audio(None, Some(&"n".repeat(129))));
    bad(TrackPrefs {
        subtitle: TrackChoice {
            language: None,
            name: Some("a\nb".into()),
        },
        ..japanese.clone()
    });
    s.set_track_prefs(
        &local,
        &with_audio(Some(&"a".repeat(16)), Some(&"n".repeat(128))),
        at(5),
    )
    .unwrap();
    assert!(matches!(
        s.set_track_prefs(
            &TrackPrefsOwner::Work(WorkId::from_raw(99)),
            &japanese,
            at(6)
        ),
        Err(Error::NotFound { what: "work", .. })
    ));
}

/// What a chapter's progress and a file's playback may hold before a
/// handover.
fn any_progress() -> impl Strategy<Value = Option<EpisodeProgress>> {
    proptest::option::of(
        (
            proptest::option::of(0..=1_440_000u64),
            proptest::option::of(1..=50i64),
            1..=50i64,
            proptest::option::of(0..=2_000_000u32),
        )
            .prop_map(|(position, watched, when, credit)| EpisodeProgress {
                played_ms: credit,
                ..played(position, watched, when)
            }),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Whatever the chapter and the file hold, the handover loses
    /// nothing: the chapter ends watched if either was, at the later
    /// time, with the newer position, and the file keeps nothing to move
    /// twice.
    #[test]
    fn the_handover_never_loses_or_lowers_progress(
        chapter in any_progress(),
        file in any_progress().prop_filter("a position or a watch", |p| {
            p.is_some_and(|p| p.position.is_some() || p.watched.is_some())
        }),
    ) {
        let f = Fixture::new();
        let s = &f.store;
        let file = file.unwrap();
        let id = add(s, 1, DownloadPurpose::Download);
        s.download_record_playback(id, 0, file).unwrap();
        place_episode(s, id);
        let (work, chapters) = scan(s, vec![episode(1, vec![])]);
        let ep1 = chapters[0].1;
        if let Some(chapter) = chapter {
            s.record_playback(ep1, chapter, None).unwrap();
        }
        prop_assert_eq!(s.download_set_work(id, work).unwrap(), 1);
        let after = s.episode_progress(ep1).unwrap().unwrap();
        let expected = chapter.map_or(file, |c| c.merge(file)).clamped();
        prop_assert_eq!(after, expected);
        // Never lower: watched stays watched, at a time no earlier, and
        // played time never shrinks.
        for side in chapter.into_iter().chain([file]) {
            if let Some(w) = side.watched {
                prop_assert!(after.watched.is_some_and(|a| a.at >= w.at));
            }
            prop_assert!(after.played_ms >= side.clamped().played_ms);
            prop_assert!(after.updated_at >= side.updated_at);
        }
        prop_assert_eq!(after.watched.is_some(), s.work_progress(work).unwrap().chapters_completed == 1);
        let moved = &s.download_files(id).unwrap()[0];
        prop_assert_eq!(moved.playback, None);
        prop_assert_eq!(s.download_set_work(id, work).unwrap(), 0);
        prop_assert_eq!(s.episode_progress(ep1).unwrap(), Some(after));
    }

    /// Playback writes in any order end where the merge of all of them
    /// does, for a chapter and a file alike.
    #[test]
    fn playback_writes_merge_in_any_order(
        writes in proptest::collection::vec(any_progress(), 1..6),
    ) {
        let f = Fixture::new();
        let s = &f.store;
        let (_, chapters) = scan(s, vec![episode(1, vec![])]);
        let ep1 = chapters[0].1;
        let id = add(s, 1, DownloadPurpose::Cache);
        let writes: Vec<EpisodeProgress> = writes.into_iter().flatten().collect();
        for w in &writes {
            s.record_playback(ep1, *w, None).unwrap();
            s.download_record_playback(id, 0, *w).unwrap();
        }
        let expected = writes
            .iter()
            .copied()
            .reduce(EpisodeProgress::merge)
            .map(EpisodeProgress::clamped);
        prop_assert_eq!(s.episode_progress(ep1).unwrap(), expected);
        prop_assert_eq!(
            s.download_files(id).unwrap()[0].playback,
            expected.filter(|e| e.position.is_some() || e.watched.is_some())
        );
    }
}
