// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A consistent copy of a library database, for moving it to a new
//! folder (ADR 0036).
//!
//! Copying the file with the file system is wrong in WAL mode: the newest
//! pages may still be in `-wal`, and a copy of the three files taken at
//! slightly different moments is not a database. SQLite's online backup
//! reads one snapshot, WAL included, and writes it as a single file.
//! `VACUUM INTO` would do the same; the backup was chosen because it
//! copies pages as they are, without rebuilding the file.

use std::path::Path;

use platform::fs::OpenOptionsExt;

use rusqlite::{Connection, OpenFlags, backup::NO_PROGRESS};

use crate::error::{Error, Result};

/// Copies the database at `src` to a new file at `dst`, then checks the
/// copy. `src` is opened read-only and is never changed. The caller holds
/// the writer lock of `src`, so no one writes it meanwhile.
///
/// # Errors
///
/// - [`Error::Invalid`] if `dst` already exists.
/// - [`Error::Sqlite`] if the source cannot be read or the copy written.
/// - [`Error::Corrupt`] if the copy fails SQLite's quick check.
/// - [`Error::Io`] if the copy cannot be flushed to disk.
pub fn copy_database(src: &Path, dst: &Path) -> Result<()> {
    // Made first, private to the user: SQLite would create it with the
    // umask's mode, readable by others. SQLite gives its `-wal` and `-shm`
    // files the database's mode.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Error::Invalid(format!(
                "{} exists; a copy never overwrites",
                dst.display()
            )));
        }
        Err(source) => {
            return Err(Error::Io {
                path: dst.to_owned(),
                source,
            });
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let source = Connection::open_with_flags(src, flags)?;
    source.backup(rusqlite::MAIN_DB, dst, NO_PROGRESS)?;
    drop(source);

    let copy = Connection::open_with_flags(
        dst,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let verdict: String = copy.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if verdict != "ok" {
        return Err(Error::Corrupt {
            path: dst.to_owned(),
            detail: verdict,
        });
    }
    // Folds the copy into one file: no `-wal` is left beside it.
    copy.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    drop(copy);
    // Writable: Windows flushes a file only through a handle that may
    // write it.
    std::fs::OpenOptions::new()
        .write(true)
        .open(dst)
        .and_then(|f| f.sync_all())
        .map_err(|source| Error::Io {
            path: dst.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(path: &Path) -> Vec<i64> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn.prepare("SELECT n FROM t ORDER BY n").unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn rows_still_in_the_wal_are_copied() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("old.sqlite3");
        let writer = Connection::open(&src).unwrap();
        let mode: String = writer
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        writer
            .execute_batch(
                "PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE t (n INTEGER);
                 INSERT INTO t VALUES (1), (2), (3);",
            )
            .unwrap();
        // The writer stays open, so nothing was checkpointed: the rows
        // live only in the WAL.
        let wal = dir.path().join("old.sqlite3-wal");
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        let before = std::fs::read(&src).unwrap();

        let dst = dir.path().join("new.sqlite3");
        copy_database(&src, &dst).unwrap();

        assert_eq!(rows(&dst), [1, 2, 3]);
        assert!(!dir.path().join("new.sqlite3-wal").exists());
        assert_eq!(
            std::fs::read(&src).unwrap(),
            before,
            "the source is never changed"
        );
        drop(writer);
    }

    #[cfg(unix)]
    #[test]
    fn the_copy_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("old.sqlite3");
        Connection::open(&src)
            .unwrap()
            .execute_batch("CREATE TABLE t (n INTEGER);")
            .unwrap();
        // Whatever the source's mode and the umask allow.
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
        let dst = dir.path().join("new.sqlite3");
        copy_database(&src, &dst).unwrap();
        let mode = std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn an_existing_copy_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("old.sqlite3");
        Connection::open(&src)
            .unwrap()
            .execute_batch("CREATE TABLE t (n INTEGER);")
            .unwrap();
        let dst = dir.path().join("new.sqlite3");
        std::fs::write(&dst, b"keep me").unwrap();
        assert!(matches!(copy_database(&src, &dst), Err(Error::Invalid(_))));
        assert_eq!(std::fs::read(&dst).unwrap(), b"keep me");
    }

    #[test]
    fn a_file_that_is_not_a_database_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("old.sqlite3");
        std::fs::write(&src, vec![7u8; 8192]).unwrap();
        assert!(copy_database(&src, &dir.path().join("new.sqlite3")).is_err());
    }
}
