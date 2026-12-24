// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The disk side: one file per image, named by the SHA-256 of its
//! normalised URL, and an index with each file's size, content hash, type,
//! last access and validators.
//!
//! - Files are written to a temporary name, flushed and renamed into
//!   place, so a reader never sees half a file.
//! - The index is an append-only log: each change adds one line, without
//!   an fsync, and the log is compacted (rewritten through a temporary
//!   file) on open and when it grows past twice the live entries. A line
//!   torn by a crash is dropped on the next open, and the file it described
//!   is swept.
//! - Files are 0600 and the directory 0700.
//! - A file whose size or first bytes do not match the index is treated as
//!   missing; the content hash is checked too on the first hit after open.
//! - On open, files the index does not know and stale temporary files are
//!   deleted. Only names this module creates are touched.
//! - A `lock` file, held with `flock` for the cache's lifetime, keeps a
//!   second cache off the same folder.
//! - No URL is ever written to disk.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use sha2::{Digest, Sha256};

use crate::{
    error::Error,
    sniff::{MediaType, SNIFF_LEN, sniff},
};

const INDEX: &str = "index";
const LOCK: &str = "lock";
const INDEX_HEADER: &str = "teno-image-index 2"; // Format tag: keeps the former name (ADR 0036).
const TMP_PREFIX: &str = ".tmp-";
/// Validators longer than this are not stored.
const MAX_VALIDATOR: usize = 256;
/// The log is compacted once it has this many lines more than twice the
/// live entries.
pub(crate) const COMPACT_SLACK: usize = 256;

/// A cache key: the hex SHA-256 of the normalised URL.
pub(crate) type Key = String;

pub(crate) fn key(normalised_url: &str) -> Key {
    hex(&Sha256::digest(normalised_url.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn is_key(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What the index knows about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub size: u64,
    /// Hex SHA-256 of the contents.
    pub sha256: String,
    pub media: MediaType,
    /// Seconds since the Unix epoch.
    pub accessed: u64,
    pub validated: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// A validator header worth keeping: short, printable ASCII, no tabs.
pub(crate) fn validator(v: Option<String>) -> Option<String> {
    v.filter(|v| {
        !v.is_empty() && v.len() <= MAX_VALIDATOR && v.bytes().all(|b| (0x20..0x7f).contains(&b))
    })
}

pub(crate) struct Cache {
    dir: PathBuf,
    entries: HashMap<Key, Entry>,
    /// The index, opened for appending.
    log: File,
    /// Lines in the log, header excluded.
    log_lines: usize,
    /// An append failed and may have left part of a line: the next append
    /// compacts first, so nothing is glued onto it.
    torn: bool,
    /// Test hook: the next append writes only this many bytes and fails.
    #[cfg(test)]
    tear_next: Option<usize>,
    /// Entries whose content hash was checked (or written) in this session.
    hashed: HashSet<Key>,
    /// Held for the cache's lifetime; the `flock` goes with it.
    _lock: File,
}

impl Cache {
    /// Opens or creates the cache under `dir`.
    ///
    /// # Errors
    ///
    /// [`Error::CacheInUse`] if another cache holds the folder, and
    /// [`Error::Io`] if it cannot be read or written.
    pub fn open(dir: &Path) -> Result<Self, Error> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // The folder may predate us with looser permissions.
        let meta = fs::metadata(dir)?;
        if meta.permissions().mode() & 0o777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::CacheInUse),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let mut entries = match fs::read(dir.join(INDEX)) {
            Ok(bytes) => replay(&bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e.into()),
        };
        sweep(dir, &mut entries)?;
        let log = write_log(dir, &entries)?;
        Ok(Self {
            dir: dir.to_owned(),
            log_lines: entries.len(),
            torn: false,
            #[cfg(test)]
            tear_next: None,
            entries,
            log,
            hashed: HashSet::new(),
            _lock: lock,
        })
    }

    pub fn dir(&self) -> PathBuf {
        self.dir.clone()
    }

    pub fn path(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.size).sum()
    }

    /// The entry for `key`, unchecked, and whether its hash still needs a
    /// check in this session: see [`check_file`].
    pub fn get(&self, key: &str) -> Option<(Entry, bool)> {
        self.entries
            .get(key)
            .map(|e| (e.clone(), !self.hashed.contains(key)))
    }

    /// Records that `key`'s file passed a full check.
    pub fn hashed(&mut self, key: &str) {
        if self.entries.contains_key(key) {
            self.hashed.insert(key.to_owned());
        }
    }

    /// Records an access.
    pub fn touch(&mut self, key: &str, now: u64) -> io::Result<()> {
        match self.entries.get_mut(key) {
            Some(e) if e.accessed != now => {
                e.accessed = now;
                self.append(&format!("touch\t{key}\t{now}\n"))
            }
            _ => Ok(()),
        }
    }

    /// Forces the log to disk.
    pub fn flush(&mut self) -> io::Result<()> {
        self.log.sync_data()
    }

    /// Marks `key` as checked with the server at `now`, keeping or
    /// updating its validators.
    pub fn revalidated(
        &mut self,
        key: &str,
        now: u64,
        etag: Option<String>,
        last_modified: Option<String>,
    ) -> io::Result<()> {
        let Some(e) = self.entries.get_mut(key) else {
            return Ok(());
        };
        e.validated = now;
        e.accessed = now;
        if let Some(v) = validator(etag) {
            e.etag = Some(v);
        }
        if let Some(v) = validator(last_modified) {
            e.last_modified = Some(v);
        }
        let line = put_line(key, e);
        self.append(&line)
    }

    /// Moves a finished, synced temporary file into place for `key`.
    pub fn commit(&mut self, key: &str, tmp: TempFile, entry: Entry) -> io::Result<()> {
        tmp.rename(&self.path(key))?;
        let line = put_line(key, &entry);
        self.entries.insert(key.to_owned(), entry);
        self.hashed.insert(key.to_owned());
        self.append(&line)
    }

    /// Removes `key`'s entry and file. Returns whether it was cached.
    pub fn remove(&mut self, key: &str) -> io::Result<bool> {
        let had = self.entries.remove(key).is_some();
        self.hashed.remove(key);
        match fs::remove_file(self.path(key)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if had {
            self.append(&format!("del\t{key}\n"))?;
        }
        Ok(had)
    }

    /// Deletes the least recently used files until the cache holds at
    /// most `max_bytes`, sparing `keep`. Returns the bytes freed.
    pub fn prune(&mut self, max_bytes: u64, keep: Option<&str>) -> io::Result<u64> {
        let mut total = self.total_bytes();
        let mut order: Vec<(u64, Key)> = self
            .entries
            .iter()
            .filter(|(k, _)| Some(k.as_str()) != keep)
            .map(|(k, e)| (e.accessed, k.clone()))
            .collect();
        order.sort();
        let mut freed = 0;
        for (_, k) in order {
            if total <= max_bytes {
                break;
            }
            let size = self.entries[&k].size;
            self.remove(&k)?;
            total -= size;
            freed += size;
        }
        Ok(freed)
    }

    /// Adds one line to the log, compacting it when it has grown.
    fn append(&mut self, line: &str) -> io::Result<()> {
        // The in-memory state already holds the change, so a compaction
        // also writes what the torn line was meant to say.
        if self.torn {
            self.compact()?;
        }
        if let Err(e) = self.write_line(line) {
            self.torn = true;
            return Err(e);
        }
        self.log_lines += 1;
        if self.log_lines > 2 * self.entries.len() + COMPACT_SLACK {
            self.compact()?;
        }
        Ok(())
    }

    /// One write on an `O_APPEND` file: a crash or a full disk tears at most
    /// this line.
    fn write_line(&mut self, line: &str) -> io::Result<()> {
        #[cfg(test)]
        if let Some(n) = self.tear_next.take() {
            self.log.write_all(&line.as_bytes()[..n])?;
            return Err(io::Error::other("append torn by a test"));
        }
        self.log.write_all(line.as_bytes())
    }

    /// Rewrites the log with one line per live entry.
    fn compact(&mut self) -> io::Result<()> {
        self.log = write_log(&self.dir, &self.entries)?;
        self.log_lines = self.entries.len();
        self.torn = false;
        Ok(())
    }

    #[cfg(test)]
    pub fn entry(&self, key: &str) -> Option<Entry> {
        self.entries.get(key).cloned()
    }
}

/// Drops index entries without a file, and files without an entry.
fn sweep(dir: &Path, entries: &mut HashMap<Key, Entry>) -> io::Result<()> {
    let mut on_disk = HashMap::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(TMP_PREFIX) {
            let _ = fs::remove_file(item.path());
        } else if is_key(name) {
            on_disk.insert(name.to_owned(), item.metadata()?.len());
        }
    }
    entries.retain(|k, e| on_disk.get(k).is_some_and(|len| *len == e.size));
    for k in on_disk.keys() {
        if !entries.contains_key(k) {
            let _ = fs::remove_file(dir.join(k));
        }
    }
    Ok(())
}

/// Writes a compact log atomically and opens it for appending.
fn write_log(dir: &Path, entries: &HashMap<Key, Entry>) -> io::Result<File> {
    let mut text = String::from(INDEX_HEADER);
    text.push('\n');
    let mut keys: Vec<_> = entries.keys().collect();
    keys.sort();
    for k in keys {
        text.push_str(&put_line(k, &entries[k]));
    }
    let mut tmp = TempFile::new(dir)?;
    tmp.file.write_all(text.as_bytes())?;
    tmp.sync()?;
    // Opened before the rename: if this fails, the old log is still in
    // place and still the one appended to.
    let log = open_append(&tmp.path)?;
    tmp.rename(&dir.join(INDEX))?;
    Ok(log)
}

#[cfg(test)]
thread_local! {
    /// Test hook: the next [`open_append`] on this thread fails.
    static FAIL_OPEN_APPEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn open_append(path: &Path) -> io::Result<File> {
    #[cfg(test)]
    if FAIL_OPEN_APPEND.with(|f| f.replace(false)) {
        return Err(io::Error::other("open failed for a test"));
    }
    OpenOptions::new().append(true).open(path)
}

fn put_line(k: &str, e: &Entry) -> String {
    format!(
        "put\t{k}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        e.size,
        e.sha256,
        e.media.mime(),
        e.accessed,
        e.validated,
        e.etag.as_deref().unwrap_or(""),
        e.last_modified.as_deref().unwrap_or(""),
    )
}

/// Replays the log. A file that is not a log (wrong header, not UTF-8)
/// reads as empty; a line that does not parse, or the unterminated last
/// line a crash can leave, is skipped. Skipped entries' files are then
/// swept.
pub(crate) fn replay(bytes: &[u8]) -> HashMap<Key, Entry> {
    let mut entries = HashMap::new();
    let mut lines = bytes.split_inclusive(|b| *b == b'\n');
    let header = format!("{INDEX_HEADER}\n");
    if lines.next() != Some(header.as_bytes()) {
        return entries;
    }
    for line in lines {
        let Some(line) = line.strip_suffix(b"\n") else {
            continue;
        };
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        let f: Vec<&str> = line.split('\t').collect();
        match f[..] {
            ["put", k, ..] => {
                if let Some(e) = parse_put(&f[2..]).filter(|_| is_key(k)) {
                    entries.insert(k.to_owned(), e);
                }
            }
            ["del", k] => {
                entries.remove(k);
            }
            ["touch", k, t] => {
                if let (Some(e), Ok(t)) = (entries.get_mut(k), t.parse()) {
                    e.accessed = t;
                }
            }
            _ => {}
        }
    }
    entries
}

fn parse_put(f: &[&str]) -> Option<Entry> {
    let [size, sha, media, accessed, validated, etag, lm] = f[..] else {
        return None;
    };
    if !is_key(sha) {
        return None;
    }
    Some(Entry {
        size: size.parse().ok()?,
        sha256: sha.to_owned(),
        media: MediaType::from_mime(media)?,
        accessed: accessed.parse().ok()?,
        validated: validated.parse().ok()?,
        etag: validator(Some(etag.to_owned())),
        last_modified: validator(Some(lm.to_owned())),
    })
}

/// Whether the file matches its entry: its size and first bytes always,
/// and its content hash when `full`. A full check reads the whole file, so
/// it runs without the cache lock.
pub(crate) fn check_file(path: &Path, entry: &Entry, full: bool) -> io::Result<bool> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if file.metadata()?.len() != entry.size {
        return Ok(false);
    }
    let mut head = [0; SNIFF_LEN];
    if file.read_exact(&mut head).is_err() || sniff(&head) != Some(entry.media) {
        return Ok(false);
    }
    if !full {
        return Ok(true);
    }
    let mut hasher = Sha256::new();
    hasher.update(head);
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()) == entry.sha256)
}

/// A file being written under a temporary name in the cache folder. It is
/// deleted on drop unless [`TempFile::rename`] moved it into place.
pub(crate) struct TempFile {
    pub file: File,
    path: PathBuf,
    done: bool,
}

impl TempFile {
    pub fn new(dir: &Path) -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("{TMP_PREFIX}{}-{n}", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => {
                    return Ok(Self {
                        file,
                        path,
                        done: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Flushes the contents to disk. Done before the cache lock is taken.
    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    /// Renames over `to`.
    fn rename(mut self, to: &Path) -> io::Result<()> {
        fs::rename(&self.path, to)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.done {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Streams a body into a temporary file with a size cap, hashing it and
/// checking its type from the first bytes.
pub(crate) struct Sink {
    pub tmp: TempFile,
    hasher: Sha256,
    head: Vec<u8>,
    pub len: u64,
}

impl Sink {
    pub fn new(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            tmp: TempFile::new(dir)?,
            hasher: Sha256::new(),
            head: Vec::with_capacity(SNIFF_LEN),
            len: 0,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.head.len() < SNIFF_LEN {
            let take = (SNIFF_LEN - self.head.len()).min(bytes.len());
            self.head.extend_from_slice(&bytes[..take]);
        }
        self.hasher.update(bytes);
        self.len += bytes.len() as u64;
        self.tmp.file.write_all(bytes)
    }

    /// The type, once enough bytes are in (or the body ended).
    pub fn head(&self) -> &[u8] {
        &self.head
    }

    pub fn media(&self) -> Option<MediaType> {
        sniff(&self.head)
    }

    pub fn finish(self) -> (TempFile, String) {
        (self.tmp, hex(&self.hasher.finalize()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    fn entry(size: u64) -> Entry {
        Entry {
            size,
            sha256: "0".repeat(64),
            media: MediaType::Png,
            accessed: 1000,
            validated: 1000,
            etag: Some("\"v1\"".into()),
            last_modified: None,
        }
    }

    /// Commits a file of `size` bytes under `name`'s key.
    fn add(cache: &mut Cache, name: &str, size: usize) -> Key {
        let k = key(name);
        let mut tmp = TempFile::new(&cache.dir()).unwrap();
        tmp.file.write_all(&vec![0; size]).unwrap();
        cache.commit(&k, tmp, entry(size as u64)).unwrap();
        k
    }

    #[test]
    fn after_a_torn_append_the_next_change_is_not_glued_onto_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = Cache::open(dir.path()).unwrap();
        let a = add(&mut cache, "a", 100);
        let b = add(&mut cache, "b", 100);
        // A full disk cuts the revalidation line inside its etag.
        cache.tear_next = Some(put_line(&a, &entry(100)).len() - 8);
        cache
            .revalidated(&a, 1000 + 8 * DAY, Some("\"v2\"".into()), None)
            .unwrap_err();
        cache.touch(&b, 4242).unwrap();
        drop(cache);
        let cache = Cache::open(dir.path()).unwrap();
        assert_eq!(cache.entry(&b).unwrap().accessed, 4242);
        let a = cache.entry(&a).unwrap();
        assert_eq!(a.validated, 1000 + 8 * DAY);
        assert_eq!(a.etag.as_deref(), Some("\"v2\""));
    }

    #[test]
    fn a_failed_compaction_keeps_appending_to_the_live_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = Cache::open(dir.path()).unwrap();
        let a = add(&mut cache, "a", 100);
        FAIL_OPEN_APPEND.with(|f| f.set(true));
        cache.compact().unwrap_err();
        cache.touch(&a, 777).unwrap();
        drop(cache);
        let cache = Cache::open(dir.path()).unwrap();
        assert_eq!(cache.entry(&a).unwrap().accessed, 777);
    }

    /// The tags in files written before the rename (ADR 0036): changing
    /// one makes every existing file unreadable.
    #[test]
    fn the_format_tags_keep_the_former_name() {
        assert_eq!(INDEX_HEADER, "teno-image-index 2"); // Format tag: keeps the former name (ADR 0036).
    }
}
