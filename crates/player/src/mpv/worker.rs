// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The worker thread behind [`super::MpvPlayer`].

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::{Sender, TrySendError};

use super::{Inbox, PUBLISH_EVERY, Shared};
use crate::clock::{Sample, WatchClock};
use crate::contract::{
    Control, EndReason, ExternalTrack, Failure, LoadId, Location, Media, PlayerEvent, SeekTo,
    Snapshot, chapter_target,
};
use crate::ipc::{
    self, AddFlag, Command, Demuxers, EndReason as MpvEnd, Event, FileOptions, FontsDir, HrSeek,
    LoadMode, MediaTime, PlaylistEntryId, Property, PropertyValue, SeekPrecision, SeekTarget,
    Setting, Step, Target, TargetError,
};
use crate::process::{Exit, LaunchOptions, MpvBinary, MpvProcess, Notice};

/// How long a reply from mpv may take.
const REPLY: Duration = Duration::from_secs(5);

/// How often the worker wakes with nothing to do, to notice a dropped
/// handle.
const IDLE_POLL: Duration = Duration::from_millis(500);

/// Every property the snapshot mirrors.
const OBSERVED: [Property; 14] = [
    Property::TimePos,
    Property::Duration,
    Property::Pause,
    Property::PausedForCache,
    Property::Seeking,
    Property::IdleActive,
    Property::EofReached,
    Property::TrackList,
    Property::ChapterList,
    Property::Chapter,
    Property::Speed,
    Property::Volume,
    Property::Mute,
    Property::MediaTitle,
];

struct Running {
    process: MpvProcess,
    generation: u64,
}

struct Current {
    load: LoadId,
    entry: Option<PlaylistEntryId>,
    clock: WatchClock,
    /// External tracks, added once the file has loaded.
    tracks: Vec<(bool, ExternalTrack)>,
}

/// Volume, mute and speed, kept across loads and processes.
#[derive(Default)]
struct Prefs {
    volume: Option<f64>,
    muted: Option<bool>,
    speed: Option<f64>,
}

pub(super) struct Worker {
    binary: MpvBinary,
    options: LaunchOptions,
    inbox: Receiver<Inbox>,
    notices_to: SyncSender<Inbox>,
    shared: Arc<Shared>,
    events: Sender<PlayerEvent>,
    mpv: Option<Running>,
    generation: u64,
    current: Option<Current>,
    state: Snapshot,
    dirty: bool,
    last_publish: Option<Instant>,
    prefs: Prefs,
}

impl Worker {
    pub(super) fn new(
        binary: MpvBinary,
        options: LaunchOptions,
        inbox: Receiver<Inbox>,
        notices_to: SyncSender<Inbox>,
        shared: Arc<Shared>,
        events: Sender<PlayerEvent>,
    ) -> Self {
        Self {
            binary,
            options,
            inbox,
            notices_to,
            shared,
            events,
            mpv: None,
            generation: 0,
            current: None,
            state: Snapshot::default(),
            dirty: false,
            last_publish: None,
            prefs: Prefs::default(),
        }
    }

    pub(super) fn run(mut self) {
        loop {
            if self.shared.closing.load(Ordering::Relaxed) {
                break;
            }
            let wait = if self.dirty {
                self.last_publish.map_or(Duration::ZERO, |t| {
                    PUBLISH_EVERY.saturating_sub(t.elapsed())
                })
            } else {
                IDLE_POLL
            };
            match self.inbox.recv_timeout(wait) {
                Ok(Inbox::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(item) => self.handle(item),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.dirty
                && self
                    .last_publish
                    .is_none_or(|t| t.elapsed() >= PUBLISH_EVERY)
            {
                self.publish();
            }
        }
        self.quit();
    }

    fn handle(&mut self, item: Inbox) {
        match item {
            Inbox::Open(load, media) => self.open(load, &media),
            Inbox::Control(control) => self.control(control),
            Inbox::Stop => self.stop(),
            Inbox::Quit => self.quit(),
            Inbox::Notice(generation, notice) => {
                if self
                    .mpv
                    .as_ref()
                    .is_some_and(|m| m.generation == generation)
                {
                    match notice {
                        Notice::Event(event) => self.event(event),
                        Notice::Exited(exit) => self.exited(exit),
                    }
                }
            }
            Inbox::Shutdown => {}
        }
    }

    // Publishing.

    fn emit(&self, event: PlayerEvent) {
        match self.events.try_send(event) {
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(_)) => {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn publish(&mut self) {
        *self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = self.state.clone();
        self.emit(PlayerEvent::State(Box::new(self.state.clone())));
        self.dirty = false;
        self.last_publish = Some(Instant::now());
    }

    /// Publishes a pending state before an event that ends something.
    fn flush(&mut self) {
        if self.dirty {
            self.publish();
        }
    }

    fn fail(&self, what: &'static str, failure: Failure) {
        self.emit(PlayerEvent::Failed {
            load: self.current.as_ref().map(|c| c.load),
            what,
            failure,
        });
    }

    // The process.

    fn client(&self) -> Option<&ipc::Client> {
        self.mpv.as_ref().map(|m| m.process.client())
    }

    /// Sends `command` and waits for mpv to accept it.
    fn run_command(&self, command: &Command) -> Result<Option<PropertyValue>, Failure> {
        let client = self.client().ok_or(Failure::Gone)?;
        client
            .send(command)
            .and_then(|ticket| ticket.wait(REPLY))
            .map_err(|e| match e {
                ipc::Error::Mpv(e) => Failure::Refused(e),
                ipc::Error::Timeout | ipc::Error::Busy => Failure::Timeout,
                _ => Failure::Gone,
            })
    }

    /// Starts mpv if it is not running.
    fn ensure_running(&mut self) -> bool {
        if self.mpv.is_some() {
            return true;
        }
        let Ok((process, notices)) = MpvProcess::spawn(&self.binary, &self.options) else {
            return false;
        };
        self.generation += 1;
        let generation = self.generation;
        let client = process.client();
        let tickets: Result<Vec<_>, _> = OBSERVED
            .iter()
            .map(|p| client.observe(*p).map(|(_, t)| t))
            .collect();
        let observed =
            tickets.is_ok_and(|tickets| tickets.into_iter().all(|t| t.wait(REPLY).is_ok()));
        let forward = self.notices_to.clone();
        let forwarder = thread::Builder::new()
            .name("mpv-notices".into())
            .spawn(move || {
                for notice in notices {
                    if forward.send(Inbox::Notice(generation, notice)).is_err() {
                        break;
                    }
                }
            });
        if !observed || forwarder.is_err() {
            // Dropping the process stops it.
            return false;
        }
        self.mpv = Some(Running {
            process,
            generation,
        });
        let prefs = [
            self.prefs.volume.map(Setting::Volume),
            self.prefs.muted.map(Setting::Mute),
            self.prefs.speed.map(Setting::Speed),
        ];
        for setting in prefs.into_iter().flatten() {
            let _ = self.run_command(&Command::Set(setting));
        }
        self.state.running = true;
        self.dirty = true;
        true
    }

    /// mpv went away on its own.
    fn exited(&mut self, exit: Exit) {
        // Dropping the process removes its run folder.
        self.mpv = None;
        self.finish(EndReason::Exited);
        self.state.new_load(None);
        self.state.running = false;
        self.state.idle = true;
        self.dirty = true;
        self.flush();
        self.emit(PlayerEvent::Exited {
            requested: false,
            killed: exit.killed,
            signal: exit.signal(),
        });
    }

    fn quit(&mut self) {
        self.finish(EndReason::Quit);
        let Some(running) = self.mpv.take() else {
            return;
        };
        let exit = running.process.shutdown();
        self.state.new_load(None);
        self.state.running = false;
        self.state.idle = true;
        self.dirty = true;
        self.flush();
        self.emit(PlayerEvent::Exited {
            requested: true,
            killed: exit.killed,
            signal: exit.signal(),
        });
    }

    // Loads.

    /// Ends the current load, if any.
    fn finish(&mut self, reason: EndReason) {
        let Some(current) = self.current.take() else {
            return;
        };
        self.state.new_load(None);
        self.dirty = true;
        self.flush();
        self.emit(PlayerEvent::Ended {
            load: current.load,
            reason,
            progress: current.clock.progress(),
        });
    }

    /// A load that never reached mpv.
    fn refuse(&self, load: LoadId, reason: EndReason) {
        self.emit(PlayerEvent::Ended {
            load,
            reason,
            progress: crate::clock::WatchProgress::default(),
        });
    }

    fn open(&mut self, load: LoadId, media: &Media) {
        self.finish(EndReason::Replaced);
        let checked = resolve(&media.location).and_then(|target| {
            let fonts = media.fonts_dir.as_deref().map(FontsDir::new).transpose()?;
            Ok((target, fonts))
        });
        let (target, fonts_dir) = match checked {
            Ok(checked) => checked,
            Err(e) => return self.refuse(load, EndReason::Refused(e)),
        };
        if !self.ensure_running() {
            self.state.running = false;
            self.dirty = true;
            return self.refuse(load, EndReason::Unavailable);
        }
        let options = FileOptions {
            title: media.title.clone(),
            demuxers: Demuxers::for_container(media.container),
            start: media.start,
            // Always set, so a change during playback is undone when the
            // file ends and never reaches the next one.
            hr_seek: Some(if media.keyframe_seeks {
                HrSeek::No
            } else {
                HrSeek::Default
            }),
            fonts_dir,
        };
        let command = Command::LoadFile {
            target,
            mode: LoadMode::Replace,
            options,
        };
        self.state.new_load(Some(load));
        self.state.idle = false;
        self.state.position = media.start;
        self.dirty = true;
        let tracks = media
            .subtitles
            .iter()
            .map(|t| (true, t.clone()))
            .chain(media.audio.iter().map(|t| (false, t.clone())))
            .collect();
        let Ok(reply) = self.run_command(&command) else {
            self.state.new_load(None);
            return self.refuse(load, EndReason::Failed);
        };
        let entry = match reply {
            Some(PropertyValue::Entry(entry)) => Some(entry),
            _ => None,
        };
        self.current = Some(Current {
            load,
            entry,
            clock: WatchClock::new(media.threshold).with_credit(media.credit),
            tracks,
        });
    }

    fn stop(&mut self) {
        if self.current.is_some() {
            let _ = self.run_command(&Command::Stop);
            self.finish(EndReason::Stopped);
        }
    }

    fn file_loaded(&mut self) {
        let Some(current) = &mut self.current else {
            return;
        };
        if self.state.loaded {
            return;
        }
        let load = current.load;
        let tracks = std::mem::take(&mut current.tracks);
        self.state.loaded = true;
        self.dirty = true;
        for (sub, track) in tracks {
            let what = if sub { "sub-add" } else { "audio-add" };
            let target = match resolve(&track.location) {
                Ok(target) => target,
                Err(e) => {
                    self.fail(what, Failure::BadLocation(e));
                    continue;
                }
            };
            let flag = if track.select {
                AddFlag::Select
            } else {
                AddFlag::Auto
            };
            let (title, lang) = (track.title, track.lang);
            let command = if sub {
                Command::SubAdd {
                    target,
                    flag,
                    title,
                    lang,
                }
            } else {
                Command::AudioAdd {
                    target,
                    flag,
                    title,
                    lang,
                }
            };
            if let Err(failure) = self.run_command(&command) {
                self.fail(what, failure);
            }
        }
        self.emit(PlayerEvent::FileLoaded { load });
    }

    // Events from mpv.

    fn event(&mut self, event: Event) {
        match event {
            Event::FileLoaded => self.file_loaded(),
            Event::PlaybackRestart => {
                if let Some(current) = &self.current
                    && self.state.loaded
                {
                    self.emit(PlayerEvent::PlaybackRestart { load: current.load });
                }
            }
            Event::Seek => {
                if let Some(current) = &mut self.current {
                    current.clock.interrupt();
                }
            }
            Event::EndFile { reason, entry, .. } => {
                let ours = self
                    .current
                    .as_ref()
                    .is_some_and(|c| c.entry.is_none() || c.entry == entry);
                if ours {
                    self.finish(match reason {
                        MpvEnd::Error => EndReason::Failed,
                        MpvEnd::Quit => EndReason::Quit,
                        _ => EndReason::Stopped,
                    });
                }
            }
            Event::PropertyChange {
                property, value, ..
            } => self.property(property, value.as_ref()),
            _ => {}
        }
    }

    fn property(&mut self, property: Property, value: Option<&PropertyValue>) {
        if property != Property::TimePos {
            // Time the clock up to now with the state before the change.
            self.sample();
        }
        let was_eof = self.state.eof;
        let s = &mut self.state;
        match (property, value) {
            (Property::TimePos, v) => s.position = time(v),
            (Property::Duration, v) => s.duration = time(v),
            (Property::Pause, v) => s.paused = flag(v),
            (Property::PausedForCache, v) => s.buffering = flag(v),
            (Property::Seeking, v) => s.seeking = flag(v),
            (Property::IdleActive, v) => s.idle = flag(v),
            (Property::EofReached, v) => s.eof = flag(v),
            (Property::TrackList, Some(PropertyValue::Tracks(t))) => s.tracks.clone_from(t),
            (Property::TrackList, _) => s.tracks = ipc::TrackList::default(),
            (Property::ChapterList, Some(PropertyValue::Chapters(c))) => s.chapters.clone_from(c),
            (Property::ChapterList, _) => s.chapters = ipc::ChapterList::default(),
            (Property::Chapter, Some(PropertyValue::Chapter(c))) => s.chapter = *c,
            (Property::Chapter, _) => s.chapter = None,
            (Property::Speed, Some(PropertyValue::Number(n))) => s.speed = *n,
            (Property::Volume, Some(PropertyValue::Number(n))) => s.volume = *n,
            (Property::Mute, v) => s.muted = flag(v),
            (Property::MediaTitle, Some(PropertyValue::Text(t))) => s.title.clone_from(t),
            (Property::MediaTitle, _) => s.title = None,
            _ => return,
        }
        self.dirty = true;
        if self.current.is_none() {
            return;
        }
        if self.state.eof && !was_eof && self.state.loaded {
            if let Some(current) = &mut self.current {
                current.clock.end_of_file();
            }
            self.after_clock();
            if let Some(load) = self.state.load {
                self.emit(PlayerEvent::EndReached { load });
            }
        }
        self.sample();
    }

    // The watch clock.

    fn sample(&mut self) {
        let sample = Sample {
            position: self.state.position,
            duration: self.state.duration,
            playing: self.state.playing(),
            speed: self.state.speed,
        };
        if let Some(current) = &mut self.current {
            current.clock.sample(Instant::now(), &sample);
        }
        self.after_clock();
    }

    fn after_clock(&mut self) {
        let Some(current) = &self.current else {
            return;
        };
        let progress = current.clock.progress();
        let newly = progress.watched && !self.state.progress.watched;
        if progress != self.state.progress {
            self.state.progress = progress;
            self.dirty = true;
        }
        if newly {
            self.emit(PlayerEvent::Watched {
                load: current.load,
                progress,
            });
        }
    }

    fn user_seek(&mut self, to: f64) {
        let mut to = to.max(0.0);
        if let Some(d) = self.state.duration {
            to = to.min(d.as_secs());
        }
        if let (Some(current), Some(to)) = (&mut self.current, MediaTime::from_secs(to)) {
            current.clock.user_seek(to);
        }
        self.after_clock();
    }

    // Controls.

    fn control(&mut self, control: Control) {
        match control {
            Control::Volume(v) => self.prefs.volume = Some(v),
            Control::Mute(m) => self.prefs.muted = Some(m),
            Control::Speed(s) => self.prefs.speed = Some(s),
            _ => {}
        }
        if self.mpv.is_none() || (control.needs_file() && !self.state.loaded) {
            if control.needs_file() {
                self.fail(control.name(), Failure::NotLoaded);
            }
            return;
        }
        self.sample();
        let position = self.state.position.map_or(0.0, MediaTime::as_secs);
        let target = match control {
            Control::Seek { to, .. } => Some(match to {
                SeekTo::Absolute(t) => t.as_secs(),
                SeekTo::Relative(d) => position + d,
            }),
            Control::Chapter(step) => chapter_target(&self.state, step),
            _ => None,
        };
        if let Err(failure) = self.run_command(&control.command()) {
            self.fail(control.name(), failure);
            return;
        }
        match control {
            Control::Seek { .. } | Control::Chapter(Step::Next) => {
                if let Some(to) = target {
                    self.user_seek(to);
                }
            }
            Control::SubtitleTrack(_) => {
                // A track switched to mid-file can show nothing until
                // the next seek (spike S2, finding 14): refresh in place.
                let refresh = Command::Seek {
                    to: SeekTarget::Relative(0.0),
                    precision: SeekPrecision::Exact,
                };
                let _ = self.run_command(&refresh);
            }
            _ => {}
        }
    }
}

fn resolve(location: &Location) -> Result<Target, TargetError> {
    match location {
        Location::File(path) => Target::file(path),
        Location::Loopback(target) => Ok(target.clone()),
    }
}

fn time(v: Option<&PropertyValue>) -> Option<MediaTime> {
    match v {
        Some(PropertyValue::Time(t)) => Some(*t),
        _ => None,
    }
}

fn flag(v: Option<&PropertyValue>) -> bool {
    matches!(v, Some(PropertyValue::Flag(true)))
}
