// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The download service: the torrent engine's events written into the
//! library database, and the database read back into the engine on the
//! next start (M2 plan, flows F3–F7; ADR 0020).
//!
//! The database is what the user asked for; the engine is what is
//! happening. So:
//!
//! - **The engine starts only while it has work** ([`needs_engine`]):
//!   something downloading, verifying, being placed or seeding. A paused,
//!   failed or finished download needs no engine, and with none of the
//!   others the engine is shut down. librqbit holds a UDP socket on every
//!   interface for as long as it runs (`crates/torrent/src/session.rs`),
//!   so it runs only then. With no downloads at all, app start never
//!   starts it. Removing a download starts it for as long as the removal
//!   takes, since the engine owns the files it deletes.
//! - **Each start reconciles** ([`DownloadService::reconcile`]): a
//!   download the engine reports with its folder gone, or with saved
//!   state it cannot read, fails with our own reason ([`FailureReason`]);
//!   one the engine no longer knows fails as [`FailureReason::Lost`];
//!   a complete one with a selected file gone or cut short fails as
//!   [`FailureReason::FilesMissing`], checked before the engine starts,
//!   and so does one the engine starts downloading again.
//!   None of them is downloaded again: the user removes it, or adds it
//!   again (flow F7). The exception is a download whose start was cut
//!   short before the engine got it (still `queued` or `metadata`): the
//!   user asked for it and nothing was downloaded yet, so it is added
//!   now, as the user asked. A torrent in the engine that no download
//!   names is a stray: it is paused and kept, files and all, and the
//!   Downloads screen says so ([`DownloadService::strays`]). It is never
//!   deleted on its own: the database losing a download, or reading it
//!   wrong, must not cost the user its files. A removed download whose
//!   removal is not finished still names its torrent, and finishes.
//! - **A missing engine root is a disk that is away**, not downloads to
//!   start over: the engine, which would create it again, empty, with
//!   the downloads folder above it, is not started, and the downloads
//!   that need it wait as [`FailureReason::FolderUnavailable`]
//!   ([`DownloadRow::held`]) without failing. They go on once it is back,
//!   on the next start or the next action. Only the first download
//!   creates the two folders.
//! - **The user's choices win**: a paused or failed download the engine
//!   resumed on its own is paused again, and the engine's numbers never
//!   take a download out of `paused`.
//! - **Writes are bounded**: the byte counts of one download are written
//!   at most once per [`WRITE_INTERVAL`], the last value kept until then
//!   and written once the interval has passed, or when the engine stops.
//!   A change of state is written at once. The UI hears of it through
//!   [`Notify`] (the services' [`super::worker::Event::Downloads`]) at
//!   the same rate, and at once on a change of state.
//! - **Completion is a hook**: when every selected file is received and
//!   checked, the download moves to `placing` and
//!   [`Hooks::files_complete`] runs: placement into the library
//!   (`super::placement`). It runs again on each start for a
//!   download still in `placing`, so placement must pick up where it
//!   left off. The engine may finish seeding meanwhile
//!   ([`TorrentState::Finished`]); the download then stays in `placing`,
//!   and placement, once over ([`DownloadService::placed`]), moves it to
//!   `done` and removes the engine's copy rather than to `seeding`.
//!   Placement that cannot finish now, as for want of space, leaves it in
//!   `placing` with the reason shown ([`DownloadService::hold`]) until
//!   the next start or [`DownloadService::retry_placement`].
//! - **Seeding ends in the engine** (ADR 0019): a seeding download the
//!   engine reports finished moves to `done`, and its torrent is removed
//!   from the engine with the engine's copy of the files (ADR 0020); a
//!   removal that fails is tried again every [`REMOVAL_RETRY`] while the
//!   engine runs, and on the next start.
//! - **Bytes sent are the engine's count**: it keeps one total per
//!   torrent over every run, so the service writes it as it is.
//! - **Removal** deletes the engine's folder always (ADR 0020), and the
//!   library copy only when the user asks, which is placement's job
//!   ([`LibraryCopy`]), done before the engine's copy goes: a removed
//!   download whose library copy must go stays in the database until
//!   that is done. A crash halfway through finishes the same way on
//!   the next start.
//!
//! - **One download per torrent**: a start of an anime torrent that is
//!   a download already joins it, adding the files it skips, and a
//!   Download on a cached one keeps it (`join.rs`). Nothing held is
//!   fetched again, and nothing the user has is dropped.
//!
//! - **A new downloads folder takes new downloads only**
//!   ([`DownloadService::set_engine_root`]): the engine root moves only
//!   while the engine is stopped and every download is done, so no
//!   download is ever looked for in a folder it was not started in.
//!   Placement moves with it ([`Hooks::root_moved`]): new downloads are
//!   placed in the new folder, and placed ones stay read against the
//!   folder they were placed into.
//!
//! Every method blocks on the database or the engine: call them off the
//! UI thread. The engine's numbers arrive on a thread of the service's
//! own.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use domain::download::{
    AnimeFile, Download, DownloadPurpose, DownloadSource, DownloadState, DownloadTarget,
    FileStatus, InfoHash, NewDownload, NewFile, VolumeRange,
};
use domain::ids::{DownloadId, WorkId};
use domain::library::{MediaKind, Number};
use domain::time::Timestamp;
use domain::tracker::TrackerKey;
use fluent_bundle::FluentArgs;
use sources::Feed;
use sources::link::ReleaseLink;
use sources::search::{Release, SearchError, TorrentFile};
use storage::Store;
use torrent::metainfo::Metainfo;
use torrent::{
    AddRequest, Cancel, Engine, EngineError, FREE_SPACE_MARGIN, Failure, InspectOptions,
    NetworkSettings, RemoveData, RootKind, Roots, SeedLimits, Session, SessionConfig, Source,
    Stats, TorrentState,
};
use tracker::sync::WorkKey;

use super::{activity, convert};
use crate::i18n::I18n;

mod cache;
mod episodes;
mod join;
mod stream;
#[cfg(test)]
pub(crate) mod tests;

pub use cache::{DEFAULT_CACHE_CAP, Evicted};
pub use episodes::{EpisodeFile, Episodes, LibraryEpisode};

/// The shortest time between two writes of one download's byte counts,
/// and between two updates of the UI that are not a change of state (M2
/// plan: stats pushed at 1 Hz at most).
pub const WRITE_INTERVAL: Duration = Duration::from_secs(1);

/// Starts an engine. The real one is [`SessionLauncher`]; tests give an
/// in-memory one.
pub trait Launch: Send + Sync {
    /// Starts an engine on the engine roots `roots` with `network`,
    /// resuming what it saved there.
    ///
    /// # Errors
    ///
    /// What starting the engine failed with.
    fn launch(
        &self,
        roots: &Roots,
        network: &NetworkSettings,
    ) -> Result<Arc<dyn Engine>, EngineError>;
}

/// Starts librqbit ([`Session`]).
pub struct SessionLauncher;

impl Launch for SessionLauncher {
    fn launch(
        &self,
        roots: &Roots,
        network: &NetworkSettings,
    ) -> Result<Arc<dyn Engine>, EngineError> {
        let mut config = SessionConfig::with_roots(roots.clone());
        config.network = network.clone();
        Ok(Arc::new(Session::start(config)?))
    }
}

/// What Settings → Network and downloads changes in the download
/// engine (M2 plan, PR 17). [`DownloadService`] is the real one; the
/// settings screen's tests give one on the in-memory engine. Every
/// method may block: call them off the UI thread.
pub trait NetworkControl: Send + Sync {
    /// The network settings in force, rate caps as raised.
    fn network(&self) -> NetworkSettings;

    /// Applies new network settings.
    ///
    /// # Errors
    ///
    /// As [`DownloadService::set_network`].
    fn set_network(&self, settings: NetworkSettings) -> Result<(), DownloadError>;

    /// The engine root in use.
    fn engine_root(&self) -> PathBuf;

    /// Moves the engine root for the downloads started from now on.
    ///
    /// # Errors
    ///
    /// As [`DownloadService::set_engine_root`].
    fn set_engine_root(&self, root: PathBuf) -> Result<(), DownloadError>;

    /// The anime engine root in use, if anime has a folder.
    fn anime_engine_root(&self) -> Option<PathBuf>;

    /// Moves the anime engine root for the downloads started from now
    /// on.
    ///
    /// # Errors
    ///
    /// As [`DownloadService::set_anime_engine_root`].
    fn set_anime_engine_root(&self, root: PathBuf) -> Result<(), DownloadError>;

    /// The stream cache's root, if there is one: no library folder may
    /// hold it or sit in it, or the engine refuses to start.
    fn cache_root(&self) -> Option<PathBuf>;
}

impl NetworkControl for DownloadService {
    fn network(&self) -> NetworkSettings {
        Self::network(self)
    }

    fn set_network(&self, settings: NetworkSettings) -> Result<(), DownloadError> {
        Self::set_network(self, settings)
    }

    fn engine_root(&self) -> PathBuf {
        Self::engine_root(self)
    }

    fn set_engine_root(&self, root: PathBuf) -> Result<(), DownloadError> {
        Self::set_engine_root(self, root)
    }

    fn anime_engine_root(&self) -> Option<PathBuf> {
        Self::anime_engine_root(self)
    }

    fn set_anime_engine_root(&self, root: PathBuf) -> Result<(), DownloadError> {
        Self::set_anime_engine_root(self, root)
    }

    fn cache_root(&self) -> Option<PathBuf> {
        self.cache_root.clone()
    }
}

/// What the Downloads screen reads and asks of the downloads (flow F4).
/// [`DownloadService`] is the real one; the screen's tests wrap it to
/// count calls, or give rows of their own. Every method may block: call
/// them off the UI thread.
pub trait DownloadControl: Send + Sync {
    /// As [`DownloadService::rows`].
    fn rows(&self) -> Vec<DownloadRow>;

    /// As [`DownloadService::engine_error`]: whether the engine last
    /// failed to start.
    fn engine_failed(&self) -> bool;

    /// As [`DownloadService::strays`]: how many torrents in the engine no
    /// download names.
    fn strays(&self) -> usize;

    /// As [`DownloadService::pause`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::pause`].
    fn pause(&self, id: DownloadId) -> Result<(), DownloadError>;

    /// As [`DownloadService::resume`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::resume`].
    fn resume(&self, id: DownloadId) -> Result<(), DownloadError>;

    /// As [`DownloadService::stop_seeding`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::stop_seeding`].
    fn stop_seeding(&self, id: DownloadId) -> Result<(), DownloadError>;

    /// As [`DownloadService::retry_placement`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::retry_placement`].
    fn retry_placement(&self, id: DownloadId) -> Result<(), DownloadError>;

    /// As [`DownloadService::remove`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::remove`].
    fn remove(&self, id: DownloadId, delete_library_copy: bool) -> Result<(), DownloadError>;

    /// As [`DownloadService::keep_link`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::keep_link`].
    fn keep_link(&self, id: DownloadId) -> Result<(), DownloadError>;

    /// As [`DownloadService::settle_link`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::settle_link`].
    fn settle_link(&self, id: DownloadId, choice: LinkChoice) -> Result<(), DownloadError>;

    /// As [`DownloadService::library_folder`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::library_folder`].
    fn library_folder(&self, id: DownloadId) -> Result<Option<PathBuf>, DownloadError>;

    /// As [`DownloadService::episodes`].
    ///
    /// # Errors
    ///
    /// As [`DownloadService::episodes`].
    fn episodes(&self, id: DownloadId) -> Result<Episodes, DownloadError>;

    /// As [`DownloadService::promote`]: Keep.
    ///
    /// # Errors
    ///
    /// As [`DownloadService::promote`].
    fn promote(&self, id: DownloadId) -> Result<(), DownloadError>;
}

impl DownloadControl for DownloadService {
    fn rows(&self) -> Vec<DownloadRow> {
        Self::rows(self)
    }

    fn engine_failed(&self) -> bool {
        self.engine_error().is_some()
    }

    fn strays(&self) -> usize {
        Self::strays(self).len()
    }

    fn pause(&self, id: DownloadId) -> Result<(), DownloadError> {
        Self::pause(self, id)
    }

    fn resume(&self, id: DownloadId) -> Result<(), DownloadError> {
        Self::resume(self, id)
    }

    fn stop_seeding(&self, id: DownloadId) -> Result<(), DownloadError> {
        Self::stop_seeding(self, id)
    }

    fn retry_placement(&self, id: DownloadId) -> Result<(), DownloadError> {
        Self::retry_placement(self, id)
    }

    fn remove(&self, id: DownloadId, delete_library_copy: bool) -> Result<(), DownloadError> {
        Self::remove(self, id, delete_library_copy)
    }

    fn keep_link(&self, id: DownloadId) -> Result<(), DownloadError> {
        Self::keep_link(self, id)
    }

    fn settle_link(&self, id: DownloadId, choice: LinkChoice) -> Result<(), DownloadError> {
        Self::settle_link(self, id, choice)
    }

    fn library_folder(&self, id: DownloadId) -> Result<Option<PathBuf>, DownloadError> {
        Self::library_folder(self, id)
    }

    fn episodes(&self, id: DownloadId) -> Result<Episodes, DownloadError> {
        Self::episodes(self, id)
    }

    fn promote(&self, id: DownloadId) -> Result<(), DownloadError> {
        Self::promote(self, id)
    }
}

/// What the rest of the app does when a download reaches a step.
pub trait Hooks: Send + Sync {
    /// Every selected file of `download` was received and checked, and it
    /// is in [`DownloadState::Placing`]: its files can be placed into the
    /// library (PR 12). Called on the service's own threads, once per
    /// completion and once per start while it stays there; it must
    /// return quickly and do its work elsewhere.
    fn files_complete(&self, download: DownloadId);

    /// The engine root moved to `engine_root`
    /// ([`DownloadService::set_engine_root`]), so the downloads folder
    /// is now the one it sits in (ADR 0020: `<downloads>/.engine`).
    /// Called with the service's lock held, before any download can start
    /// in the new root; it must return quickly.
    fn root_moved(&self, _engine_root: &Path) {}

    /// The anime engine root moved to `engine_root`
    /// ([`DownloadService::set_anime_engine_root`]), so the anime folder
    /// is now the one it sits in. Called as [`Hooks::root_moved`] is.
    fn anime_root_moved(&self, _engine_root: &Path) {}
}

/// Hooks that do nothing, as when there is no placement.
pub struct NoHooks;

impl Hooks for NoHooks {
    fn files_complete(&self, _: DownloadId) {}
}

/// Deletes what placement put in the library, for a removed download
/// whose user asked for its files to go too (`super::placement`).
pub trait LibraryCopy: Send + Sync {
    /// Deletes the library copy of the removed `download`, only what is
    /// still as it was placed. Returns whether nothing is left to do, so
    /// its records can go; otherwise it is tried again on the next start.
    /// Called with the service's lock held.
    fn delete(&self, download: &Download) -> bool;
}

/// No library copy can be deleted: a download with one keeps its records.
pub struct NoLibrary;

impl LibraryCopy for NoLibrary {
    fn delete(&self, _: &Download) -> bool {
        false
    }
}

/// How often a done download's engine copy that could not be removed is
/// tried again while the engine runs (and on every start).
pub const REMOVAL_RETRY: Duration = Duration::from_secs(30);

/// The clock the service measures write intervals with.
pub trait Clock: Send + Sync {
    /// Now, for intervals.
    fn now(&self) -> Instant;
    /// Now, for the database.
    fn wall(&self) -> Timestamp;
}

/// The system's clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall(&self) -> Timestamp {
        Timestamp::from_system_time(SystemTime::now())
    }
}

/// Where the downloads the activity indicator shows go.
pub type Notify = Arc<dyn Fn(Vec<activity::Download>) + Send + Sync>;

/// Runs after the service changed a work's tracker link
/// ([`DownloadService::settle_link`]), so the library is read again.
pub type LinksChanged = Arc<dyn Fn() + Send + Sync>;

/// What settling a download's link conflict does with its work's link
/// ([`DownloadService::settle_link`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkChoice {
    /// The work stays linked to the entry it was linked to.
    Keep,
    /// The work is linked to the entry the download was picked for.
    Picked,
    /// The work is linked to no entry of that tracker.
    Unlink,
}

/// What [`DownloadService::new`] needs.
pub struct Setup {
    /// The library database.
    pub store: Store,
    /// The engine root, `<downloads folder>/.engine` (ADR 0020): one
    /// folder per info hash inside.
    pub engine_root: PathBuf,
    /// The anime engine root, `<anime downloads folder>/.engine`
    /// (ADR 0020), if anime downloads have a folder.
    pub anime_engine_root: Option<PathBuf>,
    /// The stream cache's root, private to the engine and never inside a
    /// library folder (ADR 0026), if there is one.
    pub cache_root: Option<PathBuf>,
    /// The most the stream cache holds, bytes.
    pub cache_cap: u64,
    /// Starts the engine.
    pub launcher: Arc<dyn Launch>,
    /// The engine's network settings.
    pub network: NetworkSettings,
    /// The tracker a download's work key belongs to.
    pub tracker: Option<TrackerKey>,
    /// Where the indicator's list goes.
    pub notify: Notify,
    /// What runs when a download reaches a step.
    pub hooks: Arc<dyn Hooks>,
    /// Deletes library copies on removal.
    pub library: Arc<dyn LibraryCopy>,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// See [`WRITE_INTERVAL`].
    pub write_interval: Duration,
    /// See [`LinksChanged`].
    pub links_changed: LinksChanged,
}

impl Setup {
    /// The real engine on `engine_root`, default network settings, no
    /// hooks, the system clock.
    #[must_use]
    pub fn new(store: Store, engine_root: PathBuf, notify: Notify) -> Self {
        Self {
            store,
            launcher: Arc::new(SessionLauncher),
            engine_root,
            anime_engine_root: None,
            cache_root: None,
            cache_cap: DEFAULT_CACHE_CAP,
            network: NetworkSettings::default(),
            tracker: None,
            notify,
            hooks: Arc::new(NoHooks),
            library: Arc::new(NoLibrary),
            clock: Arc::new(SystemClock),
            write_interval: WRITE_INTERVAL,
            links_changed: Arc::new(|| {}),
        }
    }
}

/// A download to start, after [`Engine::inspect`] read its metadata and
/// the user picked its files (flow F3).
#[derive(Debug, Clone)]
pub struct StartRequest {
    /// Where the torrent came from: the magnet link is kept, a .torrent
    /// file is kept as the metadata.
    pub source: Source,
    /// The metadata, as `inspect` returned it for `source`.
    pub metainfo: Metainfo,
    /// Indices into [`Metainfo::files`] to download.
    pub selected: Vec<usize>,
    /// The tracker work it is for, if any. Its kind is the download's;
    /// without one, a download is manga (M2).
    pub work: Option<WorkKey>,
    /// The local work it is for, if there is one already.
    pub local_work: Option<WorkId>,
    /// The tracker work's title in the user's title language
    /// ([`super::Services::work_title`]): placement names the work's
    /// folder after it (ADR 0020).
    pub work_title: Option<String>,
    /// The id of the feed whose item this was, kept with the download
    /// ([`Pick::feed`]).
    pub feed: Option<String>,
    /// The feed item's title.
    pub release_title: String,
    /// Why it is fetched: a download for the library, or an episode
    /// played that is not on disk, into the stream cache (ADR 0026).
    pub purpose: DownloadPurpose,
    /// What the anime file selection found for each file, by index:
    /// role, the video a companion goes with, season and episodes.
    /// Placement names the files from it (ADR 0020); empty for manga.
    pub anime: BTreeMap<usize, AnimeFile>,
    /// The tracker entry each video is an episode of, by index, as the
    /// file selection matched it on the season chain
    /// ([`super::selection::anime::AnimeChoice::entries`]): that entry's page
    /// shows it from the stream cache. A video not in it is `work`'s.
    /// Empty for manga.
    pub entries: BTreeMap<usize, tracker::RemoteId>,
}

/// The torrent link of a release the user picked, with the id of the
/// feed that returned it: a .torrent link is fetched through that feed
/// only, under its rules ([`fetch_source`]), never through another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    /// The feed's id ([`sources::feed::FeedItem::source_feed`]).
    pub feed: String,
    /// The link.
    pub link: ReleaseLink,
}

impl Pick {
    /// The pick for `release`.
    #[must_use]
    pub fn of(release: &Release) -> Self {
        Self {
            feed: release.item.source_feed.clone(),
            link: release.link.clone(),
        }
    }
}

/// The engine source for a pick: its magnet link, or its .torrent file
/// fetched through the feed that returned it. Blocks on the network.
///
/// # Errors
///
/// [`DownloadError::FeedGone`] when that feed is no longer there or is
/// turned off; [`DownloadError::Feed`] when the fetch fails;
/// [`DownloadError::Engine`] when the file is not a torrent we accept.
pub fn fetch_source(pick: &Pick, feeds: &[Arc<dyn Feed>]) -> Result<Source, DownloadError> {
    match &pick.link {
        ReleaseLink::Magnet(magnet) => Ok(Source::Magnet(magnet.clone())),
        ReleaseLink::Torrent(url) => {
            let feed = feeds
                .iter()
                .find(|f| f.id() == pick.feed && f.enabled())
                .ok_or(DownloadError::FeedGone)?;
            match feed.torrent(url).map_err(DownloadError::Feed)? {
                TorrentFile::Bytes(bytes) => {
                    Source::from_torrent(&bytes).map_err(DownloadError::Engine)
                }
                TorrentFile::Magnet(magnet) => Ok(Source::Magnet(magnet)),
            }
        }
    }
}

/// Why a download failed, as stored with it. Ours are stored as a code,
/// so the UI words them in the user's language; the engine's own words
/// are kept as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureReason {
    /// Its engine folder is gone, as when it was deleted by hand. It is
    /// not downloaded again.
    FolderMissing,
    /// The engine could not read its saved state back.
    BadState,
    /// A complete download's files are gone or changed, in part, as when
    /// some were deleted by hand. It is not downloaded again.
    FilesMissing,
    /// The engine no longer knows it.
    Lost,
    /// The disk had no room for it.
    NoSpace,
    /// Not a failure: the downloads folder is not there, as when its disk
    /// is not mounted, so the engine does not start. Shown on the
    /// downloads that wait ([`DownloadRow::held`]), never stored; they go
    /// on once the folder is back.
    FolderUnavailable,
    /// Not a failure: complete, but the disk has no room to place its
    /// files in the library. Shown on the download that waits, never
    /// stored; placement runs again on the next start or a retry.
    NoSpaceToPlace,
    /// Not a failure: complete, but its files could not be placed in the
    /// library yet (the log says why). Shown, never stored; placement
    /// runs again on the next start or a retry.
    NotPlaced,
    /// Not a failure: complete, but some of its files are RAR, 7z or tar
    /// archives and there is no `bsdtar` to repack them (ADR 0028); the
    /// rest is placed. Shown, never stored; placement runs again on the
    /// next start or a retry.
    NeedsRepacker,
    /// The engine stopped it, in its own words (one line, cleaned; they
    /// may quote a file name, so they are for the UI only).
    Engine(String),
}

/// Prefix of the stored codes of our own reasons.
const REASON_PREFIX: &str = "reason:";

impl FailureReason {
    fn from_failure(failure: &Failure) -> Self {
        match failure {
            Failure::FolderMissing => Self::FolderMissing,
            Failure::BadState => Self::BadState,
            Failure::Engine(text) => Self::Engine(text.clone()),
        }
    }

    fn from_error(error: &EngineError) -> Self {
        match error {
            EngineError::NoSpace { .. } => Self::NoSpace,
            EngineError::NotFound => Self::Lost,
            other => Self::Engine(other.to_string()),
        }
    }

    fn code(&self) -> Option<&'static str> {
        match self {
            Self::FolderMissing => Some("folder-missing"),
            Self::BadState => Some("bad-state"),
            Self::FilesMissing => Some("files-missing"),
            Self::Lost => Some("lost"),
            Self::NoSpace => Some("no-space"),
            Self::FolderUnavailable => Some("folder-unavailable"),
            Self::NoSpaceToPlace => Some("no-space-to-place"),
            Self::NotPlaced => Some("not-placed"),
            Self::NeedsRepacker => Some("needs-repacker"),
            Self::Engine(_) => None,
        }
    }

    /// The text stored in the download's `error`.
    #[must_use]
    pub fn to_stored(&self) -> String {
        match (self.code(), self) {
            (Some(code), _) => format!("{REASON_PREFIX}{code}"),
            (None, Self::Engine(text)) if !text.trim().is_empty() => text.clone(),
            (None, _) => "the engine stopped the download".to_owned(),
        }
    }

    /// The reason a stored `error` stands for.
    #[must_use]
    pub fn from_stored(stored: &str) -> Self {
        let known = [
            Self::FolderMissing,
            Self::BadState,
            Self::FilesMissing,
            Self::Lost,
            Self::NoSpace,
            Self::FolderUnavailable,
            Self::NoSpaceToPlace,
            Self::NotPlaced,
            Self::NeedsRepacker,
        ];
        stored
            .strip_prefix(REASON_PREFIX)
            .and_then(|code| known.into_iter().find(|r| r.code() == Some(code)))
            .unwrap_or_else(|| Self::Engine(stored.to_owned()))
    }

    /// The reason in the user's language: our own words only. The
    /// engine's words of [`FailureReason::Engine`] are kept with the
    /// download but never shown, since they are not ours to translate
    /// and may quote a file name.
    #[must_use]
    pub fn message(&self, i18n: &I18n) -> String {
        match self {
            Self::FolderMissing => i18n.message("download-failed-folder-missing", None),
            Self::BadState => i18n.message("download-failed-bad-state", None),
            Self::FilesMissing => i18n.message("download-failed-files-missing", None),
            Self::Lost => i18n.message("download-failed-lost", None),
            Self::NoSpace => i18n.message("download-failed-no-space", None),
            Self::FolderUnavailable => i18n.message("download-held-folder-unavailable", None),
            Self::NoSpaceToPlace => {
                let mut args = FluentArgs::new();
                args.set("margin", size_text(FREE_SPACE_MARGIN));
                i18n.message("download-held-no-space", Some(&args))
            }
            Self::NotPlaced => i18n.message("download-held-not-placed", None),
            Self::NeedsRepacker => i18n.message("download-held-needs-bsdtar", None),
            Self::Engine(_) => i18n.message("download-failed-engine", None),
        }
    }
}

/// Why a download call failed.
#[derive(Debug)]
pub enum DownloadError {
    /// The disk lacks room for the selected files plus
    /// [`FREE_SPACE_MARGIN`]; nothing was written.
    NoSpace {
        /// Bytes the selection needs.
        needed: u64,
        /// Bytes free when it was checked.
        available: u64,
    },
    /// The torrent is already a download.
    AlreadyAdded(DownloadId),
    /// The torrent is a download done: its files are in the library
    /// only, and nothing of it can be streamed or added to.
    InLibrary(DownloadId),
    /// No such download.
    NotFound,
    /// The metadata is not the torrent of the source.
    Mismatch,
    /// No file selected, or one that does not exist or is padding.
    InvalidSelection,
    /// The download cannot be paused in its state.
    NotPausable,
    /// The download cannot be resumed in its state.
    NotResumable,
    /// The feed that returned the link is gone or turned off.
    FeedGone,
    /// The downloads folder is not there, as when its disk is not
    /// mounted: the engine is not started, so that it does not create a
    /// new, empty folder in its place.
    FolderUnavailable,
    /// The engine root cannot move: downloads still use it
    /// ([`DownloadService::set_engine_root`]).
    RootInUse,
    /// The feed could not fetch the torrent.
    Feed(SearchError),
    /// The engine refused or failed.
    Engine(EngineError),
    /// The database failed.
    Store(storage::Error),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSpace { needed, available } => write!(
                f,
                "not enough free space: {needed} bytes needed, {available} free"
            ),
            Self::AlreadyAdded(id) => write!(f, "already downloading as {id}"),
            Self::InLibrary(id) => write!(f, "already in the library as {id}"),
            Self::NotFound => f.write_str("no such download"),
            Self::Mismatch => f.write_str("the metadata is not the source's torrent"),
            Self::InvalidSelection => f.write_str("invalid file selection"),
            Self::NotPausable => f.write_str("the download cannot be paused now"),
            Self::NotResumable => f.write_str("the download cannot be resumed now"),
            Self::FeedGone => f.write_str("the feed is gone or turned off"),
            Self::FolderUnavailable => f.write_str("the downloads folder is not there"),
            Self::RootInUse => f.write_str("downloads still use the downloads folder"),
            Self::Feed(e) => e.fmt(f),
            Self::Engine(e) => e.fmt(f),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<storage::Error> for DownloadError {
    fn from(e: storage::Error) -> Self {
        match e {
            storage::Error::NotFound {
                what: "download", ..
            } => Self::NotFound,
            other => Self::Store(other),
        }
    }
}

impl From<EngineError> for DownloadError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::NoSpace { needed, available } => Self::NoSpace { needed, available },
            EngineError::InvalidSelection => Self::InvalidSelection,
            other => Self::Engine(other),
        }
    }
}

impl DownloadError {
    /// The error in the user's language, in our own words only: the
    /// engine's, the feed's and the database's own text never reaches the
    /// user (it is not ours to translate, and the engine's may quote a
    /// file name or a tracker's address).
    #[must_use]
    pub fn message(&self, i18n: &I18n) -> String {
        let mut args = FluentArgs::new();
        let mut no_space = |needed: u64, available: u64| {
            args.set("needed", size_text(needed));
            args.set("available", size_text(available));
            args.set("margin", size_text(FREE_SPACE_MARGIN));
            "download-error-no-space"
        };
        let id = match self {
            Self::NoSpace { needed, available }
            | Self::Engine(EngineError::NoSpace { needed, available }) => {
                no_space(*needed, *available)
            }
            Self::AlreadyAdded(_) => "download-error-already-added",
            Self::InLibrary(_) => "download-error-in-library",
            Self::NotFound => "download-error-not-found",
            Self::FeedGone => "download-error-feed-gone",
            Self::FolderUnavailable => "download-error-folder-unavailable",
            Self::RootInUse => "download-error-root-in-use",
            Self::NotPausable | Self::NotResumable => "download-error-not-now",
            Self::Mismatch => "download-error-bad-torrent",
            Self::InvalidSelection => "download-error-invalid-selection",
            Self::Feed(_) => "download-error-feed",
            Self::Store(_) => "download-error-store",
            Self::Engine(e) => engine_message_id(e),
        };
        i18n.message(id, Some(&args))
    }
}

/// The message id of an engine error, in our own words.
fn engine_message_id(e: &EngineError) -> &'static str {
    match e {
        EngineError::Metainfo(_) | EngineError::Mismatch(_) => "download-error-bad-torrent",
        EngineError::PrivateMismatch => "download-error-private-mismatch",
        EngineError::Unsupported(_) | EngineError::NotPlayable => "download-error-unsupported",
        EngineError::NoPeerSource => "download-error-no-peers",
        EngineError::MetadataTimeout => "download-error-metadata-timeout",
        EngineError::Cancelled => "download-error-cancelled",
        EngineError::AlreadyAdded => "download-error-already-added",
        EngineError::NotFound => "download-error-not-found",
        EngineError::InvalidSelection => "download-error-invalid-selection",
        EngineError::NoSpace { .. } => "download-error-no-space",
        EngineError::FolderExists
        | EngineError::UnsafeRoot(_)
        | EngineError::NoRoot(_)
        | EngineError::Io(..) => "download-error-folder",
        EngineError::Finished | EngineError::NotComplete | EngineError::Moving => {
            "download-error-not-now"
        }
        EngineError::Settings(_) => "download-error-settings",
        EngineError::Engine(_)
        | EngineError::Panicked
        | EngineError::Stopped
        | EngineError::Route(_)
        | EngineError::StreamTimeout
        | EngineError::StreamClosed => "download-error-engine",
    }
}

/// Bytes free for us on the disk of `folder`, or of its nearest folder
/// that exists, as before the first download, which creates it. `None`
/// when none can be read. Blocks on the file system.
#[must_use]
pub fn free_space(folder: &Path) -> Option<u64> {
    let there = folder.ancestors().find(|p| p.is_dir())?;
    platform::fs::free_bytes(there).ok()
}

/// A size for people: binary units, one decimal from KiB up.
#[must_use]
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[allow(clippy::cast_precision_loss, reason = "shown with one decimal")]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// What the engine says of a download now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Live {
    /// Bytes of the selected files received and checked.
    pub have_bytes: u64,
    /// Receive rate, bytes per second.
    pub download_rate: u64,
    /// Send rate, bytes per second.
    pub upload_rate: u64,
    /// Peers connected.
    pub peers: u32,
    /// Of those, peers that have everything.
    pub seeders: u32,
    /// How long it has seeded, over every run (ADR 0019).
    pub seeding_time: Duration,
    /// The seeding limits it follows.
    pub seed_limits: SeedLimits,
    /// Whether the torrent is private (BEP 27), which by default has no
    /// ratio limit ([`SeedLimits::default_for`]).
    pub private: bool,
    /// It has no ratio limit only because it is private
    /// ([`torrent::Stats::ratio_waived`]).
    pub ratio_waived: bool,
}

impl From<&Stats> for Live {
    fn from(s: &Stats) -> Self {
        Self {
            have_bytes: s.have_bytes,
            download_rate: s.download_rate,
            upload_rate: s.upload_rate,
            peers: s.peers,
            seeders: s.seeders,
            seeding_time: s.seeding_time,
            seed_limits: s.seed_limits,
            private: s.private,
            ratio_waived: s.ratio_waived,
        }
    }
}

/// One download for the Downloads screen: the stored row, and the
/// engine's numbers while it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadRow {
    /// As stored.
    pub download: Download,
    /// As the engine last reported it, while the engine runs.
    pub live: Option<Live>,
    /// Why it cannot go on now, though it has not failed: set while the
    /// downloads folder is unavailable on a download that needs the
    /// engine, cleared once the engine starts.
    pub held: Option<FailureReason>,
    /// Being moved into the library (Keep, ADR 0026): its other actions
    /// are refused until it is in place.
    pub moving: bool,
}

impl DownloadRow {
    /// Why it failed, when it did.
    #[must_use]
    pub fn failure(&self) -> Option<FailureReason> {
        self.download
            .error
            .as_deref()
            .map(FailureReason::from_stored)
    }

    /// Progress from 0 to 1.
    #[must_use]
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a progress bar, from 0 to 1"
    )]
    pub fn progress(&self) -> f32 {
        let total = self.download.selected_bytes;
        if total == 0 {
            return 0.0;
        }
        if self.download.state.is_complete() {
            return 1.0;
        }
        let have = self.live.map_or(self.download.downloaded, |l| l.have_bytes);
        (have as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

/// Whether a download in `state` needs the engine running: it moves
/// data, or is about to. Paused, failed, finished and removed ones do
/// not.
#[must_use]
pub fn needs_engine(state: DownloadState) -> bool {
    matches!(
        state,
        DownloadState::Metadata
            | DownloadState::Queued
            | DownloadState::Downloading
            | DownloadState::Verifying
            | DownloadState::Placing
            | DownloadState::Seeding
    )
}

/// The state a download moves to on the engine's word, if it moves.
///
/// A finished, failed or removed download never moves; a paused one
/// moves only to failed; a complete one (placing, seeding) only to
/// failed, so a restart's check does not take it back to verifying, and
/// one the engine starts downloading again, having found pieces missing,
/// fails as [`FailureReason::FilesMissing`] rather than be downloaded
/// again without a word. A seeding one the engine is done seeding
/// ([`TorrentState::Finished`]) is done; a placing one stays placing,
/// since placement is not over: placement moves it on, to done when the
/// engine has finished it meanwhile.
#[must_use]
pub fn next_state(
    stored: DownloadState,
    engine: &TorrentState,
) -> Option<(DownloadState, Option<FailureReason>)> {
    use DownloadState as D;
    if let TorrentState::Failed(failure) = engine {
        return match stored {
            D::Done | D::Failed | D::Removed => None,
            _ => Some((D::Failed, Some(FailureReason::from_failure(failure)))),
        };
    }
    match stored {
        D::Metadata | D::Queued | D::Downloading | D::Verifying => {
            let next = match engine {
                TorrentState::Checking => D::Verifying,
                TorrentState::Downloading => D::Downloading,
                // Done seeding means every selected file was received.
                TorrentState::Seeding | TorrentState::Finished(_) => D::Placing,
                // The user's word wins: the engine is aligned to it. A
                // move (Keep) changes where it is, not what it is.
                TorrentState::Paused | TorrentState::Failed(_) | TorrentState::Moving => {
                    return None;
                }
            };
            (next != stored).then_some((next, None))
        }
        D::Placing | D::Seeding if *engine == TorrentState::Downloading => {
            Some((D::Failed, Some(FailureReason::FilesMissing)))
        }
        // Placed, and the engine is done seeding it.
        D::Seeding if matches!(engine, TorrentState::Finished(_)) => Some((D::Done, None)),
        _ => None,
    }
}

/// Removes a done download's torrent from the engine, with the engine's
/// copy of its files: the library holds the placed ones (ADR 0020,
/// "Engine cleanup"). A failure is retried every [`REMOVAL_RETRY`] while
/// the engine runs, and on the next start.
/// `root.join(relative)` resolved on the disk, if it is a folder and,
/// with every link followed, still inside `root` as resolved; `None`
/// otherwise. `root` may itself be a link, as a library on another disk.
fn folder_inside(root: &Path, relative: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).ok()?;
    let folder = std::fs::canonicalize(root.join(relative)).ok()?;
    (folder.starts_with(&root) && folder.is_dir()).then_some(folder)
}

fn remove_engine_copy(inner: &mut Inner, engine: &dyn Engine, id: DownloadId, hash: InfoHash) {
    // A done download is always a library one; a row gone meanwhile was
    // one of the manga root, the only root before the stream cache.
    let root = inner
        .rows
        .get(&id)
        .map_or(RootKind::Manga, |t| root_kind(&t.row.download));
    match engine.remove(hash, RemoveData::Delete, root) {
        Ok(()) | Err(EngineError::NotFound) => {
            inner.removals.remove(&hash);
        }
        Err(e) => {
            tracing::warn!(
                "cannot remove the done {id} from the engine: {}",
                engine_log(&e)
            );
            inner.removals.insert(hash, id);
        }
    }
}

/// One download the service follows.
struct Tracked {
    row: DownloadRow,
    /// The byte counts last written.
    written: (u64, u64),
    /// The byte counts last reported.
    latest: (u64, u64),
    /// When they were last written.
    last_write: Option<Instant>,
}

impl Tracked {
    fn new(download: Download) -> Self {
        let counts = (download.downloaded, download.uploaded);
        Self {
            row: DownloadRow {
                download,
                live: None,
                held: None,
                moving: false,
            },
            written: counts,
            latest: counts,
            last_write: None,
        }
    }

    fn hash(&self) -> InfoHash {
        self.row.download.info_hash
    }

    fn state(&self) -> DownloadState {
        self.row.download.state
    }
}

struct Running {
    engine: Arc<dyn Engine>,
    generation: u64,
    /// The stream the stats thread reads, for
    /// [`DownloadService::pump_now`] to drop what it outdates.
    stats: Option<async_channel::Receiver<Vec<Stats>>>,
    /// The roots it was started with: a download whose root is not among
    /// them waits for it.
    roots: Roots,
}

#[derive(Default)]
struct Inner {
    engine: Option<Running>,
    generation: u64,
    network: NetworkSettings,
    rows: BTreeMap<DownloadId, Tracked>,
    engine_error: Option<EngineError>,
    /// Whether `rows` holds the stored downloads. Until it does, the
    /// engine must not start: it would take every torrent for a stray
    /// and pause it ([`DownloadService::align`]).
    loaded: bool,
    /// Whether the engine last could not start for want of its folder.
    folder_unavailable: bool,
    /// The engine last stopped, stopping on a thread of its own: it can
    /// take seconds, so no call waits for it but the next engine start,
    /// lest two engines share the root.
    stopping: Option<std::thread::JoinHandle<()>>,
    last_notify: Option<Instant>,
    /// Done downloads whose engine copy could not be removed yet.
    removals: BTreeMap<InfoHash, DownloadId>,
    /// Torrents the engine last started with that no download names,
    /// kept paused ([`DownloadService::strays`]).
    strays: BTreeSet<InfoHash>,
    /// When those were last tried.
    last_removal: Option<Instant>,
    /// Database writes of byte counts, for the coalescing tests.
    transfer_writes: u64,
    /// Metadata waits under way ([`DownloadService::inspect`]): the
    /// engine is not stopped while one runs.
    inspecting: usize,
    /// The most the stream cache holds, bytes.
    cache_cap: u64,
    /// The cached downloads playing now: never evicted.
    playing: BTreeSet<DownloadId>,
    /// The cached downloads being moved into the library now (Keep),
    /// outside the lock: never removed or evicted meanwhile, and the
    /// engine never stopped under them.
    moving: BTreeSet<DownloadId>,
}

impl Inner {
    fn id_of(&self, hash: InfoHash) -> Option<DownloadId> {
        self.rows
            .iter()
            .find(|(_, t)| t.hash() == hash)
            .map(|(id, _)| *id)
    }

    fn engine(&self) -> Option<Arc<dyn Engine>> {
        self.engine.as_ref().map(|r| Arc::clone(&r.engine))
    }

    /// Records that the engine root is not there, on the downloads that
    /// wait for it.
    fn unavailable(&mut self) -> DownloadError {
        self.folder_unavailable = true;
        for tracked in self.rows.values_mut() {
            if needs_engine(tracked.state()) {
                tracked.row.held = Some(FailureReason::FolderUnavailable);
            }
        }
        DownloadError::FolderUnavailable
    }
}

/// What to do once the lock is let go.
#[derive(Default)]
struct After {
    complete: Vec<DownloadId>,
    notify: Option<Vec<activity::Download>>,
    /// A cached download completed: the cache's cap is enforced.
    cache_grew: bool,
}

/// The download service. Share it behind an [`Arc`].
pub struct DownloadService {
    store: Store,
    /// Changed only by [`DownloadService::set_engine_root`], under the
    /// lock of `inner`, while nothing uses it.
    engine_root: RwLock<PathBuf>,
    /// Changed only by [`DownloadService::set_anime_engine_root`], as
    /// `engine_root` is.
    anime_engine_root: RwLock<Option<PathBuf>>,
    cache_root: Option<PathBuf>,
    launcher: Arc<dyn Launch>,
    tracker: Option<TrackerKey>,
    notify: Notify,
    hooks: Arc<dyn Hooks>,
    library: Arc<dyn LibraryCopy>,
    clock: Arc<dyn Clock>,
    interval: Duration,
    inner: Mutex<Inner>,
    links_changed: LinksChanged,
    /// [`DownloadService::pumps`].
    pumped: Mutex<u64>,
    me: Weak<Self>,
}

impl DownloadService {
    /// A service with nothing loaded and no engine:
    /// [`DownloadService::reconcile`] loads the downloads.
    #[must_use]
    pub fn new(setup: Setup) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            store: setup.store,
            engine_root: RwLock::new(setup.engine_root),
            anime_engine_root: RwLock::new(setup.anime_engine_root),
            cache_root: setup.cache_root,
            launcher: setup.launcher,
            tracker: setup.tracker,
            notify: setup.notify,
            hooks: setup.hooks,
            library: setup.library,
            clock: setup.clock,
            links_changed: setup.links_changed,
            interval: setup.write_interval,
            inner: Mutex::new(Inner {
                network: NetworkSettings {
                    rate_limits: setup.network.rate_limits.raised(),
                    ..setup.network
                },
                cache_cap: setup.cache_cap,
                ..Inner::default()
            }),
            pumped: Mutex::new(0),
            me: me.clone(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Loads the downloads and brings the engine in line with them, as
    /// at app start (flow F7): see the [module documentation](self).
    ///
    /// # Errors
    ///
    /// The database failing. An engine that cannot start is not an
    /// error here: the downloads keep their state, and
    /// [`DownloadService::engine_error`] says why.
    pub fn reconcile(&self) -> Result<(), DownloadError> {
        let mut after = After::default();
        {
            let mut inner = self.lock();
            // Read under the lock, so a start or a removal running at
            // the same time is not undone by an older list.
            let removed = self.load(&mut inner)?;
            self.park_unfinished_cache(&mut inner);
            self.check_paused_folders(&mut inner);
            self.check_complete_files(&mut inner);
            let wanted =
                !removed.is_empty() || inner.rows.values().any(|t| needs_engine(t.state()));
            let engine = wanted
                && match self.ensure_engine(&mut inner, &mut after) {
                    Ok(_) => true,
                    Err(e) => {
                        tracing::warn!("cannot start the download engine: {}", log_text(&e));
                        false
                    }
                };
            // Without its root, a removal needs no engine (clean_up).
            if engine || !self.engine_root().is_dir() {
                for download in &removed {
                    if let Err(e) = self.clean_up(&mut inner, &mut after, download) {
                        tracing::warn!("cannot finish removing {}: {}", download.id, log_text(&e));
                    }
                }
            }
            after.complete.extend(
                inner
                    .rows
                    .iter()
                    .filter(|(_, t)| t.state() == DownloadState::Placing)
                    .map(|(id, _)| *id),
            );
            after.complete.sort_unstable();
            after.complete.dedup();
            // The cap may have been lowered, or a run cut short before
            // eviction: it holds from the start on.
            after.cache_grew = true;
            self.stop_if_idle(&mut inner);
            after.notify = Some(self.activity_list(&mut inner));
        }
        self.run(after);
        Ok(())
    }

    /// Reads the stored downloads into `rows`, and returns the removed
    /// ones, whose removal is not finished.
    fn load(&self, inner: &mut Inner) -> Result<Vec<Download>, DownloadError> {
        let downloads = self.store.downloads()?;
        inner.rows.clear();
        let mut removed = Vec::new();
        for download in downloads {
            if download.state == DownloadState::Removed {
                removed.push(download);
            } else {
                inner.rows.insert(download.id, Tracked::new(download));
            }
        }
        inner.loaded = true;
        Ok(removed)
    }

    /// Loads the downloads unless they are, as when a user action comes
    /// before [`DownloadService::reconcile`].
    fn ensure_loaded(&self, inner: &mut Inner) -> Result<(), DownloadError> {
        if !inner.loaded {
            self.load(inner)?;
        }
        Ok(())
    }

    /// A paused download needs no engine, so the engine cannot tell
    /// whether its folder is still there: this does, when the engine
    /// root itself is (a missing root is more likely an unmounted disk
    /// than downloads deleted by hand, and the engine decides on resume).
    fn check_paused_folders(&self, inner: &mut Inner) {
        let missing: Vec<DownloadId> = inner
            .rows
            .iter()
            .filter(|(_, t)| t.state() == DownloadState::Paused)
            .filter(|(_, t)| {
                let folder = t.hash().to_string();
                let missing = |root: &Path| root.is_dir() && !root.join(&folder).is_dir();
                // A cached episode whose Keep was cut short after the
                // engine moved it is in its library root: the engine's
                // next start records the Keep (align).
                let kept = t.row.download.purpose == DownloadPurpose::Cache
                    && self
                        .library_root_of(t.row.download.kind)
                        .is_some_and(|root| root.join(&folder).is_dir());
                !kept && self.root_for(&t.row.download).is_some_and(|r| missing(&r))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in missing {
            self.fail(inner, id, &FailureReason::FolderMissing);
        }
    }

    /// A complete download's files are all on disk until seeding ends,
    /// but the engine, finding some gone, would download them again:
    /// this checks, before the engine starts, that every selected file is
    /// still in its engine folder at its size. A folder gone altogether
    /// is the engine's to report ([`FailureReason::FolderMissing`]); a
    /// missing root, a disk that is away.
    fn check_complete_files(&self, inner: &mut Inner) {
        let complete: Vec<(DownloadId, PathBuf)> = inner
            .rows
            .iter()
            .filter(|(_, t)| matches!(t.state(), DownloadState::Placing | DownloadState::Seeding))
            .filter_map(|(id, t)| {
                let root = self.root_for(&t.row.download)?;
                Some((*id, root.join(t.hash().to_string())))
            })
            .collect();
        for (id, folder) in complete {
            if !folder.is_dir() {
                continue;
            }
            let intact = match self.store.download_files(id) {
                Ok(files) => files
                    .iter()
                    .filter(|f| f.selected)
                    .all(|f| file_intact(&folder, &f.rel_path, f.size)),
                Err(e) => {
                    tracing::warn!("cannot read the files of {id}: {e}");
                    continue;
                }
            };
            if !intact {
                self.fail(inner, id, &FailureReason::FilesMissing);
            }
        }
    }

    /// Starts a download: recorded first, then handed to the engine, so
    /// a crash between the two finishes it on the next start. When the
    /// engine refuses it, nothing is kept.
    ///
    /// An anime torrent that is a download already is not started again:
    /// the start joins that download, adding the files it skips, and a
    /// Download on a cached one keeps it (see `join.rs`). Its id is
    /// returned.
    ///
    /// # Errors
    ///
    /// [`DownloadError::Mismatch`], [`DownloadError::InvalidSelection`],
    /// [`DownloadError::AlreadyAdded`] for a manga torrent that is a
    /// download already, [`DownloadError::InLibrary`] for an anime one
    /// done, [`DownloadError::NotResumable`] for one failed or on its
    /// way in, [`DownloadError::NoSpace`], or what the engine or the
    /// database failed with.
    pub fn start(&self, request: StartRequest) -> Result<DownloadId, DownloadError> {
        let StartRequest {
            source,
            metainfo,
            selected,
            work,
            local_work,
            work_title,
            feed,
            release_title,
            purpose,
            anime,
            entries,
        } = request;
        if !metainfo.info_hashes.contains(source.info_hash()) {
            return Err(DownloadError::Mismatch);
        }
        if let Source::Torrent(t) = &source
            && t.info_hashes != metainfo.info_hashes
        {
            return Err(DownloadError::Mismatch);
        }
        let mut files = new_files(&metainfo, &selected)?;
        let kind = work.map_or(MediaKind::Manga, |w| convert::to_local_kind(w.kind));
        if kind == MediaKind::Manga {
            if purpose == DownloadPurpose::Cache || !anime.is_empty() || !entries.is_empty() {
                // The cache holds episodes only (ADR 0026).
                return Err(DownloadError::InvalidSelection);
            }
        } else {
            // Volumes are a manga reading of a name (schema V9).
            for file in &mut files {
                file.volumes = None;
                file.anime = usize::try_from(file.index)
                    .ok()
                    .and_then(|i| anime.get(&i).copied());
            }
        }
        let hash = metainfo.info_hashes.primary();
        let name = display_text(&metainfo.name, &hash.to_string());
        let new = NewDownload {
            info_hash: hash,
            kind,
            release_title: display_text(&release_title, &name),
            name,
            source: match &source {
                Source::Magnet(m) => DownloadSource::Magnet(m.to_link()),
                Source::Torrent(t) => DownloadSource::Torrent(t.to_torrent()),
            },
            feed,
            target: match (&self.tracker, work) {
                (Some(tracker), Some(work)) => Some(DownloadTarget {
                    tracker: tracker.clone(),
                    remote_id: convert::to_domain_remote(work.id),
                }),
                _ => None,
            },
            work: local_work,
            work_title: work_title
                .map(|t| domain::text::single_line(&t))
                .filter(|t| !domain::text::looks_blank(t)),
            added_at: self.clock.wall(),
            purpose,
        };
        let mut after = After::default();
        let result = {
            let mut inner = self.lock();
            let result = self.ensure_loaded(&mut inner).and_then(|()| {
                self.start_locked(&mut inner, &mut after, &new, files, metainfo, selected)
            });
            self.stop_if_idle(&mut inner);
            after.notify = Some(self.activity_list(&mut inner));
            result
        };
        self.run(after);
        let (id, keep) = result?;
        self.record_entries(id, new.target.is_some(), &entries, &anime);
        if keep {
            self.promote(id)?;
        }
        Ok(id)
    }

    /// Records the entry each video of `entries` is an episode of, for
    /// download `id` just started or joined: a start from another
    /// season's page names its own. A video keeps the episodes its first
    /// start recorded, so an entry is recorded only for a video stored
    /// with the episodes this start read it as (`anime`): an entry of
    /// one reading never goes with the numbers of another. Only what the
    /// work pages show hangs on it, so a failure is logged and the start
    /// stands.
    fn record_entries(
        &self,
        id: DownloadId,
        targeted: bool,
        entries: &BTreeMap<usize, tracker::RemoteId>,
        anime: &BTreeMap<usize, AnimeFile>,
    ) {
        if !targeted || entries.is_empty() {
            return;
        }
        let stored = match self.store.download_files(id) {
            Ok(stored) => stored,
            Err(e) => {
                tracing::warn!("cannot read the files of {id}: {e}");
                return;
            }
        };
        let entries: Vec<(u32, domain::tracker::RemoteId)> = entries
            .iter()
            .filter(|&(i, _)| {
                let read = anime.get(i).and_then(|a| a.episodes);
                stored.iter().any(|f| {
                    usize::try_from(f.index).ok() == Some(*i)
                        && f.anime.is_some_and(|a| a.episodes == read)
                })
            })
            .filter_map(|(&i, &e)| Some((u32::try_from(i).ok()?, convert::to_domain_remote(e))))
            .collect();
        if entries.is_empty() {
            return;
        }
        if let Err(e) = self.store.download_set_entries(id, &entries) {
            tracing::warn!("cannot record the entries of the videos of {id}: {e}");
        }
    }

    fn start_locked(
        &self,
        inner: &mut Inner,
        after: &mut After,
        new: &NewDownload,
        files: Vec<NewFile>,
        metainfo: Metainfo,
        selected: Vec<usize>,
    ) -> Result<(DownloadId, bool), DownloadError> {
        let hash = new.info_hash;
        if let Some(id) = inner.id_of(hash) {
            if new.kind != MediaKind::Anime {
                return Err(DownloadError::AlreadyAdded(id));
            }
            let keep = self.join_locked(inner, after, id, new.purpose, &files)?;
            return Ok((id, keep));
        }
        let stored = self.store.downloads()?;
        let root = match new.purpose {
            DownloadPurpose::Cache => RootKind::Cache,
            DownloadPurpose::Download => RootKind::library(new.kind),
        };
        match root {
            RootKind::Manga => self.ready_root(inner, &stored)?,
            RootKind::Anime => self.ready_library_root(inner, RootKind::Anime)?,
            RootKind::Cache => {}
        }
        // A removed download of the same torrent shares its engine
        // folder: its removal finishes first (ADR 0020).
        let pending: Vec<Download> = stored
            .into_iter()
            .filter(|d| d.state == DownloadState::Removed && d.info_hash == hash)
            .collect();
        if !pending.is_empty() {
            for download in &pending {
                self.clean_up(inner, after, download)?;
            }
        }
        let added = self.store.download_add(new, files)?;
        if !added.created {
            return Err(DownloadError::AlreadyAdded(added.id));
        }
        let id = added.id;
        let handed = (|| {
            if matches!(new.source, DownloadSource::Magnet(_)) {
                self.store.download_set_torrent(id, metainfo.to_torrent())?;
            }
            let engine = self.ensure_engine(inner, after)?;
            let has_root = inner
                .engine
                .as_ref()
                .is_some_and(|r| r.roots.get(root).is_some());
            if !has_root {
                // The engine started without it: a cache folder it
                // refused, or a library disk that is away.
                return Err(DownloadError::FolderUnavailable);
            }
            add_fresh(
                engine.as_ref(),
                AddRequest {
                    metainfo,
                    selected,
                    paused: false,
                    peers: Vec::new(),
                    // The engine's default, whatever it is at the time.
                    seeding: None,
                    root,
                },
            )?;
            Ok::<_, DownloadError>(())
        })();
        if let Err(e) = handed {
            if let Err(undo) = self
                .store
                .download_remove(id, false)
                .and_then(|()| self.store.download_purge(id).map(drop))
            {
                tracing::warn!("cannot undo the download {id}: {undo}");
            }
            return Err(e);
        }
        self.store
            .download_set_state(id, DownloadState::Downloading, None, self.clock.wall())?;
        if let Some(download) = self.store.download(id)? {
            inner.rows.insert(id, Tracked::new(download));
        }
        Ok((id, false))
    }

    /// The engine root, created for the first download only, before it
    /// is recorded, so that a crash after leaves it there: with any other
    /// download recorded, a missing root means a disk that is not there.
    fn ready_root(&self, inner: &mut Inner, stored: &[Download]) -> Result<(), DownloadError> {
        if !self.engine_root().is_dir() {
            // A removed download waits for the root only to delete its
            // engine copy: as with none recorded, a new one creates it.
            if stored
                .iter()
                .filter(|d| root_kind(d) == RootKind::Manga)
                .all(|d| matches!(d.state, DownloadState::Done | DownloadState::Removed))
            {
                self.create_engine_root()?;
            } else {
                return Err(inner.unavailable());
            }
        }
        Ok(())
    }

    /// Reads the metadata of a torrent the user picked, for the file
    /// selection (flow F3), without adding it. A .torrent file was
    /// validated when it was read ([`fetch_source`]) and needs no
    /// engine. A magnet link's metadata comes from peers: the engine is
    /// started for it, as for a first download (the engine root is
    /// created then if no download is recorded), kept running for as
    /// long as the wait takes, and stopped after when nothing else needs
    /// it. The wait ends at [`torrent::engine::METADATA_TIMEOUT`], or at
    /// once when `cancel` is raised.
    ///
    /// # Errors
    ///
    /// [`DownloadError::Engine`] with [`EngineError::Unsupported`] for a
    /// torrent the engine cannot download, [`EngineError::Cancelled`],
    /// [`EngineError::MetadataTimeout`], [`EngineError::NoPeerSource`] or
    /// the metadata refused; [`DownloadError::FolderUnavailable`]; what
    /// the database failed with.
    pub fn inspect(&self, source: Source, cancel: &Cancel) -> Result<Metainfo, DownloadError> {
        let magnet = match source {
            Source::Torrent(metainfo) => {
                if metainfo.info_hashes.v1().is_none() {
                    return Err(DownloadError::Engine(EngineError::Unsupported(
                        "v2-only torrents",
                    )));
                }
                return Ok(metainfo);
            }
            Source::Magnet(magnet) => magnet,
        };
        let mut after = After::default();
        let engine = {
            let mut inner = self.lock();
            let engine = self.ensure_loaded(&mut inner).and_then(|()| {
                let stored = self.store.downloads()?;
                self.ready_root(&mut inner, &stored)?;
                self.ensure_engine(&mut inner, &mut after)
            });
            if engine.is_ok() {
                inner.inspecting += 1;
            }
            engine
        };
        self.run(after);
        let engine = engine?;
        let options = InspectOptions {
            cancel: cancel.clone(),
            ..InspectOptions::default()
        };
        let result = engine.inspect(Source::Magnet(magnet), &options);
        {
            let mut inner = self.lock();
            inner.inspecting = inner.inspecting.saturating_sub(1);
            self.stop_if_idle(&mut inner);
        }
        Ok(result?)
    }

    /// Pauses a download that is not complete yet. Stopping a complete
    /// one's seeding is the seeding policy's (ADR 0019).
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], [`DownloadError::NotPausable`], or
    /// what the engine or the database failed with.
    pub fn pause(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.act(|this, inner, _| this.pause_locked(inner, id))
    }

    /// [`DownloadService::pause`], under the lock.
    fn pause_locked(&self, inner: &mut Inner, id: DownloadId) -> Result<(), DownloadError> {
        let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
        let state = tracked.state();
        if !matches!(
            state,
            DownloadState::Metadata
                | DownloadState::Queued
                | DownloadState::Downloading
                | DownloadState::Verifying
        ) {
            return Err(DownloadError::NotPausable);
        }
        let hash = tracked.hash();
        if let Some(engine) = inner.engine() {
            match engine.pause(hash) {
                Ok(()) => {}
                Err(EngineError::NotFound) => {
                    self.fail(inner, id, &FailureReason::Lost);
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
        self.set_state(inner, id, DownloadState::Paused, None)
    }

    /// Resumes a paused download, starting the engine if needed.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], [`DownloadError::NotResumable`] (also
    /// when the engine reports it failed on start, as with its folder
    /// gone), or what the engine or the database failed with.
    pub fn resume(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.act(|this, inner, after| this.resume_locked(inner, after, id))
    }

    /// [`DownloadService::resume`], under the lock.
    fn resume_locked(
        &self,
        inner: &mut Inner,
        after: &mut After,
        id: DownloadId,
    ) -> Result<(), DownloadError> {
        let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
        if tracked.state() != DownloadState::Paused {
            return Err(DownloadError::NotResumable);
        }
        let hash = tracked.hash();
        let engine = self.ensure_engine(inner, after)?;
        // Starting the engine may have found it failed.
        if inner.rows.get(&id).map(Tracked::state) != Some(DownloadState::Paused) {
            return Err(DownloadError::NotResumable);
        }
        match engine.resume(hash) {
            Ok(()) => self.set_state(inner, id, DownloadState::Downloading, None),
            Err(EngineError::NotFound) => {
                self.fail(inner, id, &FailureReason::Lost);
                Err(DownloadError::NotResumable)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Stops a seeding download's seeding now (ADR 0019: the user may
    /// stop it at any time): it is done, and the engine's copy goes, as
    /// when its limits are reached. Its library copy stays.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], [`DownloadError::NotPausable`] when it
    /// is not seeding, [`DownloadError::FolderUnavailable`], or what the
    /// engine or the database failed with.
    pub fn stop_seeding(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.act(|this, inner, after| {
            let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
            if tracked.state() != DownloadState::Seeding {
                return Err(DownloadError::NotPausable);
            }
            let hash = tracked.hash();
            let engine = this.ensure_engine(inner, after)?;
            match engine.stop_seeding(hash) {
                Ok(()) => {}
                Err(EngineError::NotFound) => {
                    this.fail(inner, id, &FailureReason::Lost);
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
            this.set_state(inner, id, DownloadState::Done, None)?;
            if let Some(tracked) = inner.rows.get_mut(&id) {
                tracked.row.live = None;
            }
            remove_engine_copy(inner, engine.as_ref(), id, hash);
            Ok(())
        })
    }

    /// Placement left the work of `id` linked to another tracker entry
    /// ([`Download::link_conflict`]): stored, since placement does not
    /// run again for a placed download.
    pub fn note_conflict(&self, id: DownloadId) {
        if let Err(e) = self.set_link_conflict(id, true) {
            tracing::warn!("cannot record the link conflict of {id}: {e}");
        }
    }

    /// The user keeps the work's link as it is: the conflict of `id` is
    /// no longer shown, after a restart included.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], or the database failing.
    pub fn keep_link(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.set_link_conflict(id, false)
    }

    /// Settles the link conflict of `id` as the user chose
    /// ([`LinkChoice`]): its work keeps its link, is linked to the entry
    /// the download was picked for, or is unlinked from that tracker,
    /// which sync then does not undo by matching titles
    /// ([`storage::Store::unlink_by_user`]). Then the conflict is no longer shown, and the library is read
    /// again when the link changed. A new link starts with no tracker
    /// state, and what was queued for the old entry is dropped: the next
    /// sync treats the work as linked just now (ADR 0016), so its reading
    /// catches up an untouched planned entry by itself and is asked about
    /// over any other.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], also when the download has no work or
    /// no entry to link; or the database failing.
    pub fn settle_link(&self, id: DownloadId, choice: LinkChoice) -> Result<(), DownloadError> {
        if choice == LinkChoice::Keep {
            return self.keep_link(id);
        }
        let download = self.store.download(id)?.ok_or(DownloadError::NotFound)?;
        let (Some(work), Some(target)) = (download.work, download.target) else {
            return Err(DownloadError::NotFound);
        };
        match choice {
            LinkChoice::Picked => self.store.set_link(domain::tracker::TrackerLink {
                work,
                tracker: target.tracker,
                remote_id: target.remote_id,
                status: None,
                score: None,
                remote_progress: None,
                synced_at: None,
            })?,
            LinkChoice::Unlink => {
                self.store.unlink_by_user(work, &target.tracker)?;
            }
            LinkChoice::Keep => {}
        }
        self.set_link_conflict(id, false)?;
        (self.links_changed)();
        Ok(())
    }

    fn set_link_conflict(&self, id: DownloadId, conflict: bool) -> Result<(), DownloadError> {
        self.act(|this, inner, _| {
            let tracked = inner.rows.get_mut(&id).ok_or(DownloadError::NotFound)?;
            this.store.download_set_link_conflict(id, conflict)?;
            tracked.row.download.link_conflict = conflict;
            Ok(())
        })
    }

    /// Removes a download: recorded as removed, its engine folder
    /// deleted, and its row dropped. With `delete_library_copy`, the
    /// files placement put in the library go too, as far as they are
    /// still as placed ([`LibraryCopy`]). Confirming with the user is the
    /// UI's. With the engine root away, the row stays recorded as removed
    /// until the root is back and its engine folder deleted.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`]; [`EngineError::Moving`] while it is
    /// being kept ([`DownloadService::promote`]), with nothing recorded;
    /// or what the engine or the database failed with, the removal
    /// recorded either way and finished on the next start.
    pub fn remove(&self, id: DownloadId, delete_library_copy: bool) -> Result<(), DownloadError> {
        self.act(|this, inner, after| {
            // Its torrent is the Keep's until it is in place.
            if inner.moving.contains(&id) {
                return Err(EngineError::Moving.into());
            }
            this.store.download_remove(id, delete_library_copy)?;
            inner.rows.remove(&id);
            let download = this.store.download(id)?.ok_or(DownloadError::NotFound)?;
            this.clean_up(inner, after, &download)
        })
    }

    /// Runs a user action under the lock, then stops an idle engine and
    /// tells the UI.
    fn act(
        &self,
        f: impl FnOnce(&Self, &mut Inner, &mut After) -> Result<(), DownloadError>,
    ) -> Result<(), DownloadError> {
        let mut after = After::default();
        let result = {
            let mut inner = self.lock();
            let result = self
                .ensure_loaded(&mut inner)
                .and_then(|()| f(self, &mut inner, &mut after));
            self.stop_if_idle(&mut inner);
            after.notify = Some(self.activity_list(&mut inner));
            result
        };
        self.run(after);
        result
    }

    /// Deletes a removed download's engine copy, then drops its row
    /// unless its library copy waits for placement to delete it.
    fn clean_up(
        &self,
        inner: &mut Inner,
        after: &mut After,
        download: &Download,
    ) -> Result<(), DownloadError> {
        // The library copy first: a file with only its intent recorded is
        // told from the user's by the engine's copy.
        let library_left = download.delete_library_copy
            && self
                .store
                .download_files(download.id)?
                .iter()
                .any(|f| f.status == FileStatus::Placed || f.intent.is_some())
            && !self.library.delete(download);
        // Without the engine root, its engine copy is on a disk that is
        // away: the row stays, recorded as removed, and the next start
        // with the disk back deletes it. Purged now, the copy would be a
        // stray, which is never deleted ([`DownloadService::align`]).
        if !self.root_for(download).is_some_and(|root| root.is_dir()) {
            return Ok(());
        }
        let engine = self.ensure_engine(inner, after)?;
        match engine.remove(download.info_hash, RemoveData::Delete, root_kind(download)) {
            Ok(()) | Err(EngineError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        if library_left {
            return Ok(());
        }
        self.store.download_purge(download.id)?;
        Ok(())
    }

    /// The library folder of `id`'s work: the folder its first placed
    /// file is in, under the managed folder it was placed into; `None`
    /// while nothing is placed, or when that folder is gone. Built from
    /// our own records, never from the torrent's names (ADR 0020), and
    /// resolved on the disk as it is now: a folder that a link took
    /// outside the managed folder is refused, so the system's file
    /// manager is never sent anywhere else.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], or the database failing.
    pub fn library_folder(&self, id: DownloadId) -> Result<Option<PathBuf>, DownloadError> {
        let download = self.store.download(id)?.ok_or(DownloadError::NotFound)?;
        let Some(root) = download.library_root else {
            return Ok(None);
        };
        let folder = self
            .store
            .download_files(id)?
            .into_iter()
            .filter(|f| f.status == FileStatus::Placed)
            .find_map(|f| f.placed)
            .and_then(|p| p.path.parent().map(Path::to_path_buf))
            .and_then(|parent| folder_inside(&root, &parent));
        Ok(folder)
    }

    /// The downloads, removed ones left out, oldest first.
    #[must_use]
    pub fn rows(&self) -> Vec<DownloadRow> {
        let inner = self.lock();
        let mut rows: Vec<DownloadRow> = inner
            .rows
            .iter()
            .map(|(id, t)| DownloadRow {
                moving: inner.moving.contains(id),
                ..t.row.clone()
            })
            .collect();
        rows.sort_by_key(|r| (r.download.added_at, r.download.id));
        rows
    }

    /// Whether the engine runs now.
    #[must_use]
    pub fn engine_running(&self) -> bool {
        self.lock().engine.is_some()
    }

    /// Whether the engine last could not start because the downloads
    /// folder is not there, until it starts.
    #[must_use]
    pub fn folder_unavailable(&self) -> bool {
        self.lock().folder_unavailable
    }

    /// Why the engine last failed to start, until it starts.
    #[must_use]
    pub fn engine_error(&self) -> Option<EngineError> {
        self.lock().engine_error.clone()
    }

    /// Applies new network settings, now if the engine runs, else on its
    /// next start.
    ///
    /// # Errors
    ///
    /// [`EngineError::Settings`], or what restarting the engine failed
    /// with; the settings before stay in force.
    pub fn set_network(&self, settings: NetworkSettings) -> Result<(), DownloadError> {
        settings.check()?;
        let settings = NetworkSettings {
            rate_limits: settings.rate_limits.raised(),
            ..settings
        };
        let mut inner = self.lock();
        // Kept only once the running engine took them: the engine went
        // back to the settings that worked, and the next one starts with
        // those too.
        if let Some(engine) = inner.engine() {
            engine.set_network(settings.clone())?;
        }
        inner.network = settings;
        Ok(())
    }

    /// The network settings in force: the running engine's, else those
    /// it starts with; rate caps raised as the engine raises them
    /// ([`torrent::RateLimits::raised`]).
    #[must_use]
    pub fn network(&self) -> NetworkSettings {
        let inner = self.lock();
        inner
            .engine()
            .map_or_else(|| inner.network.clone(), |engine| engine.network())
    }

    /// Writes what is not written yet and stops the engine, as when the
    /// app quits; returns once it stopped.
    pub fn shutdown(&self) {
        let stopping = {
            let mut inner = self.lock();
            self.stop(&mut inner);
            inner.stopping.take()
        };
        if let Some(stopping) = stopping
            && stopping.join().is_err()
        {
            tracing::warn!("the download engine failed while stopping");
        }
    }

    /// The engine, started if it is not running, and brought in line with
    /// the downloads when it starts.
    fn ensure_engine(
        &self,
        inner: &mut Inner,
        after: &mut After,
    ) -> Result<Arc<dyn Engine>, DownloadError> {
        if let Some(running) = &inner.engine {
            // A library root made since the engine started (the first
            // download of its kind) needs a new start to be seen.
            let present = self.present_roots();
            let missing = |kind| present.get(kind).is_some() && running.roots.get(kind).is_none();
            // Not under a Keep's move: the new root waits for the next start.
            if !inner.moving.is_empty() || (!missing(RootKind::Manga) && !missing(RootKind::Anime))
            {
                return Ok(Arc::clone(&running.engine));
            }
            self.stop(inner);
        }
        if !inner.loaded {
            // Never reached: every caller loads first. Starting now would
            // take every download for a stray and pause it.
            return Err(DownloadError::NotFound);
        }
        // The engine creates a missing root, and the folders above it,
        // which on an unmounted disk would be a new, empty folder where
        // the disk should be, and every download lost: only the library
        // roots that are there are given. The cache is ours, made at once.
        let present = self.present_roots();
        if present.manga.is_none() && present.anime.is_none() && present.cache.is_none() {
            return Err(inner.unavailable());
        }
        if let Some(stopping) = inner.stopping.take()
            && stopping.join().is_err()
        {
            tracing::warn!("the download engine failed while stopping");
        }
        let mut roots = present;
        let mut launched = self.launcher.launch(&roots, &inner.network);
        if let Err(e) = &launched
            && roots.cache.is_some()
        {
            // The cache inside a library folder (the library folders are
            // the user's choice), or a cache folder the engine refuses or
            // cannot make: without the cache, downloads still work. When
            // they do not either, the first failure is the one told.
            let first = e.clone();
            let without = Roots {
                cache: None,
                ..roots.clone()
            };
            if without.manga.is_some() || without.anime.is_some() {
                match self.launcher.launch(&without, &inner.network) {
                    Ok(engine) => {
                        tracing::warn!(
                            "starting the download engine without the stream cache: {}",
                            engine_log(&first)
                        );
                        roots = without;
                        launched = Ok(engine);
                    }
                    Err(_) => launched = Err(first),
                }
            }
        }
        let engine = match launched {
            Ok(engine) => engine,
            Err(e) => {
                inner.engine_error = Some(e.clone());
                return Err(e.into());
            }
        };
        inner.engine_error = None;
        inner.folder_unavailable = false;
        inner.generation += 1;
        let generation = inner.generation;
        for tracked in inner.rows.values_mut() {
            let d = &tracked.row.download;
            tracked.written = (d.downloaded, d.uploaded);
            tracked.latest = tracked.written;
            tracked.row.held = None;
        }
        inner.engine = Some(Running {
            engine: Arc::clone(&engine),
            generation,
            stats: None,
            roots,
        });
        self.align(inner, after, engine.as_ref());
        let stats = self.spawn_pump(engine.as_ref(), generation);
        if let Some(running) = inner.engine.as_mut() {
            running.stats = Some(stats);
        }
        Ok(engine)
    }

    /// Brings a freshly started engine in line with the downloads.
    fn align(&self, inner: &mut Inner, after: &mut After, engine: &dyn Engine) {
        let reported: BTreeMap<InfoHash, Stats> = engine
            .stats()
            .into_iter()
            .map(|s| (s.info_hash, s))
            .collect();
        let ids: Vec<DownloadId> = inner.rows.keys().copied().collect();
        for id in ids {
            let Some(tracked) = inner.rows.get(&id) else {
                continue;
            };
            let (hash, state) = (tracked.hash(), tracked.state());
            let cached = tracked.row.download.purpose == DownloadPurpose::Cache;
            let library = RootKind::library(tracked.row.download.kind);
            let in_roots = inner
                .engine
                .as_ref()
                .is_some_and(|r| r.roots.get(root_kind(&tracked.row.download)).is_some());
            match reported.get(&hash) {
                // A cached download moved to the library, its promotion
                // cut short before the database heard (ADR 0026, "Keep").
                Some(s) if cached && s.root != RootKind::Cache => {
                    self.promoted(inner, after, id);
                }
                // A download whose files are still in the cache: they
                // move to the library, the cache never holds a download.
                Some(s) if !cached && s.root == RootKind::Cache => {
                    if let Err(e) = engine.move_to(hash, library) {
                        tracing::warn!("cannot move {id} out of the cache: {}", engine_log(&e));
                    }
                    self.apply(inner, after, id, s, engine);
                }
                // Done seeding, a cached episode stays to be played again.
                Some(_) if state == DownloadState::Done && cached => {}
                Some(s) if state == DownloadState::Done => {
                    // Its removal from the engine was cut short: it is
                    // done, and the engine's copy only waits to go.
                    remove_engine_copy(inner, engine, id, s.info_hash);
                }
                Some(s) => {
                    let engine_runs = !matches!(
                        s.state,
                        TorrentState::Paused | TorrentState::Failed(_) | TorrentState::Finished(_)
                    );
                    let wanted = needs_engine(state);
                    if !wanted
                        && engine_runs
                        && let Err(e) = engine.pause(hash)
                    {
                        tracing::warn!("cannot pause {id} in the engine: {}", engine_log(&e));
                    } else if wanted
                        && s.state == TorrentState::Paused
                        && let Err(e) = engine.resume(hash)
                    {
                        tracing::warn!("cannot resume {id} in the engine: {}", engine_log(&e));
                    }
                    self.apply(inner, after, id, s, engine);
                }
                None => match state {
                    DownloadState::Done | DownloadState::Failed | DownloadState::Removed => {}
                    // Its root is on a disk that is away: it waits.
                    _ if !in_roots => {
                        inner.folder_unavailable = true;
                        if let Some(tracked) = inner.rows.get_mut(&id) {
                            tracked.row.held = Some(FailureReason::FolderUnavailable);
                        }
                    }
                    DownloadState::Metadata | DownloadState::Queued => {
                        self.finish_start(inner, id, engine);
                    }
                    _ => self.fail(inner, id, &FailureReason::Lost),
                },
            }
        }
        // A removed download's torrent is not a stray: its removal is
        // under way, and finishes it (clean_up). The others are kept,
        // paused: a download the database lost, or could not read, must
        // not lose its files with it. If the removed ones cannot be read,
        // every torrent is kept.
        let removing: BTreeSet<InfoHash> = match self.store.downloads() {
            Ok(stored) => stored
                .into_iter()
                .filter(|d| d.state == DownloadState::Removed)
                .map(|d| d.info_hash)
                .collect(),
            Err(e) => {
                tracing::warn!("cannot read the removed downloads: {e}");
                BTreeSet::new()
            }
        };
        inner.strays.clear();
        for (hash, s) in &reported {
            if inner.id_of(*hash).is_some() || removing.contains(hash) {
                continue;
            }
            if s.root == RootKind::Cache {
                // The cache is the engine's alone, never the library: an
                // episode no download names is deleted (ADR 0026).
                tracing::info!("deleting a cached torrent no download names");
                if let Err(e) = engine.remove(*hash, RemoveData::Delete, RootKind::Cache) {
                    tracing::warn!("cannot delete it: {}", engine_log(&e));
                }
                continue;
            }
            tracing::warn!("keeping, paused, a torrent no download names");
            if !matches!(
                s.state,
                TorrentState::Paused | TorrentState::Failed(_) | TorrentState::Finished(_)
            ) && let Err(e) = engine.pause(*hash)
            {
                tracing::warn!("cannot pause it: {}", engine_log(&e));
            }
            inner.strays.insert(*hash);
        }
    }

    /// The torrents in the engine that no download names, as the engine
    /// last started: kept with their files and paused, never deleted
    /// without the user (see the [module documentation](self)).
    #[must_use]
    pub fn strays(&self) -> Vec<InfoHash> {
        self.lock().strays.iter().copied().collect()
    }

    /// Hands the engine a download whose start was cut short.
    fn finish_start(&self, inner: &mut Inner, id: DownloadId, engine: &dyn Engine) {
        let request = (|| {
            let bytes = self
                .store
                .download_torrent(id)?
                .ok_or(EngineError::NotFound)?;
            // Written by `Metainfo::to_torrent`, which keeps no `piece layers`.
            let metainfo = Metainfo::from_saved(&bytes).map_err(EngineError::from)?;
            let selected = self
                .store
                .download_files(id)?
                .iter()
                .filter(|f| f.selected)
                .map(|f| usize::try_from(f.index).unwrap_or(usize::MAX))
                .collect();
            let download = self.store.download(id)?.ok_or(DownloadError::NotFound)?;
            Ok::<_, DownloadError>(AddRequest {
                metainfo,
                selected,
                paused: false,
                peers: Vec::new(),
                seeding: None,
                root: root_kind(&download),
            })
        })();
        let added = request.and_then(|r| match add_fresh(engine, r) {
            Ok(_) | Err(EngineError::AlreadyAdded) => Ok(()),
            Err(e) => Err(DownloadError::Engine(e)),
        });
        match added {
            Ok(()) => {
                if let Err(e) = self.set_state(inner, id, DownloadState::Downloading, None) {
                    tracing::warn!("cannot record {id} as started: {e}");
                }
            }
            Err(DownloadError::Engine(e)) => self.fail(inner, id, &FailureReason::from_error(&e)),
            Err(DownloadError::NoSpace { .. }) => self.fail(inner, id, &FailureReason::NoSpace),
            Err(e) => self.fail(inner, id, &FailureReason::Engine(e.to_string())),
        }
    }

    /// Follows the engine's numbers on a thread of its own, until the
    /// engine stops. Returns the stream it reads.
    ///
    /// A snapshot received before a [`DownloadService::pump_now`] is older
    /// than the one that applied: it is dropped, never applied after it,
    /// where a stale "downloading" would fail a complete download as
    /// missing its files.
    fn spawn_pump(
        &self,
        engine: &dyn Engine,
        generation: u64,
    ) -> async_channel::Receiver<Vec<Stats>> {
        let rx = engine.subscribe();
        let stream = rx.clone();
        let me = self.me.clone();
        let spawned = std::thread::Builder::new()
            .name("download-stats".into())
            .spawn(move || {
                // Not held while waiting: the service may go meanwhile.
                while let Some(seen) = me.upgrade().map(|s| *s.pumps()) {
                    let Ok(stats) = rx.recv_blocking() else {
                        break;
                    };
                    let Some(service) = me.upgrade() else {
                        break;
                    };
                    let pumps = service.pumps();
                    if *pumps == seen {
                        service.ingest(generation, &stats);
                    }
                    drop(pumps);
                }
            });
        if let Err(e) = spawned {
            tracing::error!("cannot follow the download engine: {e}");
        }
        stream
    }

    /// How many times [`DownloadService::pump_now`] ran, held while a
    /// snapshot is applied.
    fn pumps(&self) -> MutexGuard<'_, u64> {
        self.pumped.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes one snapshot of the engine's numbers.
    fn ingest(&self, generation: u64, stats: &[Stats]) {
        let mut after = After::default();
        {
            let mut inner = self.lock();
            let Some(engine) = inner
                .engine
                .as_ref()
                .filter(|r| r.generation == generation)
                .map(|r| Arc::clone(&r.engine))
            else {
                return;
            };
            let mut moved = false;
            for s in stats {
                if let Some(id) = inner.id_of(s.info_hash) {
                    moved |= self.apply(&mut inner, &mut after, id, s, engine.as_ref());
                }
            }
            let now = self.clock.now();
            Self::retry_removals(&mut inner, engine.as_ref(), now);
            let due = inner
                .last_notify
                .is_none_or(|t| now.duration_since(t) >= self.interval);
            if moved || due {
                after.notify = Some(self.activity_list(&mut inner));
            }
            if moved {
                self.stop_if_idle(&mut inner);
            }
        }
        self.run(after);
    }

    /// Applies one torrent's numbers to its download. Returns whether it
    /// changed state.
    fn apply(
        &self,
        inner: &mut Inner,
        after: &mut After,
        id: DownloadId,
        s: &Stats,
        engine: &dyn Engine,
    ) -> bool {
        let now = self.clock.now();
        let Some(tracked) = inner.rows.get_mut(&id) else {
            return false;
        };
        tracked.row.live = Some(Live::from(s));
        // The engine's count is its lifetime total, kept over restarts:
        // it is the one source of truth, never added to ours. Only never
        // going backwards is ours, as for a row written before it.
        tracked.latest = (
            s.have_bytes,
            s.uploaded_bytes.max(tracked.row.download.uploaded),
        );
        let state = tracked.state();
        // Numbers taken before files were added to it (another episode
        // of a cached batch) say it is complete, for the smaller
        // selection: not a finish.
        let outdated = s.selected_bytes < tracked.row.download.selected_bytes;
        let next = next_state(state, &s.state).filter(|(next, _)| {
            !(outdated
                && matches!(
                    next,
                    DownloadState::Placing | DownloadState::Seeding | DownloadState::Done
                ))
        });
        if let Some((next, reason)) = next {
            if let Some(reason) = reason {
                // Saved paused, so a later start does not resume it.
                if let Err(e) = engine.pause(s.info_hash) {
                    tracing::debug!("cannot pause the failed {id}: {}", engine_log(&e));
                }
                self.fail(inner, id, &reason);
                return true;
            }
            // A cached episode is never placed: complete, it seeds from
            // the cache, and stays there once done (ADR 0026).
            let cached = tracked.row.download.purpose == DownloadPurpose::Cache;
            let next = match next {
                DownloadState::Placing if cached => DownloadState::Seeding,
                other => other,
            };
            if next == state {
                return false;
            }
            if let Err(e) = self.set_state(inner, id, next, None) {
                tracing::warn!("cannot record the state of {id}: {e}");
                return false;
            }
            match next {
                DownloadState::Seeding if cached => after.cache_grew = true,
                DownloadState::Placing => after.complete.push(id),
                DownloadState::Done if !cached => {
                    remove_engine_copy(inner, engine, id, s.info_hash);
                }
                _ => {}
            }
            return true;
        }
        if tracked.latest != tracked.written
            && tracked
                .last_write
                .is_none_or(|w| now.duration_since(w) >= self.interval)
        {
            self.write_transfer(inner, id, now);
        }
        false
    }

    /// Tries again to remove the engine copies of done downloads that
    /// could not be removed, at most once per [`REMOVAL_RETRY`].
    fn retry_removals(inner: &mut Inner, engine: &dyn Engine, now: Instant) {
        if inner.removals.is_empty() {
            inner.last_removal = None;
            return;
        }
        match inner.last_removal {
            None => {
                inner.last_removal = Some(now);
                return;
            }
            Some(last) if now.duration_since(last) < REMOVAL_RETRY => return,
            Some(_) => {}
        }
        inner.last_removal = Some(now);
        let waiting: Vec<(InfoHash, DownloadId)> =
            inner.removals.iter().map(|(h, id)| (*h, *id)).collect();
        for (hash, id) in waiting {
            // Only while it is still a done download.
            if inner.rows.get(&id).map(Tracked::state) == Some(DownloadState::Done) {
                remove_engine_copy(inner, engine, id, hash);
            } else {
                inner.removals.remove(&hash);
            }
        }
    }

    /// Placement put every readable file of `id` in the library: it
    /// seeds, or, when the engine finished seeding it meanwhile, it is
    /// done and the engine's copy goes (ADR 0019, ADR 0020). A download
    /// no longer placing is left as it is.
    ///
    /// # Errors
    ///
    /// The database failing.
    pub fn placed(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.act(|this, inner, _| {
            let Some(tracked) = inner.rows.get(&id) else {
                return Ok(());
            };
            if tracked.state() != DownloadState::Placing {
                return Ok(());
            }
            let hash = tracked.hash();
            let engine = inner.engine();
            let finished = engine.as_ref().is_some_and(|e| {
                e.stats()
                    .iter()
                    .any(|s| s.info_hash == hash && matches!(s.state, TorrentState::Finished(_)))
            });
            if let Some(tracked) = inner.rows.get_mut(&id) {
                tracked.row.held = None;
            }
            match engine {
                Some(engine) if finished => {
                    this.set_state(inner, id, DownloadState::Done, None)?;
                    remove_engine_copy(inner, engine.as_ref(), id, hash);
                }
                // Without the engine, its next start sees the finish.
                _ => this.set_state(inner, id, DownloadState::Seeding, None)?,
            }
            Ok(())
        })
    }

    /// Placement of `id` could not finish now, for `reason`: it stays
    /// placing, and the row says why ([`DownloadRow::held`]).
    pub fn hold(&self, id: DownloadId, reason: FailureReason) {
        let _ = self.act(|_, inner, _| {
            if let Some(tracked) = inner.rows.get_mut(&id)
                && tracked.state() == DownloadState::Placing
            {
                tracked.row.held = Some(reason);
            }
            Ok(())
        });
    }

    /// Runs placement of `id` again, as when the user freed some space.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], or [`DownloadError::NotResumable`]
    /// when it is not placing.
    pub fn retry_placement(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.act(|_, inner, after| {
            let tracked = inner.rows.get_mut(&id).ok_or(DownloadError::NotFound)?;
            if tracked.state() != DownloadState::Placing {
                return Err(DownloadError::NotResumable);
            }
            tracked.row.held = None;
            after.complete.push(id);
            Ok(())
        })
    }

    fn write_transfer(&self, inner: &mut Inner, id: DownloadId, now: Instant) {
        let Some(tracked) = inner.rows.get_mut(&id) else {
            return;
        };
        let (downloaded, uploaded) = tracked.latest;
        if let Err(e) = self
            .store
            .download_record_transfer(id, downloaded, uploaded)
        {
            tracing::warn!("cannot record the transfer of {id}: {e}");
            return;
        }
        let d = &mut tracked.row.download;
        d.downloaded = d.downloaded.max(downloaded);
        d.uploaded = d.uploaded.max(uploaded);
        tracked.written = tracked.latest;
        tracked.last_write = Some(now);
        inner.transfer_writes += 1;
    }

    /// Moves a download to `state`, with its byte counts, and reads it
    /// back.
    fn set_state(
        &self,
        inner: &mut Inner,
        id: DownloadId,
        state: DownloadState,
        reason: Option<&FailureReason>,
    ) -> Result<(), DownloadError> {
        let stored = reason.map(FailureReason::to_stored);
        self.store
            .download_set_state(id, state, stored.as_deref(), self.clock.wall())?;
        let now = self.clock.now();
        if inner.rows.get(&id).is_some_and(|t| t.latest != t.written) {
            self.write_transfer(inner, id, now);
        }
        if let (Some(tracked), Some(download)) = (inner.rows.get_mut(&id), self.store.download(id)?)
        {
            tracked.row.download = download;
        }
        Ok(())
    }

    fn fail(&self, inner: &mut Inner, id: DownloadId, reason: &FailureReason) {
        if let Err(e) = self.set_state(inner, id, DownloadState::Failed, Some(reason)) {
            tracing::warn!("cannot record {id} as failed: {e}");
        }
    }

    /// Stops the engine when no download needs it.
    fn stop_if_idle(&self, inner: &mut Inner) {
        if inner.engine.is_some()
            && inner.inspecting == 0
            && inner.moving.is_empty()
            && !inner.rows.values().any(|t| needs_engine(t.state()))
        {
            self.stop(inner);
        }
    }

    fn stop(&self, inner: &mut Inner) {
        let now = self.clock.now();
        let unwritten: Vec<DownloadId> = inner
            .rows
            .iter()
            .filter(|(_, t)| t.latest != t.written)
            .map(|(id, _)| *id)
            .collect();
        for id in unwritten {
            self.write_transfer(inner, id, now);
        }
        if let Some(running) = inner.engine.take() {
            // At most one stop at a time: the engine before was waited for
            // when this one started.
            let engine = Arc::clone(&running.engine);
            let spawned = std::thread::Builder::new()
                .name("download-stop".into())
                .spawn(move || engine.shutdown());
            match spawned {
                Ok(handle) => inner.stopping = Some(handle),
                Err(_) => running.engine.shutdown(),
            }
        }
        for tracked in inner.rows.values_mut() {
            tracked.row.live = None;
        }
    }

    /// The downloads the activity indicator shows: those on their way,
    /// paused ones included.
    fn activity_list(&self, inner: &mut Inner) -> Vec<activity::Download> {
        inner.last_notify = Some(self.clock.now());
        inner
            .rows
            .values()
            .filter(|t| {
                matches!(
                    t.state(),
                    DownloadState::Metadata
                        | DownloadState::Queued
                        | DownloadState::Downloading
                        | DownloadState::Verifying
                        | DownloadState::Paused
                )
            })
            .map(|t| {
                let d = &t.row.download;
                let live = t.row.live;
                let rate = live.map_or(0, |l| l.download_rate);
                let have = live.map_or(d.downloaded, |l| l.have_bytes);
                let left = d.selected_bytes.saturating_sub(have);
                activity::Download {
                    id: u64::try_from(d.id.raw()).unwrap_or_default(),
                    name: d.name.clone(),
                    progress: t.row.progress(),
                    rate,
                    peers: live.map_or(0, |l| l.peers),
                    paused: d.state == DownloadState::Paused,
                    eta: (rate > 0).then(|| Duration::from_secs(left.div_ceil(rate))),
                    remote: d.target.as_ref().and_then(|t| {
                        convert::to_remote_id(&t.remote_id).map(|id| tracker::sync::WorkKey {
                            kind: convert::to_remote_kind(d.kind),
                            id,
                        })
                    }),
                    work: d.work,
                }
            })
            .collect()
    }

    /// Creates the engine root (0700, as the engine wants it) for the
    /// first download, and the downloads folder if missing: those two
    /// folders only, the one above must be there.
    fn create_engine_root(&self) -> Result<(), DownloadError> {
        create_root(&self.engine_root())
    }

    /// The engine roots there are now: each library root only when it
    /// exists (a missing one is a disk that is away, which the engine
    /// must not create again empty), the cache always.
    fn present_roots(&self) -> Roots {
        let manga = self.engine_root();
        Roots {
            manga: manga.is_dir().then_some(manga),
            anime: self.anime_engine_root().filter(|root| root.is_dir()),
            cache: self.cache_root.clone(),
        }
    }

    /// Where a download's torrent lives on disk: its kind's engine root,
    /// or the cache for a cached episode; `None` without such a root.
    fn root_for(&self, download: &Download) -> Option<PathBuf> {
        match root_kind(download) {
            RootKind::Manga => Some(self.engine_root()),
            RootKind::Anime => self.anime_engine_root(),
            RootKind::Cache => self.cache_root.clone(),
        }
    }

    /// The engine root of `kind`'s library, if there is one.
    fn library_root_of(&self, kind: MediaKind) -> Option<PathBuf> {
        match RootKind::library(kind) {
            RootKind::Manga => Some(self.engine_root()),
            RootKind::Anime => self.anime_engine_root(),
            RootKind::Cache => None,
        }
    }

    /// The engine root in use.
    #[must_use]
    pub fn engine_root(&self) -> PathBuf {
        self.engine_root
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Moves the engine root to `root`, for the downloads started from
    /// now on, when the downloads folder changes (ADR 0020: a change
    /// moves nothing by itself). Only while nothing lives in the old
    /// root: the engine stopped, the downloads loaded, and each of them
    /// done, so its engine copy is gone and its files are in the library
    /// where they were placed.
    ///
    /// # Errors
    ///
    /// [`DownloadError::RootInUse`] otherwise; nothing changes.
    pub fn set_engine_root(&self, root: PathBuf) -> Result<(), DownloadError> {
        let mut inner = self.lock();
        if Self::roots_in_use(&inner) {
            return Err(DownloadError::RootInUse);
        }
        self.hooks.root_moved(&root);
        *self
            .engine_root
            .write()
            .unwrap_or_else(PoisonError::into_inner) = root;
        inner.folder_unavailable = false;
        inner.engine_error = None;
        // The strays stay in the folder before, which is no longer read.
        inner.strays.clear();
        Ok(())
    }

    /// Whether an engine root may not move now: until the downloads
    /// are loaded, while the engine runs, and while any download is not
    /// done, so no download ever loses the root it lives in.
    fn roots_in_use(inner: &Inner) -> bool {
        !inner.loaded
            || inner.engine.is_some()
            || inner
                .rows
                .values()
                .any(|t| t.state() != DownloadState::Done)
    }

    /// The anime engine root in use, if anime has a folder.
    #[must_use]
    pub fn anime_engine_root(&self) -> Option<PathBuf> {
        self.anime_engine_root
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Moves the anime engine root to `root`, for the downloads started
    /// from now on, when the anime folder changes: under the same rule
    /// as [`DownloadService::set_engine_root`].
    ///
    /// # Errors
    ///
    /// [`DownloadError::RootInUse`] while a root may not move; nothing
    /// changes.
    pub fn set_anime_engine_root(&self, root: PathBuf) -> Result<(), DownloadError> {
        let mut inner = self.lock();
        if Self::roots_in_use(&inner) {
            return Err(DownloadError::RootInUse);
        }
        self.hooks.anime_root_moved(&root);
        *self
            .anime_engine_root
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(root);
        inner.folder_unavailable = false;
        inner.engine_error = None;
        Ok(())
    }

    /// Runs the hooks and tells the UI, with the lock let go.
    fn run(&self, after: After) {
        for id in after.complete {
            self.hooks.files_complete(id);
        }
        if let Some(list) = after.notify {
            (self.notify)(list);
        }
        if after.cache_grew
            && let Err(e) = self.enforce_cache()
        {
            tracing::warn!("cannot keep the stream cache to its size: {}", log_text(&e));
        }
    }

    /// How many times byte counts were written.
    #[cfg(test)]
    fn transfer_writes(&self) -> u64 {
        self.lock().transfer_writes
    }

    /// Takes the engine's numbers now, as the stats thread does, so a
    /// test need not wait for it.
    #[cfg(test)]
    pub(crate) fn pump_now(&self) {
        // Ahead of the stats thread: what it holds or has waiting is
        // older than this snapshot, and is dropped.
        let mut pumps = self.pumps();
        *pumps = pumps.wrapping_add(1);
        let running = {
            let inner = self.lock();
            inner
                .engine
                .as_ref()
                .map(|r| (Arc::clone(&r.engine), r.generation, r.stats.clone()))
        };
        if let Some((engine, generation, stream)) = running {
            if let Some(stream) = stream {
                while stream.try_recv().is_ok() {}
            }
            self.ingest(generation, &engine.stats());
        }
        drop(pumps);
    }
}

/// Creates an engine root (0700, as the engine wants it), and the
/// downloads folder it is in if missing: those two folders only, the one
/// above must be there.
fn create_root(root: &Path) -> Result<(), DownloadError> {
    use platform::fs::DirBuilderExt as _;
    let made = |path: &Path, result: std::io::Result<()>| match result {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(_) => Err(DownloadError::FolderUnavailable),
    };
    if let Some(folder) = root.parent()
        && !folder.as_os_str().is_empty()
        && !folder.is_dir()
    {
        made(
            folder,
            std::fs::DirBuilder::new().mode(0o755).create(folder),
        )?;
    }
    // Closed to others, on Windows by an ACL of its own: the engine
    // refuses a root that is not (`torrent::root`).
    made(root, platform::fs::create_private_dir(root))
}

/// The engine root a download's torrent lives in: the cache for a cached
/// episode, the library root of its kind otherwise.
fn root_kind(download: &Download) -> RootKind {
    match download.purpose {
        DownloadPurpose::Cache => RootKind::Cache,
        DownloadPurpose::Download => RootKind::library(download.kind),
    }
}

/// Adds a torrent no download had in the engine. A folder of its name
/// left by an add that was cut short, with nothing saved, holds only the
/// engine's own partial copy: it is deleted, and the add tried again.
fn add_fresh(engine: &dyn Engine, request: AddRequest) -> Result<InfoHash, EngineError> {
    match engine.add(request.clone()) {
        Err(EngineError::FolderExists) => {
            // Only in the root it goes to: another root's folder of
            // that name is not this add's to delete.
            let hash = request.metainfo.info_hashes.primary();
            match engine.remove(hash, RemoveData::Delete, request.root) {
                Ok(()) | Err(EngineError::NotFound) => {}
                Err(e) => return Err(e),
            }
            engine.add(request)
        }
        other => other,
    }
}

/// An engine error fit for the log: the engine's own words, which can
/// quote a torrent's file names, its folder or a tracker's address with
/// a personal key, are left out (they are for the UI only).
fn engine_log(e: &EngineError) -> String {
    match e {
        EngineError::Engine(_) => "the engine refused or failed the call".to_owned(),
        other => other.to_string(),
    }
}

/// A [`DownloadError`] fit for the log, as [`engine_log`].
fn log_text(e: &DownloadError) -> String {
    match e {
        DownloadError::Engine(e) => engine_log(e),
        other => other.to_string(),
    }
}

/// Whether `rel_path` is a file in `folder` of `size` bytes. A path that
/// is not plainly inside the folder, or a link, does not count.
fn file_intact(folder: &Path, rel_path: &Path, size: u64) -> bool {
    let plain = rel_path.components().count() > 0
        && rel_path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    plain
        && std::fs::symlink_metadata(folder.join(rel_path))
            .is_ok_and(|m| m.is_file() && m.len() == size)
}

/// Text fit to store as a name: on one line, hidden characters gone; the
/// fallback when nothing is left.
fn display_text(raw: &str, fallback: &str) -> String {
    let text = domain::text::single_line(raw);
    if domain::text::looks_blank(&text) {
        fallback.to_owned()
    } else {
        text
    }
}

/// The file list to store: every file but padding, the selected ones
/// with the volumes their names hold.
fn new_files(metainfo: &Metainfo, selected: &[usize]) -> Result<Vec<NewFile>, DownloadError> {
    if selected.is_empty()
        || selected
            .iter()
            .any(|&i| metainfo.files.get(i).is_none_or(|f| f.pad))
    {
        return Err(DownloadError::InvalidSelection);
    }
    // One pass over the selection, not one per file: a torrent may hold
    // thousands of files.
    let mut chosen = vec![false; metainfo.files.len()];
    for &i in selected {
        chosen[i] = true;
    }
    metainfo
        .files
        .iter()
        .filter(|f| !f.pad)
        .map(|f| {
            let index = u32::try_from(f.index).map_err(|_| DownloadError::InvalidSelection)?;
            Ok(NewFile {
                index,
                rel_path: f.path.iter().collect(),
                size: f.length,
                selected: chosen.get(f.index).copied().unwrap_or(false),
                volumes: f.path.last().and_then(|name| volumes(name)),
                anime: None,
            })
        })
        .collect()
}

/// The volumes a file name holds, as the library scanner reads them.
fn volumes(name: &str) -> Option<VolumeRange> {
    let parsed = parser::manga::parse_name(name).volume?;
    let number = |n: parser::manga::Number| {
        n.whole
            .checked_mul(1000)
            .and_then(|w| w.checked_add(u32::from(n.thousandths)))
            .map(Number::from_thousandths)
    };
    VolumeRange::new(number(parsed.range.start)?, number(parsed.range.end)?)
}
