// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A disk cache of the tracker's public catalogue answers, apart from the
//! library: a key, the answer's bytes, when it was stored, until when it
//! counts as fresh, and the tracker's version of it if there is one.
//!
//! What goes in is the app's business: this module never looks inside a
//! value. The app keeps only public catalogue data here, never list data
//! or tokens (ADR 0008).
//!
//! - **Its own file**, in the user's cache folder, which is made `0700`;
//!   the database is `0600`, in WAL mode. Losing it loses nothing but
//!   time: every value can be read from the tracker again.
//! - **One process.** The file is locked as the library is
//!   ([`crate::WriterLock`]); a second instance gets [`Error::InUse`] and
//!   runs without a disk cache.
//! - **Bounded.** Past its size limit, the entries used least recently go
//!   first, down to nine tenths of it.
//! - **Versioned.** A file of another schema version is emptied and
//!   rebuilt, never migrated.
//! - **Safe on damage.** A file that is not a database, or one that
//!   SQLite finds damaged at any point, is deleted and started again;
//!   [`CatalogCache::resets`] counts how often, for the app to log.
//!
//! Calls block on disk, briefly: a read is one indexed row.

use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};

use directories::ProjectDirs;
use domain::product;
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};

use crate::{
    error::{Error, Result},
    lock::WriterLock,
};

/// The schema the code writes. A file of any other version is emptied.
pub const SCHEMA_VERSION: i64 = 1;

/// The size limit by default: 64 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The file's name in the cache folder.
const FILE_NAME: &str = "catalog.sqlite3";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries (
    key TEXT PRIMARY KEY NOT NULL,
    value BLOB NOT NULL,
    stored_at INTEGER NOT NULL,
    fresh_until INTEGER NOT NULL,
    version INTEGER,
    used_at INTEGER NOT NULL,
    size INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS entries_used ON entries (used_at);
";

/// One value kept, as [`CatalogCache::get`] gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cached {
    /// The value's bytes, as put in.
    pub value: Vec<u8>,
    /// When it was stored, in seconds since the Unix epoch.
    pub stored_at: i64,
    /// Until when it counts as fresh, in the same seconds.
    pub fresh_until: i64,
    /// The tracker's version of it, if it has one.
    pub version: Option<i64>,
}

/// The cache. Shared behind an `Arc`; every method takes `&self`.
#[derive(Debug)]
pub struct CatalogCache {
    path: PathBuf,
    max_bytes: u64,
    conn: Mutex<Option<Connection>>,
    resets: AtomicU32,
    _lock: WriterLock,
}

impl CatalogCache {
    /// The cache folder by default: `catalog` in the app's cache
    /// directory (on Linux, `$XDG_CACHE_HOME/teno/catalog`).
    ///
    /// # Errors
    ///
    /// [`Error::NoDataDir`] if the platform has no home directory.
    pub fn default_dir() -> Result<PathBuf> {
        let dirs =
            ProjectDirs::from_path(PathBuf::from(product::BINARY)).ok_or(Error::NoDataDir)?;
        Ok(dirs.cache_dir().join("catalog"))
    }

    /// Opens the cache in [`CatalogCache::default_dir`] with
    /// [`DEFAULT_MAX_BYTES`].
    ///
    /// # Errors
    ///
    /// As [`CatalogCache::open`].
    pub fn open_default() -> Result<Self> {
        Self::open(&Self::default_dir()?, DEFAULT_MAX_BYTES)
    }

    /// Opens the cache in the folder `dir`, creating it (`0700`), and
    /// keeps it under `max_bytes` of values.
    ///
    /// A file that is damaged or not a database is deleted and started
    /// again, and counted in [`CatalogCache::resets`].
    ///
    /// # Errors
    ///
    /// - [`Error::InUse`] while another process holds the cache.
    /// - [`Error::Io`] if the folder or the file cannot be made.
    /// - [`Error::Sqlite`] if a new file cannot be opened either.
    pub fn open(dir: &Path, max_bytes: u64) -> Result<Self> {
        let io = |path: &Path| {
            let path = path.to_owned();
            move |source| Error::Io { path, source }
        };
        fs::create_dir_all(dir).map_err(io(dir))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io(dir))?;
        let path = dir.join(FILE_NAME);
        let lock = WriterLock::acquire(&path)?;
        let cache = Self {
            path,
            max_bytes,
            conn: Mutex::new(None),
            resets: AtomicU32::new(0),
            _lock: lock,
        };
        let conn = match cache.connect() {
            Ok(conn) => conn,
            Err(e) if is_damage(&e) => {
                cache.discard_files()?;
                cache.resets.fetch_add(1, Ordering::Relaxed);
                cache.connect()?
            }
            Err(e) => return Err(e),
        };
        *cache.lock() = Some(conn);
        Ok(cache)
    }

    /// The database file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// How often a damaged file was deleted and started again.
    #[must_use]
    pub fn resets(&self) -> u32 {
        self.resets.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Connection>> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the file, `0600`, and brings it to [`SCHEMA_VERSION`].
    fn connect(&self) -> Result<Connection> {
        // Made here, so SQLite finds it with the mode it should have; its
        // WAL and shared-memory files take the same.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.path)
            .map_err(|source| Error::Io {
                path: self.path.clone(),
                source,
            })?;
        let conn = Connection::open(&self.path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(Error::Corrupt {
                path: self.path.clone(),
                detail: check,
            });
        }
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA_VERSION {
            conn.execute_batch("DROP TABLE IF EXISTS entries;")?;
        }
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(conn)
    }

    fn discard_files(&self) -> Result<()> {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = self.path.clone().into_os_string();
            name.push(suffix);
            let file = PathBuf::from(name);
            match fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(Error::Io { path: file, source }),
            }
        }
        Ok(())
    }

    /// Runs `f` on the connection. A damaged file found on the way is
    /// deleted and started again, and the call answers as if empty.
    fn with<T: Default>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let mut conn = self.lock();
        let Some(c) = conn.as_ref() else {
            return Ok(T::default());
        };
        match f(c) {
            Ok(v) => Ok(v),
            Err(e) => {
                let e = Error::Sqlite(e).classify(&self.path);
                if !is_damage(&e) {
                    return Err(e);
                }
                *conn = None;
                self.discard_files()?;
                self.resets.fetch_add(1, Ordering::Relaxed);
                *conn = Some(self.connect()?);
                Ok(T::default())
            }
        }
    }

    /// The value under `key`, fresh or not, marked used at `now`.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn get(&self, key: &str, now: i64) -> Result<Option<Cached>> {
        self.with(|c| {
            let found = c
                .query_row(
                    "SELECT value, stored_at, fresh_until, version FROM entries WHERE key = ?1",
                    params![key],
                    |r| {
                        Ok(Cached {
                            value: r.get(0)?,
                            stored_at: r.get(1)?,
                            fresh_until: r.get(2)?,
                            version: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            if found.is_some() {
                c.execute(
                    "UPDATE entries SET used_at = ?2 WHERE key = ?1",
                    params![key, now],
                )?;
            }
            Ok(found)
        })
    }

    /// Keeps `value` under `key`, replacing what was there, and makes room
    /// under the size limit.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn put(
        &self,
        key: &str,
        value: &[u8],
        stored_at: i64,
        fresh_until: i64,
        version: Option<i64>,
    ) -> Result<()> {
        let max = i64::try_from(self.max_bytes).unwrap_or(i64::MAX);
        self.with(|c| {
            let size = i64::try_from(value.len() + key.len()).unwrap_or(i64::MAX);
            c.execute(
                "INSERT OR REPLACE INTO entries \
                 (key, value, stored_at, fresh_until, version, used_at, size) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?3, ?6)",
                params![key, value, stored_at, fresh_until, version, size],
            )?;
            prune(c, max)
        })
    }

    /// Sets until when the value under `key` counts as fresh, and its
    /// version when `version` is given: after the tracker said it has
    /// not changed. Nothing when there is no such value.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn refresh(&self, key: &str, fresh_until: i64, version: Option<i64>) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE entries SET fresh_until = ?2, version = COALESCE(?3, version) \
                 WHERE key = ?1",
                params![key, fresh_until, version],
            )
            .map(drop)
        })
    }

    /// Forgets the value under `key`.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn remove(&self, key: &str) -> Result<()> {
        self.with(|c| {
            c.execute("DELETE FROM entries WHERE key = ?1", params![key])
                .map(drop)
        })
    }

    /// Forgets every value and gives the space back.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn clear(&self) -> Result<()> {
        self.with(|c| {
            c.execute_batch("DELETE FROM entries; VACUUM;")?;
            c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        })
    }

    /// How many values are kept.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn len(&self) -> Result<u64> {
        self.with(|c| {
            c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<_, i64>(0))
                .map(|n| u64::try_from(n).unwrap_or(0))
        })
    }

    /// Whether nothing is kept.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn is_empty(&self) -> Result<bool> {
        self.len().map(|n| n == 0)
    }

    /// The bytes the cache takes on disk: the database and its log.
    #[must_use]
    pub fn disk_size(&self) -> u64 {
        ["", "-wal"]
            .iter()
            .filter_map(|suffix| {
                let mut name = self.path.clone().into_os_string();
                name.push(suffix);
                fs::metadata(PathBuf::from(name)).ok()
            })
            .map(|m| m.len())
            .sum()
    }
}

/// Drops the entries used least recently until the values fit in nine
/// tenths of `max`, when they are over `max`.
fn prune(c: &Connection, max: i64) -> rusqlite::Result<()> {
    let total: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM entries", [], |r| {
        r.get(0)
    })?;
    if total <= max {
        return Ok(());
    }
    let target = max / 10 * 9;
    let mut over = total - target;
    let mut doomed = Vec::new();
    {
        let mut oldest = c.prepare("SELECT key, size FROM entries ORDER BY used_at, key")?;
        let mut rows = oldest.query([])?;
        while over > 0 {
            let Some(row) = rows.next()? else { break };
            doomed.push(row.get::<_, String>(0)?);
            over -= row.get::<_, i64>(1)?;
        }
    }
    for key in doomed {
        c.execute("DELETE FROM entries WHERE key = ?1", params![key])?;
    }
    Ok(())
}

fn is_damage(e: &Error) -> bool {
    match e {
        Error::Corrupt { .. } => true,
        Error::Sqlite(rusqlite::Error::SqliteFailure(f, _)) => {
            matches!(f.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &Path) -> CatalogCache {
        CatalogCache::open(dir, 4096).unwrap()
    }

    #[test]
    fn a_value_comes_back_with_its_times_and_version() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path());
        assert_eq!(cache.get("k", 1).unwrap(), None);
        cache.put("k", b"value", 10, 20, Some(5)).unwrap();
        let got = cache.get("k", 11).unwrap().unwrap();
        assert_eq!(
            got,
            Cached {
                value: b"value".to_vec(),
                stored_at: 10,
                fresh_until: 20,
                version: Some(5),
            }
        );
        cache.refresh("k", 99, None).unwrap();
        let got = cache.get("k", 12).unwrap().unwrap();
        assert_eq!((got.fresh_until, got.version), (99, Some(5)));
        cache.refresh("k", 100, Some(6)).unwrap();
        assert_eq!(cache.get("k", 13).unwrap().unwrap().version, Some(6));
        cache.remove("k").unwrap();
        assert_eq!(cache.get("k", 14).unwrap(), None);
    }

    #[test]
    fn the_folder_and_the_file_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("catalog");
        let cache = open(&folder);
        cache.put("k", b"v", 1, 2, None).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(cache.path()), 0o600);
        let wal = folder.join("catalog.sqlite3-wal");
        if wal.exists() {
            assert_eq!(mode(&wal), 0o600);
        }
    }

    #[test]
    fn a_second_process_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let first = open(dir.path());
        let err = CatalogCache::open(dir.path(), 4096).unwrap_err();
        assert!(matches!(err, Error::InUse { .. }), "{err:?}");
        drop(first);
    }

    #[test]
    fn the_least_recently_used_go_first_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path());
        let big = vec![7u8; 1000];
        for (i, key) in ["a", "b", "c"].iter().enumerate() {
            let at = i64::try_from(i).unwrap();
            cache.put(key, &big, at, 100, None).unwrap();
        }
        // "a" is used again, so "b" is now the oldest.
        cache.get("a", 50).unwrap();
        cache.put("d", &big, 60, 100, None).unwrap();
        cache.put("e", &big, 61, 100, None).unwrap();
        assert!(cache.get("b", 70).unwrap().is_none(), "oldest first");
        assert!(cache.get("e", 70).unwrap().is_some(), "the newest stays");
        assert!(cache.get("a", 70).unwrap().is_some(), "used again, kept");
        assert!(cache.len().unwrap() <= 3);
    }

    #[test]
    fn another_schema_version_is_emptied_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path());
        cache.put("k", b"v", 1, 2, None).unwrap();
        let path = cache.path().to_owned();
        drop(cache);
        let raw = Connection::open(&path).unwrap();
        raw.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        drop(raw);
        let cache = open(dir.path());
        assert_eq!(cache.get("k", 3).unwrap(), None);
        assert!(cache.is_empty().unwrap());
        cache.put("k", b"v", 1, 2, None).unwrap();
        assert!(cache.get("k", 3).unwrap().is_some(), "and works again");
    }

    #[test]
    fn a_damaged_file_is_started_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, vec![0x5a; 8192]).unwrap();
        let cache = open(dir.path());
        assert_eq!(cache.resets(), 1);
        assert_eq!(cache.get("k", 1).unwrap(), None);
        cache.put("k", b"v", 1, 2, None).unwrap();
        assert_eq!(cache.get("k", 1).unwrap().unwrap().value, b"v");
    }

    #[test]
    fn clearing_forgets_everything_and_gives_the_space_back() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::open(dir.path(), DEFAULT_MAX_BYTES).unwrap();
        for i in 0..200 {
            cache
                .put(&format!("k{i}"), &vec![1u8; 2000], 1, 2, None)
                .unwrap();
        }
        let before = cache.disk_size();
        assert!(before > 200 * 2000, "{before}");
        cache.clear().unwrap();
        assert!(cache.is_empty().unwrap());
        assert!(cache.disk_size() < before / 4, "{}", cache.disk_size());
    }
}
