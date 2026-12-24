// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback of library episodes on the scripted player and a temporary
//! library. Fictional names only.

use std::cell::Cell;
use std::fs;

use player::ipc::{Track, TrackId, TrackKind, TrackList, TrackSelection};
use player::{Call, Control, FakeMedia, FakePlayer};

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
        Self::with_sink(|store| Arc::new(StoreSink(store.clone())))
    }

    /// [`Fixture::new`] writing through the sink `sink` makes.
    fn with_sink(sink: impl FnOnce(&Store) -> Arc<dyn ProgressSink>) -> Self {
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
        let sink = sink(&store);
        let playback = Playback::new(
            player.clone(),
            store.clone(),
            sink,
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
        let start = start.map(MediaTime::as_secs);
        assert_eq!(fx.playback.current().resumed, start.is_some(), "{position}");
        start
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
    sink.record(Episode::Chapter(one), progress, true);
    assert_eq!(secs(&fx.saved(one).unwrap()), 60);
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::ProgressSaved { queued: false })
    ));
}

/// A watched episode queues its tracker update once per play: the
/// saves after it, which keep the position, queue nothing, even once the
/// first update was sent and before the lists show it.
#[test]
fn a_watched_episode_queues_its_update_once() {
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    let fx = Fixture::with_sink(|store| {
        Arc::new(SyncSink {
            store: store.clone(),
            key: Some(key.clone()),
            signed: SignedInAccount::default(),
            image_hosts: &[],
            sync: None,
        })
    });
    // On the list as being watched, none of it confirmed.
    fx.store
        .set_link(domain::tracker::TrackerLink {
            work: fx.store.works(None).unwrap()[0].id,
            tracker: key.clone(),
            remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(1)),
            status: Some(domain::tracker::ListStatus::Current),
            score: None,
            remote_progress: Some(0),
            synced_at: None,
        })
        .unwrap();
    let one = fx.episodes()[0];
    fx.play(one);
    fx.pump(Duration::from_secs(1300));
    assert!(fx.saved(one).unwrap().watched.is_some());
    let sent = fx.store.outbox_dequeue(&key, 10).unwrap();
    assert_eq!(sent.len(), 1, "queued as it counts as watched: {sent:?}");
    // The sync worker sends it; the link still says what it said before.
    assert!(fx.store.outbox_ack(sent[0].id).unwrap());
    fx.pump(Duration::from_secs(60));
    fx.player.control(player::Control::Pause).unwrap();
    fx.pump(Duration::ZERO);
    fx.player.stop().unwrap();
    fx.pump(Duration::ZERO);
    assert!(secs(&fx.saved(one).unwrap()) >= 1350, "the saves went on");
    assert_eq!(
        fx.store.outbox_dequeue(&key, 10).unwrap(),
        [],
        "queued again"
    );
}

/// Japanese and English audio, English and Spanish subtitles; the first
/// of each playing.
fn tracks() -> TrackList {
    let track = |id: u16, kind, lang: &str, selected| Track {
        id: TrackId::new(id).unwrap(),
        kind,
        lang: Some(lang.into()),
        title: None,
        default: false,
        forced: false,
        external: false,
        selected,
    };
    TrackList {
        tracks: vec![
            track(1, TrackKind::Audio, "ja", true),
            track(2, TrackKind::Audio, "en", false),
            track(1, TrackKind::Sub, "en", true),
            track(2, TrackKind::Sub, "es", false),
        ],
        truncated: false,
    }
}

impl Fixture {
    /// Plays `chapter` of a file with [`tracks`].
    fn play_with_tracks(&self, chapter: ChapterId) {
        self.player
            .script(FakeMedia::lasting(1440.0).with_tracks(tracks()));
        self.playback
            .play_chapter(chapter, "Example Anime - 2")
            .unwrap();
        self.pump(Duration::from_secs(1));
    }

    fn track_calls(&self) -> Vec<Control> {
        self.player
            .calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Control(c @ (Control::AudioTrack(_) | Control::SubtitleTrack(_))) => Some(c),
                _ => None,
            })
            .collect()
    }

    fn work(&self) -> TrackPrefsOwner {
        TrackPrefsOwner::Work(self.store.works(None).unwrap()[0].id)
    }
}

fn id(n: u16) -> TrackSelection {
    TrackSelection::Id(TrackId::new(n).unwrap())
}

/// Tracks the user picks are kept for the work, and asked for when its
/// next episode loads; nothing is asked for before any were picked.
#[test]
fn tracks_the_user_picks_are_kept_for_the_work() {
    let fx = Fixture::new();
    let two = fx.episodes()[1];
    fx.play_with_tracks(two);
    assert_eq!(fx.track_calls(), [], "nothing saved yet");
    assert_eq!(fx.store.track_prefs(&fx.work()).unwrap(), None);
    fx.player.control(Control::AudioTrack(id(2))).unwrap();
    fx.player.control(Control::SubtitleTrack(id(2))).unwrap();
    fx.pump(Duration::from_secs(1));
    let kept = fx.store.track_prefs(&fx.work()).unwrap().expect("kept");
    assert_eq!(kept.audio.language.as_deref(), Some("en"));
    assert_eq!(kept.subtitle.language.as_deref(), Some("es"));
    assert!(kept.subtitles_on);

    let before = fx.track_calls().len();
    fx.play_with_tracks(two);
    assert_eq!(
        fx.track_calls()[before..],
        [Control::AudioTrack(id(2)), Control::SubtitleTrack(id(2))]
    );
    fx.pump(Duration::from_secs(3));
    assert_eq!(fx.store.track_prefs(&fx.work()).unwrap(), Some(kept));

    // Once they show, a change at once is the user's.
    fx.play_with_tracks(two);
    fx.player.control(Control::AudioTrack(id(1))).unwrap();
    fx.pump(Duration::from_millis(500));
    let now = fx.store.track_prefs(&fx.work()).unwrap().unwrap();
    assert_eq!(now.audio.language.as_deref(), Some("ja"));
}

/// Subtitles turned off stay off.
#[test]
fn subtitles_turned_off_stay_off() {
    let fx = Fixture::new();
    let two = fx.episodes()[1];
    fx.play_with_tracks(two);
    fx.player
        .control(Control::SubtitleTrack(TrackSelection::Off))
        .unwrap();
    fx.pump(Duration::from_secs(1));
    let kept = fx.store.track_prefs(&fx.work()).unwrap().expect("kept");
    assert!(!kept.subtitles_on);
    let before = fx.track_calls().len();
    fx.play_with_tracks(two);
    assert_eq!(
        fx.track_calls()[before..],
        [
            Control::AudioTrack(id(1)),
            Control::SubtitleTrack(TrackSelection::Off)
        ]
    );
}

/// A saved language the file does not have leaves mpv's choice.
#[test]
fn a_language_the_file_lacks_leaves_the_players_choice() {
    let fx = Fixture::new();
    let two = fx.episodes()[1];
    fx.store
        .set_track_prefs(
            &fx.work(),
            &TrackPrefs {
                audio: TrackChoice {
                    language: Some("fr".into()),
                    name: None,
                },
                subtitle: TrackChoice {
                    language: Some("de".into()),
                    name: None,
                },
                subtitles_on: true,
            },
            Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
    fx.play_with_tracks(two);
    assert_eq!(fx.track_calls(), []);
    fx.pump(Duration::from_secs(3));
    assert_eq!(
        fx.store
            .track_prefs(&fx.work())
            .unwrap()
            .unwrap()
            .audio
            .language
            .as_deref(),
        Some("fr"),
        "not overwritten by what mpv chose"
    );
}

/// The next episode is the next number of the same work, none after the
/// last; a chapter that is not an episode is not found.
#[test]
fn the_next_episode_follows_the_numbers() {
    let fx = Fixture::new();
    let [one, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    assert_eq!(fx.playback.next_episode(one).unwrap(), Some(two));
    assert_eq!(fx.playback.next_episode(two).unwrap(), None);
    assert!(matches!(
        fx.playback.next_episode(ChapterId::from_raw(9999)),
        Err(PlaybackError::NotFound)
    ));
}

/// A gap is skipped, another season is not next, and a file gone from
/// disk is not offered.
#[test]
fn the_next_episode_skips_gaps_seasons_and_missing_files() {
    let fx = Fixture::new();
    let work = fx.root.join("Example Anime");
    fs::write(work.join("Example Anime - 05.mkv"), mkv()).unwrap();
    fs::write(work.join("Example Anime - 04.mkv"), mkv()).unwrap();
    fs::write(work.join("Example Anime S2 - 03.mkv"), mkv()).unwrap();
    fx.store
        .upsert_library(
            scan(&fx.root, &KnownFiles::new()).unwrap(),
            Timestamp::from_millis(1_800_000_000_001),
        )
        .unwrap();
    let by_name = |name: &str| {
        let work = fx.store.works(None).unwrap()[0].id;
        fx.store
            .chapters(work)
            .unwrap()
            .into_iter()
            .find(|c| c.file.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name}"))
            .id
    };
    let two = by_name("Example Anime - 02.mkv");
    let four = by_name("Example Anime - 04.mkv");
    assert_eq!(fx.playback.next_episode(two).unwrap(), Some(four));
    fs::remove_file(work.join("Example Anime - 04.mkv")).unwrap();
    fx.store
        .upsert_library(
            scan(&fx.root, &KnownFiles::new()).unwrap(),
            Timestamp::from_millis(1_800_000_000_002),
        )
        .unwrap();
    let five = by_name("Example Anime - 05.mkv");
    assert_eq!(fx.playback.next_episode(two).unwrap(), Some(five));
    let s2 = by_name("Example Anime S2 - 03.mkv");
    assert_eq!(
        fx.store.episode(s2).unwrap().and_then(|e| e.season),
        Some(domain::episode::Season::new(2))
    );
    assert_eq!(
        fx.playback.next_episode(five).unwrap(),
        None,
        "S2 is not next"
    );
}

/// While the choices asked for have not shown, what the player shows is
/// not the user's: it is neither kept nor taken as theirs, and after
/// the wait a change is kept again.
#[test]
fn a_choice_not_yet_shown_is_waited_for() {
    let fx = Fixture::new();
    let two = fx.episodes()[1];
    let saved = TrackPrefs {
        // The audio playing already; the subtitles not.
        audio: TrackChoice {
            language: Some("ja".into()),
            name: None,
        },
        subtitle: TrackChoice {
            language: Some("es".into()),
            name: None,
        },
        subtitles_on: true,
    };
    fx.store
        .set_track_prefs(
            &fx.work(),
            &saved,
            Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
    // mpv does not take the change yet.
    fx.player
        .refuse_controls(Some(player::ipc::MpvError::PropertyUnavailable));
    fx.play_with_tracks(two);
    fx.player.refuse_controls(None);
    fx.player
        .control(Control::SubtitleTrack(TrackSelection::Off))
        .unwrap();
    fx.pump(Duration::from_millis(500));
    assert_eq!(
        fx.store.track_prefs(&fx.work()).unwrap(),
        Some(saved.clone()),
        "not the user's yet"
    );
    fx.pump(Duration::from_secs(2));
    assert_eq!(fx.store.track_prefs(&fx.work()).unwrap(), Some(saved));
    fx.player.control(Control::SubtitleTrack(id(1))).unwrap();
    fx.pump(Duration::from_millis(500));
    let kept = fx.store.track_prefs(&fx.work()).unwrap().unwrap();
    assert_eq!(kept.subtitle.language.as_deref(), Some("en"));
}

/// A saved name picks that track among those of its language.
#[test]
fn a_saved_name_picks_its_track() {
    let fx = Fixture::new();
    let two = fx.episodes()[1];
    let track = |id: u16, title: &str, selected| Track {
        id: TrackId::new(id).unwrap(),
        kind: TrackKind::Audio,
        lang: Some("en".into()),
        title: Some(title.into()),
        default: false,
        forced: false,
        external: false,
        selected,
    };
    fx.store
        .set_track_prefs(
            &fx.work(),
            &TrackPrefs {
                audio: TrackChoice {
                    language: Some("EN".into()),
                    name: Some("Commentary".into()),
                },
                subtitle: TrackChoice::default(),
                subtitles_on: true,
            },
            Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
    fx.player
        .script(FakeMedia::lasting(1440.0).with_tracks(TrackList {
            tracks: vec![track(1, "Main", true), track(2, "Commentary", false)],
            truncated: false,
        }));
    fx.playback.play_chapter(two, "Example Anime - 2").unwrap();
    fx.pump(Duration::from_secs(1));
    assert_eq!(fx.track_calls(), [Control::AudioTrack(id(2))]);
}

/// Followed on its own thread, every state reaches the bar with the
/// episode playing, the end says nothing plays, and the thread ends
/// when Nimbus quits the player.
#[test]
fn followed_the_bar_hears_what_plays_until_the_player_closes() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    let playback = Arc::new(Playback::new(
        fx.player.clone(),
        fx.store.clone(),
        Arc::new(StoreSink(fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    ));
    let (tx, rx) = mpsc::channel();
    let thread = playback
        .follow(move |now| {
            let _ = tx.send(now);
        })
        .unwrap();
    fx.player.script(FakeMedia::lasting(1440.0));
    playback.play_chapter(one, "Example Anime - 1").unwrap();
    fx.player.advance(Duration::from_secs(2));
    let wait = Duration::from_secs(5);
    // A state from before the load is reported may come first: wait for
    // the one that names the episode.
    let playing = std::iter::from_fn(|| rx.recv_timeout(wait).ok())
        .find(|n| n.episode.is_some())
        .expect("the episode reported");
    assert_eq!(playing.episode, Some(Episode::Chapter(one)));
    assert_eq!(
        playing.next.map(|n| n.source),
        Some(NextSource::Chapter(fx.episodes()[1]))
    );
    playback.stop();
    let ended = std::iter::from_fn(|| rx.recv_timeout(wait).ok())
        .find(|n| n.episode.is_none())
        .expect("the end reported");
    assert!(ended.snapshot.load.is_none() || !ended.snapshot.loaded);
    assert!(fx.saved(one).is_some());
    playback.quit();
    thread.join().unwrap();
}

/// A sink that takes its time with every write, as a busy disk does.
struct SlowSink(StoreSink, Duration);

impl ProgressSink for SlowSink {
    fn record(&self, episode: Episode, progress: EpisodeProgress, queue_update: bool) {
        std::thread::sleep(self.1);
        self.0.record(episode, progress, queue_update);
    }
}

/// Quitting as Nimbus exits, the quit's work waits until the player's
/// end is handled and the last position saved, however slow the write.
#[test]
fn a_quit_waits_for_the_last_position() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    let playback = Arc::new(Playback::new(
        fx.player.clone(),
        fx.store.clone(),
        Arc::new(SlowSink(
            StoreSink(fx.store.clone()),
            Duration::from_millis(300),
        )),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    ));
    let (tx, rx) = mpsc::channel();
    let thread = playback.follow(move |now| drop(tx.send(now))).unwrap();
    fx.player.script(FakeMedia::lasting(1440.0));
    playback.play_chapter(one, "Example Anime - 1").unwrap();
    fx.player.advance(Duration::from_secs(25));
    let wait = Duration::from_secs(10);
    std::iter::from_fn(|| rx.recv_timeout(wait).ok())
        .find(|n| n.snapshot.position.is_some_and(|p| p.as_secs() >= 25.0))
        .expect("25 s in");
    let work = super::super::quit::QuitWork::default();
    playback.quit_saving(work.begin("the player"));
    assert_eq!(work.wait(wait), Vec::<&str>::new());
    assert!(secs(&fx.saved(one).unwrap()) >= 25, "the last position");
    thread.join().unwrap();
}

/// With nothing playing, a quit has nothing to save and its work ends at
/// once.
#[test]
fn a_quit_with_nothing_playing_waits_for_nothing() {
    let fx = Fixture::new();
    let playback = Arc::new(Playback::new(
        fx.player.clone(),
        fx.store.clone(),
        Arc::new(StoreSink(fx.store.clone())),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    ));
    let _thread = playback.follow(|_| {}).unwrap();
    let work = super::super::quit::QuitWork::default();
    playback.quit_saving(work.begin("the player"));
    assert_eq!(work.wait(Duration::ZERO), Vec::<&str>::new());
}

/// Next plays the following episode, titled with its work and number,
/// and nothing after the last.
#[test]
fn next_plays_the_following_episode() {
    let fx = Fixture::new();
    let [one, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    assert_eq!(fx.playback.play_next().unwrap(), None, "nothing plays");
    fx.play(one);
    fx.player.script(FakeMedia::lasting(1440.0));
    assert!(fx.playback.play_next().unwrap().is_some());
    assert_eq!(fx.playback.playing(), Some(Episode::Chapter(two)));
    let Call::Open { title, .. } = fx.last_open() else {
        unreachable!()
    };
    assert_eq!(title, "Example Anime – 2");
    assert_eq!(fx.playback.play_next().unwrap(), None, "the last one");
}

/// What plays names the next episode's number; a first play resumed
/// nothing.
#[test]
fn what_plays_names_the_next_number() {
    let fx = Fixture::new();
    let [one, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    fx.play(one);
    let now = fx.playback.current();
    let next = now.next.clone().expect("a next episode");
    assert_eq!(next.source, NextSource::Chapter(two));
    assert_eq!(next.number.map(|n| n.to_string()), Some("2".into()));
    assert!(!now.resumed);
    assert!(!now.cached, "a library file");
    fx.play(two);
    let now = fx.playback.current();
    assert_eq!(now.next, None, "the last one, of a work on no tracker");
}

fn lang(tag: &str) -> Lang {
    parser::languages::from_tag(tag).unwrap()
}

/// A track's language comes from its tag, with a variant its title
/// names; a title alone can name it.
#[test]
fn a_track_has_the_language_its_tag_and_title_say() {
    let es = lang("es");
    let latino = lang("es-419");
    assert_eq!(track_lang(Some("spa"), None), Some(es));
    assert_eq!(track_lang(Some("spa"), Some("Latino")), Some(latino));
    assert_eq!(
        track_lang(Some("spa"), Some("Español (Latino)")),
        Some(latino)
    );
    assert_eq!(track_lang(None, Some("English")), Some(lang("en")));
    assert_eq!(
        track_lang(Some("jpn"), Some("English commentary")),
        Some(lang("ja"))
    );
    assert_eq!(track_lang(None, Some("Stereo")), None);
}

fn spanish_tracks() -> TrackList {
    let track = |id: u16, kind, lang: &str, title: Option<&str>, selected| Track {
        id: TrackId::new(id).unwrap(),
        kind,
        lang: Some(lang.into()),
        title: title.map(Into::into),
        default: false,
        forced: false,
        external: false,
        selected,
    };
    TrackList {
        tracks: vec![
            track(1, TrackKind::Audio, "jpn", None, false),
            track(2, TrackKind::Audio, "spa", Some("Latino"), true),
            track(1, TrackKind::Sub, "eng", None, true),
            track(2, TrackKind::Sub, "spa", Some("Castellano"), false),
            track(3, TrackKind::Sub, "spa", Some("Latino"), false),
        ],
        truncated: false,
    }
}

/// The wanted languages pick the first one a track has: the variant
/// asked for first, then any variant of the language.
#[test]
fn the_wanted_languages_pick_a_track() {
    let t = spanish_tracks();
    let pick = |kind, wanted: &[&str]| {
        let wanted: Vec<Lang> = wanted.iter().map(|w| lang(w)).collect();
        preferred(&t, kind, &wanted).map(TrackId::get)
    };
    assert_eq!(pick(TrackKind::Sub, &["es-419"]), Some(3));
    assert_eq!(pick(TrackKind::Sub, &["es-ES"]), Some(2));
    assert_eq!(pick(TrackKind::Sub, &["pt", "es-419"]), Some(3));
    assert_eq!(pick(TrackKind::Sub, &["es-419", "en"]), Some(3));
    assert_eq!(pick(TrackKind::Sub, &["en", "es-419"]), Some(1));
    assert_eq!(pick(TrackKind::Audio, &["ja"]), Some(1));
    assert_eq!(pick(TrackKind::Audio, &["es"]), Some(2), "any variant");
    assert_eq!(pick(TrackKind::Sub, &["fr"]), None);
    assert_eq!(pick(TrackKind::Sub, &[]), None);
}

/// With nothing saved for the work, Settings → Player's languages pick
/// the tracks; what already plays is not asked for again.
#[test]
fn settings_pick_the_tracks_of_a_work_with_none_saved() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.playback.set_settings(PlaySettings {
        audio: vec![lang("ja")],
        subtitles: vec![lang("es-419"), lang("en")],
        ..PlaySettings::default()
    });
    fx.player
        .script(FakeMedia::lasting(1440.0).with_tracks(spanish_tracks()));
    fx.playback.play_chapter(one, "Example Anime - 1").unwrap();
    fx.pump(Duration::from_secs(1));
    assert_eq!(
        fx.track_calls(),
        vec![Control::AudioTrack(id(1)), Control::SubtitleTrack(id(3))]
    );
}

/// Subtitles off in Settings → Player turns them off; Japanese audio
/// already playing is left alone.
#[test]
fn settings_can_turn_subtitles_off() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.playback.set_settings(PlaySettings {
        subtitles_on: false,
        ..PlaySettings::default()
    });
    fx.play_with_tracks(one);
    assert_eq!(
        fx.track_calls(),
        vec![Control::SubtitleTrack(TrackSelection::Off)]
    );
}

/// The watched share of Settings → Player is the one mpv's clock counts
/// to; what plays says whether the next episode follows.
#[test]
fn settings_set_the_watched_share_and_auto_next() {
    let fx = Fixture::new();
    let one = fx.episodes()[0];
    fx.playback.set_settings(PlaySettings {
        watched_at: WatchedThreshold::new(0.5).unwrap(),
        auto_next: false,
        ..PlaySettings::default()
    });
    fx.play(one);
    assert!(!fx.playback.current().auto_next);
    fx.pump(Duration::from_secs(700));
    let watched = |fx: &Fixture| {
        fx.store
            .episode_progress(one)
            .unwrap()
            .and_then(|p| p.watched)
    };
    assert!(watched(&fx).is_none(), "not half yet");
    fx.pump(Duration::from_secs(40));
    assert!(watched(&fx).is_some(), "past half");
}

/// The pick line's data comes from the release's name and its feed:
/// the group, the resolution, the subtitle language and the seeders.
#[test]
fn a_release_reads_its_name() {
    use parser::anime::Resolution;
    use parser::release::Language;
    let r = Release::from_name(
        "[Example Subs] Example Anime - 04 [1080p][Sub EN]",
        Some(12),
    );
    assert_eq!(r.group.as_deref(), Some("Example Subs"));
    assert_eq!(r.resolution, Some(Resolution::P1080));
    assert_eq!(r.subtitles.map(|l| l.language), Some(Language::English));
    assert_eq!(r.seeders, Some(12));
    assert!(!r.is_empty());
    // A language with no role is taken as the subtitles.
    let r = Release::from_name("[Example Subs] Example Anime - 04 [720p][ES]", None);
    assert_eq!(r.subtitles.map(|l| l.language), Some(Language::Spanish));
    assert_eq!(r.resolution, Some(Resolution::P720));
    let bare = Release::from_name("Example Anime 04", None);
    assert_eq!(bare.group, None);
    assert_eq!(bare.subtitles, None);
    assert!(bare.is_empty());
    assert!(!Release::from_name("Example Anime 04", Some(0)).is_empty());
}

/// A group is untrusted text: one line, no hidden characters, cut to
/// [`GROUP_MAX`] with an ellipsis; one that fits is kept whole.
#[test]
fn a_group_is_cleaned_and_capped() {
    let long = "A Very Long Example Subs Group Name That Goes On";
    let r = Release::from_name(&format!("[{long}] Example Anime - 04"), None);
    let group = r.group.unwrap();
    assert!(group.chars().count() <= GROUP_MAX, "{group}");
    assert!(group.ends_with('…') && !group.ends_with(" …"), "{group}");
    assert!(long.starts_with(group.trim_end_matches('…')));
    let exact: String = "x".repeat(GROUP_MAX);
    assert_eq!(capped(&exact), exact);
    let over: String = "x".repeat(GROUP_MAX + 1);
    assert_eq!(capped(&over).chars().count(), GROUP_MAX);
    assert_eq!(capped("Ex\u{202e}ample\n\tSubs\u{200b}"), "Example Subs");
    // Cut at a space: no space before the ellipsis.
    let spaced = format!("{} yz", "x".repeat(GROUP_MAX - 2));
    assert_eq!(capped(&spaced), format!("{}…", "x".repeat(GROUP_MAX - 2)));
}

/// A cancel of the wait, or a play that replaced it, is no failure.
#[test]
fn a_cancel_is_no_failure() {
    assert!(PlaybackError::Replaced.is_cancel());
    assert!(
        PlaybackError::Stream(DownloadError::Engine(torrent::EngineError::Cancelled)).is_cancel()
    );
    assert!(
        !PlaybackError::Stream(DownloadError::Engine(torrent::EngineError::StreamTimeout))
            .is_cancel()
    );
    assert!(!PlaybackError::Stream(DownloadError::NotFound).is_cancel());
    assert!(!PlaybackError::NotPlayable.is_cancel());
}

/// A cached download picked for entry `entry` on `key`, holding episode
/// `n` as its file 0.
fn cached_episode(
    store: &Store,
    key: &domain::tracker::TrackerKey,
    entry: u64,
    n: u32,
) -> DownloadId {
    use domain::download::{
        AnimeFile, DownloadPurpose, DownloadSource, DownloadTarget, FileRole, InfoHash,
        NewDownload, NewFile,
    };
    use domain::episode::{EpisodeNumber, EpisodeRange};
    let new = NewDownload {
        info_hash: InfoHash::from_bytes(&[u8::try_from(n).unwrap(); 20]).unwrap(),
        kind: domain::library::MediaKind::Anime,
        name: format!("Example Anime - {n:02}"),
        source: DownloadSource::Magnet("magnet:?xt=urn:btih:example".into()),
        feed: None,
        release_title: format!("Example Anime - {n:02}"),
        target: Some(DownloadTarget {
            tracker: key.clone(),
            remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(entry)),
        }),
        work: None,
        work_title: Some("Example Anime".into()),
        added_at: Timestamp::from_millis(1_800_000_000_000),
        purpose: DownloadPurpose::Cache,
    };
    let video = NewFile {
        index: 0,
        rel_path: format!("Example Anime - {n:02}.mkv").into(),
        size: 100,
        selected: true,
        volumes: None,
        anime: Some(AnimeFile {
            role: FileRole::Video,
            companion_of: None,
            season: None,
            episodes: Some(EpisodeRange::single(EpisodeNumber::whole(n).unwrap())),
        }),
    };
    store.download_add(&new, vec![video]).unwrap().id
}

fn link(fx: &Fixture, key: &domain::tracker::TrackerKey, entry: u64) {
    let work = fx.store.works(None).unwrap()[0].id;
    fx.store
        .set_link(domain::tracker::TrackerLink {
            work,
            tracker: key.clone(),
            remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(entry)),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
}

/// After the last file of a work on the tracker: a cached stream of the
/// next number, else one-click Play's pick; with no entry, nothing.
#[test]
fn after_the_last_file_the_next_is_cached_or_found() {
    let fx = Fixture::new();
    let [one, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    assert_eq!(fx.playback.next_after(Episode::Chapter(two)).unwrap(), None);
    link(&fx, &key, 1);
    let next = fx
        .playback
        .next_after(Episode::Chapter(two))
        .unwrap()
        .unwrap();
    assert_eq!(next.source, NextSource::Find);
    assert_eq!(next.number.map(|n| n.to_string()), Some("3".into()));
    let three = cached_episode(&fx.store, &key, 1, 3);
    let next = fx
        .playback
        .next_after(Episode::Chapter(two))
        .unwrap()
        .unwrap();
    assert!(
        matches!(&next.source, NextSource::Cached { download, file: 0, title, .. }
            if *download == three && title == "Example Anime – 3"),
        "{next:?}"
    );
    // The library's own next file comes first.
    let next = fx
        .playback
        .next_after(Episode::Chapter(one))
        .unwrap()
        .unwrap();
    assert_eq!(next.source, NextSource::Chapter(two));
}

/// After a stream: a file of the work linked to its entry, else the
/// next cached stream, else one-click Play's pick; Next plays the first
/// two and leaves the last to the screens.
#[test]
fn after_a_stream_the_next_is_a_file_a_cached_stream_or_found() {
    let fx = Fixture::new();
    let [_, two] = fx.episodes()[..] else {
        panic!("two episodes");
    };
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    let one = cached_episode(&fx.store, &key, 1, 1);
    let streamed = |download| Episode::Streamed { download, file: 0 };
    let next = fx.playback.next_after(streamed(one)).unwrap().unwrap();
    assert_eq!(next.source, NextSource::Find, "no file, no cache");
    link(&fx, &key, 1);
    let next = fx.playback.next_after(streamed(one)).unwrap().unwrap();
    assert_eq!(
        next.source,
        NextSource::Chapter(two),
        "the linked work's file"
    );
    let five = cached_episode(&fx.store, &key, 1, 5);
    let four = cached_episode(&fx.store, &key, 1, 4);
    let next = fx.playback.next_after(streamed(four)).unwrap().unwrap();
    assert!(matches!(next.source, NextSource::Cached { download, .. } if download == five));
    let next = fx.playback.next_after(streamed(five)).unwrap().unwrap();
    assert_eq!(next.source, NextSource::Find);
    assert_eq!(next.number.map(|n| n.to_string()), Some("6".into()));
    // Another entry's cache is not this one's.
    let other = cached_episode(&fx.store, &key, 2, 6);
    let next = fx.playback.next_after(streamed(five)).unwrap().unwrap();
    assert!(!matches!(next.source, NextSource::Cached { download, .. } if download == other));
}

/// A cached batch picked for entry `entry` on `key`, of the fictional
/// files `names` (each 100 bytes), fetching only `playing`, recorded as
/// episode `n`: the rest of the torrent is skipped and never read.
pub(crate) fn cached_batch(
    store: &Store,
    key: &domain::tracker::TrackerKey,
    entry: u64,
    names: &[&str],
    playing: u32,
    n: u32,
) -> DownloadId {
    use domain::download::{
        AnimeFile, DownloadPurpose, DownloadSource, DownloadTarget, FileRole, InfoHash,
        NewDownload, NewFile,
    };
    use domain::episode::{EpisodeNumber, EpisodeRange};
    let files: Vec<(&str, usize)> = names.iter().map(|&name| (name, 100)).collect();
    let bytes = crate::services::downloads::tests::torrent_bytes("Example Anime", &files, 9);
    let new = NewDownload {
        info_hash: InfoHash::from_bytes(&[0xb7; 20]).unwrap(),
        kind: domain::library::MediaKind::Anime,
        name: "Example Anime".into(),
        source: DownloadSource::Torrent(bytes),
        feed: None,
        release_title: "Example Anime (Batch)".into(),
        target: Some(DownloadTarget {
            tracker: key.clone(),
            remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(entry)),
        }),
        work: None,
        work_title: Some("Example Anime".into()),
        added_at: Timestamp::from_millis(1_800_000_000_000),
        purpose: DownloadPurpose::Cache,
    };
    let files = names
        .iter()
        .zip(0u32..)
        .map(|(name, index)| NewFile {
            index,
            rel_path: (*name).into(),
            size: 100,
            selected: index == playing,
            volumes: None,
            anime: (index == playing).then(|| AnimeFile {
                role: FileRole::Video,
                companion_of: None,
                season: Some(domain::episode::Season::new(1)),
                episodes: Some(EpisodeRange::single(EpisodeNumber::whole(n).unwrap())),
            }),
        })
        .collect();
    let id = store.download_add(&new, files).unwrap().id;
    store
        .download_set_state(
            id,
            domain::download::DownloadState::Seeding,
            None,
            Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
    id
}

/// After a stream of a batch, the next episode is the batch's own file
/// of the next number, with its subtitles, before a linked work's file
/// or another cached stream; what Next is to fetch for it is the video
/// and its subtitles, read as the file selection reads them.
#[test]
fn after_a_stream_of_a_batch_the_next_is_the_same_torrents_file() {
    use domain::download::{AnimeFile, FileRole};
    use domain::episode::{EpisodeNumber, EpisodeRange};
    let fx = Fixture::new();
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    let batch = cached_batch(
        &fx.store,
        &key,
        1,
        &[
            "Example Anime - 05.mkv",
            "Example Anime - 06.mkv",
            "Example Anime - 07.mkv",
            "Example Anime - 07.en.ass",
        ],
        1,
        6,
    );
    // Both would come next without the batch.
    link(&fx, &key, 1);
    let other = cached_episode(&fx.store, &key, 1, 7);
    let next = fx
        .playback
        .next_after(Episode::Streamed {
            download: batch,
            file: 1,
        })
        .unwrap()
        .unwrap();
    assert_eq!(next.number.map(|n| n.to_string()), Some("7".into()));
    let NextSource::Torrent {
        download,
        file,
        companions,
        title,
        add,
        entries,
    } = next.source
    else {
        panic!("{next:?} (another download is {other})")
    };
    assert_eq!((download, file), (batch, 2));
    assert_eq!(title, "Example Anime – 7");
    assert_eq!(
        companions,
        [StreamedCompanion {
            file: 3,
            role: CompanionRole::Subtitle,
            language: Some("en".into()),
            label: None,
        }]
    );
    assert_eq!(
        add,
        [
            (
                2,
                Some(AnimeFile {
                    role: FileRole::Video,
                    companion_of: None,
                    season: None,
                    episodes: Some(EpisodeRange::single(EpisodeNumber::whole(7).unwrap())),
                })
            ),
            (
                3,
                Some(AnimeFile {
                    role: FileRole::Subtitle,
                    companion_of: Some(2),
                    season: None,
                    episodes: None,
                })
            ),
        ]
    );
    assert!(
        entries.is_empty(),
        "the download records no entry per video"
    );
    // One that records the playing video's entry records the next's.
    let entry = crate::services::convert::to_domain_remote(tracker::RemoteId(1));
    fx.store
        .download_set_entries(batch, &[(1, entry.clone())])
        .unwrap();
    let next = fx
        .playback
        .next_after(Episode::Streamed {
            download: batch,
            file: 1,
        })
        .unwrap()
        .unwrap();
    assert!(
        matches!(&next.source, NextSource::Torrent { entries, .. } if *entries == [(2, entry)]),
        "{next:?}"
    );
}

/// Only a cached batch the engine still holds is added to: one kept in
/// the library, or one still on its way in, is passed over.
#[test]
fn only_a_cached_batch_in_the_engine_is_added_to() {
    use domain::download::DownloadState;
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    let names = ["Example Anime - 06.mkv", "Example Anime - 07.mkv"];
    let next = |fx: &Fixture, batch| {
        fx.playback
            .next_after(Episode::Streamed {
                download: batch,
                file: 0,
            })
            .unwrap()
            .unwrap()
            .source
    };
    let fx = Fixture::new();
    let batch = cached_batch(&fx.store, &key, 1, &names, 0, 6);
    assert!(matches!(next(&fx, batch), NextSource::Torrent { .. }));
    fx.store
        .download_set_state(
            batch,
            DownloadState::Queued,
            None,
            Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
    assert_eq!(next(&fx, batch), NextSource::Find, "queued");
    let fx = Fixture::new();
    let batch = cached_batch(&fx.store, &key, 1, &names, 0, 6);
    assert!(fx.store.download_promote(batch).unwrap());
    assert_eq!(next(&fx, batch), NextSource::Find, "kept");
}

/// A batch without the next number, or whose file of it is not surely
/// that one episode, is passed over: the next steps decide.
#[test]
fn a_batch_without_a_sure_next_file_falls_through() {
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    for (names, why) in [
        (
            &["Example Anime - 05.mkv", "Example Anime - 06.mkv"][..],
            "no episode 7",
        ),
        (
            &["Example Anime - 06.mkv", "Example Anime - 07-08.mkv"][..],
            "a file of two episodes",
        ),
        (
            &["Example Anime - 06.mkv", "Example Anime S2 - 07.mkv"][..],
            "another season's",
        ),
        (
            &["Example Anime - 06.mkv", "Example Anime NCOP 07.mkv"][..],
            "not an episode",
        ),
        (
            &["Example Anime - 06.mkv", "Example Anime 2 07.mkv"][..],
            "a number guessed among two",
        ),
        (
            &["Example Anime - 30.mkv", "Example Anime - 07.mkv"][..],
            "numbered otherwise than the download recorded",
        ),
    ] {
        let fx = Fixture::new();
        let batch = cached_batch(&fx.store, &key, 1, names, 0, 6);
        let next = fx
            .playback
            .next_after(Episode::Streamed {
                download: batch,
                file: 0,
            })
            .unwrap()
            .unwrap();
        assert_eq!(next.source, NextSource::Find, "{why}: {next:?}");
        // The next step still finds a cached stream of the number.
        let seven = cached_episode(&fx.store, &key, 1, 7);
        let next = fx
            .playback
            .next_after(Episode::Streamed {
                download: batch,
                file: 0,
            })
            .unwrap()
            .unwrap();
        assert!(
            matches!(next.source, NextSource::Cached { download, .. } if download == seven),
            "{why}: {next:?}"
        );
    }
}
