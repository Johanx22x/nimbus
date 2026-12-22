// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine root: one folder per torrent, and the saved state that
//! lets the next start resume.
//!
//! ```text
//! <root>/                 0700, ours, checked when it exists
//!   <info hash>/          one per torrent, created empty by us
//!   .state/               0700
//!     <info hash>.torrent the validated metainfo (Metainfo::to_torrent)
//!     <info hash>.state   selected files and the paused flag
//! ```
//!
//! The state is ours rather than the engine's: librqbit's own session
//! file re-adds every torrent it lists on start, with overwrite on, so a
//! folder the user removed would be downloaded again without a word (the
//! M2 plan's flow F7 wants it marked failed). Its fast-resume bitfields
//! need that same session store, so a restart checks the pieces on disk
//! again; for manga volumes that is a short read.
//!
//! Every path here is built from the root and an info hash in hex, never
//! from a torrent's names. A torrent folder is accepted only when it is a
//! real folder directly in the root: a symlink put in its place is
//! refused, not followed (spike S3, finding 15).

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use domain::download::InfoHash;

use crate::engine::{EngineError, FREE_SPACE_MARGIN};
use crate::metainfo::{Limits, Metainfo};

/// The hidden folder holding the saved state. Hex names never start with
/// a dot, so it cannot clash with a torrent's folder.
const STATE_DIR: &str = ".state";
/// The peer blocklist, there only while a session starts.
const BLOCKLIST: &str = "blocked-networks";
/// First line of a state file.
const STATE_HEADER: &str = "teno-engine-state 1";
/// Largest state file read back: the selection of 10,000 files fits.
const MAX_STATE_BYTES: u64 = 128 * 1024;

/// The saved part of one torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Saved {
    pub metainfo: Metainfo,
    pub selected: Vec<usize>,
    pub paused: bool,
}

/// What [`Root::load`] found for one torrent.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub info_hash: InfoHash,
    /// The state, or `None` when it could not be read back.
    pub saved: Option<Saved>,
    /// Whether the torrent's folder is there and ours.
    pub folder_ok: bool,
}

/// A checked engine root.
#[derive(Debug, Clone)]
pub(crate) struct Root {
    path: PathBuf,
}

impl Root {
    /// Opens the root, creating it (0700) when missing. An existing one
    /// must be a real folder, owned by us, closed to group and others.
    pub fn open(path: &Path) -> Result<Self, EngineError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| EngineError::Io("create the download folder", e.kind()))?;
        }
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(EngineError::Io("create the engine folder", e.kind())),
        }
        check_private_dir(path)?;
        let path = fs::canonicalize(path)
            .map_err(|e| EngineError::Io("resolve the engine folder", e.kind()))?;
        let root = Self { path };
        let state = root.state_dir();
        match DirBuilder::new().mode(0o700).create(&state) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(EngineError::Io("create the state folder", e.kind())),
        }
        check_private_dir(&state)?;
        Ok(root)
    }

    /// The root, canonical.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn state_dir(&self) -> PathBuf {
        self.path.join(STATE_DIR)
    }

    /// Where a torrent's folder is, whether or not it exists.
    pub fn folder(&self, hash: InfoHash) -> PathBuf {
        self.path.join(hash.to_string())
    }

    /// Creates a torrent's folder, empty. Something already there is
    /// refused, even an empty folder: a leftover must be removed first.
    pub fn create_folder(&self, hash: InfoHash) -> Result<PathBuf, EngineError> {
        let folder = self.folder(hash);
        match DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(EngineError::FolderExists);
            }
            Err(e) => return Err(EngineError::Io("create the download's folder", e.kind())),
        }
        self.verify_folder(hash)?;
        Ok(folder)
    }

    /// Checks that a torrent's folder is a real folder directly in the
    /// root, so the engine writes nowhere else.
    pub fn verify_folder(&self, hash: InfoHash) -> Result<PathBuf, EngineError> {
        let folder = self.folder(hash);
        let meta = fs::symlink_metadata(&folder)
            .map_err(|e| EngineError::Io("open the download's folder", e.kind()))?;
        if !meta.file_type().is_dir() {
            return Err(EngineError::UnsafeRoot(
                "a download's folder is not a folder",
            ));
        }
        if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(EngineError::UnsafeRoot(
                "a download's folder is not ours or open to others",
            ));
        }
        let canonical = fs::canonicalize(&folder)
            .map_err(|e| EngineError::Io("resolve the download's folder", e.kind()))?;
        if canonical != folder || canonical.parent() != Some(self.path.as_path()) {
            return Err(EngineError::UnsafeRoot(
                "a download's folder is outside the root",
            ));
        }
        Ok(folder)
    }

    /// Deletes a torrent's folder. A symlink in its place is removed
    /// itself, never followed. Returns whether there was anything.
    pub fn remove_folder(&self, hash: InfoHash) -> Result<bool, EngineError> {
        let folder = self.folder(hash);
        let meta = match fs::symlink_metadata(&folder) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(EngineError::Io("open the download's folder", e.kind())),
        };
        // `remove_dir_all` does not follow symlinks inside the folder.
        let result = if meta.file_type().is_dir() {
            fs::remove_dir_all(&folder)
        } else {
            fs::remove_file(&folder)
        };
        result.map_err(|e| EngineError::Io("delete the download's folder", e.kind()))?;
        Ok(true)
    }

    /// Bytes free for us on the root's file system.
    pub fn free_bytes(&self) -> Result<u64, EngineError> {
        let stat = rustix::fs::statvfs(&self.path)
            .map_err(|e| EngineError::Io("read the free space", io::Error::from(e).kind()))?;
        Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
    }

    /// Refuses to go on unless `needed` bytes plus
    /// [`FREE_SPACE_MARGIN`] are free.
    pub fn check_space(&self, needed: u64) -> Result<(), EngineError> {
        let available = self.free_bytes()?;
        if needed.saturating_add(FREE_SPACE_MARGIN) > available {
            return Err(EngineError::NoSpace { needed, available });
        }
        Ok(())
    }

    /// Writes the peer blocklist librqbit reads at start, returning its
    /// path. Its name has no `.state` suffix, so [`Root::load`] skips it.
    pub fn write_blocklist(&self, text: &str) -> Result<PathBuf, EngineError> {
        let dir = self.state_dir();
        let path = dir.join(BLOCKLIST);
        write_atomic(&dir, &path, text.as_bytes())?;
        Ok(path)
    }

    /// Deletes the blocklist once the session has read it.
    pub fn remove_blocklist(&self) {
        let _ = fs::remove_file(self.state_dir().join(BLOCKLIST));
    }

    /// Saves a torrent's state: the metainfo once, the state file each
    /// time. Each file is written whole to a temporary name, synced, and
    /// renamed over the old one.
    pub fn save(&self, saved: &Saved) -> Result<(), EngineError> {
        let hash = saved.metainfo.info_hashes.primary();
        let dir = self.state_dir();
        let torrent = dir.join(format!("{hash}.torrent"));
        if !torrent.exists() {
            write_atomic(&dir, &torrent, &saved.metainfo.to_torrent())?;
        }
        let mut text = String::new();
        text.push_str(STATE_HEADER);
        text.push('\n');
        text.push_str("selected");
        for i in &saved.selected {
            text.push(' ');
            text.push_str(&i.to_string());
        }
        text.push('\n');
        text.push_str(if saved.paused {
            "paused 1\n"
        } else {
            "paused 0\n"
        });
        write_atomic(&dir, &dir.join(format!("{hash}.state")), text.as_bytes())
    }

    /// Forgets a torrent's state. Missing files are fine.
    pub fn forget(&self, hash: InfoHash) -> Result<bool, EngineError> {
        let dir = self.state_dir();
        let mut any = false;
        // The state file first: without it, a leftover .torrent is ignored.
        for name in [format!("{hash}.state"), format!("{hash}.torrent")] {
            match fs::remove_file(dir.join(name)) {
                Ok(()) => any = true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(EngineError::Io("delete the download's state", e.kind())),
            }
        }
        Ok(any)
    }

    /// Every saved torrent, in hash order. A state file that cannot be
    /// read back is reported with `saved: None`, not skipped, so the user
    /// sees it.
    pub fn load(&self) -> Result<Vec<Loaded>, EngineError> {
        let entries = fs::read_dir(self.state_dir())
            .map_err(|e| EngineError::Io("read the state folder", e.kind()))?;
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| EngineError::Io("read the state folder", e.kind()))?;
            let name = entry.file_name();
            let Some(hex) = name.to_str().and_then(|n| n.strip_suffix(".state")) else {
                continue;
            };
            // Only names we write: lowercase hex of a v1 or v2 hash.
            let Ok(info_hash) = hex.parse::<InfoHash>() else {
                continue;
            };
            if info_hash.to_string() != hex {
                continue;
            }
            let saved = self.read_saved(info_hash);
            let folder_ok = self.verify_folder(info_hash).is_ok();
            out.push(Loaded {
                info_hash,
                saved,
                folder_ok,
            });
        }
        out.sort_by_key(|l| l.info_hash);
        Ok(out)
    }

    fn read_saved(&self, hash: InfoHash) -> Option<Saved> {
        let dir = self.state_dir();
        let text = read_capped(&dir.join(format!("{hash}.state")), MAX_STATE_BYTES)?;
        let text = String::from_utf8(text).ok()?;
        let bytes = read_capped(
            &dir.join(format!("{hash}.torrent")),
            u64::try_from(Limits::DEFAULT.max_bytes).ok()? + 64 * 1024,
        )?;
        // Read back as untrusted as the first time.
        let metainfo = Metainfo::from_torrent_with(
            &bytes,
            &Limits {
                max_bytes: Limits::DEFAULT.max_bytes + 64 * 1024,
                ..Limits::DEFAULT
            },
        )
        .ok()?;
        if metainfo.info_hashes.primary() != hash {
            return None;
        }
        let mut lines = text.lines();
        if lines.next()? != STATE_HEADER {
            return None;
        }
        let selected: Vec<usize> = lines
            .next()?
            .strip_prefix("selected")?
            .split_ascii_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let paused = match lines.next()? {
            "paused 0" => false,
            "paused 1" => true,
            _ => return None,
        };
        if lines.next().is_some() {
            return None;
        }
        let checked = crate::engine::check_selection(&metainfo, &selected).ok()?;
        if checked != selected {
            return None;
        }
        Some(Saved {
            metainfo,
            selected,
            paused,
        })
    }
}

/// The folder must be a real folder, ours, with no access for group or
/// others.
fn check_private_dir(path: &Path) -> Result<(), EngineError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| EngineError::Io("open the engine folder", e.kind()))?;
    if !meta.file_type().is_dir() {
        return Err(EngineError::UnsafeRoot("not a folder, or a symbolic link"));
    }
    if meta.uid() != rustix::process::getuid().as_raw() {
        return Err(EngineError::UnsafeRoot("owned by another user"));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(EngineError::UnsafeRoot("open to other users"));
    }
    Ok(())
}

fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut out = Vec::new();
    file.take(cap + 1).read_to_end(&mut out).ok()?;
    if out.len() as u64 > cap {
        return None;
    }
    Some(out)
}

fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    let io = |e: io::Error| EngineError::Io("save the download's state", e.kind());
    let mut temp_name = target.as_os_str().to_owned();
    temp_name.push(".tmp");
    let temp = PathBuf::from(temp_name);
    let _ = fs::remove_file(&temp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    fs::rename(&temp, target).map_err(io)?;
    File::open(dir).and_then(|d| d.sync_all()).map_err(io)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn an_open_root_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().join("engine");
        fs::create_dir(&root).expect("mkdir");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(
            Root::open(&root).map(|_| ()),
            Err(EngineError::UnsafeRoot("open to other users"))
        );
    }

    #[test]
    fn a_symlinked_root_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let real = temp.path().join("real");
        DirBuilder::new().mode(0o700).create(&real).expect("mkdir");
        let link = temp.path().join("engine");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert_eq!(
            Root::open(&link).map(|_| ()),
            Err(EngineError::UnsafeRoot("not a folder, or a symbolic link"))
        );
    }

    #[test]
    fn a_new_root_is_private() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = Root::open(&temp.path().join("downloads/.engine")).expect("root");
        let mode = fs::metadata(root.path()).expect("stat").mode();
        assert_eq!(mode & 0o777, 0o700);
        let state = fs::metadata(root.path().join(STATE_DIR))
            .expect("stat")
            .mode();
        assert_eq!(state & 0o777, 0o700);
        // Opening it again accepts it.
        Root::open(root.path()).expect("reopen");
    }
}
