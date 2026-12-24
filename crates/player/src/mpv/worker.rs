// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The worker thread behind [`super::MpvPlayer`]: the process, the
//! commands, and publishing. What the state means is [`Mirror`]'s.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::Sender;

use super::mirror::{Mirror, Out};
use super::{Inbox, PUBLISH_EVERY, Shared};
use crate::clock::WatchClock;
use crate::contract::{
    Control, EndReason, ExternalTrack, Failure, LoadId, Location, Media, PlayerEvent, Snapshot,
};
use crate::ipc::{
    self, AddFlag, Command, Demuxers, Event, FileOptions, FontsDir, HrSeek, LoadMode, Property,
    PropertyValue, SeekPrecision, SeekTarget, Setting, Target, TargetError,
};
use crate::process::{Access, Exit, LaunchOptions, MpvBinary, MpvProcess, Notice};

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
    mirror: Mirror,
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
            mirror: Mirror::new(),
            last_publish: None,
            prefs: Prefs::default(),
        }
    }

    pub(super) fn run(mut self) {
        loop {
            if self.shared.closing.load(Ordering::Relaxed) {
                break;
            }
            let wait = if self.mirror.dirty {
                self.last_publish.map_or(Duration::ZERO, |t| {
                    PUBLISH_EVERY.saturating_sub(t.elapsed())
                })
            } else {
                IDLE_POLL
            };
            match self.inbox.recv_timeout(wait) {
                Ok(Inbox::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(item) => self.handle(item),
                Err(RecvTimeoutError::Timeout) => self.reap_if_gone(),
            }
            self.send_out();
            if self.mirror.dirty
                && self
                    .last_publish
                    .is_none_or(|t| t.elapsed() >= PUBLISH_EVERY)
            {
                self.publish();
            }
        }
        self.quit();
        self.send_out();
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

    fn send_out(&mut self) {
        for out in self.mirror.take_out() {
            match out {
                Out::State(state) => self.publish_state(*state),
                Out::Event(event) => self.emit(event),
            }
        }
    }

    fn emit(&self, event: PlayerEvent) {
        if !crate::contract::offer(&self.events, event) {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn publish(&mut self) {
        self.publish_state(self.mirror.state.clone());
    }

    /// Publishes `state`, which may be older than the mirror's: then the
    /// mirror's is still to publish.
    fn publish_state(&mut self, state: Snapshot) {
        self.mirror.dirty = state != self.mirror.state;
        *self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = state.clone();
        self.emit(PlayerEvent::State(Box::new(state)));
        self.last_publish = Some(Instant::now());
    }

    fn fail(&mut self, what: &'static str, failure: Failure) {
        let load = self.mirror.load();
        self.mirror.emit(PlayerEvent::Failed {
            load,
            what,
            failure,
        });
    }

    // The process.

    /// Sends `command` and waits for mpv to accept it.
    fn run_command(&self, command: &Command) -> Result<Option<PropertyValue>, Failure> {
        let running = self.mpv.as_ref().ok_or(Failure::Gone)?;
        running
            .process
            .client()
            .send(command)
            .and_then(|ticket| ticket.wait(REPLY))
            .map_err(|e| failure(&e))
    }

    /// Notices an mpv that has exited when the notice of it did not
    /// come: it is dropped when the notice queue is full (a flood of
    /// events), and without this the worker would keep sending to a dead
    /// process, failing every open.
    fn reap_if_gone(&mut self) {
        let exit = self.mpv.as_ref().and_then(|m| m.process.exit());
        if let Some(exit) = exit {
            self.exited(exit);
        }
    }

    /// Starts mpv if it is not running, or runs in a sandbox that does
    /// not grant what `access` needs: one started for another folder or
    /// stream is stopped first, without a notice (the load it played
    /// has already ended), and a new one started for `access`.
    fn ensure_running(&mut self, access: &Access) -> bool {
        self.reap_if_gone();
        if let Some(running) = self.mpv.take_if(|m| !m.process.covers(access)) {
            // Its notices carry an old generation and are ignored.
            let _ = running.process.shutdown();
            self.mirror.state.running = false;
        }
        if self.mpv.is_some() {
            return true;
        }
        let options = self.options.clone().access(access.clone());
        let Ok((process, notices)) = MpvProcess::spawn(&self.binary, &options) else {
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
        self.mirror.state.running = true;
        self.mirror.dirty = true;
        true
    }

    /// mpv went away on its own.
    fn exited(&mut self, exit: Exit) {
        // Dropping the process removes its run folder.
        self.mpv = None;
        self.mirror.gone(
            EndReason::Exited,
            PlayerEvent::Exited {
                requested: false,
                killed: exit.killed,
                signal: exit.signal(),
            },
        );
    }

    fn quit(&mut self) {
        let Some(running) = self.mpv.take() else {
            self.mirror.finish(EndReason::Quit);
            return;
        };
        let exit = running.process.shutdown();
        self.mirror.gone(
            EndReason::Quit,
            PlayerEvent::Exited {
                requested: true,
                killed: exit.killed,
                signal: exit.signal(),
            },
        );
    }

    // Loads.

    fn open(&mut self, load: LoadId, media: &Media) {
        self.mirror.finish(EndReason::Replaced);
        let checked = resolve(&media.location).and_then(|target| {
            let fonts = media.fonts_dir.as_deref().map(FontsDir::new).transpose()?;
            Ok((target, fonts))
        });
        let (target, fonts_dir) = match checked {
            Ok(checked) => checked,
            Err(e) => {
                self.unload();
                return self.mirror.refused(load, EndReason::Refused(e));
            }
        };
        if !self.ensure_running(&access(&target, fonts_dir.as_ref(), media)) {
            return self.mirror.refused(load, EndReason::Unavailable);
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
        self.mirror.begin(load, media.start);
        let Ok(reply) = self.run_command(&command) else {
            // mpv refused the load and plays on, or may still take it
            // after a timeout: the stop queued behind it ends either.
            self.unload();
            return self.mirror.refused(load, EndReason::Failed);
        };
        let entry = match reply {
            Some(PropertyValue::Entry(entry)) => Some(entry),
            _ => None,
        };
        let tracks = media
            .subtitles
            .iter()
            .map(|t| (true, t.clone()))
            .chain(media.audio.iter().map(|t| (false, t.clone())))
            .collect();
        let clock = WatchClock::new(media.threshold).with_credit(media.credit);
        self.mirror.loading(load, entry, clock, tracks);
    }

    /// Unloads whatever mpv plays, when a load that was to replace it
    /// does not happen: the replaced load has already ended, and mpv
    /// must not play on with no load to account for it.
    fn unload(&self) {
        if self.mpv.is_some() {
            let _ = self.run_command(&Command::Stop);
        }
    }

    fn stop(&mut self) {
        if self.mirror.current.is_some() {
            let _ = self.run_command(&Command::Stop);
            self.mirror.finish(EndReason::Stopped);
        }
    }

    fn event(&mut self, event: Event) {
        if let Some((load, tracks)) = self.mirror.event(Instant::now(), event) {
            for (sub, track) in tracks {
                self.add_track(sub, track);
            }
            self.mirror.emit(PlayerEvent::FileLoaded { load });
        }
    }

    fn add_track(&mut self, sub: bool, track: ExternalTrack) {
        let what = if sub { "sub-add" } else { "audio-add" };
        let target = match resolve(&track.location) {
            Ok(target) => target,
            Err(e) => return self.fail(what, Failure::BadLocation(e)),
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

    // Controls.

    fn control(&mut self, control: Control) {
        match control {
            Control::Volume(v) => self.prefs.volume = Some(v),
            Control::Mute(m) => self.prefs.muted = Some(m),
            Control::Speed(s) => self.prefs.speed = Some(s),
            _ => {}
        }
        if self.mpv.is_none() || (control.needs_file() && !self.mirror.state.loaded) {
            if control.needs_file() {
                self.fail(control.name(), Failure::NotLoaded);
            }
            return;
        }
        self.mirror.sample(Instant::now());
        let target = self.mirror.seek_target(control);
        if let Err(failure) = self.run_command(&control.command()) {
            return self.fail(control.name(), failure);
        }
        if let Some(to) = target {
            self.mirror.user_seek(to);
        }
        if let Control::SubtitleTrack(_) = control {
            // A track switched to mid-file can show nothing until the
            // next seek (spike S2, finding 14): refresh in place.
            let refresh = Command::Seek {
                to: SeekTarget::Relative(0.0),
                precision: SeekPrecision::Exact,
            };
            let _ = self.run_command(&refresh);
        }
    }
}

fn failure(e: &ipc::Error) -> Failure {
    match e {
        ipc::Error::Mpv(e) => Failure::Refused(*e),
        ipc::Error::Timeout | ipc::Error::Busy => Failure::Timeout,
        _ => Failure::Gone,
    }
}

/// What the sandbox must grant for `media`: the file or stream, its
/// fonts folder, and each external track that resolves (one that does
/// not fails when it is added, as without a sandbox).
fn access(target: &Target, fonts: Option<&FontsDir>, media: &Media) -> Access {
    let mut access = Access::new();
    access.target(target);
    if let Some(fonts) = fonts {
        access = access.folder(fonts.path());
    }
    for track in media.subtitles.iter().chain(&media.audio) {
        if let Ok(target) = resolve(&track.location) {
            access.target(&target);
        }
    }
    access
}

fn resolve(location: &Location) -> Result<Target, TargetError> {
    match location {
        Location::File(path) => Target::file(path),
        Location::Loopback(target) => Ok(target.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::MpvError;

    #[test]
    fn ipc_errors_map_to_failures() {
        assert_eq!(
            failure(&ipc::Error::Mpv(MpvError::CommandFailed)),
            Failure::Refused(MpvError::CommandFailed)
        );
        assert_eq!(failure(&ipc::Error::Timeout), Failure::Timeout);
        assert_eq!(failure(&ipc::Error::Busy), Failure::Timeout);
        assert_eq!(failure(&ipc::Error::Closed), Failure::Gone);
        assert_eq!(failure(&ipc::Error::Rejected), Failure::Gone);
    }
}
