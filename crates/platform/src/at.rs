// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Files and folders by name inside a folder held open, never following
//! a link at the name: what library placement makes and deletes with.
//!
//! The same calls on both systems, with the same errors ([`Errno`]):
//!
//! | Call | Unix | Windows |
//! |---|---|---|
//! | [`open_dir`] | `open(O_DIRECTORY)`, a link at the path followed | canonical path, opened and held, a link at the path followed |
//! | [`open_dir_at`] | `openat(O_DIRECTORY \| O_NOFOLLOW)` | held, refused if a link (`LOOP`) or not a folder (`NOTDIR`) |
//! | [`mkdir_at`] | `mkdirat`, mode `0755` | `CreateDirectoryW`, the parent's ACL |
//! | [`create_at`] | `openat(O_CREAT \| O_EXCL \| O_NOFOLLOW)`, mode `0644` | `CREATE_NEW` on the reparse point itself |
//! | [`open_file_at`] | `openat(O_NOFOLLOW \| O_NONBLOCK \| O_NOCTTY)` | the reparse point itself; a link refused (`LOOP`) |
//! | [`same_at`] | `fstatat` against `fstat`: device and inode | volume and file index |
//! | [`rename_noreplace_at`] | `renameat2(RENAME_NOREPLACE)` | `MoveFileExW` without replace |
//! | [`link_at`] | `linkat` | `CreateHardLinkW` |
//! | [`unlink_at`], [`rmdir_at`] | `unlinkat` | `DeleteFileW`, `RemoveDirectoryW` (a link refused) |
//! | [`sync`] | `fsync` on the folder | nothing (see [`crate::fs::sync_dir`]) |
//! | [`clone_into`] | `FICLONE` | never (no block clone: the bytes are copied) |
//!
//! # What Windows gives, and what it does not
//!
//! Win32 has no calls relative to a folder handle, so a [`Dir`] there
//! is a path and the handles of every folder from the one
//! [`open_dir`] opened down to it, each opened without
//! `FILE_SHARE_DELETE`. While a `Dir` lives, none of those folders can
//! be renamed, deleted or replaced by a link, so the path keeps naming
//! the folders that were opened and checked: what `openat` gives on
//! Unix. Weaker than Unix:
//!
//! - The folder [`open_dir`] opens is resolved to its canonical path
//!   once, and that folder is held, but not the folders above it.
//! - Only the last name is opened without following a link, by path;
//!   between [`same_at`] and [`unlink_at`] another file can take the
//!   name, as between `fstatat` and `unlinkat` on Unix.
//! - New files and folders take the parent's ACL; there are no modes.
//! - No block clone (`ReFS` has one, `FSCTL_DUPLICATE_EXTENTS_TO_FILE`;
//!   not done): placing a file always copies its bytes.
//! - Holding a folder keeps others from renaming or deleting it for as
//!   long as it is held.

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
pub use rustix::io::Errno;
/// A name inside a [`Dir`]: `&str`, `&OsStr`, `&Path` and their owned
/// forms.
#[cfg(unix)]
pub use rustix::path::Arg as Name;
/// A folder held open, for the calls of this module.
#[cfg(unix)]
pub type Dir = std::os::fd::OwnedFd;

#[cfg(windows)]
pub use self::windows::{Dir, Errno, Name};

#[cfg(unix)]
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};

/// Opens the folder `path`, following a link there.
///
/// # Errors
/// What opening it failed with.
pub fn open_dir(path: &Path) -> io::Result<Dir> {
    #[cfg(unix)]
    {
        Ok(rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
    }
    #[cfg(windows)]
    {
        Dir::open(path)
    }
}

/// Opens the folder `name` in `parent`, refusing a link there
/// ([`Errno::LOOP`]) and anything but a folder ([`Errno::NOTDIR`]).
///
/// # Errors
/// [`Errno::NOENT`], [`Errno::LOOP`], [`Errno::NOTDIR`] or another.
pub fn open_dir_at(parent: &Dir, name: impl Name) -> Result<Dir, Errno> {
    #[cfg(unix)]
    {
        rustix::fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    }
    #[cfg(windows)]
    {
        parent.open_at(name.as_ref())
    }
}

/// The folder at `rel` from `root`, each step opened by [`open_dir_at`].
/// `rel` holds only names ([`Errno::INVAL`] otherwise).
///
/// # Errors
/// As [`open_dir`] and [`open_dir_at`].
pub fn open_rel_dir(root: &Path, rel: &Path) -> Result<Dir, Errno> {
    let mut dir = open_dir(root).map_err(errno)?;
    for part in rel.components() {
        let std::path::Component::Normal(name) = part else {
            return Err(Errno::INVAL);
        };
        dir = open_dir_at(&dir, name)?;
    }
    Ok(dir)
}

/// Makes the folder `name` in `parent` (mode `0755` on Unix).
///
/// # Errors
/// [`Errno::EXIST`] when anything has the name, a dangling link too.
pub fn mkdir_at(parent: &Dir, name: impl Name) -> Result<(), Errno> {
    #[cfg(unix)]
    {
        rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(0o755))
    }
    #[cfg(windows)]
    {
        std::fs::create_dir(parent.join(name.as_ref())).map_err(Errno::from)
    }
}

/// Flushes `dir`, so that what was made or renamed in it lasts. Does
/// nothing on Windows (see [`crate::fs::sync_dir`]).
///
/// # Errors
/// What `fsync` failed with.
pub fn sync(dir: &Dir) -> Result<(), Errno> {
    #[cfg(unix)]
    {
        rustix::fs::fsync(dir)
    }
    #[cfg(windows)]
    {
        let _ = dir;
        Ok(())
    }
}

/// Deletes the file (or link) `name` in `dir`.
///
/// # Errors
/// [`Errno::NOENT`] or what deleting failed with.
pub fn unlink_at(dir: &Dir, name: impl Name) -> Result<(), Errno> {
    #[cfg(unix)]
    {
        rustix::fs::unlinkat(dir, name, AtFlags::empty())
    }
    #[cfg(windows)]
    {
        std::fs::remove_file(dir.join(name.as_ref())).map_err(Errno::from)
    }
}

/// Deletes the empty folder `name` in `dir`; a link there is refused
/// ([`Errno::NOTDIR`]), never followed.
///
/// # Errors
/// [`Errno::NOENT`], [`Errno::NOTDIR`] or what deleting failed with (a
/// folder that is not empty included).
pub fn rmdir_at(dir: &Dir, name: impl Name) -> Result<(), Errno> {
    #[cfg(unix)]
    {
        rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)
    }
    #[cfg(windows)]
    {
        let path = dir.join(name.as_ref());
        if std::fs::symlink_metadata(&path)
            .map_err(Errno::from)?
            .file_type()
            .is_symlink()
        {
            return Err(Errno::NOTDIR);
        }
        std::fs::remove_dir(path).map_err(Errno::from)
    }
}

/// Whether anything at all, a dangling link included, has `name` in
/// `dir`.
#[must_use]
pub fn exists_at(dir: &Dir, name: impl Name) -> bool {
    #[cfg(unix)]
    {
        !matches!(
            rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW),
            Err(Errno::NOENT)
        )
    }
    #[cfg(windows)]
    {
        !matches!(
            std::fs::symlink_metadata(dir.join(name.as_ref())),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        )
    }
}

/// Opens `name` in `dir` for reading, refusing a link there
/// ([`Errno::LOOP`]); without blocking on a FIFO or a device on Unix.
/// A folder opens too: callers check what they got.
///
/// # Errors
/// [`Errno::NOENT`], [`Errno::LOOP`] or what opening failed with.
pub fn open_file_at(dir: &Dir, name: impl Name) -> Result<File, Errno> {
    #[cfg(unix)]
    {
        rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
    }
    #[cfg(windows)]
    {
        crate::fs::win::open_read_no_follow(&dir.join(name.as_ref()), true).map_err(Errno::from)
    }
}

/// Creates the file `name` in `dir` for writing, new: anything there,
/// a dangling link included, fails it (mode `0644` on Unix).
///
/// # Errors
/// [`Errno::EXIST`] or what creating failed with.
pub fn create_at(dir: &Dir, name: impl Name) -> Result<File, Errno> {
    #[cfg(unix)]
    {
        rustix::fs::openat(
            dir,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )
        .map(File::from)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(crate::fs::win::FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir.join(name.as_ref()))
            .map_err(Errno::from)
    }
}

/// Whether `name` in `dir`, not followed if a link, is the open file
/// `file`.
///
/// # Errors
/// [`Errno::NOENT`] when nothing has the name, or what reading failed
/// with.
pub fn same_at(dir: &Dir, name: impl Name, file: &File) -> Result<bool, Errno> {
    #[cfg(unix)]
    {
        let now = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let then = rustix::fs::fstat(file)?;
        Ok((now.st_dev, now.st_ino) == (then.st_dev, then.st_ino))
    }
    #[cfg(windows)]
    {
        use crate::fs::win;
        use std::os::windows::fs::OpenOptionsExt as _;
        let now = std::fs::OpenOptions::new()
            .access_mode(win::FILE_READ_ATTRIBUTES)
            .custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir.join(name.as_ref()))
            .map_err(Errno::from)?;
        win::same(&now, file).map_err(Errno::from)
    }
}

/// Renames `from` to `to`, both in `dir`, never replacing anything at
/// `to`.
///
/// # Errors
/// [`Errno::EXIST`] when `to` is taken; on Unix, [`Errno::INVAL`],
/// [`Errno::NOSYS`] or [`Errno::NOTSUP`] from a file system without the
/// flag (never on Windows); or what renaming failed with.
pub fn rename_noreplace_at(dir: &Dir, from: impl Name, to: impl Name) -> Result<(), Errno> {
    #[cfg(unix)]
    {
        rustix::fs::renameat_with(dir, from, dir, to, RenameFlags::NOREPLACE)
    }
    #[cfg(windows)]
    {
        winsys::fs::move_noreplace(&dir.join(from.as_ref()), &dir.join(to.as_ref()))
            .map_err(Errno::from)
    }
}

/// Makes `to` in `dir` a hard link of `from` in `dir`, never over
/// anything.
///
/// # Errors
/// [`Errno::EXIST`] when `to` is taken, or what linking failed with.
pub fn link_at(dir: &Dir, from: impl Name, to: impl Name) -> Result<(), Errno> {
    #[cfg(unix)]
    {
        rustix::fs::linkat(dir, from, dir, to, AtFlags::empty())
    }
    #[cfg(windows)]
    {
        std::fs::hard_link(dir.join(from.as_ref()), dir.join(to.as_ref())).map_err(Errno::from)
    }
}

/// Makes `out` share the blocks of `from` (copy on write), where the
/// file system can; whether it did. Never on Windows.
#[must_use]
pub fn clone_into(out: &File, from: &File) -> bool {
    #[cfg(unix)]
    {
        rustix::fs::ioctl_ficlone(out, from).is_ok()
    }
    #[cfg(windows)]
    {
        let _ = (out, from);
        false
    }
}

/// The size of the open file `file`, as `fstat` gives it.
///
/// # Errors
/// What reading it failed with.
pub fn len(file: &File) -> Result<i64, Errno> {
    #[cfg(unix)]
    {
        Ok(rustix::fs::fstat(file)?.st_size)
    }
    #[cfg(windows)]
    {
        let len = file.metadata().map_err(Errno::from)?.len();
        i64::try_from(len).map_err(|_| Errno::INVAL)
    }
}

/// The [`Errno`] of an I/O error.
#[cfg_attr(
    unix,
    expect(
        clippy::needless_pass_by_value,
        reason = "taken by value as `map_err` gives it, consumed on Windows"
    )
)]
fn errno(e: io::Error) -> Errno {
    #[cfg(unix)]
    {
        Errno::from_io_error(&e).unwrap_or(Errno::IO)
    }
    #[cfg(windows)]
    {
        Errno::from(e)
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::File;
    use std::io;
    use std::path::{Path, PathBuf};

    /// A name inside a [`Dir`]: `&str`, `&OsStr`, `&Path` and their
    /// owned forms.
    pub trait Name: AsRef<Path> {}

    impl<T: AsRef<Path>> Name for T {}

    /// An error of this module's calls, named as on Unix.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Errno(Code);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Code {
        Exist,
        NoEnt,
        NotDir,
        Loop,
        Inval,
        NoSys,
        NotSup,
        NxIo,
        Io,
        Other(io::ErrorKind),
    }

    impl Errno {
        /// Something has the name.
        pub const EXIST: Self = Self(Code::Exist);
        /// Nothing has the name.
        pub const NOENT: Self = Self(Code::NoEnt);
        /// Not a folder, or a link where a folder was asked for.
        pub const NOTDIR: Self = Self(Code::NotDir);
        /// A link where a file or folder was asked for.
        pub const LOOP: Self = Self(Code::Loop);
        /// An argument that cannot be.
        pub const INVAL: Self = Self(Code::Inval);
        /// Never made on Windows; there for the callers' matches.
        pub const NOSYS: Self = Self(Code::NoSys);
        /// Never made on Windows; there for the callers' matches.
        pub const NOTSUP: Self = Self(Code::NotSup);
        /// Never made on Windows; there for the callers' matches.
        pub const NXIO: Self = Self(Code::NxIo);
        /// An input or output error.
        pub const IO: Self = Self(Code::Io);

        fn kind(self) -> io::ErrorKind {
            match self.0 {
                Code::Exist => io::ErrorKind::AlreadyExists,
                Code::NoEnt => io::ErrorKind::NotFound,
                Code::NotDir => io::ErrorKind::NotADirectory,
                Code::Loop | Code::Io => io::ErrorKind::Other,
                Code::Inval => io::ErrorKind::InvalidInput,
                Code::NoSys | Code::NotSup | Code::NxIo => io::ErrorKind::Unsupported,
                Code::Other(kind) => kind,
            }
        }
    }

    impl From<io::Error> for Errno {
        fn from(e: io::Error) -> Self {
            if crate::fs::is_link_refused(&e) {
                return Self::LOOP;
            }
            Self(match e.kind() {
                io::ErrorKind::AlreadyExists => Code::Exist,
                io::ErrorKind::NotFound => Code::NoEnt,
                io::ErrorKind::NotADirectory => Code::NotDir,
                io::ErrorKind::InvalidInput => Code::Inval,
                kind => Code::Other(kind),
            })
        }
    }

    impl From<Errno> for io::Error {
        fn from(e: Errno) -> Self {
            if e == Errno::LOOP {
                return crate::fs::win::link_refused();
            }
            e.kind().into()
        }
    }

    impl std::fmt::Display for Errno {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            io::Error::from(*self).fmt(f)
        }
    }

    impl std::error::Error for Errno {}

    /// A folder held open: its path, and the handles of it and of every
    /// folder above it up to the one [`super::open_dir`] opened, each
    /// opened without delete sharing (see the module notes).
    #[derive(Debug)]
    pub struct Dir {
        path: PathBuf,
        held: Vec<File>,
    }

    impl Dir {
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            let first = crate::fs::win::open_dir(path, true)?;
            // Resolved once: the path names the folder itself from here,
            // with no link in it to retarget.
            let canonical = std::fs::canonicalize(path)?;
            let held = crate::fs::win::open_dir(&canonical, false)?;
            if !crate::fs::win::same(&first, &held)? {
                return Err(io::Error::other("the folder changed while it was opened"));
            }
            Ok(Self {
                path: canonical,
                held: vec![held],
            })
        }

        pub(super) fn open_at(&self, name: &Path) -> Result<Self, Errno> {
            let path = self.join(name);
            let dir = crate::fs::win::open_dir(&path, false).map_err(|e| {
                if e.kind() == io::ErrorKind::NotADirectory {
                    Errno::NOTDIR
                } else {
                    Errno::from(e)
                }
            })?;
            let mut held = self
                .held
                .iter()
                .map(File::try_clone)
                .collect::<io::Result<Vec<File>>>()
                .map_err(Errno::from)?;
            held.push(dir);
            Ok(Self { path, held })
        }

        /// `name` in this folder; a name of more than one part, or not a
        /// plain name, is the caller's to avoid.
        pub(super) fn join(&self, name: &Path) -> PathBuf {
            self.path.join(name)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read as _, Write as _};

    use super::*;

    #[test]
    fn a_file_is_made_new_and_renamed_without_replacing() {
        let temp = tempfile::tempdir().unwrap();
        let dir = open_dir(temp.path()).unwrap();
        mkdir_at(&dir, "work").unwrap();
        assert_eq!(mkdir_at(&dir, "work"), Err(Errno::EXIST));
        let work = open_dir_at(&dir, "work").unwrap();
        create_at(&work, "part").unwrap().write_all(b"new").unwrap();
        assert_eq!(create_at(&work, "part").err(), Some(Errno::EXIST));
        fs::write(temp.path().join("work").join("taken"), b"old").unwrap();
        assert_eq!(
            rename_noreplace_at(&work, "part", "taken"),
            Err(Errno::EXIST)
        );
        assert_eq!(
            fs::read(temp.path().join("work").join("taken")).unwrap(),
            b"old"
        );
        rename_noreplace_at(&work, "part", "placed").unwrap();
        sync(&work).unwrap();
        let mut text = String::new();
        open_file_at(&work, "placed")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "new");
        assert!(exists_at(&work, "placed") && !exists_at(&work, "part"));
        let open = open_file_at(&work, "placed").unwrap();
        assert!(same_at(&work, "placed", &open).unwrap());
        assert!(!same_at(&work, "taken", &open).unwrap());
        assert_eq!(len(&open).unwrap(), 3);
        // Closed first: Windows keeps the name of a deleted file that is
        // still open on some file systems.
        drop(open);
        unlink_at(&work, "placed").unwrap();
        assert_eq!(unlink_at(&work, "placed"), Err(Errno::NOENT));
        let taken = open_file_at(&work, "taken").unwrap();
        assert_eq!(same_at(&work, "placed", &taken), Err(Errno::NOENT));
        drop((taken, work));
        assert!(rmdir_at(&dir, "work").is_err(), "not empty");
        fs::remove_file(temp.path().join("work").join("taken")).unwrap();
        rmdir_at(&dir, "work").unwrap();
    }

    #[test]
    fn a_relative_folder_takes_only_names() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("a").join("b")).unwrap();
        fs::write(temp.path().join("a").join("file"), b"x").unwrap();
        open_rel_dir(temp.path(), Path::new("a/b")).unwrap();
        assert_eq!(
            open_rel_dir(temp.path(), Path::new("a/../a")).err(),
            Some(Errno::INVAL)
        );
        assert_eq!(
            open_rel_dir(temp.path(), Path::new("a/missing")).err(),
            Some(Errno::NOENT)
        );
        assert_eq!(
            open_rel_dir(temp.path(), Path::new("a/file")).err(),
            Some(Errno::NOTDIR)
        );
    }

    /// Links are refused where a name is opened, and never followed.
    /// On Windows this needs the right to make symbolic links (an
    /// administrator, or Developer Mode), which the CI runner has.
    #[test]
    fn links_are_refused_at_the_name() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), b"x").unwrap();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();
            std::os::unix::fs::symlink(outside.join("file"), root.join("file")).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(&outside, root.join("dir")).unwrap();
            std::os::windows::fs::symlink_file(outside.join("file"), root.join("file")).unwrap();
        }
        let dir = open_dir(&root).unwrap();
        let refused = open_dir_at(&dir, "dir").err().unwrap();
        assert!(
            refused == Errno::LOOP || refused == Errno::NOTDIR,
            "{refused:?}"
        );
        assert_eq!(open_file_at(&dir, "file").err(), Some(Errno::LOOP));
        assert!(exists_at(&dir, "file"));
        assert_eq!(create_at(&dir, "file").err(), Some(Errno::EXIST));
        assert_eq!(mkdir_at(&dir, "dir"), Err(Errno::EXIST));
        assert_eq!(open_rel_dir(&root, Path::new("dir")).err(), Some(refused));
        // Deleting the link removes the link, not what it names.
        unlink_at(&dir, "file").unwrap();
        assert!(outside.join("file").exists());
    }
}
