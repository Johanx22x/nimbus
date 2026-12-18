// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The image cache for covers, banners and pages.
//!
//! Callers hand over encoded bytes, a file path or a [`Job`] under a key
//! of their choosing, so the cache needs nothing from the reader or
//! storage crates. Work runs on GPUI's background executor in three
//! lanes, each with its own number of slots ([`Lanes`]):
//!
//! - [`Lane::Page`]: reader pages. They never wait behind artwork.
//! - [`Lane::Fetch`]: downloads, which block on the network.
//! - [`Lane::Art`]: decoding and resizing artwork, and its disk copies.
//!
//! A job can hand over to another lane ([`Step::Then`]), so a cover's
//! download never holds a decode slot and its decode never holds a
//! download slot. It can also show an image while it goes on
//! ([`Step::Show`]): a copy from disk is drawn at once while the network
//! is asked whether it changed (stale-while-revalidate).
//!
//! The cache keeps decoded images up to a byte budget and releases
//! evicted ones from GPUI's sprite atlas. Views observe the cache entity
//! to redraw when an image arrives.
//!
//! ```ignore
//! let state = cache.update(cx, |cache, cx| cache.request(key, || ImageInput::Path(path), cx));
//! if let ImageState::Ready(image) = state { img(ImageSource::Render(image)) }
//! ```

pub mod art;
pub mod decode;
pub mod lru;
pub mod thumbs;

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
};

use gpui::{Context, RenderImage, SharedString, Task};

use decode::{DecodeError, DecodeLimits};
use lru::ByteLru;

/// Default budget for decoded images: about 450 covers at 240×360, 115 at
/// twice that for a high-density screen, or a few dozen full pages.
pub const DEFAULT_BUDGET: usize = 160 * 1024 * 1024;

/// Failures remembered at most; the list starts over when full.
const MAX_FAILED: usize = 4096;

/// Encoded files larger than this are not read.
pub const MAX_ENCODED: u64 = 64 * 1024 * 1024;

/// Produces encoded bytes on the background executor, such as a page
/// read out of an archive. Returns why it failed, for the log.
pub type Loader = Arc<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>;

/// Where a piece of work runs. Each lane has its own slots, so one kind
/// of work never waits for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    /// Reader pages: the image the reader is waiting for.
    Page,
    /// Downloads: blocking network requests.
    Fetch,
    /// Artwork: reading copies from disk, decoding and resizing.
    Art,
}

impl Lane {
    const ALL: [Self; 3] = [Self::Page, Self::Fetch, Self::Art];

    fn index(self) -> usize {
        match self {
            Self::Page => 0,
            Self::Fetch => 1,
            Self::Art => 2,
        }
    }
}

/// What a [`Job`] did.
pub enum Step {
    /// The image, done.
    Done(RenderImage),
    /// An image to draw now, while `Job` goes on: a copy from disk shown
    /// while it is revalidated. The job's own result replaces it; its
    /// failure keeps it.
    Show(RenderImage, Job),
    /// Not done: go on with this job, usually in another lane.
    Then(Job),
    /// Nothing changed: keep the image shown, if any.
    Keep,
}

/// Blocking work for one image, run off the UI thread in its lane.
pub struct Job {
    lane: Lane,
    run: Box<dyn FnOnce() -> Result<Step, DecodeError> + Send>,
}

impl Job {
    /// Work to run in `lane`.
    pub fn new(
        lane: Lane,
        run: impl FnOnce() -> Result<Step, DecodeError> + Send + 'static,
    ) -> Self {
        Self {
            lane,
            run: Box::new(run),
        }
    }

    /// The lane it runs in.
    #[must_use]
    pub fn lane(&self) -> Lane {
        self.lane
    }
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("lane", &self.lane)
            .finish_non_exhaustive()
    }
}

/// Where an image's data comes from.
pub enum ImageInput {
    /// Encoded bytes already in memory, such as a page from an archive.
    /// Decoded in [`Lane::Page`].
    Bytes(Arc<[u8]>),
    /// An encoded file on disk. Decoded in [`Lane::Page`].
    Path(PathBuf),
    /// Bytes a function reads when the decode starts, off the UI thread.
    /// The cache still needs nothing from the crate that knows how.
    /// Decoded in [`Lane::Page`].
    Load(Loader),
    /// Work of its own, such as a cover's download, resize and disk copy
    /// ([`art`]).
    Job(Job),
}

impl std::fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(b) => write!(f, "Bytes({} bytes)", b.len()),
            Self::Path(p) => f.debug_tuple("Path").field(p).finish(),
            Self::Load(_) => f.write_str("Load(..)"),
            Self::Job(job) => job.fmt(f),
        }
    }
}

impl ImageInput {
    fn into_job(self, limits: DecodeLimits) -> Job {
        match self {
            Self::Job(job) => job,
            input => Job::new(Lane::Page, move || load(input, limits).map(Step::Done)),
        }
    }
}

/// What a request finds.
#[derive(Clone, Debug)]
pub enum ImageState {
    /// Loading; the cache notifies its observers when done.
    Loading,
    /// Ready to draw with `img(ImageSource::Render(..))`.
    Ready(Arc<RenderImage>),
    /// It did not load. Requests for the same key fail fast until
    /// [`ImageCache::forget`] is called.
    Failed(DecodeError),
}

/// Page decodes running at once. Each may hold hundreds of megabytes at
/// its peak (see [`DecodeLimits`]), so the rest wait their turn.
pub const PAGE_DECODES: usize = 2;

/// Downloads running at once, at most: the usual per-host connection
/// limit of HTTP/1.1 clients. Fewer on small machines, as each one holds
/// a background thread while it waits on the network ([`Lanes::for_machine`]).
pub const MAX_FETCHES: usize = 6;

/// Artwork decodes running at once, at most ([`Lanes::for_machine`]).
/// Artwork is capped far below pages ([`art::MAX_PIXELS`]).
pub const MAX_ART_DECODES: usize = 4;

/// How many jobs of each lane run at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lanes {
    /// [`Lane::Page`] slots.
    pub pages: usize,
    /// [`Lane::Fetch`] slots.
    pub fetches: usize,
    /// [`Lane::Art`] slots.
    pub art: usize,
}

impl Lanes {
    /// Sizes for a machine with `threads` hardware threads, the size of
    /// GPUI's background pool: [`MAX_FETCHES`] downloads and
    /// [`MAX_ART_DECODES`] decodes on eight threads or more, never fewer
    /// than two of each, and always [`PAGE_DECODES`] pages.
    #[must_use]
    pub fn for_threads(threads: usize) -> Self {
        Self {
            pages: PAGE_DECODES,
            fetches: threads.saturating_sub(2).clamp(2, MAX_FETCHES),
            art: (threads / 2).clamp(2, MAX_ART_DECODES),
        }
    }

    /// Sizes for this machine; see [`Lanes::for_threads`].
    #[must_use]
    pub fn for_machine() -> Self {
        Self::for_threads(std::thread::available_parallelism().map_or(4, usize::from))
    }

    fn size(self, lane: Lane) -> usize {
        match lane {
            Lane::Page => self.pages,
            Lane::Fetch => self.fetches,
            Lane::Art => self.art,
        }
    }
}

impl Default for Lanes {
    /// The largest sizes, whatever the machine: what tests expect.
    fn default() -> Self {
        Self {
            pages: PAGE_DECODES,
            fetches: MAX_FETCHES,
            art: MAX_ART_DECODES,
        }
    }
}

/// What the cache is doing now, for an activity indicator. Read it with
/// [`ImageCache::activity`] and observe the cache entity: it notifies
/// when work starts and when it ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// Downloads running.
    pub fetching: usize,
    /// Downloads waiting for a slot.
    pub fetches_waiting: usize,
    /// Decodes running, pages and artwork.
    pub decoding: usize,
    /// Decodes waiting for a slot.
    pub decodes_waiting: usize,
}

impl Activity {
    /// Downloads running or waiting: what depends on the network.
    #[must_use]
    pub fn downloads(&self) -> usize {
        self.fetching + self.fetches_waiting
    }

    /// Every job running or waiting.
    #[must_use]
    pub fn total(&self) -> usize {
        self.fetching + self.fetches_waiting + self.decoding + self.decodes_waiting
    }
}

/// Images larger than the whole budget kept at once: two pages of a long
/// strip can be on screen together. At the decode limits each can weigh
/// up to 256 MiB, so this stays small.
pub const MAX_OVERSIZED: usize = 2;

/// Requests waiting in one lane at most. A list scrolled fast asks for
/// far more images than it ends up showing; past this, the requests that
/// have waited longest without being asked for again are dropped. A view
/// that still shows one asks again on its next frame. A download already
/// running cannot be stopped (the request blocks), but it finishes into
/// the disk cache for next time.
pub const MAX_QUEUED: usize = 64;

/// The display scale assumed until [`ImageCache::set_scale`] is called:
/// sharp on screens up to twice the logical resolution.
pub const DEFAULT_SCALE: f32 = 2.0;

struct Running {
    lane: Lane,
    _task: Task<()>,
}

/// The cache. Create one per app with `cx.new(|_| ImageCache::new(..))`.
pub struct ImageCache {
    ready: ByteLru<SharedString, Arc<RenderImage>>,
    /// The latest images larger than the whole budget, such as tall strip
    /// pages, least recently requested first. They cannot live in the
    /// LRU, and without these slots they would be decoded again on every
    /// frame. [`MAX_OVERSIZED`] at most.
    oversized: VecDeque<(SharedString, Arc<RenderImage>)>,
    /// Keys with a job running, with their tasks. A key is in at most one
    /// of this map and the queues; it may also be ready, while a copy is
    /// revalidated.
    running: HashMap<SharedString, Running>,
    /// Jobs running per lane, by [`Lane::index`].
    busy: [usize; 3],
    /// Per lane, keys waiting for a free slot, least recently requested
    /// first. The newest request runs first: it is what the view shows now.
    queued: [VecDeque<(SharedString, Job)>; 3],
    failed: HashMap<SharedString, DecodeError>,
    limits: DecodeLimits,
    lanes: Lanes,
    /// The display's scale factor, which artwork is sized for.
    scale: f32,
    /// A notification for started work is on its way.
    notifying: bool,
}

impl ImageCache {
    /// A cache that keeps at most `budget` bytes of decoded pixels, plus
    /// [`MAX_OVERSIZED`] images larger than that on their own, with the
    /// largest lanes ([`Lanes::default`]).
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self::with_lanes(budget, Lanes::default())
    }

    /// [`ImageCache::new`] with lanes of the given sizes, such as
    /// [`Lanes::for_machine`].
    #[must_use]
    pub fn with_lanes(budget: usize, lanes: Lanes) -> Self {
        Self {
            ready: ByteLru::new(budget),
            oversized: VecDeque::new(),
            running: HashMap::new(),
            busy: [0; 3],
            queued: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
            failed: HashMap::new(),
            limits: DecodeLimits::default(),
            lanes,
            scale: DEFAULT_SCALE,
            notifying: false,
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

    /// Jobs running now, in every lane.
    #[must_use]
    pub fn decoding(&self) -> usize {
        self.running.len()
    }

    /// Jobs running now in `lane`.
    #[must_use]
    pub fn running_in(&self, lane: Lane) -> usize {
        self.busy[lane.index()]
    }

    /// Jobs waiting in `lane`.
    #[must_use]
    pub fn waiting_in(&self, lane: Lane) -> usize {
        self.queued[lane.index()].len()
    }

    /// What the cache is doing now. Cheap: a few counters.
    #[must_use]
    pub fn activity(&self) -> Activity {
        Activity {
            fetching: self.running_in(Lane::Fetch),
            fetches_waiting: self.waiting_in(Lane::Fetch),
            decoding: self.running_in(Lane::Page) + self.running_in(Lane::Art),
            decodes_waiting: self.waiting_in(Lane::Page) + self.waiting_in(Lane::Art),
        }
    }

    /// Images still loading or being revalidated: every job running or
    /// waiting. Cheap.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.activity().total()
    }

    /// The display scale artwork is sized for.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Sizes artwork requested from now on for a display at `scale`
    /// (GPUI's `Window::scale_factor`). Images already held keep their
    /// size; their keys name it, so they are not mixed up.
    pub fn set_scale(&mut self, scale: f32) {
        if scale.is_finite() && scale > 0.0 {
            self.scale = scale;
        }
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
        if self.running.contains_key(&key) {
            return ImageState::Loading;
        }
        for queue in &mut self.queued {
            if let Some(at) = queue.iter().position(|(k, _)| *k == key)
                && let Some(entry) = queue.remove(at)
            {
                // Asked for again: still wanted, so it goes next.
                queue.push_back(entry);
                return ImageState::Loading;
            }
        }
        let job = input().into_job(self.limits);
        self.enqueue(key, job);
        self.pump(cx);
        ImageState::Loading
    }

    fn enqueue(&mut self, key: SharedString, job: Job) {
        let queue = &mut self.queued[job.lane.index()];
        queue.push_back((key, job));
        if queue.len() > MAX_QUEUED {
            queue.pop_front();
        }
    }

    /// Starts queued jobs while their lanes have free slots, pages first.
    fn pump(&mut self, cx: &mut Context<Self>) {
        let mut started = false;
        for lane in Lane::ALL {
            while self.busy[lane.index()] < self.lanes.size(lane) {
                let Some((key, job)) = self.queued[lane.index()].pop_back() else {
                    break;
                };
                self.start(key, job, cx);
                started = true;
            }
        }
        // Work that starts during a view's render is announced after it,
        // so an activity indicator sees it without a redraw loop.
        if started && !self.notifying {
            self.notifying = true;
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.notifying = false;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn start(&mut self, key: SharedString, job: Job, cx: &mut Context<Self>) {
        let lane = job.lane;
        let run = job.run;
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { run() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.running.remove(&task_key).is_some() {
                    this.busy[lane.index()] -= 1;
                }
                this.settle(task_key, result, cx);
                this.pump(cx);
                cx.notify();
            });
        });
        self.busy[lane.index()] += 1;
        self.running.insert(key, Running { lane, _task: task });
    }

    fn settle(
        &mut self,
        key: SharedString,
        result: Result<Step, DecodeError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Step::Done(image)) => self.store(key, image, cx),
            Ok(Step::Show(image, next)) => {
                self.store(key.clone(), image, cx);
                self.enqueue(key, next);
            }
            Ok(Step::Then(next)) => self.enqueue(key, next),
            Ok(Step::Keep) => {}
            Err(err) if self.holds(&key) => {
                // A revalidation failed: keep the copy shown.
                tracing::debug!("image {key} was not refreshed: {err}");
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

    /// Whether an image for `key` is held, without counting as a use.
    fn holds(&self, key: &SharedString) -> bool {
        self.ready.contains(key) || self.oversized.iter().any(|(k, _)| k == key)
    }

    fn store(&mut self, key: SharedString, image: RenderImage, cx: &mut Context<Self>) {
        let bytes = decode::weight(&image);
        let image = Arc::new(image);
        if let Some(at) = self.oversized.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.oversized.remove(at)
        {
            cx.drop_image(old, None);
        }
        if bytes > self.ready.budget() {
            if let Some(old) = self.ready.remove(&key) {
                cx.drop_image(old, None);
            }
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

    /// Drops `key` from the cache, for example when its file changed. A
    /// job running for it is cancelled: its result is not kept.
    pub fn forget(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        if let Some(running) = self.running.remove(key) {
            self.busy[running.lane.index()] -= 1;
        }
        for queue in &mut self.queued {
            queue.retain(|(k, _)| k != key);
        }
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
        ImageInput::Path(path) => decode::decode(&read_capped(&path, MAX_ENCODED)?, limits),
        ImageInput::Job(_) => Err(DecodeError::Invalid("a job is not decoded".into())),
    }
}

/// Reads at most `max` bytes of the file at `path`; more is an error.
///
/// # Errors
///
/// [`DecodeError::TooLarge`] past `max`, [`DecodeError::Invalid`] if it
/// cannot be read.
pub fn read_capped(path: &std::path::Path, max: u64) -> Result<Vec<u8>, DecodeError> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| DecodeError::Invalid(e.to_string()))?;
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| DecodeError::Invalid(e.to_string()))?;
    if bytes.len() as u64 > max {
        return Err(DecodeError::TooLarge);
    }
    Ok(bytes)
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
        let mut keys: Vec<_> = cache.running.keys().map(ToString::to_string).collect();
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
            for i in 0..=(PAGE_DECODES + MAX_QUEUED) {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(format!("page-{i}"), || input, cx);
            }
            assert_eq!(cache.waiting_in(Lane::Page), MAX_QUEUED);
            // The first queued one was dropped: asking again queues it anew.
            let mut asked = false;
            let first = format!("page-{PAGE_DECODES}");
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
    fn at_most_two_pages_decode_at_once(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let bytes: Arc<[u8]> = png(8, 8).into();
        cache.update(cx, |cache, cx| {
            for i in 0..6 {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(format!("page-{i}"), || input, cx);
            }
            assert_eq!(cache.decoding(), PAGE_DECODES);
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

    fn decoded(w: u32, h: u32) -> RenderImage {
        decode::from_rgba(image::RgbaImage::new(w, h))
    }

    /// A job in `lane` that ends with an 8×8 image.
    fn quick(lane: Lane) -> ImageInput {
        ImageInput::Job(Job::new(lane, || Ok(Step::Done(decoded(8, 8)))))
    }

    /// What used to take two slots for everything: twenty covers, each a
    /// download then a decode, plus a reader page. They no longer queue up
    /// behind two slots: six downloads and four decodes start at once, and
    /// the page starts at once too, whatever the artwork is doing.
    #[gpui::test]
    fn many_images_do_not_serialise_on_two_slots(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let lanes = Lanes::default();
        cache.update(cx, |cache, cx| {
            for i in 0..20 {
                // The download hands its bytes over to the decode lane.
                let job = Job::new(Lane::Fetch, || {
                    Ok(Step::Then(Job::new(Lane::Art, || {
                        Ok(Step::Done(decoded(24, 36)))
                    })))
                });
                cache.request(format!("cover-{i}"), || ImageInput::Job(job), cx);
            }
            for i in 0..20 {
                cache.request(format!("thumb-{i}"), || quick(Lane::Art), cx);
            }
            let now = cache.activity();
            assert_eq!(
                now.fetching, lanes.fetches,
                "six downloads at once, not two"
            );
            assert_eq!(now.decoding, lanes.art, "and four decodes beside them");
            assert_eq!(now.fetches_waiting, 20 - lanes.fetches);
            assert_eq!(now.downloads(), 20);

            let bytes: Arc<[u8]> = png(8, 8).into();
            cache.request("page-1", || ImageInput::Bytes(bytes), cx);
            assert_eq!(
                cache.running_in(Lane::Page),
                1,
                "a page never waits for artwork"
            );
            assert_eq!(cache.in_flight(), 41);
        });

        // Step by step, the lanes stay full until the queues run dry.
        let mut most_at_once = 0;
        while cx.executor().tick() {
            cache.read_with(cx, |cache, _| {
                most_at_once = most_at_once.max(cache.decoding());
                assert!(cache.running_in(Lane::Fetch) <= lanes.fetches);
                assert!(cache.running_in(Lane::Art) <= lanes.art);
            });
        }
        cx.run_until_parked();
        assert!(most_at_once > PAGE_DECODES, "{most_at_once}");
        cache.update(cx, |cache, cx| {
            assert_eq!(cache.in_flight(), 0);
            for i in 0..20 {
                assert!(matches!(
                    cache.request(format!("cover-{i}"), || unreachable!("loaded"), cx),
                    ImageState::Ready(_)
                ));
            }
        });
    }

    #[gpui::test]
    fn a_copy_shown_while_it_is_revalidated_stays_when_that_fails(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let ready = |cx: &mut TestAppContext| {
            cache.update(cx, |cache, cx| {
                match cache.request("cover", || unreachable!("asked once"), cx) {
                    ImageState::Ready(image) => Some(image.size(0).width.0),
                    _ => None,
                }
            })
        };
        cache.update(cx, |cache, cx| {
            let job = Job::new(Lane::Art, || {
                let revalidate = Job::new(Lane::Fetch, || {
                    Err(DecodeError::Invalid("the network is down".into()))
                });
                Ok(Step::Show(decoded(10, 15), revalidate))
            });
            cache.request("cover", || ImageInput::Job(job), cx);
        });
        cx.run_until_parked();
        assert_eq!(ready(cx), Some(10), "the copy, not a failure");

        // A revalidation that brings a new image replaces it.
        let cache2 = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        cache2.update(cx, |cache, cx| {
            let job = Job::new(Lane::Art, || {
                let revalidate = Job::new(Lane::Fetch, || Ok(Step::Done(decoded(20, 30))));
                Ok(Step::Show(decoded(10, 15), revalidate))
            });
            cache.request("cover", || ImageInput::Job(job), cx);
        });
        cx.run_until_parked();
        cache2.update(cx, |cache, cx| {
            let ImageState::Ready(image) = cache.request("cover", || unreachable!(), cx) else {
                panic!("not ready");
            };
            assert_eq!(image.size(0).width.0, 20);
            assert_eq!(cache.used_bytes(), 20 * 30 * 4, "the old copy was released");
        });
    }

    #[test]
    fn lanes_fit_the_machine() {
        assert_eq!(
            Lanes::for_threads(16),
            Lanes {
                pages: 2,
                fetches: 6,
                art: 4
            }
        );
        assert_eq!(
            Lanes::for_threads(4),
            Lanes {
                pages: 2,
                fetches: 2,
                art: 2
            }
        );
        assert_eq!(Lanes::for_threads(1).fetches, 2);
    }

    #[gpui::test]
    fn the_display_scale_is_kept_when_it_makes_sense(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        cache.update(cx, |cache, _| {
            assert!((cache.scale() - DEFAULT_SCALE).abs() < f32::EPSILON);
            cache.set_scale(1.5);
            cache.set_scale(f32::NAN);
            cache.set_scale(0.0);
            assert!((cache.scale() - 1.5).abs() < f32::EPSILON);
        });
    }
}
