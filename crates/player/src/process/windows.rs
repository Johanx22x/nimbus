// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Starting and stopping mpv on Windows (ADR 0040): a private pipe as
//! mpv's standard input, a job object, and no sandbox.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Child, Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use winsys::{Job, Pipe};

use super::run_dir::{RunDir, random_name};
use super::{
    Exit, LaunchOptions, Launched, POLL, SpawnError, WRITE_TIMEOUT, env, flags, screenshot_folder,
    utf8_folder,
};

/// mpv's end of the connection, and ours.
pub(crate) type Socket = Pipe;

/// The exit code a terminated job leaves.
pub(crate) const KILLED: u32 = 1;

/// Nothing: a pipe has no half-close, and mpv on Windows does not quit
/// when its IPC client goes. `quit`, then the job, stop it.
pub(super) fn close_write(socket: &Socket) {
    let _ = socket;
}

/// Ends the reader, even if something else still holds mpv's end.
pub(super) fn close(socket: &Socket) {
    socket.close();
}

/// The environment mpv starts with: the allowlist, and `TEMP` and `TMP`
/// in its run folder.
pub(crate) fn environment(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    run_dir: &RunDir,
) -> Vec<(OsString, OsString)> {
    let mut environment = env::allowed(vars);
    let temp = run_dir.temp_dir().into_os_string();
    environment.push(("TEMP".into(), temp.clone()));
    environment.push(("TMP".into(), temp));
    environment
}

/// Starts mpv, without its reader or the read-back.
pub(super) fn launch(program: &Path, options: &LaunchOptions) -> Result<Launched, SpawnError> {
    utf8_folder(&options.runtime_dir, "runtime")?;
    let screenshots = screenshot_folder(&options.screenshot_dir);
    let screenshot_dir = utf8_folder(&screenshots, "screenshot")?;
    // Made beforehand, as the Linux sandbox does; one that cannot be made
    // only fails the screenshots.
    let _ = std::fs::create_dir_all(&screenshots);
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

    let job = Job::new().map_err(SpawnError::Spawn)?;
    let name = random_name().map_err(SpawnError::Socket)?;
    let (ours, theirs) = Pipe::pair(&format!("{}-mpv-{name}", domain::product::BINARY))
        .map_err(SpawnError::Socket)?;
    ours.set_write_timeout(Some(WRITE_TIMEOUT));
    let reader_half = ours.try_clone().map_err(SpawnError::Socket)?;
    let writer_half = ours.try_clone().map_err(SpawnError::Socket)?;

    let mut command = Process::new(program);
    command
        .env_clear()
        .envs(environment(options.environment.iter().cloned(), &run_dir))
        .current_dir(run_dir.path())
        // std makes a copy of mpv's end inheritable for this start only;
        // ours is never inheritable.
        .stdin(Stdio::from(theirs))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(&args);
    let spawned = command.spawn();
    // Our copy of mpv's end closes now: only mpv holds it.
    drop(command);
    let mut child = spawned.map_err(SpawnError::Spawn)?;
    // Into the job before mpv gets anything to do: until a file comes
    // over the pipe it only waits, idle. Should the assignment fail, it
    // is killed by its own handle, which still owns it.
    if let Err(e) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(SpawnError::Spawn(e));
    }
    let pid = child.id();
    Ok(Launched {
        socket: ours,
        reader_half,
        writer_half,
        reaper: Arc::new(Reaper::new(child, job)),
        pid,
        run_dir,
        checks,
    })
}

/// The child, its job, and how it ended once it has.
pub(crate) struct Reaper {
    child: Mutex<Child>,
    job: Job,
    exit: OnceLock<Exit>,
    killed: AtomicBool,
}

impl Reaper {
    pub(super) fn new(child: Child, job: Job) -> Self {
        Self {
            child: Mutex::new(child),
            job,
            exit: OnceLock::new(),
            killed: AtomicBool::new(false),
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
        let status = child.try_wait().ok().flatten()?;
        // Anything it left in the job goes with it (the job allows no
        // second process, so there should be none).
        let _ = self.job.terminate(KILLED);
        Some(*self.exit.get_or_init(|| Exit {
            status,
            killed: self.killed.load(Ordering::Relaxed),
        }))
    }

    /// Waits up to `grace` for the process to exit, then terminates the
    /// job and waits for that.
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
        self.killed.store(true, Ordering::Relaxed);
        // The job holds only mpv: terminating it ends mpv and nothing
        // else. The child's own handle is the fallback.
        if self.job.terminate(KILLED).is_err() {
            let _ = child.kill();
        }
        let status = child.wait();
        drop(child);
        let status = status.unwrap_or_else(|_| {
            <ExitStatus as std::os::windows::process::ExitStatusExt>::from_raw(KILLED)
        });
        *self.exit.get_or_init(|| Exit {
            status,
            killed: true,
        })
    }
}
