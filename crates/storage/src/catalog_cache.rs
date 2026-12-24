// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A disk cache of the tracker's public catalogue answers, apart from the
//! library: a key, the answer's bytes, when it was stored, until when it
//! counts as fresh, the tracker's version of it if there is one, and the
//! account it was read for, if any.
//!
//! What goes in is the app's business: this module never looks inside a
//! value. The app keeps only catalogue data here, never list data or
//! tokens (ADR 0014).
//!
//! - **Its own file**, in the user's cache folder, which is made `0700`;
//!   the database is `0600`, in WAL mode. Losing it loses nothing but
//!   time: every value can be read from the tracker again.
//! - **One process.** The file is locked as the library is
//!   ([`crate::WriterLock`]); a second instance gets [`Error::InUse`] and
//!   runs without a disk cache.
//! - **Bounded.** The bytes of the keys and values are counted as they go
//!   in and out (read once when the file opens); past the limit, the
//!   entries used least recently go first, down to nine tenths of it,
//!   through an index, so a write costs the same however full the cache
//!   is. The file itself is about that size: SQLite's pages and its log
//!   add a little, and a large prune empties the log.
//! - **Owned rows.** A row may name an owner (the app passes a digest of
//!   the account); [`CatalogCache::remove_owned_except`] drops the rows
//!   of every other owner, for a sign-out or a switch of account.
//! - **Versioned.** A file of another schema version is emptied and
//!   rebuilt, never migrated.
//! - **Safe on damage.** A file that is not a database, or one that
//!   SQLite finds damaged at any point, is deleted and started again
//!   (found as it is used: opening does not scan the file, so a start
//!   stays quick); [`CatalogCache::resets`] counts how often, for the
//!   app to log.
//! - **Clearing** deletes the files and starts again, which is quick
//!   and gives the space back at once, rather than a `VACUUM` that would
//!   hold every other call for as long as it takes.
//!
//! Calls block on disk, briefly: a read is one indexed row.

use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};

use directories::ProjectDirs;
use domain::product;
use platform::fs::OpenOptionsExt;
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};

use crate::{
    error::{Error, Result},
    lock::WriterLock,
};

/// The schema the code writes. A file of any other version is emptied.
/// Bumped when the table changes, and when the app changes how it makes
/// keys or values (2: keys from canonical JSON; 3: owners, and the index
/// that prunes).
pub const SCHEMA_VERSION: i64 = 3;

/// The size limit by default: 64 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The file's name in the cache folder.
const FILE_NAME: &str = "catalog.sqlite3";

/// Bytes pruned in one go past which the log is emptied too.
const CHECKPOINT_AFTER: i64 = 1024 * 1024;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries (
    key TEXT PRIMARY KEY NOT NULL,
    stored_at INTEGER NOT NULL,
    fresh_until INTEGER NOT NULL,
    version INTEGER,
    used_at INTEGER NOT NULL,
    size INTEGER NOT NULL,
    owner TEXT,
    value BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS entries_used ON entries (used_at, size);
CREATE INDEX IF NOT EXISTS entries_owner ON entries (owner) WHERE owner IS NOT NULL;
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

/// The open file and the bytes its rows count.
#[derive(Debug)]
struct Open {
    conn: Connection,
    total: i64,
}

/// The cache. Shared behind an `Arc`; every method takes `&self`.
#[derive(Debug)]
pub struct CatalogCache {
    path: PathBuf,
    max_bytes: u64,
    state: Mutex<Option<Open>>,
    resets: AtomicU32,
    _lock: WriterLock,
}

impl CatalogCache {
    /// The cache folder by default: `catalog` in the app's cache
    /// directory (on Linux, `$XDG_CACHE_HOME/nimbus/catalog`).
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
    /// keeps it under `max_bytes` of keys and values.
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
        platform::fs::set_mode(dir, 0o700).map_err(io(dir))?;
        let path = dir.join(FILE_NAME);
        let lock = WriterLock::acquire(&path)?;
        let cache = Self {
            path,
            max_bytes,
            state: Mutex::new(None),
            resets: AtomicU32::new(0),
            _lock: lock,
        };
        let open = match cache.connect() {
            Ok(open) => open,
            Err(e) if is_damage(&e) => {
                cache.discard_files()?;
                cache.resets.fetch_add(1, Ordering::Relaxed);
                cache.connect()?
            }
            Err(e) => return Err(e),
        };
        *cache.lock() = Some(open);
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

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Open>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn max(&self) -> i64 {
        i64::try_from(self.max_bytes).unwrap_or(i64::MAX)
    }

    /// Opens the file, `0600`, brings it to [`SCHEMA_VERSION`] and counts
    /// its bytes.
    fn connect(&self) -> Result<Open> {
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
        // Never waits on a sync to disk: a cache that a crash damages is
        // started again (see `with`), and losing its last writes costs
        // only a read.
        conn.pragma_update(None, "synchronous", "OFF")?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA_VERSION {
            conn.execute_batch("DROP TABLE IF EXISTS entries;")?;
        }
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        let total = count(&conn)?;
        Ok(Open { conn, total })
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

    /// Closes the file, deletes it and opens a new one, under the lock
    /// already held.
    fn restart(&self, state: &mut Option<Open>) -> Result<()> {
        *state = None;
        self.discard_files()?;
        *state = Some(self.connect()?);
        Ok(())
    }

    /// Runs `f` on the open file. A damaged file found on the way is
    /// deleted and started again, and the call answers as if empty.
    fn with<T: Default>(&self, f: impl FnOnce(&mut Open) -> rusqlite::Result<T>) -> Result<T> {
        let mut state = self.lock();
        let Some(open) = state.as_mut() else {
            return Ok(T::default());
        };
        match f(open) {
            Ok(v) => Ok(v),
            Err(e) => {
                let e = Error::Sqlite(e).classify(&self.path);
                if !is_damage(&e) {
                    return Err(e);
                }
                self.resets.fetch_add(1, Ordering::Relaxed);
                self.restart(&mut state)?;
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
        self.with(|o| {
            let found = o
                .conn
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
                o.conn.execute(
                    "UPDATE entries SET used_at = ?2 WHERE key = ?1",
                    params![key, now],
                )?;
            }
            Ok(found)
        })
    }

    /// The bytes the row under `key` counts, if there is one: to know
    /// before reading it whether it is large.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn size_of(&self, key: &str) -> Result<Option<u64>> {
        self.with(|o| {
            o.conn
                .query_row(
                    "SELECT size FROM entries WHERE key = ?1",
                    params![key],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map(|s| s.map(|s| u64::try_from(s).unwrap_or(0)))
        })
    }

    /// Keeps `value` under `key`, replacing what was there, for `owner`
    /// (or for nobody), and makes room under the size limit.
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
        owner: Option<&str>,
    ) -> Result<()> {
        let max = self.max();
        self.with(|o| {
            let size = i64::try_from(value.len() + key.len()).unwrap_or(i64::MAX);
            let old: Option<i64> = o
                .conn
                .query_row(
                    "SELECT size FROM entries WHERE key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()?;
            o.conn.execute(
                "INSERT OR REPLACE INTO entries \
                 (key, stored_at, fresh_until, version, used_at, size, owner, value) \
                 VALUES (?1, ?2, ?3, ?4, ?2, ?5, ?6, ?7)",
                params![key, stored_at, fresh_until, version, size, owner, value],
            )?;
            o.total += size - old.unwrap_or(0);
            prune(o, max)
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
        self.with(|o| {
            o.conn
                .execute(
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
        self.with(|o| {
            let gone: Option<i64> = o
                .conn
                .query_row(
                    "DELETE FROM entries WHERE key = ?1 RETURNING size",
                    params![key],
                    |r| r.get(0),
                )
                .optional()?;
            o.total -= gone.unwrap_or(0);
            Ok(())
        })
    }

    /// Forgets every row that has an owner other than `keep` (with no
    /// `keep`, every owned row). Rows of nobody stay.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn remove_owned_except(&self, keep: Option<&str>) -> Result<()> {
        self.with(|o| {
            o.conn.execute(
                "DELETE FROM entries WHERE owner IS NOT NULL AND owner IS NOT ?1",
                params![keep],
            )?;
            o.total = count(&o.conn)?;
            Ok(())
        })
    }

    /// Forgets every value and gives the space back: the files are
    /// deleted and started again.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] or [`Error::Sqlite`] if a new file cannot be made.
    pub fn clear(&self) -> Result<()> {
        let mut state = self.lock();
        self.restart(&mut state)
    }

    /// How many values are kept.
    ///
    /// # Errors
    ///
    /// [`Error::Sqlite`] for a disk that fails.
    pub fn len(&self) -> Result<u64> {
        self.with(|o| {
            o.conn
                .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<_, i64>(0))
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

    /// The bytes of keys and values the size limit counts.
    #[must_use]
    pub fn counted(&self) -> u64 {
        self.lock()
            .as_ref()
            .map_or(0, |o| u64::try_from(o.total).unwrap_or(0))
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

/// The bytes every row counts, read from the rows.
fn count(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT COALESCE(SUM(size), 0) FROM entries", [], |r| {
        r.get(0)
    })
}

/// Drops the entries used least recently until the rows fit in nine
/// tenths of `max`, when they are over `max`, walking the index on use.
fn prune(o: &mut Open, max: i64) -> rusqlite::Result<()> {
    if o.total <= max {
        return Ok(());
    }
    let target = max / 10 * 9;
    let mut doomed = Vec::new();
    let mut freed = 0;
    {
        let mut oldest = o
            .conn
            .prepare("SELECT key, size FROM entries INDEXED BY entries_used ORDER BY used_at")?;
        let mut rows = oldest.query([])?;
        while o.total - freed > target {
            let Some(row) = rows.next()? else { break };
            doomed.push(row.get::<_, String>(0)?);
            freed += row.get::<_, i64>(1)?;
        }
    }
    let mut delete = o.conn.prepare("DELETE FROM entries WHERE key = ?1")?;
    for key in doomed {
        delete.execute(params![key])?;
    }
    drop(delete);
    o.total -= freed;
    if freed > CHECKPOINT_AFTER {
        // Moves what the log holds into the file, without waiting for a
        // sync of all of it: the log stops growing past what was freed.
        o.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))?;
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

    fn summed(cache: &CatalogCache) -> u64 {
        let state = cache.lock();
        u64::try_from(count(&state.as_ref().unwrap().conn).unwrap()).unwrap()
    }

    #[test]
    fn a_value_comes_back_with_its_times_and_version() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path());
        assert_eq!(cache.get("k", 1).unwrap(), None);
        cache.put("k", b"value", 10, 20, Some(5), None).unwrap();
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
        assert_eq!(cache.size_of("k").unwrap(), Some(6));
        cache.refresh("k", 99, None).unwrap();
        let got = cache.get("k", 12).unwrap().unwrap();
        assert_eq!((got.fresh_until, got.version), (99, Some(5)));
        cache.refresh("k", 100, Some(6)).unwrap();
        assert_eq!(cache.get("k", 13).unwrap().unwrap().version, Some(6));
        cache.remove("k").unwrap();
        assert_eq!(cache.get("k", 14).unwrap(), None);
        assert_eq!(cache.size_of("k").unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_and_the_file_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("catalog");
        let cache = open(&folder);
        cache.put("k", b"v", 1, 2, None, None).unwrap();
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
            cache.put(key, &big, at, 100, None, None).unwrap();
        }
        // "a" is used again, so "b" is now the oldest.
        cache.get("a", 50).unwrap();
        cache.put("d", &big, 60, 100, None, None).unwrap();
        cache.put("e", &big, 61, 100, None, None).unwrap();
        assert!(cache.get("b", 70).unwrap().is_none(), "oldest first");
        assert!(cache.get("e", 70).unwrap().is_some(), "the newest stays");
        assert!(cache.get("a", 70).unwrap().is_some(), "used again, kept");
        assert!(cache.len().unwrap() <= 3);
        assert!(cache.counted() <= 4096);
    }

    #[test]
    fn the_running_count_matches_the_rows() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::open(dir.path(), 50_000).unwrap();
        for i in 0..300i64 {
            let key = format!("k{}", i % 70);
            let len = usize::try_from(100 + (i * 37) % 900).unwrap();
            cache.put(&key, &vec![1; len], i, i, None, None).unwrap();
            if i % 11 == 0 {
                cache.remove(&format!("k{}", (i + 3) % 70)).unwrap();
            }
            assert_eq!(cache.counted(), summed(&cache), "after {i}");
        }
        assert!(cache.counted() <= 50_000);
        drop(cache);
        let again = CatalogCache::open(dir.path(), 50_000).unwrap();
        assert_eq!(again.counted(), summed(&again), "counted again on open");
    }

    #[test]
    fn owned_rows_go_and_public_ones_stay() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path());
        cache.put("public", b"v", 1, 2, None, None).unwrap();
        cache.put("mine", b"v", 1, 2, None, Some("a")).unwrap();
        cache.put("theirs", b"v", 1, 2, None, Some("b")).unwrap();
        cache.remove_owned_except(Some("a")).unwrap();
        assert!(cache.get("theirs", 3).unwrap().is_none());
        assert!(cache.get("mine", 3).unwrap().is_some());
        cache.remove_owned_except(None).unwrap();
        assert!(cache.get("mine", 3).unwrap().is_none());
        assert!(cache.get("public", 3).unwrap().is_some());
        assert_eq!(cache.counted(), summed(&cache));
    }

    #[test]
    fn another_schema_version_is_emptied_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path());
        cache.put("k", b"v", 1, 2, None, None).unwrap();
        let path = cache.path().to_owned();
        drop(cache);
        let raw = Connection::open(&path).unwrap();
        raw.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        drop(raw);
        let cache = open(dir.path());
        assert_eq!(cache.get("k", 3).unwrap(), None);
        assert!(cache.is_empty().unwrap());
        cache.put("k", b"v", 1, 2, None, None).unwrap();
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
        cache.put("k", b"v", 1, 2, None, None).unwrap();
        assert_eq!(cache.get("k", 1).unwrap().unwrap().value, b"v");
    }

    #[test]
    fn clearing_forgets_everything_and_gives_the_space_back() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::open(dir.path(), DEFAULT_MAX_BYTES).unwrap();
        for i in 0..200 {
            cache
                .put(&format!("k{i}"), &vec![1u8; 2000], 1, 2, None, None)
                .unwrap();
        }
        let before = cache.disk_size();
        assert!(before > 200 * 2000, "{before}");
        cache.clear().unwrap();
        assert!(cache.is_empty().unwrap());
        assert_eq!(cache.counted(), 0);
        assert!(cache.disk_size() < before / 4, "{}", cache.disk_size());
        cache.put("k", b"v", 1, 2, None, None).unwrap();
        assert!(cache.get("k", 1).unwrap().is_some(), "and works again");
    }
}

/// How long a put takes as the cache fills: run by hand with
/// `cargo test -p storage --lib -- --ignored put_cost --nocapture`.
#[cfg(test)]
mod bench {
    use super::*;

    #[test]
    #[ignore = "a measurement, run by hand"]
    fn put_cost() {
        let dir = tempfile::tempdir().unwrap();
        // A limit the run goes past, so pruning is measured too.
        let cache = CatalogCache::open(dir.path(), 40 * 1024 * 1024).unwrap();
        let value = vec![7u8; 3000];
        let mut at = 0i64;
        for round in 0..4 {
            let started = std::time::Instant::now();
            let mut slowest = std::time::Duration::ZERO;
            for _ in 0..5000 {
                at += 1;
                let one = std::time::Instant::now();
                cache
                    .put(&format!("key-{at}"), &value, at, at + 10, None, None)
                    .unwrap();
                slowest = slowest.max(one.elapsed());
            }
            let per = started.elapsed() / 5000;
            eprintln!(
                "entries {:>5}..{:>5}: {per:?} a put, slowest {slowest:?}",
                round * 5000,
                (round + 1) * 5000
            );
        }
    }
}
