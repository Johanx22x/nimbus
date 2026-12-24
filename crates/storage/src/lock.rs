// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The writer lock: one process at a time writes the library.
//!
//! SQLite keeps two writers from corrupting the file, but not from
//! undoing each other: two instances would each sync from their own idea
//! of the session and the outbox. The app takes this lock before it opens
//! the store and does not start a second writer while another process
//! holds it.
//!
//! The lock is an exclusive `flock` on a file beside the database. It
//! belongs to the open file description, so it goes when the process
//! ends however it ends, and the file is opened close-on-exec, so a
//! program the app starts never inherits it.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use platform::fs::OpenOptionsExt;

use crate::error::{Error, Result};
use crate::store::Store;

/// Held while this process may write the library. Dropping it releases
/// the lock.
#[derive(Debug)]
pub struct WriterLock {
    path: PathBuf,
    _file: File,
}

impl WriterLock {
    /// Takes the lock for the database at `db`, creating its folder.
    ///
    /// # Errors
    ///
    /// - [`Error::InUse`] if another open file description holds it: in
    ///   practice, another running instance.
    /// - [`Error::Io`] if the lock file cannot be created or locked.
    pub fn acquire(db: &Path) -> Result<Self> {
        let mut name = db.file_name().unwrap_or_default().to_owned();
        name.push(".lock");
        let path = db.with_file_name(name);
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        // std opens files close-on-exec.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { path, _file: file }),
            Err(TryLockError::WouldBlock) => Err(Error::InUse { path }),
            Err(TryLockError::Error(e)) => Err(io(e)),
        }
    }

    /// Takes the lock for the database at [`Store::default_path`].
    ///
    /// # Errors
    ///
    /// As [`WriterLock::acquire`], and [`Error::NoDataDir`].
    pub fn acquire_default() -> Result<Self> {
        Self::acquire(&Store::default_path()?)
    }

    /// The lock file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Linux's close-on-exec open flag.
    #[cfg(target_os = "linux")]
    const O_CLOEXEC: u32 = 0o2_000_000;

    /// The open-file flags of the descriptor on `path`, from `/proc`.
    #[cfg(target_os = "linux")]
    fn fd_flags(path: &Path) -> Option<u32> {
        for fd in std::fs::read_dir("/proc/self/fd").ok()?.flatten() {
            if std::fs::read_link(fd.path()).ok().as_deref() == Some(path) {
                let info = std::fs::read_to_string(format!(
                    "/proc/self/fdinfo/{}",
                    fd.file_name().to_str()?
                ))
                .ok()?;
                let flags = info.lines().find_map(|l| l.strip_prefix("flags:"))?;
                return u32::from_str_radix(flags.trim(), 8).ok();
            }
        }
        None
    }

    #[test]
    fn a_second_writer_is_refused_until_the_first_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("data").join("library.sqlite3");
        let first = WriterLock::acquire(&db).unwrap();
        assert_eq!(first.path(), dir.path().join("data/library.sqlite3.lock"));
        // Not inherited by programs this process runs: read from /proc,
        // so checked on Linux; std's handles are never inherited on
        // Windows.
        #[cfg(target_os = "linux")]
        {
            let flags = fd_flags(first.path()).expect("the lock is open");
            assert_ne!(flags & O_CLOEXEC, 0, "flags {flags:o}");
        }
        // A second open file description, as another process would have.
        let err = WriterLock::acquire(&db).unwrap_err();
        assert!(matches!(err, Error::InUse { .. }), "{err:?}");
        assert!(err.to_string().contains("already"), "{err}");
        drop(first);
        // A program another test starts may hold a copy of the descriptor
        // between its fork and exec, so allow it a moment.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match WriterLock::acquire(&db) {
                Ok(_) => break,
                Err(e) if std::time::Instant::now() > deadline => panic!("{e}"),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }
}
