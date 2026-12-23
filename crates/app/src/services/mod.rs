// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's services: storage, the library scanner, the tracker session
//! and the sync worker, wired together. Everything slow runs on worker
//! threads; [`Services`] is the GPUI entity the screens read.

pub mod activity;
pub mod airing;
pub mod anime;
pub mod catalog;
pub mod catalog_cache;
#[cfg(test)]
mod catalog_cache_tests;
pub mod convert;
pub mod covers;
pub mod discover;
pub mod downloads;
pub mod entry;
#[cfg(test)]
pub(crate) mod fake_catalog;
pub mod home;
pub mod last_lists;
pub mod library;
pub mod match_titles;
pub mod model;
pub mod mpv;
pub mod placement;
pub mod playback;
pub mod repack;
pub mod scan;
pub mod schedule;
pub mod search;
pub mod selection;
pub mod session;
pub mod sync;
pub mod tracker_search;
pub mod trending;
pub mod upstream;
pub mod worker;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use async_channel::Receiver;
use domain::{ids::ChapterId, progress::ChapterProgress, tracker::TrackerKey};
use gpui::{App, Context, EventEmitter, Task};
use storage::Store;
use tracker::{AccessToken, ListEntry, PlannedMutation, Tracker, UserId, sync::WorkKey};

use activity::{Activity, Connectivity, Download, Network, SyncActivity};
use airing::{AiringView, CatalogAiring, ScheduleScope, TimeWindow};
use catalog::{Catalog, Runner};
use model::{LocalSnapshot, RemoteSnapshot};
use session::{SharedSession, TokenSource};
use sync::{AddError, Engine, ListAdd, ListEdit, ListError, SyncStatus};
use worker::{Command, Event};

/// What [`Services::start`] needs. The shell builds it from the real
/// store, tracker and keyring; tests from temporary ones and the fake.
pub struct Config {
    /// The library database, if it opened.
    pub store: Option<Store>,
    /// The tracker adapter, if one is configured.
    pub tracker: Option<Arc<dyn Tracker>>,
    /// Where the token comes from.
    pub tokens: Box<dyn TokenSource>,
    /// Library folders to scan, absolute.
    pub folders: Vec<PathBuf>,
    /// Where list edits keep their backups.
    pub backup_dir: PathBuf,
    /// Quiet time after a progress change before a sync pass.
    pub debounce: Duration,
}

/// Something changed that screens may want to redraw for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// The library or the lists.
    Library,
    /// The sync state.
    Status,
    /// A catalogue read finished: airing times. Screens that show them
    /// ask again.
    Upstream,
}

/// Points Home, the palette and the Schedule at the tracker's catalogue.
fn set_sources(catalog: &Arc<Catalog>, cx: &mut App) {
    cx.set_global(upstream::Upstream {
        airing: Arc::new(CatalogAiring(Arc::clone(catalog))),
        search: Arc::new(tracker_search::TrackerSearch::new(Arc::clone(catalog))),
    });
    cx.set_global(upstream::Schedules(Arc::new(airing::CatalogSchedule(
        Arc::clone(catalog),
    ))));
}

/// Progress handed to background writes and not yet written, by write.
type InFlight = Arc<Mutex<BTreeMap<u64, (ChapterId, ChapterProgress)>>>;

fn lock(
    in_flight: &InFlight,
) -> std::sync::MutexGuard<'_, BTreeMap<u64, (ChapterId, ChapterProgress)>> {
    in_flight.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes reading progress and, with a tracker, its update. Returns
/// whether an update was queued. Blocking.
fn write_progress(
    store: &Store,
    key: Option<&TrackerKey>,
    signed: &session::SignedInAccount,
    chapter: ChapterId,
    progress: ChapterProgress,
) -> bool {
    let written = match key {
        Some(key) => sync::record_progress(store, key, signed, chapter, progress),
        None => store
            .record_reading_progress(chapter, progress, None)
            .map(|_| false),
    };
    written.unwrap_or_else(|e| {
        tracing::warn!("cannot record progress: {e}");
        false
    })
}

/// The playback's sink, counting each save in
/// [`Services::progress_saves`]: a report of the player after one may
/// change what the screens show of the episode.
struct Counted {
    sink: playback::SyncSink,
    saves: Arc<AtomicU64>,
}

impl playback::ProgressSink for Counted {
    fn record(&self, episode: playback::Episode, progress: domain::playback::EpisodeProgress) {
        self.sink.record(episode, progress);
        self.saves.fetch_add(1, Ordering::Relaxed);
    }
}

/// Finds mpv as `setup` says and makes playback ready on it, following
/// its events into `events`.
fn ready_player(
    setup: PlayerSetup,
    store: Store,
    sink: Counted,
    events: &async_channel::Sender<Event>,
) -> PlayerState {
    let binary = match player::process::MpvBinary::find(setup.mpv.as_deref()) {
        Ok(binary) => binary,
        Err(e) => {
            tracing::info!("no usable mpv: {e}");
            return PlayerState::Missing(e);
        }
    };
    let version = binary.version();
    let options = player::process::LaunchOptions::new(setup.runtime_dir, setup.screenshot_dir)
        .hardware_decoding(setup.hwdec)
        .own_config(setup.own_config);
    let player = match player::MpvPlayer::new(binary, options) {
        Ok(player) => Arc::new(player) as Arc<dyn player::Player>,
        Err(e) => {
            tracing::error!("cannot start the player: {e}");
            return PlayerState::Failed;
        }
    };
    let playback = Arc::new(playback::Playback::new(
        player,
        store,
        Arc::new(sink),
        Arc::new(|| domain::time::Timestamp::from_system_time(std::time::SystemTime::now())),
    ));
    let report = events.clone();
    if let Err(e) = playback.follow(move |now| {
        let _ = report.send_blocking(Event::NowPlaying(Arc::new(now)));
    }) {
        tracing::error!("cannot follow the player: {e}");
        return PlayerState::Failed;
    }
    PlayerState::Ready { version, playback }
}

/// Whether a play that ended in `error` is reported as failed: a
/// stream another play replaced is not, as that play reports its own.
fn reported(error: &playback::PlaybackError) -> bool {
    !matches!(error, playback::PlaybackError::Replaced)
}

/// An episode asked to play, as a failure to play it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayAsked {
    /// What it was to be titled, when the one asking knew.
    pub title: Option<String>,
    /// The download, for a stream.
    pub stream: Option<domain::ids::DownloadId>,
}

/// Where the download engine keeps its torrents
/// ([`Services::start_downloads`]).
#[derive(Debug, Clone)]
pub struct DownloadFolders {
    /// The managed manga downloads folder (ADR 0020).
    pub downloads_folder: PathBuf,
    /// The engine's manga root, `.engine` inside it.
    pub engine_root: PathBuf,
    /// The managed anime downloads folder (ADR 0020).
    pub anime_downloads_folder: Option<PathBuf>,
    /// The engine's anime root, `.engine` inside the anime downloads
    /// folder.
    pub anime_engine_root: Option<PathBuf>,
    /// The stream cache's root (ADR 0026).
    pub cache_root: Option<PathBuf>,
    /// The most the stream cache holds, bytes.
    pub cache_cap: u64,
}

/// Where the player is looked for and runs ([`Services::start_playback`]).
#[derive(Debug, Clone)]
pub struct PlayerSetup {
    /// The mpv binary the settings name; `None` looks on `PATH`.
    pub mpv: Option<PathBuf>,
    /// mpv's run folder goes under it (`$XDG_RUNTIME_DIR`).
    pub runtime_dir: PathBuf,
    /// Screenshots taken with mpv's keys go here.
    pub screenshot_dir: PathBuf,
    /// Hardware decoding where mpv knows it to be safe
    /// (`player.hwdec`).
    pub hwdec: bool,
    /// "Use my mpv configuration" (`player.own_config`).
    pub own_config: bool,
}

/// Whether episodes can be played.
#[derive(Debug, Clone, Default)]
pub enum PlayerState {
    /// [`Services::start_playback`] has not run.
    #[default]
    NotStarted,
    /// mpv is being looked for.
    Checking,
    /// mpv was found; it starts when an episode is first played.
    Ready {
        /// Its release.
        version: player::process::Version,
        /// Playback on it.
        playback: Arc<playback::Playback>,
    },
    /// No usable mpv: why.
    Missing(player::process::FindError),
    /// mpv was found but could not be started.
    Failed,
}

/// The services entity: the latest snapshots and the sync state, and the
/// handles to the workers.
pub struct Services {
    local: Arc<LocalSnapshot>,
    remote: Arc<RemoteSnapshot>,
    status: SyncStatus,
    scanning: bool,
    skipped: usize,
    store: Option<Store>,
    tracker: Option<Arc<dyn Tracker>>,
    tracker_key: Option<TrackerKey>,
    /// Who is signed in, as the sync worker says, for progress writes.
    signed: session::SignedInAccount,
    sync: Option<mpsc::Sender<Command>>,
    events: Option<async_channel::Sender<Event>>,
    /// Whether scans run on their own thread; screen tests run them inline.
    threaded: bool,
    /// The one scan thread, in the running app.
    scanner: Option<worker::Scanner>,
    listener: Option<Task<()>>,
    /// The tracker's catalogue, with a tracker.
    catalog: Option<Arc<Catalog>>,
    in_flight: InFlight,
    next_write: AtomicU64,
    /// Sync passes beyond the outbox counts: running, last success, retry.
    sync_activity: SyncActivity,
    /// The one offline signal, shared with the catalogue.
    connectivity: Arc<Connectivity>,
    /// The downloads the activity indicator shows, as the download
    /// service last reported them.
    downloads: Vec<Download>,
    /// The download service, once [`Services::start_downloads`] ran.
    download_service: Option<Arc<downloads::DownloadService>>,
    /// Placement into the managed downloads folder, which is scanned
    /// with the library folders once [`Services::start_downloads`] ran
    /// (ADR 0020). It follows the folder when it moves.
    placement: Option<Arc<placement::Placement>>,
    /// The library folders of the last scan asked for.
    scan_folders: std::cell::RefCell<Vec<PathBuf>>,
    /// The anime folder, scanned with the library folders whenever it is
    /// there ([`Services::scan_anime_folder`]).
    anime_folder: Option<PathBuf>,
    /// Shuts the download engine down when the app quits.
    download_quit: Option<gpui::Subscription>,
    /// Plays episodes, once [`Services::start_playback`] found mpv.
    playback: Option<Arc<playback::Playback>>,
    /// Whether mpv was found ([`Services::start_playback`]).
    player_state: PlayerState,
    /// What plays, as the player last reported it.
    now_playing: Option<Arc<playback::NowPlaying>>,
    /// Reports of the player that kept the episode it plays, with no
    /// save before them ([`Services::same_episode_reports`]).
    same_episode_reports: u64,
    /// Progress the player's episodes saved so far, counted by the
    /// playback's sink as it writes; a report after one
    /// is never a same-episode report, since what the screens show of
    /// the episode moved.
    progress_saves: Arc<AtomicU64>,
    /// [`Services::progress_saves`] as the last report found it.
    saves_seen: u64,
    /// Why the last episode asked for could not be played.
    play_failed: Option<Arc<playback::PlaybackError>>,
    /// The last episode asked for: the bar names it if it fails.
    play_asked: Option<PlayAsked>,
    /// How many plays were asked for: a play still on its way gives way
    /// to a later one.
    plays: u64,
    /// Why the last Keep failed.
    keep_failed: Option<Arc<downloads::DownloadError>>,
    /// What Settings → Player decides for playback, handed to it once it
    /// is ready.
    play_settings: playback::PlaySettings,
    /// How many times Play found no mpv to start: the root opens the
    /// "mpv needed" dialog as it goes up.
    mpv_needed: u64,
    /// Quits the player when the app quits.
    player_quit: Option<gpui::Subscription>,
    /// Set while a connection check runs, so only one runs at a time.
    probing: Arc<AtomicBool>,
    /// Set while kept work pages are checked, so only one check runs.
    revalidating: Arc<AtomicBool>,
    /// The session the sync worker opened, shared with the catalogue: the
    /// one source of the account's title language.
    session: SharedSession,
    /// The title language the lists kept from the last run were shown
    /// in, until a session opens.
    warm_language: Option<tracker::TitleLanguage>,
    /// Adds asked for that the worker has not answered yet: shown in the
    /// lists from the moment they are asked for, over any lists that
    /// come meanwhile.
    adding: BTreeMap<WorkKey, ListEntry>,
    /// Adds that did not happen, and why, until the work is added again
    /// or the session ends.
    add_failed: BTreeMap<WorkKey, AddFailure>,
    /// Works whose page is being read before they are added.
    add_reads: BTreeSet<WorkKey>,
    /// Entry edits: the worker's queue, the requests it has not handled
    /// yet, refusals, and the lists before the edits are laid over them.
    entry_state: entry::EntryState,
    /// Works a page read showed not to be adult, so their favourite can
    /// be set without an entry.
    known_safe: BTreeSet<WorkKey>,
    /// The titles of the works pages showed, so a question about an entry
    /// no longer in the lists can still name its work.
    known_titles: BTreeMap<WorkKey, tracker::Title>,
    /// The tracker's covers of the works pages showed, so a work not in
    /// the lists, as one a download was picked for, keeps its cover.
    known_covers: BTreeMap<WorkKey, tracker::ImageUrl>,
}

/// Why a work could not be added to the lists, or why it was taken off
/// them again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddFailure {
    /// The tracker refused it: it came off the lists again.
    Refused,
    /// Not queued: nobody is signed in, or another account is.
    SignedOut,
    /// Not queued: the work is not shown for this account.
    Hidden,
    /// Not queued: the database or the worker failed.
    Failed,
}

impl From<AddError> for AddFailure {
    fn from(e: AddError) -> Self {
        match e {
            AddError::SignedOut | AddError::WrongAccount => Self::SignedOut,
            AddError::Hidden => Self::Hidden,
            AddError::Store => Self::Failed,
        }
    }
}

/// Why the add action is not offered for a work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddBlocked {
    /// No tracker, or no sync worker.
    Unavailable,
    /// Nobody is signed in.
    SignedOut,
    /// A token is kept but the account could not be confirmed yet.
    Unconfirmed,
    /// The work is adult, or not known not to be, and the account does
    /// not show adult works.
    Hidden,
}

impl EventEmitter<Changed> for Services {}

/// Lets the next connection check run once this one ends: run, dropped
/// unrun, or unwound by a panic.
struct ProbeDone(Arc<AtomicBool>);

impl Drop for ProbeDone {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Services {
    /// Services with no workers: nothing loads by itself. For tests and
    /// previews, which feed it with [`Services::apply`].
    #[must_use]
    pub fn detached() -> Self {
        Self {
            local: Arc::default(),
            remote: Arc::default(),
            status: SyncStatus::default(),
            scanning: false,
            skipped: 0,
            store: None,
            tracker: None,
            tracker_key: None,
            signed: session::SignedInAccount::default(),
            sync: None,
            events: None,
            threaded: true,
            scanner: None,
            listener: None,
            catalog: None,
            in_flight: InFlight::default(),
            next_write: AtomicU64::new(0),
            sync_activity: SyncActivity::default(),
            connectivity: Arc::default(),
            downloads: Vec::new(),
            download_service: None,
            placement: None,
            scan_folders: std::cell::RefCell::default(),
            anime_folder: None,
            download_quit: None,
            playback: None,
            player_state: PlayerState::NotStarted,
            now_playing: None,
            same_episode_reports: 0,
            progress_saves: Arc::default(),
            saves_seen: 0,
            play_failed: None,
            play_asked: None,
            plays: 0,
            keep_failed: None,
            play_settings: playback::PlaySettings::default(),
            mpv_needed: 0,
            player_quit: None,
            probing: Arc::default(),
            revalidating: Arc::default(),
            session: SharedSession::default(),
            warm_language: None,
            adding: BTreeMap::new(),
            add_failed: BTreeMap::new(),
            add_reads: BTreeSet::new(),
            entry_state: entry::EntryState::default(),
            known_safe: BTreeSet::new(),
            known_titles: BTreeMap::new(),
            known_covers: BTreeMap::new(),
        }
    }

    /// Starts the workers: a first scan and a first sync pass.
    pub fn start(config: Config, cx: &mut Context<Self>) -> Self {
        let folders = config.folders.clone();
        let debounce = config.debounce;
        let disk = catalog_cache::DiskCache::open_default();
        let (mut this, worker) = Self::prepare(config, catalog::thread_runner(), disk, cx);
        if let Some(catalog) = &this.catalog {
            set_sources(catalog, cx);
        }
        if let Some((engine, commands, events)) = worker
            && let Err(e) = worker::spawn_sync(engine, commands, events, debounce)
        {
            tracing::error!("cannot start the sync worker: {e}");
            this.sync = None;
        }
        if let (Some(store), Some(events)) = (&this.store, &this.events) {
            match worker::Scanner::spawn(
                store.clone(),
                this.tracker_key.clone(),
                events.clone(),
                this.sync.clone(),
            ) {
                Ok(scanner) => this.scanner = Some(scanner),
                Err(e) => tracing::error!("cannot start the library scan: {e}"),
            }
        }
        this.rescan(folders);
        this
    }

    /// Like [`Services::start`], with the sync worker and scans run on
    /// the test's thread.
    #[cfg(test)]
    pub(crate) fn start_inline(
        config: Config,
        cx: &mut Context<Self>,
    ) -> (Self, Option<worker::Inline>) {
        let folders = config.folders.clone();
        let (mut this, worker) = Self::prepare(
            config,
            catalog::inline_runner(),
            catalog_cache::DiskCache::default(),
            cx,
        );
        this.threaded = false;
        this.rescan(folders);
        let inline =
            worker.map(|(engine, commands, events)| worker::Inline::new(engine, commands, events));
        (this, inline)
    }

    #[allow(clippy::type_complexity)]
    fn prepare(
        config: Config,
        runner: Runner,
        disk: catalog_cache::DiskCache,
        cx: &mut Context<Self>,
    ) -> (
        Self,
        Option<(
            Engine,
            mpsc::Receiver<Command>,
            async_channel::Sender<Event>,
        )>,
    ) {
        let mut this = Self::detached();
        let (events, rx) = async_channel::unbounded::<Event>();
        this.listener = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this.update(cx, |s, cx| s.apply(event, cx)).is_err() {
                    break;
                }
            }
        }));
        let shared = SharedSession::default();
        this.session = shared.clone();
        let wake = events.clone();
        this.connectivity.on_change(Arc::new(move || {
            let _ = wake.send_blocking(Event::Network);
        }));
        if let Some(tracker) = &config.tracker {
            let events = events.clone();
            let notify: catalog::Notify = Arc::new(move || {
                let _ = events.send_blocking(Event::Upstream);
            });
            this.catalog = Some(Arc::new(
                Catalog::new(Arc::clone(tracker), shared.clone(), runner, notify)
                    .reporting_to(Arc::clone(&this.connectivity))
                    .keeping_in(disk),
            ));
        }
        let Some(store) = config.store else {
            return (this, None);
        };
        this.store = Some(store.clone());
        this.events = Some(events.clone());
        let Some(tracker) = config.tracker else {
            return (this, None);
        };
        this.tracker_key = Some(sync::tracker_key(tracker.as_ref()));
        this.tracker = Some(tracker.clone());
        let mut engine = Engine::new(store, tracker, config.tokens, config.backup_dir);
        engine.share_session(shared);
        this.signed = engine.signed_in_account();
        let (tx, commands) = mpsc::channel();
        this.sync = Some(tx);
        (this, Some((engine, commands, events)))
    }

    /// Takes one worker event. The listener calls it; tests call it to
    /// feed snapshots in.
    pub fn apply(&mut self, event: Event, cx: &mut Context<Self>) {
        let changed = match event {
            Event::Local(local) => {
                self.local = local;
                Changed::Library
            }
            Event::Remote(remote) => {
                // Stamped with the session's title language below,
                // before any screen reads it. Lists kept from the last
                // run carry the language they were shown in, which holds
                // until a session says otherwise.
                self.warm_language = remote.title_language;
                self.entry_state.raw = remote;
                self.relayer();
                self.revalidate_list_pages();
                Changed::Library
            }
            Event::Status(status) => {
                self.status = status;
                Changed::Status
            }
            Event::Scanning(on) => {
                self.scanning = on;
                Changed::Status
            }
            Event::Upstream => Changed::Upstream,
            Event::Skipped(n) => {
                self.skipped = n;
                Changed::Status
            }
            Event::Ended(ended) => {
                self.warm_language = None;
                // The last good sync and a pending retry were the old
                // session's, and so were its adds.
                self.sync_activity.session_ended();
                self.adding.clear();
                self.add_failed.clear();
                self.entry_state = entry::EntryState {
                    raw: std::mem::take(&mut self.entry_state.raw),
                    seq: self.entry_state.seq,
                    ..entry::EntryState::default()
                };
                self.known_safe.clear();
                if ended.account_gone {
                    self.forget_accounts();
                }
                Self::session_ended(ended, cx);
                Changed::Upstream
            }
            Event::Pass(pass) => {
                self.sync_activity.apply(pass);
                if let activity::Pass::Ended { reach, .. } = pass {
                    if reach == activity::Reach::NotTried {
                        self.connectivity.forget_offline();
                    } else {
                        self.connectivity.report(reach);
                    }
                }
                Changed::Status
            }
            // MpvNeeded is counted as Play asks; its event only tells
            // the observers.
            Event::Network | Event::MpvNeeded => Changed::Status,
            Event::Downloads(downloads) => {
                self.downloads = downloads;
                Changed::Status
            }
            Event::Entries(edits) => {
                self.take_entry_edits(edits);
                Changed::Library
            }
            Event::EditRefused(refusal) => {
                self.take_refusal(refusal);
                Changed::Library
            }
            Event::Player(state) => {
                if let PlayerState::Ready { playback, .. } = &state {
                    self.attach_playback(Arc::clone(playback), cx);
                }
                self.player_state = state;
                Changed::Status
            }
            Event::NowPlaying(now) => {
                self.count_report(&now);
                self.take_now_playing(now);
                Changed::Status
            }
            Event::PlayFailed(error) => {
                self.play_failed = Some(error);
                Changed::Status
            }
            Event::KeepFailed(error) => {
                self.keep_failed = Some(error);
                Changed::Status
            }
            Event::AddRefused(refused) => {
                tracing::info!("the tracker refused an add: {}", refused.error);
                self.add_failed.insert(refused.key, AddFailure::Refused);
                Changed::Library
            }
        };
        // The session may have opened, closed or changed account with any
        // event; titles follow it, and every screen that redraws on new
        // lists redraws on a new language.
        let relabelled = self.stamp_title_language();
        cx.emit(changed);
        if relabelled && changed != Changed::Library {
            cx.emit(Changed::Library);
        }
        cx.notify();
    }

    /// Counts `now` among [`Services::same_episode_reports`] when it
    /// keeps the episode that plays and no save came before it. The
    /// playback writes before it reports, so a save is counted by the
    /// time its report arrives.
    fn count_report(&mut self, now: &playback::NowPlaying) {
        let count = self.progress_saves.load(Ordering::Relaxed);
        let saved = std::mem::replace(&mut self.saves_seen, count) != count;
        if !saved
            && self
                .now_playing
                .as_ref()
                .is_some_and(|before| before.episode == now.episode)
        {
            self.same_episode_reports += 1;
        }
    }

    /// Brings the lists' title language in line with the session's, and
    /// says whether it changed.
    fn stamp_title_language(&mut self) -> bool {
        let language = self.session_title_language();
        if self.remote.title_language == language {
            return false;
        }
        Arc::make_mut(&mut self.remote).title_language = language;
        true
    }

    /// The title language the session's account names, if any; before a
    /// session opens, the one the lists kept from the last run carry.
    fn session_title_language(&self) -> Option<tracker::TitleLanguage> {
        match self.session.get(std::time::SystemTime::now()) {
            Some(s) => s.viewer.title_language,
            None => self.warm_language,
        }
    }

    /// Uses `session` as the one the worker opened, for screen tests that
    /// feed the services by hand.
    #[cfg(test)]
    pub(crate) fn share_session(&mut self, session: SharedSession) {
        self.session = session;
    }

    /// A session ended; its lists, and the covers they pointed to, are
    /// already gone ([`Event::Remote`]). Covers are public images, so the
    /// disk cache keeps them when the account goes, unless adult works
    /// may have been shown: then it is emptied, so no trace of them
    /// outlives the session.
    fn session_ended(ended: sync::Ended, cx: &mut Context<Self>) {
        if ended.account_gone
            && ended.adult
            && let Some(fetch) = covers::Covers::get(cx)
        {
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = fetch.clear() {
                        tracing::warn!("cannot empty the cover cache: {e}");
                    }
                })
                .detach();
        }
    }

    /// The local library.
    #[must_use]
    pub fn local(&self) -> &LocalSnapshot {
        &self.local
    }

    /// The language the signed-in account shows titles in, from its own
    /// settings ([`catalog::title_language`]); the default order when
    /// signed out or when the account did not say. Read from the session,
    /// so it holds as soon as a session opens, whether or not its lists
    /// could be read; a change comes as [`Changed::Library`], so a screen
    /// that redraws on new lists redraws on a new language.
    #[must_use]
    pub fn title_language(&self) -> tracker::TitleLanguage {
        self.remote.title_language.unwrap_or_default()
    }

    /// The title language the signed-in account's own settings name, for
    /// showing where the order comes from; `None` when signed out or when
    /// the account did not say.
    #[must_use]
    pub fn account_title_language(&self) -> Option<tracker::TitleLanguage> {
        self.remote.title_language
    }

    /// The user's lists.
    #[must_use]
    pub fn remote(&self) -> &RemoteSnapshot {
        &self.remote
    }

    /// The sync state.
    #[must_use]
    pub fn status(&self) -> &SyncStatus {
        &self.status
    }

    /// Whether a scan is running.
    #[must_use]
    pub fn scanning(&self) -> bool {
        self.scanning
    }

    /// Sync passes: whether one runs, when one last ended well and when
    /// the next retry is due.
    #[must_use]
    pub fn sync_activity(&self) -> &SyncActivity {
        &self.sync_activity
    }

    /// The connection as the last tracker call found it: the one offline
    /// signal, which sync passes and catalogue reads both report into.
    #[must_use]
    pub fn network(&self) -> Network {
        self.connectivity.get()
    }

    /// The shared connection state, for code that calls the tracker
    /// outside the catalogue and the sync worker to report into.
    #[must_use]
    pub fn connectivity(&self) -> &Arc<Connectivity> {
        &self.connectivity
    }

    /// Checks the connection with one small read-only catalogue read, for
    /// "Try again" while nobody is signed in and a sync pass would ask
    /// the tracker nothing. The read reports into [`Services::network`].
    ///
    /// One check at a time: asked again while one runs, it does nothing.
    pub fn probe_network(&self) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        if self.probing.swap(true, Ordering::AcqRel) {
            return;
        }
        let done = ProbeDone(Arc::clone(&self.probing));
        let reader = Arc::clone(catalog);
        catalog.run(Box::new(move || {
            let _done = done;
            reader.probe();
        }));
    }

    /// Checks, in the background, the kept pages of the works in the
    /// lists that are no longer fresh, fifty to a request
    /// ([`Catalog::revalidate_details`]): opening one later then needs
    /// no read. One check at a time.
    fn revalidate_list_pages(&self) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        // Nothing kept, nothing to check.
        if !catalog.keeps_on_disk()
            || self.remote.entries.is_empty()
            || self.revalidating.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let done = ProbeDone(Arc::clone(&self.revalidating));
        let keys: Vec<tracker::sync::WorkKey> = self
            .remote
            .entries
            .iter()
            .map(|e| tracker::sync::WorkKey {
                kind: e.media.kind,
                id: e.media.id,
            })
            .collect();
        let reader = Arc::clone(catalog);
        catalog.run(Box::new(move || {
            let _done = done;
            let r = reader.revalidate_details(&keys);
            if r.checked > 0 {
                tracing::debug!(
                    checked = r.checked,
                    unchanged = r.unchanged,
                    refetched = r.refetched,
                    "kept work pages checked"
                );
            }
        }));
    }

    /// Drops, in the background, what the catalogue's disk cache keeps
    /// for accounts: one that signed out, or that another replaced,
    /// leaves no trace of which works it looked at or follows.
    fn forget_accounts(&self) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        let reader = Arc::clone(catalog);
        catalog.run(Box::new(move || reader.forget_accounts()));
    }

    /// The bytes the catalogue's disk cache takes; 0 without one.
    #[must_use]
    pub fn catalog_cache_size(&self) -> u64 {
        self.catalog.as_ref().map_or(0, |c| c.cache_size())
    }

    /// Empties the catalogue's disk cache, in the background, and tells
    /// the screens when it is done ([`Changed::Status`]).
    pub fn clear_catalog_cache(&self, cx: &mut Context<Self>) {
        let Some(catalog) = self.catalog.clone() else {
            return;
        };
        let task = cx.background_executor().spawn(async move {
            if let Err(e) = catalog.clear_cache() {
                tracing::warn!("cannot empty the catalogue cache: {e}");
            }
        });
        cx.spawn(async move |this, cx| {
            task.await;
            let _ = this.update(cx, |_, cx| {
                cx.emit(Changed::Status);
                cx.notify();
            });
        })
        .detach();
    }

    /// The downloads the activity indicator shows.
    #[must_use]
    pub fn downloads(&self) -> &[Download] {
        &self.downloads
    }

    /// The managed downloads folder as it is now: the one new downloads
    /// are placed into, which moves with
    /// [`downloads::DownloadService::set_engine_root`]. `None` before
    /// [`Services::start_downloads`].
    #[must_use]
    pub fn downloads_folder(&self) -> Option<PathBuf> {
        self.placement.as_ref().map(|p| p.downloads_folder())
    }

    /// The download service, for the screens' actions, which run off
    /// the UI thread. `None` without a library database.
    #[must_use]
    pub fn download_service(&self) -> Option<&Arc<downloads::DownloadService>> {
        self.download_service.as_ref()
    }

    /// Starts the download service on the engine root `engine_root`
    /// inside the downloads folder `downloads_folder`, with placement
    /// into that folder, and reconciles the stored downloads with the
    /// engine off the UI thread. The engine itself starts only if a
    /// download needs it. Its reports arrive as [`Event::Downloads`]. From
    /// now on the downloads folder is scanned with the library folders.
    /// Does nothing without a library database, or when it already ran.
    pub fn start_downloads(
        &mut self,
        folders: DownloadFolders,
        network: torrent::NetworkSettings,
        cx: &mut Context<Self>,
    ) {
        if self.download_service.is_some() {
            return;
        }
        let (Some(store), Some(events)) = (&self.store, &self.events) else {
            return;
        };
        let events = events.clone();
        let notify: downloads::Notify = {
            let events = events.clone();
            Arc::new(move |list| {
                let _ = events.send_blocking(Event::Downloads(list));
            })
        };
        let scanned: placement::Scanned = {
            let (store, tracker) = (store.clone(), self.tracker_key.clone());
            let (events, sync) = (events.clone(), self.sync.clone());
            Arc::new(move || {
                if let Ok(local) = model::load_local(&store, tracker.as_ref()) {
                    let _ = events.send_blocking(Event::Local(Arc::new(local)));
                }
                if let Some(sync) = &sync {
                    let _ = sync.send(Command::ScanFinished);
                }
            })
        };
        let DownloadFolders {
            downloads_folder,
            engine_root,
            anime_downloads_folder,
            anime_engine_root,
            cache_root,
            cache_cap,
        } = folders;
        let links_changed: downloads::LinksChanged = scanned.clone();
        let placement = placement::Placement::new(placement::PlacementSetup {
            store: store.clone(),
            downloads_folder,
            engine_root: engine_root.clone(),
            anime: anime_downloads_folder.zip(anime_engine_root.clone()).map(
                |(downloads, engine_root)| placement::AnimeFolders {
                    downloads,
                    engine_root,
                },
            ),
            disk: Arc::new(placement::SystemDisk),
            scanned,
            repackers: Arc::new(repack::Repacker::system),
        });
        let mut setup = downloads::Setup::new(store.clone(), engine_root, notify);
        setup.anime_engine_root = anime_engine_root;
        setup.cache_root = cache_root;
        setup.cache_cap = cache_cap;
        setup.network = network;
        setup.tracker.clone_from(&self.tracker_key);
        setup.links_changed = links_changed;
        setup.hooks = Arc::clone(&placement) as Arc<dyn downloads::Hooks>;
        setup.library = Arc::clone(&placement) as Arc<dyn downloads::LibraryCopy>;
        let service = downloads::DownloadService::new(setup);
        placement.attach(&service);
        if let Some(playback) = &self.playback {
            playback.set_streams(Arc::clone(&service) as Arc<dyn playback::Streams>);
        }
        self.download_service = Some(Arc::clone(&service));
        self.placement = Some(placement);
        let folders = self.scan_folders.borrow().clone();
        self.rescan(folders);
        // Stopping the engine can take seconds, and a quit handler runs
        // on the UI thread, which GPUI lets wait only briefly: the stop
        // runs on a thread of its own, and the quit waits for it no longer
        // than GPUI does. Every state is written as it changes; what a
        // cut-short stop loses is the last second of byte counts.
        self.download_quit = Some(cx.on_app_quit(|this, _| {
            // A RAR, 7z or tar archive being repacked stops now, its tool
            // killed; placement goes on from the intent on the next start.
            repack::shutdown();
            let service = this.download_service.clone();
            let (done, stopped) = async_channel::bounded::<()>(1);
            if let Some(service) = service {
                let spawned = std::thread::Builder::new()
                    .name("download-quit".into())
                    .spawn(move || {
                        service.shutdown();
                        drop(done);
                    });
                if let Err(e) = spawned {
                    tracing::warn!("cannot stop the download engine: {e}");
                }
            }
            async move {
                let _ = stopped.recv().await;
            }
        }));
        let spawned = std::thread::Builder::new()
            .name("download-start".into())
            .spawn(move || {
                if let Err(e) = service.reconcile() {
                    tracing::error!("cannot load the downloads: {e}");
                }
            });
        if let Err(e) = spawned {
            tracing::error!("cannot start the download service: {e}");
        }
    }

    /// The one background state the activity indicator shows.
    #[must_use]
    pub fn activity(&self) -> Activity {
        activity::summarize(
            &self.status,
            &self.sync_activity,
            self.network(),
            &self.downloads,
        )
    }

    /// The tracker's catalogue, for reads off the UI thread. `None`
    /// without a tracker.
    #[must_use]
    pub fn catalog(&self) -> Option<&Arc<Catalog>> {
        self.catalog.as_ref()
    }

    /// The titles to match releases of the tracker work `key` against:
    /// from the lists' entry for it, or else its page kept on disk (fresh
    /// or not). Never a request: `None` when neither holds the work, or
    /// when it has no usable title.
    #[must_use]
    pub fn match_titles(&self, key: WorkKey) -> Option<match_titles::MatchTitles> {
        let titles = if let Some(entry) = self.listed(key) {
            match_titles::MatchTitles::of(&entry.media)
        } else {
            let kept = self.catalog.as_ref()?.peek_details(key)?;
            match_titles::MatchTitles::of(&kept.value.card.media)
        };
        (!titles.is_empty()).then_some(titles)
    }

    /// Uses `catalog`, for tests over detached services.
    #[cfg(test)]
    pub(crate) fn set_catalog(&mut self, catalog: Arc<Catalog>) {
        self.catalog = Some(catalog);
    }

    /// Plays through `playback`, as if the player had started.
    #[cfg(test)]
    pub(crate) fn set_playback(&mut self, playback: Arc<playback::Playback>) {
        self.playback = Some(playback);
    }

    /// Why the last episode did not play, as if the player said so.
    #[cfg(test)]
    pub(crate) fn set_play_failed(&mut self, error: playback::PlaybackError) {
        self.play_failed = Some(Arc::new(error));
    }

    /// Streams and keeps through `service`, as if it had started.
    #[cfg(test)]
    pub(crate) fn set_download_service(&mut self, service: Arc<downloads::DownloadService>) {
        self.download_service = Some(service);
    }

    /// `asked` was the last episode asked to play.
    #[cfg(test)]
    pub(crate) fn set_play_asked(&mut self, asked: PlayAsked) {
        self.play_asked = Some(asked);
    }

    /// What plays, as if the player said so.
    #[cfg(test)]
    pub(crate) fn set_now_playing(&mut self, now: Option<playback::NowPlaying>) {
        self.now_playing = now.map(Arc::new);
    }

    /// The episodes of `scope` airing in `window`, earliest first.
    ///
    /// Answers at once from memory and never waits on the network, so a
    /// screen may call it on every render. When the cache has nothing
    /// fresh, the call starts a background fetch (one per request, not
    /// one per call) and [`Changed::Upstream`] is emitted when it ends:
    /// subscribe to it and ask again. [`AiringView::state`] says whether
    /// the answer is fresh, loading, refreshing, failed or unavailable.
    ///
    /// Adult works follow the account's setting, and are left out when
    /// signed out ([`catalog::adult_content`]).
    #[must_use]
    pub fn airing(&self, scope: &ScheduleScope, window: TimeWindow) -> AiringView {
        self.catalog
            .as_ref()
            .map_or_else(AiringView::unavailable, |c| c.airing_view(scope, window))
    }

    /// How many entries the last scan skipped: files that are not
    /// chapters, and unreadable ones.
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// The tracker adapter, for the login screen's account check. Its
    /// calls block: run them off the UI thread.
    #[must_use]
    pub fn tracker(&self) -> Option<&Arc<dyn Tracker>> {
        self.tracker.as_ref()
    }

    /// The store, for reads off the UI thread.
    #[must_use]
    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// The key the tracker's links are stored under, when there is a
    /// tracker.
    #[must_use]
    pub fn tracker_key(&self) -> Option<&TrackerKey> {
        self.tracker_key.as_ref()
    }

    fn send(&self, command: Command) -> bool {
        self.sync.as_ref().is_some_and(|s| s.send(command).is_ok())
    }

    /// Runs a sync pass now, loading the token again first.
    pub fn sync_now(&self) {
        self.send(Command::SyncNow);
    }

    /// Settles the sync conflict `shown` as the user chose: this
    /// device's values go to the tracker, or the tracker's are kept. One
    /// that changed since it was shown is not settled; the worker sends
    /// it anew instead.
    pub fn resolve_conflict(
        &self,
        shown: domain::conflict::SyncConflict,
        keep: domain::conflict::Keep,
    ) {
        self.send(Command::ResolveConflict(Box::new(shown), keep));
    }

    /// Looks for mpv off the UI thread and, when it is there, makes
    /// playback ready on it: mpv itself starts when an episode is first
    /// played. Its state arrives as [`Event::Player`], what plays as
    /// [`Event::NowPlaying`]. Does nothing without a library database,
    /// or when it already ran.
    pub fn start_playback(&mut self, setup: PlayerSetup) {
        if !matches!(self.player_state, PlayerState::NotStarted) {
            return;
        }
        let (Some(store), Some(events)) = (self.store.clone(), self.events.clone()) else {
            return;
        };
        self.player_state = PlayerState::Checking;
        let sink = playback::SyncSink {
            store: store.clone(),
            key: self.tracker_key.clone(),
            signed: self.signed.clone(),
            image_hosts: tracker::DEFAULT_IMAGE_HOSTS,
            sync: self.sync.clone(),
        };
        let sink = Counted {
            sink,
            saves: Arc::clone(&self.progress_saves),
        };
        let spawned = std::thread::Builder::new()
            .name("player-start".into())
            .spawn(move || {
                let state = ready_player(setup, store, sink, &events);
                let _ = events.send_blocking(Event::Player(state));
            });
        if let Err(e) = spawned {
            tracing::error!("cannot look for the player: {e}");
            self.player_state = PlayerState::Failed;
        }
    }

    /// Playback found its player: streams come from the download
    /// service, and the player quits with the app.
    fn attach_playback(&mut self, playback: Arc<playback::Playback>, cx: &mut Context<Self>) {
        if let Some(service) = &self.download_service {
            playback.set_streams(Arc::clone(service) as Arc<dyn playback::Streams>);
        }
        playback.set_settings(self.play_settings.clone());
        self.player_quit = Some(cx.on_app_quit({
            let playback = Arc::clone(&playback);
            move |_, _| {
                playback.quit();
                async {}
            }
        }));
        self.playback = Some(playback);
    }

    /// Takes what Settings → Player decides, for playback now or once it
    /// is ready.
    pub fn set_play_settings(&mut self, settings: playback::PlaySettings) {
        if settings == self.play_settings {
            return;
        }
        if let Some(playback) = &self.playback {
            playback.set_settings(settings.clone());
        }
        self.play_settings = settings;
    }

    /// How many times Play found no mpv to start.
    #[must_use]
    pub fn mpv_needed(&self) -> u64 {
        self.mpv_needed
    }

    /// Whether episodes can be played.
    #[must_use]
    pub fn player_state(&self) -> &PlayerState {
        &self.player_state
    }

    /// What plays, as the player last reported it.
    #[must_use]
    pub fn now_playing(&self) -> Option<&playback::NowPlaying> {
        self.now_playing.as_deref()
    }

    /// How many reports of the player kept the episode it plays and came
    /// after no save of its progress: where it is in it, four times a
    /// second while it plays, or its state. Each brings a
    /// [`Changed::Status`]; a screen that shows nothing of those, only
    /// the progress saved (every few seconds, on a pause, a seek, the
    /// end), skips the ones that came with this count moving.
    #[must_use]
    pub fn same_episode_reports(&self) -> u64 {
        self.same_episode_reports
    }

    /// Counts a save of the player's progress, as its sink does.
    #[cfg(test)]
    pub(crate) fn count_progress_save(&self) {
        self.progress_saves.fetch_add(1, Ordering::Relaxed);
    }

    /// Why the last episode asked for could not be played, if it could not.
    #[must_use]
    pub fn play_failed(&self) -> Option<&playback::PlaybackError> {
        self.play_failed.as_deref()
    }

    /// [`Services::play_failed`] as reported, with what was asked for:
    /// each failure is its own `Arc`, so one dismissed can be told from
    /// the next.
    #[must_use]
    pub fn play_failure(&self) -> Option<(&Arc<playback::PlaybackError>, Option<&PlayAsked>)> {
        self.play_failed
            .as_ref()
            .map(|e| (e, self.play_asked.as_ref()))
    }

    /// What plays now, as the playback service reports it. A failed
    /// Keep was of the episode before: it does not stand over another.
    fn take_now_playing(&mut self, now: Arc<playback::NowPlaying>) {
        let before = self.now_playing.as_ref().and_then(|n| n.episode);
        if now.episode.is_some() && now.episode != before {
            self.keep_failed = None;
        }
        self.now_playing = Some(now);
    }

    /// How many plays were asked for so far: one asked for since a
    /// stream started replaces it, which fails unreported.
    #[must_use]
    pub fn plays(&self) -> u64 {
        self.plays
    }

    /// Why the last Keep failed, if it did; each failure its own `Arc`.
    #[must_use]
    pub fn keep_failed(&self) -> Option<&Arc<downloads::DownloadError>> {
        self.keep_failed.as_ref()
    }

    /// Plays `chapter`, an episode of the library, shown as `title`, on a
    /// background thread. A failure arrives as [`Event::PlayFailed`].
    pub fn play_chapter(&mut self, chapter: ChapterId, title: String, cx: &App) {
        self.play_asked = Some(PlayAsked {
            title: Some(title.clone()),
            stream: None,
        });
        self.play(cx, move |p| p.play_chapter(chapter, &title).map(drop));
    }

    /// Streams video `file` of `download` with `companions`, shown as
    /// `title`, on a background thread: it may wait up to
    /// [`playback::FIRST_BYTES_TIMEOUT`] for the first bytes. `release`
    /// is the release picked, for the bar's pick line. A failure arrives
    /// as [`Event::PlayFailed`].
    pub fn play_stream(
        &mut self,
        download: domain::ids::DownloadId,
        file: usize,
        companions: Vec<playback::StreamedCompanion>,
        title: String,
        release: Option<playback::Release>,
        cx: &App,
    ) {
        self.play_asked = Some(PlayAsked {
            title: Some(title.clone()),
            stream: Some(download),
        });
        self.play(cx, move |p| {
            p.play_stream(
                download,
                file,
                &companions,
                &title,
                release,
                &torrent::Cancel::new(),
            )
            .map(drop)
        });
    }

    /// Plays the episode of the library after the one playing, on a
    /// background thread.
    pub fn play_next(&mut self, cx: &App) {
        self.play_asked = Some(PlayAsked {
            title: None,
            stream: None,
        });
        self.play(cx, |p| p.play_next().map(drop));
    }

    /// Moves the cached episode playing to the library, on a background
    /// thread: Keep.
    pub fn keep_playing(&self, cx: &App) {
        let (Some(playback), Some(downloads)) =
            (self.playback.clone(), self.download_service().cloned())
        else {
            return;
        };
        let Some(playback::Episode::Streamed { download, .. }) = playback.playing() else {
            return;
        };
        let events = self.events.clone();
        cx.background_executor()
            .spawn(async move {
                match downloads.promote(download) {
                    Ok(()) => playback.kept(download),
                    Err(e) => {
                        tracing::warn!("cannot keep {download}: {e}");
                        if let Some(events) = events {
                            let _ = events.send_blocking(Event::KeepFailed(Arc::new(e)));
                        }
                    }
                }
            })
            .detach();
    }

    /// Sends `control` to the player.
    pub fn player_control(&self, control: player::Control) {
        if let Some(playback) = &self.playback {
            playback.send(control);
        }
    }

    /// Gives up a stream still on its way to the player.
    pub fn cancel_loading(&self) {
        if let Some(playback) = &self.playback {
            playback.cancel_loading();
        }
    }

    /// Stops what plays.
    pub fn stop_playing(&self) {
        if let Some(playback) = &self.playback {
            playback.stop();
        }
    }

    fn play(
        &mut self,
        cx: &App,
        f: impl FnOnce(&playback::Playback) -> Result<(), playback::PlaybackError> + Send + 'static,
    ) {
        self.play_failed = None;
        self.plays += 1;
        let Some(playback) = self.playback.clone() else {
            self.play_failed = Some(Arc::new(playback::PlaybackError::Player));
            self.mpv_needed += 1;
            // Through the worker's queue, so whoever observes hears it.
            if let Some(events) = &self.events {
                let _ = events.try_send(Event::MpvNeeded);
            }
            return;
        };
        let events = self.events.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = f(&playback)
                    && reported(&e)
                {
                    tracing::warn!("cannot play the episode: {e}");
                    if let Some(events) = events {
                        let _ = events.send_blocking(Event::PlayFailed(Arc::new(e)));
                    }
                }
            })
            .detach();
    }

    /// Records reading progress at once, on a background thread, with the
    /// tracker update it calls for: a page read is on disk within moments,
    /// whatever the sync worker is doing. The worker then refreshes the
    /// library and, if an update was queued, sends it after a quiet moment.
    /// Without a worker the library is refreshed from here. A chapter
    /// stored as completed stays completed.
    pub fn record_progress(&self, chapter: ChapterId, progress: ChapterProgress, cx: &App) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let id = self.next_write.fetch_add(1, Ordering::Relaxed);
        lock(&self.in_flight).insert(id, (chapter, progress));
        let key = self.tracker_key.clone();
        let signed = self.signed.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let sync = self.sync.clone();
        let events = self.events.clone();
        cx.background_executor()
            .spawn(async move {
                let queued = write_progress(&store, key.as_ref(), &signed, chapter, progress);
                lock(&in_flight).remove(&id);
                let told = sync
                    .as_ref()
                    .is_some_and(|s| s.send(Command::ProgressSaved { queued }).is_ok());
                if !told && let Some(events) = events {
                    match model::load_local(&store, key.as_ref()) {
                        Ok(local) => {
                            let _ = events.send_blocking(Event::Local(Arc::new(local)));
                        }
                        Err(e) => tracing::warn!("cannot read the library: {e}"),
                    }
                }
            })
            .detach();
    }

    /// Writes, on this thread, the progress handed to background writes
    /// that have not finished: the app is quitting, and they may never
    /// run. One that finishes meanwhile is written twice, to the same
    /// effect.
    pub fn finish_writes(&self) {
        let waiting = std::mem::take(&mut *lock(&self.in_flight));
        for (chapter, progress) in waiting.into_values() {
            self.save_progress_now(chapter, progress);
        }
    }

    /// Writes reading progress on this thread, with its tracker update:
    /// for the last progress of a session as the app quits. The next sync
    /// pass sends what was queued.
    pub fn save_progress_now(&self, chapter: ChapterId, progress: ChapterProgress) {
        if let Some(store) = &self.store {
            write_progress(
                store,
                self.tracker_key.as_ref(),
                &self.signed,
                chapter,
                progress,
            );
        }
    }

    /// Keeps a new token, already checked to belong to `viewer`, in the
    /// secret store; the sync state is `viewer`'s from then on. The reply
    /// says where it went, or that the sign-in was refused because the
    /// sync state could not be claimed for `viewer`. `None` without a tracker or a library database.
    /// Call [`Services::sync_now`] after it.
    #[must_use]
    pub fn sign_in(
        &self,
        token: AccessToken,
        viewer: tracker::Viewer,
    ) -> Option<Receiver<Result<sync::SignedIn, sync::SignInRefused>>> {
        let (tx, rx) = async_channel::bounded(1);
        // Nothing read from now on is queued until the worker has claimed
        // the sync state for `viewer` or refused the sign-in.
        // The guard goes with the command: the sign-in finishes when the
        // worker is done with it, or when the command is dropped.
        let signing_in = self.signed.begin_sign_in();
        self.send(Command::SignIn(token, viewer, signing_in, tx))
            .then_some(rx)
    }

    /// Removes the token from the secret store and ends the session.
    /// `None` without a tracker or a library database.
    #[must_use]
    pub fn sign_out(&self) -> Option<Receiver<sync::SignOut>> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Command::SignOut(tx)).then_some(rx)
    }

    /// Scans the anime folder `folder` with the library folders from now
    /// on, whenever it is there, whether or not the user listed it (M3
    /// plan, scope 14), and scans again.
    pub fn scan_anime_folder(&mut self, folder: PathBuf) {
        self.anime_folder = Some(folder);
        let folders = self.scan_folders.borrow().clone();
        self.rescan(folders);
    }

    /// Scans `folders` again in the background. The settings screen calls
    /// it after the folder list changes, and for "Rescan".
    pub fn rescan(&self, folders: Vec<PathBuf>) {
        self.scan(worker::Scan {
            retire: Vec::new(),
            folders,
        });
    }

    /// Stops scanning the folder `removed` and scans `folders`. Its works
    /// are marked missing, so they leave the library, but their reading
    /// progress, tracker links and unsent changes are kept: adding the
    /// folder back brings them back.
    pub fn remove_folder(&self, removed: PathBuf, folders: Vec<PathBuf>) {
        self.scan(worker::Scan {
            retire: vec![removed],
            folders,
        });
    }

    fn scan(&self, mut scan: worker::Scan) {
        let (Some(store), Some(events)) = (&self.store, &self.events) else {
            return;
        };
        self.scan_folders.borrow_mut().clone_from(&scan.folders);
        // The downloads folder is a library folder of its own (ADR 0020),
        // whether or not the user listed it; until its first download it
        // may not be there.
        if let Some(folder) = self.downloads_folder()
            && folder.is_dir()
            && !scan.folders.contains(&folder)
        {
            scan.folders.push(folder);
        }
        if let Some(folder) = &self.anime_folder
            && folder.is_dir()
            && !scan.folders.contains(folder)
        {
            scan.folders.push(folder.clone());
        }
        if !self.threaded {
            worker::run_scan(
                store,
                self.tracker_key.as_ref(),
                &scan,
                events,
                self.sync.as_ref(),
            );
            return;
        }
        if let Some(scanner) = &self.scanner {
            scanner.push(scan);
        } else {
            tracing::error!("there is no scan thread");
        }
    }

    /// The account whose lists are shown, while its session is open.
    #[must_use]
    pub fn account(&self) -> Option<UserId> {
        self.session
            .get(std::time::SystemTime::now())
            .map(|s| s.viewer.id)
    }

    /// The entry the lists hold for a work, if they hold one and they are
    /// the lists of the account signed in now: lists kept from another
    /// account never mark a work as listed.
    #[must_use]
    pub fn listed(&self, key: WorkKey) -> Option<&ListEntry> {
        if self.remote.owner.is_none() || self.remote.owner != self.account() {
            return None;
        }
        self.remote
            .entries
            .iter()
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
    }

    /// The tracker's progress of every anime on the lists of the account
    /// signed in now, by entry: what "Find episodes" counts as watched.
    #[must_use]
    pub fn anime_progress(&self) -> Vec<(tracker::RemoteId, u32)> {
        anime_progress(&self.remote, self.account())
    }

    /// Whether the add action may be offered for `media`, and for whose
    /// lists; why not otherwise.
    ///
    /// # Errors
    ///
    /// [`AddBlocked`].
    pub fn can_add(&self, media: &tracker::Media) -> Result<UserId, AddBlocked> {
        let session = self.add_session()?;
        if media.is_adult != Some(false) && session.viewer.display_adult != Some(true) {
            return Err(AddBlocked::Hidden);
        }
        Ok(session.viewer.id)
    }

    /// Whether adds may be offered at all now, before the work is known:
    /// a sync worker and an open session.
    ///
    /// # Errors
    ///
    /// [`AddBlocked`], never [`AddBlocked::Hidden`].
    pub fn can_offer_add(&self) -> Result<UserId, AddBlocked> {
        self.add_session().map(|s| s.viewer.id)
    }

    fn add_session(&self) -> Result<session::Session, AddBlocked> {
        if self.sync.is_none() {
            return Err(AddBlocked::Unavailable);
        }
        self.session
            .get(std::time::SystemTime::now())
            .ok_or(match self.status.session {
                session::SessionState::Unverified | session::SessionState::Unknown => {
                    AddBlocked::Unconfirmed
                }
                _ => AddBlocked::SignedOut,
            })
    }

    /// Whether the work's page is being read for an add
    /// ([`Services::add_by_key`]).
    #[must_use]
    pub fn add_reading(&self, key: WorkKey) -> bool {
        self.add_reads.contains(&key)
    }

    /// Adds the work `key` with `status`, for a screen that knows only
    /// the work's key, such as the Schedule: its page is read first
    /// through the catalogue, for its record and whether it is safe for
    /// the account, and then it is added as [`Services::add_to_list`]
    /// does, under the rules of [`Services::can_add`]. Nothing is
    /// guessed: a work the read cannot vouch for is not added, and
    /// [`Services::add_failure`] says why. A work already in the lists is
    /// left as it is.
    pub fn add_by_key(
        &mut self,
        key: WorkKey,
        status: tracker::ListStatus,
        cx: &mut Context<Self>,
    ) {
        if self.add_reads.contains(&key) || self.adding.contains_key(&key) {
            return;
        }
        if self.listed(key).is_some() || self.can_offer_add().is_err() {
            return;
        }
        let Some(catalog) = self.catalog.clone() else {
            return;
        };
        self.add_failed.remove(&key);
        self.add_reads.insert(key);
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.details(key));
        }));
        cx.spawn(async move |this, cx| {
            let read = rx.recv().await;
            let _ = this.update(cx, |s, cx| {
                s.add_reads.remove(&key);
                match read {
                    Ok(Ok(d)) if d.list_entry.is_some() => {}
                    Ok(Ok(d)) => match s.can_add(&d.card.media) {
                        Ok(owner) => s.add_to_list(
                            &ListAdd {
                                media: d.card.media.clone(),
                                status,
                                cover: covers::best(&d.card.cover),
                                banner: d.banner.clone(),
                                owner,
                            },
                            cx,
                        ),
                        Err(AddBlocked::Hidden) => {
                            s.add_failed.insert(key, AddFailure::Hidden);
                        }
                        Err(_) => {
                            s.add_failed.insert(key, AddFailure::SignedOut);
                        }
                    },
                    Ok(Err(tracker::Error::AdultHidden)) => {
                        s.add_failed.insert(key, AddFailure::Hidden);
                    }
                    Ok(Err(e)) => {
                        tracing::info!("cannot read a work to add it: {e}");
                        s.add_failed.insert(key, AddFailure::Failed);
                    }
                    Err(_) => {
                        s.add_failed.insert(key, AddFailure::Failed);
                    }
                }
                cx.emit(Changed::Library);
                cx.notify();
            });
        })
        .detach();
        cx.emit(Changed::Library);
        cx.notify();
    }

    /// Why the last add of a work did not happen, if it did not.
    #[must_use]
    pub fn add_failure(&self, key: WorkKey) -> Option<AddFailure> {
        self.add_failed.get(&key).copied()
    }

    /// Forgets why the last add of a work did not happen.
    pub fn dismiss_add_failure(&mut self, key: WorkKey, cx: &mut Context<Self>) {
        if self.add_failed.remove(&key).is_some() {
            cx.emit(Changed::Library);
            cx.notify();
        }
    }

    /// Adds `add`'s work to the lists of the account signed in: it shows
    /// there at once, and the change goes through the outbox, so it is
    /// kept offline and sent, and retried, by the sync worker. If it
    /// cannot be queued, or the tracker refuses it, it comes off the
    /// lists again and [`Services::add_failure`] says why. Asking again
    /// while one is queued queues nothing more.
    pub fn add_to_list(&mut self, add: &ListAdd, cx: &mut Context<Self>) {
        let key = add.key();
        if self.adding.contains_key(&key) {
            return;
        }
        self.add_failed.remove(&key);
        let (tx, rx) = async_channel::bounded(1);
        if !self.send(Command::AddToList(add.clone(), tx)) {
            self.add_failed.insert(key, AddFailure::Failed);
            cx.emit(Changed::Library);
            cx.notify();
            return;
        }
        self.adding.insert(key, add.entry());
        self.show_adding();
        cx.spawn(async move |this, cx| {
            let answer = rx.recv().await.unwrap_or(Err(AddError::Store));
            let _ = this.update(cx, |s, cx| s.add_answered(key, answer, cx));
        })
        .detach();
        cx.emit(Changed::Library);
        cx.notify();
    }

    /// The worker answered an add: from now on its lists carry it, or it
    /// was not queued and comes off them.
    fn add_answered(&mut self, key: WorkKey, answer: Result<(), AddError>, cx: &mut Context<Self>) {
        let Some(shown) = self.adding.remove(&key) else {
            return;
        };
        if let Err(e) = answer {
            let remote = Arc::make_mut(&mut self.remote);
            remote.entries.retain(|e| *e != shown);
            self.add_failed.insert(key, e.into());
            cx.emit(Changed::Library);
            cx.notify();
        }
    }

    /// Puts the adds waiting for the worker in the lists, where the lists
    /// do not have the work yet.
    fn show_adding(&mut self) {
        let missing: Vec<ListEntry> = self
            .adding
            .iter()
            .filter(|(k, _)| self.listed(**k).is_none())
            .map(|(_, e)| e.clone())
            .collect();
        if !missing.is_empty() {
            Arc::make_mut(&mut self.remote).entries.extend(missing);
        }
    }

    /// Asks what `edit` would send to the lists of `owner` (the
    /// [`RemoteSnapshot::owner`] the edit was built from), without sending
    /// it. `None` without a tracker.
    #[must_use]
    pub fn plan_list(
        &self,
        edit: ListEdit,
        owner: UserId,
    ) -> Option<Receiver<Result<Vec<PlannedMutation>, ListError>>> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Command::PlanList(edit, owner, tx)).then_some(rx)
    }

    /// Makes the list edit `edit` if it still comes to exactly the
    /// `reviewed` mutations of [`Services::plan_list`]. `None` without a
    /// tracker.
    #[must_use]
    pub fn apply_list(
        &self,
        edit: ListEdit,
        owner: UserId,
        reviewed: Vec<PlannedMutation>,
    ) -> Option<Receiver<Result<(), ListError>>> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Command::ApplyList(edit, owner, reviewed, tx))
            .then_some(rx)
    }
}

/// The progress of every anime on `lists`, by entry, when they are the
/// lists of `account`; none for lists kept from another account or read
/// signed out.
fn anime_progress(
    lists: &RemoteSnapshot,
    account: Option<UserId>,
) -> Vec<(tracker::RemoteId, u32)> {
    if lists.owner.is_none() || lists.owner != account {
        return Vec::new();
    }
    lists
        .entries
        .iter()
        .filter(|e| e.media.kind == tracker::MediaKind::Anime)
        .map(|e| (e.media.id, e.progress.count))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use domain::{progress::ChapterProgress, time::Timestamp};
    use gpui::{AppContext as _, TestAppContext};
    use tracker::{EntryUpdate, Progress, TitleLanguage, fake::FakeWrite};

    use super::*;
    use crate::services::{
        session::{Fixed, SessionState},
        sync::tests as fixtures,
    };

    #[test]
    fn anime_progress_is_the_signed_in_accounts_only() {
        use tracker::{ListStatus, MediaKind as RKind, fake};
        let lists = RemoteSnapshot {
            entries: vec![
                fake::entry(RKind::Anime, 1, "Example Anime", ListStatus::Current, 4),
                fake::entry(RKind::Manga, 2, "Example Manga", ListStatus::Current, 9),
                fake::entry(RKind::Anime, 3, "Example Anime 2", ListStatus::Planning, 0),
            ],
            owner: Some(UserId(7)),
            ..RemoteSnapshot::default()
        };
        assert_eq!(
            anime_progress(&lists, Some(UserId(7))),
            [(tracker::RemoteId(1), 4), (tracker::RemoteId(3), 0)]
        );
        assert_eq!(
            anime_progress(&lists, Some(UserId(8))),
            Vec::new(),
            "another account's"
        );
        assert_eq!(anime_progress(&lists, None), Vec::new(), "signed out");
        let unowned = RemoteSnapshot {
            owner: None,
            ..lists
        };
        assert_eq!(anime_progress(&unowned, None), Vec::new());
    }

    #[gpui::test]
    fn an_account_gone_takes_its_kept_answers_with_it(cx: &mut TestAppContext) {
        use crate::services::{
            catalog::{Catalog, inline_runner, tests::session_of},
            catalog_cache::DiskCache,
            fake_catalog,
            session::SharedSession,
        };
        let fake = fake_catalog::shared();
        let key = fake.put_work(tracker::MediaKind::Anime, 1, "Kite Season", false);
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(
            storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
        );
        let shared = SharedSession::default();
        shared.set(Some(session_of(7, Some(true))));
        let catalog = Arc::new(
            Catalog::new(
                fake.clone(),
                shared.clone(),
                inline_runner(),
                Arc::new(|| {}),
            )
            .keeping_in(disk),
        );
        catalog.details_tagged(key).0.unwrap();
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(Arc::clone(&catalog)));
        let ended = |account_gone| {
            worker::Event::Ended(sync::Ended {
                account_gone,
                adult: false,
            })
        };
        // Only the token went: the account's answers stay for it.
        services.update(cx, |s, cx| s.apply(ended(false), cx));
        assert!(catalog.peek_details(key).is_some());
        services.update(cx, |s, cx| s.apply(ended(true), cx));
        cx.run_until_parked();
        assert!(catalog.peek_details(key).is_none(), "signed out: gone");
    }

    #[gpui::test]
    fn match_titles_come_from_the_kept_page_with_its_synonyms(cx: &mut TestAppContext) {
        use crate::services::{
            catalog::{Catalog, inline_runner, tests::session_of},
            catalog_cache::DiskCache,
            fake_catalog,
            session::SharedSession,
        };
        let fake = fake_catalog::shared();
        let key = fake.put_work(tracker::MediaKind::Manga, 3, "Example Manga", false);
        fake.edit_work(3, |d| {
            d.card.media.title.english = Some("example manga".into());
            d.card.media.synonyms = vec![
                "The Example\u{202e} Book".into(),
                "EXAMPLE MANGA".into(),
                "\u{200b}".into(),
            ];
        });
        let unseen = fake.put_work(tracker::MediaKind::Manga, 4, "Example Tales", false);
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(
            storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
        );
        let shared = SharedSession::default();
        shared.set(Some(session_of(7, Some(false))));
        let catalog = Arc::new(
            Catalog::new(
                fake.clone(),
                shared.clone(),
                inline_runner(),
                Arc::new(|| {}),
            )
            .keeping_in(disk),
        );
        let services = cx.new(|_| Services::detached());
        assert_eq!(services.read_with(cx, |s, _| s.match_titles(key)), None);
        services.update(cx, |s, _| s.set_catalog(Arc::clone(&catalog)));
        catalog.details_tagged(key).0.unwrap();
        let reads = fake.calls().len();
        let titles = services
            .read_with(cx, |s, _| s.match_titles(key))
            .expect("the page is kept");
        assert_eq!(
            titles.iter().collect::<Vec<_>>(),
            ["Example Manga", "The Example Book"]
        );
        // Never a request: a work not read yet has no titles.
        assert_eq!(services.read_with(cx, |s, _| s.match_titles(unseen)), None);
        assert_eq!(fake.calls().len(), reads);
    }

    #[gpui::test]
    fn the_anime_folder_is_scanned_whenever_it_is_there(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        let before = services.read_with(cx, |s, _| s.local().works.len());

        let home = tempfile::tempdir().unwrap();
        let anime = home.path().join("Anime");
        // Not there yet: nothing is scanned and nothing fails.
        services.update(cx, |s, _| s.scan_anime_folder(anime.clone()));
        cx.run_until_parked();
        assert_eq!(services.read_with(cx, |s, _| s.local().works.len()), before);

        std::fs::create_dir_all(anime.join("Paper Kite")).unwrap();
        std::fs::write(
            anime.join("Paper Kite/Paper Kite - 01.mkv"),
            scan::video::tests::mkv(),
        )
        .unwrap();
        // Any later scan takes it, though no folder list names it.
        services.update(cx, |s, _| s.rescan(Vec::new()));
        cx.run_until_parked();
        services.read_with(cx, |s, _| {
            assert_eq!(s.local().works.len(), before + 1);
        });
        let stored = f.store.folders().unwrap();
        assert!(
            stored.iter().any(|folder| folder.path == anime),
            "{stored:?}"
        );
    }

    #[gpui::test]
    fn a_scan_counts_skipped_files_and_a_removed_folder_keeps_its_data(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let stored = f.store.folders().unwrap()[0].path.clone();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        assert_eq!(services.read_with(cx, |s, _| s.local().works.len()), 2);

        let shelf = tempfile::tempdir().unwrap();
        let series = shelf.path().join("Paper Kite");
        std::fs::create_dir(&series).unwrap();
        std::fs::write(series.join("Paper Kite c01.cbz"), b"x").unwrap();
        std::fs::write(series.join("notes.txt"), b"not a chapter").unwrap();
        let shelf_path = shelf.path().to_owned();
        services.update(cx, |s, _| s.rescan(vec![shelf_path.clone()]));
        cx.run_until_parked();
        services.read_with(cx, |s, _| {
            assert_eq!(s.skipped(), 1);
            assert_eq!(s.local().works.len(), 3);
        });

        // Reading progress and an unsent change in the folder to remove.
        let work = f
            .store
            .works(None)
            .unwrap()
            .into_iter()
            .find(|w| w.title == "Lantern Atlas")
            .unwrap()
            .id;
        let chapter = f.store.chapters(work).unwrap()[0].id;
        let read = ChapterProgress {
            page: 7,
            completed: true,
            updated_at: Timestamp::from_millis(9),
        };
        f.store.set_progress(chapter, read).unwrap();
        let key = domain::tracker::TrackerKey::new("fake").unwrap();
        let update = domain::outbox::ProgressUpdate {
            chapters: 1,
            volumes: None,
            status: None,
        };
        f.store
            .outbox_enqueue(work, &key, update, Timestamp::from_millis(9))
            .unwrap();

        services.update(cx, |s, _| {
            s.remove_folder(stored.clone(), vec![shelf_path.clone()]);
        });
        cx.run_until_parked();
        assert_eq!(
            services.read_with(cx, |s, _| s.local().works.len()),
            1,
            "only the remaining folder's work is shown"
        );
        assert_eq!(
            f.store.progress(chapter).unwrap(),
            Some(read),
            "the progress is kept"
        );
        assert_eq!(
            f.store.outbox_dequeue(&key, 10).unwrap().len(),
            1,
            "the unsent change is kept"
        );

        // A later scan of the other folders leaves it out for good.
        services.update(cx, |s, _| s.rescan(vec![shelf_path.clone()]));
        cx.run_until_parked();
        assert_eq!(services.read_with(cx, |s, _| s.local().works.len()), 1);
    }

    #[gpui::test]
    fn a_folder_added_back_returns_with_its_progress(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        let shelf_path = f.store.folders().unwrap()[0].path.clone();
        let read = ChapterProgress {
            page: 7,
            completed: true,
            updated_at: Timestamp::from_millis(9),
        };
        // A folder removed and then added back, with the same files on
        // disk, returns with its works' ids and progress.
        let extra = tempfile::tempdir().unwrap();
        std::fs::create_dir(extra.path().join("Moon Gate")).unwrap();
        std::fs::write(extra.path().join("Moon Gate/Moon Gate c01.cbz"), b"moon").unwrap();
        let extra_path = extra.path().to_owned();
        let both = vec![shelf_path.clone(), extra_path.clone()];
        services.update(cx, |s, _| s.rescan(both.clone()));
        cx.run_until_parked();
        let moon = |f: &fixtures::Fixture| {
            f.store
                .works(None)
                .unwrap()
                .into_iter()
                .find(|w| w.title == "Moon Gate")
                .map(|w| w.id)
        };
        let moon_work = moon(&f).expect("scanned");
        let moon_chapter = f.store.chapters(moon_work).unwrap()[0].id;
        f.store.set_progress(moon_chapter, read).unwrap();
        services.update(cx, |s, _| {
            s.remove_folder(extra_path.clone(), vec![shelf_path.clone()]);
        });
        cx.run_until_parked();
        assert_eq!(moon(&f), None, "removed");
        services.update(cx, |s, _| s.rescan(both));
        cx.run_until_parked();
        assert_eq!(moon(&f), Some(moon_work), "the same work, not a new one");
        assert_eq!(f.store.progress(moon_chapter).unwrap(), Some(read));
        assert!(services.read_with(cx, |s, _| {
            s.local().works.iter().any(|w| w.work.title == "Moon Gate")
        }));
    }

    #[gpui::test]
    fn the_entity_shows_what_the_worker_finds_and_forwards_progress(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let fake = f.fake.clone();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        cx.run_until_parked();
        services.read_with(cx, |s, _| {
            assert_eq!(s.local().works.len(), 2, "the stored library shows at once");
            assert!(!s.scanning());
        });

        worker.pump();
        worker.pass();
        cx.run_until_parked();
        let work = services.read_with(cx, |s, _| {
            assert!(matches!(s.status().session, SessionState::SignedIn { .. }));
            assert_eq!(s.remote().entries.len(), 3);
            s.local()
                .works
                .iter()
                .find(|w| w.work.title == "Lantern Atlas")
                .map(|w| w.work.id)
                .unwrap()
        });
        let chapters = f.store.chapters(work).unwrap();
        let progress = ChapterProgress {
            page: 20,
            completed: true,
            updated_at: Timestamp::from_millis(5),
        };
        services.read_with(cx, |s, cx| {
            s.record_progress(chapters[0].id, progress, cx);
            s.record_progress(chapters[1].id, progress, cx);
        });
        cx.run_until_parked();
        assert_eq!(worker.pump(), 2, "each write tells the worker");
        cx.run_until_parked();
        worker.pass();
        cx.run_until_parked();
        let writes = fake.writes();
        assert!(
            matches!(
                writes.as_slice(),
                [FakeWrite::UpdateEntry(EntryUpdate {
                    progress: Some(Progress { count: 2, .. }),
                    ..
                })]
            ),
            "{writes:?}"
        );
    }

    /// What any screen could show of the tracker's lists: entries, list
    /// names, and the status and progress links mirror.
    fn shown_of_the_lists(s: &Services) -> (usize, usize, Vec<String>) {
        let items: Vec<_> = crate::nav::MediaKind::ALL
            .into_iter()
            .flat_map(|tab| library::items(s.local(), s.remote(), tab))
            .collect();
        let entries = items.iter().filter(|i| i.entry.is_some()).count();
        let mirrored: Vec<_> = s
            .local()
            .works
            .iter()
            .filter_map(|w| w.link.as_ref())
            .filter(|l| l.status.is_some() || l.remote_progress.is_some())
            .map(|l| l.remote_id.to_string())
            .collect();
        (entries, s.remote().custom_lists.len(), mirrored)
    }

    #[gpui::test]
    fn after_a_sign_out_no_screen_shows_the_lists(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(
            services.read_with(cx, |s, _| shown_of_the_lists(s)),
            (3, 2, vec!["10".to_owned()]),
            "signed in, the lists show"
        );

        let reply = services.read_with(cx, |s, _| s.sign_out()).unwrap();
        worker.pump();
        cx.run_until_parked();
        assert!(reply.try_recv().is_ok());
        assert_eq!(
            services.read_with(cx, |s, _| shown_of_the_lists(s)),
            (0, 0, Vec::new())
        );
        assert_eq!(services.read_with(cx, |s, _| s.remote().owner), None);
    }

    #[gpui::test]
    fn reading_during_a_sign_in_waits_for_the_worker_to_claim(cx: &mut TestAppContext) {
        use crate::services::session::Signed;
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pass();
        cx.run_until_parked();
        let viewer = f.fake.viewer(&fixtures::token()).unwrap();
        let reply = services
            .read_with(cx, |s, _| s.sign_in(fixtures::token(), viewer))
            .unwrap();
        // Asked for, not yet handled by the worker.
        let signed = services.read_with(cx, |s, _| s.signed.clone());
        assert_eq!(signed.get(), Signed::SigningIn);
        worker.pump();
        assert!(matches!(reply.try_recv(), Ok(Ok(_))));
        assert_eq!(
            signed.get(),
            Signed::Account(sync::account_id(fixtures::OWNER))
        );
    }

    /// Counts how often the cover cache was emptied.
    #[derive(Default)]
    struct Clears(std::sync::atomic::AtomicUsize);

    impl covers::CoverFetch for Clears {
        fn fetch(&self, _: &tracker::ImageUrl) -> Result<Vec<u8>, String> {
            Err("no downloads in tests".into())
        }

        fn clear(&self) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    /// Signs in an account with `adult` set as its setting, signs it
    /// out, and says how often the cover cache was emptied.
    fn clears_after_sign_out(adult: Option<bool>, cx: &mut TestAppContext) -> usize {
        let f = fixtures::fixture();
        let fake = Arc::new(tracker::fake::FakeTracker::new(tracker::Viewer {
            id: fixtures::OWNER,
            name: "example-reader".into(),
            display_adult: adult,
            title_language: None,
            avatar: None,
        }));
        let clears = Arc::new(Clears::default());
        let fetch: Arc<dyn covers::CoverFetch> = clears.clone();
        cx.update(|cx| cx.set_global(covers::Covers::with(fetch)));
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(fake),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(clears.0.load(Ordering::Relaxed), 0, "kept while signed in");
        let _reply = services.read_with(cx, |s, _| s.sign_out());
        worker.pump();
        cx.run_until_parked();
        clears.0.load(Ordering::Relaxed)
    }

    #[gpui::test]
    fn a_sign_out_after_adult_works_empties_the_cover_cache(cx: &mut TestAppContext) {
        assert_eq!(clears_after_sign_out(Some(true), cx), 1);
    }

    #[gpui::test]
    fn a_sign_out_without_adult_works_keeps_the_cover_cache(cx: &mut TestAppContext) {
        assert_eq!(clears_after_sign_out(Some(false), cx), 0);
        assert_eq!(clears_after_sign_out(None, cx), 0, "not shown: excluded");
    }

    #[gpui::test]
    fn a_refused_token_takes_the_lists_off_the_screens(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(services.read_with(cx, |s, _| s.remote().entries.len()), 3);
        f.fake.fail_next(tracker::Error::Unauthorized);
        worker.pass();
        cx.run_until_parked();
        services.read_with(cx, |s, _| {
            assert_eq!(s.status().session, SessionState::Expired);
            assert_eq!(s.remote(), &RemoteSnapshot::default());
        });
    }

    #[gpui::test]
    fn the_schedule_reads_the_catalogue_once_there_is_one(cx: &mut TestAppContext) {
        use std::time::UNIX_EPOCH;

        use crate::services::{
            catalog::tests::catalog, fake_catalog, schedule::Query, upstream::Schedules,
        };
        let fake = fake_catalog::shared();
        fake.put_work(tracker::MediaKind::Anime, 1, "Kite Season", false);
        fake.put_airing(1, 4, 1_900_000_100);
        let from = UNIX_EPOCH + Duration::from_secs(1_900_000_000);
        let until = from + Duration::from_hours(24);
        let everything = |cx: &mut TestAppContext| {
            cx.update(|cx| Schedules::get(cx).airing(&Query::Everything, from, until))
        };
        // Without it, Home's source: nothing for Everything.
        assert_eq!(everything(cx).unwrap().listings, []);
        let catalog = catalog(&fake, None);
        cx.update(|cx| set_sources(&catalog, cx));
        everything(cx).unwrap();
        let got = everything(cx).unwrap();
        assert_eq!(got.listings.len(), 1);
        assert_eq!(got.listings[0].title.as_deref(), Some("Kite Season"));
    }

    #[gpui::test]
    fn the_catalogue_follows_the_session_the_worker_opens(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let fake = Arc::new(tracker::fake::FakeTracker::new(tracker::Viewer {
            id: fixtures::OWNER,
            name: "example-reader".into(),
            display_adult: Some(true),
            title_language: None,
            avatar: None,
        }));
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(fake),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let adult =
            |cx: &mut TestAppContext| services.read_with(cx, |s, _| s.catalog().map(|c| c.adult()));
        assert_eq!(
            adult(cx),
            Some(tracker::AdultContent::Exclude),
            "no session yet"
        );
        worker.unwrap().pass();
        assert_eq!(adult(cx), Some(tracker::AdultContent::Include));
    }

    /// The title language is the session's: known as soon as a session
    /// opens, even when its lists cannot be read, and never another
    /// account's.
    #[gpui::test]
    fn a_warm_start_shows_titles_in_the_language_of_the_last_session(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        f.fake.switch_account(tracker::Viewer {
            id: fixtures::OWNER,
            name: "example-reader".into(),
            display_adult: None,
            title_language: Some(TitleLanguage::Native),
            avatar: None,
        });
        fixtures::engine(&f, true).cycle(std::time::SystemTime::now());
        let calls = f.fake.calls();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        assert_eq!(f.fake.calls(), calls, "no session yet");
        assert_eq!(
            services.read_with(cx, |s, _| s.title_language()),
            TitleLanguage::Native
        );
    }

    #[gpui::test]
    fn a_warm_start_shows_the_lists_last_seen_before_the_tracker_answers(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let mut kite = tracker::fake::entry(
            tracker::MediaKind::Anime,
            12,
            "Kite Season",
            tracker::ListStatus::Current,
            3,
        );
        let host = tracker::fake::IMAGE_HOST;
        kite.cover = tracker::ImageUrl::parse(&format!("https://{host}/cover/12.jpg"), &[host]);
        f.fake.put_entry(kite.clone());
        fixtures::engine(&f, true).cycle(std::time::SystemTime::now());
        let calls = f.fake.calls();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        // No pass ran: the lists come from the library database.
        assert_eq!(f.fake.calls(), calls);
        let items = services.read_with(cx, |s, _| {
            library::items(s.local(), s.remote(), crate::nav::MediaKind::Anime)
        });
        let kite_card = items
            .iter()
            .find(|i| i.title == "Kite Season")
            .expect("the tracker-only work is on the first frame");
        assert!(!kite_card.on_disk);
        assert_eq!(kite_card.list_cover(), kite.cover.as_ref());
        // The kept lists name the account on record, but until its
        // session opens no work counts as listed (no add is offered
        // or refused on them).
        let key = WorkKey {
            kind: tracker::MediaKind::Anime,
            id: tracker::RemoteId(12),
        };
        services.read_with(cx, |s, _| {
            assert_eq!(s.remote().owner, Some(fixtures::OWNER));
            assert_eq!(s.listed(key), None);
        });
    }

    /// A cover a page read is kept with the link of the local work linked
    /// to that entry, and the library reads it back with the work, so it
    /// shows with the entry off the lists.
    #[gpui::test]
    fn a_cover_a_page_read_is_kept_with_the_works_link(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        fixtures::engine(&f, true).cycle(std::time::SystemTime::now());
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        let host = tracker::fake::IMAGE_HOST;
        let read = tracker::ImageUrl::parse(&format!("https://{host}/page/10.jpg"), &[host]);
        let key = WorkKey {
            kind: tracker::MediaKind::Manga,
            id: tracker::RemoteId(10),
        };
        services.update(cx, |s, cx| s.note_cover(key, read.clone(), cx));
        cx.run_until_parked();
        let tracker_key = services.read_with(cx, |s, _| s.tracker_key().cloned().unwrap());
        let lantern = f
            .store
            .works(None)
            .unwrap()
            .into_iter()
            .find(|w| w.title == "Lantern Atlas")
            .unwrap()
            .id;
        assert_eq!(
            f.store.link_covers(&tracker_key).unwrap(),
            [(lantern, read.as_ref().unwrap().as_str().to_owned())]
        );
        let local = model::load_local(&f.store, Some(&tracker_key)).unwrap();
        let work = local.works.iter().find(|w| w.work.id == lantern).unwrap();
        assert_eq!(work.link_cover, read);
    }

    /// A page's cover is kept only with the links of works of its own
    /// kind: an anime entry sharing its number with the manga entry a
    /// work is linked to is another entry, and its cover is not the
    /// manga's.
    #[gpui::test]
    fn a_page_cover_never_goes_to_a_work_of_the_other_kind(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        fixtures::engine(&f, true).cycle(std::time::SystemTime::now());
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        let host = tracker::fake::IMAGE_HOST;
        let read = tracker::ImageUrl::parse(&format!("https://{host}/page/a10.jpg"), &[host]);
        // "Lantern Atlas" is linked to the manga entry 10.
        let anime = WorkKey {
            kind: tracker::MediaKind::Anime,
            id: tracker::RemoteId(10),
        };
        services.update(cx, |s, cx| s.note_cover(anime, read.clone(), cx));
        cx.run_until_parked();
        let tracker_key = services.read_with(cx, |s, _| s.tracker_key().cloned().unwrap());
        assert_eq!(f.store.link_covers(&tracker_key).unwrap(), []);
    }

    /// The lists' cover of an entry wins over the one its page picks:
    /// a visit does not write over it, so the next pass finds nothing to
    /// change, and the kept cover does not go back and forth.
    #[gpui::test]
    fn a_page_cover_never_replaces_the_lists_cover(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let host = tracker::fake::IMAGE_HOST;
        let url = |path: &str| tracker::ImageUrl::parse(&format!("https://{host}/{path}"), &[host]);
        let mut lantern = tracker::fake::entry(
            tracker::MediaKind::Manga,
            10,
            "Lantern Atlas",
            tracker::ListStatus::Current,
            1,
        );
        lantern.cover = url("list/10.jpg");
        f.fake.put_entry(lantern);
        let mut engine = fixtures::engine(&f, true);
        engine.cycle(std::time::SystemTime::now());
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        cx.run_until_parked();
        let key = WorkKey {
            kind: tracker::MediaKind::Manga,
            id: tracker::RemoteId(10),
        };
        services.update(cx, |s, cx| s.note_cover(key, url("page/10.jpg"), cx));
        cx.run_until_parked();
        let tracker_key = services.read_with(cx, |s, _| s.tracker_key().cloned().unwrap());
        let kept = || {
            f.store
                .link_covers(&tracker_key)
                .unwrap()
                .into_iter()
                .map(|(_, u)| u)
                .collect::<Vec<_>>()
        };
        assert_eq!(kept(), [format!("https://{host}/list/10.jpg")]);
        assert!(
            !engine.cycle(std::time::SystemTime::now()).links_changed,
            "nothing for the pass to write back"
        );
        assert_eq!(kept(), [format!("https://{host}/list/10.jpg")]);
    }

    #[gpui::test]
    fn the_title_language_follows_the_session_not_the_list_read(cx: &mut TestAppContext) {
        use tracker::TitleLanguage::{Native, Romaji};
        let f = fixtures::fixture();
        let viewer = |id: UserId, language| tracker::Viewer {
            id,
            name: "example-reader".into(),
            display_adult: None,
            title_language: language,
            avatar: None,
        };
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pass();
        cx.run_until_parked();
        let shown = |cx: &mut TestAppContext| {
            services.read_with(cx, |s, _| (s.title_language(), s.account_title_language()))
        };
        assert_eq!(shown(cx), (TitleLanguage::English, None), "signed out");
        let sign_in = |v: tracker::Viewer, worker: &mut worker::Inline, cx: &mut TestAppContext| {
            f.fake.switch_account(v.clone());
            let reply = services
                .read_with(cx, |s, _| s.sign_in(fixtures::token(), v))
                .unwrap();
            worker.pump();
            cx.run_until_parked();
            assert!(matches!(reply.try_recv(), Ok(Ok(_))));
        };

        // The session opens but its lists cannot be read: the language
        // holds all the same.
        f.fake
            .fail_lists(Some(tracker::Error::Transport("offline".into())));
        sign_in(viewer(fixtures::OWNER, Some(Native)), &mut worker, cx);
        worker.pass();
        cx.run_until_parked();
        assert_eq!(services.read_with(cx, |s, _| s.remote().owner), None);
        assert!(matches!(
            services.read_with(cx, |s, _| s.status().session.clone()),
            SessionState::SignedIn { .. }
        ));
        assert_eq!(shown(cx), (Native, Some(Native)));
        f.fake.fail_lists(None);
        let catalog = services.read_with(cx, |s, _| s.catalog().unwrap().title_language());
        assert_eq!(catalog, Native, "the catalogue reads the same session");

        // Another account that does not say: the default, not the last one's.
        sign_in(viewer(UserId(8), None), &mut worker, cx);
        assert_eq!(shown(cx), (TitleLanguage::English, None));
        sign_in(viewer(UserId(9), Some(Romaji)), &mut worker, cx);
        worker.pass();
        cx.run_until_parked();
        assert_eq!(shown(cx), (Romaji, Some(Romaji)));

        let reply = services.read_with(cx, |s, _| s.sign_out()).unwrap();
        worker.pump();
        cx.run_until_parked();
        assert!(reply.try_recv().is_ok());
        assert_eq!(shown(cx), (TitleLanguage::English, None), "signed out");
    }

    #[gpui::test]
    fn progress_is_kept_without_a_tracker(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        let work = f.store.works(None).unwrap()[0].id;
        let chapter = f.store.chapters(work).unwrap()[0].id;
        let progress = ChapterProgress {
            page: 3,
            completed: false,
            updated_at: Timestamp::from_millis(5),
        };
        services.read_with(cx, |s, cx| s.record_progress(chapter, progress, cx));
        cx.run_until_parked();
        assert_eq!(f.store.progress(chapter).unwrap(), Some(progress));
        let local = services.read_with(cx, |s, _| s.local().works.clone());
        let read = local.iter().find(|w| w.work.id == work).unwrap();
        assert!(
            read.progress.updated_at.is_some(),
            "the library is refreshed"
        );
    }

    #[gpui::test]
    fn writes_not_run_yet_are_written_as_the_app_quits(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        let work = f.store.works(None).unwrap()[0].id;
        let chapter = f.store.chapters(work).unwrap()[0].id;
        let progress = ChapterProgress {
            page: 3,
            completed: false,
            updated_at: Timestamp::from_millis(5),
        };
        // Handed off, and the background write has not run.
        services.read_with(cx, |s, cx| s.record_progress(chapter, progress, cx));
        assert_eq!(f.store.progress(chapter).unwrap(), None);
        services.read_with(cx, |s, _| s.finish_writes());
        assert_eq!(f.store.progress(chapter).unwrap(), Some(progress));
        cx.run_until_parked();
        assert_eq!(f.store.progress(chapter).unwrap(), Some(progress));
    }

    #[test]
    fn only_one_connection_check_runs_at_a_time() {
        use crate::services::{catalog::Job, fake_catalog};
        let fake = fake_catalog::shared();
        // A runner that holds each job until the test runs it, as a slow
        // read would.
        let held: Arc<Mutex<Vec<Job>>> = Arc::default();
        let queue = Arc::clone(&held);
        let runner: Runner = Arc::new(move |job| queue.lock().unwrap().push(job));
        let slow = Catalog::new(
            fake.clone(),
            SharedSession::default(),
            runner,
            Arc::new(|| {}),
        );
        let mut services = Services::detached();
        services.set_catalog(Arc::new(slow));
        let run_held = || {
            let jobs = std::mem::take(&mut *held.lock().unwrap());
            for job in jobs {
                job();
            }
        };

        // Pressed three times while the first check is still out: one read.
        services.probe_network();
        services.probe_network();
        services.probe_network();
        assert_eq!(held.lock().unwrap().len(), 1, "one check is queued");
        run_held();
        assert_eq!(fake.count("genres"), 1, "the tracker was asked once");

        // Once it ended, the next press checks again.
        services.probe_network();
        assert_eq!(held.lock().unwrap().len(), 1, "a new check is queued");
        run_held();
        assert_eq!(fake.count("genres"), 2);

        // A check dropped without running, as when its thread cannot
        // start, or one that panics, still lets the next one run.
        services.probe_network();
        drop(held.lock().unwrap().pop());
        services.probe_network();
        assert_eq!(held.lock().unwrap().len(), 1, "checked again");
    }
}

#[cfg(test)]
mod playback_tests {
    use std::sync::Arc;

    use gpui::{AppContext as _, TestAppContext};

    use super::*;

    /// Without a database there is nothing to play: playback never
    /// starts, and asking to play says the player is not there.
    #[gpui::test]
    fn without_a_library_nothing_plays(cx: &mut TestAppContext) {
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            s.start_playback(PlayerSetup {
                mpv: None,
                runtime_dir: PathBuf::from("/nonexistent"),
                screenshot_dir: PathBuf::from("/nonexistent"),
                hwdec: true,
                own_config: false,
            });
            assert!(matches!(s.player_state(), PlayerState::NotStarted));
            s.play_chapter(ChapterId::from_raw(1), "Example Anime - 1".into(), cx);
            assert!(matches!(
                s.play_failed(),
                Some(playback::PlaybackError::Player)
            ));
            assert_eq!(s.mpv_needed(), 1, "the root opens the mpv dialog");
            s.play_chapter(ChapterId::from_raw(1), "Example Anime - 1".into(), cx);
            assert_eq!(s.mpv_needed(), 2);
        });
    }

    /// Settings → Player reach playback: given before it is ready, they
    /// are handed over as it gets ready; given after, at once.
    #[gpui::test]
    fn play_settings_reach_playback(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        let playback = Arc::new(playback::Playback::new(
            Arc::new(player::FakePlayer::new()),
            store.clone(),
            Arc::new(playback::StoreSink(store)),
            Arc::new(|| domain::time::Timestamp::from_millis(1_800_000_000_000)),
        ));
        let services = cx.new(|_| Services::detached());
        let off = playback::PlaySettings {
            auto_next: false,
            ..playback::PlaySettings::default()
        };
        services.update(cx, |s, cx| {
            s.set_play_settings(off.clone());
            s.apply(
                Event::Player(PlayerState::Ready {
                    version: player::process::MIN_VERSION,
                    playback: Arc::clone(&playback),
                }),
                cx,
            );
        });
        assert!(!playback.current().auto_next, "handed over when ready");
        services.update(cx, |s, _| {
            s.set_play_settings(playback::PlaySettings::default());
        });
        assert!(playback.current().auto_next, "at once");
    }

    /// The player's reports are kept for the screens: a missing mpv,
    /// what plays, and why an episode did not.
    #[gpui::test]
    fn the_players_reports_are_kept(cx: &mut TestAppContext) {
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            s.apply(
                Event::Player(PlayerState::Missing(player::process::FindError::NotFound)),
                cx,
            );
            assert!(matches!(
                s.player_state(),
                PlayerState::Missing(player::process::FindError::NotFound)
            ));
            s.apply(
                Event::NowPlaying(Arc::new(playback::NowPlaying {
                    episode: Some(playback::Episode::Chapter(ChapterId::from_raw(3))),
                    next: None,
                    next_number: None,
                    resumed: false,
                    cached: false,
                    auto_next: true,
                    keeps: crate::settings::PlayKeeps::Cache,
                    snapshot: player::Snapshot::default(),
                    loading: None,
                    stream: None,
                    release: None,
                })),
                cx,
            );
            assert_eq!(
                s.now_playing().and_then(|n| n.episode),
                Some(playback::Episode::Chapter(ChapterId::from_raw(3)))
            );
            s.apply(
                Event::PlayFailed(Arc::new(playback::PlaybackError::NotPlayable)),
                cx,
            );
            assert!(matches!(
                s.play_failed(),
                Some(playback::PlaybackError::NotPlayable)
            ));
            assert!(s.keep_failed().is_none());
            s.apply(
                Event::KeepFailed(Arc::new(downloads::DownloadError::NotFound)),
                cx,
            );
            assert!(matches!(
                s.keep_failed().map(|e| &**e),
                Some(downloads::DownloadError::NotFound)
            ));
        });
    }

    /// A Keep that failed is about the episode it was for: once another
    /// episode plays, it no longer shows over that one.
    #[gpui::test]
    fn a_keep_failure_goes_with_its_episode(cx: &mut TestAppContext) {
        let playing = |chapter| {
            Event::NowPlaying(Arc::new(playback::NowPlaying {
                episode: Some(playback::Episode::Chapter(ChapterId::from_raw(chapter))),
                ..playback::NowPlaying::default()
            }))
        };
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            s.apply(playing(3), cx);
            s.apply(
                Event::KeepFailed(Arc::new(downloads::DownloadError::NotFound)),
                cx,
            );
            // More news of the same episode keeps it.
            s.apply(playing(3), cx);
            assert!(s.keep_failed().is_some(), "the same episode");
            s.apply(playing(4), cx);
            assert!(s.keep_failed().is_none(), "another episode plays");
        });
    }

    /// A stream another play replaced is not reported as failed; every
    /// other failure is, a cancel too (screens waiting on it stop).
    #[test]
    fn only_a_replaced_stream_goes_unreported() {
        assert!(!reported(&playback::PlaybackError::Replaced));
        assert!(reported(&playback::PlaybackError::NotPlayable));
        assert!(reported(&playback::PlaybackError::Stream(
            downloads::DownloadError::Engine(torrent::EngineError::Cancelled)
        )));
    }

    /// A failure to play says what was asked for: the title, and the
    /// download of a stream; the next play asks anew.
    #[gpui::test]
    fn a_failure_says_what_was_asked(cx: &mut TestAppContext) {
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            let download = domain::ids::DownloadId::from_raw(7);
            s.play_stream(
                download,
                0,
                Vec::new(),
                "Example Anime – 4".into(),
                None,
                cx,
            );
            let (_, asked) = s.play_failure().expect("no player");
            assert_eq!(
                asked,
                Some(&PlayAsked {
                    title: Some("Example Anime – 4".into()),
                    stream: Some(download),
                })
            );
            let first = Arc::clone(s.play_failure().unwrap().0);
            s.play_chapter(ChapterId::from_raw(1), "Example Anime – 1".into(), cx);
            let (again, asked) = s.play_failure().unwrap();
            assert!(!Arc::ptr_eq(&first, again), "a failure of its own");
            assert_eq!(asked.and_then(|a| a.stream), None);
            assert_eq!(
                asked.and_then(|a| a.title.as_deref()),
                Some("Example Anime – 1")
            );
            s.play_next(cx);
            let (_, asked) = s.play_failure().unwrap();
            assert_eq!(
                asked,
                Some(&PlayAsked {
                    title: None,
                    stream: None,
                })
            );
        });
    }

    /// Ready, playback is kept and a playback started later has the
    /// download service's streams.
    #[gpui::test]
    fn a_ready_player_is_kept(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        let playback = Arc::new(playback::Playback::new(
            Arc::new(player::FakePlayer::new()),
            store.clone(),
            Arc::new(playback::StoreSink(store)),
            Arc::new(|| domain::time::Timestamp::from_millis(1_800_000_000_000)),
        ));
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            s.apply(
                Event::Player(PlayerState::Ready {
                    version: player::process::MIN_VERSION,
                    playback: Arc::clone(&playback),
                }),
                cx,
            );
            assert!(matches!(s.player_state(), PlayerState::Ready { .. }));
            assert!(s.playback.is_some());
            assert!(s.player_quit.is_some());
        });
    }
}
