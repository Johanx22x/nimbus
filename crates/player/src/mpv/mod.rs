// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! [`MpvPlayer`]: the [`Player`] contract on an external mpv.
//!
//! One worker thread owns the mpv process and does all the blocking
//! work: starting mpv (lazily, at the first open), waiting for replies,
//! stopping it. Callers only queue requests, so the UI thread never
//! waits. The process is reused across episodes and started again after
//! it exits; its run folder goes with it.
//!
//! The worker reads one queue, holding the caller's requests and the
//! process's notices (forwarded by a small thread per process), and
//! publishes the coalesced state at most every [`PUBLISH_EVERY`].

mod mirror;
mod worker;

/// The worker's backoff after `failures` helper starts that may pass.
#[cfg(all(test, unix))]
pub(crate) fn backoff_for_tests(failures: u32) -> Duration {
    worker::backoff(failures)
}

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_channel::Receiver;

use crate::contract::{Control, LoadId, Media, Player, PlayerError, PlayerEvent, Snapshot};
#[cfg(unix)]
use crate::frames::FrameSink;
#[cfg(unix)]
use crate::process::HelperLaunch;
use crate::process::{LaunchOptions, MpvBinary, Notice};

/// The state is published at most this often: four times a second.
pub const PUBLISH_EVERY: Duration = Duration::from_millis(250);

/// Requests and notices waiting for the worker. A caller finding it
/// full gets [`PlayerError::Busy`].
const INBOX: usize = 256;

/// Events waiting for the consumer before they are dropped and counted.
const EVENTS: usize = 256;

/// What the worker reads.
enum Inbox {
    Open(LoadId, Box<Media>),
    Control(Control),
    Stop,
    Quit,
    /// A notice from the process of this generation.
    Notice(u64, Notice),
    /// The running helper's frame session has a notice (only a nudge:
    /// the notices themselves are kept with the process).
    #[cfg(unix)]
    Frames,
    Shutdown,
    /// A property read for a test; `None` when there is no process or
    /// the read failed.
    #[cfg(all(unix, feature = "test-support"))]
    Get(
        crate::ipc::Property,
        std::sync::mpsc::SyncSender<Option<crate::ipc::PropertyValue>>,
    ),
}

/// What the handle and the worker share.
struct Shared {
    snapshot: Mutex<Snapshot>,
    dropped: AtomicU64,
    closing: AtomicBool,
}

/// The [`Player`] on an external mpv. Dropping it asks the worker to
/// quit mpv and returns at once; [`MpvPlayer::shutdown`] waits for it.
pub struct MpvPlayer {
    inbox: SyncSender<Inbox>,
    shared: Arc<Shared>,
    events: Receiver<PlayerEvent>,
    next_load: AtomicU64,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for MpvPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvPlayer").finish_non_exhaustive()
    }
}

impl MpvPlayer {
    /// A player on `binary`, started with `options` when first needed.
    /// Only the worker thread starts now.
    ///
    /// # Errors
    ///
    /// When the worker thread cannot be started.
    pub fn new(binary: MpvBinary, options: LaunchOptions) -> io::Result<Self> {
        Self::start(worker::Launch::Window { binary, options })
    }

    fn start(launch: worker::Launch) -> io::Result<Self> {
        let (inbox, rx) = sync_channel(INBOX);
        let (events_tx, events) = async_channel::bounded(EVENTS);
        let shared = Arc::new(Shared {
            snapshot: Mutex::new(Snapshot::default()),
            dropped: AtomicU64::new(0),
            closing: AtomicBool::new(false),
        });
        let worker = worker::Worker::new(launch, rx, inbox.clone(), shared.clone(), events_tx);
        let handle = thread::Builder::new()
            .name("mpv-player".into())
            .spawn(move || worker.run())?;
        Ok(Self {
            inbox,
            shared,
            events,
            next_load: AtomicU64::new(1),
            worker: Mutex::new(Some(handle)),
        })
    }

    /// Events dropped because the consumer did not keep up.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Quits mpv and waits for the worker: up to a few seconds with a
    /// stalled mpv. Never call it on the UI thread; it is meant for
    /// Nimbus's own exit, on a background thread.
    pub fn shutdown(self) {
        self.shared.closing.store(true, Ordering::Relaxed);
        let _ = self.inbox.try_send(Inbox::Shutdown);
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    fn queue(&self, item: Inbox) -> Result<(), PlayerError> {
        if self.shared.closing.load(Ordering::Relaxed) {
            return Err(PlayerError::Closed);
        }
        self.inbox.try_send(item).map_err(|e| match e {
            TrySendError::Full(_) => PlayerError::Busy,
            TrySendError::Disconnected(_) => PlayerError::Closed,
        })
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        // The worker sees the flag within its poll interval even when
        // the queue is full, quits mpv and ends on its own.
        self.shared.closing.store(true, Ordering::Relaxed);
        let _ = self.inbox.try_send(Inbox::Shutdown);
    }
}

impl Player for MpvPlayer {
    fn open(&self, media: Media) -> Result<LoadId, PlayerError> {
        let load = LoadId(self.next_load.fetch_add(1, Ordering::Relaxed));
        self.queue(Inbox::Open(load, Box::new(media)))?;
        Ok(load)
    }

    fn control(&self, control: Control) -> Result<(), PlayerError> {
        control.check()?;
        self.queue(Inbox::Control(control))
    }

    fn stop(&self) -> Result<(), PlayerError> {
        self.queue(Inbox::Stop)
    }

    fn quit(&self) -> Result<(), PlayerError> {
        self.queue(Inbox::Quit)
    }

    fn snapshot(&self) -> Snapshot {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn events(&self) -> Receiver<PlayerEvent> {
        self.events.clone()
    }
}

/// The [`Player`] on the player helper (M4, ADR 0034): the same worker
/// and JSON IPC as [`MpvPlayer`], with the helper in place of mpv's
/// window. Its frames go to a [`FrameSink`], a new one for each helper
/// process. When the helper cannot be started, the window player is
/// started in its place, and stays for this player's life; the change
/// comes as [`PlayerEvent::Output`].
#[cfg(unix)]
pub struct HelperPlayer(MpvPlayer);

#[cfg(unix)]
impl std::fmt::Debug for HelperPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperPlayer").finish_non_exhaustive()
    }
}

#[cfg(unix)]
impl HelperPlayer {
    /// A player on the helper `helper`, whose frames go to the sinks
    /// `sink` makes; `fallback` is the window player to start when the
    /// helper cannot be (`None`: the load fails instead). Only the
    /// worker thread starts now.
    ///
    /// # Errors
    /// When the worker thread cannot be started.
    pub fn new(
        helper: HelperLaunch,
        sink: impl FnMut() -> Box<dyn FrameSink> + Send + 'static,
        fallback: Option<(MpvBinary, LaunchOptions)>,
    ) -> io::Result<Self> {
        MpvPlayer::start(worker::Launch::Helper {
            helper,
            sink: Box::new(sink),
            fallback,
        })
        .map(Self)
    }

    /// Events dropped because the consumer did not keep up.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.0.dropped_events()
    }

    /// As [`MpvPlayer::shutdown`].
    pub fn shutdown(self) {
        self.0.shutdown();
    }

    /// Reads `property` from the running process over IPC, for tests:
    /// the worker blocks on it, up to `timeout`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn property(
        &self,
        property: crate::ipc::Property,
        timeout: std::time::Duration,
    ) -> Option<crate::ipc::PropertyValue> {
        let (to, from) = std::sync::mpsc::sync_channel(1);
        self.0.queue(Inbox::Get(property, to)).ok()?;
        from.recv_timeout(timeout * 2).ok().flatten()
    }
}

#[cfg(unix)]
impl Player for HelperPlayer {
    fn open(&self, media: Media) -> Result<LoadId, PlayerError> {
        self.0.open(media)
    }

    fn control(&self, control: Control) -> Result<(), PlayerError> {
        self.0.control(control)
    }

    fn stop(&self) -> Result<(), PlayerError> {
        self.0.stop()
    }

    fn quit(&self) -> Result<(), PlayerError> {
        self.0.quit()
    }

    fn snapshot(&self) -> Snapshot {
        self.0.snapshot()
    }

    fn events(&self) -> Receiver<PlayerEvent> {
        self.0.events()
    }
}
