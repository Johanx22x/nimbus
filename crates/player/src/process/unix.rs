// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Starting and stopping mpv on Unix: a socket pair, the sandbox, and a
//! child reaped by its handle.

use std::io;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::run_dir::RunDir;
use super::sandbox::{self, Mechanism};
use super::{
    Exit, LaunchOptions, Launched, POLL, SpawnError, WRITE_TIMEOUT, env, flags, utf8_folder,
};

/// mpv's end of the connection, and ours.
pub(crate) type Socket = UnixStream;

/// Ours stops writing: mpv quits when its socket closes, even if `quit`
/// was lost.
pub(super) fn close_write(socket: &Socket) {
    let _ = socket.shutdown(Shutdown::Write);
}

/// Ends the reader, even if something else still holds mpv's end.
pub(super) fn close(socket: &Socket) {
    let _ = socket.shutdown(Shutdown::Both);
}

/// Starts mpv, without its reader or the read-back.
pub(super) fn launch(program: &Path, options: &LaunchOptions) -> Result<Launched, SpawnError> {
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

    Ok(Launched {
        socket: ours,
        reader_half,
        writer_half,
        reaper,
        pid,
        granted,
        holder,
        run_dir,
        checks,
    })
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

/// Sets `pid`'s core file limit to zero, soft and hard.
pub(crate) fn no_core_dumps(pid: u32) -> Option<()> {
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?;
    let zero = rustix::process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    rustix::process::prlimit(Some(pid), rustix::process::Resource::Core, zero).ok()?;
    Some(())
}

/// mpv's own status: through bubblewrap (`wrapped`), an exit code of
/// `128 + n` is mpv ended by signal `n` (mpv's own exit codes are below 5).
pub(crate) fn unwrap_status(status: ExitStatus, wrapped: bool) -> ExitStatus {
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

    /// How it ended, if that is recorded already; nothing is polled.
    pub(crate) fn recorded(&self) -> Option<Exit> {
        self.exit.get().copied()
    }

    pub(crate) fn try_exit(&self) -> Option<Exit> {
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
    pub(crate) fn reap(&self, grace: Duration) -> Exit {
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
