// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Modes, owners, folder syncs, no-follow opens, free space and renames
//! that never replace.
//!
//! # Windows
//!
//! Windows has no mode bits: access is an ACL, and a new file or folder
//! inherits the ACL of the folder it is made in. Everything Nimbus keeps
//! lives under `%APPDATA%` or `%LOCALAPPDATA%`, whose default ACL grants
//! only the user, `SYSTEM` and the Administrators. So a file made there
//! is as private as a `0600` file under a `0700` folder on Unix, as long
//! as nobody loosened that ACL. Where it matters (the download engine's
//! folders), [`create_private_dir`] makes a folder with an ACL of its
//! own and [`access`] reads the owner and the ACL back, through the
//! `winsys` crate (ADR 0041). The mode extensions below do nothing.

use std::fs::{File, Metadata};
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

/// Who a file or folder is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    /// It belongs to the user this process runs as.
    ///
    /// Unix: its uid is this process's real uid. Windows: its owner SID
    /// is this process's user, or the default owner of what this process
    /// makes (the Administrators group, when it runs elevated).
    pub owned_by_me: bool,
    /// Others may use it.
    ///
    /// Unix: any group or other bit is set (`mode & 0o077`). Windows:
    /// its ACL grants anything at all to anyone but this user, `SYSTEM`,
    /// the Administrators group and the owner, counting the entries a
    /// folder only passes on to what is made in it, or it has no ACL
    /// (which grants everyone everything). Deny entries are not counted.
    pub open_to_others: bool,
}

/// The [`Access`] of the file or folder at `path`, which `meta`
/// describes (from [`std::fs::symlink_metadata`]). A link is never
/// followed.
///
/// On Unix this is read from `meta` alone. On Windows `path` is opened
/// (without following a link) and its security descriptor read.
///
/// # Errors
/// Never on Unix; on Windows, as the open or the read.
pub fn access(path: &Path, meta: &Metadata) -> io::Result<Access> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let _ = path;
        Ok(Access {
            owned_by_me: meta.uid() == rustix::process::getuid().as_raw(),
            open_to_others: meta.mode() & 0o077 != 0,
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let _ = meta;
        let file = std::fs::OpenOptions::new()
            .access_mode(win::READ_CONTROL | win::FILE_READ_ATTRIBUTES)
            .custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let access = winsys::fs::access(&file)?;
        Ok(Access {
            owned_by_me: access.owned_by_me,
            open_to_others: access.open_to_others,
        })
    }
}

/// Makes the folder `path`, closed to everyone but this user: mode
/// `0700` on Unix; on Windows an ACL of its own, not inherited, that
/// grants this user, `SYSTEM` and the Administrators group only, passed
/// on to what is made inside (`winsys::fs::create_private_dir`).
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] when something has the name, or
/// what making it failed with.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(windows)]
    {
        winsys::fs::create_private_dir(path)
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

/// Bytes free for this user on the file system of the folder `dir`:
/// `statvfs`'s `f_bavail` times `f_frsize` on Unix,
/// `GetDiskFreeSpaceExW`'s bytes free to the caller on Windows (quotas
/// included on both).
///
/// # Errors
/// What reading it failed with.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let stat = rustix::fs::statvfs(dir)?;
        Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
    }
    #[cfg(windows)]
    {
        winsys::fs::free_bytes(dir)
    }
}

/// Opens the file at `path` for reading, refusing a link in its place
/// (see [`is_link_refused`]). Links in the folders above are followed,
/// as `O_NOFOLLOW` does.
///
/// Unix: `O_NOFOLLOW`. Windows: opened as the reparse point itself
/// (`FILE_FLAG_OPEN_REPARSE_POINT`), and refused when that is a link (a
/// symbolic link or a junction, as std's `is_symlink` tells them). A
/// reparse point that is not a link (a cloud placeholder, a
/// deduplicated file) is opened again through its filter, and refused
/// unless that is still the same file. A folder cannot be opened this
/// way on Windows.
///
/// # Errors
/// What opening failed with.
pub fn open_no_follow(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(File::from(fd))
    }
    #[cfg(windows)]
    {
        win::open_read_no_follow(path, false)
    }
}

/// Whether `error` is the refusal of a link where a file was asked for,
/// by [`open_no_follow`] or [`crate::at`]: `ELOOP` on Unix, our own
/// error on Windows.
#[must_use]
pub fn is_link_refused(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
    }
    #[cfg(windows)]
    {
        error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<win::LinkRefused>)
    }
}

/// Renames `from` to `to`, never replacing anything at `to`, not even
/// an empty folder (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`).
/// Across volumes it fails with [`io::ErrorKind::CrossesDevices`].
///
/// Windows only: on Unix, callers use `renameat2` with
/// `RENAME_NOREPLACE` and their own fallback.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`], [`io::ErrorKind::CrossesDevices`],
/// or what the rename failed with.
#[cfg(windows)]
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    winsys::fs::move_noreplace(from, to)
}

#[cfg(windows)]
pub use winsys::fs::Identity;

/// What the open file `file` is: its volume, index, size and times.
/// Windows only: on Unix, `MetadataExt` has all of it.
///
/// # Errors
/// What reading it failed with.
#[cfg(windows)]
pub fn identity(file: &File) -> io::Result<Identity> {
    winsys::fs::identity(file)
}

/// Opens the folder at `path`, following a link there only when
/// `follow` is set, and holds it: while the handle lives, the folder
/// cannot be renamed or deleted (it is opened without
/// `FILE_SHARE_DELETE`), so its path keeps naming it. Refused with a
/// link error ([`is_link_refused`]) when `follow` is off and the path
/// is a link, and with [`io::ErrorKind::NotADirectory`] when it is not
/// a folder. Windows only.
///
/// # Errors
/// What opening failed with, or the two refusals above.
#[cfg(windows)]
pub fn open_dir(path: &Path, follow: bool) -> io::Result<File> {
    win::open_dir(path, follow)
}

/// The Win32 constants and the opens built on them.
/// Which file a path named when it was listed, or an open file is:
/// device and inode on Unix, volume serial and file index on Windows.
/// Two equal ids are one file, so a file swapped in under the same name
/// between a listing and an open is told apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    volume: u64,
    index: u64,
}

impl FileId {
    /// The id of what `path` named when `meta`, its metadata read
    /// without following a link, was read. On Unix it is in `meta`; on
    /// Windows it is not, so the path is opened again (for its
    /// attributes only, not following a link), which a swap in between
    /// would escape: call it right after the listing.
    ///
    /// # Errors
    /// On Windows, what opening `path` failed with.
    pub fn listed(path: &Path, meta: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let _ = path;
            Ok(Self {
                volume: meta.dev(),
                index: meta.ino(),
            })
        }
        #[cfg(windows)]
        {
            let _ = meta;
            let file = win::open_attributes(path)?;
            Self::of_handle(&file)
        }
    }

    /// The id of the open `file`, whose metadata is `meta`.
    ///
    /// # Errors
    /// On Windows, what reading the file's information failed with.
    pub fn opened(file: &File, meta: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let _ = file;
            Ok(Self {
                volume: meta.dev(),
                index: meta.ino(),
            })
        }
        #[cfg(windows)]
        {
            let _ = meta;
            Self::of_handle(file)
        }
    }

    #[cfg(windows)]
    fn of_handle(file: &File) -> io::Result<Self> {
        let id = winsys::fs::identity(file)?;
        Ok(Self {
            volume: id.volume,
            index: id.index,
        })
    }
}

#[cfg(windows)]
pub(crate) mod win {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::path::Path;

    pub(crate) const READ_CONTROL: u32 = 0x0002_0000;
    pub(crate) const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    pub(crate) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    pub(crate) const FILE_SHARE_READ: u32 = 0x1;
    pub(crate) const FILE_SHARE_WRITE: u32 = 0x2;

    /// A link was found where a file or a folder was asked for.
    #[derive(Debug)]
    pub(crate) struct LinkRefused;

    impl std::fmt::Display for LinkRefused {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a link where a file or folder was expected")
        }
    }

    impl std::error::Error for LinkRefused {}

    pub(crate) fn link_refused() -> io::Error {
        io::Error::other(LinkRefused)
    }

    /// Whether two open files are one file: same volume, same index.
    pub(crate) fn same(a: &File, b: &File) -> io::Result<bool> {
        let (a, b) = (winsys::fs::identity(a)?, winsys::fs::identity(b)?);
        Ok((a.volume, a.index) == (b.volume, b.index))
    }

    /// [`super::open_no_follow`]; with `folders`, a folder opens too
    /// (`FILE_FLAG_BACKUP_SEMANTICS`), for callers that check what they
    /// got.
    pub(crate) fn open_read_no_follow(path: &Path, folders: bool) -> io::Result<File> {
        let backup = if folders {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | backup)
            .open(path)?;
        let meta = file.metadata()?;
        if meta.file_type().is_symlink() {
            return Err(link_refused());
        }
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return Ok(file);
        }
        // Not a link, but a reparse point whose filter makes its data:
        // opened through it, and kept only if it is the same file.
        let through = OpenOptions::new()
            .read(true)
            .custom_flags(backup)
            .open(path)?;
        if !same(&file, &through)? {
            return Err(link_refused());
        }
        Ok(through)
    }

    /// `path` opened for its attributes only, a link or a folder
    /// included and not followed, sharing everything, for
    /// [`super::FileId::listed`].
    pub(crate) fn open_attributes(path: &Path) -> io::Result<File> {
        const FILE_SHARE_DELETE: u32 = 0x4;
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    /// [`super::open_dir`].
    pub(crate) fn open_dir(path: &Path, follow: bool) -> io::Result<File> {
        let no_follow = if follow {
            0
        } else {
            FILE_FLAG_OPEN_REPARSE_POINT
        };
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | no_follow)
            .open(path)?;
        let meta = dir.metadata()?;
        if meta.file_type().is_symlink() {
            return Err(link_refused());
        }
        if !meta.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(dir)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, DirBuilder, OpenOptions};

    use super::{
        DirBuilderExt as _, OpenOptionsExt as _, access, create_private_dir, free_bytes,
        is_link_refused, mode, open_no_follow, set_mode, sync_dir,
    };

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
        let private = temp.path().join("private");
        create_private_dir(&private).unwrap();
        let ours = access(&private, &fs::symlink_metadata(&private).unwrap()).unwrap();
        assert!(ours.owned_by_me && !ours.open_to_others, "{ours:?}");
        set_mode(&private, 0o750).unwrap();
        let open = access(&private, &fs::symlink_metadata(&private).unwrap()).unwrap();
        assert!(open.owned_by_me && open.open_to_others, "{open:?}");
        // `/` belongs to root and others may read it; the tests never run
        // as root.
        let root = access("/".as_ref(), &fs::symlink_metadata("/").unwrap()).unwrap();
        assert!(!root.owned_by_me && root.open_to_others, "{root:?}");
    }

    #[test]
    fn a_private_folder_is_closed_and_never_replaces() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&fs::metadata(&dir).unwrap()).unwrap() & 0o777, 0o700);
        assert_eq!(
            create_private_dir(&dir).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn a_link_is_refused_where_a_file_is_opened() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        fs::write(&file, b"x").unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        open_no_follow(&file).unwrap();
        assert!(is_link_refused(&open_no_follow(&link).unwrap_err()));
        assert!(!is_link_refused(
            &open_no_follow(&temp.path().join("missing")).unwrap_err()
        ));
    }

    #[test]
    fn free_space_is_read() {
        let temp = tempfile::tempdir().unwrap();
        assert!(free_bytes(temp.path()).unwrap() > 0);
        assert!(free_bytes(&temp.path().join("missing")).is_err());
    }
}

// What Windows does differently: links, holds, owners and access lists.
// Making symbolic links there needs an administrator or Developer Mode,
// which the CI runner has.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::fs;
    use std::io;
    use std::os::windows::fs::{symlink_dir, symlink_file};

    use super::{
        access, create_private_dir, free_bytes, is_link_refused, open_dir, open_no_follow,
        rename_noreplace,
    };

    #[test]
    fn a_link_is_refused_where_a_file_is_opened() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        fs::write(&file, b"x").unwrap();
        let link = temp.path().join("link");
        symlink_file(&file, &link).unwrap();
        open_no_follow(&file).unwrap();
        assert!(is_link_refused(&open_no_follow(&link).unwrap_err()));
        assert!(!is_link_refused(
            &open_no_follow(&temp.path().join("missing")).unwrap_err()
        ));
    }

    #[test]
    fn a_held_folder_cannot_be_renamed_and_a_link_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let link = temp.path().join("link");
        symlink_dir(&dir, &link).unwrap();
        assert!(is_link_refused(&open_dir(&link, false).unwrap_err()));
        open_dir(&link, true).unwrap();
        let file = temp.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert_eq!(
            open_dir(&file, false).unwrap_err().kind(),
            io::ErrorKind::NotADirectory
        );
        let held = open_dir(&dir, false).unwrap();
        let moved = temp.path().join("moved");
        assert!(fs::rename(&dir, &moved).is_err());
        drop(held);
        fs::rename(&dir, &moved).unwrap();
    }

    #[test]
    fn a_private_folder_is_closed_and_the_system_folder_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let private = temp.path().join("private");
        create_private_dir(&private).unwrap();
        let ours = access(&private, &fs::symlink_metadata(&private).unwrap()).unwrap();
        assert!(ours.owned_by_me && !ours.open_to_others, "{ours:?}");
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let theirs = access(&system, &fs::symlink_metadata(&system).unwrap()).unwrap();
        assert!(!theirs.owned_by_me && theirs.open_to_others, "{theirs:?}");
    }

    #[test]
    fn a_rename_never_replaces_and_space_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let (from, taken) = (temp.path().join("from"), temp.path().join("taken"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&taken).unwrap();
        assert_eq!(
            rename_noreplace(&from, &taken).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        rename_noreplace(&from, &temp.path().join("free")).unwrap();
        assert!(free_bytes(temp.path()).unwrap() > 0);
    }
}

#[cfg(test)]
mod file_id_tests {
    use std::fs;

    use super::FileId;

    #[test]
    fn a_file_swapped_in_under_the_listed_name_has_another_id() {
        let temp = tempfile::tempdir().unwrap();
        let (a, b) = (temp.path().join("a"), temp.path().join("b"));
        fs::write(&a, b"aaaa").unwrap();
        fs::write(&b, b"bbbb").unwrap();
        let listed = FileId::listed(&a, &fs::symlink_metadata(&a).unwrap()).unwrap();
        let same = fs::File::open(&a).unwrap();
        let meta = same.metadata().unwrap();
        assert_eq!(FileId::opened(&same, &meta).unwrap(), listed);
        drop(same);
        // Same name, same length: only the id tells them apart.
        fs::rename(&b, &a).unwrap();
        let swapped = fs::File::open(&a).unwrap();
        let meta = swapped.metadata().unwrap();
        assert_ne!(FileId::opened(&swapped, &meta).unwrap(), listed);
    }
}
