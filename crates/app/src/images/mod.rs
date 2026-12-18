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

use std::{collections::HashMap, path::PathBuf, sync::Arc};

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

/// Where an image's encoded data comes from.
#[derive(Clone, Debug)]
pub enum ImageInput {
    /// Encoded bytes already in memory, such as a page from an archive.
    Bytes(Arc<[u8]>),
    /// A file on disk, such as a cached cover.
    Path(PathBuf),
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

/// The cache. Create one per app with `cx.new(|_| ImageCache::new(..))`.
pub struct ImageCache {
    ready: ByteLru<SharedString, Arc<RenderImage>>,
    loading: HashMap<SharedString, Task<()>>,
    failed: HashMap<SharedString, DecodeError>,
    limits: DecodeLimits,
}

impl ImageCache {
    /// A cache that keeps at most `budget` bytes of decoded pixels.
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self {
            ready: ByteLru::new(budget),
            loading: HashMap::new(),
            failed: HashMap::new(),
            limits: DecodeLimits::default(),
        }
    }

    /// Bytes of decoded pixels held now.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.ready.used()
    }

    /// The byte budget.
    #[must_use]
    pub fn budget(&self) -> usize {
        self.ready.budget()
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
        if let Some(err) = self.failed.get(&key) {
            return ImageState::Failed(err.clone());
        }
        if self.loading.contains_key(&key) {
            return ImageState::Loading;
        }
        let input = input();
        let limits = self.limits;
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { load(input, limits) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&task_key);
                match result {
                    Ok(image) => {
                        let bytes = decode::weight(&image);
                        let evicted = this.ready.insert(task_key, Arc::new(image), bytes);
                        for old in evicted {
                            cx.drop_image(old, None);
                        }
                    }
                    Err(err) => {
                        tracing::debug!("image {task_key} did not load: {err}");
                        if this.failed.len() >= MAX_FAILED {
                            this.failed.clear();
                        }
                        this.failed.insert(task_key, err);
                    }
                }
                cx.notify();
            });
        });
        self.loading.insert(key, task);
        ImageState::Loading
    }

    /// Drops `key` from the cache, for example when its file changed.
    pub fn forget(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        self.loading.remove(key);
        self.failed.remove(key);
        if let Some(image) = self.ready.remove(key) {
            cx.drop_image(image, None);
        }
    }
}

fn load(input: ImageInput, limits: DecodeLimits) -> Result<RenderImage, DecodeError> {
    match input {
        ImageInput::Bytes(bytes) => decode::decode(&bytes, limits),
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
}
