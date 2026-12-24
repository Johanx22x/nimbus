// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The store: opening the database, the writer thread and the read pool.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use directories::ProjectDirs;
use domain::product;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::error::{Error, Result};
use crate::schema;

/// File name of the database inside the data directory.
const FILE_NAME: &str = "library.sqlite3";

/// The database holds the account's lists, notes aside, and reading
/// history: only its owner may read it, its folder included.
const DIR_MODE: u32 = 0o700;
/// See [`DIR_MODE`].
const FILE_MODE: u32 = 0o600;

/// Sets `path` to `mode`, if it exists.
fn tighten(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r.map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Makes the database's folder and file, if missing, readable by the
/// user only, and tightens them if an older run left them open to others.
/// The file is made before SQLite opens it, so it is never readable by
/// others even for a moment.
fn keep_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let io = |path: &Path| {
        let path = path.to_owned();
        move |source| Error::Io { path, source }
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(DIR_MODE)
            .create(parent)
            .map_err(io(parent))?;
        tighten(parent, DIR_MODE)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE)
        .open(path)
        .map_err(io(path))?;
    tighten(path, FILE_MODE)
}

/// Settings for [`Store::open_with`].
#[derive(Debug, Clone)]
pub struct Options {
    /// How long a statement waits for a lock held by another process
    /// before failing with [`Error::Locked`].
    pub busy_timeout: Duration,
    /// Idle read connections kept open for reuse.
    pub max_idle_readers: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            busy_timeout: Duration::from_secs(5),
            max_idle_readers: 4,
        }
    }
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// The local database. Cheap to clone; every clone shares the same writer
/// thread and read pool. The writer thread stops when the last clone is
/// dropped, after finishing the writes already queued.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    options: Options,
    writer: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    readers: Mutex<Vec<Connection>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Closing the channel ends the writer loop once the queue is empty.
        self.writer.take();
        if let Some(thread) = self.thread.take() {
            // A panic on the writer thread has already been reported to the
            // waiting caller as `WriterStopped`; nothing more to do here.
            let _ = thread.join();
        }
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Where the database lives by default: `library.sqlite3` in the app's
    /// data directory (on Linux, `$XDG_DATA_HOME/nimbus`).
    ///
    /// # Errors
    ///
    /// [`Error::NoDataDir`] if the platform has no home directory.
    pub fn default_path() -> Result<PathBuf> {
        let dirs =
            ProjectDirs::from_path(PathBuf::from(product::BINARY)).ok_or(Error::NoDataDir)?;
        Ok(dirs.data_dir().join(FILE_NAME))
    }

    /// Opens the database at [`Store::default_path`], creating it if needed.
    ///
    /// # Errors
    ///
    /// As [`Store::open_with`].
    pub fn open_default() -> Result<Self> {
        Self::open_with(Self::default_path()?, Options::default())
    }

    /// Opens or creates the database at `path` with default options.
    ///
    /// # Errors
    ///
    /// As [`Store::open_with`].
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with(path, Options::default())
    }

    /// Opens or creates the database at `path`, creating its parent folder,
    /// and migrates it to the latest schema.
    ///
    /// # Errors
    ///
    /// - [`Error::Corrupt`] if the file is not a database or is damaged.
    /// - [`Error::Locked`] if another process keeps it locked.
    /// - [`Error::TooNew`] if a newer version of the app wrote it.
    /// - [`Error::Io`] if the folder cannot be created.
    pub fn open_with(path: impl Into<PathBuf>, options: Options) -> Result<Self> {
        let path = path.into();
        keep_private(&path)?;
        let conn = open_writer(&path, &options).map_err(|e| e.classify(&path))?;
        // SQLite made the WAL and its index with the database's mode; an
        // older run may have left them more open.
        for suffix in ["-wal", "-shm"] {
            let mut name = path.clone().into_os_string();
            name.push(suffix);
            tighten(Path::new(&name), FILE_MODE)?;
        }
        let (sender, receiver) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("storage-writer".into())
            .spawn(move || {
                let mut conn = conn;
                for job in receiver {
                    job(&mut conn);
                }
            })
            .map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
        let store = Self {
            inner: Arc::new(Inner {
                path,
                options,
                writer: Some(sender),
                thread: Some(thread),
                readers: Mutex::new(Vec::new()),
            }),
        };
        // Open one reader now, so a problem shows up here and not later.
        store.read(|_| Ok(()))?;
        Ok(store)
    }

    /// The database file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Runs SQLite's full integrity check.
    ///
    /// # Errors
    ///
    /// [`Error::Corrupt`] with SQLite's findings if the database is damaged.
    pub fn check_integrity(&self) -> Result<()> {
        let path = self.inner.path.clone();
        self.read(move |tx| {
            let mut stmt = tx.prepare("PRAGMA integrity_check")?;
            let findings: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if findings == ["ok"] {
                Ok(())
            } else {
                Err(Error::Corrupt {
                    path,
                    detail: findings.join("; "),
                })
            }
        })
    }

    /// Runs `f` in an immediate transaction on the writer thread, commits
    /// if it returns `Ok`, and waits for the result. Writes run one at a
    /// time, in the order they were submitted.
    pub(crate) fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    {
        let (reply, result) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |conn| {
            let outcome = (|| -> Result<T> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            })();
            // The caller may have gone away; then nobody wants the result.
            let _ = reply.send(outcome);
        });
        self.inner
            .writer
            .as_ref()
            .ok_or(Error::WriterStopped)?
            .send(job)
            .map_err(|_| Error::WriterStopped)?;
        result
            .recv()
            .map_err(|_| Error::WriterStopped)?
            .map_err(|e| e.classify(&self.inner.path))
    }

    /// Runs `f` in a read transaction on a pooled read-only connection. It
    /// sees one consistent snapshot, and runs while writes are in progress.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let path = &self.inner.path;
        let pooled = self.lock_readers().pop();
        let mut conn = match pooled {
            Some(conn) => conn,
            None => open_reader(path, &self.inner.options).map_err(|e| e.classify(path))?,
        };
        let outcome = (|| -> Result<T> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let value = f(&tx)?;
            tx.finish()?;
            Ok(value)
        })();
        let mut idle = self.lock_readers();
        if idle.len() < self.inner.options.max_idle_readers {
            idle.push(conn);
        }
        drop(idle);
        outcome.map_err(|e| e.classify(path))
    }

    fn lock_readers(&self) -> std::sync::MutexGuard<'_, Vec<Connection>> {
        // The pool holds only idle connections, so a panic elsewhere cannot
        // leave it inconsistent.
        self.inner
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn open_writer(path: &Path, options: &Options) -> Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(options.busy_timeout)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Error::Invalid(format!(
            "{} cannot use WAL mode (got {mode})",
            path.display()
        )));
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if usize::try_from(found).is_ok_and(|v| v > schema::LATEST) {
        return Err(Error::TooNew {
            path: path.to_owned(),
            found,
            supported: schema::LATEST,
        });
    }
    schema::MIGRATIONS.to_latest(&mut conn)?;
    Ok(conn)
}

fn open_reader(path: &Path, options: &Options) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(options.busy_timeout)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    fn count_folders(store: &Store) -> i64 {
        store
            .read(|tx| Ok(tx.query_row("SELECT count(*) FROM folders", [], |r| r.get(0))?))
            .unwrap()
    }

    #[test]
    fn readers_run_while_a_write_is_open_and_see_only_committed_data() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
        let (started, wait_started) = mpsc::channel();
        let (release, wait_release) = mpsc::channel::<()>();

        let writer = {
            let store = store.clone();
            std::thread::spawn(move || {
                store.write(move |tx| {
                    tx.execute("INSERT INTO folders (path) VALUES (x'2f61')", [])?;
                    started.send(()).unwrap();
                    // Hold the transaction open until the readers are done.
                    wait_release.recv().unwrap();
                    Ok(())
                })
            })
        };
        wait_started
            .recv_timeout(Duration::from_secs(10))
            .expect("write never started");

        // Several readers at once, all while the write transaction is open.
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let store = store.clone();
                std::thread::spawn(move || count_folders(&store))
            })
            .collect();
        for reader in readers {
            assert_eq!(reader.join().unwrap(), 0, "a reader saw uncommitted data");
        }

        release.send(()).unwrap();
        writer.join().unwrap().unwrap();
        assert_eq!(count_folders(&store), 1);
    }

    #[test]
    fn a_failed_write_is_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
        let err = store
            .write(|tx| -> Result<()> {
                tx.execute("INSERT INTO folders (path) VALUES (x'2f61')", [])?;
                Err(Error::Invalid("stop".into()))
            })
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
        assert_eq!(count_folders(&store), 0);
    }

    #[test]
    fn idle_readers_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let options = Options {
            max_idle_readers: 2,
            ..Options::default()
        };
        let store = Store::open_with(dir.path().join("db.sqlite3"), options).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let store = store.clone();
                std::thread::spawn(move || count_folders(&store))
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(store.lock_readers().len() <= 2);
    }
}
