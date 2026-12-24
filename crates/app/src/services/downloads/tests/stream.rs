// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A cached episode streamed to the scripted player through the
//! download service, on the in-memory engine. Fictional names only.

use std::os::unix::fs::DirBuilderExt as _;

use domain::download::{AnimeFile, FileRole};
use domain::episode::PlaybackPosition;
use domain::library::CompanionRole;
use domain::playback::EpisodeProgress;
use domain::time::Timestamp;
use player::{Call, FakeMedia, FakePlayer, LoadId, Player as _};
use sha1::{Digest as _, Sha1};
use torrent::{Cancel, EngineError};

use super::*;
use crate::services::playback::{
    Episode, NextSource, Playback, PlaybackError, StoreSink, StreamedCompanion,
};

/// A fictional two-file .torrent with real piece hashes, so the engine
/// serves its bytes.
fn real_torrent(name: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let all: Vec<u8> = files.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    let mut info = b"d5:filesl".to_vec();
    for (path, data) in files {
        info.extend(format!("d6:lengthi{}e4:pathl", data.len()).bytes());
        bencode_str(&mut info, path.as_bytes());
        info.extend(b"ee");
    }
    info.push(b'e');
    bencode_str(&mut info, b"name");
    bencode_str(&mut info, name.as_bytes());
    bencode_str(&mut info, b"piece length");
    info.extend(format!("i{PIECE}e").bytes());
    let pieces: Vec<u8> = all
        .chunks(PIECE)
        .flat_map(|c| Sha1::digest(c).to_vec())
        .collect();
    bencode_str(&mut info, b"pieces");
    bencode_str(&mut info, &pieces);
    info.push(b'e');
    let mut out = b"d4:info".to_vec();
    out.extend(info);
    out.push(b'e');
    out
}

/// Four pieces that start as Matroska, told apart by `seed`.
fn episode(seed: u8) -> Vec<u8> {
    let mut out = crate::services::scan::video::tests::mkv();
    out.extend((0..4 * PIECE - out.len()).map(|i| u8::try_from(i % 251).unwrap() ^ seed));
    out
}

const SUBS: &[u8] = b"[Script Info]\nTitle: Example\n";

/// A cached download of one episode and its subtitles, started as Play
/// does; its bytes, none in yet.
fn start_cached(fx: &Fixture, seed: u8) -> (DownloadId, Vec<u8>) {
    let video = episode(seed);
    let bytes = real_torrent(
        "Example Anime",
        &[
            ("Example Anime - 01.mkv", &video),
            ("Example Anime - 01.ass", SUBS),
        ],
    );
    let m = Metainfo::from_torrent(&bytes).unwrap();
    let file = |role, companion_of| AnimeFile {
        role,
        companion_of,
        season: None,
        episodes: None,
    };
    let id = fx
        .service
        .start(StartRequest {
            source: Source::Torrent(m.clone()),
            metainfo: m,
            selected: vec![0, 1],
            work: Some(WorkKey {
                kind: RemoteKind::Anime,
                id: RemoteId(777),
            }),
            local_work: None,
            work_title: Some("Example Anime".into()),
            feed: None,
            release_title: "Example Anime - 01".into(),
            purpose: DownloadPurpose::Cache,
            anime: BTreeMap::from([
                (0, file(FileRole::Video, None)),
                (1, file(FileRole::Subtitle, Some(0))),
            ]),
            entries: BTreeMap::new(),
        })
        .unwrap();
    (id, [video.as_slice(), SUBS].concat())
}

struct Streamed {
    fx: Fixture,
    id: DownloadId,
    player: Arc<FakePlayer>,
    playback: Playback,
    data: Vec<u8>,
}

impl Streamed {
    /// One cached episode and its subtitles, started as Play does, with
    /// none of its bytes in yet.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.path().join("cache/stream"))
            .unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        let fx = Fixture::build(
            dir,
            store,
            Arc::new(NoLibrary),
            Some((1 << 40, "cache/stream")),
        );
        let (id, data) = start_cached(&fx, 0);
        let player = Arc::new(FakePlayer::new());
        let playback = Playback::new(
            player.clone(),
            fx.store.clone(),
            Arc::new(StoreSink(fx.store.clone())),
            Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
        )
        .with_streams(fx.service.clone());
        Self {
            fx,
            id,
            player,
            playback,
            data,
        }
    }

    fn engine(&self) -> Arc<FakeEngine> {
        self.fx.launcher.engine()
    }

    /// The first piece of the video in: enough to say what it is.
    fn first_piece_in(&self) {
        let hash = self.fx.hash(self.id);
        self.engine().set_data(hash, self.data.clone()).unwrap();
        self.engine().set_peers(hash, 1).unwrap();
        self.engine().receive(hash, 0, 0..PIECE as u64).unwrap();
    }

    fn play(&self, file: usize) -> Result<LoadId, PlaybackError> {
        self.player.script(FakeMedia::lasting(1440.0));
        self.playback.play_stream(
            self.id,
            file,
            &[StreamedCompanion {
                file: 1,
                role: CompanionRole::Subtitle,
                language: Some("en".into()),
                label: None,
            }],
            "Example Anime - 1",
            None,
            &Cancel::new(),
        )
    }

    fn playing(&self) -> bool {
        self.fx.service.lock().playing.contains(&self.id)
    }

    fn pump(&self, by: Duration) {
        let events = self.player.events();
        self.player.advance(by);
        while let Ok(event) = events.try_recv() {
            self.playback.handle(&event);
        }
    }
}

/// Play streams the cached episode by a loopback URL with its
/// subtitles, seeking by keyframes while it is incomplete; it is kept
/// from eviction while it plays, and its position is saved on the file.
#[test]
fn a_cached_episode_streams_with_its_subtitles() {
    let s = Streamed::new();
    s.first_piece_in();
    s.play(0).expect("plays");
    let calls = s.player.calls();
    let Some(Call::Open {
        stream,
        subtitles,
        keyframe_seeks,
        title,
        ..
    }) = calls.first().cloned()
    else {
        panic!("{calls:?}")
    };
    assert!(stream);
    assert_eq!(subtitles, 1);
    assert!(keyframe_seeks, "incomplete");
    assert_eq!(title, "Example Anime - 1");
    assert!(s.playing());
    assert_eq!(
        s.playback.playing(),
        Some(Episode::Streamed {
            download: s.id,
            file: 0
        })
    );
    s.pump(Duration::from_secs(3));
    let files = s.fx.store.download_files(s.id).unwrap();
    assert!(files[0].playback.is_some(), "{files:?}");
}

/// Next after episode 6 of a cached batch that skips episode 7 plays
/// episode 7 from the same download: its video and subtitles are added
/// to it, recorded as the file selection reads them, and streamed with
/// the subtitles; no second download of the torrent.
#[test]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn next_plays_the_batchs_next_episode_from_the_same_download() {
    use domain::episode::{EpisodeNumber, EpisodeRange};
    let s = Streamed::new();
    let (six, seven) = (episode(6), episode(7));
    let names = [
        "Example Anime - 06.mkv",
        "Example Anime - 06.en.ass",
        "Example Anime - 07.mkv",
        "Example Anime - 07.en.ass",
    ];
    let bytes = real_torrent(
        "Example Anime (Batch)",
        &[
            (names[0], &six),
            (names[1], SUBS),
            (names[2], &seven),
            (names[3], SUBS),
        ],
    );
    let m = Metainfo::from_torrent(&bytes).unwrap();
    let six_n = EpisodeRange::single(EpisodeNumber::whole(6).unwrap());
    let id =
        s.fx.service
            .start(StartRequest {
                source: Source::Torrent(m.clone()),
                metainfo: m,
                selected: vec![0, 1],
                work: Some(WorkKey {
                    kind: RemoteKind::Anime,
                    id: RemoteId(777),
                }),
                local_work: None,
                work_title: Some("Example Anime".into()),
                feed: None,
                release_title: "Example Anime (Batch)".into(),
                purpose: DownloadPurpose::Cache,
                anime: BTreeMap::from([
                    (
                        0,
                        AnimeFile {
                            role: FileRole::Video,
                            companion_of: None,
                            season: None,
                            episodes: Some(six_n),
                        },
                    ),
                    (
                        1,
                        AnimeFile {
                            role: FileRole::Subtitle,
                            companion_of: Some(0),
                            season: None,
                            episodes: None,
                        },
                    ),
                ]),
                entries: BTreeMap::new(),
            })
            .unwrap();
    // The pick recorded the entry of its video: the next one's follows.
    let entry = crate::services::convert::to_domain_remote(RemoteId(777));
    s.fx.store
        .download_set_entries(id, &[(0, entry.clone())])
        .unwrap();
    let hash = s.fx.hash(id);
    let data = [six.as_slice(), SUBS, seven.as_slice(), SUBS].concat();
    s.engine().set_data(hash, data).unwrap();
    s.engine().set_peers(hash, 1).unwrap();
    s.engine().receive(hash, 0, 0..PIECE as u64).unwrap();
    s.player.script(FakeMedia::lasting(1440.0));
    s.playback
        .play_stream(id, 0, &[], "Example Anime – 6", None, &Cancel::new())
        .expect("episode 6 plays");
    let next = s.playback.current().next.expect("a next episode");
    assert!(
        matches!(next.source, NextSource::Torrent { download, file: 2, .. } if download == id),
        "{next:?}"
    );
    s.engine().receive(hash, 2, 0..PIECE as u64).unwrap();
    s.player.script(FakeMedia::lasting(1440.0));
    s.playback.play_next().unwrap().expect("episode 7 plays");
    assert_eq!(
        s.playback.playing(),
        Some(Episode::Streamed {
            download: id,
            file: 2
        })
    );
    let Some(Call::Open {
        subtitles, title, ..
    }) = s.player.calls().last().cloned()
    else {
        panic!("{:?}", s.player.calls())
    };
    assert_eq!((subtitles, title.as_str()), (1, "Example Anime – 7"));
    let files = s.fx.store.download_files(id).unwrap();
    let selected: Vec<u32> = files
        .iter()
        .filter(|f| f.selected)
        .map(|f| f.index)
        .collect();
    assert_eq!(selected, [0, 1, 2, 3]);
    assert_eq!(
        files[2].anime.and_then(|a| a.episodes),
        Some(EpisodeRange::single(EpisodeNumber::whole(7).unwrap()))
    );
    assert_eq!(files[3].anime.and_then(|a| a.companion_of), Some(2));
    assert_eq!(
        s.fx.store.download_entries(id).unwrap(),
        [(0, entry.clone()), (2, entry)]
    );
    assert_eq!(
        s.fx.store
            .downloads()
            .unwrap()
            .iter()
            .filter(|d| d.info_hash == hash)
            .count(),
        1
    );
}

/// Ended, the episode no longer plays: the cap holds over it again, and
/// what is still coming waits.
#[test]
fn an_ended_stream_lets_the_download_go() {
    let s = Streamed::new();
    s.first_piece_in();
    s.play(0).expect("plays");
    s.player.stop().unwrap();
    s.pump(Duration::ZERO);
    assert!(!s.playing());
    assert_eq!(s.playback.playing(), None);
    assert_eq!(s.fx.stored(s.id).state, DownloadState::Paused);
}

/// A file that does not start as a video never reaches the player, and
/// the download is let go.
#[test]
fn a_stream_that_is_not_a_video_is_refused() {
    let s = Streamed::new();
    s.first_piece_in();
    let hash = s.fx.hash(s.id);
    s.engine().complete(hash).unwrap();
    assert!(matches!(s.play(1), Err(PlaybackError::Stream(_))));
    assert_eq!(s.player.calls(), Vec::new());
    assert!(!s.playing());
}

/// A whole file seeks exactly.
#[test]
fn a_whole_file_seeks_exactly() {
    let s = Streamed::new();
    s.first_piece_in();
    s.engine().complete(s.fx.hash(s.id)).unwrap();
    s.play(0).expect("plays");
    let Some(Call::Open { keyframe_seeks, .. }) = s.player.calls().first().cloned() else {
        panic!()
    };
    assert!(!keyframe_seeks);
}

/// Without a stream server, streaming is refused before anything starts.
#[test]
fn playing_a_stream_needs_the_download_service() {
    let s = Streamed::new();
    let bare = Playback::new(
        s.player.clone(),
        s.fx.store.clone(),
        Arc::new(StoreSink(s.fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    );
    assert!(matches!(
        bare.play_stream(s.id, 0, &[], "x", None, &Cancel::new()),
        Err(PlaybackError::Stream(_))
    ));
    assert!(!s.playing());
}

/// Played again, the same download goes on playing: replacing its own
/// stream does not let it go.
#[test]
fn playing_the_same_download_again_keeps_it_playing() {
    let s = Streamed::new();
    s.first_piece_in();
    s.play(0).expect("plays");
    s.play(0).expect("plays again");
    s.pump(Duration::ZERO);
    assert!(s.playing());
}

/// Its progress is the file's own: the stream resumes there.
#[test]
fn a_stream_resumes_from_its_files_position() {
    let s = Streamed::new();
    s.first_piece_in();
    s.fx.store
        .download_record_playback(
            s.id,
            0,
            EpisodeProgress {
                position: Some(PlaybackPosition::from_millis(300_000, 1_440_000).unwrap()),
                played_ms: None,
                watched: None,
                updated_at: Timestamp::from_millis(1_900_000_000_000),
            },
        )
        .unwrap();
    s.play(0).expect("plays");
    let Some(Call::Open { start, .. }) = s.player.calls().first().cloned() else {
        panic!()
    };
    assert_eq!(start.map(player::ipc::MediaTime::as_secs), Some(300.0));
}

/// Another download played lets the one before go.
#[test]
fn another_download_lets_the_one_before_go() {
    let s = Streamed::new();
    s.first_piece_in();
    s.play(0).expect("plays");
    let (other, data) = start_cached(&s.fx, 7);
    let hash = s.fx.hash(other);
    s.engine().set_data(hash, data).unwrap();
    s.engine().complete(hash).unwrap();
    s.player.script(FakeMedia::lasting(1440.0));
    s.playback
        .play_stream(other, 0, &[], "Example Anime - 2", None, &Cancel::new())
        .expect("plays");
    assert!(!s.playing());
    assert!(s.fx.service.lock().playing.contains(&other));
}

/// While the first bytes are on their way, what plays says so: the
/// title, then where the stream stands; once mpv has the file it says
/// no more.
#[test]
fn a_stream_says_it_loads_until_it_plays() {
    let s = Streamed::new();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&reports);
    s.playback
        .set_report(Arc::new(move |now| heard.lock().unwrap().push(now)));
    std::thread::scope(|scope| {
        let played = scope.spawn(|| s.play(0));
        let seen = |f: &dyn Fn(&crate::services::playback::NowPlaying) -> bool| {
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < until {
                if reports.lock().unwrap().iter().any(f) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };
        assert!(seen(&|n| n.loading.as_ref().is_some_and(|l| l.title
            == "Example Anime - 1"
            && l.download == s.id)));
        assert!(seen(&|n| n
            .loading
            .as_ref()
            .is_some_and(|l| l.status.is_some())));
        assert!(s.playback.loading().is_some());
        s.first_piece_in();
        played.join().unwrap().expect("plays");
    });
    assert!(s.playback.loading().is_none());
}

/// Cancel ends the wait for the first bytes: nothing plays, the
/// download goes, and nothing says it loads.
#[test]
fn cancel_gives_up_a_stream_still_loading() {
    let s = Streamed::new();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&reports);
    s.playback
        .set_report(Arc::new(move |now| heard.lock().unwrap().push(now)));
    std::thread::scope(|scope| {
        let played = scope.spawn(|| s.play(0));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while s.playback.loading().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        s.playback.cancel_loading();
        let err = played.join().unwrap().expect_err("cancelled");
        assert!(
            matches!(
                err,
                PlaybackError::Stream(DownloadError::Engine(EngineError::Cancelled))
            ),
            "cancelled, not timed out: {err}"
        );
    });
    assert!(s.playback.loading().is_none());
    assert!(s.player.calls().is_empty(), "mpv never opened");
    assert!(!s.playing());
    let last = reports.lock().unwrap().last().cloned().expect("told");
    assert!(last.loading.is_none());
}

/// A stream of a download in the cache says so until it is kept.
#[test]
fn a_cached_stream_says_so_until_kept() {
    let s = Streamed::new();
    s.first_piece_in();
    s.play(0).expect("plays");
    assert!(s.playback.current().cached);
    s.playback.kept(DownloadId::from_raw(s.id.raw() + 1));
    assert!(s.playback.current().cached, "another download");
    s.playback.kept(s.id);
    assert!(!s.playback.current().cached);
}

/// With "Save it to the library", a cached episode is kept as it starts
/// playing; with the default it stays in the cache.
#[test]
fn a_stream_is_kept_as_it_starts_when_the_library_keeps_it() {
    let s = Streamed::new();
    s.first_piece_in();
    s.play(0).expect("plays");
    assert!(s.playback.current().cached, "the default keeps the cache");
    assert_eq!(s.fx.stored(s.id).purpose, DownloadPurpose::Cache);

    let s = Streamed::new();
    s.playback
        .set_settings(crate::services::playback::PlaySettings {
            keeps: crate::settings::PlayKeeps::Library,
            ..crate::services::playback::PlaySettings::default()
        });
    s.first_piece_in();
    s.play(0).expect("plays");
    assert_eq!(s.fx.stored(s.id).purpose, DownloadPurpose::Download);
    assert!(!s.playback.current().cached);
    assert_eq!(
        s.playback.current().keeps,
        crate::settings::PlayKeeps::Library
    );
}

/// Waits until a stream says it loads, at most 10 s.
fn until_loading(s: &Streamed) {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while s.playback.loading().is_none() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(s.playback.loading().is_some(), "it loads");
}

/// The release a stream was picked as goes with it, from its wait to
/// its play.
#[test]
fn the_release_picked_goes_with_the_stream() {
    let s = Streamed::new();
    let release = crate::services::playback::Release::from_name(
        "[Example Subs] Example Anime - 01 [1080p][Sub EN]",
        Some(12),
    );
    std::thread::scope(|scope| {
        let played = scope.spawn(|| {
            s.player.script(FakeMedia::lasting(1440.0));
            s.playback.play_stream(
                s.id,
                0,
                &[],
                "Example Anime - 1",
                Some(release.clone()),
                &Cancel::new(),
            )
        });
        until_loading(&s);
        assert_eq!(
            s.playback.loading().unwrap().release.as_ref(),
            Some(&release)
        );
        s.first_piece_in();
        played.join().unwrap().expect("plays");
    });
    assert_eq!(s.playback.current().release, Some(release));
}

/// Another release chosen while a stream is on its way replaces it: the
/// wait ends as replaced, the other plays, and the first lets its
/// download go.
#[test]
fn another_stream_replaces_one_still_loading() {
    let s = Streamed::new();
    let (other, data) = start_cached(&s.fx, 7);
    let hash = s.fx.hash(other);
    s.engine().set_data(hash, data).unwrap();
    s.engine().complete(hash).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| s.play(0));
        until_loading(&s);
        s.player.script(FakeMedia::lasting(1440.0));
        s.playback
            .play_stream(other, 0, &[], "Example Anime - 2", None, &Cancel::new())
            .expect("plays");
        let err = first.join().unwrap().expect_err("replaced");
        assert!(matches!(err, PlaybackError::Replaced), "{err}");
        assert!(err.is_cancel());
    });
    assert!(s.playback.loading().is_none());
    assert!(!s.playing(), "the first download goes");
    assert!(s.fx.service.lock().playing.contains(&other));
    assert_eq!(
        s.playback.current().episode,
        Some(Episode::Streamed {
            download: other,
            file: 0
        })
    );
    let opened = s
        .player
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::Open { .. }))
        .count();
    assert_eq!(opened, 1, "only the second reached mpv");
}

/// An episode of the library asked for while a stream is on its way
/// gives up that wait.
#[test]
fn a_library_episode_replaces_a_stream_still_loading() {
    let s = Streamed::new();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| s.play(0));
        until_loading(&s);
        // No such episode: what matters is the wait it ends.
        let asked = s
            .playback
            .play_chapter(domain::ids::ChapterId::from_raw(999), "Example Anime - 3");
        assert!(matches!(asked, Err(PlaybackError::NotFound)));
        let err = first.join().unwrap().expect_err("replaced");
        assert!(matches!(err, PlaybackError::Replaced), "{err}");
    });
    assert!(s.playback.loading().is_none());
    assert!(!s.playing());
}

/// The download service, with the opening of one download's streams
/// held until the test lets it go.
struct Gated {
    inner: Arc<DownloadService>,
    held: DownloadId,
    gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl crate::services::playback::Streams for Gated {
    fn start(&self, download: DownloadId) -> Result<(), DownloadError> {
        self.inner.play_cached(download)
    }

    fn open(
        &self,
        download: DownloadId,
        file: usize,
    ) -> Result<torrent::StreamHandle, DownloadError> {
        // Taken before the wait: a second opening is not held behind
        // the lock.
        let gate = (download == self.held)
            .then(|| self.gate.lock().unwrap().take())
            .flatten();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        self.inner.stream(download, file)
    }

    fn stop(&self, download: DownloadId) {
        let _ = self.inner.stop_playing(download);
    }

    fn keep(&self, download: DownloadId) -> Result<(), DownloadError> {
        self.inner.promote(download)
    }

    fn add(
        &self,
        download: DownloadId,
        files: &[(u32, Option<domain::download::AnimeFile>)],
        entries: &[(u32, domain::tracker::RemoteId)],
    ) -> Result<(), DownloadError> {
        self.inner.play_more_of(download, files, entries)
    }
}

/// Lets a held opening go when dropped, and gives up its wait.
struct Unblock(std::sync::mpsc::Sender<()>, Cancel);

impl Drop for Unblock {
    fn drop(&mut self) {
        self.1.cancel();
        let _ = self.0.send(());
    }
}

/// A stream replaced after its wait began plays nothing, even when its
/// bytes are all in by the time it opens.
#[test]
fn a_replaced_stream_plays_nothing_once_open() {
    let s = Streamed::new();
    s.first_piece_in();
    let (other, data) = start_cached(&s.fx, 7);
    let hash = s.fx.hash(other);
    s.engine().set_data(hash, data).unwrap();
    s.engine().complete(hash).unwrap();
    let (open, gate) = std::sync::mpsc::channel();
    let playback = Playback::new(
        s.player.clone(),
        s.fx.store.clone(),
        Arc::new(StoreSink(s.fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    )
    .with_streams(Arc::new(Gated {
        inner: s.fx.service.clone(),
        held: s.id,
        gate: Mutex::new(Some(gate)),
    }));
    s.player.script(FakeMedia::lasting(1440.0));
    s.player.script(FakeMedia::lasting(1440.0));
    let cancel = Cancel::new();
    std::thread::scope(|scope| {
        // Let go as the test goes on, or as a failed assertion unwinds:
        // the held opening ends, and its wait with it.
        let open = Unblock(open, cancel.clone());
        let first =
            scope.spawn(|| playback.play_stream(s.id, 0, &[], "Example Anime - 1", None, &cancel));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while playback.loading().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        playback
            .play_stream(other, 0, &[], "Example Anime - 2", None, &Cancel::new())
            .expect("plays");
        drop(open);
        let err = first.join().unwrap().expect_err("replaced");
        assert!(matches!(err, PlaybackError::Replaced), "{err}");
    });
    let opened = s
        .player
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::Open { .. }))
        .count();
    assert_eq!(opened, 1, "only the second reached mpv");
    assert_eq!(
        playback.current().episode,
        Some(Episode::Streamed {
            download: other,
            file: 0
        })
    );
    assert!(!s.playing(), "the first download goes");
}

/// A wait given up for another of the same download leaves that
/// download playing: the later one, already playing, still needs it.
#[test]
fn a_replaced_wait_leaves_the_download_that_plays() {
    let s = Streamed::new();
    let (open, gate) = std::sync::mpsc::channel();
    let playback = Playback::new(
        s.player.clone(),
        s.fx.store.clone(),
        Arc::new(StoreSink(s.fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    )
    .with_streams(Arc::new(Gated {
        inner: s.fx.service.clone(),
        held: s.id,
        gate: Mutex::new(Some(gate)),
    }));
    s.player.script(FakeMedia::lasting(1440.0));
    let cancel = Cancel::new();
    std::thread::scope(|scope| {
        let open = Unblock(open, cancel.clone());
        // Held in its opening; the same episode asked for again plays.
        let first =
            scope.spawn(|| playback.play_stream(s.id, 0, &[], "Example Anime - 1", None, &cancel));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while playback.loading().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        s.first_piece_in();
        playback
            .play_stream(s.id, 0, &[], "Example Anime - 1", None, &Cancel::new())
            .expect("plays");
        drop(open);
        let err = first.join().unwrap().expect_err("replaced");
        assert!(matches!(err, PlaybackError::Replaced), "{err}");
    });
    assert_eq!(
        playback.current().episode,
        Some(Episode::Streamed {
            download: s.id,
            file: 0
        })
    );
    assert!(s.playing(), "the download playing is not let go");
}

/// The download service, with every opening refused as cancelled once
/// `refuse` is set: a wait given up.
struct Refusing {
    inner: Arc<DownloadService>,
    refuse: std::sync::atomic::AtomicBool,
}

impl crate::services::playback::Streams for Refusing {
    fn start(&self, download: DownloadId) -> Result<(), DownloadError> {
        self.inner.play_cached(download)
    }

    fn open(
        &self,
        download: DownloadId,
        file: usize,
    ) -> Result<torrent::StreamHandle, DownloadError> {
        if self.refuse.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(DownloadError::Engine(torrent::EngineError::Cancelled));
        }
        self.inner.stream(download, file)
    }

    fn stop(&self, download: DownloadId) {
        let _ = self.inner.stop_playing(download);
    }

    fn keep(&self, download: DownloadId) -> Result<(), DownloadError> {
        self.inner.promote(download)
    }

    fn add(
        &self,
        download: DownloadId,
        files: &[(u32, Option<domain::download::AnimeFile>)],
        entries: &[(u32, domain::tracker::RemoteId)],
    ) -> Result<(), DownloadError> {
        self.inner.play_more_of(download, files, entries)
    }
}

/// A wait for the download playing (Change to the same release, then
/// Cancel) that ends without playing leaves that download playing.
#[test]
fn a_given_up_wait_leaves_the_download_that_plays() {
    let s = Streamed::new();
    s.first_piece_in();
    let streams = Arc::new(Refusing {
        inner: s.fx.service.clone(),
        refuse: std::sync::atomic::AtomicBool::new(false),
    });
    let playback = Playback::new(
        s.player.clone(),
        s.fx.store.clone(),
        Arc::new(StoreSink(s.fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    )
    .with_streams(streams.clone());
    s.player.script(FakeMedia::lasting(1440.0));
    playback
        .play_stream(s.id, 0, &[], "Example Anime - 1", None, &Cancel::new())
        .expect("plays");
    streams
        .refuse
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let err = playback
        .play_stream(s.id, 0, &[], "Example Anime - 1", None, &Cancel::new())
        .expect_err("given up");
    assert!(err.is_cancel(), "{err}");
    assert!(playback.current().episode.is_some(), "still plays");
    assert!(s.playing(), "the download playing is not let go");
}

/// Keep in the bar moves the cached stream playing to the library.
#[gpui::test]
fn keep_moves_the_stream_playing_to_the_library(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    let s = Streamed::new();
    s.first_piece_in();
    let playback = Arc::new(
        Playback::new(
            s.player.clone(),
            s.fx.store.clone(),
            Arc::new(StoreSink(s.fx.store.clone())),
            Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
        )
        .with_streams(s.fx.service.clone()),
    );
    s.player.script(FakeMedia::lasting(1440.0));
    playback
        .play_stream(s.id, 0, &[], "Example Anime - 1", None, &Cancel::new())
        .expect("plays");
    assert!(playback.current().cached);
    let services = cx.new(|_| crate::services::Services::detached());
    services.update(cx, |sv, cx| {
        sv.set_playback(Arc::clone(&playback));
        sv.set_download_service(s.fx.service.clone());
        sv.keep_playing(cx);
    });
    cx.run_until_parked();
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while playback.current().cached && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert!(!playback.current().cached, "kept");
    assert_eq!(s.fx.stored(s.id).purpose, DownloadPurpose::Download);
}

/// What plays is told at once as a stream starts its wait, before its
/// stream opens, and as a library episode gives that wait up.
#[test]
fn the_wait_is_told_as_it_starts_and_ends() {
    let s = Streamed::new();
    let (open, gate) = std::sync::mpsc::channel();
    let playback = Playback::new(
        s.player.clone(),
        s.fx.store.clone(),
        Arc::new(StoreSink(s.fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    )
    .with_streams(Arc::new(Gated {
        inner: s.fx.service.clone(),
        held: s.id,
        gate: Mutex::new(Some(gate)),
    }));
    let reports = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&reports);
    playback.set_report(Arc::new(move |now| heard.lock().unwrap().push(now)));
    let last = || {
        reports
            .lock()
            .unwrap()
            .last()
            .map(|n: &crate::services::playback::NowPlaying| n.loading.is_some())
    };
    let cancel = Cancel::new();
    std::thread::scope(|scope| {
        // Let go as the test goes on, or as a failed assertion unwinds:
        // the held opening ends, and its wait with it.
        let open = Unblock(open, cancel.clone());
        let first =
            scope.spawn(|| playback.play_stream(s.id, 0, &[], "Example Anime - 1", None, &cancel));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while playback.loading().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Held in its opening: nothing but the start of the wait told.
        assert_eq!(last(), Some(true), "told as it starts");
        let asked = playback.play_chapter(domain::ids::ChapterId::from_raw(999), "x");
        assert!(matches!(asked, Err(PlaybackError::NotFound)));
        assert_eq!(last(), Some(false), "told as it is given up");
        drop(open);
        let err = first.join().unwrap().expect_err("replaced");
        assert!(matches!(err, PlaybackError::Replaced), "{err}");
    });
}
