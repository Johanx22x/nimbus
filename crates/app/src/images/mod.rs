// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The image cache for covers and pages.
//!
//! Callers hand over encoded bytes or a file path under a key of their
//! choosing, so the cache needs nothing from the reader or storage crates.
//! Reading and decoding run on GPUI's background executor; the cache keeps
//! decoded images up to a byte budget and releases evicted ones from GPUI's
//! sprite atlas. Views observe the cache entity to redraw when an image
//! arrives.
//!
//! ```ignore
//! let state = cache.update(cx, |cache, cx| cache.request(key, || ImageInput::Path(path), cx));
//! if let ImageState::Ready(image) = state { img(ImageSource::Render(image)) }
//! ```

pub mod decode;
pub mod lru;

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
};

use gpui::{Context, RenderImage, SharedString, Task};

use decode::{DecodeError, DecodeLimits};
use lru::ByteLru;

/// Default budget for decoded images: about 250 covers at 240×360, or a
/// few dozen full pages.
pub const DEFAULT_BUDGET: usize = 96 * 1024 * 1024;

/// Failures remembered at most; the list starts over when full.
const MAX_FAILED: usize = 4096;

/// Encoded files larger than this are not read.
pub const MAX_ENCODED: u64 = 64 * 1024 * 1024;

/// Produces encoded bytes on the background executor, such as a cover
/// page read out of an archive. Returns why it failed, for the log.
pub type Loader = Arc<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>;

/// Where an image's encoded data comes from.
#[derive(Clone)]
pub enum ImageInput {
    /// Encoded bytes already in memory, such as a page from an archive.
    Bytes(Arc<[u8]>),
    /// A file on disk, such as a cached cover.
    Path(PathBuf),
    /// Bytes a function reads when the decode starts, off the UI thread.
    /// The cache still needs nothing from the crate that knows how.
    Load(Loader),
}

impl std::fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(b) => write!(f, "Bytes({} bytes)", b.len()),
            Self::Path(p) => f.debug_tuple("Path").field(p).finish(),
            Self::Load(_) => f.write_str("Load(..)"),
        }
    }
}

/// What a request finds.
#[derive(Clone, Debug)]
pub enum ImageState {
    /// Decoding; the cache notifies its observers when done.
    Loading,
    /// Ready to draw with `img(ImageSource::Render(..))`.
    Ready(Arc<RenderImage>),
    /// It did not load. Requests for the same key fail fast until
    /// [`ImageCache::forget`] is called.
    Failed(DecodeError),
}

/// Decodes running at once. Each may hold hundreds of megabytes at its
/// peak (see [`DecodeLimits`]), so the rest wait their turn.
pub const MAX_DECODES: usize = 2;

/// Images larger than the whole budget kept at once: two pages of a long
/// strip can be on screen together. At the decode limits each can weigh
/// up to 256 MiB, so this stays small.
pub const MAX_OVERSIZED: usize = 2;

/// Requests waiting for a decode at most. A list scrolled fast asks for
/// far more images than it ends up showing; past this, the requests that
/// have waited longest without being asked for again are dropped. A view
/// that still shows one asks again on its next frame.
pub const MAX_QUEUED: usize = 64;

/// The cache. Create one per app with `cx.new(|_| ImageCache::new(..))`.
pub struct ImageCache {
    ready: ByteLru<SharedString, Arc<RenderImage>>,
    /// The latest images larger than the whole budget, such as tall strip
    /// pages, least recently requested first. They cannot live in the
    /// LRU, and without these slots they would be decoded again on every
    /// frame. [`MAX_OVERSIZED`] at most.
    oversized: VecDeque<(SharedString, Arc<RenderImage>)>,
    /// Keys being decoded, with their tasks.
    decoding: HashMap<SharedString, Task<()>>,
    /// Keys waiting for a free decode, least recently requested first. The
    /// newest request is decoded first: it is what the view shows now.
    queued: VecDeque<(SharedString, ImageInput)>,
    failed: HashMap<SharedString, DecodeError>,
    limits: DecodeLimits,
}

impl ImageCache {
    /// A cache that keeps at most `budget` bytes of decoded pixels, plus
    /// one image larger than that on its own.
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self {
            ready: ByteLru::new(budget),
            oversized: VecDeque::new(),
            decoding: HashMap::new(),
            queued: VecDeque::new(),
            failed: HashMap::new(),
            limits: DecodeLimits::default(),
        }
    }

    /// Bytes of decoded pixels held now, the oversized image included.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.ready.used()
            + self
                .oversized
                .iter()
                .map(|(_, image)| decode::weight(image))
                .sum::<usize>()
    }

    /// The byte budget.
    #[must_use]
    pub fn budget(&self) -> usize {
        self.ready.budget()
    }

    /// Decodes running now.
    #[must_use]
    pub fn decoding(&self) -> usize {
        self.decoding.len()
    }

    /// Images loading now or waiting for a turn: what the activity
    /// indicator counts as covers loading.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.decoding.len() + self.queued.len()
    }

    /// The image under `key`, starting a load from `input` if it is
    /// neither cached nor loading. `input` is only called in that case.
    pub fn request(
        &mut self,
        key: impl Into<SharedString>,
        input: impl FnOnce() -> ImageInput,
        cx: &mut Context<Self>,
    ) -> ImageState {
        let key = key.into();
        if let Some(image) = self.ready.get(&key) {
            return ImageState::Ready(Arc::clone(image));
        }
        if let Some(at) = self.oversized.iter().position(|(k, _)| *k == key)
            && let Some(entry) = self.oversized.remove(at)
        {
            // Most recently requested goes last.
            let image = Arc::clone(&entry.1);
            self.oversized.push_back(entry);
            return ImageState::Ready(image);
        }
        if let Some(err) = self.failed.get(&key) {
            return ImageState::Failed(err.clone());
        }
        if self.decoding.contains_key(&key) {
            return ImageState::Loading;
        }
        if let Some(at) = self.queued.iter().position(|(k, _)| *k == key)
            && let Some(entry) = self.queued.remove(at)
        {
            // Asked for again: still wanted, so it goes next.
            self.queued.push_back(entry);
            return ImageState::Loading;
        }
        self.queued.push_back((key, input()));
        if self.queued.len() > MAX_QUEUED {
            self.queued.pop_front();
        }
        self.pump(cx);
        ImageState::Loading
    }

    /// Starts queued decodes while fewer than [`MAX_DECODES`] run.
    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.decoding.len() < MAX_DECODES {
            let Some((key, input)) = self.queued.pop_back() else {
                return;
            };
            let limits = self.limits;
            let task_key = key.clone();
            let task = cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { load(input, limits) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.decoding.remove(&task_key);
                    this.finish(task_key, result, cx);
                    this.pump(cx);
                    cx.notify();
                });
            });
            self.decoding.insert(key, task);
        }
    }

    fn finish(
        &mut self,
        key: SharedString,
        result: Result<RenderImage, DecodeError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(image) => {
                let bytes = decode::weight(&image);
                let image = Arc::new(image);
                if bytes > self.ready.budget() {
                    self.oversized.push_back((key, image));
                    if self.oversized.len() > MAX_OVERSIZED
                        && let Some((_, old)) = self.oversized.pop_front()
                    {
                        cx.drop_image(old, None);
                    }
                } else {
                    for old in self.ready.insert(key, image, bytes) {
                        cx.drop_image(old, None);
                    }
                }
            }
            Err(err) => {
                tracing::debug!("image {key} did not load: {err}");
                if self.failed.len() >= MAX_FAILED {
                    self.failed.clear();
                }
                self.failed.insert(key, err);
            }
        }
    }

    /// Drops `key` from the cache, for example when its file changed.
    pub fn forget(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        self.decoding.remove(key);
        self.queued.retain(|(k, _)| k != key);
        self.failed.remove(key);
        if let Some(image) = self.ready.remove(key) {
            cx.drop_image(image, None);
        }
        if let Some(at) = self.oversized.iter().position(|(k, _)| k == key)
            && let Some((_, image)) = self.oversized.remove(at)
        {
            cx.drop_image(image, None);
        }
        self.pump(cx);
    }
}

fn load(input: ImageInput, limits: DecodeLimits) -> Result<RenderImage, DecodeError> {
    match input {
        ImageInput::Bytes(bytes) => decode::decode(&bytes, limits),
        ImageInput::Load(load) => {
            let bytes = load().map_err(DecodeError::Invalid)?;
            if bytes.len() as u64 > MAX_ENCODED {
                return Err(DecodeError::TooLarge);
            }
            decode::decode(&bytes, limits)
        }
        ImageInput::Path(path) => {
            use std::io::Read;
            let file =
                std::fs::File::open(&path).map_err(|e| DecodeError::Invalid(e.to_string()))?;
            let mut bytes = Vec::new();
            file.take(MAX_ENCODED + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| DecodeError::Invalid(e.to_string()))?;
            if bytes.len() as u64 > MAX_ENCODED {
                return Err(DecodeError::TooLarge);
            }
            decode::decode(&bytes, limits)
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};

    use super::*;
    use crate::images::decode::tests::png;

    #[gpui::test]
    fn the_cache_stays_within_its_byte_budget(cx: &mut TestAppContext) {
        // Each 32×32 image weighs 4 KiB decoded; the budget holds three.
        let one = 32 * 32 * 4;
        let cache = cx.new(|_| ImageCache::new(one * 3));
        let bytes: Arc<[u8]> = png(32, 32).into();
        for i in 0..10 {
            let input = ImageInput::Bytes(Arc::clone(&bytes));
            cache.update(cx, |cache, cx| {
                let state = cache.request(format!("page-{i}"), || input, cx);
                assert!(matches!(state, ImageState::Loading));
            });
            cx.run_until_parked();
            cache.read_with(cx, |cache, _| {
                assert!(cache.used_bytes() <= cache.budget(), "over budget at {i}");
            });
        }
        cache.read_with(cx, |cache, _| assert_eq!(cache.used_bytes(), one * 3));

        // The newest are kept, the oldest evicted and reloaded on demand.
        cache.update(cx, |cache, cx| {
            assert!(matches!(
                cache.request("page-9", || unreachable!("cached"), cx),
                ImageState::Ready(_)
            ));
            let input = ImageInput::Bytes(Arc::clone(&bytes));
            assert!(matches!(
                cache.request("page-0", || input, cx),
                ImageState::Loading
            ));
        });
    }

    #[gpui::test]
    fn images_waiting_for_a_turn_count_as_in_flight(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(1024 * 1024));
        let bytes: Arc<[u8]> = png(4, 4).into();
        let n = MAX_DECODES + 3;
        cache.update(cx, |cache, cx| {
            for i in 0..n {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(format!("cover-{i}"), || input, cx);
            }
            assert_eq!(cache.decoding(), MAX_DECODES);
            assert_eq!(cache.in_flight(), n, "running and queued");
        });
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| assert_eq!(cache.in_flight(), 0));
    }

    #[gpui::test]
    fn loaders_run_off_the_ui_thread_and_their_errors_count_as_failures(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(1024 * 1024));
        let ok: Loader = Arc::new(|| Ok(png(3, 3)));
        let bad: Loader = Arc::new(|| Err("no such page".into()));
        cache.update(cx, |cache, cx| {
            cache.request("ok", || ImageInput::Load(ok), cx);
            cache.request("bad", || ImageInput::Load(bad), cx);
        });
        cx.run_until_parked();
        cache.update(cx, |cache, cx| {
            assert!(matches!(
                cache.request("ok", || unreachable!(), cx),
                ImageState::Ready(_)
            ));
            assert!(matches!(
                cache.request("bad", || unreachable!(), cx),
                ImageState::Failed(_)
            ));
        });
    }

    #[gpui::test]
    fn paths_load_and_failures_are_remembered(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cover.png");
        std::fs::write(&path, png(4, 4)).unwrap();
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let missing = dir.path().join("missing.png");
        cache.update(cx, |cache, cx| {
            cache.request("cover", || ImageInput::Path(path), cx);
            cache.request("missing", || ImageInput::Path(missing), cx);
        });
        cx.run_until_parked();
        cache.update(cx, |cache, cx| {
            assert!(matches!(
                cache.request("cover", || unreachable!(), cx),
                ImageState::Ready(_)
            ));
            assert!(matches!(
                cache.request("missing", || unreachable!("failures are remembered"), cx),
                ImageState::Failed(_)
            ));
        });
    }

    #[gpui::test]
    fn images_over_the_whole_budget_are_kept_on_their_own(cx: &mut TestAppContext) {
        // A tall page weighs 16 KiB decoded; the budget is 4 KiB.
        let cache = cx.new(|_| ImageCache::new(4096));
        let page: Arc<[u8]> = png(32, 128).into();
        let load = |key: &'static str, cx: &mut TestAppContext| {
            let input = ImageInput::Bytes(Arc::clone(&page));
            cache.update(cx, |cache, cx| {
                cache.request(key, || input, cx);
            });
            cx.run_until_parked();
        };
        let ready = |key: &'static str, cx: &mut TestAppContext| {
            cache.update(cx, |cache, cx| {
                matches!(
                    cache.request(key, || ImageInput::Bytes(Arc::clone(&page)), cx),
                    ImageState::Ready(_)
                )
            })
        };

        // Two strips on screen together both stay.
        load("strip-1", cx);
        load("strip-2", cx);
        assert!(ready("strip-1", cx) && ready("strip-2", cx));
        cache.read_with(cx, |cache, _| {
            assert_eq!(cache.used_bytes(), 2 * 32 * 128 * 4);
        });

        // A third one replaces the least recently requested: strip-1, as
        // strip-2 is asked for once more first.
        assert!(ready("strip-2", cx));
        load("strip-3", cx);
        assert!(ready("strip-2", cx) && ready("strip-3", cx));
        assert!(!ready("strip-1", cx), "the oldest strip was kept");
    }

    /// Keys that are decoding now.
    fn decoding_keys(cache: &ImageCache) -> Vec<String> {
        let mut keys: Vec<_> = cache.decoding.keys().map(ToString::to_string).collect();
        keys.sort();
        keys
    }

    #[gpui::test]
    fn the_newest_request_is_decoded_first(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let bytes: Arc<[u8]> = png(8, 8).into();
        cache.update(cx, |cache, cx| {
            for key in ["busy-1", "busy-2", "passed", "older", "newest"] {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(key, || input, cx);
            }
            assert_eq!(decoding_keys(cache), ["busy-1", "busy-2"]);
            // A decode slot frees up: the newest request gets it.
            cache.forget(&"busy-1".into(), cx);
            assert_eq!(decoding_keys(cache), ["busy-2", "newest"]);
            // Asked for again, an older request is the newest.
            cache.request("passed", || unreachable!("already queued"), cx);
            cache.forget(&"busy-2".into(), cx);
            assert_eq!(decoding_keys(cache), ["newest", "passed"]);
        });
    }

    #[gpui::test]
    fn requests_not_asked_for_again_are_dropped_from_a_long_queue(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let bytes: Arc<[u8]> = png(8, 8).into();
        cache.update(cx, |cache, cx| {
            for i in 0..=(MAX_DECODES + MAX_QUEUED) {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(format!("page-{i}"), || input, cx);
            }
            assert_eq!(cache.queued.len(), MAX_QUEUED);
            // The first queued one was dropped: asking again queues it anew.
            let mut asked = false;
            let first = format!("page-{MAX_DECODES}");
            cache.request(
                first,
                || {
                    asked = true;
                    ImageInput::Bytes(Arc::clone(&bytes))
                },
                cx,
            );
            assert!(asked, "the oldest queued request was kept");
        });
    }

    #[gpui::test]
    fn at_most_two_images_decode_at_once(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let bytes: Arc<[u8]> = png(8, 8).into();
        cache.update(cx, |cache, cx| {
            for i in 0..6 {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(format!("page-{i}"), || input, cx);
            }
            assert_eq!(cache.decoding(), MAX_DECODES);
            // A queued key is not queued twice.
            assert!(matches!(
                cache.request("page-5", || unreachable!("already queued"), cx),
                ImageState::Loading
            ));
        });
        cx.run_until_parked();
        cache.update(cx, |cache, cx| {
            assert_eq!(cache.decoding(), 0);
            for i in 0..6 {
                assert!(matches!(
                    cache.request(format!("page-{i}"), || unreachable!("not loaded"), cx),
                    ImageState::Ready(_)
                ));
            }
        });
    }
}
