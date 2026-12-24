// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The M4 helper process (ADR 0031, "Helper profile"): a program of
//! Nimbus's that runs libmpv headless and hands frames to Nimbus over its
//! socket. It never talks to the compositor, so it is started in the
//! helper profile, which grants one GPU and at most the sound server.
//!
//! As with mpv: the binary passes the same checks, the command is an
//! argument list, the IPC socket is its standard input, the environment
//! is cleared, and it gets a run folder that is removed when it is done.
//! Unlike mpv:
//!
//! - **Environment**: locale and GPU driver selection only
//!   (`env::helper_allowed`), and never a `DBUS_` or `WAYLAND_`
//!   variable. `HOME` is the run folder; `XDG_RUNTIME_DIR` is a folder
//!   of its own inside it, not the session's, so nothing (libpipewire's
//!   realtime module, S5c finding 7) finds a bus there; caches
//!   (fontconfig's, NVIDIA's shaders) go to another; `PIPEWIRE_REMOTE`
//!   names the granted socket.
//! - **Two sockets** (ADR 0034): the JSON IPC, a stream socket, on its
//!   standard input, which libmpv reads as `input-ipc-client=fd://0` as
//!   M3's mpv does; and the frame socket, a `SOCK_SEQPACKET` (ADR 0032),
//!   on its standard output. Both are standard streams because those are
//!   the descriptors `std` hands a child without `unsafe` code.
//! - **No protocol here**: the sockets are handed to the caller as they
//!   are (`HelperMpv` speaks both).
//! - **Standard error** goes nowhere, unless `NIMBUS_DEBUG_AVSYNC=1` is in
//!   Nimbus's environment: the helper then gets that variable and prints
//!   its A/V sync readout (S5e), and Nimbus reads its standard error into
//!   its own log, at `info` under the target `player::helper`. The lines
//!   are the helper's, so they are cut to [`STDERR_LINE`] bytes, control
//!   characters are replaced, and after [`STDERR_LINES`] lines the rest
//!   is read and dropped. A pipe, not Nimbus's own standard error: that
//!   may be a terminal, and a sandboxed process must not hold one.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;

use super::binary::check_binary;
use super::run_dir::RunDir;
use super::sandbox::{self, Access, HelperGrants, Mechanism, Sandbox, Sound};
use super::{Exit, QUIT_GRACE, Reaper, SpawnError, env, no_core_dumps};

#[cfg(test)]
#[path = "helper_tests.rs"]
mod tests;

/// How the helper is started.
#[derive(Clone)]
pub struct HelperOptions {
    runtime_dir: PathBuf,
    grants: HelperGrants,
    environment: Vec<(OsString, OsString)>,
    sandbox: Sandbox,
    access: Access,
    args: Vec<OsString>,
}

impl std::fmt::Debug for HelperOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The environment may hold secrets of Nimbus's own.
        f.debug_struct("HelperOptions")
            .field("grants", &self.grants)
            .field("sandbox", &self.sandbox)
            .field("access", &self.access)
            .finish_non_exhaustive()
    }
}

impl HelperOptions {
    /// The run folder goes under `runtime_dir` (normally
    /// `$XDG_RUNTIME_DIR`); the helper gets `grants`. The environment
    /// is this process's, filtered when the helper starts.
    #[must_use]
    pub fn new(runtime_dir: impl Into<PathBuf>, grants: HelperGrants) -> Self {
        Self {
            runtime_dir: runtime_dir.into(),
            grants,
            environment: std::env::vars_os().collect(),
            sandbox: Sandbox::Auto,
            access: Access::new(),
            args: Vec::new(),
        }
    }

    /// The sandbox it starts in; [`Sandbox::Auto`] by default.
    #[must_use]
    pub fn sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = sandbox;
        self
    }

    /// What the media needs: fixed for the life of the process.
    #[must_use]
    pub fn access(mut self, access: Access) -> Self {
        self.access = access;
        self
    }

    /// The environment to filter, in place of this process's.
    #[must_use]
    pub fn environment(mut self, vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        self.environment = vars.into_iter().collect();
        self
    }

    /// What the helper is granted.
    pub(crate) fn grants(&self) -> &HelperGrants {
        &self.grants
    }

    /// The helper's arguments.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }
}

/// A running helper. Dropping it shuts it down as
/// [`HelperProcess::shutdown`] does.
pub struct HelperProcess {
    socket: UnixStream,
    frames: Option<OwnedFd>,
    /// What the sandbox grants; `None` without one.
    granted: Option<sandbox::Granted>,
    reaper: Arc<Reaper>,
    pid: u32,
    // Released after the process is gone (bubblewrap dies with it).
    holder: Option<sandbox::Holder>,
    // Removed after the process is gone (field order: last).
    run_dir: Option<RunDir>,
}

impl std::fmt::Debug for HelperProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperProcess")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl HelperProcess {
    /// Starts `program` (an absolute path; checked as mpv's binary is)
    /// in the helper profile.
    ///
    /// # Errors
    ///
    /// [`SpawnError`]; [`SpawnError::Binary`] when `program` fails its
    /// checks.
    pub fn spawn(program: &Path, options: &HelperOptions) -> Result<Self, SpawnError> {
        Self::spawn_with(program, options, |_| options.args.clone())
    }

    /// [`HelperProcess::spawn`] with the arguments made from the run
    /// folder (mpv's flags name folders in it), in place of
    /// [`HelperOptions::args`].
    pub(crate) fn spawn_with(
        program: &Path,
        options: &HelperOptions,
        args: impl FnOnce(&RunDir) -> Vec<OsString>,
    ) -> Result<Self, SpawnError> {
        let program = std::fs::canonicalize(program)
            .map_err(|_| SpawnError::Binary(super::FindError::NotFound))?;
        check_binary(&program).map_err(SpawnError::Binary)?;
        let mechanism = sandbox::mechanism(options.sandbox).map_err(SpawnError::Sandbox)?;
        let run_dir = RunDir::create(&options.runtime_dir).map_err(SpawnError::RunDir)?;
        let dirs = Dirs::create(run_dir.path()).map_err(SpawnError::RunDir)?;
        // Nimbus's view of the session: which folders are safe, where the
        // sound server's socket is.
        let session =
            sandbox::rules::Session::current(&env::allowed(options.environment.iter().cloned()));
        let sound = (options.grants.sound_server() == Sound::PipeWire)
            .then(|| session.pipewire_socket())
            .flatten();
        let environment = environment(&options.environment, &dirs, sound.as_deref());
        let readout = debug_avsync(&options.environment);

        let args = args(&run_dir);
        let (ours, theirs) = UnixStream::pair().map_err(SpawnError::Socket)?;
        let (frames, their_frames) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::SEQPACKET,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| SpawnError::Socket(e.into()))?;
        let mut command = match &mechanism {
            Some(Mechanism::Bubblewrap(bwrap)) => Process::new(bwrap),
            _ => Process::new(&program),
        };
        // A process group of its own, killed with it: a fork it makes
        // cannot keep the frame socket open after it (ADR 0034).
        command
            .process_group(0)
            .env_clear()
            .envs(environment)
            .current_dir(run_dir.path())
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::from(their_frames))
            .stderr(if readout {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let spawned = match &mechanism {
            None => {
                let spawned = command.args(&args).spawn();
                drop(command);
                (None, spawned.map(|c| (c, None)))
            }
            Some(mechanism) => {
                let granted = sandbox::Granted::new(session.clone(), &options.access);
                let rules = sandbox::rules::rules(&sandbox::rules::Launch {
                    program: &program,
                    run_dir: run_dir.path(),
                    session: &session,
                    reads: granted.reads(),
                    ports: options.access.ports(),
                    profile: sandbox::rules::Profile::Helper(&options.grants),
                })
                .applicable();
                let domain = match mechanism {
                    Mechanism::Bubblewrap(_) => {
                        command.args(sandbox::bwrap_args(&rules, run_dir.path()));
                        if let Some(prlimit) = sandbox::prlimit() {
                            command.arg(prlimit).arg("--core=0").arg("--");
                        }
                        command.arg(&program);
                        sandbox::Domain::NetworkOnly
                    }
                    Mechanism::Landlock => sandbox::Domain::Full,
                };
                command.args(&args);
                (Some(granted), sandbox::spawn(command, rules, domain))
            }
        };
        let (granted, spawned) = spawned;
        let (mut child, holder) = spawned.map_err(SpawnError::Spawn)?;
        let pid = child.id();
        if let Some(stderr) = child.stderr.take() {
            // Ends at the helper's end (EOF); the log loses nothing it
            // needs if the thread cannot start.
            let _ = std::thread::Builder::new()
                .name("helper-stderr".into())
                .spawn(move || {
                    forward_stderr(stderr, |line| {
                        tracing::info!(target: "player::helper", pid, "{line}");
                    });
                });
        }
        let _ = no_core_dumps(pid);
        Ok(Self {
            socket: ours,
            frames: Some(frames),
            granted,
            reaper: Arc::new(Reaper::new(
                child,
                matches!(mechanism, Some(Mechanism::Bubblewrap(_))),
                true,
            )),
            pid,
            holder,
            run_dir: Some(run_dir),
        })
    }

    /// Nimbus's end of the helper's IPC socket (its standard input).
    #[must_use]
    pub fn socket(&self) -> &UnixStream {
        &self.socket
    }

    /// Nimbus's end of the frame socket (the helper's standard output), a
    /// close-on-exec `SOCK_SEQPACKET`; `None` once taken.
    pub fn take_frames(&mut self) -> Option<OwnedFd> {
        self.frames.take()
    }

    /// Whether the sandbox it runs in already grants what `access`
    /// needs; always without a sandbox.
    #[must_use]
    pub(crate) fn covers(&self, access: &Access) -> bool {
        self.granted.as_ref().is_none_or(|g| g.covers(access))
    }

    /// The process id, for diagnostics only.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// How the process ended, if it has.
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        self.reaper.try_exit()
    }

    /// The run folder, while the process runs.
    #[must_use]
    pub fn run_dir(&self) -> Option<&Path> {
        self.run_dir.as_ref().map(RunDir::path)
    }

    /// Closes the socket, waits up to [`QUIT_GRACE`], then kills the
    /// process; then removes the run folder.
    #[must_use = "the exit says whether the helper had to be killed"]
    pub fn shutdown(mut self) -> Exit {
        self.stop()
    }

    /// The process's reaper, for a thread that waits on its end.
    pub(crate) fn reaper(&self) -> Arc<Reaper> {
        Arc::clone(&self.reaper)
    }

    pub(crate) fn stop(&mut self) -> Exit {
        // Either socket's end stops the helper; the frame socket may be
        // with its reader thread, so the IPC socket is the one closed.
        let _ = self.socket.shutdown(Shutdown::Both);
        self.frames = None;
        let exit = self.reaper.reap(QUIT_GRACE);
        self.holder = None;
        self.run_dir = None;
        exit
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        if self.run_dir.is_some() {
            self.stop();
        }
    }
}

/// The helper's own folders inside its run folder.
pub(crate) struct Dirs {
    pub(crate) home: PathBuf,
    pub(crate) runtime: PathBuf,
    pub(crate) cache: PathBuf,
}

impl Dirs {
    fn create(run_dir: &Path) -> io::Result<Self> {
        let dirs = Self::in_run_dir(run_dir);
        for dir in [&dirs.runtime, &dirs.cache] {
            std::fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        Ok(dirs)
    }

    pub(crate) fn in_run_dir(run_dir: &Path) -> Self {
        Self {
            home: run_dir.to_path_buf(),
            runtime: run_dir.join("runtime"),
            cache: run_dir.join("cache"),
        }
    }
}

/// The helper's environment: what `env::helper_allowed` passes of
/// `vars`, then its folders and the sound socket. Nothing that starts
/// with `DBUS_` or `WAYLAND_`.
/// Whether `vars` turn on the helper's A/V sync readout.
pub(crate) fn debug_avsync(vars: &[(OsString, OsString)]) -> bool {
    vars.iter()
        .any(|(name, value)| name == env::DEBUG_AVSYNC && value == "1")
}

/// The longest helper stderr line logged, in bytes; the rest is cut.
pub(crate) const STDERR_LINE: usize = 512;
/// Helper stderr lines logged at most; later ones are read and dropped.
/// A readout line comes every 2 s or more, so this is hours of them.
pub(crate) const STDERR_LINES: usize = 10_000;

/// Reads the helper's standard error to its end and hands `log` each
/// line, made safe for a log: cut to [`STDERR_LINE`] bytes, invalid
/// UTF-8 and control characters replaced, at most [`STDERR_LINES`].
pub(crate) fn forward_stderr(stderr: impl Read, mut log: impl FnMut(&str)) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    let mut logged = 0;
    loop {
        line.clear();
        // At most a line's worth plus one byte, so a line with no end
        // cannot grow the buffer.
        match (&mut reader)
            .take(STDERR_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let ended = line.last() == Some(&b'\n');
        if !ended {
            // Too long: drop the rest of it.
            let mut rest = Vec::new();
            loop {
                rest.clear();
                match (&mut reader).take(4096).read_until(b'\n', &mut rest) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if rest.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
        }
        if logged == STDERR_LINES {
            continue;
        }
        logged += 1;
        let text: String = String::from_utf8_lossy(&line[..line.len().min(STDERR_LINE)])
            .trim_end_matches('\n')
            .chars()
            .map(|c| if c.is_control() && c != '\t' { '?' } else { c })
            .collect();
        log(&text);
    }
}

pub(crate) fn environment(
    vars: &[(OsString, OsString)],
    dirs: &Dirs,
    sound: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    let mut out = env::helper_allowed(vars.iter().cloned());
    let mut set = |name: &str, value: &Path| out.push((name.into(), value.into()));
    set("HOME", &dirs.home);
    set("XDG_RUNTIME_DIR", &dirs.runtime);
    set("XDG_CACHE_HOME", &dirs.cache);
    // NVIDIA's shader cache would go to `~/.cache/nvidia`.
    set("__GL_SHADER_DISK_CACHE_PATH", &dirs.cache);
    if let Some(socket) = sound {
        set("PIPEWIRE_REMOTE", socket);
    }
    out
}
