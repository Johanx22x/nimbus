// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The mpv process: found, checked, started with a fixed command line
//! and a cleared environment, driven over an inherited socket, and
//! stopped.
//!
//! On Unix (`unix.rs`):
//!
//! - **Binary** ([`MpvBinary`]): the configured path or one `PATH`
//!   lookup, resolved to an absolute canonical path; refused when it or
//!   its folder is writable by group or others or owned by anyone but
//!   root or this user, when a folder above is owned by another user or
//!   writable by others without the sticky bit, when it is set-user-ID
//!   or set-group-ID, and when `mpv --version` is below
//!   [`MIN_VERSION`].
//! - **Command line**: an argument list, never a shell. The security
//!   flags (`flags.rs`) come after any configuration file mpv reads, and
//!   each one is read back with `get_property` before
//!   [`MpvProcess::spawn`] returns; a flag that did not take refuses the
//!   process.
//! - **Environment**: cleared, then an allowlist (`env.rs`).
//! - **Sandbox** (`Sandbox`, ADR 0031): mpv reaches the system's
//!   files, the media it plays, its run folder, the screenshot folder,
//!   the GPU, the display and sound sockets and the stream's port, and
//!   nothing else (`sandbox/`). Without a sandbox it is not started.
//! - **IPC**: one end of a `socketpair` is mpv's standard input, and
//!   mpv is told `--input-ipc-client=fd://0`. Standard input is the one
//!   descriptor `std` hands a child without `unsafe` (it is `dup2`ed
//!   into place in the child, which clears close-on-exec), so `player`
//!   keeps `unsafe` forbidden and needs no fd-passing crate. Nothing is
//!   on disk for another process to connect to, and mpv quits when the
//!   socket closes, so a crashed Nimbus leaves no mpv behind.
//! - **Run folder**: `$XDG_RUNTIME_DIR/<binary>/player/<random>/`,
//!   0700, for the watch-later files and the optional log; removed when
//!   the process is done.
//! - **Shutdown**: `quit`, then 2 s, then SIGKILL, through the child
//!   handle that still owns the PID (it is not reaped before), so no
//!   other process can be hit. The end of the process, expected or not,
//!   comes as [`Notice::Exited`].
//!
//! On Windows (`windows.rs`, ADR 0040), the same command line and
//! read-back, and:
//!
//! - **Binary**: the configured path, else `mpv.exe` beside Nimbus's own
//!   executable (the bundled one), else one `PATH` lookup; canonical, a
//!   regular `.exe` file, not a reparse point. It, its folder and every
//!   folder above must be owned by this user, `SYSTEM`, Administrators
//!   or `TrustedInstaller`, and no one else may be allowed to change the
//!   binary, add a file to its folder (a DLL mpv would load first) or
//!   move a folder above (`winsys::acl`). `mpv --version` as on Unix.
//! - **Environment**: cleared, then a short allowlist (`SystemRoot`,
//!   the profile folders); `TEMP` and `TMP` point into the run folder.
//! - **IPC**: one end of a private pipe (`winsys::Pipe`: one instance,
//!   this user only, no remote clients, both ends overlapped) is mpv's
//!   standard input, and mpv is told `--input-ipc-client=fd://0`, as on
//!   Unix. mpv does not quit when it closes, so the job object below is
//!   what stops it.
//! - **Job object** (`winsys::Job`): kill on close, one process at most,
//!   no crash dialog. A crashed Nimbus closes the job and mpv dies with
//!   it; mpv cannot start another process.
//! - **No sandbox**: mpv runs with the user's rights (an accepted risk,
//!   ADR 0040).
//! - **Run folder**: `%LOCALAPPDATA%\<binary>\player\<random>\`,
//!   checked to be open to no one but this user and the trusted
//!   principals; removed when the process is done.
//! - **Shutdown**: `quit`, then 2 s, then the job is terminated.

mod access;
mod binary;
mod env;
mod flags;
#[cfg(unix)]
mod helper;
#[cfg(unix)]
mod helper_mpv;
mod run_dir;
#[cfg(unix)]
pub mod sandbox;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(all(test, unix))]
mod tests;
#[cfg(all(test, windows))]
mod windows_tests;

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub use access::Access;
pub use binary::{Checked, FindError, MIN_VERSION, MpvBinary, Version, bundled_dir};
#[cfg(unix)]
pub use helper::{HelperOptions, HelperProcess};
#[cfg(unix)]
pub use helper_mpv::{HelperKill, HelperLaunch, HelperMpv};
#[cfg(unix)]
pub use sandbox::{Driver, Gpu, GpuError, HelperGrants, Mechanism, Sandbox, SandboxError, Sound};

use crate::ipc::{self, Client, Command, Event, Property, PropertyValue, connect};
use run_dir::RunDir;
#[cfg(unix)]
use unix as os;
#[cfg(all(test, unix))]
use unix::unwrap_status;
#[cfg(unix)]
pub(crate) use unix::{Reaper, no_core_dumps};
#[cfg(windows)]
use windows as os;
#[cfg(windows)]
use windows::Reaper;

/// How long mpv has to exit after `quit` or after the socket closes,
/// before it is killed.
pub const QUIT_GRACE: Duration = Duration::from_secs(2);

/// How long a write to mpv's socket may block: a stalled mpv cannot
/// hold a sender longer.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long mpv, or the player helper, has to answer each step of its
/// start: the helper's hello, once it can render, and each read-back of
/// the security flags. The budget is 150 ms from spawn to the first
/// answer; this only bounds a hang.
///
/// It was 5 s. On a loaded desktop (a game compiling shaders, a build)
/// the helper's GPU setup alone can take seconds, and a start that runs
/// out is worse than a slow one: the load ends unplayed, or the window
/// player takes over. A helper that really hangs is now found 10 s
/// later, while the bar says it is starting. Rejected: scaling the limit
/// with the load average, which says little about the GPU and makes the
/// limit unpredictable.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(15);

/// The most notices waiting to be read. More are dropped and counted
/// ([`MpvProcess::dropped_events`]): a flooding mpv cannot grow Nimbus's
/// memory.
pub const EVENT_QUEUE: usize = 1024;

/// How often an exit is polled for while waiting.
const POLL: Duration = Duration::from_millis(10);

/// Where the picture and the sound go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Output {
    /// mpv's own window and the default audio output.
    #[default]
    Window,
    /// No window and no sound (`--vo=null --ao=null`), for tests.
    Headless,
}

/// How mpv is started.
#[derive(Clone)]
pub struct LaunchOptions {
    runtime_dir: PathBuf,
    screenshot_dir: PathBuf,
    own_config: bool,
    hwdec: bool,
    output: Output,
    log_file: bool,
    environment: Vec<(OsString, OsString)>,
    #[cfg(unix)]
    sandbox: Sandbox,
    access: Access,
}

impl std::fmt::Debug for LaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The environment may hold secrets of Nimbus's own: names only
        // pass the allowlist, so neither is shown.
        let mut f = f.debug_struct("LaunchOptions");
        f.field("own_config", &self.own_config)
            .field("hwdec", &self.hwdec)
            .field("output", &self.output)
            .field("log_file", &self.log_file);
        #[cfg(unix)]
        f.field("sandbox", &self.sandbox);
        f.field("access", &self.access).finish_non_exhaustive()
    }
}

impl LaunchOptions {
    /// mpv's run folder goes under `runtime_dir` (normally
    /// `$XDG_RUNTIME_DIR` on Unix, `%LOCALAPPDATA%` on Windows), and
    /// screenshots taken with its keys into a folder of their own in
    /// `screenshot_dir` ([`screenshot_folder`]). The environment is this
    /// process's, filtered when mpv starts.
    #[must_use]
    pub fn new(runtime_dir: impl Into<PathBuf>, screenshot_dir: impl Into<PathBuf>) -> Self {
        Self {
            runtime_dir: runtime_dir.into(),
            screenshot_dir: screenshot_dir.into(),
            own_config: false,
            hwdec: true,
            output: Output::Window,
            log_file: false,
            environment: std::env::vars_os().collect(),
            #[cfg(unix)]
            sandbox: Sandbox::Auto,
            access: Access::new(),
        }
    }

    /// The sandbox mpv starts in; [`Sandbox::Auto`] by default.
    #[cfg(unix)]
    #[must_use]
    pub fn sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = sandbox;
        self
    }

    /// What the media to be played needs: fixed for the life of the
    /// process, so media that needs more needs a new one
    /// (`MpvProcess::covers`).
    #[must_use]
    pub fn access(mut self, access: Access) -> Self {
        self.access = access;
        self
    }

    /// Reads the user's own mpv configuration (`mpv.conf`,
    /// `input.conf`). Off by default. Scripts stay off either way, and
    /// every security flag is still applied after the file and read
    /// back.
    #[must_use]
    pub fn own_config(mut self, on: bool) -> Self {
        self.own_config = on;
        self
    }

    /// Decodes on the graphics card where mpv knows it to be safe
    /// (`--hwdec=auto-safe`), or, off, in software (`--hwdec=no`). On
    /// by default.
    #[must_use]
    pub fn hardware_decoding(mut self, on: bool) -> Self {
        self.hwdec = on;
        self
    }

    /// Where the picture and the sound go.
    #[must_use]
    pub fn output(mut self, output: Output) -> Self {
        self.output = output;
        self
    }

    /// Keeps mpv's log in the run folder, which is removed with it. Off
    /// by default: the run folder is in memory (`tmpfs`), and the log
    /// names what plays.
    #[must_use]
    pub fn log_file(mut self, on: bool) -> Self {
        self.log_file = on;
        self
    }

    /// The environment to filter, in place of this process's.
    #[must_use]
    pub fn environment(mut self, vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        self.environment = vars.into_iter().collect();
        self
    }
}

/// Why mpv did not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SpawnError {
    /// A folder is not absolute, not UTF-8, or holds a control
    /// character.
    #[error("the {0} folder is not an absolute UTF-8 path")]
    BadFolder(&'static str),
    /// The run folder could not be made, or the runtime folder failed
    /// its checks.
    #[error("the player's run folder could not be made")]
    RunDir(#[source] io::Error),
    /// The socket pair could not be made.
    #[error("the player's socket could not be made")]
    Socket(#[source] io::Error),
    /// The helper's binary failed the checks mpv's binary gets.
    #[error("the helper binary failed its checks")]
    Binary(#[source] FindError),
    /// The process could not be started.
    #[error("mpv could not be started")]
    Spawn(#[source] io::Error),
    /// The reading thread could not be started.
    #[error("the player's reader could not be started")]
    Thread(#[source] io::Error),
    /// No sandbox could be made, so mpv was not started.
    #[cfg(unix)]
    #[error("the player cannot be sandboxed")]
    Sandbox(#[source] SandboxError),
    /// mpv did not answer, or went away, before it was ready.
    #[error("mpv did not answer")]
    NoAnswer(#[source] ipc::Error),
    /// The helper's frame session did not start: no hello in time, or
    /// an error instead.
    #[error("the helper's frame session did not start")]
    Frames(crate::SessionEnd),
    /// A security flag read back with another value: something (a
    /// configuration file, an unknown mpv build) overrode it.
    #[error("mpv did not apply {0}")]
    FlagNotApplied(&'static str),
}

impl SpawnError {
    /// Whether trying again would fail the same way: the binary, the
    /// sandbox, a flag mpv overrode, a folder, or the helper's own
    /// failure (an error, a hello Nimbus does not speak, an exit before
    /// it). Running out of fds or threads, a slow start and the like
    /// may pass.
    #[must_use]
    pub fn repeats(&self) -> bool {
        use crate::SessionEnd;
        match self {
            #[cfg(unix)]
            Self::Sandbox(_) => true,
            Self::BadFolder(_) | Self::Binary(_) | Self::FlagNotApplied(_) => true,
            Self::Frames(end) => matches!(
                end,
                SessionEnd::Closed
                    | SessionEnd::Protocol
                    | SessionEnd::Session(_)
                    | SessionEnd::Helper(_)
            ),
            Self::RunDir(_)
            | Self::Socket(_)
            | Self::Spawn(_)
            | Self::Thread(_)
            | Self::NoAnswer(_) => false,
        }
    }
}

/// How the process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// The status the process ended with.
    pub status: ExitStatus,
    /// It did not exit within [`QUIT_GRACE`] and was killed.
    pub killed: bool,
}

impl Exit {
    /// It exited by itself with code 0.
    #[must_use]
    pub fn clean(&self) -> bool {
        !self.killed && self.status.success()
    }

    /// The signal that ended it, if one did; always `None` on Windows,
    /// which has no signals (a kill there is [`Exit::killed`]).
    #[must_use]
    pub fn signal(&self) -> Option<i32> {
        #[cfg(unix)]
        {
            std::os::unix::process::ExitStatusExt::signal(&self.status)
        }
        #[cfg(windows)]
        {
            None
        }
    }
}

/// What the reading thread passes on.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Notice {
    /// An event from mpv.
    Event(Event),
    /// The process is gone: the last notice. Also kept for
    /// [`MpvProcess::exit`], in case the queue was full.
    Exited(Exit),
}

/// A running mpv. Dropping it shuts it down as [`MpvProcess::shutdown`]
/// does.
pub struct MpvProcess {
    client: Client,
    socket: os::Socket,
    reaper: Arc<Reaper>,
    reader: Option<JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    pid: u32,
    /// What the sandbox grants; `None` without one.
    #[cfg(unix)]
    granted: Option<sandbox::Granted>,
    // Released after the process is gone (bubblewrap dies with it).
    #[cfg(unix)]
    holder: Option<sandbox::Holder>,
    // Removed after the process is gone (field order: last).
    run_dir: Option<RunDir>,
}

impl std::fmt::Debug for MpvProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvProcess")
            .field("pid", &self.pid)
            .field("exit", &self.reaper.recorded())
            .finish_non_exhaustive()
    }
}

impl MpvProcess {
    /// Starts `binary` idle, connects, and reads every security flag
    /// back. The receiver gets mpv's events and, last,
    /// [`Notice::Exited`].
    ///
    /// # Errors
    ///
    /// [`SpawnError`]; a process that started is stopped again first.
    pub fn spawn(
        binary: &MpvBinary,
        options: &LaunchOptions,
    ) -> Result<(Self, Receiver<Notice>), SpawnError> {
        let (process, notices, checks) = Self::start(binary.path(), options)?;
        verify(&process.client, &checks)?;
        Ok((process, notices))
    }

    /// Starts the process and its reader, without the read-back.
    fn start(
        program: &Path,
        options: &LaunchOptions,
    ) -> Result<(Self, Receiver<Notice>, Vec<flags::Flag>), SpawnError> {
        let launched = os::launch(program, options)?;
        let reaper = launched.reaper;
        let (client, event_loop) = connect(launched.reader_half, launched.writer_half);
        let (tx, notices) = sync_channel(EVENT_QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let spawned_reader = {
            let reaper = reaper.clone();
            let lost = dropped.clone();
            thread::Builder::new()
                .name("mpv-ipc".into())
                .spawn(move || read(event_loop, &tx, &reaper, &lost))
        };
        let mut process = Self {
            client,
            socket: launched.socket,
            reaper,
            reader: None,
            dropped,
            pid: launched.pid,
            #[cfg(unix)]
            granted: launched.granted,
            #[cfg(unix)]
            holder: launched.holder,
            run_dir: Some(launched.run_dir),
        };
        match spawned_reader {
            Ok(handle) => process.reader = Some(handle),
            Err(e) => {
                process.stop();
                return Err(SpawnError::Thread(e));
            }
        }
        Ok((process, notices, launched.checks))
    }

    /// The connection to this mpv.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The process id, for diagnostics only: signals go through
    /// [`MpvProcess::shutdown`].
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// How the process ended, if it has.
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        self.reaper.try_exit()
    }

    /// Notices dropped because the queue was full.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Whether the sandbox it runs in already grants what `access`
    /// needs; always without a sandbox (and so always on Windows).
    #[must_use]
    #[cfg_attr(
        windows,
        expect(
            clippy::unused_self,
            reason = "no sandbox on Windows: nothing to cover"
        )
    )]
    pub(crate) fn covers(&self, access: &Access) -> bool {
        #[cfg(unix)]
        {
            self.granted.as_ref().is_none_or(|g| g.covers(access))
        }
        #[cfg(windows)]
        {
            let _ = access;
            true
        }
    }

    /// The run folder, while the process runs.
    #[must_use]
    pub fn run_dir(&self) -> Option<&Path> {
        self.run_dir.as_ref().map(RunDir::path)
    }

    /// Sends `quit`, closes the socket, waits up to [`QUIT_GRACE`],
    /// then kills the process; then removes the run folder.
    #[must_use = "the exit says whether mpv had to be killed"]
    pub fn shutdown(mut self) -> Exit {
        self.stop()
    }

    fn stop(&mut self) -> Exit {
        if self.reaper.try_exit().is_none() {
            // Not waited for: mpv may quit before it answers.
            let _ = self.client.send(&Command::Quit(None));
        }
        os::close_write(&self.socket);
        let exit = self.reaper.reap(QUIT_GRACE);
        // The reader ends at the end of the stream; make sure it does
        // even if something else still holds mpv's end.
        os::close(&self.socket);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        #[cfg(unix)]
        {
            self.holder = None;
        }
        self.run_dir = None;
        exit
    }
}

impl Drop for MpvProcess {
    fn drop(&mut self) {
        if self.reader.is_some() || self.run_dir.is_some() {
            self.stop();
        }
    }
}

/// Reads every security flag back. The caller stops the process on an
/// error (dropping it does).
fn verify(client: &Client, checks: &[flags::Flag]) -> Result<(), SpawnError> {
    // Sent together, then waited for: one round trip's latency.
    let tickets: Result<Vec<_>, _> = checks
        .iter()
        .map(|f| client.send(&Command::Get(Property::Option(f.name))))
        .collect();
    let tickets = tickets.map_err(SpawnError::NoAnswer)?;
    for (flag, ticket) in checks.iter().zip(tickets) {
        match ticket.wait(START_TIMEOUT) {
            Ok(Some(PropertyValue::Scalar(value))) if value == flag.expect => {}
            Ok(_) | Err(ipc::Error::Mpv(_) | ipc::Error::Rejected) => {
                return Err(SpawnError::FlagNotApplied(flag.name.as_str()));
            }
            Err(e) => return Err(SpawnError::NoAnswer(e)),
        }
    }
    Ok(())
}

/// The reading thread: events until the stream ends, then the exit.
fn read(
    event_loop: ipc::EventLoop<os::Socket>,
    tx: &SyncSender<Notice>,
    reaper: &Reaper,
    dropped: &AtomicU64,
) {
    let _ended = event_loop.run(|event| match tx.try_send(Notice::Event(event)) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
        Err(TrySendError::Full(_)) => {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    });
    // The socket closed: mpv is quitting or gone. One that keeps
    // running without its socket is killed.
    let exit = reaper.reap(QUIT_GRACE);
    if let Err(TrySendError::Full(_)) = tx.try_send(Notice::Exited(exit)) {
        dropped.fetch_add(1, Ordering::Relaxed);
    }
}

/// What [`os::launch`] started: mpv, its socket (ours, and its halves
/// for the reader and the writer), and what it holds until it is gone.
struct Launched {
    socket: os::Socket,
    reader_half: os::Socket,
    writer_half: os::Socket,
    reaper: Arc<Reaper>,
    pid: u32,
    #[cfg(unix)]
    granted: Option<sandbox::Granted>,
    #[cfg(unix)]
    holder: Option<sandbox::Holder>,
    run_dir: RunDir,
    checks: Vec<flags::Flag>,
}

/// The folder mpv's screenshots go to: one of Nimbus's own, which Nimbus
/// makes and mpv may write in (ADR 0031; on Windows, ADR 0040). It is
/// `chosen` when that is named after the product (the default,
/// `~/Pictures/Nimbus`), else a folder so named inside it, so mpv never
/// writes among the user's other files.
#[must_use]
pub fn screenshot_folder(chosen: &Path) -> PathBuf {
    if chosen.file_name() == Some(std::ffi::OsStr::new(domain::product::NAME)) {
        chosen.to_path_buf()
    } else {
        chosen.join(domain::product::NAME)
    }
}

/// `path` as an absolute UTF-8 string without control characters: mpv
/// gets it on the command line and it is read back as text.
fn utf8_folder<'a>(path: &'a Path, what: &'static str) -> Result<&'a str, SpawnError> {
    let s = path.to_str().ok_or(SpawnError::BadFolder(what))?;
    if !path.is_absolute() || s.chars().any(char::is_control) || s.len() > 1024 {
        return Err(SpawnError::BadFolder(what));
    }
    Ok(s)
}
