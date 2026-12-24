// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The image cache for covers, banners and pages.
//!
//! Callers hand over encoded bytes, a file path or a [`Job`] under a key
//! of their choosing, so the cache needs nothing from the reader or
//! storage crates. Work runs on GPUI's background executor in four
//! lanes, each with its own number of slots ([`Lanes`]):
//!
//! - [`Lane::Page`]: reader pages. They never wait behind artwork.
//! - [`Lane::Fetch`]: downloads, which block on the network.
//! - [`Lane::Thumb`]: artwork already resized on disk, read back. Quick
//!   and small, so it has more slots than decodes, and never waits behind
//!   one.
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
//! What the screen shows is never evicted, whatever the budget: the keys
//! asked for since the cache last told its views to redraw are the ones
//! the frame on screen draws, and only the others make room. A screen
//! whose images add up to more than the budget therefore keeps them all
//! while it shows them, instead of evicting one to load another, which
//! made the next frame ask for the evicted one again: images went blank
//! and came back as fast as they loaded, the first ones drawn first, as
//! they were the least recently used.
//!
//! A screen can ask for images it will likely show soon
//! ([`ImageCache::prefetch`]), such as the rest of a grid: they load only
//! when their lane has nothing else to do, in at most half its slots and
//! never the last free one, never from the network (a copy due a check is
//! checked once a screen asks for it), and only up to a share of the
//! budget ([`PREFETCH_SHARE`]), and they are the first to be evicted, so
//! they never push out an image on screen nor keep one waiting.
//!
//! At the debug level it logs how long each image took, from the first
//! request to the image held, and each job's wait for a slot and run.
//! Keys hold addresses and paths, so the log names them by [`tag`] only.
//!
//! ```ignore
//! let state = cache.update(cx, |cache, cx| cache.request(key, || ImageInput::Path(path), cx));
//! if let ImageState::Ready(image) = state { img(ImageSource::Render(image)) }
//! ```

pub mod art;
#[cfg(test)]
mod bench;
pub mod decode;
pub mod lru;
pub mod thumbs;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Instant,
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

/// Looks up the colour of the thumbnail kept under a key, as RGB, without
/// any disk access; see [`ImageCache::set_tones`].
pub type Tones = Arc<dyn Fn(&str) -> Option<[u8; 3]> + Send + Sync>;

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
    /// Artwork already resized on disk: read back and decoded at its
    /// final size, a few milliseconds each.
    Thumb,
    /// Artwork: decoding and resizing originals, and keeping the resized
    /// copies on disk.
    Art,
}

impl Lane {
    /// In the order free slots are filled: thumbnails before decodes, so
    /// one freed is taken by what draws soonest.
    const ALL: [Self; 4] = [Self::Page, Self::Fetch, Self::Thumb, Self::Art];

    fn index(self) -> usize {
        match self {
            Self::Page => 0,
            Self::Fetch => 1,
            Self::Thumb => 2,
            Self::Art => 3,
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
    /// When it was made: its wait for a slot starts here.
    born: Instant,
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
            born: Instant::now(),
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
/// limit of HTTP/1.1 clients. With [`ImageCache::with_download_threads`]
/// each runs on a thread of its own, so a download blocked on the network
/// never holds one of GPUI's background threads.
pub const MAX_FETCHES: usize = 6;

/// Artwork decodes running at once, at most ([`Lanes::for_machine`]).
/// Artwork is capped far below pages ([`art::MAX_PIXELS`]).
pub const MAX_ART_DECODES: usize = 4;

/// Artwork jobs running at once, thumbnail reads and decodes together, at
/// most ([`Lanes::for_machine`]). A thumbnail is at most the size it is
/// drawn at, so twice the decodes is still little memory.
pub const MAX_ARTWORK: usize = 2 * MAX_ART_DECODES;

/// How many jobs of each lane run at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lanes {
    /// [`Lane::Page`] slots.
    pub pages: usize,
    /// [`Lane::Fetch`] slots.
    pub fetches: usize,
    /// [`Lane::Art`] slots.
    pub art: usize,
    /// [`Lane::Thumb`] and [`Lane::Art`] slots together: thumbnails may
    /// take every one of them, decodes at most [`Lanes::art`]. At least
    /// `art`.
    pub artwork: usize,
}

impl Lanes {
    /// Sizes for a machine with `threads` hardware threads, the size of
    /// GPUI's background pool. Pages and artwork run in that pool, and
    /// together they leave at least one of its threads free whenever the
    /// machine has four or more, so a page always finds one: always
    /// [`PAGE_DECODES`] pages, and artwork gets what is left, between one
    /// and [`MAX_ARTWORK`], of which decodes take at most
    /// [`MAX_ART_DECODES`]. Downloads run on threads of their own
    /// ([`ImageCache::with_download_threads`]): always [`MAX_FETCHES`].
    #[must_use]
    pub fn for_threads(threads: usize) -> Self {
        let free = threads.saturating_sub(PAGE_DECODES + 1);
        Self {
            pages: PAGE_DECODES,
            fetches: MAX_FETCHES,
            art: free.clamp(1, MAX_ART_DECODES),
            artwork: free.clamp(1, MAX_ARTWORK),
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
            Lane::Thumb => self.artwork,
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
            artwork: MAX_ARTWORK,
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
    /// Downloads waiting for a slot, revalidations included.
    pub fetches_waiting: usize,
    /// Decodes running, pages and artwork, thumbnails included.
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

/// The lanes covers and banners load in.
const ARTWORK_LANES: [Lane; 3] = [Lane::Fetch, Lane::Thumb, Lane::Art];

/// The share of the budget prefetched images may fill, the images held
/// for any other reason included: prefetching stops there, so it never
/// evicts anything and leaves room for what the screen asks for next.
pub const PREFETCH_SHARE: (usize, usize) = (3, 4);

/// Images larger than the whole budget kept at once: two pages of a long
/// strip can be on screen together. At the decode limits each can weigh
/// up to 256 MiB, so this stays small.
pub const MAX_OVERSIZED: usize = 2;

/// Requests waiting in one lane at most. A list scrolled fast asks for
/// far more images than it ends up showing; past this, the requests that
/// have waited longest without being asked for again are dropped, and
/// their keys are deferred: asking for them again does nothing until a
/// job ends and frees a slot, then a view that still shows one asks anew.
/// Only requests not yet begun are dropped: the next step of one that has
/// (a download after its copy on disk was looked for, a decode after its
/// download) is kept, or a screen asking for more than this at once
/// started its images over and over, downloading them again each time,
/// and none ever arrived.
/// A download already running cannot be stopped (the request blocks),
/// but it finishes into the disk cache for next time.
///
/// Revalidations of images already shown wait apart, behind every other
/// request of their lane, and are never dropped: there is at most one per
/// image held.
pub const MAX_QUEUED: usize = 64;

/// The display scale assumed until [`ImageCache::set_scale`] is called:
/// sharp on screens up to twice the logical resolution.
pub const DEFAULT_SCALE: f32 = 2.0;

/// A job that started. It counts against its lane until its work really
/// ends, even when its key was forgotten meanwhile: the thread is still
/// busy.
struct Running {
    key: SharedString,
    lane: Lane,
    /// It revalidates an image already shown (or follows such a job): its
    /// failure keeps what is shown, and never marks the key failed.
    revalidation: bool,
    /// It was prefetched and nothing asked for it since: its result is
    /// kept only within [`PREFETCH_SHARE`], never leads to the network, and
    /// no view is told when it ends.
    prefetch: bool,
    /// The cache's prefetch epoch when it started: a prefetch cancelled or
    /// replaced since does not go on to its next step.
    epoch: u64,
    /// When it started, for the log.
    started: Instant,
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
    /// Jobs started and not yet ended, by id.
    running: HashMap<u64, Running>,
    /// The job whose result each key waits for. A key is in at most one
    /// of this map, the queues and the revalidations; it may also be
    /// ready, while a copy is revalidated.
    current: HashMap<SharedString, u64>,
    next_job: u64,
    /// Jobs running per lane, by [`Lane::index`].
    busy: [usize; 4],
    /// Per lane, keys waiting for a free slot, least recently requested
    /// first. The newest request runs first: it is what the view shows now.
    queued: [VecDeque<(SharedString, Job)>; 4],
    /// Per lane, work for images already held (revalidations and what
    /// follows them), oldest first. Run when the lane has nothing else.
    refresh: [VecDeque<(SharedString, Job)>; 4],
    /// Per lane, images a screen will likely show soon, in the order it
    /// gave; see [`ImageCache::prefetch`]. Run after everything else.
    prefetch: [VecDeque<(SharedString, Job)>; 4],
    /// Counts the calls to [`ImageCache::prefetch`] and
    /// [`ImageCache::cancel_prefetch`].
    prefetch_epoch: u64,
    /// The revalidations of prefetched copies, waiting until a screen asks
    /// for their image: a prefetch never reaches the network, and a copy
    /// asked for is checked then, as one loaded for the screen would be.
    parked: HashMap<SharedString, Job>,
    /// The colour of a held thumbnail, by key, for its placeholder; see
    /// [`ImageCache::placeholder_color`].
    tones: Option<Tones>,
    /// Keys whose request was dropped from a full queue; see
    /// [`MAX_QUEUED`].
    deferred: HashSet<SharedString>,
    /// Keys whose queued job is the next step of one that ran: never
    /// dropped from a full queue.
    continued: HashSet<SharedString>,
    failed: HashMap<SharedString, DecodeError>,
    limits: DecodeLimits,
    lanes: Lanes,
    /// Downloads run on threads of their own instead of GPUI's pool.
    download_threads: bool,
    /// The display's scale factor, which artwork is sized for.
    scale: f32,
    /// A notification for started work is on its way.
    notifying: bool,
    /// Artwork jobs ended so far; see [`ImageCache::artwork_finished`].
    artwork_finished: usize,
    /// Images larger than the budget evicted so far; see
    /// [`ImageCache::evictions`].
    evictions: usize,
    /// The keys asked for since the views last heard from the cache: what
    /// the screen draws now. None of them is evicted to make room for
    /// another, even past the budget; see [`ImageCache::request`].
    in_view: HashSet<SharedString>,
    /// The cache told its views something changed since: the next request
    /// starts a new frame's [`ImageCache::in_view`].
    redrawing: bool,
    /// When each key loading now was first asked for, for the log. A key
    /// leaves when its image is held, it fails or it is forgotten.
    asked: HashMap<SharedString, Instant>,
}

impl ImageCache {
    /// A cache that keeps at most `budget` bytes of decoded pixels, plus
    /// [`MAX_OVERSIZED`] images larger than that on their own, with the
    /// largest lanes ([`Lanes::default`]). Every job runs on GPUI's
    /// background executor, which tests can step through.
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
            current: HashMap::new(),
            next_job: 0,
            busy: [0; 4],
            queued: Default::default(),
            refresh: Default::default(),
            prefetch: Default::default(),
            prefetch_epoch: 0,
            parked: HashMap::new(),
            tones: None,
            deferred: HashSet::new(),
            continued: HashSet::new(),
            failed: HashMap::new(),
            limits: DecodeLimits::default(),
            lanes,
            download_threads: false,
            scale: DEFAULT_SCALE,
            notifying: false,
            artwork_finished: 0,
            evictions: 0,
            in_view: HashSet::new(),
            redrawing: false,
            asked: HashMap::new(),
        }
    }

    /// Runs each download on a thread of its own, at most
    /// [`Lanes::fetches`] at once, so downloads blocked on the network
    /// never hold GPUI's background threads, which pages and artwork
    /// share. What the app uses.
    #[must_use]
    pub fn with_download_threads(mut self) -> Self {
        self.download_threads = true;
        self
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

    /// Jobs waiting in `lane`, revalidations included.
    #[must_use]
    pub fn waiting_in(&self, lane: Lane) -> usize {
        self.queued[lane.index()].len() + self.refresh[lane.index()].len()
    }

    /// What the cache is doing now. Cheap: a few counters.
    #[must_use]
    pub fn activity(&self) -> Activity {
        Activity {
            fetching: self.running_in(Lane::Fetch),
            fetches_waiting: self.waiting_in(Lane::Fetch),
            decoding: self.running_in(Lane::Page)
                + self.running_in(Lane::Thumb)
                + self.running_in(Lane::Art),
            decodes_waiting: self.waiting_in(Lane::Page)
                + self.waiting_in(Lane::Thumb)
                + self.waiting_in(Lane::Art),
        }
    }

    /// Images still loading or being revalidated: every job running or
    /// waiting. Cheap.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.activity().total()
    }

    /// Covers and banners still loading: requests of the download and
    /// artwork lanes, running or waiting. Revalidations of images already
    /// shown, prefetches and the reader's pages are not counted. Cheap.
    #[must_use]
    pub fn artwork_loading(&self) -> usize {
        let waiting = ARTWORK_LANES
            .iter()
            .map(|l| self.queued[l.index()].len())
            .sum::<usize>();
        let running = self
            .running
            .values()
            .filter(|r| !r.revalidation && !r.prefetch && ARTWORK_LANES.contains(&r.lane))
            .count();
        waiting + running
    }

    /// How many of the jobs [`ImageCache::artwork_loading`] counts have
    /// ended since the cache was made, whatever their result. It only
    /// grows: the difference between two readings is the work done
    /// between them.
    #[must_use]
    pub fn artwork_finished(&self) -> usize {
        self.artwork_finished
    }

    /// Images evicted to keep the budget since the cache was made. It
    /// only grows, like [`ImageCache::artwork_finished`].
    #[must_use]
    pub fn evictions(&self) -> usize {
        self.ready.evicted() + self.evictions
    }

    /// Tells the views observing the cache that something changed. They
    /// draw again, asking for what they show: those requests make up the
    /// next [`ImageCache::in_view`].
    fn notify_views(&mut self, cx: &mut Context<Self>) {
        self.redrawing = true;
        cx.notify();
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
    ///
    /// The key counts as on screen until the views are next told to
    /// redraw, and is not evicted meanwhile (see the module docs): ask
    /// only for what the frame draws, and use [`ImageCache::prefetch`]
    /// for the rest.
    pub fn request(
        &mut self,
        key: impl Into<SharedString>,
        input: impl FnOnce() -> ImageInput,
        cx: &mut Context<Self>,
    ) -> ImageState {
        let key = key.into();
        if self.redrawing {
            // The first request since the views were told to draw again:
            // a new frame, which asks anew for everything it shows.
            self.redrawing = false;
            self.in_view.clear();
        }
        self.in_view.insert(key.clone());
        if let Some(image) = self.ready.get(&key) {
            let image = Arc::clone(image);
            // Prefetched from a copy due a check, and on screen now.
            if let Some(job) = self.parked.remove(&key) {
                self.enqueue(key, job, true, false);
                self.pump(cx);
            }
            return ImageState::Ready(image);
        }
        // Evicted before it was asked for: what loads now checks anew.
        self.parked.remove(&key);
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
        if let Some(id) = self.current.get(&key) {
            // Prefetched and now asked for: it loads like a request.
            if let Some(job) = self.running.get_mut(id)
                && job.prefetch
            {
                job.prefetch = false;
                self.asked.entry(key).or_insert_with(Instant::now);
            }
            return ImageState::Loading;
        }
        if self.deferred.contains(&key) {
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
        // Its image is not held any more (it was evicted while its
        // revalidation waited): the revalidation goes, and a request in its
        // own right takes its place, which reads the copy on disk first. A
        // prefetch waiting for it gives way the same.
        for queue in self.refresh.iter_mut().chain(&mut self.prefetch) {
            queue.retain(|(k, _)| *k != key);
        }
        let job = input().into_job(self.limits);
        if self.asked.len() >= MAX_FAILED {
            // Keys dropped from a full queue and never asked for again.
            self.asked.clear();
        }
        self.asked.entry(key.clone()).or_insert(job.born);
        self.enqueue(key, job, false, false);
        self.pump(cx);
        ImageState::Loading
    }

    /// Queues `job` for `key`: with the revalidations if it is one, else
    /// with the requests. A request's next step (`continued`) is never
    /// dropped from a full queue; the request that waited longest and has
    /// not begun is, if there is one.
    fn enqueue(&mut self, key: SharedString, job: Job, revalidation: bool, continued: bool) {
        let lane = job.lane.index();
        if revalidation {
            self.refresh[lane].push_back((key, job));
            return;
        }
        if continued {
            self.continued.insert(key.clone());
        }
        let queue = &mut self.queued[lane];
        queue.push_back((key, job));
        if queue.len() > MAX_QUEUED
            && let Some(at) = queue.iter().position(|(k, _)| !self.continued.contains(k))
            && let Some((dropped, _)) = queue.remove(at)
        {
            self.deferred.insert(dropped);
        }
    }

    /// Starts queued jobs while their lanes have free slots, pages first;
    /// in each lane, requests before revalidations, and prefetches last.
    fn pump(&mut self, cx: &mut Context<Self>) {
        let mut started = false;
        for lane in Lane::ALL {
            let at = lane.index();
            while self.has_slot(lane) {
                let next = self.queued[at]
                    .pop_back()
                    .map(|(k, j)| (k, j, false))
                    .or_else(|| self.refresh[at].pop_front().map(|(k, j)| (k, j, true)));
                let Some((key, job, revalidation)) = next else {
                    break;
                };
                self.start(key, job, revalidation, false, cx);
                started = true;
            }
        }
        self.pump_prefetch(cx);
        // Work that starts during a view's render is announced after it,
        // so an activity indicator sees it without a redraw loop.
        if started && !self.notifying {
            self.notifying = true;
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.notifying = false;
                    this.notify_views(cx);
                });
            })
            .detach();
        }
    }

    /// Whether a job of `lane` may start now. Thumbnails and decodes share
    /// the artwork slots, and decodes take at most their own share.
    fn has_slot(&self, lane: Lane) -> bool {
        let artwork = self.busy[Lane::Thumb.index()] + self.busy[Lane::Art.index()];
        let artwork_free = artwork < self.lanes.artwork.max(self.lanes.art);
        match lane {
            Lane::Page | Lane::Fetch => self.busy[lane.index()] < self.lanes.size(lane),
            Lane::Thumb => artwork_free,
            Lane::Art => artwork_free && self.busy[lane.index()] < self.lanes.art,
        }
    }

    /// Starts prefetches while there is room for them: in a lane with
    /// nothing else waiting, while the images held are within
    /// [`PREFETCH_SHARE`] of the budget, and within
    /// [`ImageCache::prefetch_room`].
    fn pump_prefetch(&mut self, cx: &mut Context<Self>) {
        for lane in Lane::ALL {
            let at = lane.index();
            while !self.prefetch[at].is_empty()
                && self.queued[at].is_empty()
                && self.refresh[at].is_empty()
                && self.prefetch_room(lane)
                && self.used_bytes() < self.prefetch_limit()
            {
                let Some((key, job)) = self.prefetch[at].pop_front() else {
                    break;
                };
                if !self.known(&key) {
                    self.start(key, job, false, true, cx);
                }
            }
        }
    }

    /// Whether one more prefetch may start in `lane`. Prefetches take at
    /// most half of a lane's slots, decodes half of theirs and thumbnails
    /// half of the artwork slots decodes do not, and never the last free
    /// slot of a lane or of the artwork slots, so a request for the
    /// screen always finds one at once. A lane of one slot prefetches
    /// nothing, nor does anything reach the network.
    fn prefetch_room(&self, lane: Lane) -> bool {
        let running = self
            .running
            .values()
            .filter(|r| r.prefetch && r.lane == lane)
            .count();
        let busy = self.busy[lane.index()];
        let artwork = self.lanes.artwork.max(self.lanes.art);
        let artwork_busy = self.busy[Lane::Thumb.index()] + self.busy[Lane::Art.index()];
        match lane {
            Lane::Fetch => false,
            Lane::Page => running < self.lanes.pages / 2 && busy + 1 < self.lanes.pages,
            Lane::Art => {
                running < self.lanes.art / 2
                    && busy + 1 < self.lanes.art
                    && artwork_busy + 1 < artwork
            }
            Lane::Thumb => {
                running < (artwork - self.lanes.art / 2) / 2 && artwork_busy + 1 < artwork
            }
        }
    }

    /// The bytes held past which nothing more is prefetched.
    fn prefetch_limit(&self) -> usize {
        self.budget() / PREFETCH_SHARE.1 * PREFETCH_SHARE.0
    }

    /// Whether `key` is held, loading, waiting or failed: anything but a
    /// key the cache knows nothing of.
    fn known(&self, key: &SharedString) -> bool {
        self.holds(key)
            || self.current.contains_key(key)
            || self.failed.contains_key(key)
            || self.deferred.contains(key)
            || self
                .queued
                .iter()
                .chain(&self.refresh)
                .any(|q| q.iter().any(|(k, _)| k == key))
    }

    /// Loads `items` ahead of time, in the order given, so a screen's
    /// images are held before it shows them: the rest of a grid, say. They
    /// load only when their lane has nothing else to do and the images
    /// held fill less than [`PREFETCH_SHARE`] of the budget, and are
    /// evicted before anything else. A job that would download is not
    /// prefetched; a key held or loading already is skipped. Each call
    /// replaces what an earlier one left waiting.
    ///
    /// A prefetched image asked for while it loads loads as a request; one
    /// asked for once held is a request like any other, and becomes the
    /// most recently used. A copy due a check with the server is held as it
    /// is, and checked only once a screen asks for it, as a copy loaded for
    /// the screen would be: nothing prefetched reaches the network.
    pub fn prefetch(
        &mut self,
        items: impl IntoIterator<Item = (SharedString, Job)>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_prefetch();
        for (key, job) in items {
            if job.lane != Lane::Fetch && !self.known(&key) {
                self.prefetch[job.lane.index()].push_back((key, job));
            }
        }
        self.pump(cx);
    }

    /// Drops the prefetches still waiting, for when the screen that asked
    /// for them is left. Those running finish, and are kept if there is
    /// room.
    pub fn cancel_prefetch(&mut self) {
        for queue in &mut self.prefetch {
            queue.clear();
        }
        self.prefetch_epoch += 1;
    }

    /// Counts the calls to [`ImageCache::prefetch`] and
    /// [`ImageCache::cancel_prefetch`], so a screen can tell its prefetch
    /// was cancelled or replaced since it asked.
    #[must_use]
    pub fn prefetch_epoch(&self) -> u64 {
        self.prefetch_epoch
    }

    /// Prefetches waiting to start.
    #[must_use]
    pub fn prefetch_waiting(&self) -> usize {
        self.prefetch.iter().map(VecDeque::len).sum()
    }

    /// Looks up the colours of thumbnails kept on disk, for
    /// [`ImageCache::placeholder_color`].
    pub fn set_tones(&mut self, tones: Tones) {
        self.tones = Some(tones);
    }

    /// The colour to draw while the image under `key` loads: the average
    /// colour of its resized copy on disk, when there is one. Cheap: no
    /// disk access.
    #[must_use]
    pub fn placeholder_color(&self, key: &str) -> Option<gpui::Hsla> {
        let [r, g, b] = (self.tones.as_ref()?)(key)?;
        let channel = |c: u8| f32::from(c) / 255.0;
        Some(
            gpui::Rgba {
                r: channel(r),
                g: channel(g),
                b: channel(b),
                a: 1.0,
            }
            .into(),
        )
    }

    fn start(
        &mut self,
        key: SharedString,
        job: Job,
        revalidation: bool,
        prefetch: bool,
        cx: &mut Context<Self>,
    ) {
        // Out of its queue: nothing left there to keep from being dropped.
        self.continued.remove(&key);
        let lane = job.lane;
        let run = job.run;
        let epoch = self.prefetch_epoch;
        tracing::debug!(
            image = %tag(&key),
            ?lane,
            revalidation,
            prefetch,
            waited_us = micros(job.born),
            "image job started"
        );
        let id = self.next_job;
        self.next_job += 1;
        let threaded = lane == Lane::Fetch && self.download_threads;
        let task = cx.spawn(async move |this, cx| {
            let result = if threaded {
                // Polled in the background: the UI thread wakes once, when
                // the download ends.
                let executor = cx.background_executor().clone();
                cx.background_executor()
                    .spawn(on_own_thread(run, executor))
                    .await
            } else {
                cx.background_executor().spawn(async move { run() }).await
            };
            let _ = this.update(cx, |this, cx| this.end(id, result, cx));
        });
        self.busy[lane.index()] += 1;
        self.current.insert(key.clone(), id);
        self.running.insert(
            id,
            Running {
                key,
                lane,
                revalidation,
                prefetch,
                epoch,
                started: Instant::now(),
                _task: task,
            },
        );
    }

    /// Job `id` ended with `result`: its slot is free, and the result is
    /// kept unless its key was forgotten meanwhile.
    fn end(&mut self, id: u64, result: Result<Step, DecodeError>, cx: &mut Context<Self>) {
        let Some(job) = self.running.remove(&id) else {
            return;
        };
        self.busy[job.lane.index()] -= 1;
        tracing::debug!(
            image = %tag(&job.key),
            lane = ?job.lane,
            ran_us = micros(job.started),
            "image job ended"
        );
        if !job.revalidation && !job.prefetch && ARTWORK_LANES.contains(&job.lane) {
            self.artwork_finished += 1;
        }
        // A slot is free: deferred requests may ask again.
        let deferred = !self.deferred.is_empty();
        self.deferred.clear();
        if self.current.get(&job.key) == Some(&id) {
            self.current.remove(&job.key);
            if job.prefetch {
                self.settle_prefetch(job.key, result, job.epoch, cx);
            } else {
                self.settle(job.key, result, job.revalidation, cx);
            }
        }
        self.pump(cx);
        // A prefetch is on no screen: its views have nothing to redraw.
        if !job.prefetch || deferred {
            self.notify_views(cx);
        }
    }

    /// What a prefetch started at `epoch` ended with: an image to hold if
    /// there is room, a next step off the network to prefetch next unless
    /// the prefetch was cancelled or replaced since, or nothing. A copy due
    /// a check is held and its check parked until a screen asks for it.
    /// Its failure is not remembered: a request finds it out again, or not.
    fn settle_prefetch(
        &mut self,
        key: SharedString,
        result: Result<Step, DecodeError>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Step::Done(image)) => {
                self.keep_prefetched(key, image, cx);
            }
            Ok(Step::Show(image, next)) => {
                if self.keep_prefetched(key.clone(), image, cx) {
                    if self.parked.len() >= MAX_FAILED {
                        self.parked.clear();
                    }
                    self.parked.insert(key, next);
                }
            }
            Ok(Step::Then(next)) if next.lane != Lane::Fetch && epoch == self.prefetch_epoch => {
                // Begun, so finished first.
                self.prefetch[next.lane.index()].push_front((key, next));
            }
            Ok(Step::Then(_) | Step::Keep) => {}
            Err(err) => tracing::debug!(image = %tag(&key), "image not prefetched: {err}"),
        }
    }

    /// Holds a prefetched image as the least recently used, if it fits
    /// within [`PREFETCH_SHARE`]; else prefetching stops. Whether it is
    /// held.
    fn keep_prefetched(
        &mut self,
        key: SharedString,
        image: RenderImage,
        cx: &mut Context<Self>,
    ) -> bool {
        let bytes = decode::weight(&image);
        if self.holds(&key) {
            return false;
        }
        if self.used_bytes() + bytes > self.prefetch_limit() {
            for queue in &mut self.prefetch {
                queue.clear();
            }
            return false;
        }
        let in_view = &self.in_view;
        for old in self
            .ready
            .insert_keeping(key, Arc::new(image), bytes, true, |k| in_view.contains(k))
        {
            cx.drop_image(old, None);
        }
        true
    }

    fn settle(
        &mut self,
        key: SharedString,
        result: Result<Step, DecodeError>,
        revalidation: bool,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Step::Done(image)) => self.store(key, image, cx),
            Ok(Step::Show(image, next)) => {
                self.store(key.clone(), image, cx);
                self.enqueue(key, next, true, false);
            }
            Ok(Step::Then(next)) => self.enqueue(key, next, revalidation, true),
            Ok(Step::Keep) => {
                self.asked.remove(&key);
            }
            Err(err) if revalidation || self.holds(&key) => {
                // A revalidation failed: keep the copy shown, if it still
                // is; an evicted one loads from disk when asked for again.
                tracing::debug!(image = %tag(&key), "image not refreshed: {err}");
            }
            Err(err) => {
                tracing::debug!(image = %tag(&key), "image did not load: {err}");
                self.asked.remove(&key);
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
        if let Some(asked) = self.asked.remove(&key) {
            tracing::debug!(image = %tag(&key), total_us = micros(asked), "image ready");
        }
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
                self.evictions += 1;
                cx.drop_image(old, None);
            }
        } else {
            let in_view = &self.in_view;
            for old in self
                .ready
                .insert_keeping(key, image, bytes, false, |k| in_view.contains(k))
            {
                cx.drop_image(old, None);
            }
        }
    }

    /// Whether a job for `key` has started and not ended: one
    /// [`ImageCache::forget`] would leave running in its lane.
    #[must_use]
    pub fn is_running(&self, key: &SharedString) -> bool {
        self.current.contains_key(key)
    }

    /// Drops `key` from the cache, for example when its file changed. The
    /// result of a job running for it is not kept; the job still counts
    /// against its lane until it really ends.
    pub fn forget(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        self.current.remove(key);
        for queue in self
            .queued
            .iter_mut()
            .chain(&mut self.refresh)
            .chain(&mut self.prefetch)
        {
            queue.retain(|(k, _)| k != key);
        }
        self.deferred.remove(key);
        self.continued.remove(key);
        self.failed.remove(key);
        self.asked.remove(key);
        self.parked.remove(key);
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

/// A short, stable name for `key` in the log: the first bytes of its
/// SHA-256. Keys hold addresses and file paths, which the log never shows.
#[must_use]
pub fn tag(key: &str) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let digest = sha2::Sha256::digest(key.as_bytes());
    let mut out = String::with_capacity(12);
    for b in &digest[..6] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Microseconds since `since`, for the log.
fn micros(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// How often a download on a thread of its own is checked for its end.
/// Far below the time any download takes, and few wake-ups: at most
/// [`MAX_FETCHES`] downloads run at once.
pub const DOWNLOAD_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Runs `run` on a thread of its own and waits for it without holding
/// any executor thread. A thread that cannot be started is a failure.
///
/// The end is polled on a timer rather than woken by the thread: GPUI's
/// test scheduler refuses wake-ups from threads it does not run, and one
/// path for the app and its tests keeps this tested. The caller polls
/// from the background executor, so the UI thread wakes only when the
/// download ends.
async fn on_own_thread(
    run: Box<dyn FnOnce() -> Result<Step, DecodeError> + Send>,
    executor: gpui::BackgroundExecutor,
) -> Result<Step, DecodeError> {
    let slot = Arc::new(std::sync::Mutex::new(None));
    let filled = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("image-download".into())
        .spawn(move || {
            // A panic leaves the slot empty and is reported below.
            let result = run();
            *filled
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        });
    let thread = match spawned {
        Ok(thread) => thread,
        Err(e) => {
            return Err(DecodeError::Invalid(format!(
                "cannot start a download thread: {e}"
            )));
        }
    };
    loop {
        executor.timer(DOWNLOAD_POLL).await;
        if thread.is_finished() {
            let result = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            return result.unwrap_or_else(|| {
                Err(DecodeError::Invalid("the download thread panicked".into()))
            });
        }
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
    use gpui::{AppContext as _, Entity, TestAppContext};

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

    /// Keys whose job is running now.
    fn decoding_keys(cache: &ImageCache) -> Vec<String> {
        let mut keys: Vec<_> = cache.current.keys().map(ToString::to_string).collect();
        keys.sort();
        keys
    }

    /// A download on a thread of its own that blocks until the returned
    /// sender sends, then ends with a `w`×`h` image.
    fn blocked(w: u32, h: u32) -> (std::sync::mpsc::Sender<()>, ImageInput) {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let job = Job::new(Lane::Fetch, move || {
            let _ = wait.recv();
            Ok(Step::Done(decoded(w, h)))
        });
        (go, ImageInput::Job(job))
    }

    /// Runs the executor until `done` holds, letting download threads
    /// finish meanwhile.
    fn wait_for(
        cache: &Entity<ImageCache>,
        cx: &mut TestAppContext,
        done: impl Fn(&ImageCache) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if cache.read_with(cx, |c, _| done(c)) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(2));
            cx.executor().advance_clock(DOWNLOAD_POLL);
        }
    }

    fn threaded(cx: &mut TestAppContext, fetches: usize) -> Entity<ImageCache> {
        let lanes = Lanes {
            fetches,
            ..Lanes::default()
        };
        cx.new(|_| ImageCache::with_lanes(DEFAULT_BUDGET, lanes).with_download_threads())
    }

    #[gpui::test]
    fn the_newest_request_is_started_first(cx: &mut TestAppContext) {
        let cache = threaded(cx, 2);
        let mut gates = Vec::new();
        cache.update(cx, |cache, cx| {
            for key in ["busy-1", "busy-2", "passed", "older", "newest"] {
                let (go, input) = blocked(8, 8);
                gates.push(go);
                cache.request(key, || input, cx);
            }
            assert_eq!(decoding_keys(cache), ["busy-1", "busy-2"]);
        });
        // A slot frees up: the newest request gets it.
        gates[0].send(()).unwrap();
        wait_for(&cache, cx, |c| !c.current.contains_key("busy-1"));
        cache.update(cx, |cache, cx| {
            assert_eq!(decoding_keys(cache), ["busy-2", "newest"]);
            // Asked for again, an older request is the newest.
            cache.request("passed", || unreachable!("already queued"), cx);
        });
        gates[1].send(()).unwrap();
        wait_for(&cache, cx, |c| !c.current.contains_key("busy-2"));
        cache.read_with(cx, |cache, _| {
            assert_eq!(decoding_keys(cache), ["newest", "passed"]);
        });
        drop(gates);
        wait_for(&cache, cx, |c| c.in_flight() == 0);
    }

    #[gpui::test]
    fn a_page_starts_while_every_download_is_blocked(cx: &mut TestAppContext) {
        let cache = threaded(cx, MAX_FETCHES);
        let mut gates = Vec::new();
        let bytes: Arc<[u8]> = png(8, 8).into();
        cache.update(cx, |cache, cx| {
            for i in 0..MAX_FETCHES {
                let (go, input) = blocked(8, 8);
                gates.push(go);
                cache.request(format!("cover-{i}"), || input, cx);
            }
            cache.request("page", || ImageInput::Bytes(bytes), cx);
        });
        // The downloads hold threads of their own, not the executor: the
        // page decodes while all of them are still blocked.
        cx.run_until_parked();
        cache.update(cx, |cache, cx| {
            assert_eq!(cache.running_in(Lane::Fetch), MAX_FETCHES);
            assert!(matches!(
                cache.request("page", || unreachable!("decoded"), cx),
                ImageState::Ready(_)
            ));
            // Forgetting a blocked download keeps its slot taken: its
            // thread is still busy.
            cache.forget(&"cover-0".into(), cx);
            assert_eq!(cache.running_in(Lane::Fetch), MAX_FETCHES);
        });
        gates[0].send(()).unwrap();
        wait_for(&cache, cx, |c| c.running_in(Lane::Fetch) == MAX_FETCHES - 1);
        cache.update(cx, |cache, cx| {
            assert!(
                matches!(
                    cache.request(
                        "cover-0",
                        || ImageInput::Job(Job::new(Lane::Art, || Ok(Step::Keep))),
                        cx
                    ),
                    ImageState::Loading
                ),
                "its result was not kept"
            );
        });
        drop(gates);
        wait_for(&cache, cx, |c| c.in_flight() == 0);
    }

    /// A cover shown from disk whose revalidation (which fails: offline)
    /// waits behind a blocked download, then evicted by another image.
    /// Returns the cache and the blocked download's gate.
    fn evicted_while_revalidating(
        cx: &mut TestAppContext,
    ) -> (Entity<ImageCache>, std::sync::mpsc::Sender<()>) {
        // Room for one 10×15 image.
        let lanes = Lanes {
            fetches: 1,
            ..Lanes::default()
        };
        let cache = cx.new(|_| ImageCache::with_lanes(10 * 15 * 4, lanes).with_download_threads());
        let (go, input) = blocked(8, 8);
        cache.update(cx, |cache, cx| {
            cache.request("busy", || input, cx);
            cache.request("cover", || ImageInput::Job(stale_offline()), cx);
        });
        wait_for(&cache, cx, |c| c.holds(&"cover".into()));
        cache.update(cx, |cache, cx| {
            let other = Job::new(Lane::Art, || Ok(Step::Done(decoded(10, 15))));
            cache.request("other", || ImageInput::Job(other), cx);
        });
        wait_for(&cache, cx, |c| !c.holds(&"cover".into()));
        cache.read_with(cx, |cache, _| {
            assert_eq!(cache.refresh[Lane::Fetch.index()].len(), 1, "still waiting");
        });
        (cache, go)
    }

    /// A copy from disk, shown while a revalidation that fails runs.
    fn stale_offline() -> Job {
        Job::new(Lane::Art, || {
            let revalidate = Job::new(Lane::Fetch, || {
                Err(DecodeError::Invalid("the network is down".into()))
            });
            Ok(Step::Show(decoded(10, 15), revalidate))
        })
    }

    #[gpui::test]
    fn an_evicted_image_asked_for_again_loads_without_waiting_for_its_revalidation(
        cx: &mut TestAppContext,
    ) {
        let (cache, go) = evicted_while_revalidating(cx);
        let mut asked = false;
        cache.update(cx, |cache, cx| {
            cache.request(
                "cover",
                || {
                    asked = true;
                    ImageInput::Job(stale_offline())
                },
                cx,
            );
        });
        assert!(asked, "a request of its own, not the queued revalidation");
        cx.run_until_parked();
        cache.update(cx, |cache, cx| {
            assert!(matches!(
                cache.request("cover", || unreachable!("shown from disk"), cx),
                ImageState::Ready(_)
            ));
        });
        drop(go);
        wait_for(&cache, cx, |c| c.in_flight() == 0);
        cache.read_with(cx, |cache, _| assert!(!cache.failed.contains_key("cover")));
    }

    #[gpui::test]
    fn a_failed_revalidation_of_an_evicted_image_does_not_fail_it(cx: &mut TestAppContext) {
        let (cache, go) = evicted_while_revalidating(cx);
        // The download frees the lane; the revalidation runs and fails.
        drop(go);
        wait_for(&cache, cx, |c| c.in_flight() == 0);
        cache.read_with(cx, |cache, _| {
            assert!(
                !cache.failed.contains_key("cover"),
                "not failed for the session"
            );
        });
        // Asked for again, it loads from disk.
        let mut asked = false;
        cache.update(cx, |cache, cx| {
            cache.request(
                "cover",
                || {
                    asked = true;
                    ImageInput::Job(stale_offline())
                },
                cx,
            );
        });
        assert!(asked);
        wait_for(&cache, cx, |c| c.in_flight() == 0);
        cache.update(cx, |cache, cx| {
            assert!(matches!(
                cache.request("cover", || unreachable!("loaded"), cx),
                ImageState::Ready(_)
            ));
        });
    }

    #[gpui::test]
    fn a_revalidation_outlasts_many_newer_requests(cx: &mut TestAppContext) {
        let cache = threaded(cx, 1);
        let (go, input) = blocked(8, 8);
        cache.update(cx, |cache, cx| {
            // The download lane is busy, so the revalidation must wait.
            cache.request("busy", || input, cx);
            let job = Job::new(Lane::Art, || {
                let revalidate = Job::new(Lane::Fetch, || Ok(Step::Done(decoded(20, 30))));
                Ok(Step::Show(decoded(10, 15), revalidate))
            });
            cache.request("cover", || ImageInput::Job(job), cx);
        });
        wait_for(&cache, cx, |c| c.holds(&"cover".into()));
        cache.update(cx, |cache, cx| {
            for i in 0..(MAX_QUEUED + 10) {
                let job = Job::new(Lane::Fetch, || Ok(Step::Done(decoded(8, 8))));
                cache.request(format!("newer-{i}"), || ImageInput::Job(job), cx);
                // Shown all along.
                assert!(matches!(
                    cache.request("cover", || unreachable!(), cx),
                    ImageState::Ready(_)
                ));
            }
        });
        go.send(()).unwrap();
        wait_for(&cache, cx, |c| c.in_flight() == 0);
        cache.update(cx, |cache, cx| {
            let ImageState::Ready(image) = cache.request("cover", || unreachable!(), cx) else {
                panic!("not ready");
            };
            assert_eq!(image.size(0).width.0, 20, "the revalidation ran");
        });
    }

    /// Covers loading count; a cover's revalidation and a reader page do
    /// not.
    #[gpui::test]
    fn artwork_loading_counts_covers_only(cx: &mut TestAppContext) {
        // One download slot, on a thread of its own.
        let cache = threaded(cx, 1);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        cache.update(cx, |cache, cx| {
            let job = Job::new(Lane::Art, move || {
                let revalidate = Job::new(Lane::Fetch, move || {
                    let _ = wait.recv();
                    Ok(Step::Done(decoded(20, 30)))
                });
                Ok(Step::Show(decoded(10, 15), revalidate))
            });
            cache.request("cover", || ImageInput::Job(job), cx);
            assert_eq!(cache.artwork_loading(), 1);
        });
        // The cover is shown and its revalidation holds the download slot.
        wait_for(&cache, cx, |c| {
            c.holds(&"cover".into()) && c.running_in(Lane::Fetch) == 1
        });
        cache.update(cx, |cache, cx| {
            assert_eq!(cache.artwork_finished(), 1);
            assert_eq!(cache.in_flight(), 1, "the revalidation runs");
            assert_eq!(cache.artwork_loading(), 0, "but it is not a cover loading");
            cache.request("banner", || quick(Lane::Fetch), cx);
            assert_eq!(cache.artwork_loading(), 1, "the banner waits");
            let bytes: Arc<[u8]> = png(8, 8).into();
            cache.request("page-1", || ImageInput::Bytes(bytes), cx);
            assert_eq!(cache.in_flight(), 3);
            assert_eq!(cache.artwork_loading(), 1, "a page is not a cover");
        });
        go.send(()).unwrap();
        wait_for(&cache, cx, |c| c.in_flight() == 0);
        cache.read_with(cx, |cache, _| {
            assert_eq!(
                cache.artwork_finished(),
                2,
                "the cover and the banner; not the revalidation"
            );
        });
    }

    #[gpui::test]
    fn requests_dropped_from_a_long_queue_wait_for_a_free_slot(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let bytes: Arc<[u8]> = png(8, 8).into();
        let first = format!("page-{PAGE_DECODES}");
        cache.update(cx, |cache, cx| {
            for i in 0..=(PAGE_DECODES + MAX_QUEUED) {
                let input = ImageInput::Bytes(Arc::clone(&bytes));
                cache.request(format!("page-{i}"), || input, cx);
            }
            assert_eq!(cache.waiting_in(Lane::Page), MAX_QUEUED);
            // The first queued one was dropped. Asking again in the same
            // frame does no work: no lookup, no queueing, no spin.
            assert!(matches!(
                cache.request(first.clone(), || unreachable!("deferred"), cx),
                ImageState::Loading
            ));
            assert_eq!(cache.waiting_in(Lane::Page), MAX_QUEUED);
        });
        // Once a slot frees, it is asked for anew.
        cx.run_until_parked();
        let mut asked = false;
        cache.update(cx, |cache, cx| {
            cache.request(
                first,
                || {
                    asked = true;
                    ImageInput::Bytes(Arc::clone(&bytes))
                },
                cx,
            );
        });
        assert!(asked, "asked anew after a slot freed");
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
        cache.read_with(cx, |cache, _| {
            assert!(
                !cache.failed.contains_key("cover"),
                "a failed revalidation is not a failed image"
            );
        });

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

    #[gpui::test]
    fn thumbnails_take_every_artwork_slot_and_decodes_only_their_share(cx: &mut TestAppContext) {
        let lanes = Lanes {
            art: 2,
            artwork: 4,
            ..Lanes::default()
        };
        let cache = cx.new(|_| ImageCache::with_lanes(DEFAULT_BUDGET, lanes));
        cache.update(cx, |cache, cx| {
            for i in 0..6 {
                cache.request(format!("decode-{i}"), || quick(Lane::Art), cx);
            }
            assert_eq!(
                cache.running_in(Lane::Art),
                2,
                "decodes keep to their share"
            );
            for i in 0..6 {
                cache.request(format!("thumb-{i}"), || quick(Lane::Thumb), cx);
            }
            assert_eq!(
                cache.running_in(Lane::Thumb),
                2,
                "thumbnails take the slots decodes may not"
            );
        });
        cx.run_until_parked();

        // With no decode waiting, thumbnails take them all.
        let cache = cx.new(|_| ImageCache::with_lanes(DEFAULT_BUDGET, lanes));
        cache.update(cx, |cache, cx| {
            for i in 0..6 {
                cache.request(format!("thumb-{i}"), || quick(Lane::Thumb), cx);
            }
            cache.request("decode", || quick(Lane::Art), cx);
            assert_eq!(cache.running_in(Lane::Thumb), 4);
            assert_eq!(cache.running_in(Lane::Art), 0);
            assert_eq!(cache.activity().decoding, 4);
            assert_eq!(cache.artwork_loading(), 7);
        });
        // A slot freed goes to a thumbnail first: it draws soonest.
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| {
            assert_eq!(cache.in_flight(), 0);
            assert_eq!(cache.artwork_finished(), 7);
        });
    }

    /// A 10×15 image, done in `lane`.
    fn small(lane: Lane) -> Job {
        Job::new(lane, || Ok(Step::Done(decoded(10, 15))))
    }

    /// What a 10×15 image weighs.
    const SMALL: usize = 10 * 15 * 4;

    /// `n` prefetches of small images in the thumbnail lane, keyed
    /// `ahead-<i>`.
    fn ahead(n: usize) -> Vec<(SharedString, Job)> {
        (0..n)
            .map(|i| (format!("ahead-{i}").into(), small(Lane::Thumb)))
            .collect()
    }

    fn is_ready(cache: &Entity<ImageCache>, key: &str, cx: &mut TestAppContext) -> bool {
        cache.update(cx, |cache, cx| {
            matches!(
                cache.request(key.to_owned(), || ImageInput::Job(small(Lane::Thumb)), cx),
                ImageState::Ready(_)
            )
        })
    }

    #[gpui::test]
    fn a_prefetch_stays_within_its_share_and_evicts_nothing(cx: &mut TestAppContext) {
        // Room for eight; prefetches fill at most six of them.
        let cache = cx.new(|_| ImageCache::new(SMALL * 8));
        cache.update(cx, |cache, cx| {
            for key in ["shown-1", "shown-2"] {
                cache.request(key, || ImageInput::Job(small(Lane::Thumb)), cx);
            }
        });
        cx.run_until_parked();
        cache.update(cx, |cache, cx| cache.prefetch(ahead(20), cx));
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| {
            assert_eq!(
                cache.used_bytes(),
                SMALL * 6,
                "three quarters of the budget"
            );
            assert_eq!(cache.prefetch_waiting(), 0, "it stopped once full");
            assert!(cache.ready.contains(&"shown-1".into()));
            assert!(cache.ready.contains(&"shown-2".into()));
            // In the order given, three at a time: the last two started
            // together, and either may have been the one to fit.
            for key in ["ahead-0", "ahead-1", "ahead-2"] {
                assert!(cache.ready.contains(&key.into()), "{key}");
            }
            let held = (3..20)
                .filter(|i| cache.ready.contains(&format!("ahead-{i}").into()))
                .collect::<Vec<_>>();
            assert!(held == [3] || held == [4], "{held:?}");
        });
        // A prefetched image is there at once.
        assert!(is_ready(&cache, "ahead-2", cx));
    }

    #[gpui::test]
    fn more_images_begun_than_a_queue_holds_all_arrive_and_start_once(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // Each image looks for its copy on disk, finds none, downloads and
        // decodes: far more of them at once than a queue holds.
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let begun = Arc::new(AtomicUsize::new(0));
        let n = MAX_QUEUED * 3;
        let frame = |cx: &mut TestAppContext| {
            (0..n)
                .filter(|i| {
                    let begun = Arc::clone(&begun);
                    cache.update(cx, |cache, cx| {
                        let input = move || {
                            ImageInput::Job(Job::new(Lane::Thumb, move || {
                                begun.fetch_add(1, Ordering::SeqCst);
                                Ok(Step::Then(Job::new(Lane::Fetch, || {
                                    Ok(Step::Then(Job::new(Lane::Art, || {
                                        Ok(Step::Done(decoded(10, 15)))
                                    })))
                                })))
                            }))
                        };
                        matches!(
                            cache.request(format!("card-{i}"), input, cx),
                            ImageState::Ready(_)
                        )
                    })
                })
                .count()
        };
        // A frame after every step, as each image that arrives redraws
        // the screen, which asks for all of them again.
        let mut steps = 0;
        while frame(cx) < n {
            steps += 1;
            assert!(steps < 20_000, "the images never arrived");
            cx.executor().tick();
        }
        assert_eq!(begun.load(Ordering::SeqCst), n, "each one began once");
    }

    #[gpui::test]
    fn a_screen_larger_than_the_budget_keeps_every_image_it_shows(cx: &mut TestAppContext) {
        // Twelve on screen, a budget of eight: before, each image loaded
        // evicted one the next frame asked for again, for ever.
        let cache = cx.new(|_| ImageCache::new(SMALL * 8));
        let grid: Vec<String> = (0..12).map(|i| format!("grid-{i}")).collect();
        let frame =
            |cx: &mut TestAppContext| grid.iter().filter(|key| is_ready(&cache, key, cx)).count();
        let mut frames = 0;
        while frame(cx) < grid.len() {
            frames += 1;
            assert!(frames < 50, "the images never settled");
            cx.run_until_parked();
        }
        let still = |cx: &mut TestAppContext| {
            cache.read_with(cx, |c, _| {
                (c.artwork_finished(), c.evictions(), c.used_bytes())
            })
        };
        let settled = still(cx);
        assert_eq!(settled.1, 0, "nothing on screen was evicted");
        assert_eq!(settled.2, SMALL * 12, "over the budget while shown");
        // Idle frames load and evict nothing.
        for _ in 0..10 {
            assert_eq!(frame(cx), grid.len());
            cx.run_until_parked();
            assert_eq!(still(cx), settled);
        }

        // Another screen: what the first one showed makes room again, and
        // the cache is back within its budget.
        cache.update(cx, ImageCache::notify_views);
        for i in 0..4 {
            is_ready(&cache, &format!("next-{i}"), cx);
        }
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| {
            assert!(cache.used_bytes() <= cache.budget());
            assert_eq!(cache.evictions(), 8);
        });
        for i in 0..4 {
            assert!(is_ready(&cache, &format!("next-{i}"), cx), "next-{i}");
        }
    }

    #[gpui::test]
    fn a_grid_on_screen_is_never_evicted_for_prefetches(cx: &mut TestAppContext) {
        // A grid of four on screen, a budget of six.
        let cache = cx.new(|_| ImageCache::new(SMALL * 6));
        let grid = ["grid-0", "grid-1", "grid-2", "grid-3"];
        let frame = |cx: &mut TestAppContext| {
            for key in grid {
                is_ready(&cache, key, cx);
            }
        };
        frame(cx);
        cx.run_until_parked();
        cache.update(cx, |cache, cx| cache.prefetch(ahead(10), cx));
        // Frame after frame while the prefetch runs, the grid stays.
        while cx.executor().tick() {
            frame(cx);
            cache.read_with(cx, |cache, _| {
                assert!(cache.used_bytes() <= cache.budget());
            });
        }
        cx.run_until_parked();
        for key in grid {
            assert!(is_ready(&cache, key, cx), "{key} was evicted");
        }
        cache.read_with(cx, |cache, _| {
            assert_eq!(cache.ready.len(), 4, "nothing prefetched past the share");
        });

        // The grid scrolls: new cards evict what was prefetched first,
        // the cards still on screen last.
        let cache = cx.new(|_| ImageCache::new(SMALL * 8));
        for key in grid {
            is_ready(&cache, key, cx);
        }
        cx.run_until_parked();
        cache.update(cx, |cache, cx| cache.prefetch(ahead(10), cx));
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| assert_eq!(cache.ready.len(), 6));
        // Two rows of two: the lower row stays on screen as the next one
        // comes in, card by card.
        for i in 0..6 {
            for key in ["grid-2", "grid-3"] {
                assert!(is_ready(&cache, key, cx), "{key}, frame {i}");
            }
            is_ready(&cache, &format!("next-{i}"), cx);
            cx.run_until_parked();
            let held = |key: &str| cache.read_with(cx, |c, _| c.ready.contains(&key.into()));
            match i {
                // The prefetched ones go first, the latest first.
                2 => assert!(!held("ahead-1") && held("ahead-0") && held("grid-0")),
                3 => assert!(!held("ahead-0") && held("grid-0")),
                _ => {}
            }
        }
        cache.read_with(cx, |cache, _| {
            assert!(!cache.ready.contains(&"grid-0".into()), "scrolled off");
            assert!(!cache.ready.contains(&"grid-1".into()), "scrolled off");
            assert_eq!(cache.ready.len(), 8);
        });
    }

    #[gpui::test]
    fn a_prefetch_never_downloads_and_is_not_failed(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let downloaded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = |downloaded: &Arc<std::sync::atomic::AtomicBool>| {
            let downloaded = Arc::clone(downloaded);
            Job::new(Lane::Thumb, move || {
                Ok(Step::Then(Job::new(Lane::Fetch, move || {
                    downloaded.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(Step::Done(decoded(8, 8)))
                })))
            })
        };
        let broken = Job::new(Lane::Thumb, || Err(DecodeError::UnknownFormat));
        let direct = Job::new(Lane::Fetch, || unreachable!("never prefetched"));
        cache.update(cx, |cache, cx| {
            cache.prefetch(
                [
                    ("remote".into(), job(&downloaded)),
                    ("broken".into(), broken),
                    ("direct".into(), direct),
                ],
                cx,
            );
        });
        cx.run_until_parked();
        assert!(!downloaded.load(std::sync::atomic::Ordering::SeqCst));
        cache.read_with(cx, |cache, _| {
            assert!(cache.failed.is_empty(), "a request finds out for itself");
            assert_eq!(cache.used_bytes(), 0);
            assert_eq!(
                cache.artwork_finished(),
                0,
                "prefetches are not covers loading"
            );
        });

        // Asked for while it runs, it loads as a request: downloaded.
        cache.update(cx, |cache, cx| {
            cache.prefetch([("remote".into(), job(&downloaded))], cx);
            assert_eq!(cache.artwork_loading(), 0);
            assert!(matches!(
                cache.request("remote", || unreachable!("already running"), cx),
                ImageState::Loading
            ));
            assert_eq!(cache.artwork_loading(), 1);
        });
        cx.run_until_parked();
        assert!(downloaded.load(std::sync::atomic::Ordering::SeqCst));
        assert!(is_ready(&cache, "remote", cx));
    }

    #[gpui::test]
    fn a_waiting_prefetch_gives_way_to_a_request_and_can_be_cancelled(cx: &mut TestAppContext) {
        // Two artwork slots: one prefetch at a time.
        let lanes = Lanes {
            art: 1,
            artwork: 2,
            ..Lanes::default()
        };
        let cache = cx.new(|_| ImageCache::with_lanes(DEFAULT_BUDGET, lanes));
        cache.update(cx, |cache, cx| {
            let epoch = cache.prefetch_epoch();
            cache.prefetch(ahead(4), cx);
            assert_ne!(cache.prefetch_epoch(), epoch);
            assert_eq!(cache.running_in(Lane::Thumb), 1, "half the slots at most");
            assert_eq!(cache.prefetch_waiting(), 3);
            let mut asked = false;
            cache.request(
                "ahead-3",
                || {
                    asked = true;
                    ImageInput::Job(small(Lane::Thumb))
                },
                cx,
            );
            assert!(asked, "a request of its own");
            assert_eq!(
                cache.running_in(Lane::Thumb),
                2,
                "a request takes the free slot"
            );
            assert_eq!(cache.prefetch_waiting(), 2);
            let epoch = cache.prefetch_epoch();
            cache.cancel_prefetch();
            assert_ne!(cache.prefetch_epoch(), epoch);
            assert_eq!(cache.prefetch_waiting(), 0);
        });
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| {
            assert!(
                cache.ready.contains(&"ahead-0".into()),
                "the running one is kept"
            );
            assert!(cache.ready.contains(&"ahead-3".into()));
            assert!(!cache.ready.contains(&"ahead-1".into()));
        });
    }

    #[gpui::test]
    fn prefetches_redraw_no_view(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&notified);
        let _watch = cx.update(|cx| {
            cx.observe(&cache, move |_, _| {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
        });
        cache.update(cx, |cache, cx| cache.prefetch(ahead(12), cx));
        cx.run_until_parked();
        assert_eq!(notified.load(std::sync::atomic::Ordering::SeqCst), 0);
        cache.read_with(cx, |cache, _| assert_eq!(cache.ready.len(), 12));
    }

    #[gpui::test]
    fn a_prefetched_copy_is_checked_only_once_a_screen_asks_for_it(cx: &mut TestAppContext) {
        let cache = threaded(cx, 1);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let checked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = {
            let checked = Arc::clone(&checked);
            Job::new(Lane::Thumb, move || {
                let revalidate = Job::new(Lane::Fetch, move || {
                    checked.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = wait.recv();
                    Ok(Step::Then(Job::new(Lane::Art, || {
                        Ok(Step::Done(decoded(20, 30)))
                    })))
                });
                Ok(Step::Show(decoded(10, 15), revalidate))
            })
        };
        cache.update(cx, |cache, cx| cache.prefetch([("cover".into(), job)], cx));
        wait_for(&cache, cx, |c| {
            c.holds(&"cover".into()) && c.in_flight() == 0
        });
        assert!(
            !checked.load(std::sync::atomic::Ordering::SeqCst),
            "a prefetch never reaches the network"
        );
        let width = |cx: &mut TestAppContext| {
            cache.update(cx, |cache, cx| {
                match cache.request("cover", || unreachable!("held"), cx) {
                    ImageState::Ready(image) => image.size(0).width.0,
                    other => panic!("{other:?}: a placeholder"),
                }
            })
        };
        // On screen: drawn at once, and checked behind it.
        assert_eq!(width(cx), 10);
        wait_for(&cache, cx, |c| c.running_in(Lane::Fetch) == 1);
        go.send(()).unwrap();
        // The old image is drawn until the new one is in, then the new.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let w = width(cx);
            if w == 20 {
                break;
            }
            assert_eq!(w, 10);
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(2));
            cx.executor().advance_clock(DOWNLOAD_POLL);
        }
        assert!(checked.load(std::sync::atomic::Ordering::SeqCst));
        cache.read_with(cx, |cache, _| {
            assert_eq!(cache.used_bytes(), 20 * 30 * 4);
            assert!(cache.parked.is_empty());
        });
    }

    #[gpui::test]
    fn a_prefetch_always_leaves_a_slot_for_the_screen(cx: &mut TestAppContext) {
        // The largest lanes: eight artwork slots, four of them decodes.
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let mut items: Vec<(SharedString, Job)> = (0..10)
            .map(|i| (format!("decode-{i}").into(), small(Lane::Art)))
            .collect();
        items.extend(ahead(10));
        cache.update(cx, |cache, cx| {
            cache.prefetch(items, cx);
            assert_eq!(cache.running_in(Lane::Art), 2, "half the decodes");
            assert_eq!(cache.running_in(Lane::Thumb), 3, "half of what is left");
            // A decode and thumbnails for the screen start at once.
            cache.request("shown-decode", || ImageInput::Job(small(Lane::Art)), cx);
            assert_eq!(cache.running_in(Lane::Art), 3);
            for i in 0..3 {
                cache.request(
                    format!("shown-{i}"),
                    || ImageInput::Job(small(Lane::Thumb)),
                    cx,
                );
            }
            assert_eq!(cache.running_in(Lane::Thumb), 5);
        });
        cx.run_until_parked();

        // One artwork slot: nothing is prefetched at all.
        let lanes = Lanes {
            art: 1,
            artwork: 1,
            ..Lanes::default()
        };
        let cache = cx.new(|_| ImageCache::with_lanes(DEFAULT_BUDGET, lanes));
        cache.update(cx, |cache, cx| {
            cache.prefetch(ahead(3), cx);
            assert_eq!(cache.running_in(Lane::Thumb), 0);
            cache.request("shown", || ImageInput::Job(small(Lane::Thumb)), cx);
            assert_eq!(cache.running_in(Lane::Thumb), 1, "the slot was free");
        });
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| {
            assert!(!cache.ready.contains(&"ahead-0".into()));
        });
    }

    #[gpui::test]
    fn nothing_is_prefetched_once_the_share_is_full(cx: &mut TestAppContext) {
        // Room for eight; six held already reach the share.
        let cache = cx.new(|_| ImageCache::new(SMALL * 8));
        for i in 0..6 {
            is_ready(&cache, &format!("shown-{i}"), cx);
        }
        cx.run_until_parked();
        cache.update(cx, |cache, cx| {
            cache.prefetch(ahead(4), cx);
            assert_eq!(cache.decoding(), 0, "no decode starts past the share");
            assert_eq!(cache.prefetch_waiting(), 4);
        });
    }

    #[gpui::test]
    fn a_cancelled_prefetch_does_not_go_on(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        let chained = |key: &str| -> (SharedString, Job) {
            let job = Job::new(Lane::Thumb, || Ok(Step::Then(small(Lane::Art))));
            (key.to_owned().into(), job)
        };
        cache.update(cx, |cache, cx| {
            cache.prefetch([chained("old")], cx);
            assert_eq!(cache.running_in(Lane::Thumb), 1);
            // Replaced while its first step runs.
            cache.prefetch([chained("new")], cx);
        });
        cx.run_until_parked();
        cache.read_with(cx, |cache, _| {
            assert!(
                !cache.ready.contains(&"old".into()),
                "its decode was dropped"
            );
            assert!(cache.ready.contains(&"new".into()));
        });
    }

    #[gpui::test]
    fn placeholders_take_the_colour_of_their_thumbnail(cx: &mut TestAppContext) {
        let cache = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        cache.update(cx, |cache, _| {
            assert_eq!(cache.placeholder_color("cover"), None, "no colours yet");
            cache.set_tones(Arc::new(|key| (key == "cover").then_some([255, 0, 0])));
            let red: gpui::Hsla = gpui::red();
            assert_eq!(cache.placeholder_color("cover"), Some(red));
            assert_eq!(cache.placeholder_color("other"), None);
        });
    }

    #[test]
    fn lanes_fit_the_machine() {
        assert_eq!(
            Lanes::for_threads(16),
            Lanes {
                pages: 2,
                fetches: 6,
                art: 4,
                artwork: 8,
            }
        );
        // Four threads: two pages and one artwork decode leave one free.
        assert_eq!(
            Lanes::for_threads(4),
            Lanes {
                pages: 2,
                fetches: 6,
                art: 1,
                artwork: 1,
            }
        );
        // Eight threads: five artwork slots, at most four of them decodes.
        assert_eq!(
            Lanes::for_threads(8),
            Lanes {
                pages: 2,
                fetches: 6,
                art: 4,
                artwork: 5,
            }
        );
        for threads in 4..=64 {
            let lanes = Lanes::for_threads(threads);
            assert!(lanes.pages + lanes.artwork < threads, "{threads}");
            assert!(lanes.art <= lanes.artwork, "{threads}");
        }
        assert_eq!(Lanes::for_threads(1).art, 1);
        assert_eq!(Lanes::for_threads(1).artwork, 1);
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
