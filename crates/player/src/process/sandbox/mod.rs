// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sandbox mpv runs in (ADR 0031).
//!
//! mpv parses hostile media. Running as the user, a compromised mpv
//! could ask the Secret Service on the session bus for Teno's tracker
//! token, read Teno's database and settings, or drive the compositor
//! through its socket. In the sandbox it reaches only:
//!
//! - the system's programs, libraries and their data, read only;
//! - the media it is to play, read only: the file's folder (for the
//!   subtitle and audio files beside it) when that folder is a safe one
//!   to grant whole ([`rules::Session::folder_is_safe`]), else the file
//!   alone; and the torrent's fonts folder on the same terms;
//! - its run folder, and the screenshot folder for new files;
//! - the GPU devices, `/proc` and `/sys`, read only;
//! - the Wayland (or X11), `PipeWire` and `PulseAudio` sockets, and no
//!   other UNIX socket: not the session or system bus, not the
//!   compositor's control socket, not the keyring's;
//! - TCP connections to the stream server's port only, and no UDP where
//!   the kernel can tell;
//! - no signals or abstract sockets outside the sandbox, and no
//!   `ptrace` of Teno.
//!
//! Two mechanisms, chosen by [`Sandbox::Auto`]:
//!
//! - **Landlock alone** (Linux 7.1, Landlock ABI 9, which restricts
//!   connecting to UNIX sockets by path): applied to a thread of the
//!   launcher's own, which then starts mpv (see `landlock.rs`);
//! - **bubblewrap** where the kernel is older: a mount namespace that
//!   holds only the granted paths, under Landlock's TCP rules (ABI 4,
//!   Linux 6.7).
//!
//! Neither available: mpv is not started ([`SandboxError`]).

mod bwrap;
mod landlock;
pub(crate) mod rules;

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) use self::landlock::Domain;
use self::rules::{Grant, Rule, Rules, Session};
use crate::ipc::Target;

/// How long the bubblewrap check may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Which sandbox mpv is started in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Sandbox {
    /// Landlock where the kernel can do it all, else bubblewrap; with
    /// neither, mpv is not started. What Teno uses.
    #[default]
    Auto,
    /// Landlock alone, or not started.
    Landlock,
    /// Bubblewrap under Landlock's network rules, or not started.
    Bubblewrap,
    /// No sandbox: mpv with the user's rights and full file access, as
    /// before ADR 0031. For tests of the process layer on machines
    /// without a sandbox; Teno never starts mpv this way.
    Off,
}

/// The mechanism a sandbox runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mechanism {
    /// Landlock alone.
    Landlock,
    /// Bubblewrap at this path, under Landlock's network rules.
    Bubblewrap(PathBuf),
}

/// Why mpv cannot be sandboxed here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SandboxError {
    /// The kernel lacks the Landlock features needed: all of ABI 9 for
    /// Landlock alone, TCP rules (ABI 4) under bubblewrap.
    #[error("the kernel cannot sandbox the player")]
    Kernel,
    /// No bubblewrap at `/usr/bin/bwrap` that passes the binary checks.
    #[error("bubblewrap is not installed")]
    NoBubblewrap,
    /// Bubblewrap is there but could not make a sandbox (user
    /// namespaces off, or forbidden by an `AppArmor` policy).
    #[error("bubblewrap could not make the sandbox")]
    Bubblewrap,
}

/// The mechanism `choice` runs on here, `None` for [`Sandbox::Off`].
/// Nothing is restricted; the bubblewrap check starts it once.
///
/// # Errors
///
/// [`SandboxError`] when the choice cannot be met.
pub fn mechanism(choice: Sandbox) -> Result<Option<Mechanism>, SandboxError> {
    let landlock = || landlock::supported(Domain::Full);
    let bubblewrap = || -> Result<Mechanism, SandboxError> {
        if !landlock::supported(Domain::NetworkOnly) {
            return Err(SandboxError::Kernel);
        }
        let path = bwrap::find().ok_or(SandboxError::NoBubblewrap)?;
        probe(&path)?;
        Ok(Mechanism::Bubblewrap(path))
    };
    let found = match choice {
        Sandbox::Off => return Ok(None),
        Sandbox::Landlock | Sandbox::Auto if landlock() => Mechanism::Landlock,
        Sandbox::Landlock => return Err(SandboxError::Kernel),
        Sandbox::Bubblewrap | Sandbox::Auto => bubblewrap()?,
    };
    Ok(Some(found))
}

/// The sandbox tests of mpv run in: `TENO_TEST_SANDBOX` (`landlock`,
/// `bubblewrap` or `off`) when set, for running a suite under one
/// mechanism by hand; else the one this machine has, or none, said on
/// standard error, so the checks of mpv itself still run where no
/// sandbox can be made (a CI runner whose `AppArmor` policy forbids
/// bubblewrap's namespaces). The sandbox's own tests never fall back.
#[doc(hidden)]
#[must_use]
pub fn for_tests() -> Sandbox {
    match std::env::var("TENO_TEST_SANDBOX").as_deref() {
        Ok("landlock") => return Sandbox::Landlock,
        Ok("bubblewrap") => return Sandbox::Bubblewrap,
        Ok("off") => return Sandbox::Off,
        _ => {}
    }
    match mechanism(Sandbox::Auto) {
        Ok(_) => Sandbox::Auto,
        Err(e) => {
            eprintln!("no sandbox here ({e}): mpv runs without one");
            Sandbox::Off
        }
    }
}

/// Starts `true` in bubblewrap as mpv would be: the same namespaces,
/// under the same network rules.
fn probe(bwrap: &Path) -> Result<(), SandboxError> {
    probe_within(bwrap, PROBE_TIMEOUT)
}

/// [`probe`], given `timeout`.
fn probe_within(bwrap: &Path, timeout: Duration) -> Result<(), SandboxError> {
    let program = ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.exists())
        .ok_or(SandboxError::Bubblewrap)?;
    let rules = Rules {
        paths: rules::SYSTEM
            .iter()
            .map(|p| Rule {
                path: PathBuf::from(p),
                grant: Grant::Exec,
            })
            .collect(),
        ports: BTreeSet::new(),
    };
    let mut command = Command::new(bwrap);
    command
        .args(bwrap::args(&rules, Path::new("/")))
        .arg(program)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (mut child, holder) =
        spawn(command, rules, Domain::NetworkOnly).map_err(|_| SandboxError::Bubblewrap)?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    drop(holder);
    match status {
        Some(status) if status.success() => Ok(()),
        _ => Err(SandboxError::Bubblewrap),
    }
}

/// What the media mpv is to play needs to read, and the stream ports it
/// connects to. Built from what the player checked before loading.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Access {
    files: BTreeSet<PathBuf>,
    folders: BTreeSet<PathBuf>,
    ports: BTreeSet<u16>,
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Paths name what plays: counts only.
        f.debug_struct("Access")
            .field("files", &self.files.len())
            .field("folders", &self.folders.len())
            .field("ports", &self.ports)
            .finish()
    }
}

impl Access {
    /// Nothing: no media.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A file to play or add as a track, absolute and canonical: its
    /// folder is granted, or the file alone where the folder may not be
    /// granted whole.
    #[must_use]
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.files.insert(path.into());
        self
    }

    /// A folder to read whole (fonts), absolute and canonical; left out
    /// where it may not be granted whole.
    #[must_use]
    pub fn folder(mut self, path: impl Into<PathBuf>) -> Self {
        self.folders.insert(path.into());
        self
    }

    /// A TCP port to connect to (the stream server's, on loopback).
    #[must_use]
    pub fn port(mut self, port: u16) -> Self {
        self.ports.insert(port);
        self
    }

    /// A file to play or add as a track, or a loopback URL.
    pub(crate) fn target(&mut self, target: &Target) {
        if let Some(path) = target.local_path() {
            self.files.insert(path.to_path_buf());
        }
        if let Some(port) = target.port() {
            self.ports.insert(port);
        }
    }

    /// The paths granted for reading in `session`: each file's folder
    /// when it may be granted whole, else the file; each fonts folder
    /// that may be.
    pub(crate) fn reads(&self, session: &Session) -> BTreeSet<PathBuf> {
        let files = self.files.iter().map(|file| {
            file.parent()
                .filter(|dir| session.folder_is_safe(dir))
                .unwrap_or(file)
                .to_path_buf()
        });
        let folders = self
            .folders
            .iter()
            .filter(|dir| session.folder_is_safe(dir))
            .cloned();
        files.chain(folders).collect()
    }

    pub(crate) fn ports(&self) -> &BTreeSet<u16> {
        &self.ports
    }
}

/// What a running sandbox was given, to tell whether more media fits.
#[derive(Clone, Debug)]
pub(crate) struct Granted {
    session: Session,
    reads: BTreeSet<PathBuf>,
    ports: BTreeSet<u16>,
}

impl Granted {
    pub(crate) fn new(session: Session, access: &Access) -> Self {
        Self {
            reads: access.reads(&session),
            ports: access.ports().clone(),
            session,
        }
    }

    pub(crate) fn reads(&self) -> &BTreeSet<PathBuf> {
        &self.reads
    }

    /// Whether everything `access` needs is granted already.
    pub(crate) fn covers(&self, access: &Access) -> bool {
        access
            .reads(&self.session)
            .iter()
            .all(|p| self.reads.iter().any(|r| p.starts_with(r)))
            && access.ports().is_subset(&self.ports)
    }
}

/// bubblewrap's arguments before the program.
pub(crate) fn bwrap_args(rules: &Rules, workdir: &Path) -> Vec<std::ffi::OsString> {
    bwrap::args(rules, workdir)
}

/// util-linux's `prlimit`, to start mpv with no core file inside
/// bubblewrap.
pub(crate) fn prlimit() -> Option<&'static Path> {
    ["/usr/bin/prlimit", "/bin/prlimit"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file())
}

/// The `/dev` entries of GPU drivers besides `/dev/dri`.
pub(crate) fn gpu_devices() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir("/dev") else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| rules::is_gpu_device(&e.file_name()))
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Keeps the thread that started a sandboxed process alive until it is
/// dropped: bubblewrap's `--die-with-parent` follows that thread, so
/// mpv is killed with bubblewrap, and with Teno.
pub(crate) struct Holder {
    _release: mpsc::Sender<()>,
}

/// Starts `command` from a new thread restricted to `rules` as `domain`
/// says. The thread waits until the [`Holder`] is dropped.
pub(crate) fn spawn(
    mut command: Command,
    rules: Rules,
    domain: Domain,
) -> io::Result<(Child, Holder)> {
    let (release, released) = mpsc::channel::<()>();
    let (started_tx, started) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("mpv-sandbox".into())
        .spawn(move || {
            let child = landlock::restrict_thread(&rules, domain).and_then(|()| command.spawn());
            // The command (and mpv's end of the socket in it) is dropped
            // before waiting.
            drop(command);
            let ok = child.is_ok();
            let _ = started_tx.send(child);
            if ok {
                // Ends when the holder is dropped.
                let _ = released.recv();
            }
        })?;
    let child = started
        .recv()
        .map_err(|_| io::Error::other("the sandbox thread ended"))??;
    Ok((child, Holder { _release: release }))
}
