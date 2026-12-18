// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The disk side: one file per image, named by the SHA-256 of its URL, and
//! an index with each file's size, content hash, type, last access and
//! validators.
//!
//! - Files are written to a temporary name and renamed into place, so a
//!   reader never sees half a file; the index is replaced the same way.
//! - Files are 0600 and the directory 0700.
//! - A file whose size, hash or first bytes do not match the index is
//!   treated as missing.
//! - On open, files the index does not know (left by a crash between the
//!   rename and the index write) and stale temporary files are deleted.
//!   Only names this module creates are touched.
//! - No URL is ever written to disk.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use crate::sniff::{MediaType, SNIFF_LEN, sniff};

const INDEX: &str = "index";
const INDEX_HEADER: &str = "teno-image-index 1";
const TMP_PREFIX: &str = ".tmp-";
/// Validators longer than this are not stored.
const MAX_VALIDATOR: usize = 256;
/// How long access times may sit in memory before they are written.
const TOUCH_FLUSH: Duration = Duration::from_secs(60);

/// A cache key: the hex SHA-256 of the URL.
pub(crate) type Key = String;

pub(crate) fn key(url: &str) -> Key {
    hex(&Sha256::digest(url.as_bytes()))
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
    dirty: bool,
    flushed_at: Instant,
}

impl Cache {
    /// Opens or creates the cache under `dir`.
    pub fn open(dir: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // The folder may predate us with looser permissions.
        let meta = fs::metadata(dir)?;
        if meta.permissions().mode() & 0o777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let entries = match fs::read_to_string(dir.join(INDEX)) {
            Ok(text) => parse_index(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e),
        };
        let mut cache = Self {
            dir: dir.to_owned(),
            entries,
            dirty: false,
            flushed_at: Instant::now(),
        };
        cache.sweep()?;
        Ok(cache)
    }

    /// Drops index entries without a file, and files without an entry.
    fn sweep(&mut self) -> io::Result<()> {
        let mut on_disk = HashMap::new();
        for item in fs::read_dir(&self.dir)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(TMP_PREFIX) {
                let _ = fs::remove_file(item.path());
            } else if is_key(name) {
                on_disk.insert(name.to_owned(), item.metadata()?.len());
            }
        }
        let before = self.entries.len();
        self.entries
            .retain(|k, e| on_disk.get(k).is_some_and(|len| *len == e.size));
        for k in on_disk.keys() {
            if !self.entries.contains_key(k) {
                let _ = fs::remove_file(self.dir.join(k));
            }
        }
        if self.entries.len() != before {
            self.persist()?;
        }
        Ok(())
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

    /// The entry for `key`, unchecked: see [`check_file`].
    pub fn get(&self, key: &str) -> Option<Entry> {
        self.entries.get(key).cloned()
    }

    /// Records an access, written later (see [`Self::maybe_flush`]).
    pub fn touch(&mut self, key: &str, now: u64) -> io::Result<()> {
        if let Some(e) = self.entries.get_mut(key)
            && e.accessed != now
        {
            e.accessed = now;
            self.dirty = true;
        }
        self.maybe_flush()
    }

    fn maybe_flush(&mut self) -> io::Result<()> {
        if self.dirty && self.flushed_at.elapsed() >= TOUCH_FLUSH {
            self.persist()?;
        }
        Ok(())
    }

    /// Writes pending access times.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.dirty { self.persist() } else { Ok(()) }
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
        if let Some(e) = self.entries.get_mut(key) {
            e.validated = now;
            e.accessed = now;
            if let Some(v) = validator(etag) {
                e.etag = Some(v);
            }
            if let Some(v) = validator(last_modified) {
                e.last_modified = Some(v);
            }
        }
        self.persist()
    }

    /// Moves a finished temporary file into place for `key`.
    pub fn commit(&mut self, key: &str, tmp: TempFile, entry: Entry) -> io::Result<()> {
        tmp.persist(&self.path(key))?;
        self.entries.insert(key.to_owned(), entry);
        self.persist()
    }

    /// Removes `key`'s entry and file. Returns whether it was cached.
    pub fn remove(&mut self, key: &str) -> io::Result<bool> {
        let had = self.entries.remove(key).is_some();
        match fs::remove_file(self.path(key)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if had {
            self.persist()?;
        }
        Ok(had)
    }

    /// Deletes the least recently used files until the cache holds at
    /// most `max_bytes`, sparing `keep`. Returns the bytes freed.
    pub fn prune(&mut self, max_bytes: u64, keep: Option<&str>) -> io::Result<u64> {
        let mut total = self.total_bytes();
        if total <= max_bytes {
            return self.flush().map(|()| 0);
        }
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
            if let Some(e) = self.entries.remove(&k) {
                match fs::remove_file(self.path(&k)) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => {
                        self.entries.insert(k, e);
                        self.persist()?;
                        return Err(err);
                    }
                }
                total -= e.size;
                freed += e.size;
            }
        }
        self.persist()?;
        Ok(freed)
    }

    /// Replaces the index file atomically.
    fn persist(&mut self) -> io::Result<()> {
        let mut text = String::from(INDEX_HEADER);
        text.push('\n');
        let mut keys: Vec<_> = self.entries.keys().collect();
        keys.sort();
        for k in keys {
            let e = &self.entries[k];
            let _ = writeln!(
                text,
                "{k}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                e.size,
                e.sha256,
                e.media.mime(),
                e.accessed,
                e.validated,
                e.etag.as_deref().unwrap_or(""),
                e.last_modified.as_deref().unwrap_or(""),
            );
        }
        let mut tmp = TempFile::new(&self.dir)?;
        tmp.file.write_all(text.as_bytes())?;
        tmp.persist(&self.dir.join(INDEX))?;
        self.dirty = false;
        self.flushed_at = Instant::now();
        Ok(())
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// Lines that do not parse are dropped: their files are then swept.
fn parse_index(text: &str) -> HashMap<Key, Entry> {
    let mut lines = text.lines();
    if lines.next() != Some(INDEX_HEADER) {
        return HashMap::new();
    }
    lines
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            let [k, size, sha, media, accessed, validated, etag, lm] = f[..] else {
                return None;
            };
            if !is_key(k) || !is_key(sha) {
                return None;
            }
            let opt = |s: &str| (!s.is_empty()).then(|| s.to_owned());
            Some((
                k.to_owned(),
                Entry {
                    size: size.parse().ok()?,
                    sha256: sha.to_owned(),
                    media: MediaType::from_mime(media)?,
                    accessed: accessed.parse().ok()?,
                    validated: validated.parse().ok()?,
                    etag: opt(etag),
                    last_modified: opt(lm),
                },
            ))
        })
        .collect()
}

/// Whether the file matches its entry: size, then type, then hash. Reads
/// the whole file, so it runs without the cache lock.
pub(crate) fn check_file(path: &Path, entry: &Entry) -> io::Result<bool> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if file.metadata()?.len() != entry.size {
        return Ok(false);
    }
    let mut hasher = Sha256::new();
    let mut head = Vec::with_capacity(SNIFF_LEN);
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if head.len() < SNIFF_LEN {
            let take = (SNIFF_LEN - head.len()).min(n);
            head.extend_from_slice(&buf[..take]);
        }
        hasher.update(&buf[..n]);
    }
    Ok(sniff(&head) == Some(entry.media) && hex(&hasher.finalize()) == entry.sha256)
}

/// A file being written under a temporary name in the cache folder. It is
/// deleted on drop unless [`TempFile::persist`] moved it into place.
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

    /// Flushes to disk and renames over `to`.
    fn persist(mut self, to: &Path) -> io::Result<()> {
        self.file.sync_all()?;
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
