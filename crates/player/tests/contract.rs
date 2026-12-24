// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The player contract (docs/player-contract.md), run on both players:
//! one session, the same steps and the same assertions on `FakePlayer`
//! and on `MpvPlayer` against the installed mpv (no window, no sound), so
//! the fake the app's tests build on cannot drift from mpv. The mpv run
//! is skipped when mpv or ffmpeg is missing.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

mod support;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::thread;
use std::time::Duration;

use domain::media::Container;
use player::ipc::{
    Chapter, ChapterList, MediaTime, MpvError, ScreenshotKind, SeekPrecision, Step, TargetError,
    Track, TrackId, TrackKind, TrackList, TrackSelection,
};
use player::{
    Control, EndReason, ExternalTrack, Failure, FakeMedia, FakeOutcome, FakePlayer, LoadId,
    Location, Media, Player, PlayerEvent, SeekTo, Snapshot,
};
use support::{MpvRig, WAIT, clip, have_ffmpeg, snapshot_problems};

/// A title with every character mpv's option lists treat specially.
const TITLE: &str = "Example Show, Part=1 [\"Pilot\"] %4% - 01";

/// The main clip: 70 s (over the 60 s the watched rule needs), two audio
/// tracks, two chapters, the first after the start.
const MAIN_SECS: u32 = 70;
const CHAPTERS: [(u32, &str); 2] = [(5, "Opening"), (30, "Part A")];
const AUDIO: [&str; 2] = ["jpn", "eng"];
/// The second clip: 20 s MP4, one audio track, no chapters.
const SECOND_SECS: u32 = 20;

/// What a test opens.
#[derive(Clone, Copy, Debug)]
enum Clip {
    /// The main clip with an external SRT track, selected.
    MainWithSubs,
    /// The main clip alone.
    Main,
    /// The MP4.
    Second,
    /// Bytes that are not video, named `.mkv`.
    Junk,
    /// A folder.
    Folder,
}

/// One player under test, and how time passes for it.
trait Driver {
    fn player(&self) -> &dyn Player;
    /// The media for `clip`; the fake also scripts its next open.
    fn media(&self, clip: Clip) -> Media;
    /// Lets a little time pass.
    fn tick(&self);
    /// How many ticks make [`WAIT`].
    fn ticks(&self) -> u32;
    /// mpv is killed from outside with SIGKILL.
    fn crash(&self);
    /// How many mpv processes run.
    fn processes(&self) -> usize;
    /// What mpv holds that it should not: sockets other than its IPC
    /// socket, files open for writing outside its folders.
    fn audit(&self) -> Vec<String>;
}

fn t(secs: f64) -> MediaTime {
    MediaTime::from_secs(secs).unwrap()
}

fn seek(to: f64) -> Control {
    Control::Seek {
        to: SeekTo::Absolute(t(to)),
        precision: SeekPrecision::Exact,
    }
}

fn near(a: Option<MediaTime>, b: f64) -> bool {
    a.is_some_and(|a| (a.as_secs() - b).abs() < 1.0)
}

/// A session on one driver: every event is kept, in order, for the
/// ordering rules checked at the end.
struct Session<'a> {
    d: &'a dyn Driver,
    events: async_channel::Receiver<PlayerEvent>,
    log: RefCell<Vec<PlayerEvent>>,
    cursor: Cell<usize>,
}

impl<'a> Session<'a> {
    fn new(d: &'a dyn Driver) -> Self {
        Self {
            d,
            events: d.player().events(),
            log: RefCell::new(Vec::new()),
            cursor: Cell::new(0),
        }
    }

    fn p(&self) -> &dyn Player {
        self.d.player()
    }

    fn drain(&self) {
        let mut log = self.log.borrow_mut();
        while let Ok(e) = self.events.try_recv() {
            if let PlayerEvent::State(s) = &e {
                let problems = snapshot_problems(s);
                assert!(problems.is_empty(), "{problems:?} in {s:?}");
            }
            log.push(e);
        }
    }

    /// Waits for an event `want` accepts after the last one waited for.
    fn wait(&self, what: &str, want: impl Fn(&PlayerEvent) -> bool) -> PlayerEvent {
        for _ in 0..self.d.ticks() {
            self.drain();
            let log = self.log.borrow();
            if let Some(i) = log[self.cursor.get()..].iter().position(&want) {
                let at = self.cursor.get() + i;
                self.cursor.set(at + 1);
                let problems = self.d.audit();
                assert!(problems.is_empty(), "{problems:?} after {what}");
                return log[at].clone();
            }
            drop(log);
            self.d.tick();
        }
        let log = self.log.borrow();
        let tail: Vec<_> = log[self.cursor.get()..]
            .iter()
            .filter(|e| !matches!(e, PlayerEvent::State(_)))
            .collect();
        panic!("no {what}; since the last wait: {tail:?}");
    }

    /// Waits for a published state `want` accepts.
    fn state(&self, what: &str, want: impl Fn(&Snapshot) -> bool) -> Snapshot {
        match self.wait(what, |e| matches!(e, PlayerEvent::State(s) if want(s))) {
            PlayerEvent::State(s) => *s,
            _ => unreachable!(),
        }
    }

    fn open(&self, clip: Clip) -> LoadId {
        self.p().open(self.d.media(clip)).unwrap()
    }

    fn control(&self, control: Control) {
        self.p().control(control).unwrap();
    }

    fn loaded(&self, load: LoadId) {
        self.wait("file-loaded", |e| *e == PlayerEvent::FileLoaded { load });
    }

    fn ended(&self, load: LoadId, reason: impl Fn(EndReason) -> bool) -> PlayerEvent {
        let e = self.wait(
            "ended",
            |e| matches!(e, PlayerEvent::Ended { load: l, .. } if *l == load),
        );
        let PlayerEvent::Ended { reason: r, .. } = e else {
            unreachable!()
        };
        assert!(reason(r), "load {load:?} ended as {r:?}");
        e
    }

    fn failed(&self, load: Option<LoadId>, what: &'static str, failure: Failure) {
        let e = self.wait(what, |e| matches!(e, PlayerEvent::Failed { .. }));
        assert_eq!(
            e,
            PlayerEvent::Failed {
                load,
                what,
                failure
            }
        );
    }

    /// Lets `n` ticks pass.
    fn pass(&self, n: u32) {
        for _ in 0..n {
            self.d.tick();
        }
        self.drain();
    }
}

/// The contract, step by step.
#[expect(clippy::too_many_lines, reason = "one session, step by step")]
fn contract(d: &dyn Driver) {
    let s = Session::new(d);
    // Nothing runs before the first open.
    let first = s.p().snapshot();
    assert!(!first.running && first.idle && first.load.is_none());
    assert_eq!(d.processes(), 0);
    // Audio settings are kept for later; a control that needs a file
    // fails.
    s.control(Control::Volume(30.0));
    s.control(Control::Mute(true));
    s.control(Control::Play);
    s.failed(None, "play", Failure::NotLoaded);
    assert_eq!(d.processes(), 0);

    // Open, resumed at 2 s, with an external subtitle track.
    let one = s.open(Clip::MainWithSubs);
    s.loaded(one);
    let st = s.state("the tracks", |st| {
        st.load == Some(one)
            && st.tracks.of_kind(TrackKind::Sub).count() == 1
            && st.duration.is_some()
            && st.title.is_some()
            && st.chapters.chapters.len() == 2
    });
    assert!(st.running && st.loaded && !st.idle && !st.eof);
    assert_eq!(st.title.as_deref(), Some(TITLE));
    assert!(near(st.duration, f64::from(MAIN_SECS)), "{:?}", st.duration);
    assert!(
        st.position.is_some_and(|p| p.as_secs() >= 1.9),
        "{:?}",
        st.position
    );
    assert!((st.volume - 30.0).abs() < 0.01 && st.muted, "{st:?}");
    let audio: Vec<Track> = st.tracks.of_kind(TrackKind::Audio).cloned().collect();
    let langs: Vec<_> = audio.iter().map(|a| a.lang.as_deref()).collect();
    assert_eq!(langs, [Some("jpn"), Some("eng")]);
    assert_eq!(
        st.tracks.selected(TrackKind::Audio).map(|a| a.id),
        Some(audio[0].id)
    );
    let sub = st.tracks.of_kind(TrackKind::Sub).next().unwrap().clone();
    assert!(sub.external && sub.selected, "{sub:?}");
    assert_eq!(sub.title.as_deref(), Some("Example Subs"));
    assert_eq!(sub.lang.as_deref(), Some("en"));
    let starts: Vec<f64> = st
        .chapters
        .chapters
        .iter()
        .map(|c| c.time.as_secs())
        .collect();
    assert_eq!(starts, [5.0, 30.0]);
    let titles: Vec<_> = st
        .chapters
        .chapters
        .iter()
        .map(|c| c.title.as_deref())
        .collect();
    assert_eq!(titles, [Some("Opening"), Some("Part A")]);
    // Before the first chapter there is no current one.
    assert_eq!(st.chapter, None);
    assert_eq!(d.processes(), 1);

    // The previous chapter from before the first goes to the start, and
    // is no seek forward of the user's.
    s.control(Control::Chapter(Step::Previous));
    let st = s.state("the start", |st| {
        st.position.is_some_and(|p| p.as_secs() < 1.0) && !st.seeking
    });
    assert_eq!(st.chapter, None);
    assert_eq!(st.progress.sought, Duration::ZERO);
    // The next one goes to the first chapter, and counts as sought.
    s.control(Control::Chapter(Step::Next));
    let st = s.state("the first chapter", |st| {
        near(st.position, 5.0) && st.chapter == Some(0)
    });
    assert!(
        st.progress.sought >= Duration::from_millis(4500),
        "{:?}",
        st.progress
    );
    // An absolute seek restarts playback.
    s.control(seek(20.0));
    s.wait("restart", |e| {
        *e == PlayerEvent::PlaybackRestart { load: one }
    });
    s.state("the seek", |st| {
        near(st.position, 20.0) && !st.seeking && st.chapter == Some(0)
    });
    // A relative seek forward counts by its distance.
    let before = s.p().snapshot().progress.sought;
    s.control(Control::Seek {
        to: SeekTo::Relative(3.0),
        precision: SeekPrecision::Keyframes,
    });
    let st = s.state("the relative seek", |st| st.progress.sought > before);
    let gained = st.progress.sought.checked_sub(before).unwrap();
    assert!(
        gained > Duration::from_millis(2500) && gained < Duration::from_millis(3500),
        "{gained:?}"
    );
    // A subtitle switch refreshes with a seek in place.
    s.control(Control::SubtitleTrack(TrackSelection::Id(sub.id)));
    s.wait("the refresh", |e| {
        *e == PlayerEvent::PlaybackRestart { load: one }
    });
    s.control(Control::Pause);
    s.state("paused", |st| st.paused);
    s.control(Control::Volume(40.0));
    s.control(Control::AudioTrack(TrackSelection::Id(audio[1].id)));
    let st = s.state("the audio switch", |st| {
        (st.volume - 40.0).abs() < 0.01
            && st
                .tracks
                .selected(TrackKind::Audio)
                .is_some_and(|t| t.id == audio[1].id)
    });
    assert!(st.paused);
    for control in [
        Control::SubtitleVisible(false),
        Control::SubtitleDelay(0.5),
        Control::FrameStep(Step::Next),
        Control::KeyframeSeeks(true),
        Control::Screenshot(ScreenshotKind::WithSubtitles),
        Control::Speed(1.5),
        Control::Play,
    ] {
        s.control(control);
    }
    let st = s.state("playing again", |st| {
        !st.paused && (st.speed - 1.5).abs() < 0.01
    });
    assert!(!st.progress.watched, "{:?}", st.progress);
    s.drain();
    assert!(
        !s.log
            .borrow()
            .iter()
            .any(|e| matches!(e, PlayerEvent::Watched { .. })),
        "watched early"
    );

    // Seeking past the threshold (85% of 70 s) after covering it with
    // the user's own seeks: watched, once.
    s.control(seek(62.0));
    let watched = s.wait("watched", |e| matches!(e, PlayerEvent::Watched { .. }));
    assert!(
        matches!(watched, PlayerEvent::Watched { load, progress } if load == one && progress.watched)
    );
    // To the end: mpv holds the last frame, paused, and the load goes on.
    s.control(seek(69.5));
    s.wait("the end", |e| *e == PlayerEvent::EndReached { load: one });
    let st = s.state("eof, paused", |st| st.eof && st.paused);
    assert!(st.loaded && st.load == Some(one), "{st:?}");
    assert!(st.progress.watched);
    // A seek back leaves the end, still paused; passing the threshold
    // again is no second watched.
    s.control(seek(40.0));
    let st = s.state("back from the end", |st| !st.eof && near(st.position, 40.0));
    assert!(st.paused, "{st:?}");
    s.control(Control::Play);
    s.control(seek(62.0));
    s.state("past the threshold again", |st| {
        near(st.position, 62.0) && !st.paused
    });

    // The next file replaces it, in the same process. The volume, mute
    // and speed are kept; tracks and chapters are the new file's.
    let two = s.open(Clip::Second);
    let ended = s.ended(one, |r| r == EndReason::Replaced);
    assert!(matches!(ended, PlayerEvent::Ended { progress, .. } if progress.watched));
    s.loaded(two);
    let st = s.state("the mp4", |st| {
        st.load == Some(two)
            && st.title.as_deref() == Some("Example Show - 02")
            && st.duration.is_some()
    });
    assert!(
        near(st.duration, f64::from(SECOND_SECS)),
        "{:?}",
        st.duration
    );
    assert_eq!(st.tracks.of_kind(TrackKind::Audio).count(), 1);
    assert_eq!(st.tracks.of_kind(TrackKind::Sub).count(), 0);
    assert!(st.chapters.chapters.is_empty() && st.chapter.is_none());
    assert!(!st.progress.watched && st.progress.sought == Duration::ZERO);
    assert!((st.volume - 40.0).abs() < 0.01 && st.muted && (st.speed - 1.5).abs() < 0.01);
    assert_eq!(d.processes(), 1);
    // No chapters: the step is refused.
    s.control(Control::Chapter(Step::Next));
    s.failed(
        Some(two),
        "chapter",
        Failure::Refused(MpvError::CommandFailed),
    );
    s.control(Control::Screenshot(ScreenshotKind::Video));

    // Stop: idle, mpv stays.
    s.p().stop().unwrap();
    s.ended(two, |r| r == EndReason::Stopped);
    let st = s.state("idle", |st| st.idle && !st.loaded && st.load.is_none());
    assert!(st.running);
    s.control(Control::Play);
    s.failed(None, "play", Failure::NotLoaded);

    // Killed from outside: the load ends, the exit is reported, and the
    // next open starts a new process with the kept settings.
    let three = s.open(Clip::Main);
    s.loaded(three);
    s.state("playing three", |st| {
        st.load == Some(three) && st.duration.is_some()
    });
    d.crash();
    s.ended(three, |r| r == EndReason::Exited);
    let exited = s.wait("exited", |e| matches!(e, PlayerEvent::Exited { .. }));
    assert_eq!(
        exited,
        PlayerEvent::Exited {
            requested: false,
            killed: false,
            signal: Some(9)
        }
    );
    // The state that says so came right before the exit.
    let st = s.p().snapshot();
    assert!(!st.running && st.idle && st.load.is_none(), "{st:?}");
    s.control(Control::Play);
    s.failed(None, "play", Failure::NotLoaded);
    assert_eq!(d.processes(), 0);
    let four = s.open(Clip::Main);
    s.loaded(four);
    let st = s.state("restarted", |st| {
        st.running && st.load == Some(four) && (st.volume - 40.0).abs() < 0.01
    });
    assert!(st.muted && (st.speed - 1.5).abs() < 0.01, "{st:?}");
    assert_eq!(d.processes(), 1);

    // Quit ends the load and the process.
    s.p().quit().unwrap();
    s.ended(four, |r| r == EndReason::Quit);
    let exited = s.wait("exited", |e| matches!(e, PlayerEvent::Exited { .. }));
    assert_eq!(
        exited,
        PlayerEvent::Exited {
            requested: true,
            killed: false,
            signal: None
        }
    );
    assert!(!s.p().snapshot().running);
    assert_eq!(d.processes(), 0);

    // A file mpv cannot play fails; one that fails the checks is refused
    // before mpv sees it.
    let five = s.open(Clip::Junk);
    s.ended(five, |r| r == EndReason::Failed);
    let six = s.open(Clip::Folder);
    s.ended(six, |r| {
        r == EndReason::Refused(TargetError::NotRegularFile)
    });
    s.p().quit().unwrap();
    s.wait("exited", |e| {
        matches!(
            e,
            PlayerEvent::Exited {
                requested: true,
                ..
            }
        )
    });
    s.pass(5);
    assert_eq!(d.processes(), 0);

    let log = s.log.borrow();
    ordering(&log, &[one, two, three, four, five, six]);
    let failed: Vec<_> = log
        .iter()
        .filter_map(|e| match e {
            PlayerEvent::Failed { what, .. } => Some(*what),
            _ => None,
        })
        .collect();
    assert_eq!(failed, ["play", "chapter", "play", "play"]);
}

/// The ordering rules, for every load: one `Ended`, nothing after it;
/// `FileLoaded` at most once and before anything else of its load;
/// `Watched` at most once, before `Ended`, and only when `Ended` says
/// watched; a load that loaded ends right after a state without it; an
/// exit comes right after a state that is not running.
fn ordering(log: &[PlayerEvent], loads: &[LoadId]) {
    let of = |e: &PlayerEvent| match e {
        PlayerEvent::FileLoaded { load }
        | PlayerEvent::PlaybackRestart { load }
        | PlayerEvent::EndReached { load }
        | PlayerEvent::Watched { load, .. }
        | PlayerEvent::Ended { load, .. } => Some(*load),
        PlayerEvent::Failed { load, .. } => *load,
        _ => None,
    };
    for &load in loads {
        let mine: Vec<(usize, &PlayerEvent)> = log
            .iter()
            .enumerate()
            .filter(|(_, e)| of(e) == Some(load))
            .collect();
        let ended: Vec<_> = mine
            .iter()
            .filter(|(_, e)| matches!(e, PlayerEvent::Ended { .. }))
            .collect();
        assert_eq!(ended.len(), 1, "{load:?}: {mine:?}");
        let (end_at, end) = *ended[0];
        assert_eq!(
            mine.last().map(|m| m.0),
            Some(end_at),
            "{load:?} has events after its end"
        );
        let loaded: Vec<_> = mine
            .iter()
            .filter(|(_, e)| matches!(e, PlayerEvent::FileLoaded { .. }))
            .collect();
        assert!(loaded.len() <= 1, "{load:?}");
        if let Some((at, _)) = loaded.first() {
            assert!(
                mine.iter()
                    .filter(|(_, e)| !matches!(e, PlayerEvent::Failed { .. }))
                    .all(|(i, _)| i >= at),
                "{load:?}: something before file-loaded: {mine:?}"
            );
            assert!(
                matches!(&log[end_at - 1], PlayerEvent::State(st) if st.load != Some(load)),
                "{load:?}: no state right before its end: {:?}",
                log[end_at - 1]
            );
        }
        let watched = mine
            .iter()
            .filter(|(_, e)| matches!(e, PlayerEvent::Watched { .. }))
            .count();
        assert!(watched <= 1, "{load:?} watched {watched} times");
        let PlayerEvent::Ended { progress, .. } = end else {
            unreachable!()
        };
        assert_eq!(progress.watched, watched == 1, "{load:?}");
    }
    for (i, e) in log.iter().enumerate() {
        if matches!(e, PlayerEvent::Exited { .. }) {
            assert!(
                matches!(&log[i - 1], PlayerEvent::State(st) if !st.running),
                "no state right before an exit: {:?}",
                log[i - 1]
            );
        }
    }
}

// The fake.

/// What the fake is told each clip is: what mpv reports for the
/// generated files.
struct Fake {
    player: FakePlayer,
}

fn track(id: u16, kind: TrackKind, lang: Option<&str>, selected: bool) -> Track {
    Track {
        id: TrackId::new(id).unwrap(),
        kind,
        lang: lang.map(str::to_owned),
        title: None,
        default: id == 1,
        forced: false,
        external: false,
        selected,
    }
}

impl Driver for Fake {
    fn player(&self) -> &dyn Player {
        &self.player
    }

    fn media(&self, clip: Clip) -> Media {
        let main = || {
            FakeMedia::lasting(f64::from(MAIN_SECS))
                .with_tracks(TrackList {
                    tracks: vec![
                        track(1, TrackKind::Video, None, true),
                        track(1, TrackKind::Audio, Some(AUDIO[0]), true),
                        track(2, TrackKind::Audio, Some(AUDIO[1]), false),
                    ],
                    truncated: false,
                })
                .with_chapters(ChapterList {
                    // Out of order on purpose: mpv sorts them.
                    chapters: CHAPTERS
                        .iter()
                        .rev()
                        .map(|(start, title)| Chapter {
                            title: Some((*title).to_owned()),
                            time: t(f64::from(*start)),
                        })
                        .collect(),
                    truncated: false,
                })
        };
        let (script, path, container, title) = match clip {
            Clip::MainWithSubs | Clip::Main => (main(), "/m/a.mkv", Container::Matroska, TITLE),
            Clip::Second => (
                FakeMedia::lasting(f64::from(SECOND_SECS)).with_tracks(TrackList {
                    tracks: vec![
                        track(1, TrackKind::Video, None, true),
                        track(1, TrackKind::Audio, None, true),
                    ],
                    truncated: false,
                }),
                "/m/b.mp4",
                Container::Mp4,
                "Example Show - 02",
            ),
            Clip::Junk => (
                FakeMedia::default().with_outcome(FakeOutcome::FailsToLoad),
                "/m/c.mkv",
                Container::Matroska,
                "x",
            ),
            Clip::Folder => (
                FakeMedia::default()
                    .with_outcome(FakeOutcome::Refused(TargetError::NotRegularFile)),
                "/m",
                Container::Matroska,
                "x",
            ),
        };
        self.player.script(script);
        let media = Media::new(Location::file(Path::new(path)).unwrap(), container, title).unwrap();
        match clip {
            Clip::MainWithSubs => with_subs(media, Path::new("/m/a.srt")),
            _ => media,
        }
    }

    fn tick(&self) {
        self.player.advance(Duration::from_millis(50));
    }

    fn ticks(&self) -> u32 {
        200
    }

    fn crash(&self) {
        self.player.exit(false, Some(9));
    }

    fn processes(&self) -> usize {
        usize::from(self.player.snapshot().running)
    }

    fn audit(&self) -> Vec<String> {
        Vec::new()
    }
}

fn with_subs(media: Media, srt: &Path) -> Media {
    media
        .start_at(t(2.0))
        .subtitle(
            ExternalTrack::new(Location::file(srt).unwrap())
                .titled("Example Subs")
                .lang("en")
                .selected(true),
        )
        .unwrap()
}

#[test]
fn the_contract_holds_on_the_fake() {
    contract(&Fake {
        player: FakePlayer::new(),
    });
}

// mpv.

struct Mpv {
    rig: MpvRig,
    media: tempfile::TempDir,
    main: PathBuf,
    second: PathBuf,
    junk: PathBuf,
    srt: PathBuf,
}

impl Mpv {
    fn new() -> Option<Self> {
        if !have_ffmpeg() {
            return None;
        }
        let rig = MpvRig::new(false)?;
        let media = support::private_dir();
        let path = |name: &str| media.path().join(name);
        let (main, second, junk, srt) = (
            path("Example Show - 01.mkv"),
            path("Example Show - 02.mp4"),
            path("Example Show - 03.mkv"),
            path("Example Show - 01.srt"),
        );
        assert!(clip(&main, MAIN_SECS, &AUDIO, &CHAPTERS, &[]));
        assert!(clip(&second, SECOND_SECS, &["und"], &[], &[]));
        std::fs::write(&junk, b"not a video").unwrap();
        std::fs::write(&srt, "1\n00:00:00,000 --> 00:01:09,000\nExample line\n").unwrap();
        Some(Self {
            rig,
            media,
            main,
            second,
            junk,
            srt,
        })
    }
}

impl Driver for Mpv {
    fn player(&self) -> &dyn Player {
        &self.rig.player
    }

    fn media(&self, clip: Clip) -> Media {
        let at = |path: &Path, container, title| {
            Media::new(Location::file(path).unwrap(), container, title).unwrap()
        };
        match clip {
            Clip::MainWithSubs => with_subs(at(&self.main, Container::Matroska, TITLE), &self.srt),
            Clip::Main => at(&self.main, Container::Matroska, TITLE),
            Clip::Second => at(&self.second, Container::Mp4, "Example Show - 02"),
            Clip::Junk => at(&self.junk, Container::Matroska, "x"),
            Clip::Folder => at(self.main.parent().unwrap(), Container::Matroska, "x"),
        }
    }

    fn tick(&self) {
        thread::sleep(Duration::from_millis(5));
    }

    fn ticks(&self) -> u32 {
        u32::try_from(WAIT.as_millis() / 5).unwrap()
    }

    fn crash(&self) {
        let pid = self.rig.pid().expect("mpv runs");
        let status = Process::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn processes(&self) -> usize {
        support::mpv_children(self.rig.runtime.path()).len()
    }

    fn audit(&self) -> Vec<String> {
        let Some(pid) = self.rig.pid() else {
            return Vec::new();
        };
        let mut problems = support::socket_problems(pid);
        problems.extend(support::writes_outside(pid, &self.rig.allowed()));
        problems
    }
}

#[test]
fn slow_the_contract_holds_on_mpv() {
    let Some(mpv) = Mpv::new() else {
        return;
    };
    let beside = support::tree(mpv.media.path());
    contract(&mpv);
    // The two screenshots went to the screenshot folder, named by our
    // template, never by the file.
    let shots: Vec<String> = std::fs::read_dir(mpv.rig.shot_folder())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(shots.len(), 2, "{shots:?}");
    let prefix = format!("{}-", domain::product::BINARY);
    assert!(shots.iter().all(|s| s.starts_with(&prefix)), "{shots:?}");
    // Nothing else was written beside the media, nor in HOME.
    assert_eq!(support::tree(mpv.media.path()), beside);
    let home = support::tree(mpv.rig.home.path());
    assert!(home.is_empty(), "{home:?}");
    assert_eq!(mpv.rig.player.dropped_events(), 0);
    mpv.rig.player.shutdown();
}
