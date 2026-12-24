// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The mpv process: found, checked, started with a fixed command line
//! and a cleared environment, driven over an inherited socket, and
//! stopped.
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
//! - **Sandbox** ([`Sandbox`], ADR 0031): mpv reaches the system's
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

mod binary;
mod env;
mod flags;
mod helper;
mod helper_mpv;
mod run_dir;
pub mod sandbox;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::io;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub use binary::{Checked, FindError, MIN_VERSION, MpvBinary, Version};
pub use helper::{HelperOptions, HelperProcess};
pub use helper_mpv::{HelperKill, HelperLaunch, HelperMpv};
pub use sandbox::{
    Access, Driver, Gpu, GpuError, HelperGrants, Mechanism, Sandbox, SandboxError, Sound,
};

use crate::ipc::{self, Client, Command, Event, Property, PropertyValue, connect};
use run_dir::RunDir;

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
    sandbox: Sandbox,
    access: Access,
}

impl std::fmt::Debug for LaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The environment may hold secrets of Nimbus's own: names only
        // pass the allowlist, so neither is shown.
        f.debug_struct("LaunchOptions")
            .field("own_config", &self.own_config)
            .field("hwdec", &self.hwdec)
            .field("output", &self.output)
            .field("log_file", &self.log_file)
            .field("sandbox", &self.sandbox)
            .field("access", &self.access)
            .finish_non_exhaustive()
    }
}

impl LaunchOptions {
    /// mpv's run folder goes under `runtime_dir` (normally
    /// `$XDG_RUNTIME_DIR`), and screenshots taken with its keys into
    /// a folder of their own in `screenshot_dir`
    /// ([`sandbox::screenshot_folder`]). The environment is this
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
            sandbox: Sandbox::Auto,
            access: Access::new(),
        }
    }

    /// The sandbox mpv starts in; [`Sandbox::Auto`] by default.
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
    #[error("the player cannot be sandboxed")]
    Sandbox(#[source] SandboxError),
    /// mpv did not answer, or went away, before it was ready.
    #[error("mpv did not answer")]
    NoAnswer(#[source] ipc::Error),
    /// The helper's frame session did not start: no hello in time, or
    /// an error instead.
    #[error("the helper's frame session did not start")]
    Frames(crate::frames::SessionEnd),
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
        use crate::frames::SessionEnd;
        match self {
            Self::BadFolder(_) | Self::Binary(_) | Self::Sandbox(_) | Self::FlagNotApplied(_) => {
                true
            }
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

    /// The signal that ended it, if one did.
    #[must_use]
    pub fn signal(&self) -> Option<i32> {
        self.status.signal()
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

/// mpv's own status: through bubblewrap (`wrapped`), an exit code of
/// `128 + n` is mpv ended by signal `n` (mpv's own exit codes are below 5).
fn unwrap_status(status: ExitStatus, wrapped: bool) -> ExitStatus {
    match status.code() {
        Some(code @ 129..=192) if wrapped => ExitStatus::from_raw(code - 128),
        _ => status,
    }
}

/// The child, and how it ended once it has.
pub(crate) struct Reaper {
    child: Mutex<Child>,
    exit: OnceLock<Exit>,
    killed: AtomicBool,
    /// The child is bubblewrap, which exits with `128 + n` when mpv is
    /// ended by signal `n`.
    wrapped: bool,
    /// The child leads a process group of its own, killed with it (the
    /// helper, ADR 0034): what it forked dies too, unless it left the
    /// group.
    group: bool,
}

impl Reaper {
    pub(crate) fn new(child: Child, wrapped: bool, group: bool) -> Self {
        Self {
            child: Mutex::new(child),
            exit: OnceLock::new(),
            killed: AtomicBool::new(false),
            wrapped,
            group,
        }
    }

    /// SIGKILL to the child's process group. Only while the child is
    /// not reaped: until then its PID, and so the group's id, cannot be
    /// another process's.
    fn kill_group(&self, child: &Child) {
        if !self.group {
            return;
        }
        if let Some(pid) = i32::try_from(child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }

    fn try_exit(&self) -> Option<Exit> {
        if let Some(exit) = self.exit.get() {
            return Some(*exit);
        }
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if self.group {
            // It exited by itself: what it left in its group goes before
            // it is reaped (WNOWAIT keeps its zombie, and the group id).
            let pid = i32::try_from(child.id())
                .ok()
                .and_then(rustix::process::Pid::from_raw)?;
            let options = rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOHANG
                | rustix::process::WaitIdOptions::NOWAIT;
            match rustix::process::waitid(rustix::process::WaitId::Pid(pid), options) {
                Ok(Some(_)) => self.kill_group(&child),
                Ok(None) => return None,
                // Already reaped elsewhere cannot happen (only this
                // reaps); let `try_wait` say.
                Err(_) => {}
            }
        }
        let status = child.try_wait().ok().flatten()?;
        Some(*self.exit.get_or_init(|| Exit {
            status: self.unwrap(status),
            killed: self.killed.load(Ordering::Relaxed),
        }))
    }

    fn unwrap(&self, status: ExitStatus) -> ExitStatus {
        unwrap_status(status, self.wrapped)
    }

    /// Waits up to `grace` for the process to exit, then kills it and
    /// waits for that.
    fn reap(&self, grace: Duration) -> Exit {
        let deadline = Instant::now() + grace;
        loop {
            if let Some(exit) = self.try_exit() {
                return exit;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(POLL);
        }
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(exit) = self.exit.get() {
            return *exit;
        }
        // `Child` has not been reaped (no exit is recorded), so its PID
        // is still ours and the signal reaches mpv and nothing else.
        self.killed.store(true, Ordering::Relaxed);
        self.kill_group(&child);
        let _ = child.kill();
        let status = child.wait();
        drop(child);
        match status {
            Ok(status) => *self.exit.get_or_init(|| Exit {
                status: self.unwrap(status),
                killed: true,
            }),
            // Waiting failed: report a kill by SIGKILL.
            Err(_) => *self.exit.get_or_init(|| Exit {
                status: ExitStatus::from_raw(9),
                killed: true,
            }),
        }
    }
}

/// A running mpv. Dropping it shuts it down as [`MpvProcess::shutdown`]
/// does.
pub struct MpvProcess {
    client: Client,
    socket: UnixStream,
    reaper: Arc<Reaper>,
    reader: Option<JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    pid: u32,
    /// What the sandbox grants; `None` without one.
    granted: Option<sandbox::Granted>,
    // Released after the process is gone (bubblewrap dies with it).
    holder: Option<sandbox::Holder>,
    // Removed after the process is gone (field order: last).
    run_dir: Option<RunDir>,
}

impl std::fmt::Debug for MpvProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvProcess")
            .field("pid", &self.pid)
            .field("exit", &self.reaper.exit.get())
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
        utf8_folder(&options.runtime_dir, "runtime")?;
        let screenshot_folder = sandbox::screenshot_folder(&options.screenshot_dir);
        let screenshot_dir = utf8_folder(&screenshot_folder, "screenshot")?;
        let mechanism = sandbox::mechanism(options.sandbox).map_err(SpawnError::Sandbox)?;
        let run_dir = RunDir::create(&options.runtime_dir).map_err(SpawnError::RunDir)?;
        let plan = flags::Plan {
            run_dir: &run_dir,
            screenshot_dir,
            own_config: options.own_config,
            hwdec: options.hwdec,
            output: options.output,
            log_file: options.log_file,
        };
        let args = flags::args(&plan);
        let checks = flags::security_flags(&plan);

        // Both ends are close-on-exec; mpv's end becomes its standard
        // input, which `dup2` in the child makes inheritable. Nothing
        // else Nimbus opens through `std` reaches mpv. A descriptor Nimbus
        // itself was started with, or that a C library opened, without
        // close-on-exec does: closing those in the child needs `unsafe`
        // code (`pre_exec` with `close_range`), which `player` forbids.
        let (ours, theirs) = UnixStream::pair().map_err(SpawnError::Socket)?;
        ours.set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(SpawnError::Socket)?;
        let reader_half = ours.try_clone().map_err(SpawnError::Socket)?;
        let writer_half = ours.try_clone().map_err(SpawnError::Socket)?;

        let environment = env::allowed(options.environment.iter().cloned());
        let session = sandbox::rules::Session::current(&environment);
        let mut command = match &mechanism {
            Some(Mechanism::Bubblewrap(bwrap)) => Process::new(bwrap),
            _ => Process::new(program),
        };
        command
            .env_clear()
            .envs(environment)
            .current_dir(run_dir.path())
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (granted, spawned) = match &mechanism {
            None => {
                let spawned = command.args(&args).spawn();
                // Our copy of mpv's end must close, or mpv would never
                // see the socket close when ours does.
                drop(command);
                (None, spawned.map(|c| (c, None)))
            }
            Some(mechanism) => {
                let sandboxed = Sandboxed {
                    mechanism,
                    program,
                    run_dir: run_dir.path(),
                    screenshot_dir: Path::new(screenshot_dir),
                    session: &session,
                };
                let (granted, spawned) = sandboxed.spawn(command, &args, options);
                (Some(granted), spawned)
            }
        };
        let (child, holder) = spawned.map_err(SpawnError::Spawn)?;
        let pid = child.id();
        // No core dump: one would keep what mpv held in memory (a stream
        // URL with its token, what played) on disk. Set from outside
        // right after the start, before the first file reaches mpv over
        // the socket; the child handle still owns the PID, so the limit
        // cannot land on another process. A failure is ignored: the
        // dump stays as the system configures it.
        let _ = no_core_dumps(pid);
        let reaper = Arc::new(Reaper::new(
            child,
            matches!(mechanism, Some(Mechanism::Bubblewrap(_))),
            false,
        ));

        let (client, event_loop) = connect(reader_half, writer_half);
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
            socket: ours,
            reaper,
            reader: None,
            dropped,
            pid,
            granted,
            holder,
            run_dir: Some(run_dir),
        };
        match spawned_reader {
            Ok(handle) => process.reader = Some(handle),
            Err(e) => {
                process.stop();
                return Err(SpawnError::Thread(e));
            }
        }
        Ok((process, notices, checks))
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
    /// needs; always without a sandbox.
    #[must_use]
    pub(crate) fn covers(&self, access: &Access) -> bool {
        self.granted.as_ref().is_none_or(|g| g.covers(access))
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
        // mpv quits when the socket closes, even if `quit` was lost.
        let _ = self.socket.shutdown(Shutdown::Write);
        let exit = self.reaper.reap(QUIT_GRACE);
        // The reader ends at the end of the stream; make sure it does
        // even if something else still holds mpv's end.
        let _ = self.socket.shutdown(Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.holder = None;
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

/// What starting mpv in a sandbox takes.
struct Sandboxed<'a> {
    mechanism: &'a Mechanism,
    program: &'a Path,
    run_dir: &'a Path,
    screenshot_dir: &'a Path,
    session: &'a sandbox::rules::Session,
}

impl Sandboxed<'_> {
    /// Starts `command` (mpv's, or bubblewrap's in its place) with mpv's
    /// `args`, from a thread restricted to the rules.
    fn spawn(
        &self,
        mut command: Process,
        args: &[String],
        options: &LaunchOptions,
    ) -> (
        sandbox::Granted,
        io::Result<(Child, Option<sandbox::Holder>)>,
    ) {
        let granted = sandbox::Granted::new(self.session.clone(), &options.access);
        // mpv cannot make the folder inside the sandbox. A folder that
        // cannot be made, or whose real path is not safe, is not
        // granted, and screenshots fail. A folder that is itself a link
        // is refused too: it could point at a wider folder, such as all
        // of the user's pictures. Its real path is what is granted.
        let shots = Some(self.screenshot_dir)
            .filter(|dir| self.session.folder_is_safe(dir))
            .filter(|dir| std::fs::create_dir_all(dir).is_ok())
            .filter(|dir| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()))
            .and_then(|dir| std::fs::canonicalize(dir).ok())
            .filter(|real| self.session.folder_is_safe(real));
        let gpu = sandbox::gpu_devices();
        let rules = sandbox::rules::rules(&sandbox::rules::Launch {
            program: self.program,
            run_dir: self.run_dir,
            session: self.session,
            reads: granted.reads(),
            ports: options.access.ports(),
            profile: sandbox::rules::Profile::Window {
                screenshot_dir: shots.as_deref(),
                own_config: options.own_config,
                gpu_devices: &gpu,
            },
        })
        .applicable();
        let domain = match self.mechanism {
            Mechanism::Bubblewrap(_) => {
                command.args(sandbox::bwrap_args(&rules, self.run_dir));
                // bubblewrap forks mpv before the core file limit set
                // from outside can reach it: set it inside.
                if let Some(prlimit) = sandbox::prlimit() {
                    command.arg(prlimit).arg("--core=0").arg("--");
                }
                command.arg(self.program);
                sandbox::Domain::NetworkOnly
            }
            Mechanism::Landlock => sandbox::Domain::Full,
        };
        command.args(args);
        // The command, with mpv's end of the socket, is dropped in the
        // thread that starts it.
        (granted, sandbox::spawn(command, rules, domain))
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
    event_loop: ipc::EventLoop<UnixStream>,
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

/// Sets `pid`'s core file limit to zero, soft and hard.
fn no_core_dumps(pid: u32) -> Option<()> {
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?;
    let zero = rustix::process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    rustix::process::prlimit(Some(pid), rustix::process::Resource::Core, zero).ok()?;
    Some(())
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
