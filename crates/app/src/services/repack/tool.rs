// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The archive tool: where `bsdtar` is, whether it is safe to run, and
//! how it is started, in bubblewrap when that works.
//!
//! On Windows it is the system's own `tar.exe` (bsdtar, in
//! `%SystemRoot%\System32` since Windows 10 1803), run without a
//! sandbox (ADR 0042); which formats it reads depends on the Windows
//! build. Without it, archives are held and say why, as on Linux.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Where `bsdtar` is looked for, in order. Only system folders: a folder
/// on `PATH` the user can write would let anything they run replace it.
#[cfg(unix)]
fn bsdtar_candidates() -> Vec<PathBuf> {
    ["/usr/bin/bsdtar", "/bin/bsdtar", "/usr/local/bin/bsdtar"]
        .iter()
        .map(PathBuf::from)
        .collect()
}

/// Where `tar.exe` is looked for: the system folder only.
#[cfg(windows)]
fn bsdtar_candidates() -> Vec<PathBuf> {
    system32()
        .map(|dir| dir.join("tar.exe"))
        .into_iter()
        .collect()
}

/// `%SystemRoot%\System32`.
#[cfg(windows)]
fn system32() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32"))
}

/// Where bubblewrap is looked for, in order. None on Windows.
#[cfg(unix)]
const BWRAP: &[&str] = &["/usr/bin/bwrap", "/bin/bwrap"];
#[cfg(not(unix))]
const BWRAP: &[&str] = &[];

/// The folders of the host's root that hold programs and libraries,
/// recreated in the sandbox as they are: a link stays a link, a folder is
/// bound read only.
const SYSTEM_ROOTS: &[&str] = &["/bin", "/sbin", "/lib", "/lib64", "/lib32"];

/// Where the archive is seen inside the sandbox.
const SANDBOX_ARCHIVE: &str = "/archive";

/// How long the sandbox check may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a tool cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
    /// It is not there.
    Missing,
    /// It is not an executable regular file.
    NotExecutable,
    /// It, or a folder above it, belongs to someone other than root or
    /// the user, or can be written by others.
    Unsafe,
    /// The sandbox did not run the tool.
    SandboxFailed,
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "bsdtar is not installed",
            Self::NotExecutable => "bsdtar is not an executable file",
            Self::Unsafe => "bsdtar, or a folder it is in, can be changed by other users",
            Self::SandboxFailed => "bubblewrap could not run bsdtar",
        })
    }
}

impl std::error::Error for ToolError {}

/// A checked `bsdtar`, and the sandbox it runs in, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    pub(super) program: PathBuf,
    pub(super) sandbox: Option<Sandbox>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Sandbox {
    bwrap: PathBuf,
    /// Arguments that rebuild the host's system roots.
    roots: Vec<OsString>,
}

impl Tool {
    /// The system's `bsdtar`, from `/usr/bin`, `/bin` or `/usr/local/bin`,
    /// in bubblewrap when the system has it and a check run works; else
    /// without.
    ///
    /// # Errors
    ///
    /// No `bsdtar` in those folders passes [`Tool::unsandboxed`]'s
    /// checks: the first one's reason.
    pub fn system() -> Result<Self, ToolError> {
        let mut first = None;
        let mut program = None;
        for candidate in bsdtar_candidates() {
            match checked(&candidate) {
                Ok(path) => {
                    program = Some(path);
                    break;
                }
                Err(ToolError::Missing) => {}
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
        let Some(program) = program else {
            return Err(first.unwrap_or(ToolError::Missing));
        };
        let mut why = None;
        for candidate in BWRAP {
            match Self::sandboxed(&program, Path::new(candidate)) {
                Ok(tool) => {
                    tracing::debug!("archives are read by bsdtar in bubblewrap");
                    return Ok(tool);
                }
                Err(ToolError::Missing) => {}
                Err(e) => {
                    why.get_or_insert(e);
                }
            }
        }
        // Found once a session (`Repacker::system` keeps it), so said once.
        #[cfg(unix)]
        tracing::warn!(
            "archives are repacked by bsdtar without a sandbox: {}",
            sandbox_reason(why)
        );
        #[cfg(not(unix))]
        tracing::warn!("archives are repacked by tar.exe without a sandbox (ADR 0042)");
        Ok(Self {
            program,
            sandbox: None,
        })
    }

    /// `program`, run as it is, once it passes the checks: an absolute
    /// path to an executable regular file, owned by root or the user and
    /// not writable by others, in folders owned by root or the user that
    /// others cannot write (above its own folder, a folder others may
    /// write is allowed only if it is sticky, as `/tmp` is).
    ///
    /// # Errors
    ///
    /// [`ToolError`]: which check failed.
    pub fn unsandboxed(program: &Path) -> Result<Self, ToolError> {
        Ok(Self {
            program: checked(program)?,
            sandbox: None,
        })
    }

    /// `program` run in bubblewrap at `bwrap`, both checked as
    /// [`Tool::unsandboxed`] says, once a check run of `program
    /// --version` inside it succeeds.
    ///
    /// # Errors
    ///
    /// [`ToolError`]; [`ToolError::SandboxFailed`] when the check run
    /// fails, as where user namespaces are off.
    pub fn sandboxed(program: &Path, bwrap: &Path) -> Result<Self, ToolError> {
        Self::sandboxed_within(program, bwrap, PROBE_TIMEOUT)
    }

    /// [`Tool::sandboxed`], its check run given `timeout`.
    pub(super) fn sandboxed_within(
        program: &Path,
        bwrap: &Path,
        timeout: Duration,
    ) -> Result<Self, ToolError> {
        let tool = Self {
            program: checked(program)?,
            sandbox: Some(Sandbox {
                bwrap: checked(bwrap)?,
                roots: system_roots(),
            }),
        };
        if tool.probe(timeout) {
            Ok(tool)
        } else {
            Err(ToolError::SandboxFailed)
        }
    }

    /// Whether it runs in bubblewrap.
    #[must_use]
    pub fn is_sandboxed(&self) -> bool {
        self.sandbox.is_some()
    }

    /// Runs `program --version` the way archives are read, and says
    /// whether it exited cleanly within `timeout`. The watchdog kills it
    /// at the deadline, so a check run that never closes its output
    /// cannot hold the caller.
    fn probe(&self, timeout: Duration) -> bool {
        let mut command = self.wrapped(None, &[OsString::from("--version")]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return false;
        };
        let watch = super::Watchdog::start(&mut child, timeout);
        if let Some(stdout) = child.stdout.take() {
            // Bounded; the pipe closes when the child exits or is killed.
            let _ = stdout.take(4096).read_to_end(&mut Vec::new());
        }
        let fired = watch.stop();
        let exited = super::wait_briefly(&mut child);
        fired.is_none() && exited.is_some_and(|status| status.success())
    }

    /// The command that reads `archive` and writes its pax stream to the
    /// standard output.
    pub(super) fn command(&self, archive: &Path) -> Command {
        let inside = if self.sandbox.is_some() {
            Path::new(SANDBOX_ARCHIVE)
        } else {
            archive
        };
        self.wrapped(Some(archive), &super::tool_args(inside))
    }

    /// `program` with `args`, in the sandbox if there is one, with
    /// `archive` the only file of the user's it can see.
    pub(super) fn wrapped(&self, archive: Option<&Path>, args: &[OsString]) -> Command {
        let mut command = match &self.sandbox {
            None => {
                let mut command = Command::new(&self.program);
                command.args(args);
                command
            }
            Some(sandbox) => {
                let mut command = Command::new(&sandbox.bwrap);
                command.args([
                    "--unshare-all",
                    "--die-with-parent",
                    "--new-session",
                    "--cap-drop",
                    "ALL",
                    "--clearenv",
                    "--setenv",
                    "LC_ALL",
                    "C.UTF-8",
                    "--ro-bind",
                    "/usr",
                    "/usr",
                ]);
                command.args(&sandbox.roots);
                if !self.program.starts_with("/usr") {
                    command
                        .arg("--ro-bind")
                        .arg(&self.program)
                        .arg(&self.program);
                }
                if let Some(archive) = archive {
                    command.arg("--ro-bind").arg(archive).arg(SANDBOX_ARCHIVE);
                }
                // Nothing in it is writable, not even its own root.
                command
                    .args(["--remount-ro", "/", "--chdir", "/", "--"])
                    .arg(&self.program)
                    .args(args);
                command
            }
        };
        super::prepare(&mut command);
        command
    }
}

/// Why bubblewrap is not used, from the first candidate's error
/// (`None`: none is installed).
#[cfg(unix)]
pub(super) fn sandbox_reason(error: Option<ToolError>) -> &'static str {
    match error {
        None | Some(ToolError::Missing) => "bubblewrap is not installed",
        Some(ToolError::NotExecutable) => "bubblewrap is not an executable file",
        Some(ToolError::Unsafe) => {
            "bubblewrap, or a folder it is in, can be changed by other users"
        }
        Some(ToolError::SandboxFailed) => "bubblewrap could not run bsdtar",
    }
}

/// The bubblewrap arguments that rebuild [`SYSTEM_ROOTS`] as the host
/// has them.
fn system_roots() -> Vec<OsString> {
    let mut args = Vec::new();
    for root in SYSTEM_ROOTS {
        let Ok(meta) = fs::symlink_metadata(root) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(root) {
                args.extend(["--symlink".into(), target.into_os_string(), (*root).into()]);
            }
        } else if meta.is_dir() && !Path::new(root).starts_with("/usr") {
            args.extend(["--ro-bind".into(), (*root).into(), (*root).into()]);
        }
    }
    args
}

/// `path` resolved, once it passes [`Tool::unsandboxed`]'s checks.
#[cfg(unix)]
fn checked(path: &Path) -> Result<PathBuf, ToolError> {
    if !path.is_absolute() {
        return Err(ToolError::Unsafe);
    }
    let real = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ToolError::Missing),
        Err(_) => return Err(ToolError::Unsafe),
    };
    let meta = fs::metadata(&real).map_err(|_| ToolError::Unsafe)?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err(ToolError::NotExecutable);
    }
    let me = rustix::process::geteuid().as_raw();
    let owned = |m: &fs::Metadata| m.uid() == 0 || m.uid() == me;
    if !owned(&meta) || meta.mode() & 0o022 != 0 {
        return Err(ToolError::Unsafe);
    }
    for (depth, dir) in real.ancestors().skip(1).enumerate() {
        let meta = fs::metadata(dir).map_err(|_| ToolError::Unsafe)?;
        let writable = meta.mode() & 0o022 != 0;
        let sticky = meta.mode() & 0o1000 != 0;
        if !meta.is_dir() || !owned(&meta) || (writable && (depth == 0 || !sticky)) {
            return Err(ToolError::Unsafe);
        }
    }
    Ok(real)
}

/// `path` resolved, once it passes the checks Windows allows: an absolute
/// path to a regular file in the system folder (`%SystemRoot%\System32`),
/// which only the system can change, links resolved first.
#[cfg(windows)]
fn checked(path: &Path) -> Result<PathBuf, ToolError> {
    if !path.is_absolute() {
        return Err(ToolError::Unsafe);
    }
    let real = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ToolError::Missing),
        Err(_) => return Err(ToolError::Unsafe),
    };
    let meta = fs::metadata(&real).map_err(|_| ToolError::Unsafe)?;
    if !meta.is_file() {
        return Err(ToolError::NotExecutable);
    }
    let system = system32()
        .and_then(|dir| fs::canonicalize(dir).ok())
        .ok_or(ToolError::Unsafe)?;
    if real.parent() != Some(system.as_path()) {
        return Err(ToolError::Unsafe);
    }
    Ok(real)
}
