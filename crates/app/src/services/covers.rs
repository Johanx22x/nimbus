// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cover images the tracker points to, downloaded through the `fetch`
//! crate into the app's cache folder: one [`fetch::Fetcher`] per app,
//! kept in the [`Covers`] global. The cover view (`crate::ui::cover`)
//! decodes the bytes off the UI thread and falls back to generated art
//! on any error.
//!
//! The fetcher locks its folder. A second instance that finds it locked
//! does not download covers at all and draws generated art instead: the
//! instance handoff makes a second window rare, and a cache of its own
//! would leave files behind that nothing cleans up.

use std::{io::Read as _, path::Path, sync::Arc};

use gpui::{App, Global};
use tracker::{CoverImages, ImageUrl};

/// Downloads one cover. Blocking: the image cache calls it off the UI
/// thread. Returns why it failed, for the log.
pub trait CoverFetch: Send + Sync {
    /// The encoded bytes of the image at `url`.
    ///
    /// # Errors
    ///
    /// Why the download or the cache failed.
    fn fetch(&self, url: &ImageUrl) -> Result<Vec<u8>, String>;
}

/// The real downloads: through the fetcher's disk cache.
pub struct DiskCovers(fetch::Fetcher);

impl DiskCovers {
    fn read(&self, url: &ImageUrl) -> Result<Vec<u8>, String> {
        let image = self.0.fetch(url.as_str()).map_err(|e| e.to_string())?;
        let file = std::fs::File::open(&image.path).map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(fetch::DEFAULT_MAX_BODY + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > fetch::DEFAULT_MAX_BODY {
            return Err("the cached cover is too large".into());
        }
        Ok(bytes)
    }
}

impl CoverFetch for DiskCovers {
    fn fetch(&self, url: &ImageUrl) -> Result<Vec<u8>, String> {
        match self.read(url) {
            // A prune may remove the file between the fetch and the read:
            // the next fetch downloads it again.
            Err(_) => self.read(url),
            ok => ok,
        }
    }
}

impl Drop for DiskCovers {
    fn drop(&mut self) {
        if let Err(e) = self.0.flush() {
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
            Ok(f) => Self {
                fetch: Some(Arc::new(DiskCovers(f))),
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
        directories::ProjectDirs::from_path(std::path::PathBuf::from(domain::product::BINARY))
            .map(|d| d.cache_dir().join("covers"))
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

    #[test]
    fn a_second_instance_without_the_cache_lock_draws_generated_art() {
        let dir = tempfile::tempdir().unwrap();
        let first = Covers::open(dir.path(), &["img.example.test"]);
        assert_eq!(first.mode(), CoverMode::Disk);
        assert!(first.fetch.is_some());
        let second = Covers::open(dir.path(), &["img.example.test"]);
        assert_eq!(second.mode(), CoverMode::GeneratedCacheInUse);
        assert!(second.fetch.is_none());
        drop(first);
        let third = Covers::open(dir.path(), &["img.example.test"]);
        assert_eq!(third.mode(), CoverMode::Disk, "the lock goes with it");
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
