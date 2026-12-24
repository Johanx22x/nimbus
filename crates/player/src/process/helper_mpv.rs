// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! [`HelperMpv`]: the player helper, driven like M3's mpv.
//!
//! The helper's core is libmpv with M3's flags (`flags.rs`), unchanged
//! but for the output (the helper forces `vo=libmpv`), so the same
//! [`Client`] speaks to it over the same JSON IPC, and every security
//! flag is read back the same way before it is used. What differs is
//! how it is started ([`HelperProcess`], the helper profile) and that its
//! frames come over a second socket, handed to the caller.

use std::ffi::OsString;
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::{self, JoinHandle};

use super::helper::{HelperOptions, HelperProcess};
use super::{
    Access, EVENT_QUEUE, Exit, Notice, Output, SpawnError, WRITE_TIMEOUT, flags, read, verify,
};
use crate::frames::Greeted;
use crate::ipc::{Client, connect};

/// How the helper is started: the binary, its options (with the GPU
/// granted), and whether it may decode in hardware.
#[derive(Clone, Debug)]
pub struct HelperLaunch {
    program: PathBuf,
    options: HelperOptions,
    hwdec: bool,
    /// How long the helper has to say hello.
    start_timeout: std::time::Duration,
}

impl HelperLaunch {
    /// The helper at `program`, started with `options`. Hardware
    /// decoding is on (`--hwdec=auto-safe`), as for mpv by default.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, options: HelperOptions) -> Self {
        Self {
            program: program.into(),
            options,
            hwdec: true,
            start_timeout: super::START_TIMEOUT,
        }
    }

    /// How long the helper has to say hello once started, instead of
    /// the start's limit (15 s): for tests of a helper that never does.
    #[must_use]
    pub fn start_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.start_timeout = timeout;
        self
    }

    /// Hardware decoding where mpv knows it to be safe, or none.
    #[must_use]
    pub fn hardware_decoding(mut self, on: bool) -> Self {
        self.hwdec = on;
        self
    }

    /// The render node the helper renders on.
    #[must_use]
    pub fn render_node(&self) -> &Path {
        self.options.grants().gpu().render_node()
    }
}

/// A running helper with its IPC connected and its flags checked.
/// Dropping it shuts it down as [`HelperMpv::shutdown`] does.
pub struct HelperMpv {
    client: Client,
    reader: Option<JoinHandle<()>>,
    // Stopped last: the reader ends when its socket does.
    process: HelperProcess,
}

impl std::fmt::Debug for HelperMpv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperMpv")
            .field("process", &self.process)
            .finish_non_exhaustive()
    }
}

impl HelperMpv {
    /// Starts the helper for media that needs `access`, connects, and
    /// reads every security flag back. The receiver gets mpv's events
    /// and, last, [`Notice::Exited`]; [`Greeted`] is the frame session,
    /// past the helper's hello, for [`crate::frames::run`].
    ///
    /// # Errors
    /// [`SpawnError`]; a helper that started is stopped again first.
    pub fn spawn(
        launch: &HelperLaunch,
        access: &Access,
    ) -> Result<(Self, Receiver<Notice>, Greeted), SpawnError> {
        let options = launch.options.clone().access(access.clone());
        let node = launch
            .render_node()
            .to_str()
            .ok_or(SpawnError::BadFolder("render node"))?;
        let node_arg = format!("--render-node={node}");
        let mut checks = Vec::new();
        let mut process = HelperProcess::spawn_with(&launch.program, &options, |run_dir| {
            // No screenshot folder is granted to the helper: its own run
            // folder stands in, and a screenshot stays there.
            let shots = run_dir.path().to_str().unwrap_or_default().to_owned();
            let plan = flags::Plan {
                run_dir,
                screenshot_dir: &shots,
                own_config: false,
                hwdec: launch.hwdec,
                output: Output::Window,
                log_file: false,
            };
            checks = flags::security_flags(&plan);
            std::iter::once(node_arg)
                .chain(flags::args(&plan))
                .map(OsString::from)
                .collect()
        })?;
        let frames = process
            .take_frames()
            .ok_or_else(|| SpawnError::Socket(std::io::Error::other("no frame socket")))?;
        let socket = process.socket();
        socket
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(SpawnError::Socket)?;
        let reader_half = socket.try_clone().map_err(SpawnError::Socket)?;
        let writer_half = socket.try_clone().map_err(SpawnError::Socket)?;
        let (client, event_loop) = connect(reader_half, writer_half);
        let (tx, notices) = sync_channel(EVENT_QUEUE);
        let reaper = process.reaper();
        let lost = Arc::new(AtomicU64::new(0));
        let ipc_thread = thread::Builder::new()
            .name("helper-ipc".into())
            .spawn(move || read(event_loop, &tx, &reaper, &lost))
            .map_err(SpawnError::Thread)?;
        let helper = Self {
            client,
            reader: Some(ipc_thread),
            process,
        };
        // Before anything else goes over the IPC: the helper answers the
        // hello once it can render (see `frames::greet`).
        let greeted =
            crate::frames::greet(frames, launch.start_timeout).map_err(SpawnError::Frames)?;
        verify(&helper.client, &checks)?;
        Ok((helper, notices, greeted))
    }

    /// The connection to the helper's core.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// How the process ended, if it has.
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        self.process.exit()
    }

    /// The process id, for diagnostics only.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    /// A handle that kills this helper, for its frame sink (S5b's
    /// watchdog); `fall_back` is set first, so that the player starts
    /// the window player from then on.
    #[must_use]
    pub(crate) fn kill_handle(&self, fall_back: Arc<AtomicBool>) -> HelperKill {
        HelperKill {
            reaper: self.process.reaper(),
            fall_back,
        }
    }

    /// Whether its sandbox already grants what `access` needs.
    #[must_use]
    pub(crate) fn covers(&self, access: &Access) -> bool {
        self.process.covers(access)
    }

    /// Closes the IPC socket, which shuts the helper's core down, waits,
    /// then kills it if it is still there.
    #[must_use = "the exit says whether the helper had to be killed"]
    pub fn shutdown(mut self) -> Exit {
        self.stop()
    }

    fn stop(&mut self) -> Exit {
        let exit = self.process.stop();
        let _ = self.process.socket().shutdown(Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        exit
    }
}

/// Kills one helper process, from any thread: what a frame sink gets
/// ([`crate::FrameSink::helper`]) to stop a helper whose buffer the
/// compositor waits on (spike S5b: killing it releases its fences). The
/// player then starts the window player in its place for the rest of
/// its life, as when the helper cannot start. The process is never
/// signalled once it has been reaped, so no other process can be hit.
#[derive(Clone)]
pub struct HelperKill {
    reaper: Arc<super::Reaper>,
    fall_back: Arc<AtomicBool>,
}

impl std::fmt::Debug for HelperKill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperKill").finish_non_exhaustive()
    }
}

impl HelperKill {
    /// Kills the helper now and waits for it. Blocks for as long as the
    /// kernel takes to end it.
    pub fn kill(&self) {
        self.fall_back.store(true, Ordering::SeqCst);
        let _ = self.reaper.reap(std::time::Duration::ZERO);
    }
}

impl Drop for HelperMpv {
    fn drop(&mut self) {
        if self.reader.is_some() {
            self.stop();
        }
    }
}
