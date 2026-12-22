// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback of library episodes on the scripted player and a temporary
//! library. Fictional names only.

use std::cell::Cell;
use std::fs;

use player::{Call, FakeMedia, FakePlayer};

use super::*;
use crate::services::scan::video::tests::mkv;
use crate::services::scan::{KnownFiles, scan};

/// A library of one anime work with two episodes, the first with
/// English subtitles beside it, on the scripted player.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    player: Arc<FakePlayer>,
    playback: Playback,
    /// The time the events are handled at, moved on with the player.
    at: Cell<Instant>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Anime");
        let work = root.join("Example Anime");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("Example Anime - 01.mkv"), mkv()).unwrap();
        fs::write(work.join("Example Anime - 02.mkv"), mkv()).unwrap();
        fs::write(
            work.join("Example Anime - 01.en.ass"),
            "[Script Info]\nTitle: Example\n",
        )
        .unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        store
            .upsert_library(
                scan(&root, &KnownFiles::new()).unwrap(),
                Timestamp::from_millis(1_800_000_000_000),
            )
            .unwrap();
        let player = Arc::new(FakePlayer::new());
        let playback = Playback::new(
            player.clone(),
            store.clone(),
            Arc::new(StoreSink(store.clone())),
            Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
        );
        Self {
            _dir: dir,
            root,
            store,
            player,
            playback,
            at: Cell::new(Instant::now()),
        }
    }

    /// The episodes, in number order.
    fn episodes(&self) -> Vec<ChapterId> {
        let work = self.store.works(None).unwrap()[0].id;
        let mut chapters = self.store.chapters(work).unwrap();
        chapters.sort_by_key(|c| c.number);
        chapters.into_iter().map(|c| c.id).collect()
    }

    /// Plays `chapter` of a 24-minute file.
    fn play(&self, chapter: ChapterId) -> LoadId {
        self.player.script(FakeMedia::lasting(1440.0));
        let load = self
            .playback
            .play_chapter(chapter, "Example Anime - 1")
            .unwrap();
        self.pump(Duration::ZERO);
        load
    }

    /// Lets `by` pass on the player, and hands every event to playback.
    fn pump(&self, by: Duration) {
        let events = self.player.events();
        let mut left = by;
        loop {
            let step = left.min(Duration::from_secs(1));
            if !step.is_zero() {
                self.player.advance(step);
                self.at.set(self.at.get() + step);
                left -= step;
            }
            while let Ok(event) = events.try_recv() {
                self.playback.handle_at(&event, self.at.get());
            }
            if left.is_zero() {
                break;
            }
        }
    }

    fn saved(&self, chapter: ChapterId) -> Option<EpisodeProgress> {
        self.store.episode_progress(chapter).unwrap()
    }

    fn last_open(&self) -> Call {
        self.player
            .calls()
            .into_iter()
            .rev()
            .find(|c| matches!(c, Call::Open { .. }))
            .expect("an open")
    }
}

fn secs(p: &EpisodeProgress) -> u64 {
    p.position.expect("a position").position().as_secs()
}

/// A library episode plays by path, titled as asked, with the subtitles
/// found beside it, from the start the first time.
#[test]
fn an_episode_plays_with_its_subtitles_and_title() {
    let fx = Fixture::new();
    let [one, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    fx.play(one);
    let Call::Open {
        title,
        stream,
        start,
        subtitles,
        ..
    } = fx.last_open()
    else {
        unreachable!()
    };
    assert_eq!(title, "Example Anime - 1");
    assert!(!stream);
    assert_eq!(start, None);
    assert_eq!(subtitles, 1);
    assert_eq!(fx.playback.playing(), Some(Episode::Chapter(one)));
    fx.play(two);
    let Call::Open { subtitles, .. } = fx.last_open() else {
        unreachable!()
    };
    assert_eq!(subtitles, 0, "episode 2 has none");
}

/// The position is saved every ten seconds while playing, not more.
#[test]
fn the_position_is_saved_every_ten_seconds() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(4));
    let first = fx.saved(one).expect("saved at the first state");
    assert!(secs(&first) <= 4, "{first:?}");
    fx.pump(Duration::from_secs(4));
    assert_eq!(fx.saved(one), Some(first), "not yet ten seconds");
    fx.pump(Duration::from_secs(8));
    let later = fx.saved(one).unwrap();
    // Saved at ten seconds since the first save: what the state then said.
    assert!(secs(&later) >= 9, "{later:?}");
    assert!(later.watched.is_none());
}

/// A seek is saved at once.
#[test]
fn a_seek_is_saved_at_once() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(2));
    fx.player.jump(MediaTime::from_secs(600.0).unwrap());
    fx.pump(Duration::from_secs(1));
    assert!(secs(&fx.saved(one).unwrap()) >= 600);
}

/// The next play resumes where the last one stopped, but not from the
/// first seconds or the credits.
#[test]
fn the_next_play_resumes_where_it_stopped() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    // Each write newer than the one before, and than any save of a play.
    let stamp = Cell::new(1_900_000_000_000_i64);
    let resume = |position: u64| {
        stamp.set(stamp.get() + 1);
        fx.store
            .record_playback(
                one,
                EpisodeProgress {
                    position: Some(PlaybackPosition::from_millis(position, 1_440_000).unwrap()),
                    played_ms: None,
                    watched: None,
                    updated_at: Timestamp::from_millis(stamp.get()),
                },
                None,
            )
            .unwrap();
        fx.play(one);
        let Call::Open { start, .. } = fx.last_open() else {
            unreachable!()
        };
        start.map(MediaTime::as_secs)
    };
    assert_eq!(resume(600_000), Some(600.0));
    assert_eq!(resume(1_430_000), None, "in the credits");
    assert_eq!(resume(5_000), None, "the first seconds");
    assert_eq!(resume(5_001), Some(5.001));
    assert_eq!(resume(1_410_000), None, "30 s before the end");
    assert_eq!(resume(1_409_999), Some(1409.999));
}

/// Played to the threshold, the episode is watched, once.
#[test]
fn played_to_the_threshold_it_is_watched() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(600));
    assert!(fx.saved(one).unwrap().watched.is_none());
    fx.pump(Duration::from_secs(700));
    let watched = fx.saved(one).unwrap();
    assert!(watched.watched.is_some(), "{watched:?}");
    assert!(watched.played_ms.unwrap() >= 1_200_000);
}

/// Stopping saves where it stood, and nothing plays after.
#[test]
fn stopping_saves_the_last_position() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(13));
    fx.player.stop().unwrap();
    fx.pump(Duration::ZERO);
    let saved = fx.saved(one).unwrap();
    assert!(secs(&saved) >= 13);
    assert_eq!(saved.watched, None, "stopped early");
    assert_eq!(fx.playback.playing(), None);
}

/// Pausing saves at once.
#[test]
fn pausing_saves_at_once() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(5));
    fx.player.control(player::Control::Pause).unwrap();
    // The state that says it paused, and no other.
    fx.pump(Duration::ZERO);
    assert!(secs(&fx.saved(one).unwrap()) >= 4);
}

/// mpv going away mid-episode keeps where it was.
#[test]
fn mpv_going_away_saves_the_position() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(6));
    fx.player.exit(false, None);
    fx.pump(Duration::ZERO);
    assert!(secs(&fx.saved(one).unwrap()) >= 5);
    assert_eq!(fx.playback.playing(), None);
}

/// Another episode saves the one before first.
#[test]
fn another_episode_saves_the_one_before() {
    let fx = Fixture::new();
    let [one, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    fx.play(one);
    fx.pump(Duration::from_secs(7));
    fx.play(two);
    assert!(secs(&fx.saved(one).unwrap()) >= 6);
    assert_eq!(fx.playback.playing(), Some(Episode::Chapter(two)));
}

/// Only a video of the library plays: a file that is not one, or a
/// chapter that is not an episode, is refused, and the player not asked.
#[test]
fn only_a_library_video_plays() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fs::write(
        fx.root.join("Example Anime/Example Anime - 01.mkv"),
        b"#EXTM3U\nhttp://198.51.100.1/x\n",
    )
    .unwrap();
    assert!(matches!(
        fx.playback.play_chapter(one, "Example Anime - 1"),
        Err(PlaybackError::NotPlayable)
    ));
    assert!(matches!(
        fx.playback.play_chapter(ChapterId::from_raw(9999), "x"),
        Err(PlaybackError::NotFound)
    ));
    assert_eq!(fx.player.calls(), Vec::new());
}

/// With no tracker, a write lands in the library and the sync worker
/// hears that nothing was queued; the lists are not needed.
#[test]
fn the_sync_sink_writes_and_tells_the_worker() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    let (tx, rx) = mpsc::channel();
    let sink = SyncSink {
        store: fx.store.clone(),
        key: None,
        signed: SignedInAccount::default(),
        image_hosts: &[],
        sync: Some(tx),
    };
    let progress = EpisodeProgress {
        position: Some(PlaybackPosition::from_millis(60_000, 1_440_000).unwrap()),
        played_ms: Some(60_000),
        watched: None,
        updated_at: Timestamp::from_millis(1_900_000_000_000),
    };
    sink.record(Episode::Chapter(one), progress);
    assert_eq!(secs(&fx.saved(one).unwrap()), 60);
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::ProgressSaved { queued: false })
    ));
}
