// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A [`Player`] with a scriptable timeline, for the app's tests.
//!
//! Nothing runs on its own: time passes when the test calls
//! [`FakePlayer::advance`], and position, end of file and the watch
//! clock follow it as they would in mpv. Each open takes the next
//! scripted [`FakeMedia`] (a 24-minute file by default), which says how
//! long the file is, what tracks and chapters it has, and whether it
//! plays at all. The file system is never touched: paths are not
//! checked to exist.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};

use crate::clock::{Sample, WatchClock};
use crate::contract::{
    Control, EndReason, ExternalTrack, Failure, LoadId, Location, Media, Player, PlayerError,
    PlayerEvent, SeekTo, Snapshot, chapter_target,
};
use crate::ipc::{
    ChapterList, MAX_TAG_BYTES, MAX_TEXT_BYTES, MediaTime, MpvError, TargetError, Track, TrackId,
    TrackKind, TrackList, TrackSelection,
};

/// How far one step of [`FakePlayer::advance`] goes at most: the rate at
/// which a real player publishes its state.
pub const FAKE_TICK: Duration = Duration::from_millis(250);

/// The events the fake queues before it drops and counts them.
const QUEUE: usize = 1024;

/// What happens when a file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeOutcome {
    /// It loads and plays.
    Plays,
    /// mpv cannot load it: [`EndReason::Failed`].
    FailsToLoad,
    /// mpv cannot be started: [`EndReason::Unavailable`].
    Unavailable,
    /// The path fails its checks: [`EndReason::Refused`].
    Refused(TargetError),
}

/// A scripted file.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeMedia {
    /// The duration the file claims.
    pub duration: Option<MediaTime>,
    /// Its embedded tracks; external ones from [`Media`] are added after.
    pub tracks: TrackList,
    /// Its chapters.
    pub chapters: ChapterList,
    /// Whether it plays.
    pub outcome: FakeOutcome,
}

impl Default for FakeMedia {
    /// A 24-minute file with no tracks or chapters, that plays.
    fn default() -> Self {
        Self::lasting(24.0 * 60.0)
    }
}

impl FakeMedia {
    /// A file of `secs` seconds that plays.
    ///
    /// # Panics
    ///
    /// When `secs` is not a valid media time.
    #[must_use]
    pub fn lasting(secs: f64) -> Self {
        Self {
            duration: Some(MediaTime::from_secs(secs).expect("a valid duration")),
            tracks: TrackList::default(),
            chapters: ChapterList::default(),
            outcome: FakeOutcome::Plays,
        }
    }

    /// The same file, with another outcome.
    #[must_use]
    pub fn with_outcome(mut self, outcome: FakeOutcome) -> Self {
        self.outcome = outcome;
        self
    }

    /// The same file, with these embedded tracks.
    #[must_use]
    pub fn with_tracks(mut self, tracks: TrackList) -> Self {
        self.tracks = tracks;
        self
    }

    /// The same file, with these chapters.
    #[must_use]
    pub fn with_chapters(mut self, chapters: ChapterList) -> Self {
        self.chapters = chapters;
        self
    }
}

/// A call the fake received, for assertions.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Call {
    /// [`Player::open`].
    Open {
        /// The id it returned.
        load: LoadId,
        /// The cleaned title.
        title: String,
        /// It was a stream URL, not a file.
        stream: bool,
        /// Where it started.
        start: Option<MediaTime>,
        /// External subtitle tracks.
        subtitles: usize,
        /// External audio tracks.
        audio: usize,
        /// Keyframe seeks were asked for.
        keyframe_seeks: bool,
    },
    /// [`Player::control`].
    Control(Control),
    /// [`Player::stop`].
    Stop,
    /// [`Player::quit`].
    Quit,
}

struct Current {
    load: LoadId,
    clock: WatchClock,
}

struct Inner {
    next_load: u64,
    script: VecDeque<FakeMedia>,
    current: Option<Current>,
    snapshot: Snapshot,
    origin: Instant,
    elapsed: Duration,
    calls: Vec<Call>,
    busy: bool,
    refuse: Option<MpvError>,
    closed: bool,
    dropped: u64,
    events: Sender<PlayerEvent>,
}

/// A scriptable [`Player`] for tests.
pub struct FakePlayer {
    inner: Mutex<Inner>,
    events: Receiver<PlayerEvent>,
}

impl std::fmt::Debug for FakePlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakePlayer").finish_non_exhaustive()
    }
}

impl Default for FakePlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl FakePlayer {
    /// A player with nothing loaded and no mpv running.
    #[must_use]
    pub fn new() -> Self {
        let (tx, events) = async_channel::bounded(QUEUE);
        Self {
            inner: Mutex::new(Inner {
                next_load: 1,
                script: VecDeque::new(),
                current: None,
                snapshot: Snapshot::default(),
                origin: Instant::now(),
                elapsed: Duration::ZERO,
                calls: Vec::new(),
                busy: false,
                refuse: None,
                closed: false,
                dropped: 0,
                events: tx,
            }),
            events,
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The file the next open gets; without one, [`FakeMedia::default`].
    pub fn script(&self, media: FakeMedia) {
        self.inner().script.push_back(media);
    }

    /// Lets `by` pass: playback advances at its speed while playing, in
    /// steps of at most [`FAKE_TICK`], each published as a state.
    pub fn advance(&self, by: Duration) {
        let mut inner = self.inner();
        let mut left = by;
        while !left.is_zero() {
            let step = left.min(FAKE_TICK);
            left -= step;
            inner.elapsed += step;
            if inner.snapshot.playing()
                && let Some(pos) = inner.snapshot.position
            {
                let mut next = pos.as_secs() + step.as_secs_f64() * inner.snapshot.speed;
                if let Some(d) = inner.snapshot.duration {
                    next = next.min(d.as_secs());
                }
                inner.snapshot.position = MediaTime::from_secs(next);
            }
            inner.sample();
            let at_end = match (inner.snapshot.position, inner.snapshot.duration) {
                (Some(p), Some(d)) => inner.snapshot.loaded && !inner.snapshot.eof && p >= d,
                _ => false,
            };
            if at_end {
                inner.end_reached();
            }
            inner.publish();
        }
    }

    /// The file reports `to` as its position on its own, as a timestamp
    /// jump in hostile media would: not a seek of the user's.
    pub fn jump(&self, to: MediaTime) {
        let mut inner = self.inner();
        inner.snapshot.position = Some(to);
        inner.sample();
        inner.publish();
    }

    /// The file now claims `duration`.
    pub fn set_duration(&self, duration: Option<MediaTime>) {
        let mut inner = self.inner();
        inner.snapshot.duration = duration;
        inner.sample();
        inner.publish();
    }

    /// Waiting for data, or not.
    pub fn set_buffering(&self, on: bool) {
        let mut inner = self.inner();
        inner.sample();
        inner.snapshot.buffering = on;
        inner.publish();
    }

    /// mpv goes away on its own (its window closed, or it crashed).
    pub fn exit(&self, killed: bool, signal: Option<i32>) {
        let mut inner = self.inner();
        inner.end(EndReason::Exited);
        inner.snapshot.running = false;
        inner.snapshot.idle = true;
        inner.publish();
        inner.emit(PlayerEvent::Exited {
            requested: false,
            killed,
            signal,
        });
    }

    /// Every call from now on returns [`PlayerError::Busy`], or no longer
    /// does.
    pub fn set_busy(&self, busy: bool) {
        self.inner().busy = busy;
    }

    /// Controls that reach mpv fail with `error` from now on, or no
    /// longer do.
    pub fn refuse_controls(&self, error: Option<MpvError>) {
        self.inner().refuse = error;
    }

    /// Every call from now on returns [`PlayerError::Closed`].
    pub fn close(&self) {
        self.inner().closed = true;
    }

    /// The calls received so far.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.inner().calls.clone()
    }

    /// Events dropped because the queue was full.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.inner().dropped
    }

    fn admit(&self) -> Result<MutexGuard<'_, Inner>, PlayerError> {
        let inner = self.inner();
        if inner.closed {
            return Err(PlayerError::Closed);
        }
        if inner.busy {
            return Err(PlayerError::Busy);
        }
        Ok(inner)
    }
}

impl Inner {
    fn now(&self) -> Instant {
        self.origin + self.elapsed
    }

    fn emit(&mut self, event: PlayerEvent) {
        if !crate::contract::offer(&self.events, event) {
            self.dropped += 1;
        }
    }

    fn publish(&mut self) {
        self.snapshot.chapter = current_chapter(&self.snapshot);
        let snapshot = Box::new(self.snapshot.clone());
        self.emit(PlayerEvent::State(snapshot));
    }

    /// Feeds the clock the current state, and reports a new watched.
    fn sample(&mut self) {
        let now = self.now();
        let sample = Sample {
            position: self.snapshot.position,
            duration: self.snapshot.duration,
            playing: self.snapshot.playing(),
            speed: self.snapshot.speed,
        };
        if let Some(current) = &mut self.current {
            current.clock.sample(now, &sample);
        }
        self.after_clock();
    }

    fn after_clock(&mut self) {
        let Some(current) = &self.current else {
            return;
        };
        let progress = current.clock.progress();
        let newly = progress.watched && !self.snapshot.progress.watched;
        let load = current.load;
        self.snapshot.progress = progress;
        if newly {
            self.emit(PlayerEvent::Watched { load, progress });
        }
    }

    fn end_reached(&mut self) {
        let Some(load) = self.snapshot.load else {
            return;
        };
        // mpv's `keep-open` pauses on the last frame.
        self.snapshot.eof = true;
        self.snapshot.paused = true;
        if let Some(current) = &mut self.current {
            current.clock.end_of_file();
        }
        self.after_clock();
        self.emit(PlayerEvent::EndReached { load });
    }

    /// Ends the current load, if any, with `reason`.
    fn end(&mut self, reason: EndReason) {
        let Some(current) = self.current.take() else {
            return;
        };
        self.snapshot.new_load(None);
        self.snapshot.idle = true;
        self.publish();
        self.emit(PlayerEvent::Ended {
            load: current.load,
            reason,
            progress: current.clock.progress(),
        });
    }

    fn fail(&mut self, what: &'static str, failure: Failure) {
        let load = self.snapshot.load;
        self.emit(PlayerEvent::Failed {
            load,
            what,
            failure,
        });
    }

    fn open(&mut self, load: LoadId, media: &Media, script: FakeMedia) {
        self.end(EndReason::Replaced);
        let refused = match script.outcome {
            FakeOutcome::Plays => None,
            FakeOutcome::FailsToLoad => Some(EndReason::Failed),
            FakeOutcome::Unavailable => Some(EndReason::Unavailable),
            FakeOutcome::Refused(e) => Some(EndReason::Refused(e)),
        };
        if let Some(reason) = refused {
            match reason {
                EndReason::Failed => self.snapshot.running = true,
                EndReason::Unavailable => self.snapshot.running = false,
                _ => {}
            }
            self.emit(PlayerEvent::Ended {
                load,
                reason,
                progress: crate::clock::WatchProgress::default(),
            });
            return;
        }
        self.snapshot.new_load(Some(load));
        // As the worker does: each new load unpauses mpv.
        self.snapshot.paused = false;
        self.snapshot.running = true;
        self.snapshot.idle = false;
        self.snapshot.loaded = true;
        self.snapshot.title = Some(media.title().to_owned());
        self.snapshot.position = Some(media.start.unwrap_or(MediaTime::ZERO));
        self.snapshot.duration = script.duration;
        let mut tracks = script.tracks;
        add_external(&mut tracks, TrackKind::Sub, &media.subtitles);
        add_external(&mut tracks, TrackKind::Audio, &media.audio);
        self.snapshot.tracks = tracks;
        // mpv lists chapters by their start, whatever the file's order.
        let mut chapters = script.chapters;
        chapters
            .chapters
            .sort_by(|a, b| a.time.as_secs().total_cmp(&b.time.as_secs()));
        self.snapshot.chapters = chapters;
        self.current = Some(Current {
            load,
            clock: WatchClock::new(media.threshold).with_credit(media.credit),
        });
        self.sample();
        self.emit(PlayerEvent::FileLoaded { load });
        self.emit(PlayerEvent::PlaybackRestart { load });
        self.publish();
    }

    fn control(&mut self, control: Control) {
        if control.needs_file() && !self.snapshot.loaded {
            self.fail(control.name(), Failure::NotLoaded);
            return;
        }
        if let Some(error) = self.refuse {
            self.fail(control.name(), Failure::Refused(error));
            return;
        }
        // Settle the clock up to now before the state changes.
        self.sample();
        match control {
            Control::Play => self.snapshot.paused = false,
            Control::Pause | Control::FrameStep(_) => self.snapshot.paused = true,
            Control::TogglePause => self.snapshot.paused = !self.snapshot.paused,
            Control::Seek { to, .. } => {
                let from = self.snapshot.position.unwrap_or(MediaTime::ZERO);
                let target = match to {
                    SeekTo::Absolute(t) => t.as_secs(),
                    SeekTo::Relative(d) => from.as_secs() + d,
                };
                self.user_seek(target);
            }
            Control::Chapter(step) => {
                let Some(target) = chapter_target(&self.snapshot, step) else {
                    self.fail(control.name(), Failure::Refused(MpvError::CommandFailed));
                    return;
                };
                self.user_seek(target);
            }
            Control::Speed(s) => self.snapshot.speed = s,
            Control::Volume(v) => self.snapshot.volume = v,
            Control::Mute(m) => self.snapshot.muted = m,
            Control::AudioTrack(t) => select(&mut self.snapshot.tracks, TrackKind::Audio, t),
            Control::SubtitleTrack(t) => {
                select(&mut self.snapshot.tracks, TrackKind::Sub, t);
                // The refresh seek in place that follows a switch.
                if let Some(load) = self.snapshot.load {
                    self.emit(PlayerEvent::PlaybackRestart { load });
                }
            }
            Control::SubtitleVisible(_)
            | Control::SubtitleDelay(_)
            | Control::Screenshot(_)
            | Control::SmallWindow(_)
            | Control::KeyframeSeeks(_) => {}
        }
        self.sample();
        self.publish();
    }

    fn user_seek(&mut self, target: f64) {
        let mut target = target.max(0.0);
        if let Some(d) = self.snapshot.duration {
            target = target.min(d.as_secs());
        }
        let Some(to) = MediaTime::from_secs(target) else {
            return;
        };
        if let Some(current) = &mut self.current {
            current.clock.user_seek(to);
        }
        self.after_clock();
        self.snapshot.position = Some(to);
        self.snapshot.eof = false;
        if let Some(load) = self.snapshot.load {
            self.emit(PlayerEvent::PlaybackRestart { load });
        }
        if self.snapshot.duration.is_some_and(|d| to >= d) {
            self.end_reached();
        }
    }
}

/// The chapter playback is in, as mpv's `chapter` reports it: the last
/// one starting at or before the position, none before the first.
fn current_chapter(snapshot: &Snapshot) -> Option<u16> {
    let pos = snapshot.position?.as_secs();
    let i = snapshot
        .chapters
        .chapters
        .iter()
        .rposition(|c| c.time.as_secs() <= pos)?;
    u16::try_from(i).ok()
}

fn select(tracks: &mut TrackList, kind: TrackKind, selection: TrackSelection) {
    let chosen = match selection {
        TrackSelection::Auto => return,
        TrackSelection::Off => None,
        TrackSelection::Id(id) => Some(id),
    };
    for track in tracks.tracks.iter_mut().filter(|t| t.kind == kind) {
        track.selected = Some(track.id) == chosen;
    }
}

/// Adds external tracks as mpv lists them: after the embedded ones, with
/// the next free ids.
fn add_external(tracks: &mut TrackList, kind: TrackKind, external: &[ExternalTrack]) {
    for track in external {
        let next = tracks.of_kind(kind).map(|t| t.id.get()).max().unwrap_or(0);
        let Some(id) = next.checked_add(1).and_then(TrackId::new) else {
            return;
        };
        if track.select {
            for t in tracks.tracks.iter_mut().filter(|t| t.kind == kind) {
                t.selected = false;
            }
        }
        tracks.tracks.push(Track {
            id,
            kind,
            lang: track
                .lang
                .as_deref()
                .and_then(|l| crate::ipc::clean_text(l, MAX_TAG_BYTES)),
            title: track
                .title
                .as_deref()
                .and_then(|t| crate::ipc::clean_text(t, MAX_TEXT_BYTES)),
            default: false,
            forced: false,
            external: true,
            selected: track.select,
        });
    }
}

impl Player for FakePlayer {
    fn open(&self, media: Media) -> Result<LoadId, PlayerError> {
        let mut inner = self.admit()?;
        let load = LoadId(inner.next_load);
        inner.next_load += 1;
        inner.calls.push(Call::Open {
            load,
            title: media.title().to_owned(),
            stream: matches!(media.location, Location::Loopback(_)),
            start: media.start,
            subtitles: media.subtitles.len(),
            audio: media.audio.len(),
            keyframe_seeks: media.keyframe_seeks,
        });
        let script = inner.script.pop_front().unwrap_or_default();
        inner.open(load, &media, script);
        Ok(load)
    }

    fn control(&self, control: Control) -> Result<(), PlayerError> {
        control.check()?;
        let mut inner = self.admit()?;
        inner.calls.push(Call::Control(control));
        inner.control(control);
        Ok(())
    }

    fn stop(&self) -> Result<(), PlayerError> {
        let mut inner = self.admit()?;
        inner.calls.push(Call::Stop);
        inner.end(EndReason::Stopped);
        Ok(())
    }

    fn quit(&self) -> Result<(), PlayerError> {
        let mut inner = self.admit()?;
        inner.calls.push(Call::Quit);
        inner.end(EndReason::Quit);
        if inner.snapshot.running {
            inner.snapshot.running = false;
            inner.publish();
            inner.emit(PlayerEvent::Exited {
                requested: true,
                killed: false,
                signal: None,
            });
        }
        Ok(())
    }

    fn snapshot(&self) -> Snapshot {
        self.inner().snapshot.clone()
    }

    fn events(&self) -> Receiver<PlayerEvent> {
        self.events.clone()
    }
}

#[cfg(test)]
mod tests;
