// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sandbox mpv runs in (ADR 0031).
//!
//! mpv parses hostile media. Running as the user, a compromised mpv
//! could ask the Secret Service on the session bus for Nimbus's tracker
//! token, read Nimbus's database and settings, or drive the compositor
//! through its socket. In the sandbox it reaches only:
//!
//! - the system's programs, libraries and their data, read only;
//! - the media it is to play, read only, file by file: each file and
//!   its tracks, and the video, audio and subtitle files beside it when
//!   their folder is a safe one (`rules::Session::folder_is_safe`); the
//!   font files of the torrent's fonts folder on the same terms;
//! - its run folder, and a screenshot folder of Nimbus's own;
//! - the GPU devices, `/proc` and `/sys`, read only;
//! - the Wayland socket (X11 only without one), the `PipeWire` and
//!   `PulseAudio` sockets, and no other UNIX socket: not the session or
//!   system bus, not the compositor's control socket, not the keyring's;
//! - TCP connections to the stream server's port only, and no UDP where
//!   the kernel can tell;
//! - no signals or abstract sockets outside the sandbox, and no
//!   `ptrace` of Nimbus.
//!
//! Two mechanisms, chosen by [`Sandbox::Auto`]:
//!
//! - **Landlock alone** (Linux 7.1, Landlock ABI 9, which restricts
//!   connecting to UNIX sockets by path): applied to a thread of the
//!   launcher's own, which starts mpv and ends (see `landlock.rs`);
//! - **bubblewrap** where the kernel is older: a mount namespace that
//!   holds only the granted paths, under Landlock's TCP rules and
//!   scopes (ABI 6, Linux 6.12).
//!
//! Neither available: mpv is not started ([`SandboxError`]).
//!
//! The same two mechanisms hold the M4 helper, which renders headless
//! and hands frames to Nimbus, under a narrower profile
//! ([`HelperGrants`], `rules::Profile`): one GPU's devices, no display
//! socket of any kind, at most the `PipeWire` socket, no screenshot
//! folder and nothing of the user's own folders.

mod bwrap;
mod gpu;
mod landlock;
pub(crate) mod rules;

#[cfg(test)]
mod helper_live_tests;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use gpu::fake;
pub use gpu::{Driver, Gpu, GpuError};

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) use self::landlock::Domain;
use self::rules::{Grant, Reads, Rule, Rules, Session};
use crate::ipc::Target;

/// How long the bubblewrap check may take: as long as a start's step
/// ([`super::START_TIMEOUT`]). A check that runs out means no sandbox,
/// and the helper is then never tried again, so a loaded desktop must not
/// make it fail.
const PROBE_TIMEOUT: Duration = super::START_TIMEOUT;

/// Which sandbox mpv is started in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Sandbox {
    /// Landlock where the kernel can do it all, else bubblewrap; with
    /// neither, mpv is not started. What Nimbus uses.
    #[default]
    Auto,
    /// Landlock alone, or not started.
    Landlock,
    /// Bubblewrap under Landlock's network rules, or not started.
    Bubblewrap,
    /// No sandbox: mpv with the user's rights and full file access, as
    /// before ADR 0031. For tests of the process layer on machines
    /// without a sandbox; Nimbus never starts mpv this way.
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
    /// Landlock alone, TCP rules and scopes (ABI 6) under bubblewrap.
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

/// The sandbox tests of mpv run in: `NIMBUS_TEST_SANDBOX` (`landlock`,
/// `bubblewrap` or `off`) when set, for running a suite under one
/// mechanism by hand; else the one this machine has, or none, said on
/// standard error, so the checks of mpv itself still run where no
/// sandbox can be made (a CI runner whose `AppArmor` policy forbids
/// bubblewrap's namespaces). The sandbox's own tests never fall back.
#[doc(hidden)]
#[must_use]
pub fn for_tests() -> Sandbox {
    match std::env::var("NIMBUS_TEST_SANDBOX").as_deref() {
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

/// Whether the helper gets the sound server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Sound {
    /// No sound socket: the helper plays without sound.
    #[default]
    Off,
    /// The session's `PipeWire` socket, as mpv in a window gets it. It
    /// gives the whole graph, the microphone included (ADR 0031,
    /// "What is still reachable"); a restricted socket from `PipeWire`'s
    /// security context narrowed little in S5c.
    PipeWire,
}

/// What the helper profile grants besides what every profile has (the
/// system, its binary, `/proc`, the media, its run folder, the stream's
/// ports).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperGrants {
    gpu: Gpu,
    sound: Sound,
}

impl HelperGrants {
    /// The helper renders on `gpu` and plays no sound.
    #[must_use]
    pub fn new(gpu: Gpu) -> Self {
        Self {
            gpu,
            sound: Sound::Off,
        }
    }

    /// Whether it gets the sound server.
    #[must_use]
    pub fn sound(mut self, sound: Sound) -> Self {
        self.sound = sound;
        self
    }

    pub(crate) fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    pub(crate) fn sound_server(&self) -> Sound {
        self.sound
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

    /// A file to play or add as a track, absolute and canonical. It is
    /// granted, and so are the video, audio and subtitle files beside it
    /// when their folder is safe.
    #[must_use]
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.files.insert(path.into());
        self
    }

    /// A fonts folder, absolute and canonical: its font files are
    /// granted where the folder is safe; else it is left out.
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

    /// The paths granted for reading in `session`, looked up on disk:
    /// each file, and the media files beside it in a safe folder; each
    /// safe fonts folder, to list, and its font files. A file beside is
    /// a regular one whose canonical path stays in the folder (no link
    /// out of it), granted by that path.
    pub(crate) fn reads(&self, session: &Session) -> Reads {
        let mut reads = Reads::default();
        for file in &self.files {
            reads.files.insert(file.clone());
            if let Some(dir) = file.parent().filter(|dir| session.folder_is_safe(dir)) {
                reads.files.extend(beside(dir, rules::is_media_name));
            }
        }
        for dir in self.fonts(session) {
            reads.files.extend(beside(dir, rules::is_font_name));
            reads.lists.insert(dir.clone());
        }
        reads
    }

    /// The fonts folders that may be granted.
    fn fonts<'a>(&'a self, session: &'a Session) -> impl Iterator<Item = &'a PathBuf> {
        self.folders
            .iter()
            .filter(|dir| session.folder_is_safe(dir))
    }

    pub(crate) fn ports(&self) -> &BTreeSet<u16> {
        &self.ports
    }
}

/// The regular files directly in `dir` whose names `wanted` accepts and
/// whose canonical paths stay in `dir`, by those paths.
fn beside(dir: &Path, wanted: fn(&std::ffi::OsStr) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| wanted(&e.file_name()))
        .filter_map(|e| std::fs::canonicalize(e.path()).ok())
        .filter(|real| real.parent() == Some(dir) && real.is_file())
        .collect()
}

/// What a running sandbox was given, to tell whether more media fits.
#[derive(Clone, Debug)]
pub(crate) struct Granted {
    session: Session,
    reads: Reads,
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

    pub(crate) fn reads(&self) -> &Reads {
        &self.reads
    }

    /// Whether everything `access` needs is granted already: each of its
    /// files, each of its fonts folders that may be granted, its ports.
    /// Nothing is looked up on disk.
    pub(crate) fn covers(&self, access: &Access) -> bool {
        access.files.is_subset(&self.reads.files)
            && access
                .fonts(&self.session)
                .all(|dir| self.reads.lists.contains(dir))
            && access.ports().is_subset(&self.ports)
    }
}

/// The folder mpv's screenshots go to: one of Nimbus's own, which Nimbus
/// makes and mpv may write in (ADR 0031). It is `chosen` when that is
/// named after the product (the default, `~/Pictures/Nimbus`), else a
/// folder so named inside it, so mpv never writes among the user's
/// other files.
#[must_use]
pub fn screenshot_folder(chosen: &Path) -> PathBuf {
    if chosen.file_name() == Some(std::ffi::OsStr::new(domain::product::NAME)) {
        chosen.to_path_buf()
    } else {
        chosen.join(domain::product::NAME)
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

/// Keeps the thread that started mpv in bubblewrap alive until it is
/// dropped: bubblewrap's `--die-with-parent` follows that thread, so
/// mpv is killed with bubblewrap, and with Nimbus. The thread shares only
/// the network rules with mpv, and bubblewrap's PID namespace hides it.
pub(crate) struct Holder {
    _release: mpsc::Sender<()>,
}

/// Starts `command` from a new thread restricted to `rules` as `domain`
/// says.
///
/// - [`Domain::Full`] (Landlock alone): the thread ends, and is joined,
///   before this returns. A thread of Nimbus's inside mpv's domain would
///   be in reach of mpv: its `/proc/<pid>/task/<tid>/` (environment,
///   descriptors) and `tgkill` on it, which Landlock allows within a
///   domain. No [`Holder`]: nothing follows the thread; mpv ends when
///   its socket closes, as without a sandbox.
/// - [`Domain::NetworkOnly`] (bubblewrap): the thread waits until the
///   [`Holder`] is dropped.
pub(crate) fn spawn(
    mut command: Command,
    rules: Rules,
    domain: Domain,
) -> io::Result<(Child, Option<Holder>)> {
    let hold = domain == Domain::NetworkOnly;
    let (release, released) = mpsc::channel::<()>();
    let (started_tx, started) = mpsc::sync_channel(1);
    let thread = thread::Builder::new()
        .name("mpv-sandbox".into())
        .spawn(move || {
            let child = landlock::restrict_thread(&rules, domain).and_then(|()| command.spawn());
            // The command (and mpv's end of the socket in it) is dropped
            // before waiting.
            drop(command);
            let ok = child.is_ok();
            let _ = started_tx.send(child);
            if ok && hold {
                // Ends when the holder is dropped.
                let _ = released.recv();
            }
        })?;
    let child = started
        .recv()
        .map_err(|_| io::Error::other("the sandbox thread ended"))?;
    if !hold && thread.join().is_err() {
        // Never leave an mpv running that Nimbus no longer tracks.
        if let Ok(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err(io::Error::other("the sandbox thread panicked"));
    }
    let child = child?;
    Ok((child, hold.then_some(Holder { _release: release })))
}
