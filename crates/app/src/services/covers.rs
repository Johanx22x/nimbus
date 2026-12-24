// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cover images the tracker points to, downloaded through the `fetch`
//! crate into the app's cache folder: one [`fetch::Fetcher`] per app,
//! kept in the [`Covers`] global. The cover view (`crate::ui::cover`)
//! decodes the bytes off the UI thread and falls back to generated art
//! on any error.
//!
//! Resized copies are kept in a `thumbs` folder inside it
//! ([`crate::images::thumbs`]), under the same lock, and emptied with it.
//!
//! The fetcher locks its folder. A second instance that finds it locked
//! does not download covers at all and draws generated art instead: the
//! instance handoff makes a second window rare, and a cache of its own
//! would leave files behind that nothing cleans up.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{App, Global};
use tracker::{CoverImages, ImageUrl};

use crate::images::thumbs::{self, ThumbStore};

/// A copy of an image already on disk, found without any request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peeked {
    /// The file.
    pub path: PathBuf,
    /// The content hash of the file: it changes when the image does.
    pub version: String,
    /// Whether it is due a check with the server. It can be shown now;
    /// [`CoverFetch::fetch_fresh`] revalidates it.
    pub stale: bool,
}

/// What is known of a copy on disk without reading it: enough to tell
/// whether something made from it is current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// As [`Peeked::version`].
    pub version: String,
    /// As [`Peeked::stale`].
    pub stale: bool,
}

/// Downloaded bytes, and the version they are if it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The encoded image.
    pub bytes: Vec<u8>,
    /// The content hash, as in [`Peeked::version`].
    pub version: Option<String>,
}

/// Downloads one cover. Blocking: the image cache calls it off the UI
/// thread. Returns why it failed, for the log.
pub trait CoverFetch: Send + Sync {
    /// The encoded bytes of the image at `url`.
    ///
    /// # Errors
    ///
    /// Why the download or the cache failed.
    fn fetch(&self, url: &ImageUrl) -> Result<Vec<u8>, String>;

    /// How many times the cache was emptied so far. A request notes it
    /// when it is made, and passes it to [`CoverFetch::fetch_since`].
    fn generation(&self) -> u64 {
        0
    }

    /// [`CoverFetch::fetch`] for a request made at `generation`: if the
    /// cache was emptied since, even before the download started (a load
    /// that waited in a queue), nothing is kept or returned.
    ///
    /// # Errors
    ///
    /// As [`CoverFetch::fetch`], and when the cache was emptied since.
    fn fetch_since(&self, url: &ImageUrl, generation: u64) -> Result<Vec<u8>, String> {
        let _ = generation;
        self.fetch(url)
    }

    /// The copy of `url` already on disk, without any request and without
    /// waiting for a download under way; `None` when there is none, or the
    /// cache was emptied since `generation`. Blocking (it reads the
    /// disk), but never on the network. The default keeps nothing.
    fn cached(&self, url: &ImageUrl, generation: u64) -> Option<Peeked> {
        let _ = (url, generation);
        None
    }

    /// The version of the copy of `url` on disk, as [`CoverFetch::cached`]
    /// gives it, but without reading the file: only for telling whether a
    /// resized copy made from it is current. The default looks it up with
    /// [`CoverFetch::cached`].
    fn version(&self, url: &ImageUrl, generation: u64) -> Option<Version> {
        self.cached(url, generation).map(|p| Version {
            version: p.version,
            stale: p.stale,
        })
    }

    /// The average colour of the resized copy kept under the image cache
    /// key `key`, if the folder of resized copies is open and holds one.
    /// No disk access, so the UI thread may ask. The default keeps none.
    fn tone(&self, key: &str) -> Option<[u8; 3]> {
        let _ = key;
        None
    }

    /// [`CoverFetch::fetch_since`], with the version of what it returns
    /// when it is known. The default does not know it.
    ///
    /// # Errors
    ///
    /// As [`CoverFetch::fetch_since`].
    fn fetch_fresh(&self, url: &ImageUrl, generation: u64) -> Result<Fetched, String> {
        self.fetch_since(url, generation).map(|bytes| Fetched {
            bytes,
            version: None,
        })
    }

    /// Where resized copies are kept, if anywhere. The default keeps none.
    fn thumbs(&self) -> Option<&ThumbStore> {
        None
    }

    /// Deletes every cover kept on disk. Blocking. The default keeps
    /// nothing, so it has nothing to delete.
    ///
    /// # Errors
    ///
    /// Why the cache could not be emptied.
    fn clear(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The real downloads: through the fetcher's disk cache.
pub struct DiskCovers {
    fetcher: fetch::Fetcher,
    /// The folder of resized copies, opened on first use: listing and
    /// pruning it is disk work, done by the first image job off the UI
    /// thread rather than at startup. `None` inside if it cannot be opened.
    thumbs_dir: PathBuf,
    thumbs: std::sync::OnceLock<Option<ThumbStore>>,
    /// Counts the times the cache was emptied, so a download that was
    /// under way during one is not kept.
    generation: AtomicU64,
}

/// Why reading a cover failed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReadError {
    /// The cached file was gone when it was opened.
    Missing,
    /// Anything else: the download, the server's answer, the disk.
    Other(String),
}

impl DiskCovers {
    fn new(fetcher: fetch::Fetcher, thumbs_dir: PathBuf) -> Self {
        Self {
            fetcher,
            thumbs_dir,
            thumbs: std::sync::OnceLock::new(),
            generation: AtomicU64::new(0),
        }
    }

    fn read(&self, url: &ImageUrl) -> Result<Fetched, ReadError> {
        let image = self
            .fetcher
            .fetch(url.as_str())
            .map_err(|e| ReadError::Other(e.to_string()))?;
        Ok(Fetched {
            bytes: read_file(&image.path)?,
            version: Some(image.sha256),
        })
    }
}

/// The bytes of a cached cover, within the download cap.
fn read_file(path: &Path) -> Result<Vec<u8>, ReadError> {
    use crate::images::decode::DecodeError;
    if !path.exists() {
        return Err(ReadError::Missing);
    }
    crate::images::read_capped(path, fetch::DEFAULT_MAX_BODY).map_err(|e| match e {
        DecodeError::TooLarge => ReadError::Other("the cached cover is too large".into()),
        // Gone between the check and the read: a prune.
        DecodeError::Invalid(_) if !path.exists() => ReadError::Missing,
        other => ReadError::Other(other.to_string()),
    })
}

/// Runs `fetch` for a request made at generation `asked`, and drops
/// what it got if the cache was emptied since: the download landed in
/// the cache after the clear, so `remove` takes it out again, and the
/// caller gets nothing it could show. A request made before a clear is
/// not even downloaded.
fn unless_cleared<T>(
    generation: &AtomicU64,
    asked: u64,
    fetch: impl FnOnce() -> Result<T, String>,
    remove: impl FnOnce(),
) -> Result<T, String> {
    const CLEARED: &str = "the cover cache was emptied after the cover was asked for";
    if generation.load(Ordering::SeqCst) != asked {
        return Err(CLEARED.into());
    }
    let got = fetch();
    if generation.load(Ordering::SeqCst) == asked {
        got
    } else {
        remove();
        Err(CLEARED.into())
    }
}

/// Runs `read`, once more only if the cached file was missing: a prune
/// may remove it between the fetch and the read, and the next fetch
/// downloads it again. A refusal, an error status or a timeout is not
/// tried again.
fn retry_missing<T>(mut read: impl FnMut() -> Result<T, ReadError>) -> Result<T, String> {
    let first = match read() {
        Err(ReadError::Missing) => read(),
        other => other,
    };
    first.map_err(|e| match e {
        ReadError::Missing => "the cached cover disappeared".to_owned(),
        ReadError::Other(why) => why,
    })
}

impl CoverFetch for DiskCovers {
    fn fetch(&self, url: &ImageUrl) -> Result<Vec<u8>, String> {
        self.fetch_since(url, self.generation())
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn fetch_since(&self, url: &ImageUrl, generation: u64) -> Result<Vec<u8>, String> {
        self.fetch_fresh(url, generation).map(|f| f.bytes)
    }

    fn cached(&self, url: &ImageUrl, generation: u64) -> Option<Peeked> {
        if self.generation() != generation {
            return None;
        }
        match self.fetcher.cached(url.as_str()) {
            Ok(found) => found.map(|c| Peeked {
                path: c.image.path,
                version: c.image.sha256,
                stale: c.stale,
            }),
            Err(e) => {
                tracing::debug!("cannot look up a cached cover: {e}");
                None
            }
        }
    }

    fn version(&self, url: &ImageUrl, generation: u64) -> Option<Version> {
        if self.generation() != generation {
            return None;
        }
        match self.fetcher.peek(url.as_str()) {
            Ok(found) => found.map(|p| Version {
                version: p.sha256,
                stale: p.stale,
            }),
            Err(e) => {
                tracing::debug!("cannot look up a cached cover: {e}");
                None
            }
        }
    }

    fn tone(&self, key: &str) -> Option<[u8; 3]> {
        // Never opens the folder: that is disk work, left to the jobs.
        self.thumbs.get()?.as_ref()?.tone(key)
    }

    fn thumbs(&self) -> Option<&ThumbStore> {
        self.thumbs
            .get_or_init(|| {
                ThumbStore::open(&self.thumbs_dir, thumbs::DEFAULT_BUDGET)
                    .inspect_err(|e| tracing::warn!("cannot open the thumbnail folder: {e}"))
                    .ok()
            })
            .as_ref()
    }

    fn fetch_fresh(&self, url: &ImageUrl, generation: u64) -> Result<Fetched, String> {
        unless_cleared(
            &self.generation,
            generation,
            || retry_missing(|| self.read(url)),
            || {
                if let Err(e) = self.fetcher.remove(url.as_str()) {
                    tracing::warn!("cannot remove a cover kept after the cache was emptied: {e}");
                }
            },
        )
    }

    /// Counts the clear first, so a download finishing at any point after
    /// it starts is removed, by the prune or by the check after each download.
    fn clear(&self) -> Result<(), String> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(thumbs) = self.thumbs() {
            thumbs.clear().map_err(|e| e.to_string())?;
        }
        self.fetcher.prune(0).map(drop).map_err(|e| e.to_string())
    }
}

impl Drop for DiskCovers {
    fn drop(&mut self) {
        if let Err(e) = self.fetcher.flush() {
            tracing::warn!("cannot save the cover cache index: {e}");
        }
    }
}

/// How tracker covers are drawn in this instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverMode {
    /// Downloaded and cached on disk.
    Disk,
    /// Not downloaded: another instance holds the cache folder.
    GeneratedCacheInUse,
    /// Not downloaded: the cache folder cannot be used, or there is none.
    GeneratedNoCache,
}

/// The cover downloader of the app, as a GPUI global. Without it, every
/// tracker cover is generated art.
#[derive(Clone)]
pub struct Covers {
    fetch: Option<Arc<dyn CoverFetch>>,
    mode: CoverMode,
}

impl Global for Covers {}

impl Covers {
    /// Opens the cover cache in `dir`, allowing images from `hosts`.
    #[must_use]
    pub fn open(dir: &Path, hosts: &[&str]) -> Self {
        match fetch::Fetcher::new(dir, fetch::Limits::new(hosts.iter().copied())) {
            // The thumbnails are used only once the fetcher holds the
            // folder's lock.
            Ok(f) => Self {
                fetch: Some(Arc::new(DiskCovers::new(f, dir.join("thumbs")))),
                mode: CoverMode::Disk,
            },
            Err(fetch::Error::CacheInUse) => {
                tracing::warn!(
                    "another instance holds the cover cache: tracker covers are generated art here"
                );
                Self::without(CoverMode::GeneratedCacheInUse)
            }
            Err(e) => {
                tracing::warn!("cannot open the cover cache: {e}");
                Self::without(CoverMode::GeneratedNoCache)
            }
        }
    }

    /// The app's cache folder for covers, if there is one.
    #[must_use]
    pub fn default_dir() -> Option<std::path::PathBuf> {
        platform::dirs::AppDirs::new(domain::product::BINARY, domain::product::NAME)
            .map(|d| d.cache.join("covers"))
    }

    /// No downloads, for `mode`.
    #[must_use]
    pub fn without(mode: CoverMode) -> Self {
        Self { fetch: None, mode }
    }

    /// Downloads through `fetch`, for tests.
    #[must_use]
    pub fn with(fetch: Arc<dyn CoverFetch>) -> Self {
        Self {
            fetch: Some(fetch),
            mode: CoverMode::Disk,
        }
    }

    /// How covers are drawn.
    #[must_use]
    pub fn mode(&self) -> CoverMode {
        self.mode
    }

    /// The downloader in use, if any.
    #[must_use]
    pub fn get(cx: &App) -> Option<Arc<dyn CoverFetch>> {
        cx.try_global::<Self>().and_then(|c| c.fetch.clone())
    }
}

/// The cover to show at the size of the app's cards and detail page:
/// the largest the tracker sent.
#[must_use]
pub fn best(cover: &CoverImages) -> Option<ImageUrl> {
    cover
        .extra_large
        .clone()
        .or_else(|| cover.large.clone())
        .or_else(|| cover.medium.clone())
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
    fn a_second_instance_without_the_cache_lock_draws_generated_art() {
        let dir = tempfile::tempdir().unwrap();
        let first = Covers::open(dir.path(), &["img.example.test"]);
        assert_eq!(first.mode(), CoverMode::Disk);
        assert!(first.fetch.is_some());
        // The lock is not inherited by programs this process runs. Read
        // from /proc, so checked on Linux; std's handles are never
        // inherited on Windows.
        #[cfg(target_os = "linux")]
        {
            let flags = fd_flags(&dir.path().join("lock")).expect("the lock is open");
            assert_ne!(flags & O_CLOEXEC, 0, "flags {flags:o}");
        }
        let second = Covers::open(dir.path(), &["img.example.test"]);
        assert_eq!(second.mode(), CoverMode::GeneratedCacheInUse);
        assert!(second.fetch.is_none());
        drop(first);
        // Another test may be starting a program: between its fork and
        // exec the child holds a copy of every descriptor, the lock's
        // included, so allow it a moment.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let third = loop {
            let c = Covers::open(dir.path(), &["img.example.test"]);
            if c.mode() == CoverMode::Disk || std::time::Instant::now() > deadline {
                break c;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(third.mode(), CoverMode::Disk, "the lock goes with it");
    }

    #[test]
    fn a_download_under_way_while_the_cache_is_emptied_is_not_kept() {
        let generation = AtomicU64::new(0);
        let removed = std::cell::Cell::new(false);
        let got = unless_cleared(
            &generation,
            0,
            || {
                // The cache is emptied while the image downloads.
                generation.fetch_add(1, Ordering::SeqCst);
                Ok(vec![1])
            },
            || removed.set(true),
        );
        assert!(got.is_err(), "{got:?}");
        assert!(removed.get(), "taken out of the cache again");

        removed.set(false);
        let got = unless_cleared(&generation, 1, || Ok(vec![2]), || removed.set(true));
        assert_eq!(got, Ok(vec![2]));
        assert!(!removed.get());

        // Asked for before the clear, downloaded after: not downloaded.
        let fetched = std::cell::Cell::new(false);
        let got = unless_cleared(
            &generation,
            0,
            || {
                fetched.set(true);
                Ok(vec![3])
            },
            || removed.set(true),
        );
        assert!(got.is_err());
        assert!(!fetched.get(), "a queued load of an earlier request");
    }

    #[test]
    fn emptying_the_disk_cache_counts_and_empties_it() {
        let dir = tempfile::tempdir().unwrap();
        let fetcher =
            fetch::Fetcher::new(dir.path(), fetch::Limits::new(["img.example.test"])).unwrap();
        let thumbs_dir = dir.path().join("thumbs");
        ThumbStore::open(&thumbs_dir, thumbs::DEFAULT_BUDGET)
            .unwrap()
            .put("cover", "v1", &image::RgbaImage::new(2, 2))
            .unwrap();
        let covers = DiskCovers::new(fetcher, thumbs_dir);
        assert!(covers.thumbs.get().is_none(), "not opened until used");
        covers.clear().unwrap();
        assert_eq!(covers.generation.load(Ordering::SeqCst), 1);
        assert_eq!(covers.fetcher.cached_bytes(), 0);
        assert_eq!(covers.thumbs().unwrap().used_bytes(), 0, "thumbnails too");
    }

    #[test]
    fn only_a_missing_cached_file_is_read_again() {
        let calls = std::cell::Cell::new(0);
        let missing_once = retry_missing(|| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(ReadError::Missing)
            } else {
                Ok(vec![1])
            }
        });
        assert_eq!(missing_once, Ok(vec![1]));
        assert_eq!(calls.get(), 2);

        calls.set(0);
        let refused: Result<Vec<u8>, _> = retry_missing(|| {
            calls.set(calls.get() + 1);
            Err(ReadError::Other("the image server answered 404".into()))
        });
        assert_eq!(refused, Err("the image server answered 404".into()));
        assert_eq!(calls.get(), 1, "a 404 is not asked again");
    }

    #[test]
    fn a_cover_off_the_allowlist_fails_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let covers = Covers::open(dir.path(), &["img.example.test"]);
        let url = ImageUrl::parse(
            "https://elsewhere.example.test/a.png",
            &["elsewhere.example.test"],
        )
        .unwrap();
        let err = covers.fetch.unwrap().fetch(&url).unwrap_err();
        assert!(err.contains("not allowed"), "{err}");
    }

    #[test]
    fn the_largest_cover_is_picked() {
        let host = ["img.example.test"];
        let url = |p: &str| ImageUrl::parse(&format!("https://img.example.test/{p}"), &host);
        let all = CoverImages {
            extra_large: url("xl.png"),
            large: url("l.png"),
            medium: url("m.png"),
            color: None,
        };
        assert_eq!(best(&all), url("xl.png"));
        let small = CoverImages {
            medium: url("m.png"),
            ..CoverImages::default()
        };
        assert_eq!(best(&small), url("m.png"));
        assert_eq!(best(&CoverImages::default()), None);
    }
}
