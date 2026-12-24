// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Page loading with a decoded-page cache and background prefetch.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use crate::{DecodedPage, ImageLimits, PageCache, PageSource, ReaderError, TargetSize, decode};

/// How a [`PageLoader`] decodes and keeps pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoaderConfig {
    /// The box pages are scaled down to; `None` keeps the stored size.
    pub target: Option<TargetSize>,
    /// Pages after and before the focused one to decode in the background.
    pub prefetch: usize,
    /// Bytes of decoded pixels the cache may hold.
    pub cache_bytes: usize,
    /// Limits for each image.
    pub image_limits: ImageLimits,
}

impl Default for LoaderConfig {
    fn default() -> Self {
        Self {
            target: None,
            prefetch: 2,
            // Five 2000×3000 pages in RGBA.
            cache_bytes: 5 * 2000 * 3000 * 4,
            image_limits: ImageLimits::default(),
        }
    }
}

/// A callback told the index of each page that prefetch has decoded, for
/// example to redraw.
pub type ReadyCallback = Box<dyn Fn(usize) + Send + Sync>;

struct Shared {
    source: Arc<dyn PageSource>,
    cache: Mutex<PageCache>,
    config: LoaderConfig,
    /// Bumped by every `focus`, so queued work for an old focus is dropped.
    generation: AtomicU64,
    on_ready: Option<ReadyCallback>,
}

impl Shared {
    fn cache(&self) -> std::sync::MutexGuard<'_, PageCache> {
        // The cache is consistent after every call, so a panic elsewhere
        // cannot leave it half-updated.
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn load(&self, index: usize) -> Result<Arc<DecodedPage>, ReaderError> {
        if let Some(page) = self.cache().get(index) {
            return Ok(page);
        }
        let bytes = self.source.read_page(index)?;
        let page = decode(&bytes, self.config.target, &self.config.image_limits)
            .map_err(|source| ReaderError::Decode { index, source })?;
        let page = Arc::new(page);
        self.cache().insert(index, Arc::clone(&page));
        Ok(page)
    }
}

/// Loads decoded pages from a [`PageSource`], keeps them in a byte-bounded
/// LRU cache, and decodes the pages around the focused one on a background
/// thread.
///
/// Dropping the loader stops the thread after its current page.
pub struct PageLoader {
    shared: Arc<Shared>,
    jobs: Option<Sender<(usize, u64)>>,
    worker: Option<JoinHandle<()>>,
}

impl PageLoader {
    /// A loader over `source`.
    ///
    /// # Errors
    ///
    /// Fails only if the operating system cannot start the prefetch thread.
    pub fn new(source: Arc<dyn PageSource>, config: LoaderConfig) -> std::io::Result<Self> {
        Self::with_callback(source, config, None)
    }

    /// A loader that calls `on_ready` from the prefetch thread after each
    /// page it decodes.
    ///
    /// # Errors
    ///
    /// As [`PageLoader::new`].
    pub fn with_callback(
        source: Arc<dyn PageSource>,
        config: LoaderConfig,
        on_ready: Option<ReadyCallback>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            source,
            cache: Mutex::new(PageCache::new(config.cache_bytes)),
            config,
            generation: AtomicU64::new(0),
            on_ready,
        });
        let (jobs, queue) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("reader-prefetch".into())
            .spawn(move || prefetch_loop(&worker_shared, &queue))?;
        Ok(Self {
            shared,
            jobs: Some(jobs),
            worker: Some(worker),
        })
    }

    /// The source this loader reads.
    #[must_use]
    pub fn source(&self) -> &Arc<dyn PageSource> {
        &self.shared.source
    }

    /// Returns page `index`, decoding it on this thread if it is not cached.
    ///
    /// # Errors
    ///
    /// Read and decode errors of that page.
    pub fn get(&self, index: usize) -> Result<Arc<DecodedPage>, ReaderError> {
        self.shared.load(index)
    }

    /// Returns page `index` only if it is already decoded.
    #[must_use]
    pub fn cached(&self, index: usize) -> Option<Arc<DecodedPage>> {
        self.shared.cache().get(index)
    }

    /// Marks `index` as the page on screen: queues it, then the next and
    /// previous [`LoaderConfig::prefetch`] pages, nearest first. Work still
    /// queued for an earlier focus is dropped. The focused page is pinned in
    /// the cache: a neighbour that would evict it is not kept.
    pub fn focus(&self, index: usize) {
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let count = self.shared.source.len();
        // Prefetch must never evict the page on screen.
        self.shared.cache().pin((index < count).then_some(index));
        let Some(jobs) = &self.jobs else { return };
        for index in focus_order(index, self.shared.config.prefetch, count) {
            // A send fails only if the thread is gone; then there is
            // nothing to prefetch with.
            if jobs.send((index, generation)).is_err() {
                return;
            }
        }
    }

    /// Bytes of decoded pixels held now.
    #[must_use]
    pub fn cache_bytes(&self) -> usize {
        self.shared.cache().used_bytes()
    }

    /// Number of decoded pages held now.
    #[must_use]
    pub fn cached_pages(&self) -> usize {
        self.shared.cache().len()
    }
}

impl Drop for PageLoader {
    fn drop(&mut self) {
        // Invalidate queued work first, so the thread skips it; closing the
        // channel then ends the loop, and joining waits for one page at most.
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        drop(self.jobs.take());
        if let Some(worker) = self.worker.take() {
            // A panic in the thread was a decoder bug; nothing to do here.
            let _ = worker.join();
        }
    }
}

fn prefetch_loop(shared: &Shared, queue: &Receiver<(usize, u64)>) {
    while let Ok((index, generation)) = queue.recv() {
        if generation != shared.generation.load(Ordering::SeqCst) || shared.cache().contains(index)
        {
            continue;
        }
        // Errors are not kept: `get` on that page reports them again.
        if shared.load(index).is_ok()
            && let Some(on_ready) = &shared.on_ready
        {
            on_ready(index);
        }
    }
}

/// The focused page, then neighbours alternating forward and back.
fn focus_order(index: usize, prefetch: usize, count: usize) -> Vec<usize> {
    if index >= count {
        return Vec::new();
    }
    let mut order = vec![index];
    for step in 1..=prefetch {
        if let Some(next) = index.checked_add(step).filter(|&n| n < count) {
            order.push(next);
        }
        if let Some(previous) = index.checked_sub(step) {
            order.push(previous);
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::focus_order;

    #[test]
    fn focus_order_alternates_and_clamps() {
        assert_eq!(focus_order(5, 2, 10), [5, 6, 4, 7, 3]);
        assert_eq!(focus_order(0, 2, 10), [0, 1, 2]);
        assert_eq!(focus_order(9, 2, 10), [9, 8, 7]);
        assert_eq!(focus_order(10, 2, 10), Vec::<usize>::new());
    }
}
