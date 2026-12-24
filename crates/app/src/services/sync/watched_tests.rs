// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Watched episodes reaching the tracker through the outbox (ADR 0024),
//! against the fake tracker. Fictional data only.

use std::path::PathBuf;

use domain::{
    episode::{PlaybackPosition, Season, Watched},
    ids::ChapterId,
    library::{
        ChapterFile, ContentHash, MediaKind as Kind, Number, ScannedChapter, ScannedLibrary,
        ScannedVideo, ScannedWork,
    },
    playback::EpisodeProgress,
    time::Timestamp,
};
use tracker::{
    ChainEntry, ChainWork, EntryUpdate, Error, ListStatus, MediaFormat, MediaKind, Progress,
    ReleaseStatus, RemoteId, SeasonChain,
    fake::{self, FakeWrite},
};

use super::tests::{Fixture, engine, fixture};
use super::*;

/// The anime the fake lists as Current at 3 of 12 episodes.
const SHOW: &str = "Kite Season";
const SHOW_ID: u64 = 12;
/// Its sequel, listed apart.
const SEQUEL_ID: u64 = 13;

fn episode_file(work: &str, n: u32, season: Option<u32>) -> ScannedChapter {
    let mut hash = [7u8; 32];
    hash[..work.len().min(24)].copy_from_slice(&work.as_bytes()[..work.len().min(24)]);
    hash[30] = u8::try_from(season.unwrap_or(0)).unwrap();
    hash[31] = u8::try_from(n).unwrap();
    ScannedChapter {
        volume: None,
        number: Number::whole(n),
        title: None,
        file: ChapterFile {
            path: PathBuf::from(format!("{work}/{work} - {n:02}.mkv")),
            size: 10,
            modified: Timestamp::from_millis(1),
            hash: ContentHash::from_bytes(hash),
        },
        video: Some(ScannedVideo {
            season: season.map(Season::new),
            companions: Vec::new(),
        }),
    }
}

/// A work of the anime folder: its title and its episodes, by number
/// and season.
type Show<'a> = (&'a str, &'a [(u32, Option<u32>)]);

/// Scans the anime folder holding `shows`; returns each one's chapters
/// in the order its episodes are given.
fn scan_shows(f: &Fixture, shows: &[Show<'_>]) -> Vec<Vec<ChapterId>> {
    f.store
        .upsert_library(
            ScannedLibrary {
                folder: f.dir.path().join("anime"),
                works: shows
                    .iter()
                    .map(|(work, episodes)| ScannedWork {
                        path: PathBuf::from(work),
                        title: (*work).into(),
                        kind: Kind::Anime,
                        chapters: episodes
                            .iter()
                            .map(|(n, season)| episode_file(work, *n, *season))
                            .collect(),
                    })
                    .collect(),
            },
            Timestamp::from_millis(2),
        )
        .unwrap();
    shows
        .iter()
        .map(|(work, episodes)| {
            let id = f
                .store
                .works(None)
                .unwrap()
                .into_iter()
                .find(|w| w.title == *work && w.kind == Kind::Anime)
                .unwrap()
                .id;
            let chapters = f.store.chapters(id).unwrap();
            episodes
                .iter()
                .map(|(n, season)| {
                    let hash = episode_file(work, *n, *season).file.hash;
                    chapters.iter().find(|c| c.file.hash == hash).unwrap().id
                })
                .collect()
        })
        .collect()
}

/// [`scan_shows`] with one work, every episode of `season`.
fn scan_show(f: &Fixture, work: &str, numbers: &[u32], season: Option<u32>) -> Vec<ChapterId> {
    let episodes: Vec<(u32, Option<u32>)> = numbers.iter().map(|n| (*n, season)).collect();
    scan_shows(f, &[(work, &episodes)]).remove(0)
}

/// `offset` ms after the test started: the tracker's entries are dated
/// 2023, and a change older than an entry loses to it.
fn ts(offset: i64) -> Timestamp {
    Timestamp::from_millis(Timestamp::from_system_time(SystemTime::now()).as_millis() + offset)
}

/// Playback `at` ms into the test that reached the watched threshold.
fn watched(at: i64) -> EpisodeProgress {
    EpisodeProgress {
        position: Some(PlaybackPosition::from_millis(1_300_000, 1_440_000).unwrap()),
        played_ms: Some(1_250_000),
        watched: Some(Watched { at: ts(at) }),
        updated_at: ts(at),
    }
}

/// Playback `at` ms into the test, short of the threshold.
fn partway(at: i64) -> EpisodeProgress {
    EpisodeProgress {
        position: Some(PlaybackPosition::from_millis(300_000, 1_440_000).unwrap()),
        played_ms: Some(300_000),
        watched: None,
        updated_at: ts(at),
    }
}

/// The updates the fake was sent, in order.
fn pushed(f: &Fixture) -> Vec<EntryUpdate> {
    f.fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) => Some(u),
            _ => None,
        })
        .collect()
}

fn update(media: u64, count: u32, status: Option<ListStatus>) -> EntryUpdate {
    EntryUpdate {
        entry: Some(tracker::EntryId(media + 100_000)),
        kind: MediaKind::Anime,
        media: RemoteId(media),
        status,
        progress: Some(Progress { count, volumes: 0 }),
    }
}

/// An engine signed in, after a first pass that linked the show.
fn linked(f: &Fixture) -> Engine {
    let mut e = engine(f, true);
    e.cycle(now());
    e
}

fn now() -> SystemTime {
    SystemTime::now()
}

/// The two seasons of the show, both finished with 12 episodes.
fn chain() -> SeasonChain {
    let season = |id: u64| ChainEntry {
        work: ChainWork {
            id: RemoteId(id),
            format: Some(MediaFormat::Tv),
            status: Some(ReleaseStatus::Finished),
            episodes: Some(12),
            season: None,
            season_year: Some(2020),
            adult: Some(false),
        },
        counts: true,
    };
    SeasonChain {
        start: RemoteId(SHOW_ID),
        entries: vec![season(SHOW_ID), season(SEQUEL_ID)],
        extras: Vec::new(),
        cut_before: false,
        cut_after: false,
    }
}

#[test]
fn watching_ahead_sends_the_highest_and_an_earlier_episode_nothing() {
    let f = fixture();
    let eps = scan_show(&f, SHOW, &[2, 4, 5], Some(1));
    let mut e = linked(&f);
    assert!(
        !e.record_playback(eps[2], partway(10), None).unwrap(),
        "short of the threshold"
    );
    assert!(e.record_playback(eps[2], watched(20), None).unwrap());
    // Watched again, or a position saved after the threshold: the same
    // update, nothing more.
    assert!(!e.record_playback(eps[2], watched(25), None).unwrap());
    e.cycle(now());
    assert_eq!(pushed(&f), [update(SHOW_ID, 5, None)]);

    // An earlier episode, watched or watched again, sends nothing.
    assert!(!e.record_playback(eps[0], watched(30), None).unwrap());
    assert!(!e.record_playback(eps[1], watched(40), None).unwrap());
    let report = e.cycle(now());
    assert_eq!(pushed(&f).len(), 1);
    assert_eq!(report.status.pending, 0);
    assert_eq!(report.status.conflicts, []);
}

#[test]
fn updates_queued_offline_coalesce_into_one_and_go_out_in_order() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Anime,
        14,
        "Paper Comet",
        ListStatus::Planning,
        0,
    ));
    let scanned = scan_shows(
        &f,
        &[
            (SHOW, &[(4, None), (5, None), (6, None)]),
            ("Paper Comet", &[(1, None)]),
        ],
    );
    let (eps, comet) = (&scanned[0], &scanned[1]);
    let mut e = linked(&f);
    f.fake.set_offline(true);
    assert!(e.record_playback(eps[0], watched(10), None).unwrap());
    assert!(e.record_playback(eps[2], watched(20), None).unwrap());
    assert!(
        !e.record_playback(eps[1], watched(30), None).unwrap(),
        "not higher than the one waiting"
    );
    assert!(e.record_playback(comet[0], watched(40), None).unwrap());
    let report = e.cycle(now());
    assert_eq!(report.status.pending, 2, "one change per entry");
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(rows[0].update.chapters, 6);
    assert_eq!(pushed(&f), []);

    f.fake.set_offline(false);
    let report = e.cycle(now());
    assert_eq!(report.status.pending, 0);
    assert_eq!(
        pushed(&f),
        [
            update(SHOW_ID, 6, None),
            update(14, 1, Some(ListStatus::Current)),
        ],
        "the oldest change first; a planned entry starts"
    );
}

#[test]
fn an_episode_past_the_known_total_waits_for_the_chain_and_never_completes_the_entry() {
    let f = fixture();
    let eps = scan_show(&f, SHOW, &[11, 14], None);
    let mut e = linked(&f);
    assert!(e.record_playback(eps[0], watched(10), None).unwrap());
    // Without the chain, 14 of a 12-episode entry cannot be placed: it
    // may be the sequel's second. Clamped, it would complete the entry.
    assert!(!e.record_playback(eps[1], watched(20), None).unwrap());
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].update.chapters, rows[0].update.status), (11, None));
    let report = e.cycle(now());
    assert_eq!(pushed(&f), [update(SHOW_ID, 11, None)]);
    assert_eq!(report.status.conflicts, []);
    // Nor does a pass take 14 for the linked entry's.
    e.cycle(now());
    assert_eq!(pushed(&f).len(), 1);
    // Its own last episode still completes it.
    let more = scan_show(&f, SHOW, &[11, 12, 14], None);
    assert!(e.record_playback(more[1], watched(30), None).unwrap());
    e.cycle(now());
    assert_eq!(
        pushed(&f),
        [
            update(SHOW_ID, 11, None),
            update(SHOW_ID, 12, Some(ListStatus::Completed)),
        ]
    );
}

#[test]
fn without_a_known_total_the_watched_episode_is_sent_as_it_is() {
    let f = fixture();
    let mut airing = fake::entry(MediaKind::Anime, SHOW_ID, SHOW, ListStatus::Current, 3);
    airing.media.episodes = None;
    f.fake.put_entry(airing);
    let eps = scan_show(&f, SHOW, &[30], None);
    let mut e = linked(&f);
    assert!(e.record_playback(eps[0], watched(10), None).unwrap());
    e.cycle(now());
    assert_eq!(pushed(&f), [update(SHOW_ID, 30, None)], "never completed");
}

#[test]
fn an_episode_of_the_sequel_updates_the_sequels_entry() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Anime,
        SEQUEL_ID,
        "Kite Season Second Wind",
        ListStatus::Planning,
        0,
    ));
    // Numbered from the first season on: 14 is the sequel's second.
    let eps = scan_show(&f, SHOW, &[4, 13, 14], None);
    let mut e = linked(&f);
    let chain = chain();
    assert!(
        e.record_playback(eps[0], watched(10), Some(&chain))
            .unwrap()
    );
    assert!(
        e.record_playback(eps[2], watched(20), Some(&chain))
            .unwrap()
    );
    assert!(
        !e.record_playback(eps[1], watched(30), Some(&chain))
            .unwrap(),
        "the sequel's first is below its second"
    );
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[1].target,
        OutboxTarget::Remote {
            kind: library::MediaKind::Anime,
            id: convert::to_domain_remote(RemoteId(SEQUEL_ID)),
        }
    );
    let report = e.cycle(now());
    assert_eq!(
        pushed(&f),
        [
            update(SHOW_ID, 4, None),
            update(SEQUEL_ID, 2, Some(ListStatus::Current)),
        ]
    );
    // The first season's own progress counts only its own episodes: it
    // is not taken for 14, nor asked about.
    assert_eq!(report.status.conflicts, []);
    let report = e.cycle(now());
    assert_eq!(pushed(&f).len(), 2);
    assert_eq!(report.status.conflicts, []);
}

#[test]
fn a_sequel_on_no_list_hears_nothing_and_a_mixed_season_folder_nothing_either() {
    let f = fixture();
    let eps = scan_show(&f, SHOW, &[14], None);
    let e = linked(&f);
    assert!(
        !e.record_playback(eps[0], watched(10), Some(&chain()))
            .unwrap()
    );
    // A work holding two seasons: a file naming one cannot be told.
    let f = fixture();
    let first = scan_shows(&f, &[(SHOW, &[(5, Some(1)), (2, Some(2))])]).remove(0);
    let mut e = linked(&f);
    assert!(!e.record_playback(first[0], watched(10), None).unwrap());
    e.cycle(now());
    assert_eq!(pushed(&f), []);
    // The playback itself is kept.
    assert!(f.store.episode_progress(first[0]).unwrap().is_some());
}

#[test]
fn completed_and_dropped_entries_are_never_touched() {
    for status in [ListStatus::Completed, ListStatus::Dropped] {
        let f = fixture();
        f.fake
            .put_entry(fake::entry(MediaKind::Anime, SHOW_ID, SHOW, status, 3));
        let eps = scan_show(&f, SHOW, &[5], None);
        let mut e = linked(&f);
        assert!(!e.record_playback(eps[0], watched(10), None).unwrap());
        e.cycle(now());
        assert_eq!(pushed(&f), [], "{status:?}");
    }
}

#[test]
fn a_repeat_counts_the_episode_just_watched_and_keeps_its_status() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Anime,
        SHOW_ID,
        SHOW,
        ListStatus::Repeating,
        1,
    ));
    let eps = scan_show(&f, SHOW, &[2, 3, 12], None);
    let mut e = linked(&f);
    assert!(e.record_playback(eps[0], watched(10), None).unwrap());
    e.cycle(now());
    assert_eq!(pushed(&f), [update(SHOW_ID, 2, None)], "no Completed later");
    // An episode past the next one, then the next: the later one sends
    // nothing, since a watch through before the repeat looks the same.
    assert!(e.record_playback(eps[2], watched(20), None).unwrap());
    assert!(!e.record_playback(eps[1], watched(30), None).unwrap());
    e.cycle(now());
    assert_eq!(
        pushed(&f),
        [update(SHOW_ID, 2, None), update(SHOW_ID, 12, None)]
    );
}

#[test]
fn a_failed_push_stays_queued_and_goes_out_on_a_later_pass() {
    let f = fixture();
    let eps = scan_show(&f, SHOW, &[5], None);
    let mut e = linked(&f);
    assert!(e.record_playback(eps[0], watched(10), None).unwrap());
    f.fake.refuse_updates(
        RemoteId(SHOW_ID),
        Error::Transport("connection reset".into()),
    );
    let report = e.cycle(now());
    assert_eq!(report.status.pending, 1);
    assert!(report.retry_in.is_some());
    assert_eq!(pushed(&f), []);
    f.fake.clear_refusals();
    let report = e.cycle(now());
    assert_eq!(report.status.pending, 0);
    assert_eq!(pushed(&f), [update(SHOW_ID, 5, None)]);
}

#[test]
fn nobody_signed_in_queues_nothing_but_keeps_the_playback() {
    let f = fixture();
    let eps = scan_show(&f, SHOW, &[5], None);
    let e = engine(&f, false);
    assert!(!e.record_playback(eps[0], watched(10), None).unwrap());
    assert!(f.store.episode_progress(eps[0]).unwrap().is_some());
}

#[test]
fn episodes_watched_before_the_link_catch_up_a_planned_entry_of_unknown_length() {
    let f = fixture();
    let mut planned = fake::entry(MediaKind::Anime, SHOW_ID, SHOW, ListStatus::Planning, 0);
    // A count of 0 is no count: nothing is left out as past it.
    planned.media.episodes = Some(0);
    f.fake.put_entry(planned);
    let eps = scan_show(&f, SHOW, &[3], None);
    f.store.record_playback(eps[0], watched(5), None).unwrap();
    let mut e = linked(&f);
    e.cycle(now());
    assert_eq!(pushed(&f), [update(SHOW_ID, 3, None)]);
}

#[test]
fn the_chain_gives_the_count_the_lists_do_not() {
    let f = fixture();
    let mut airing = fake::entry(MediaKind::Anime, SHOW_ID, SHOW, ListStatus::Current, 3);
    airing.media.episodes = None;
    f.fake.put_entry(airing);
    let mut chain = chain();
    chain.entries[1].work.episodes = Some(10);
    let eps = scan_show(&f, SHOW, &[12], None);
    let mut e = linked(&f);
    assert!(
        e.record_playback(eps[0], watched(10), Some(&chain))
            .unwrap()
    );
    // What is queued, since the pass lifts a push to this device's own
    // count anyway.
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(
        (rows[0].update.chapters, rows[0].update.status),
        (12, Some(domain::tracker::ListStatus::Completed)),
        "the linked entry's own count, not its sequel's"
    );
    e.cycle(now());
    assert_eq!(
        pushed(&f),
        [update(SHOW_ID, 12, Some(ListStatus::Completed))]
    );
}

#[test]
fn a_sequel_taken_off_the_lists_since_they_were_read_is_never_added_back() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Anime,
        SEQUEL_ID,
        "Kite Season Second Wind",
        ListStatus::Current,
        1,
    ));
    let eps = scan_show(&f, SHOW, &[14], None);
    let mut e = linked(&f);
    // Queued by the lists the last pass read, which still show it.
    assert!(
        e.record_playback(eps[0], watched(10), Some(&chain()))
            .unwrap()
    );
    // The user took it off the lists meanwhile: watching it is no add.
    f.fake.remove_entry(MediaKind::Anime, RemoteId(SEQUEL_ID));
    let report = e.cycle(now());
    assert_eq!(pushed(&f), []);
    assert_eq!(f.fake.listed(MediaKind::Anime, RemoteId(SEQUEL_ID)), None);
    assert_eq!(report.status.pending, 0, "dropped, not retried");
    assert_eq!(report.status.conflicts, []);
}

/// A cached download of episode `n` of the entry `remote`, a work not in
/// the library, as one-click Play adds it (ADR 0026).
fn cached_stream(
    f: &Fixture,
    key: &TrackerKey,
    remote: u64,
    n: u32,
    seed: u8,
) -> domain::ids::DownloadId {
    use domain::download::{
        AnimeFile, DownloadPurpose, DownloadSource, DownloadTarget, FileRole, InfoHash,
        NewDownload, NewFile,
    };
    use domain::episode::{EpisodeNumber, EpisodeRange};
    f.store
        .download_add(
            &NewDownload {
                info_hash: InfoHash::V1([seed; 20]),
                kind: Kind::Anime,
                name: format!("{SHOW} - {n:02}"),
                source: DownloadSource::Torrent(b"d4:infod4:name1:aee".to_vec()),
                feed: None,
                release_title: format!("[Group A] {SHOW} - {n:02}"),
                target: Some(DownloadTarget {
                    tracker: key.clone(),
                    remote_id: convert::to_domain_remote(RemoteId(remote)),
                }),
                work: None,
                work_title: Some(SHOW.into()),
                added_at: ts(0),
                purpose: DownloadPurpose::Cache,
            },
            vec![NewFile {
                index: 0,
                rel_path: PathBuf::from(format!("{SHOW} - {n:02}.mkv")),
                size: 100,
                selected: true,
                volumes: None,
                anime: Some(AnimeFile {
                    role: FileRole::Video,
                    companion_of: None,
                    season: None,
                    episodes: Some(EpisodeRange::single(EpisodeNumber::whole(n).unwrap())),
                }),
            }],
        )
        .unwrap()
        .id
}

/// The sink the app plays through, on `e`'s store and tracker.
fn sink(f: &Fixture, e: &Engine) -> crate::services::playback::SyncSink {
    crate::services::playback::SyncSink {
        store: f.store.clone(),
        key: Some(e.key().clone()),
        signed: e.signed_in_account(),
        image_hosts: tracker::DEFAULT_IMAGE_HOSTS,
        sync: None,
    }
}

#[test]
fn a_streamed_episode_of_a_work_not_in_the_library_reaches_its_entry() {
    use crate::services::playback::{Episode, ProgressSink as _};
    let f = fixture();
    let mut e = linked(&f);
    let key = e.key().clone();
    let five = cached_stream(&f, &key, SHOW_ID, 5, 1);
    let four = cached_stream(&f, &key, SHOW_ID, 4, 2);
    let sink = sink(&f, &e);
    let played = |download| Episode::Streamed { download, file: 0 };
    sink.record(played(five), partway(10), true);
    assert_eq!(f.store.outbox_dequeue(&key, 10).unwrap(), [], "short of it");
    sink.record(played(five), watched(20), true);
    let rows = f.store.outbox_dequeue(&key, 10).unwrap();
    assert_eq!(rows.len(), 1, "queued with the playback");
    assert_eq!(
        rows[0].target,
        OutboxTarget::Remote {
            kind: library::MediaKind::Anime,
            id: convert::to_domain_remote(RemoteId(SHOW_ID)),
        }
    );
    assert_eq!(rows[0].update.chapters, 5);
    assert!(
        f.store.download_files(five).unwrap()[0]
            .playback
            .is_some_and(|p| p.watched.is_some())
    );
    // An earlier episode streamed after it adds nothing.
    sink.record(played(four), watched(30), true);
    assert_eq!(f.store.outbox_dequeue(&key, 10).unwrap().len(), 1);
    e.cycle(now());
    assert_eq!(pushed(&f), [update(SHOW_ID, 5, None)]);
}

#[test]
fn a_streamed_episode_past_the_count_or_of_an_entry_on_no_list_queues_nothing() {
    use crate::services::playback::{Episode, ProgressSink as _};
    let f = fixture();
    let e = linked(&f);
    let key = e.key().clone();
    // 13 of a 12-episode entry, and an entry the lists do not show.
    let past = cached_stream(&f, &key, SHOW_ID, 13, 1);
    let unlisted = cached_stream(&f, &key, 999, 2, 2);
    let sink = sink(&f, &e);
    for download in [past, unlisted] {
        sink.record(Episode::Streamed { download, file: 0 }, watched(10), true);
        assert!(
            f.store.download_files(download).unwrap()[0]
                .playback
                .is_some()
        );
    }
    assert_eq!(f.store.outbox_dequeue(&key, 10).unwrap(), []);
}

#[test]
fn a_streamed_episode_of_a_linked_work_goes_to_that_work() {
    use crate::services::playback::{Episode, ProgressSink as _};
    let f = fixture();
    let eps = scan_show(&f, SHOW, &[4], None);
    let mut e = linked(&f);
    let key = e.key().clone();
    assert!(e.record_playback(eps[0], watched(5), None).unwrap());
    e.cycle(now());
    let six = cached_stream(&f, &key, SHOW_ID, 6, 1);
    sink(&f, &e).record(
        Episode::Streamed {
            download: six,
            file: 0,
        },
        watched(10),
        true,
    );
    let rows = f.store.outbox_dequeue(&key, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(matches!(rows[0].target, OutboxTarget::Work(_)));
    e.cycle(now());
    assert_eq!(
        pushed(&f),
        [update(SHOW_ID, 4, None), update(SHOW_ID, 6, None)]
    );
}
