// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Finding the mpv binary, checking who may change it, and reading its
//! version. The checks differ by platform (`unix` and `windows` below);
//! finding it and reading its version do not, except that Windows also
//! looks beside Nimbus's own executable, where the release bundles mpv.

use std::ffi::OsStr;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// The oldest mpv this crate starts.
///
/// Every flag in the launch set and every per-file option is in
/// `mpv --list-options` of 0.41.0 and 0.42.0, and 0.41.0 embeds the same
/// built-in scripts as 0.42.0 (`console`, `select`, `context_menu`,
/// `commands`, `positioning`, `stats`, `osc`, `auto_profiles`,
/// `ytdl_hook`), each one either turned off by a flag or not reading the
/// audio device list. 0.40.0 has no `--load-context-menu` (and no
/// context menu script): mpv refuses to start on an unknown flag, so it
/// fails closed, and supporting it needs that flag left out by version
/// in both launch paths, the helper's libmpv included. Below 0.40 the
/// console's flag is `--load-osd-console` and `--load-commands`,
/// `--save-watch-history` and `--watch-history-path` do not exist
/// (mpv's `DOCS/interface-changes.rst`). The `play` flag of `loadfile`
/// (`append+play`) is 0.42's, so no load uses it.
pub const MIN_VERSION: Version = Version::new(0, 41, 0);

/// The program's name, as the first word of `mpv --version`.
const NAME: &str = "mpv";

/// The executable's file name, looked up on `PATH` (and beside Nimbus on
/// Windows).
#[cfg(unix)]
const FILE_NAME: &str = "mpv";
#[cfg(windows)]
const FILE_NAME: &str = "mpv.exe";

/// How long `mpv --version` may take. It answers in tens of
/// milliseconds on an idle machine, but much later on one that is busy
/// (a build, a game loading) or on the first start after an update,
/// when nothing of it is in the page cache yet: 3 s was seen to run out
/// on a loaded machine, refusing a good mpv. A hung binary still costs
/// only this long, off the UI thread.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// The most output read from `mpv --version`.
const MAX_VERSION_OUTPUT: u64 = 64 * 1024;

/// An mpv release number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// The major number.
    pub major: u16,
    /// The minor number.
    pub minor: u16,
    /// The patch number.
    pub patch: u16,
}

impl Version {
    /// `major.minor.patch`.
    #[must_use]
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// The version in the first line of `mpv --version`: `mpv v0.42.0`,
    /// `mpv 0.42.0`, or either with a suffix such as `-dirty` or a git
    /// description (`v0.42.0-12-gabcdef`). A missing patch number reads
    /// as 0.
    #[must_use]
    pub fn parse(output: &str) -> Option<Self> {
        let line = output.lines().next()?;
        let mut words = line.split_ascii_whitespace();
        if words.next()? != NAME {
            return None;
        }
        let word = words.next()?;
        let word = word.strip_prefix('v').unwrap_or(word);
        let end = word
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(word.len());
        let mut numbers = word[..end].split('.');
        let major = number(numbers.next()?)?;
        let minor = number(numbers.next()?)?;
        let patch = match numbers.next() {
            None => 0,
            Some(n) => number(n)?,
        };
        if numbers.next().is_some() {
            return None;
        }
        Some(Self::new(major, minor, patch))
    }
}

fn number(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 {
        return None;
    }
    s.parse().ok()
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// What is checked: the binary or the folder it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// The binary itself.
    Binary,
    /// The folder that holds it.
    Folder,
    /// A folder above that one.
    Ancestor,
}

impl fmt::Display for Checked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Binary => "the mpv binary",
            Self::Folder => "the folder of the mpv binary",
            Self::Ancestor => "a folder above the mpv binary",
        })
    }
}

/// Why no usable mpv was found. Paths are not repeated: the caller
/// knows what it asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FindError {
    /// Nothing at the configured path, or no `mpv` on `PATH`.
    #[error("mpv was not found")]
    NotFound,
    /// The configured path is relative.
    #[error("the mpv path is not absolute")]
    NotAbsolute,
    /// The path is not a regular file.
    #[error("the mpv path is not a file")]
    NotAFile,
    /// The file has no execute bit (on Windows: is not an `.exe`).
    #[error("the mpv binary is not executable")]
    NotExecutable,
    /// Group or others may write to it: anyone in that group could
    /// replace the player.
    #[error("{0} can be changed by other users")]
    Writable(Checked),
    /// Owned by someone other than root or this user.
    #[error("{0} belongs to another user")]
    Owner(Checked),
    /// The binary is set-user-ID or set-group-ID: hostile media would
    /// be parsed with another user's rights.
    #[error("the mpv binary is set-user-ID or set-group-ID")]
    SetId,
    /// Its owner or access list could not be read (Windows).
    #[error("who may change {0} could not be read")]
    Unreadable(Checked),
    /// `mpv --version` failed, timed out, or printed no version.
    #[error("the mpv version could not be read")]
    NoVersion,
    /// Older than [`MIN_VERSION`].
    #[error("mpv {0} is older than {MIN_VERSION}")]
    TooOld(Version),
}

/// An mpv binary that passed the checks: an absolute canonical path,
/// at least [`MIN_VERSION`], and that only this user or the system can
/// change, so it is started by path later.
///
/// - On Unix: owned by root or this user, not set-user-ID or
///   set-group-ID, not writable by group or others (nor its folder, nor
///   a folder above unless it is sticky), every folder on the way owned
///   by root or this user.
/// - On Windows: a regular `.exe`, not a reparse point; it, its folder
///   and every folder above owned by this user, `SYSTEM`,
///   Administrators or `TrustedInstaller`; no one else allowed to change
///   it, to add a file to its folder (a DLL it would load first), or to
///   delete or rename a folder above (`winsys::acl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MpvBinary {
    path: PathBuf,
    version: Version,
}

impl MpvBinary {
    /// The configured binary, or (on Windows) the bundled one beside
    /// Nimbus ([`bundled_dir`]), or the first `mpv` on this process's
    /// `PATH`, when `configured` is `None` or empty.
    ///
    /// # Errors
    ///
    /// As [`MpvBinary::find_in`].
    pub fn find(configured: Option<&Path>) -> Result<Self, FindError> {
        Self::find_in(configured, std::env::var_os("PATH").as_deref())
    }

    /// As [`MpvBinary::find`], with `search_path` as `PATH`. Only
    /// absolute entries of it are searched, once, in order; the first
    /// executable `mpv` found is the one checked, and a failed check
    /// does not move on to the next entry.
    ///
    /// # Errors
    ///
    /// The first check that fails ([`FindError`]).
    pub fn find_in(
        configured: Option<&Path>,
        search_path: Option<&OsStr>,
    ) -> Result<Self, FindError> {
        Self::find_with(configured, bundled_dir().as_deref(), search_path)
    }

    /// As [`MpvBinary::find_in`], with `bundled` as the folder a bundled
    /// mpv is looked for in, after the configured path and before
    /// `PATH`.
    ///
    /// # Errors
    ///
    /// The first check that fails ([`FindError`]).
    pub fn find_with(
        configured: Option<&Path>,
        bundled: Option<&Path>,
        search_path: Option<&OsStr>,
    ) -> Result<Self, FindError> {
        let candidate = Self::candidate_with(configured, bundled, search_path)?;
        let path = std::fs::canonicalize(&candidate).map_err(|_| FindError::NotFound)?;
        check_binary(&path)?;
        let version = read_version(&path)?;
        if version < MIN_VERSION {
            return Err(FindError::TooOld(version));
        }
        Ok(Self { path, version })
    }

    /// The file [`MpvBinary::find_in`] would check, without checking it
    /// or starting it: the configured path, or the first executable
    /// `mpv` on `search_path`. For showing which mpv a failed check was
    /// about (the settings' "too old" row).
    ///
    /// # Errors
    ///
    /// [`FindError::NotAbsolute`] for a relative configured path,
    /// [`FindError::NotFound`] when `PATH` holds no `mpv`.
    pub fn candidate(
        configured: Option<&Path>,
        search_path: Option<&OsStr>,
    ) -> Result<PathBuf, FindError> {
        Self::candidate_with(configured, bundled_dir().as_deref(), search_path)
    }

    /// As [`MpvBinary::candidate`], with `bundled` as the folder a
    /// bundled mpv is looked for in: its `mpv` file, when there is one,
    /// comes after the configured path and before `PATH`.
    ///
    /// # Errors
    ///
    /// As [`MpvBinary::candidate`].
    pub fn candidate_with(
        configured: Option<&Path>,
        bundled: Option<&Path>,
        search_path: Option<&OsStr>,
    ) -> Result<PathBuf, FindError> {
        match configured.filter(|p| !p.as_os_str().is_empty()) {
            Some(path) if !path.is_absolute() => Err(FindError::NotAbsolute),
            Some(path) => Ok(path.to_path_buf()),
            None => bundled
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(FILE_NAME))
                .filter(|file| file.is_file())
                .or_else(|| search_path.and_then(look_up))
                .ok_or(FindError::NotFound),
        }
    }

    /// The absolute, canonical path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The version it reported.
    #[must_use]
    pub fn version(&self) -> Version {
        self.version
    }
}

/// Where a bundled mpv is looked for: the folder of Nimbus's own
/// executable on Windows, where the release puts `mpv.exe`; none on Unix,
/// whose packages use the system's mpv.
#[must_use]
pub fn bundled_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
    }
    #[cfg(unix)]
    {
        None
    }
}

/// The first absolute `PATH` entry holding an executable `mpv` file.
fn look_up(search_path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(search_path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(FILE_NAME))
        .find(|candidate| std::fs::metadata(candidate).is_ok_and(|m| os::runnable(&m)))
}

pub(crate) use os::check_binary;
#[cfg(all(test, unix))]
pub(crate) use os::{check_ancestor, check_owner_and_mode};

/// Runs `<path> --no-config --version` with an empty environment (on
/// Windows, `SystemRoot` alone, without which a program may not start)
/// and reads the version from what it prints.
fn read_version(path: &Path) -> Result<Version, FindError> {
    let mut child = Command::new(path)
        .args(["--no-config", "--version"])
        .env_clear()
        .envs(os::version_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FindError::NoVersion)?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(FindError::NoVersion);
    };
    let (tx, rx) = mpsc::sync_channel(1);
    // The reader may outlive this call if a grandchild keeps the pipe
    // open; it ends when the pipe does and holds nothing else.
    thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.take(MAX_VERSION_OUTPUT).read_to_end(&mut out);
        let _ = tx.send(read.map(|_| out));
    });

    let deadline = Instant::now() + VERSION_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => break None,
        }
    };
    let Some(status) = status else {
        // Only our own child, by the handle that still owns its PID.
        let _ = child.kill();
        let _ = child.wait();
        return Err(FindError::NoVersion);
    };
    if !status.success() {
        return Err(FindError::NoVersion);
    }
    let left = deadline.saturating_duration_since(Instant::now());
    let out = rx
        .recv_timeout(left.max(Duration::from_millis(100)))
        .ok()
        .and_then(Result::ok)
        .ok_or(FindError::NoVersion)?;
    let text = String::from_utf8_lossy(&out);
    Version::parse(&text).ok_or(FindError::NoVersion)
}

#[cfg(unix)]
mod os {
    use std::ffi::OsString;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;

    use super::{Checked, FindError};

    /// A file `PATH` lookup takes: a regular file with an execute bit.
    pub(super) fn runnable(meta: &std::fs::Metadata) -> bool {
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }

    /// Nothing: the version probe's environment is empty.
    pub(super) fn version_env() -> Vec<(OsString, OsString)> {
        Vec::new()
    }

    /// The checks on a canonical path and its folder.
    pub(crate) fn check_binary(path: &Path) -> Result<(), FindError> {
        let me = rustix::process::getuid().as_raw();
        let meta = std::fs::metadata(path).map_err(|_| FindError::NotFound)?;
        if !meta.is_file() {
            return Err(FindError::NotAFile);
        }
        if meta.mode() & 0o111 == 0 {
            return Err(FindError::NotExecutable);
        }
        if meta.mode() & 0o6000 != 0 {
            return Err(FindError::SetId);
        }
        check_owner_and_mode(Checked::Binary, meta.uid(), meta.mode(), me)?;
        // A canonical absolute path to a file always has a parent.
        let folder = path.parent().ok_or(FindError::NotAFile)?;
        let meta = std::fs::metadata(folder).map_err(|_| FindError::NotFound)?;
        check_owner_and_mode(Checked::Folder, meta.uid(), meta.mode(), me)?;
        // The path is canonical, so these are real folders, not links.
        for ancestor in folder.ancestors().skip(1) {
            let meta = std::fs::metadata(ancestor).map_err(|_| FindError::NotFound)?;
            check_ancestor(meta.uid(), meta.mode(), me)?;
        }
        Ok(())
    }

    /// Owned by root or `me`, and not writable by group or others. A
    /// sticky folder that everyone may write to (`/tmp`) fails too: anyone
    /// could have put the binary there.
    pub(crate) fn check_owner_and_mode(
        what: Checked,
        uid: u32,
        mode: u32,
        me: u32,
    ) -> Result<(), FindError> {
        if uid != 0 && uid != me {
            return Err(FindError::Owner(what));
        }
        if mode & 0o022 != 0 {
            return Err(FindError::Writable(what));
        }
        Ok(())
    }

    /// A folder above the binary's: owned by root or `me`, and not
    /// writable by group or others unless it is sticky (`/tmp`, a package
    /// store), where no one else may rename what is ours. Otherwise anyone
    /// who may write to it could move the binary's folder away and put
    /// another in its place between the check and the start.
    pub(crate) fn check_ancestor(uid: u32, mode: u32, me: u32) -> Result<(), FindError> {
        if uid != 0 && uid != me {
            return Err(FindError::Owner(Checked::Ancestor));
        }
        if mode & 0o022 != 0 && mode & 0o1000 == 0 {
            return Err(FindError::Writable(Checked::Ancestor));
        }
        Ok(())
    }
}

#[cfg(windows)]
mod os {
    use std::ffi::OsString;
    use std::os::windows::fs::MetadataExt;
    use std::path::Path;

    use winsys::acl::{Untrusted, rights};

    use super::{Checked, FindError};

    /// `FILE_ATTRIBUTE_REPARSE_POINT`: a link, junction or the like.
    const REPARSE_POINT: u32 = 0x400;

    /// A file `PATH` lookup takes: a regular file (Windows has no
    /// execute bit; the name is `mpv.exe`).
    pub(super) fn runnable(meta: &std::fs::Metadata) -> bool {
        meta.is_file()
    }

    /// `SystemRoot`, without which a Windows program may fail to start.
    pub(super) fn version_env() -> Vec<(OsString, OsString)> {
        std::env::var_os("SystemRoot")
            .map(|root| (OsString::from("SystemRoot"), root))
            .into_iter()
            .collect()
    }

    /// The checks on a canonical path, its folder and the folders above.
    pub(crate) fn check_binary(path: &Path) -> Result<(), FindError> {
        let meta = std::fs::symlink_metadata(path).map_err(|_| FindError::NotFound)?;
        if meta.file_attributes() & REPARSE_POINT != 0 || !meta.is_file() {
            return Err(FindError::NotAFile);
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(FindError::NotExecutable);
        }
        let me = winsys::current_user_sid().map_err(|_| FindError::Unreadable(Checked::Binary))?;
        judge(Checked::Binary, path, &me, rights::FILE_CHANGE)?;
        // A canonical absolute path to a file always has a parent.
        let folder = path.parent().ok_or(FindError::NotAFile)?;
        judge(Checked::Folder, folder, &me, rights::FOLDER_CHANGE)?;
        for ancestor in folder.ancestors().skip(1) {
            judge(Checked::Ancestor, ancestor, &me, ancestor_mask(ancestor))?;
        }
        Ok(())
    }

    /// What may not be allowed on a folder above the binary's. A drive
    /// root cannot be deleted or renamed, so delete rights on it do not
    /// matter (a freshly formatted drive gives every signed-in user
    /// Modify on its root, which includes them).
    pub(crate) fn ancestor_mask(ancestor: &Path) -> u32 {
        if ancestor.parent().is_none() {
            rights::ANCESTOR_CHANGE & !rights::DELETE
        } else {
            rights::ANCESTOR_CHANGE
        }
    }

    fn judge(what: Checked, path: &Path, me: &str, mask: u32) -> Result<(), FindError> {
        let security = winsys::file_security(path).map_err(|_| FindError::Unreadable(what))?;
        match security.untrusted(me, mask) {
            None => Ok(()),
            Some(Untrusted::Owner(_)) => Err(FindError::Owner(what)),
            Some(Untrusted::Writer(_) | Untrusted::NullDacl) => Err(FindError::Writable(what)),
        }
    }
}
