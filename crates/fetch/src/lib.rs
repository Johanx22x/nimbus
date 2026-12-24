// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads cover and banner images over HTTPS and caches them on disk.
//!
//! A [`Fetcher`] owns one cache folder. [`Fetcher::fetch`] is blocking and
//! meant for a worker thread: it returns the path of a cached copy,
//! downloading or revalidating it first when needed. Every URL comes from
//! a remote service, so every response is untrusted:
//!
//! - HTTPS only, to hosts on the caller's allowlist ([`Limits::allowed_hosts`]);
//! - at most [`MAX_REDIRECTS`] redirects, all on the starting host;
//! - connect, read and total timeouts;
//! - a body cap enforced while streaming, whatever `Content-Length` says;
//! - the type decided from the first bytes (JPEG, PNG, WebP, GIF only),
//!   never from `Content-Type`;
//! - no cookies, and a `User-Agent` of `Nimbus/<version>` and nothing else.
//!
//! The cache keeps the least recently used files within
//! [`Limits::cache_budget`], revalidates each entry with the server at most
//! once per [`Limits::revalidate_after`], and serves what it has when the
//! network is down. [`Fetcher::cached`] looks a copy up without any
//! request, so a caller can show it at once and revalidate it later
//! (stale-while-revalidate); [`Fetcher::peek`] reads only the index, for
//! a caller that holds something made from the copy and only needs to
//! know whether it is still current.
//!
//! Decoding is not done here: the bytes are a well-typed but untrusted
//! image, and the decoder must still cap dimensions and memory.
//!
//! ```no_run
//! use fetch::{Fetcher, Limits};
//!
//! use std::path::PathBuf;
//!
//! // The app resolves `$XDG_CACHE_HOME` (or `~/.cache`) with `directories`.
//! let cache_home = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap();
//! let limits = Limits::new(["img.example.test"]);
//! let fetcher = Fetcher::new(&cache_home.join("nimbus/images"), limits)?;
//! let image = fetcher.fetch("https://img.example.test/cover/1.png")?;
//! println!("{} at {}", image.media_type.mime(), image.path.display());
//! # Ok::<(), fetch::Error>(())
//! ```

mod cache;
mod error;
mod fetcher;
mod sniff;
mod transport;
mod url;

#[cfg(test)]
mod test_support;

/// Entry points for the fuzz targets (`fuzz/`), built only under
/// `cargo fuzz`, which sets `--cfg fuzzing`. Not an API.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    /// Checks `url` against `hosts` as a fetch does; the normalised URL
    /// and its host when it passes.
    #[must_use]
    pub fn check(url: &str, hosts: &[String]) -> Option<(String, String)> {
        crate::url::check(url, hosts, crate::url::HTTPS)
            .ok()
            .map(|t| (t.url, t.host))
    }

    /// Follows `location` from `from`, the URL a fetch started at, as a
    /// redirect is followed; the URL it leads to when it is allowed.
    #[must_use]
    pub fn follow(location: &str, from: &str, hosts: &[String]) -> Option<String> {
        let origin = crate::url::check(from, hosts, crate::url::HTTPS).ok()?;
        crate::url::follow(location, &origin, &origin, hosts, crate::url::HTTPS)
            .ok()
            .map(|t| t.url)
    }

    /// The cache key a URL is stored under.
    #[must_use]
    pub fn normalise(url: &str) -> String {
        crate::url::normalise(url, crate::url::HTTPS)
    }

    /// Replays a cache index log; how many entries it leaves.
    #[must_use]
    pub fn replay(bytes: &[u8]) -> usize {
        crate::cache::replay(bytes).len()
    }

    /// The image type of a body's first bytes.
    #[must_use]
    pub fn sniff(head: &[u8]) -> Option<crate::MediaType> {
        crate::sniff::sniff(head)
    }
}

use std::time::Duration;

pub use error::{Error, Result};
pub use fetcher::{Cached, CachedImage, Fetcher, Peek};
pub use sniff::MediaType;

/// Redirects followed in one fetch, at most. Not configurable.
pub const MAX_REDIRECTS: u32 = 3;
/// The default [`Limits::max_body`]: 8 MiB.
pub const DEFAULT_MAX_BODY: u64 = 8 * 1024 * 1024;
/// The default [`Limits::cache_budget`]: 512 MiB.
pub const DEFAULT_CACHE_BUDGET: u64 = 512 * 1024 * 1024;
/// The default [`Limits::connect_timeout`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The default [`Limits::read_timeout`].
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(20);
/// The default [`Limits::total_timeout`].
pub const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_mins(1);
/// The default [`Limits::revalidate_after`]: one week.
pub const DEFAULT_REVALIDATE_AFTER: Duration = Duration::from_hours(7 * 24);

/// What a [`Fetcher`] may do. [`Limits::default`] allows no host at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Hosts images may come from, compared exactly and case-insensitively:
    /// a subdomain must be listed on its own.
    pub allowed_hosts: Vec<String>,
    /// Largest body accepted, in bytes.
    pub max_body: u64,
    /// Name resolution and TCP connect, each.
    pub connect_timeout: Duration,
    /// The longest wait for any single read (or write) on the connection.
    pub read_timeout: Duration,
    /// The whole fetch, redirects and body included. Bounds how long a
    /// slow server can hold a worker and the URL's lock.
    pub total_timeout: Duration,
    /// How long a cached copy is served before it is checked with the
    /// server again.
    pub revalidate_after: Duration,
    /// After each download, the least recently used files are deleted until
    /// the cache is back within this many bytes.
    pub cache_budget: u64,
}

impl Limits {
    /// The defaults, allowing `hosts`.
    pub fn new<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allowed_hosts: hosts.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            allowed_hosts: Vec::new(),
            max_body: DEFAULT_MAX_BODY,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            total_timeout: DEFAULT_TOTAL_TIMEOUT,
            revalidate_after: DEFAULT_REVALIDATE_AFTER,
            cache_budget: DEFAULT_CACHE_BUDGET,
        }
    }
}
