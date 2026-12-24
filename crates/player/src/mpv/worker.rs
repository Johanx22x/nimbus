// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The worker thread behind [`super::MpvPlayer`]: the process, the
//! commands, and publishing. What the state means is [`Mirror`]'s.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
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
#[cfg(unix)]
use crate::frames::{FrameNotice, FrameSink, Stopper};
use crate::ipc::{
    self, AddFlag, Command, Demuxers, Event, FileOptions, FontsDir, HrSeek, LoadMode, Property,
    PropertyValue, SeekPrecision, SeekTarget, Setting, Target, TargetError,
};
use crate::process::{Access, Exit, LaunchOptions, MpvBinary, MpvProcess, Notice};
#[cfg(unix)]
use crate::process::{HelperLaunch, HelperMpv, SpawnError};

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

/// How the worker starts its player.
#[cfg_attr(
    unix,
    expect(
        clippy::large_enum_variant,
        reason = "one per player, made once and never moved"
    )
)]
pub(crate) enum Launch {
    /// mpv in its own window (M3).
    Window {
        binary: MpvBinary,
        options: LaunchOptions,
    },
    /// The helper (M4), its frames to a new sink for each process; the
    /// window player when the helper cannot be started. Unix only.
    #[cfg(unix)]
    Helper {
        helper: HelperLaunch,
        sink: Box<dyn FnMut() -> Box<dyn FrameSink> + Send>,
        fallback: Option<(MpvBinary, LaunchOptions)>,
    },
}

/// The process the worker drives: both speak the same IPC.
enum Process {
    Window(MpvProcess),
    #[cfg(unix)]
    Helper {
        helper: HelperMpv,
        frames: Frames,
    },
}

/// A helper's frame session thread and what it reports. Dropping it
/// stops the thread and waits for it, whatever the helper does: a fork
/// of the helper holding the socket open cannot keep it running (ADR
/// 0034).
#[cfg(unix)]
struct Frames {
    stop: Stopper,
    thread: Option<thread::JoinHandle<()>>,
    /// At most two notices a session (the format, the end), so this
    /// channel needs no bound, and none is lost to a full inbox.
    notices: mpsc::Receiver<FrameNotice>,
}

#[cfg(unix)]
impl Drop for Frames {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Whether the helper is tried for the next process.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperState {
    /// It is tried.
    Usable,
    /// It failed in a way that may pass (a timeout, out of fds): tried
    /// again once `at` has passed.
    Retry { at: Instant, failures: u32 },
    /// It failed in a way that repeats ([`SpawnError::repeats`]): the
    /// window player for the rest of this player's life.
    Lost,
}

/// How long the helper is left alone after `failures` failures in a
/// row that may pass: 2, 4, 8 ... seconds, at most a minute.
#[cfg(unix)]
pub(super) fn backoff(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.clamp(1, 6)).min(Duration::from_secs(60))
}

impl Process {
    fn client(&self) -> &ipc::Client {
        match self {
            Self::Window(p) => p.client(),
            #[cfg(unix)]
            Self::Helper { helper, .. } => helper.client(),
        }
    }

    fn exit(&self) -> Option<Exit> {
        match self {
            Self::Window(p) => p.exit(),
            #[cfg(unix)]
            Self::Helper { helper, .. } => helper.exit(),
        }
    }

    #[cfg(unix)]
    fn is_window(&self) -> bool {
        matches!(self, Self::Window(_))
    }

    fn covers(&self, access: &Access) -> bool {
        match self {
            Self::Window(p) => p.covers(access),
            #[cfg(unix)]
            Self::Helper { helper, .. } => helper.covers(access),
        }
    }

    fn shutdown(self) -> Exit {
        match self {
            Self::Window(p) => p.shutdown(),
            #[cfg(unix)]
            Self::Helper { helper, frames } => {
                // The session first: Nimbus's end closes, so the helper's
                // render thread ends and the helper exits sooner.
                drop(frames);
                helper.shutdown()
            }
        }
    }
}

struct Running {
    process: Process,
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
    launch: Launch,
    /// Whether the helper is tried; the window player stands in when
    /// it is not.
    #[cfg(unix)]
    helper: HelperState,
    /// A sink killed a helper ([`crate::process::HelperKill`]): the
    /// window player stands in for the rest of this player's life.
    #[cfg(unix)]
    killed_helper: Arc<std::sync::atomic::AtomicBool>,
    /// The load whose decoder was reported.
    #[cfg(unix)]
    decoder_for: Option<LoadId>,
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
        launch: Launch,
        inbox: Receiver<Inbox>,
        notices_to: SyncSender<Inbox>,
        shared: Arc<Shared>,
        events: Sender<PlayerEvent>,
    ) -> Self {
        Self {
            launch,
            #[cfg(unix)]
            helper: HelperState::Usable,
            #[cfg(unix)]
            killed_helper: Arc::default(),
            #[cfg(unix)]
            decoder_for: None,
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
            #[cfg(unix)]
            self.frame_notices();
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
            // Frame notices are read after every item.
            #[cfg(unix)]
            Inbox::Frames => {}
            Inbox::Shutdown => {}
            #[cfg(all(unix, feature = "test-support"))]
            Inbox::Get(property, reply) => {
                let value = self.mpv.as_ref().and_then(|m| {
                    m.process
                        .client()
                        .get(property, std::time::Duration::from_secs(2))
                        .ok()
                });
                let _ = reply.send(value);
            }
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
        #[cfg(unix)]
        let retry = self.helper_due() && self.mpv.as_ref().is_some_and(|m| m.process.is_window());
        #[cfg(windows)]
        let retry = false;
        if let Some(running) = self.mpv.take_if(|m| retry || !m.process.covers(access)) {
            // Its notices carry an old generation and are ignored.
            let _ = running.process.shutdown();
            self.mirror.state.running = false;
        }
        if self.mpv.is_some() {
            return true;
        }
        self.generation += 1;
        let generation = self.generation;
        let Some((process, notices)) = self.spawn(access) else {
            return false;
        };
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
            tracing::warn!(
                observed,
                "mpv started but did not take its observers: the load is unavailable"
            );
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

    /// Starts the player for `access`: mpv in its own window, the only
    /// player on Windows.
    #[cfg(windows)]
    fn spawn(&mut self, access: &Access) -> Option<(Process, mpsc::Receiver<Notice>)> {
        let Launch::Window { binary, options } = &self.launch;
        let options = options.clone().access(access.clone());
        MpvProcess::spawn(binary, &options)
            .ok()
            .map(|(p, n)| (Process::Window(p), n))
    }

    /// Starts the player for `access`: the helper, or the window player
    /// in its place when the helper cannot be started.
    #[cfg(unix)]
    fn spawn(&mut self, access: &Access) -> Option<(Process, mpsc::Receiver<Notice>)> {
        let window = |binary: &MpvBinary, options: &LaunchOptions| {
            let options = options.clone().access(access.clone());
            MpvProcess::spawn(binary, &options)
                .ok()
                .map(|(p, n)| (Process::Window(p), n))
        };
        if self.killed_helper.load(Ordering::SeqCst) {
            self.helper = HelperState::Lost;
        }
        let due = self.helper_due();
        let killed = Arc::clone(&self.killed_helper);
        let failed = match &mut self.launch {
            Launch::Window { binary, options } => return window(binary, options),
            Launch::Helper { helper, sink, .. } if due => {
                match HelperMpv::spawn(helper, access).and_then(|(process, notices, greeted)| {
                    let mut sink = sink();
                    sink.helper(process.kill_handle(killed));
                    let frames = frames_thread(greeted, sink, &self.notices_to)
                        .map_err(SpawnError::Thread)?;
                    Ok((process, notices, frames))
                }) {
                    Ok((helper, notices, frames)) => {
                        self.helper = HelperState::Usable;
                        return Some((Process::Helper { helper, frames }, notices));
                    }
                    Err(e) => Some(e),
                }
            }
            Launch::Helper { .. } => None,
        };
        if let Some(e) = failed {
            self.helper_failed(&e);
        }
        let Launch::Helper { fallback, .. } = &self.launch else {
            return None;
        };
        let (binary, options) = fallback.as_ref()?;
        let started = window(binary, options);
        if started.is_some() {
            self.mirror
                .emit(PlayerEvent::Output(crate::contract::VideoOutput::Window));
        }
        started
    }

    /// Whether the helper is to be tried for a new process.
    #[cfg(unix)]
    fn helper_due(&self) -> bool {
        match self.helper {
            HelperState::Usable => matches!(self.launch, Launch::Helper { .. }),
            HelperState::Retry { at, .. } => Instant::now() >= at,
            HelperState::Lost => false,
        }
    }

    /// The helper did not start: given up on for good when that will
    /// repeat, else tried again after a backoff.
    #[cfg(unix)]
    fn helper_failed(&mut self, e: &SpawnError) {
        tracing::warn!(error = %e, repeats = e.repeats(), "the player helper did not start");
        self.helper = if e.repeats() {
            HelperState::Lost
        } else {
            let failures = match self.helper {
                HelperState::Retry { failures, .. } => failures.saturating_add(1),
                _ => 1,
            };
            HelperState::Retry {
                at: Instant::now() + backoff(failures),
                failures,
            }
        };
    }

    /// Reads what the running helper's frame session reported.
    #[cfg(unix)]
    fn frame_notices(&mut self) {
        let notices: Vec<FrameNotice> = match self.mpv.as_ref().map(|m| &m.process) {
            Some(Process::Helper { frames, .. }) => frames.notices.try_iter().collect(),
            _ => return,
        };
        for notice in notices {
            self.frames(notice);
        }
    }

    /// What the helper's frame session reported.
    #[cfg(unix)]
    fn frames(&mut self, notice: FrameNotice) {
        let Launch::Helper { helper, .. } = &self.launch else {
            return;
        };
        match notice {
            FrameNotice::Format { fourcc, modifier } => {
                self.mirror
                    .emit(PlayerEvent::Output(crate::contract::VideoOutput::Helper {
                        render_node: helper.render_node().to_path_buf(),
                        fourcc,
                        modifier,
                    }));
            }
            FrameNotice::Ended(reason) => {
                tracing::warn!(?reason, "the player helper's frame session ended");
                self.mirror.emit(PlayerEvent::FramesEnded { reason });
            }
        }
    }

    /// After the first playback start of a load in the helper, which
    /// decoder it uses. A helper that does not answer holds the worker
    /// up to [`REPLY`] once per load: off the UI thread, the same wait
    /// as any command (accepted, ADR 0034).
    #[cfg(unix)]
    fn report_decoder(&mut self) {
        let helper = self
            .mpv
            .as_ref()
            .is_some_and(|m| matches!(m.process, Process::Helper { .. }));
        let load = self.mirror.load();
        if !helper || load.is_none() || self.decoder_for == load {
            return;
        }
        let Some(load) = load else { return };
        self.decoder_for = Some(load);
        let hwdec = match self.run_command(&Command::Get(Property::HwdecCurrent)) {
            Ok(Some(PropertyValue::Text(Some(name)))) => (name != "no").then_some(name),
            // Unknown: reported as software, the case to notice.
            _ => None,
        };
        self.mirror.emit(PlayerEvent::Decoder { load, hwdec });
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
        // A new episode plays: mpv may still be paused from the one
        // before (the user's pause, or `keep-open` at its end), and
        // `pause` is not reset per file. After the load, not before: at
        // the end of a file `keep-open` would pause again at once. A
        // refused unpause is no reason to refuse the load; the snapshot
        // shows what mpv reports.
        let _ = self.run_command(&Command::Set(Setting::Pause(false)));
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
        let restart = matches!(event, Event::PlaybackRestart);
        if let Some((load, tracks)) = self.mirror.event(Instant::now(), event) {
            for (sub, track) in tracks {
                self.add_track(sub, track);
            }
            self.mirror.emit(PlayerEvent::FileLoaded { load });
        }
        if restart {
            #[cfg(unix)]
            self.report_decoder();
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

/// Starts the thread that runs a helper's frame session into `sink`.
#[cfg(unix)]
fn frames_thread(
    greeted: crate::frames::Greeted,
    mut sink: Box<dyn FrameSink>,
    wake: &SyncSender<Inbox>,
) -> std::io::Result<Frames> {
    let stop = greeted.stopper();
    let (to, notices) = mpsc::channel();
    let wake = wake.clone();
    let thread = thread::Builder::new()
        .name("helper-frames".into())
        .spawn(move || {
            crate::frames::run(greeted, sink.as_mut(), &|notice| {
                let _ = to.send(notice);
                // Only a nudge: the notice itself is kept above, and the
                // worker reads it at the latest when it next wakes.
                let _ = wake.try_send(Inbox::Frames);
            });
        })?;
    Ok(Frames {
        stop,
        thread: Some(thread),
        notices,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::ipc::MpvError;

    /// A sink that drops what it gets.
    struct Drop0;

    impl FrameSink for Drop0 {
        fn feedback(&self) -> frame::Feedback {
            frame::Feedback::default()
        }
        fn size(&self) -> frame::Size {
            frame::Size {
                width: 1,
                height: 1,
            }
        }
        fn frame(
            &mut self,
            _: frame::ValidatedFrame<std::os::fd::OwnedFd>,
            _: crate::frames::FrameRelease,
        ) {
        }
    }

    /// A frame session past the hello, and the helper's end of it.
    fn greeted() -> (crate::frames::Greeted, frame::channel::HelperEnd) {
        let (app, helper) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::SEQPACKET,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        let helper = frame::channel::HelperEnd::new(frame::channel::Channel::from_fd(helper));
        helper
            .send(
                &frame::ToApp::Hello {
                    version: frame::wire::VERSION,
                    pool_slots: 4,
                },
                &[],
            )
            .unwrap();
        let greeted = crate::frames::greet(app, Duration::from_secs(5)).unwrap();
        (greeted, helper)
    }

    #[test]
    fn dropping_a_frame_session_never_waits_on_the_helper() {
        let (greeted, helper) = greeted();
        let (wake, _inbox) = mpsc::sync_channel(4);
        let frames = frames_thread(greeted, Box::new(Drop0), &wake).unwrap();
        // The helper (or a fork of it) keeps its end open and silent.
        let (done, dropped) = mpsc::channel();
        thread::spawn(move || {
            drop(frames);
            let _ = done.send(());
        });
        assert!(
            dropped.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the drop waited on the helper"
        );
        drop(helper);
    }

    #[test]
    fn a_frame_notice_is_kept_when_the_inbox_is_full() {
        let (greeted, helper) = greeted();
        let (wake, inbox) = mpsc::sync_channel(1);
        wake.try_send(Inbox::Stop).unwrap();
        let mut frames = frames_thread(greeted, Box::new(Drop0), &wake).unwrap();
        drop(helper);
        assert_eq!(
            frames.notices.recv_timeout(Duration::from_secs(2)).unwrap(),
            FrameNotice::Ended(crate::frames::SessionEnd::Closed)
        );
        // The nudge comes right after the notice: once the thread is
        // over, it was tried on the full inbox, never on the room the
        // first read below makes.
        frames.thread.take().unwrap().join().unwrap();
        // The nudge was dropped, the notice was not.
        assert!(matches!(inbox.try_recv(), Ok(Inbox::Stop)));
        assert!(inbox.try_recv().is_err());
    }

    #[test]
    fn the_backoff_doubles_up_to_a_minute() {
        let got: Vec<u64> = (1..=8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(got, [2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(backoff(0), backoff(1));
        assert_eq!(backoff(u32::MAX), Duration::from_secs(60));
    }

    #[test]
    fn only_failures_that_repeat_lose_the_helper() {
        use crate::frames::SessionEnd;
        let io = || std::io::Error::from_raw_os_error(24);
        let repeats = [
            SpawnError::BadFolder("render node"),
            SpawnError::Binary(crate::process::FindError::NotFound),
            SpawnError::FlagNotApplied("ytdl"),
            SpawnError::Frames(SessionEnd::Closed),
            SpawnError::Frames(SessionEnd::Protocol),
            SpawnError::Frames(SessionEnd::Helper(frame::ErrorCode::Render)),
        ];
        for e in &repeats {
            assert!(e.repeats(), "{e:?}");
        }
        let passes = [
            SpawnError::RunDir(io()),
            SpawnError::Socket(io()),
            SpawnError::Spawn(io()),
            SpawnError::Thread(io()),
            SpawnError::NoAnswer(ipc::Error::Timeout),
            SpawnError::Frames(SessionEnd::NoAnswer),
            SpawnError::Frames(SessionEnd::Channel),
        ];
        for e in &passes {
            assert!(!e.repeats(), "{e:?}");
        }
    }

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
