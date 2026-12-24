// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The policy: redirects, limits, revalidation, offline, and one download
//! per URL at a time.

use std::{
    collections::HashMap,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    Limits, MAX_REDIRECTS,
    cache::{self, Cache, Entry, Key, Sink, TempFile, validator},
    error::{Error, Result},
    sniff::{MediaType, SNIFF_LEN},
    transport::{self, Request, Response, Transport, Ureq},
    url::{self, Target},
};

/// A cached image on disk.
///
/// The file may be deleted later by [`Fetcher::prune`] or
/// [`Fetcher::remove`]; a reader that gets `NotFound` should fetch again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedImage {
    /// The file, inside the cache folder.
    pub path: PathBuf,
    /// The type, from the file's first bytes.
    pub media_type: MediaType,
    /// The SHA-256 of the file, in lowercase hex: changes when the server
    /// sends a different image, so derived copies (such as thumbnails) can
    /// tell they are out of date.
    pub sha256: String,
}

/// A copy already on disk, found by [`Fetcher::cached`] without any
/// request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cached {
    /// The copy.
    pub image: CachedImage,
    /// Whether it is older than [`Limits::revalidate_after`]: show it, and
    /// call [`Fetcher::fetch`] off the critical path to revalidate it.
    pub stale: bool,
}

/// What the index says of a copy on disk, found by [`Fetcher::peek`]
/// without opening its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peek {
    /// The SHA-256 the file had when it was stored, as
    /// [`CachedImage::sha256`].
    pub sha256: String,
    /// As [`Cached::stale`].
    pub stale: bool,
}

/// Wall-clock seconds, injectable so tests can move a week ahead.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> u64;
}

struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

/// Downloads and caches images. Share it between worker threads with an
/// [`Arc`]: every method takes `&self`.
///
/// One `Fetcher` per cache folder at a time, enforced with a lock file:
/// the index is kept in memory and appended to as it changes, so a second
/// one, in this process or another, gets [`Error::CacheInUse`].
pub struct Fetcher {
    limits: Limits,
    transport: Box<dyn Transport>,
    clock: Box<dyn Clock>,
    /// `https`, except in tests against the plain local server.
    scheme: &'static str,
    cache: Mutex<Cache>,
    /// One lock per URL being fetched, so a second caller waits for the
    /// first and then reads its result from the cache.
    inflight: Mutex<HashMap<Key, Arc<Mutex<()>>>>,
}

/// A download that finished, before it is committed.
struct Received {
    tmp: TempFile,
    sha256: String,
    size: u64,
    media: MediaType,
    etag: Option<String>,
    last_modified: Option<String>,
}

enum Downloaded {
    Fresh(Received),
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

impl Fetcher {
    /// Opens the cache under `cache_dir`, creating it (0700) if needed.
    /// The app passes `$XDG_CACHE_HOME/nimbus/images`.
    ///
    /// # Errors
    ///
    /// [`Error::CacheInUse`] if another `Fetcher` holds the folder, and
    /// [`Error::Io`] if the folder or its index cannot be read or written.
    pub fn new(cache_dir: &Path, limits: Limits) -> Result<Self> {
        let transport = Ureq::new(&limits);
        Self::with_parts(
            cache_dir,
            limits,
            Box::new(transport),
            Box::new(SystemClock),
        )
    }

    pub(crate) fn with_parts(
        cache_dir: &Path,
        limits: Limits,
        transport: Box<dyn Transport>,
        clock: Box<dyn Clock>,
    ) -> Result<Self> {
        Ok(Self {
            cache: Mutex::new(Cache::open(cache_dir)?),
            limits,
            transport,
            clock,
            scheme: url::HTTPS,
            inflight: Mutex::new(HashMap::new()),
        })
    }

    /// Accepts plain `http` URLs, for tests against the local server.
    #[cfg(test)]
    pub(crate) fn plain_http(mut self) -> Self {
        self.scheme = "http";
        self
    }

    /// Returns a cached copy of the image at `url`, downloading it if it is
    /// missing or damaged, and revalidating it if it is older than
    /// [`Limits::revalidate_after`]. Blocking.
    ///
    /// When the server cannot be reached, a cached copy is returned however
    /// old it is.
    ///
    /// # Errors
    ///
    /// - [`Error::InvalidUrl`], [`Error::NotHttps`],
    ///   [`Error::HostNotAllowed`]: refused before any request;
    /// - [`Error::Offline`]: no network and nothing cached;
    /// - [`Error::RedirectToOtherHost`], [`Error::TooManyRedirects`],
    ///   [`Error::BadRedirect`], [`Error::Status`], [`Error::TooLarge`],
    ///   [`Error::LengthMismatch`], [`Error::UnsupportedType`],
    ///   [`Error::Timeout`], [`Error::Transport`]: the download failed and
    ///   nothing is cached;
    /// - [`Error::Io`]: the cache folder failed.
    pub fn fetch(&self, url: &str) -> Result<CachedImage> {
        let target = url::check(url, &self.limits.allowed_hosts, self.scheme)?;
        let key = cache::key(&target.url);
        let claim = self.claim(&key);
        let _turn = claim.slot.lock().unwrap_or_else(PoisonError::into_inner);
        self.fetch_claimed(&target, &key)
    }

    /// The copy of `url` already on disk, without any request: the first
    /// half of stale-while-revalidate. `Ok(None)` when nothing is cached,
    /// the copy is damaged (it is removed), or a fetch of the same URL is
    /// under way right now (call [`Fetcher::fetch`], which waits for it).
    /// Never blocks on the network. Counts as a use for pruning: a copy
    /// shown through something derived from it (a thumbnail) is in use.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidUrl`], [`Error::NotHttps`] and
    /// [`Error::HostNotAllowed`] as for [`Fetcher::fetch`], and
    /// [`Error::Io`] if the cache folder fails.
    pub fn cached(&self, url: &str) -> Result<Option<Cached>> {
        let target = url::check(url, &self.limits.allowed_hosts, self.scheme)?;
        let key = cache::key(&target.url);
        let claim = self.claim(&key);
        // A fetch of this URL holds the claim while it downloads; waiting
        // for it would put the network back on this path.
        let Ok(_turn) = claim.slot.try_lock() else {
            return Ok(None);
        };
        let Some(entry) = self.verified(&key)? else {
            return Ok(None);
        };
        let now = self.clock.now();
        self.cache().touch(&key, now)?;
        let age = now.saturating_sub(entry.validated);
        Ok(Some(Cached {
            stale: age >= self.limits.revalidate_after.as_secs(),
            image: self.image(&key, &entry),
        }))
    }

    /// What the index says of the copy of `url` on disk, without opening
    /// its file: whether there is one, the content hash it was stored
    /// with and whether it is due a check with the server. For telling
    /// whether something derived from the copy, such as a thumbnail, is
    /// still current; the file itself is not checked, so read it through
    /// [`Fetcher::cached`] or [`Fetcher::fetch`]. `Ok(None)` as for
    /// [`Fetcher::cached`], damage aside. Never blocks on the network or
    /// reads a file; counts as a use for pruning.
    ///
    /// # Errors
    ///
    /// As [`Fetcher::cached`].
    pub fn peek(&self, url: &str) -> Result<Option<Peek>> {
        let target = url::check(url, &self.limits.allowed_hosts, self.scheme)?;
        let key = cache::key(&target.url);
        let claim = self.claim(&key);
        let Ok(_turn) = claim.slot.try_lock() else {
            return Ok(None);
        };
        let now = self.clock.now();
        let mut cache = self.cache();
        let Some((entry, _)) = cache.get(&key) else {
            return Ok(None);
        };
        cache.touch(&key, now)?;
        Ok(Some(Peek {
            stale: now.saturating_sub(entry.validated) >= self.limits.revalidate_after.as_secs(),
            sha256: entry.sha256,
        }))
    }

    fn fetch_claimed(&self, target: &Target, key: &str) -> Result<CachedImage> {
        let now = self.clock.now();
        let cached = self.verified(key)?;
        let Some(entry) = cached else {
            return match self.download(target, None)? {
                Downloaded::Fresh(r) => self.store(key, r, now),
                Downloaded::NotModified { .. } => Err(Error::Status(304)),
            };
        };
        let image = self.image(key, &entry);
        if now.saturating_sub(entry.validated) < self.limits.revalidate_after.as_secs() {
            self.cache().touch(key, now)?;
            return Ok(image);
        }
        match self.download(target, Some(&entry)) {
            Ok(Downloaded::NotModified {
                etag,
                last_modified,
            }) => {
                self.cache().revalidated(key, now, etag, last_modified)?;
                Ok(image)
            }
            Ok(Downloaded::Fresh(r)) => self.store(key, r, now),
            Err(e) if e.is_network() || matches!(e, Error::Io(_)) => {
                // Our side failed, not the copy: try again next time and
                // serve what we have now.
                self.cache().touch(key, now)?;
                Ok(image)
            }
            Err(_) => {
                // The server answered, with something unusable: keep the
                // copy and do not ask again until the next period.
                self.cache().revalidated(key, now, None, None)?;
                Ok(image)
            }
        }
    }

    /// Deletes the least recently used images until the cache holds at
    /// most `max_bytes`. Returns the bytes freed.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a file or the index cannot be written.
    pub fn prune(&self, max_bytes: u64) -> Result<u64> {
        Ok(self.cache().prune(max_bytes, None)?)
    }

    /// Deletes the cached copy of `url`, waiting for a fetch of the same URL
    /// that is under way. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file or the index cannot be written.
    pub fn remove(&self, url: &str) -> Result<bool> {
        let key = cache::key(&url::normalise(url, self.scheme));
        let claim = self.claim(&key);
        let _turn = claim.slot.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(self.cache().remove(&key)?)
    }

    /// The bytes the cache holds now.
    pub fn cached_bytes(&self) -> u64 {
        self.cache().total_bytes()
    }

    /// Forces the index to disk. Changes are written as they happen but not
    /// synced, so a power cut can lose the last few; call this on exit.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the index cannot be synced.
    pub fn flush(&self) -> Result<()> {
        Ok(self.cache().flush()?)
    }

    /// The entry for `key` if its file is intact; a damaged one is removed.
    /// Size and type are checked on every hit, the content hash on the
    /// first hit after open. The caller holds the URL's claim, so no
    /// download can replace the file meanwhile; a concurrent prune only
    /// makes it missing.
    fn verified(&self, key: &str) -> Result<Option<Entry>> {
        let (entry, full, path) = {
            let cache = self.cache();
            let Some((entry, full)) = cache.get(key) else {
                return Ok(None);
            };
            (entry, full, cache.path(key))
        };
        if cache::check_file(&path, &entry, full)? {
            if full {
                self.cache().hashed(key);
            }
            Ok(Some(entry))
        } else {
            self.cache().remove(key)?;
            Ok(None)
        }
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn image(&self, key: &str, entry: &Entry) -> CachedImage {
        CachedImage {
            path: self.cache().path(key),
            media_type: entry.media,
            sha256: entry.sha256.clone(),
        }
    }

    fn claim(&self, key: &str) -> Claim<'_> {
        let slot = self
            .inflight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default()
            .clone();
        Claim {
            map: &self.inflight,
            key: key.to_owned(),
            slot,
        }
    }

    /// GETs `origin`, following redirects on the same host, all within
    /// [`Limits::total_timeout`].
    fn download(&self, origin: &Target, entry: Option<&Entry>) -> Result<Downloaded> {
        // A total timeout too large for an `Instant` means no deadline.
        let deadline = Instant::now().checked_add(self.limits.total_timeout);
        let mut current = origin.clone();
        let mut redirects = 0;
        loop {
            let resp = self.transport.get(&Request {
                url: &current.url,
                deadline,
                if_none_match: entry.and_then(|e| e.etag.as_deref()),
                if_modified_since: entry.and_then(|e| e.last_modified.as_deref()),
            })?;
            match resp.status {
                301 | 302 | 303 | 307 | 308 => {
                    if redirects == MAX_REDIRECTS {
                        return Err(Error::TooManyRedirects);
                    }
                    redirects += 1;
                    let location = resp.location.ok_or(Error::BadRedirect)?;
                    current = url::follow(
                        &location,
                        &current,
                        origin,
                        &self.limits.allowed_hosts,
                        self.scheme,
                    )?;
                }
                304 if entry.is_some() => {
                    return Ok(Downloaded::NotModified {
                        etag: resp.etag,
                        last_modified: resp.last_modified,
                    });
                }
                200 => return self.receive(resp, deadline).map(Downloaded::Fresh),
                status => return Err(Error::Status(status)),
            }
        }
    }

    /// Streams a 200 body into a temporary file within the limits, and
    /// syncs it, before the cache lock is taken to commit it.
    fn receive(&self, mut resp: Response, deadline: Option<Instant>) -> Result<Received> {
        let max = self.limits.max_body;
        // A declared length over the cap is refused at once; a smaller one
        // is not believed, the counter below decides.
        if resp.content_length.is_some_and(|n| n > max) {
            return Err(Error::TooLarge { limit: max });
        }
        let dir = self.cache().dir();
        let mut sink = Sink::new(&dir)?;
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = match resp.body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(transport::io_error(&e)),
            };
            if sink.len + n as u64 > max {
                return Err(Error::TooLarge { limit: max });
            }
            sink.write(&buf[..n])?;
            if sink.head().len() >= SNIFF_LEN && sink.media().is_none() {
                return Err(Error::UnsupportedType);
            }
            // The transport enforces the deadline too; this catches a
            // transport that does not.
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Error::Timeout);
            }
        }
        if resp.content_length.is_some_and(|n| n != sink.len) {
            return Err(Error::LengthMismatch);
        }
        // No real image is shorter than the sniff window.
        if sink.head().len() < SNIFF_LEN {
            return Err(Error::UnsupportedType);
        }
        let media = sink.media().ok_or(Error::UnsupportedType)?;
        let size = sink.len;
        let (tmp, sha256) = sink.finish();
        tmp.sync()?;
        Ok(Received {
            tmp,
            sha256,
            size,
            media,
            etag: validator(resp.etag),
            last_modified: validator(resp.last_modified),
        })
    }

    fn store(&self, key: &str, r: Received, now: u64) -> Result<CachedImage> {
        let sha256 = r.sha256.clone();
        let entry = Entry {
            size: r.size,
            sha256: r.sha256,
            media: r.media,
            accessed: now,
            validated: now,
            etag: r.etag,
            last_modified: r.last_modified,
        };
        let mut cache = self.cache();
        cache.commit(key, r.tmp, entry)?;
        if cache.total_bytes() > self.limits.cache_budget {
            cache.prune(self.limits.cache_budget, Some(key))?;
        }
        Ok(CachedImage {
            path: cache.path(key),
            media_type: r.media,
            sha256,
        })
    }

    #[cfg(test)]
    pub(crate) fn entry(&self, url: &str) -> Option<Entry> {
        self.cache()
            .entry(&cache::key(&url::normalise(url, self.scheme)))
    }
}

/// A caller's place in line for one URL; the map entry goes when the last
/// caller leaves.
struct Claim<'a> {
    map: &'a Mutex<HashMap<Key, Arc<Mutex<()>>>>,
    key: Key,
    slot: Arc<Mutex<()>>,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        // The map holds one reference and this claim another.
        if Arc::strong_count(&self.slot) == 2 {
            map.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests;
