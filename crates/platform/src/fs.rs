// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Modes, owners and folder syncs.
//!
//! # Windows
//!
//! Windows has no mode bits: access is an ACL, and a new file or folder
//! inherits the ACL of the folder it is made in. Everything Nimbus keeps
//! lives under `%APPDATA%` or `%LOCALAPPDATA%`, whose default ACL grants
//! only the user, `SYSTEM` and the Administrators. So a file made there
//! is as private as a `0600` file under a `0700` folder on Unix, as long
//! as nobody loosened that ACL. Checking or tightening the ACL itself
//! needs the Win32 security API, which is left for later.

use std::fs::Metadata;
use std::io;
use std::path::Path;

#[cfg(unix)]
pub use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

/// The mode of a file made through [`std::fs::OpenOptions`].
///
/// On Unix this is std's own `OpenOptionsExt`. On Windows its
/// [`mode`](OpenOptionsExt::mode) does nothing: the file takes the ACL
/// of its folder (see the module notes).
#[cfg(not(unix))]
pub trait OpenOptionsExt {
    /// The mode a new file is made with. Does nothing on Windows.
    fn mode(&mut self, mode: u32) -> &mut Self;
}

#[cfg(not(unix))]
impl OpenOptionsExt for std::fs::OpenOptions {
    fn mode(&mut self, _mode: u32) -> &mut Self {
        self
    }
}

/// The mode of a folder made through [`std::fs::DirBuilder`].
///
/// On Unix this is std's own `DirBuilderExt`. On Windows its
/// [`mode`](DirBuilderExt::mode) does nothing: the folder takes the
/// ACL of its parent (see the module notes).
#[cfg(not(unix))]
pub trait DirBuilderExt {
    /// The mode a new folder is made with. Does nothing on Windows.
    fn mode(&mut self, mode: u32) -> &mut Self;
}

#[cfg(not(unix))]
impl DirBuilderExt for std::fs::DirBuilder {
    fn mode(&mut self, _mode: u32) -> &mut Self {
        self
    }
}

/// Sets the mode of `path` (`chmod`). Does nothing on Windows.
///
/// # Errors
/// As [`std::fs::set_permissions`] on Unix; never on Windows.
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// The mode of the file `meta` describes, as `st_mode` holds it, type
/// bits included. `None` on Windows, which has no modes: callers skip
/// the check there.
#[must_use]
pub fn mode(meta: &Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        Some(meta.permissions().mode())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Whether the file `meta` describes belongs to the user this process
/// runs as (its uid is this process's real uid).
///
/// Always `true` on Windows, for now: the owner there is a SID in the
/// file's security descriptor, which only the Win32 security API reads.
/// Until that check exists, a folder another user made under this
/// user's profile is not caught.
#[must_use]
pub fn owned_by_me(meta: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        meta.uid() == rustix::process::getuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// Flushes the folder `dir` to disk, so that a rename into it survives
/// a crash (`fsync` on the folder).
///
/// Does nothing on Windows. `File::open` cannot open a folder there
/// (only `CreateFileW` with `FILE_FLAG_BACKUP_SEMANTICS` can, and
/// `FlushFileBuffers` is not documented for folder handles). What the
/// sync buys on Unix, Windows gives in part: `std::fs::rename` is
/// `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` (and no
/// `MOVEFILE_WRITE_THROUGH`), which on NTFS, within one volume, is a
/// single metadata change in the file system's journal. After a crash
/// the name points at the old file or the new one, never at a mix;
/// but the rename itself may not have reached the disk yet, so the
/// old contents can come back. That is what Unix gives without this
/// sync, and the file's own data was flushed before the rename.
///
/// # Errors
/// As `File::open` and `File::sync_all` on Unix; never on Windows.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, DirBuilder, OpenOptions};

    use super::{DirBuilderExt as _, OpenOptionsExt as _, mode, owned_by_me, set_mode, sync_dir};

    #[test]
    fn modes_are_set_and_read_back() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        assert_eq!(mode(&fs::metadata(&dir).unwrap()).unwrap() & 0o777, 0o700);
        let file = dir.join("file");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .unwrap();
        assert_eq!(mode(&fs::metadata(&file).unwrap()).unwrap() & 0o777, 0o600);
        set_mode(&file, 0o640).unwrap();
        assert_eq!(mode(&fs::metadata(&file).unwrap()).unwrap() & 0o777, 0o640);
    }

    #[test]
    fn a_missing_path_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let gone = temp.path().join("gone");
        assert!(set_mode(&gone, 0o600).is_err());
        assert!(sync_dir(&gone).is_err());
        sync_dir(temp.path()).unwrap();
    }

    #[test]
    fn our_files_are_ours_and_root_s_are_not() {
        let temp = tempfile::tempdir().unwrap();
        assert!(owned_by_me(&fs::metadata(temp.path()).unwrap()));
        // `/` belongs to root; the tests never run as root.
        assert!(!owned_by_me(&fs::metadata("/").unwrap()));
    }
}
