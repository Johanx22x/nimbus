// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback of episodes in the player (M3 plan items 8 and 11; ADR 0024).
//!
//! [`Playback`] opens an episode of the library in the [`Player`] and
//! follows its events: where it stands is saved every
//! [`SAVE_EVERY`], when it pauses, after a seek, and when it ends, so the
//! next play of the same file resumes there; the watched rule, which the
//! player's clock works out, marks the episode watched once. Every write
//! goes through a [`ProgressSink`]: in the app, the tracker update it
//! calls for is queued with it (`sync::record_playback`).
//!
//! - **What mpv sees.** A file of the library, by path, sniffed here as
//!   Matroska, `WebM` or MP4 first ([`domain::media::sniff`]); the title is
//!   the one given (the work and the episode), never a file name. The
//!   subtitle and audio files the scanner found beside it go with it.
//! - **Resume.** A saved position more than [`RESUME_MIN`] in and more
//!   than [`RESUME_TAIL`] before the end is where the next play starts.
//!   The time played before counts toward the watched rule again
//!   ([`Media::played_before`]); the position itself never does.
//! - **Blocking.** Every call reads or writes the database: off the UI
//!   thread.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use domain::episode::{PlaybackPosition, Watched, WatchedThreshold};
use domain::ids::{ChapterId, DownloadId};
use domain::library::{CompanionRole, Number};
use domain::media::{SNIFF_LEN, sniff};
use domain::playback::{EpisodeProgress, TrackChoice, TrackPrefs, TrackPrefsOwner};
use domain::time::Timestamp;
use parser::languages::Lang;
use player::ipc::{MediaTime, TrackId, TrackKind, TrackList, TrackSelection};
use player::{
    Control, EndReason, ExternalTrack, LoadId, Location, Media, Player, PlayerEvent, Snapshot,
};
use storage::Store;
use torrent::{Cancel, StreamHandle, StreamPhase, StreamStatus};

use std::sync::mpsc;

use super::model::RemoteSnapshot;
use domain::tracker::TrackerKey;
use tracker::UserId;

use super::downloads::{DownloadError, DownloadService};
use super::last_lists;
use super::quit::Pending;
use super::session::SignedInAccount;
use super::sync::{self, WatchContext};
use super::worker::Command;

/// How often the position is saved while playing.
pub const SAVE_EVERY: Duration = Duration::from_secs(10);

/// A saved position this close to the start plays from the start.
pub const RESUME_MIN: Duration = Duration::from_secs(5);

/// A saved position this close to the end plays from the start: the
/// credits were left, not the episode.
pub const RESUME_TAIL: Duration = Duration::from_secs(30);

/// A jump of the position by more than this between two states is a
/// seek, saved at once.
const SEEK_JUMP: Duration = Duration::from_secs(15);

/// An episode that plays: a chapter of the library, or a video of a
/// download still in the engine, streamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Episode {
    /// A library file.
    Chapter(ChapterId),
    /// File `file` (its index in the torrent) of download `download`.
    Streamed {
        /// The download.
        download: DownloadId,
        /// The video's index in the torrent.
        file: u32,
    },
}

/// Where an episode's progress is written.
pub trait ProgressSink: Send + Sync {
    /// Records `progress` of `episode` and, if `queue_update`, the
    /// tracker update it calls for. Playback asks for the update once
    /// per play, on the first write that carries the watched mark: the
    /// saves after it only keep the position, so a sent update is never
    /// queued again before the lists show it. Errors are the sink's to
    /// report: playback goes on.
    fn record(&self, episode: Episode, progress: EpisodeProgress, queue_update: bool);
}

/// Writes straight to the store, with no tracker: for a library with no
/// tracker signed in, and for tests.
pub struct StoreSink(pub Store);

impl ProgressSink for StoreSink {
    fn record(&self, episode: Episode, progress: EpisodeProgress, _queue_update: bool) {
        let written = match episode {
            Episode::Chapter(chapter) => self.0.record_playback(chapter, progress, None).map(drop),
            Episode::Streamed { download, file } => self
                .0
                .download_record_playback(download, file, progress)
                .map(drop),
        };
        if let Err(e) = written {
            tracing::warn!("cannot record playback of {episode:?}: {e}");
        }
    }
}

/// Writes with the tracker update each write calls for, as reading
/// progress does: through [`sync::record_playback`] when a tracker is
/// set, then tells the sync worker, which sends a queued update after a
/// quiet moment and refreshes the library.
///
/// The lists last read are what the update is worked out against; they
/// are read only for a write that marks the episode watched. No season
/// chain is known here yet, so an episode past the linked entry's count
/// is held (ADR 0024). A streamed episode is recorded on its download's
/// file, and its update goes to the entry it was picked for
/// ([`sync::record_stream_playback`]): a stream of a work not in the
/// library is never placed there, so waiting for placement would never
/// send it.
pub struct SyncSink {
    /// The library.
    pub store: Store,
    /// The tracker the library syncs with, if any.
    pub key: Option<TrackerKey>,
    /// The account signed in to it.
    pub signed: SignedInAccount,
    /// The hosts the lists' covers may come from.
    pub image_hosts: &'static [&'static str],
    /// The sync worker, if it runs.
    pub sync: Option<mpsc::Sender<Command>>,
}

impl SyncSink {
    /// The lists last read for `key`, if any.
    fn last_lists(&self, key: &TrackerKey) -> Option<RemoteSnapshot> {
        let (owner, text) = self
            .store
            .remote_lists(key)
            .inspect_err(|e| tracing::warn!("cannot read the lists last seen: {e}"))
            .ok()??;
        let user = UserId(owner.as_str().parse().ok()?);
        Some(last_lists::decode(&text, user, self.image_hosts))
    }
}

impl ProgressSink for SyncSink {
    fn record(&self, episode: Episode, progress: EpisodeProgress, queue_update: bool) {
        let Some(key) = self.key.as_ref().filter(|_| queue_update) else {
            StoreSink(self.store.clone()).record(episode, progress, false);
            if let Some(sync) = &self.sync {
                let _ = sync.send(Command::ProgressSaved { queued: false });
            }
            return;
        };
        let lists = progress
            .watched
            .is_some()
            .then(|| self.last_lists(key))
            .flatten();
        let context = WatchContext {
            lists: lists.as_ref(),
            chain: None,
        };
        let written = match episode {
            Episode::Chapter(chapter) => {
                sync::record_playback(&self.store, key, &self.signed, chapter, progress, context)
            }
            Episode::Streamed { download, file } => sync::record_stream_playback(
                &self.store,
                key,
                &self.signed,
                download,
                file,
                progress,
                context,
            ),
        };
        let queued = written.unwrap_or_else(|e| {
            tracing::warn!("cannot record playback of {episode:?}: {e}");
            false
        });
        if queued {
            tracing::info!(
                ?episode,
                "the tracker update for a watched episode is queued"
            );
        } else if progress.watched.is_some() {
            tracing::debug!(?episode, "a watched episode queued no tracker update");
        }
        if let Some(sync) = &self.sync {
            // A worker gone is quitting: what was written stays written.
            let _ = sync.send(Command::ProgressSaved { queued });
        }
    }
}

/// The streams a played download is served by: in the app, the download
/// service (ADR 0026).
pub trait Streams: Send + Sync {
    /// A cached download starts playing: never evicted while it plays,
    /// and fetched again if it was left unfinished.
    ///
    /// # Errors
    ///
    /// What the download service failed with.
    fn start(&self, download: DownloadId) -> Result<(), DownloadError>;

    /// A stream of file `file` of `download`.
    ///
    /// # Errors
    ///
    /// What the download service or the engine failed with.
    fn open(&self, download: DownloadId, file: usize) -> Result<StreamHandle, DownloadError>;

    /// It stopped playing: one still coming is paused, and the cache's
    /// cap holds again.
    fn stop(&self, download: DownloadId);

    /// Moves a download from the stream cache to the library (Keep).
    ///
    /// # Errors
    ///
    /// What the download service failed with.
    fn keep(&self, download: DownloadId) -> Result<(), DownloadError>;

    /// Adds `files` of its torrent (index and record) to cached
    /// `download`, and records the entry each video of `entries` is an
    /// episode of: the next episode of a batch ([`NextSource::Torrent`]).
    ///
    /// # Errors
    ///
    /// What the download service or the engine failed with.
    fn add(
        &self,
        download: DownloadId,
        files: &[(u32, Option<domain::download::AnimeFile>)],
        entries: &[(u32, domain::tracker::RemoteId)],
    ) -> Result<(), DownloadError>;
}

impl Streams for DownloadService {
    fn start(&self, download: DownloadId) -> Result<(), DownloadError> {
        self.play_cached(download)
    }

    fn open(&self, download: DownloadId, file: usize) -> Result<StreamHandle, DownloadError> {
        self.stream(download, file)
    }

    fn stop(&self, download: DownloadId) {
        if let Err(e) = self.stop_playing(download) {
            tracing::warn!("cannot settle {download} after playing it: {e}");
        }
    }

    fn keep(&self, download: DownloadId) -> Result<(), DownloadError> {
        self.promote(download)
    }

    fn add(
        &self,
        download: DownloadId,
        files: &[(u32, Option<domain::download::AnimeFile>)],
        entries: &[(u32, domain::tracker::RemoteId)],
    ) -> Result<(), DownloadError> {
        self.play_more_of(download, files, entries)
    }
}

/// A file played beside a streamed video: subtitles or audio, by index
/// in the same torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamedCompanion {
    /// Its index in the torrent.
    pub file: usize,
    /// What it is.
    pub role: CompanionRole,
    /// Its language tag, if its name gave one.
    pub language: Option<String>,
    /// Its label, if its name gave one.
    pub label: Option<String>,
}

/// How long a stream may take to deliver the bytes that say what it is,
/// before playing is given up.
pub const FIRST_BYTES_TIMEOUT: Duration = Duration::from_secs(60);

/// The release a streamed episode comes from, as the Now playing bar's
/// pick line shows it: data only, read from its name and its feed.
///
/// The name is untrusted text from a feed: only its group is kept as
/// text, on one line and at most [`GROUP_MAX`] characters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    /// The releasing group, as the name brackets it.
    pub group: Option<String>,
    /// Its resolution.
    pub resolution: Option<parser::anime::Resolution>,
    /// Its subtitle language: the first the name says, else the first
    /// language it gives no role (in anime names, nearly always the
    /// subtitles).
    pub subtitles: Option<Lang>,
    /// Its seeders, as the feed last said.
    pub seeders: Option<u32>,
}

/// The most characters of a group the pick line shows.
pub const GROUP_MAX: usize = 32;

impl Release {
    /// The release named `name`, with `seeders` as its feed gave them.
    #[must_use]
    pub fn from_name(name: &str, seeders: Option<u32>) -> Self {
        let read = parser::anime::parse(name);
        let said = parser::languages::read(name);
        let group = read.group.as_deref().map(capped).filter(|g| !g.is_empty());
        Self {
            group,
            resolution: read.tags.resolution,
            subtitles: said
                .subtitles
                .first()
                .or_else(|| said.unsaid.first())
                .copied(),
            seeders,
        }
    }

    /// Whether it says nothing at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `text` on one line, cut to [`GROUP_MAX`] characters with an ellipsis.
fn capped(text: &str) -> String {
    let line = domain::text::single_line(text);
    if line.chars().count() <= GROUP_MAX {
        return line;
    }
    let mut cut: String = line.chars().take(GROUP_MAX - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// Why an episode cannot be played.
#[derive(Debug)]
pub enum PlaybackError {
    /// No such episode, or its library folder is gone from the database.
    NotFound,
    /// The file is not Matroska, `WebM` or MP4, or cannot be read.
    NotPlayable,
    /// The player refused the file or is not there.
    Player,
    /// The database failed.
    Store,
    /// The download or its stream failed.
    Stream(DownloadError),
    /// Another episode was asked for while this stream was on its way:
    /// that one plays instead.
    Replaced,
}

impl PlaybackError {
    /// Whether the user gave up the wait: Cancel, or another episode
    /// asked for. Nothing failed.
    #[must_use]
    pub fn is_cancel(&self) -> bool {
        matches!(
            self,
            Self::Replaced | Self::Stream(DownloadError::Engine(torrent::EngineError::Cancelled))
        )
    }
}

impl std::fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "the episode is not in the library",
            Self::NotPlayable => "the file cannot be played",
            Self::Player => "the player refused the file",
            Self::Store => "the library could not be read",
            Self::Stream(_) => "the episode could not be streamed",
            Self::Replaced => "another episode was asked for",
        })
    }
}

impl std::error::Error for PlaybackError {}

impl From<storage::Error> for PlaybackError {
    fn from(e: storage::Error) -> Self {
        tracing::warn!("cannot read the library for playback: {e}");
        Self::Store
    }
}

/// The episode playing, as far as the events tell.
#[derive(Debug, Clone)]
struct Playing {
    load: LoadId,
    episode: Episode,
    position: Option<MediaTime>,
    duration: Option<MediaTime>,
    paused: bool,
    played: Duration,
    watched: Option<Watched>,
    /// The watched mark a write already handed to the sink with its
    /// tracker update: the writes after it only save.
    queued: Option<Watched>,
    saved_at: Option<Instant>,
    /// Whose track choices this episode uses and keeps.
    owner: Option<TrackPrefsOwner>,
    /// The episode after it, and where it would play from.
    next: Option<NextEpisode>,
    /// It started where it was left.
    resumed: bool,
    /// A stream of a download in the cache.
    cached: bool,
    /// The release it was picked as, for a stream picked from a list.
    release: Option<Release>,
    tracks: TrackState,
}

/// Where the track choices of what plays stand.
#[derive(Debug, Clone, Default)]
enum TrackState {
    /// The file's tracks are not known yet: the saved choices wait.
    #[default]
    Unknown,
    /// The saved choices were asked for: until the player shows them or
    /// [`SETTLE`] passes, a selection is not the user's.
    Settling { until: Instant, wanted: Selected },
    /// What the player shows; a change is the user's, and kept.
    Known(Selected),
}

/// The tracks playing, as their language and name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Selected {
    audio: Option<TrackChoice>,
    subtitle: Option<TrackChoice>,
}

impl Selected {
    fn of(tracks: &TrackList) -> Self {
        let choice = |kind| {
            tracks.selected(kind).map(|t| TrackChoice {
                language: t.lang.clone(),
                name: t.title.clone(),
            })
        };
        Self {
            audio: choice(TrackKind::Audio),
            subtitle: choice(TrackKind::Sub),
        }
    }

    fn prefs(&self) -> TrackPrefs {
        TrackPrefs {
            audio: self.audio.clone().unwrap_or_default(),
            subtitle: self.subtitle.clone().unwrap_or_default(),
            subtitles_on: self.subtitle.is_some(),
        }
    }
}

/// How long a track change Nimbus asked for may take to show.
const SETTLE: Duration = Duration::from_secs(2);

/// The track of `kind` in `tracks` that best matches `choice`: the same
/// language and name, else the same language. `None` for a choice with
/// neither, or no match: mpv's own choice stands.
fn matching(tracks: &TrackList, kind: TrackKind, choice: &TrackChoice) -> Option<TrackId> {
    let lang = choice.language.as_deref()?;
    let of_lang = || {
        tracks.of_kind(kind).filter(move |t| {
            t.lang
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(lang))
        })
    };
    of_lang()
        .find(|t| choice.name.is_some() && t.title == choice.name)
        .or_else(|| of_lang().next())
        .map(|t| t.id)
}

/// What Settings → Player decides for playback.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaySettings {
    /// The share of an episode that counts as watched.
    pub watched_at: WatchedThreshold,
    /// The next episode follows the end of one, after a countdown.
    pub auto_next: bool,
    /// The audio languages wanted, best first, for a work with no saved
    /// choice.
    pub audio: Vec<Lang>,
    /// The subtitle languages wanted, best first, likewise.
    pub subtitles: Vec<Lang>,
    /// Subtitles shown, likewise.
    pub subtitles_on: bool,
    /// What playing an episode from the stream cache keeps: the cache,
    /// the library (it is kept as it starts), or the user's answer at
    /// its end.
    pub keeps: crate::settings::PlayKeeps,
}

impl Default for PlaySettings {
    fn default() -> Self {
        Self {
            watched_at: WatchedThreshold::DEFAULT,
            auto_next: true,
            audio: vec![Lang::plain(parser::release::Language::Japanese)],
            subtitles: Vec::new(),
            subtitles_on: true,
            keeps: crate::settings::PlayKeeps::default(),
        }
    }
}

/// The language of a track: its tag, refined by a variant its title
/// names ("Latino", "Castellano"); else what its title names.
fn track_lang(lang: Option<&str>, title: Option<&str>) -> Option<Lang> {
    let tagged = lang.and_then(parser::languages::from_tag);
    let titled = title.and_then(|title| {
        let words = title
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .filter_map(parser::languages::from_tag);
        let mut first = None;
        for l in words {
            if l.variant.is_some() {
                return Some(l);
            }
            first = first.or(Some(l));
        }
        first
    });
    match (tagged, titled) {
        (Some(t), Some(n)) if n.language == t.language && n.variant.is_some() => Some(n),
        (Some(t), _) => Some(t),
        (None, n) => n,
    }
}

/// The track of `kind` in the first language of `wanted` that has one:
/// the language with the variant asked for first, then the language in
/// any variant. `None` when no track is in any of them: mpv's choice
/// stands.
fn preferred(tracks: &TrackList, kind: TrackKind, wanted: &[Lang]) -> Option<TrackId> {
    let langs: Vec<(TrackId, Lang)> = tracks
        .of_kind(kind)
        .filter_map(|t| track_lang(t.lang.as_deref(), t.title.as_deref()).map(|l| (t.id, l)))
        .collect();
    let exact = wanted
        .iter()
        .find_map(|w| langs.iter().find(|(_, l)| l == w).map(|(id, _)| *id));
    exact.or_else(|| {
        wanted.iter().find_map(|w| {
            langs
                .iter()
                .find(|(_, l)| l.language == w.language)
                .map(|(id, _)| *id)
        })
    })
}

/// Plays library episodes and keeps their progress.
pub struct Playback {
    player: Arc<dyn Player>,
    store: Store,
    sink: Arc<dyn ProgressSink>,
    now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    playing: Mutex<Option<Playing>>,
    /// The streams of what plays, kept open while it plays, with the
    /// download they serve.
    open: Mutex<Option<(DownloadId, Vec<StreamHandle>)>>,
    streams: Mutex<Option<Arc<dyn Streams>>>,
    /// Where what plays is reported, once [`Playback::follow`] runs.
    report: Mutex<Option<Report>>,
    /// The stream on its way.
    loading: Mutex<Option<Waiting>>,
    /// The last [`Waiting::seq`] given.
    waits: AtomicU64,
    /// What Settings → Player decides.
    settings: Mutex<PlaySettings>,
    /// While the thread of [`Playback::follow`] runs: the quit's work
    /// that waits for it to end ([`Playback::quit_saving`]), dropped
    /// with it. `None` when no thread follows the player.
    following: Mutex<Option<Vec<Pending>>>,
}

impl std::fmt::Debug for Playback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Playback")
            .field("playing", &self.playing())
            .finish_non_exhaustive()
    }
}

/// The episode after the one playing, and where it plays from (ADR
/// 0038): a library file if there is one, else a stream already in the
/// cache, else a release one-click Play picks (ADR 0030).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextEpisode {
    /// Its number.
    pub number: Option<domain::library::Number>,
    /// Its title, when its file gives one.
    pub title: Option<String>,
    /// Where it plays from.
    pub source: NextSource,
}

/// Where the next episode plays from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextSource {
    /// A file of the library.
    Chapter(ChapterId),
    /// Video `file` of `download`, already in the stream cache.
    Cached {
        /// The cached download.
        download: DownloadId,
        /// The video's index in its torrent.
        file: u32,
        /// Its subtitle and audio files.
        companions: Vec<StreamedCompanion>,
        /// What it is titled.
        title: String,
    },
    /// Video `file` of the cached `download` the episode playing streams
    /// from: another file of the same batch, numbered the next episode
    /// as the file selection reads it. `add` is what the download is to
    /// fetch for it, `entries` the entry its video is recorded as; both
    /// may be fetched or recorded already.
    Torrent {
        /// The cached download.
        download: DownloadId,
        /// The video's index in its torrent.
        file: u32,
        /// Its subtitle and audio files.
        companions: Vec<StreamedCompanion>,
        /// What it is titled.
        title: String,
        /// The files to add to the download: the video, its companions
        /// and the fonts, with what each is.
        add: Vec<(u32, Option<domain::download::AnimeFile>)>,
        /// The entry its video is an episode of, when the download
        /// records one per video.
        entries: Vec<(u32, domain::tracker::RemoteId)>,
    },
    /// Nowhere yet: one-click Play picks a release of the entry the
    /// episode playing is of. Only the screens can, so
    /// [`Playback::play_next`] plays nothing for it.
    Find,
}

/// What plays, as the Now playing bar shows it.
#[derive(Debug, Clone, Default)]
pub struct NowPlaying {
    /// The episode, while one plays.
    pub episode: Option<Episode>,
    /// The episode after it, if one is known.
    pub next: Option<NextEpisode>,
    /// The load started where the episode was left: Start over offers
    /// the beginning.
    pub resumed: bool,
    /// The episode is a stream kept in the cache: Keep moves it to the
    /// library.
    pub cached: bool,
    /// What playing a cached episode keeps: with
    /// [`crate::settings::PlayKeeps::Ask`] its end asks.
    pub keeps: crate::settings::PlayKeeps,
    /// The next episode follows the end of this one.
    pub auto_next: bool,
    /// The player's state.
    pub snapshot: Snapshot,
    /// A stream waiting for its first bytes, before mpv has it.
    pub loading: Option<Loading>,
    /// The stream playing, as the engine has it: the seek bar's
    /// downloaded ranges.
    pub stream: Option<StreamStatus>,
    /// The release the stream playing was picked as: the pick line.
    pub release: Option<Release>,
}

/// A stream on its way to the player.
#[derive(Debug, Clone)]
pub struct Loading {
    /// The download it comes from.
    pub download: DownloadId,
    /// What it will be titled.
    pub title: String,
    /// The stream, once it is open.
    pub status: Option<StreamStatus>,
    /// The release it was picked as: the pick line.
    pub release: Option<Release>,
}

/// A stream on its way, with the flag that cancels its wait.
#[derive(Debug, Clone)]
struct Waiting {
    loading: Loading,
    cancel: Cancel,
    /// Which wait it is: a later one replaces it.
    seq: u64,
}

/// What hears what plays: [`Playback::follow`]'s report.
pub(crate) type Report = Arc<dyn Fn(NowPlaying) + Send + Sync>;

/// How often a stream waiting for its first bytes is looked at.
const LOADING_EVERY: Duration = Duration::from_millis(250);

impl Playback {
    /// Playback through `player`, reading `store` and writing to `sink`;
    /// `now` stamps each write.
    pub fn new(
        player: Arc<dyn Player>,
        store: Store,
        sink: Arc<dyn ProgressSink>,
        now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    ) -> Self {
        Self {
            player,
            store,
            sink,
            now,
            playing: Mutex::new(None),
            open: Mutex::new(None),
            streams: Mutex::new(None),
            report: Mutex::new(None),
            loading: Mutex::new(None),
            waits: AtomicU64::new(0),
            settings: Mutex::new(PlaySettings::default()),
            following: Mutex::new(None),
        }
    }

    /// Takes what Settings → Player decides, from the next episode on
    /// (the tracks and threshold of one playing stay).
    pub fn set_settings(&self, settings: PlaySettings) {
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = settings;
        self.tell();
    }

    fn settings(&self) -> PlaySettings {
        self.settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What plays now, with the player's state `snapshot`.
    fn now_playing(&self, snapshot: Snapshot) -> NowPlaying {
        let (episode, next, resumed, cached, release) =
            self.lock()
                .as_ref()
                .map_or((None, None, false, false, None), |p| {
                    (
                        Some(p.episode),
                        p.next.clone(),
                        p.resumed,
                        p.cached,
                        p.release.clone(),
                    )
                });
        let loading = self.loading();
        let stream = self
            .open_lock()
            .as_ref()
            .and_then(|(_, handles)| handles.first().map(StreamHandle::status));
        NowPlaying {
            episode,
            next,
            resumed,
            cached,
            auto_next: self.settings().auto_next,
            keeps: self.settings().keeps,
            snapshot,
            loading,
            stream,
            release,
        }
    }

    /// What plays now, as the bar is told it.
    #[must_use]
    pub fn current(&self) -> NowPlaying {
        self.now_playing(self.player.snapshot())
    }

    /// Tells the report what plays, if one listens.
    fn tell(&self) {
        let report = self
            .report
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(report) = report {
            report(self.current());
        }
    }

    fn waiting(&self) -> MutexGuard<'_, Option<Waiting>> {
        self.loading.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `next` is the stream on its way now: the wait of the one before,
    /// if any, is given up. The report hears of any change.
    fn replace_loading(&self, next: Option<Waiting>) {
        let told = next.is_some();
        let old = std::mem::replace(&mut *self.waiting(), next);
        if let Some(old) = &old {
            old.cancel.cancel();
        }
        if told || old.is_some() {
            self.tell();
        }
    }

    /// Ends wait `seq`, if it is still the one on its way: whether it
    /// was. A wait replaced by a later one is left to that one.
    fn end_loading(&self, seq: u64) -> bool {
        let mut waiting = self.waiting();
        let ours = waiting.as_ref().is_some_and(|w| w.seq == seq);
        if ours {
            *waiting = None;
        }
        ours
    }

    /// Where what plays is told outside the following thread: the
    /// loading state of a stream. [`Playback::follow`] sets it.
    pub(crate) fn set_report(&self, report: Report) {
        *self.report.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
    }

    /// The stream playing from `download` is no longer in the cache: it
    /// was kept.
    pub fn kept(&self, download: DownloadId) {
        if let Some(p) = self.lock().as_mut()
            && matches!(p.episode, Episode::Streamed { download: d, .. } if d == download)
        {
            p.cached = false;
        }
        self.tell();
    }

    /// The stream on its way to the player, if one is.
    pub fn loading(&self) -> Option<Loading> {
        self.waiting().as_ref().map(|w| w.loading.clone())
    }

    /// Gives up the wait of a stream on its way to the player.
    pub fn cancel_loading(&self) {
        if let Some(w) = self.waiting().as_ref() {
            w.cancel.cancel();
        }
    }

    /// Streams downloads through `streams` too.
    #[must_use]
    pub fn with_streams(self, streams: Arc<dyn Streams>) -> Self {
        self.set_streams(streams);
        self
    }

    /// Streams downloads through `streams` from now on: the download
    /// service may start after playback does.
    pub fn set_streams(&self, streams: Arc<dyn Streams>) {
        *self.streams.lock().unwrap_or_else(PoisonError::into_inner) = Some(streams);
    }

    fn streams(&self) -> Option<Arc<dyn Streams>> {
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Follows the player's events on a thread of its own until Nimbus
    /// quits the player ([`Playback::quit`]) or the player closes them:
    /// each is handled, and `report` hears what plays after each state
    /// and each end.
    ///
    /// # Errors
    ///
    /// When the thread cannot be started.
    pub fn follow(
        self: &Arc<Self>,
        report: impl Fn(NowPlaying) + Send + Sync + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        let report: Report = Arc::new(report);
        self.set_report(Arc::clone(&report));
        let this = Arc::clone(self);
        let events = self.player.events();
        *self.following() = Some(Vec::new());
        let spawned = std::thread::Builder::new()
            .name("playback".into())
            .spawn(move || {
                while let Ok(event) = events.recv_blocking() {
                    this.handle(&event);
                    let snapshot = match &event {
                        PlayerEvent::State(snapshot) => Some((**snapshot).clone()),
                        PlayerEvent::Ended { .. } | PlayerEvent::Exited { .. } => {
                            Some(this.player.snapshot())
                        }
                        _ => None,
                    };
                    if let Some(snapshot) = snapshot {
                        report(this.now_playing(snapshot));
                    }
                    if matches!(
                        event,
                        PlayerEvent::Exited {
                            requested: true,
                            ..
                        }
                    ) {
                        break;
                    }
                }
                // What a quit waited for is saved.
                *this.following() = None;
            });
        if spawned.is_err() {
            *self.following() = None;
        }
        spawned
    }

    fn following(&self) -> MutexGuard<'_, Option<Vec<Pending>>> {
        self.following
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// [`Playback::quit`] as Nimbus exits, with `pending` the quit's work
    /// that waits for what plays to be saved: dropped once the thread of
    /// [`Playback::follow`] has handled the player's end, or at once when
    /// nothing plays or no thread follows the player.
    pub fn quit_saving(&self, pending: Pending) {
        let busy = self.playing().is_some() || self.loading().is_some();
        if busy && let Some(waiting) = self.following().as_mut() {
            waiting.push(pending);
        }
        self.quit();
    }

    /// Quits the player as Nimbus exits: what plays is saved as it ends,
    /// and the thread of [`Playback::follow`] ends with it.
    pub fn quit(&self) {
        if let Err(e) = self.player.quit() {
            tracing::warn!("the player did not quit: {e}");
        }
    }

    /// Lets go of the player, for one made from other settings: the
    /// thread of [`Playback::follow`] ends, and with the last handle the
    /// player goes, quitting mpv if it runs. Only while nothing plays,
    /// since nothing more is saved.
    pub fn let_go(&self) {
        self.player.events().close();
    }

    /// Sends `control` to the player: pause, seek, a track, the small
    /// window.
    pub fn send(&self, control: Control) {
        if let Err(e) = self.player.control(control) {
            tracing::warn!("the player refused a control: {e}");
        }
    }

    /// Stops what plays; its position is saved as the load ends.
    pub fn stop(&self) {
        if let Err(e) = self.player.stop() {
            tracing::warn!("the player did not stop: {e}");
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Playing>> {
        self.playing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The episode playing, if one is.
    #[must_use]
    pub fn playing(&self) -> Option<Episode> {
        self.lock().as_ref().map(|p| p.episode)
    }

    /// Plays `chapter`, an episode of the library, shown as `title`,
    /// from where it was left. What played before is saved first.
    ///
    /// # Errors
    ///
    /// [`PlaybackError::NotFound`] for a chapter that is not an episode
    /// of the library; [`PlaybackError::NotPlayable`] for a file that is
    /// not Matroska, `WebM` or MP4; [`PlaybackError::Player`];
    /// [`PlaybackError::Store`].
    pub fn play_chapter(&self, chapter: ChapterId, title: &str) -> Result<LoadId, PlaybackError> {
        // A stream still on its way would replace this episode.
        self.replace_loading(None);
        if self.store.episode(chapter)?.is_none() {
            return Err(PlaybackError::NotFound);
        }
        let found = self
            .store
            .chapter(chapter)?
            .ok_or(PlaybackError::NotFound)?;
        let root = self.library_root(found.work)?;
        let path = root.join(&found.file.path);
        let container = sniff_file(&path).ok_or(PlaybackError::NotPlayable)?;
        let location = Location::file(&path).map_err(|_| PlaybackError::NotPlayable)?;
        let mut media =
            Media::new(location, container, title).map_err(|_| PlaybackError::NotPlayable)?;
        if let Some(extras) = self.store.chapter_extras(chapter)? {
            for companion in extras.companions {
                let Ok(location) = Location::file(&root.join(&companion.path)) else {
                    continue;
                };
                let track = external(
                    location,
                    companion.language.as_deref(),
                    companion.label.as_deref(),
                );
                let added = match companion.role {
                    CompanionRole::Subtitle => media.clone().subtitle(track),
                    CompanionRole::Audio => media.clone().audio(track),
                };
                // Past the player's cap, the rest are left out.
                if let Ok(with) = added {
                    media = with;
                }
            }
        }
        let before = self.store.episode_progress(chapter)?;
        let media = resumed(media, before);
        self.start(Episode::Chapter(chapter), media, before, None, None)
    }

    /// Streams video `file` of `download` from the engine, with
    /// `companions` of the same torrent, shown as `title`, from where it
    /// was left; `release` is what the pick line says of it. The stream's
    /// first bytes must be Matroska, `WebM` or MP4 before mpv sees its
    /// URL (ADR 0026); until the file is whole, seeks go to keyframes.
    /// Blocks until those bytes are in, at most [`FIRST_BYTES_TIMEOUT`]
    /// or until `cancel`. A stream still on its way gives up its wait:
    /// this one replaces it.
    ///
    /// # Errors
    ///
    /// [`PlaybackError::Stream`] when no streams were given, or the
    /// download or its stream failed (a timeout, a cancel, the file not
    /// a video); [`PlaybackError::Replaced`] when another episode was
    /// asked for meanwhile; [`PlaybackError::Player`];
    /// [`PlaybackError::Store`].
    pub fn play_stream(
        &self,
        download: DownloadId,
        file: usize,
        companions: &[StreamedCompanion],
        title: &str,
        release: Option<Release>,
        cancel: &Cancel,
    ) -> Result<LoadId, PlaybackError> {
        let streams = self
            .streams()
            .ok_or(PlaybackError::Stream(DownloadError::NotFound))?;
        let index = u32::try_from(file).map_err(|_| PlaybackError::NotFound)?;
        let before = self
            .store
            .download_files(download)?
            .into_iter()
            .find(|f| f.index == index)
            .ok_or(PlaybackError::NotFound)?
            .playback;
        streams.start(download).map_err(PlaybackError::Stream)?;
        let seq = self.waits.fetch_add(1, Ordering::Relaxed) + 1;
        self.replace_loading(Some(Waiting {
            loading: Loading {
                download,
                title: title.to_owned(),
                status: None,
                release: release.clone(),
            },
            cancel: cancel.clone(),
            seq,
        }));
        let opened = (|| {
            let video = streams
                .open(download, file)
                .map_err(PlaybackError::Stream)?;
            let container = self
                .wait_for_first_bytes(&video, seq, cancel)
                .map_err(|e| PlaybackError::Stream(e.into()))?;
            let complete = video.status().phase == StreamPhase::Complete;
            let location = Location::loopback(video.url().for_player())
                .map_err(|_| PlaybackError::NotPlayable)?;
            let mut media = Media::new(location, container, title)
                .map_err(|_| PlaybackError::NotPlayable)?
                .keyframe_seeks(!complete);
            let mut handles = vec![video];
            for companion in companions {
                let Ok(handle) = streams.open(download, companion.file) else {
                    continue;
                };
                let Ok(location) = Location::loopback(handle.url().for_player()) else {
                    continue;
                };
                let track = external(
                    location,
                    companion.language.as_deref(),
                    companion.label.as_deref(),
                );
                let added = match companion.role {
                    CompanionRole::Subtitle => media.clone().subtitle(track),
                    CompanionRole::Audio => media.clone().audio(track),
                };
                if let Ok(with) = added {
                    media = with;
                    handles.push(handle);
                }
            }
            Ok((media, handles))
        })();
        // The load replaces the loading state once mpv has it; a wait
        // another one replaced plays nothing.
        let ours = self.end_loading(seq);
        let (media, handles) = match opened {
            Ok(opened) if ours => opened,
            failed => {
                // The download a later wait streams, or the one that
                // plays now, goes on.
                let waited = self.loading().is_some_and(|l| l.download == download);
                let plays = self
                    .open_lock()
                    .as_ref()
                    .is_some_and(|(d, _)| *d == download);
                if !waited && !plays {
                    streams.stop(download);
                }
                self.tell();
                return Err(match failed {
                    Err(e) if ours => e,
                    _ => PlaybackError::Replaced,
                });
            }
        };
        let media = resumed(media, before);
        let load = self.start(
            Episode::Streamed {
                download,
                file: index,
            },
            media,
            before,
            Some((download, handles)),
            release,
        )?;
        // "Save it to the library": kept as it starts playing.
        if self.settings().keeps == crate::settings::PlayKeeps::Library && self.current().cached {
            match streams.keep(download) {
                Ok(()) => self.kept(download),
                Err(e) => tracing::warn!("cannot keep {download} as it plays: {e}"),
            }
        }
        Ok(load)
    }

    /// [`StreamHandle::check_container`] for `video`, telling the report
    /// how the stream stands every [`LOADING_EVERY`] meanwhile, while
    /// wait `seq` is the one on its way.
    fn wait_for_first_bytes(
        &self,
        video: &StreamHandle,
        seq: u64,
        cancel: &Cancel,
    ) -> Result<domain::media::Container, torrent::EngineError> {
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let status = Some(video.status());
                    let ours = match self.waiting().as_mut().filter(|w| w.seq == seq) {
                        Some(w) => {
                            w.loading.status = status;
                            true
                        }
                        None => false,
                    };
                    if ours {
                        self.tell();
                    }
                    std::thread::sleep(LOADING_EVERY);
                }
            });
            let checked = video.check_container(FIRST_BYTES_TIMEOUT, cancel);
            done.store(true, Ordering::Relaxed);
            checked
        })
    }

    fn start(
        &self,
        episode: Episode,
        media: Media,
        before: Option<EpisodeProgress>,
        streams: Option<(DownloadId, Vec<StreamHandle>)>,
        release: Option<Release>,
    ) -> Result<LoadId, PlaybackError> {
        let owner = self.owner(episode);
        let next = self
            .next_after(episode)
            .inspect_err(|e| tracing::warn!("cannot work out the next episode: {e}"))
            .ok()
            .flatten();
        let resumed = before
            .and_then(|p| p.position)
            .and_then(resume_at)
            .is_some();
        let cached = match episode {
            Episode::Streamed { download, .. } => self
                .store
                .download(download)
                .ok()
                .flatten()
                .is_some_and(|d| d.purpose == domain::download::DownloadPurpose::Cache),
            Episode::Chapter(_) => false,
        };
        // What plays now is saved before it is replaced.
        self.save_now();
        let media = media.watched_threshold(self.settings().watched_at);
        let load = match self.player.open(media) {
            Ok(load) => load,
            Err(e) => {
                tracing::warn!("the player refused an episode: {e}");
                if let (Some(s), Some((download, _))) = (self.streams(), &streams) {
                    s.stop(*download);
                }
                return Err(PlaybackError::Player);
            }
        };
        *self.lock() = Some(Playing {
            load,
            episode,
            position: None,
            duration: None,
            paused: false,
            played: Duration::ZERO,
            watched: before.and_then(|p| p.watched),
            queued: None,
            saved_at: None,
            owner,
            next,
            resumed,
            cached,
            release,
            tracks: TrackState::Unknown,
        });
        // The streams of what played before close after the new load; a
        // download that goes on playing (another file of the same batch)
        // is not let go.
        let next = streams.as_ref().map(|(download, _)| *download);
        let old = std::mem::replace(&mut *self.open_lock(), streams);
        match old {
            Some((download, handles)) if Some(download) == next => drop(handles),
            old => self.close(old),
        }
        Ok(load)
    }

    /// Whose track choices `episode` uses: its work, else the tracker
    /// entry its download is for.
    fn owner(&self, episode: Episode) -> Option<TrackPrefsOwner> {
        let read = || -> storage::Result<Option<TrackPrefsOwner>> {
            Ok(match episode {
                Episode::Chapter(chapter) => self
                    .store
                    .chapter(chapter)?
                    .map(|c| TrackPrefsOwner::Work(c.work)),
                Episode::Streamed { download, .. } => {
                    self.store
                        .download(download)?
                        .and_then(|d| match (d.work, d.target) {
                            (Some(work), _) => Some(TrackPrefsOwner::Work(work)),
                            (None, Some(t)) => Some(TrackPrefsOwner::Remote {
                                tracker: t.tracker,
                                remote_id: t.remote_id,
                            }),
                            (None, None) => None,
                        })
                }
            })
        };
        read()
            .inspect_err(|e| tracing::warn!("cannot read whose tracks these are: {e}"))
            .ok()
            .flatten()
    }

    /// Applies the saved track choices once the file's tracks are known,
    /// or the languages of Settings → Player when nothing is saved, and
    /// keeps a choice the user makes.
    fn follow_tracks(&self, p: &mut Playing, tracks: &TrackList, now: Instant) {
        let current = Selected::of(tracks);
        match &p.tracks {
            TrackState::Unknown => {
                if tracks.tracks.is_empty() {
                    return;
                }
                let saved = p.owner.as_ref().and_then(|owner| {
                    self.store
                        .track_prefs(owner)
                        .inspect_err(|e| tracing::warn!("cannot read the track choices: {e}"))
                        .ok()
                        .flatten()
                });
                let (audio, subtitle, subtitles_on) = if let Some(saved) = &saved {
                    (
                        matching(tracks, TrackKind::Audio, &saved.audio),
                        matching(tracks, TrackKind::Sub, &saved.subtitle),
                        saved.subtitles_on,
                    )
                } else {
                    // Only what differs from mpv's own pick is asked for.
                    let settings = self.settings();
                    let unless_playing = |kind, id: Option<TrackId>| {
                        id.filter(|id| tracks.selected(kind).is_none_or(|t| t.id != *id))
                    };
                    (
                        unless_playing(
                            TrackKind::Audio,
                            preferred(tracks, TrackKind::Audio, &settings.audio),
                        ),
                        unless_playing(
                            TrackKind::Sub,
                            preferred(tracks, TrackKind::Sub, &settings.subtitles),
                        ),
                        settings.subtitles_on,
                    )
                };
                if let Some(id) = audio {
                    self.control(Control::AudioTrack(TrackSelection::Id(id)));
                }
                if !subtitles_on {
                    self.control(Control::SubtitleTrack(TrackSelection::Off));
                } else if let Some(id) = subtitle {
                    self.control(Control::SubtitleTrack(TrackSelection::Id(id)));
                }
                // Ids are per kind: audio 2 and subtitle 2 are two tracks.
                let choice = |kind: TrackKind, id: TrackId| {
                    tracks
                        .of_kind(kind)
                        .find(|t| t.id == id)
                        .map(|t| TrackChoice {
                            language: t.lang.clone(),
                            name: t.title.clone(),
                        })
                };
                p.tracks = TrackState::Settling {
                    until: now + SETTLE,
                    wanted: Selected {
                        audio: audio
                            .and_then(|id| choice(TrackKind::Audio, id))
                            .or(current.audio.clone()),
                        subtitle: if subtitles_on {
                            subtitle
                                .and_then(|id| choice(TrackKind::Sub, id))
                                .or(current.subtitle.clone())
                        } else {
                            None
                        },
                    },
                };
            }
            TrackState::Settling { until, wanted } => {
                if same(&current, wanted) || now >= *until {
                    p.tracks = TrackState::Known(current);
                }
            }
            TrackState::Known(known) => {
                if current != *known {
                    if let Some(owner) = &p.owner
                        && let Err(e) =
                            self.store
                                .set_track_prefs(owner, &current.prefs(), (self.now)())
                    {
                        tracing::warn!("cannot keep the track choices: {e}");
                    }
                    p.tracks = TrackState::Known(current);
                }
            }
        }
    }

    fn control(&self, control: Control) {
        if let Err(e) = self.player.control(control) {
            tracing::warn!("the player refused a track change: {e}");
        }
    }

    fn open_lock(&self) -> MutexGuard<'_, Option<(DownloadId, Vec<StreamHandle>)>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the streams of a download no longer played.
    fn close(&self, streams: Option<(DownloadId, Vec<StreamHandle>)>) {
        if let Some((download, handles)) = streams {
            drop(handles);
            if let Some(s) = self.streams() {
                s.stop(download);
            }
        }
    }

    /// What played ended: its streams close.
    fn ended(&self) {
        let old = self.open_lock().take();
        self.close(old);
    }

    /// The episode of the library after `chapter`: of the same work and
    /// season, the lowest number above its own, with its file on disk.
    /// `None` for an episode with no number, or the last one.
    ///
    /// # Errors
    ///
    /// [`PlaybackError::NotFound`] for a chapter that is not an episode;
    /// [`PlaybackError::Store`].
    pub fn next_episode(&self, chapter: ChapterId) -> Result<Option<ChapterId>, PlaybackError> {
        let this = self
            .store
            .episode(chapter)?
            .ok_or(PlaybackError::NotFound)?;
        let Some(number) = this.number else {
            return Ok(None);
        };
        let mut next: Option<(domain::library::Number, ChapterId)> = None;
        // Only chapters whose files are on disk.
        for c in self.store.chapters(this.work)? {
            let Some(other) = self.store.episode(c.id)? else {
                continue;
            };
            if other.season != this.season {
                continue;
            }
            if let Some(n) = other.number
                && n > number
                && next.is_none_or(|(best, _)| n < best)
            {
                next = Some((n, c.id));
            }
        }
        Ok(next.map(|(_, id)| id))
    }

    /// What follows `episode` ([`NextEpisode`]): the library's next file
    /// ([`Playback::next_episode`]); for a stream, the next episode's
    /// file in the same torrent; else, by the number after its own on the
    /// tracker entry it is of, a file of a local work linked to that
    /// entry, then a cached stream of it, else one-click Play's pick.
    /// `None` for an episode with no number, or of no entry and with no
    /// next file. Whether the entry has that many episodes is the
    /// screens' to say: they know its count.
    ///
    /// # Errors
    ///
    /// [`PlaybackError::Store`].
    pub fn next_after(&self, episode: Episode) -> Result<Option<NextEpisode>, PlaybackError> {
        let (entries, number, works) = match episode {
            Episode::Chapter(chapter) => {
                if let Some(next) = self.next_episode(chapter)? {
                    return Ok(Some(self.next_chapter(next)?));
                }
                let Some(this) = self.store.episode(chapter)? else {
                    return Ok(None);
                };
                let Some(n) = this.number.filter(|n| Number::whole(n.floor()) == Some(*n)) else {
                    return Ok(None);
                };
                let entries: Vec<_> = self
                    .store
                    .links(this.work)?
                    .into_iter()
                    .map(|l| (l.tracker, l.remote_id))
                    .collect();
                // Its own work has no next file: `next_episode` looked.
                (entries, n.floor(), Vec::new())
            }
            Episode::Streamed { download, file } => {
                let Some(s) = super::model::streamed_episode(&self.store, download, file)? else {
                    return Ok(None);
                };
                if let Some(next) = same_torrent::next_in(&self.store, download, file, &s)? {
                    return Ok(Some(next));
                }
                let mut works = self.store.works_linked_to(&s.tracker, &s.entry)?;
                works.extend(s.work);
                (vec![(s.tracker, s.entry)], s.number, works)
            }
        };
        if entries.is_empty() {
            return Ok(None);
        }
        let Some(after) = number.checked_add(1) else {
            return Ok(None);
        };
        let wanted = Number::whole(after);
        for work in works {
            for c in self.store.chapters(work)? {
                let Some(e) = self.store.episode(c.id)? else {
                    continue;
                };
                if e.number == wanted && e.season.is_none_or(|s| s.get() <= 1) {
                    return Ok(Some(self.next_chapter(c.id)?));
                }
            }
        }
        for (_, entry) in &entries {
            let Some(remote) = super::convert::to_remote_id(entry) else {
                continue;
            };
            if let Some(c) = super::model::load_cached(&self.store, remote)
                .into_iter()
                .find(|c| c.number == after)
            {
                let work = self
                    .store
                    .download(c.download)?
                    .and_then(|d| d.work_title.or(Some(d.name)))
                    .unwrap_or_default();
                return Ok(Some(NextEpisode {
                    number: wanted,
                    title: None,
                    source: NextSource::Cached {
                        download: c.download,
                        file: c.file,
                        companions: c.companions,
                        title: format!("{work} – {after}"),
                    },
                }));
            }
        }
        Ok(Some(NextEpisode {
            number: wanted,
            title: None,
            source: NextSource::Find,
        }))
    }

    /// The library file `chapter` as the next episode.
    fn next_chapter(&self, chapter: ChapterId) -> Result<NextEpisode, PlaybackError> {
        let found = self.store.chapter(chapter)?;
        Ok(NextEpisode {
            number: found.as_ref().and_then(|c| c.number),
            title: found
                .and_then(|c| c.title)
                .map(|t| domain::text::single_line(&t))
                .filter(|t| !t.trim().is_empty()),
            source: NextSource::Chapter(chapter),
        })
    }

    /// Plays the episode after the one playing ([`Playback::next_after`]):
    /// a library file titled with its work and number, a cached stream,
    /// or another file of the batch playing, added to its download
    /// first. `None` when nothing plays, there is no next one, or it is
    /// one-click Play's to pick.
    ///
    /// # Errors
    ///
    /// As [`Playback::play_chapter`] and [`Playback::play_stream`].
    pub fn play_next(&self) -> Result<Option<LoadId>, PlaybackError> {
        let next = self.lock().as_ref().and_then(|p| p.next.clone());
        match next.map(|n| n.source) {
            Some(NextSource::Chapter(next)) => {
                let title = self.episode_title(next)?;
                self.play_chapter(next, &title).map(Some)
            }
            Some(NextSource::Cached {
                download,
                file,
                companions,
                title,
            }) => self
                .play_stream(
                    download,
                    usize::try_from(file).unwrap_or(usize::MAX),
                    &companions,
                    &title,
                    None,
                    &Cancel::new(),
                )
                .map(Some),
            Some(NextSource::Torrent {
                download,
                file,
                companions,
                title,
                add,
                entries,
            }) => {
                self.streams()
                    .ok_or(PlaybackError::Stream(DownloadError::NotFound))?
                    .add(download, &add, &entries)
                    .map_err(PlaybackError::Stream)?;
                self.play_stream(
                    download,
                    usize::try_from(file).unwrap_or(usize::MAX),
                    &companions,
                    &title,
                    None,
                    &Cancel::new(),
                )
                .map(Some)
            }
            Some(NextSource::Find) | None => Ok(None),
        }
    }

    /// `chapter` as the player titles it: its work, then its number.
    fn episode_title(&self, chapter: ChapterId) -> Result<String, PlaybackError> {
        let episode = self
            .store
            .episode(chapter)?
            .ok_or(PlaybackError::NotFound)?;
        let work = self
            .store
            .work(episode.work)?
            .ok_or(PlaybackError::NotFound)?;
        Ok(match episode.number {
            Some(n) => format!("{} – {n}", work.title),
            None => work.title,
        })
    }

    /// The library folder `work` is in.
    fn library_root(&self, work: domain::ids::WorkId) -> Result<PathBuf, PlaybackError> {
        let work = self.store.work(work)?.ok_or(PlaybackError::NotFound)?;
        self.store
            .folders()?
            .into_iter()
            .find(|f| f.id == work.folder)
            .map(|f| f.path)
            .ok_or(PlaybackError::NotFound)
    }

    /// Follows one event of the player.
    pub fn handle(&self, event: &PlayerEvent) {
        self.handle_at(event, Instant::now());
    }

    /// [`Playback::handle`] at `now`, for tests.
    pub fn handle_at(&self, event: &PlayerEvent, now: Instant) {
        match event {
            PlayerEvent::State(snapshot) => self.state(snapshot, now),
            PlayerEvent::Watched { load, progress } => {
                let mut guard = self.lock();
                let Some(p) = guard.as_mut().filter(|p| p.load == *load) else {
                    return;
                };
                p.played = progress.played;
                if p.watched.is_none() {
                    tracing::info!(episode = ?p.episode, "the episode counts as watched");
                    p.watched = Some(Watched { at: (self.now)() });
                }
                let p = p.clone();
                drop(guard);
                self.write(&p, now);
            }
            PlayerEvent::Ended {
                load,
                reason,
                progress,
            } => {
                let ended = {
                    let mut guard = self.lock();
                    if guard.as_ref().is_some_and(|p| p.load == *load) {
                        guard.take()
                    } else {
                        None
                    }
                };
                if ended.is_some() {
                    self.ended();
                }
                if let Some(mut p) = ended {
                    p.played = p.played.max(progress.played);
                    if progress.watched && p.watched.is_none() {
                        tracing::info!(episode = ?p.episode, "the episode counts as watched as it ends");
                        p.watched = Some(Watched { at: (self.now)() });
                    }
                    // A file mpv never played has nothing to save.
                    if !matches!(reason, EndReason::Refused(_) | EndReason::Unavailable) {
                        self.write(&p, now);
                    }
                }
            }
            PlayerEvent::Exited { .. } => {
                let gone = self.lock().take();
                self.ended();
                if let Some(p) = gone {
                    self.write(&p, now);
                }
            }
            _ => {}
        }
    }

    fn state(&self, snapshot: &Snapshot, now: Instant) {
        let mut guard = self.lock();
        let Some(p) = guard.as_mut().filter(|p| Some(p.load) == snapshot.load) else {
            return;
        };
        let jumped = match (p.position, snapshot.position) {
            (Some(a), Some(b)) => (a.as_secs() - b.as_secs()).abs() > SEEK_JUMP.as_secs_f64(),
            _ => false,
        };
        let paused_now = snapshot.paused && !p.paused;
        p.position = snapshot.position.or(p.position);
        p.duration = snapshot.duration.or(p.duration);
        p.paused = snapshot.paused;
        p.played = p.played.max(snapshot.progress.played);
        self.follow_tracks(p, &snapshot.tracks, now);
        let due = p
            .saved_at
            .is_none_or(|at| now.duration_since(at) >= SAVE_EVERY);
        if p.position.is_some() && p.duration.is_some() && (due || jumped || paused_now) {
            let p = p.clone();
            drop(guard);
            self.write(&p, now);
        }
    }

    /// Saves what plays now, if anything, as it stands.
    fn save_now(&self) {
        let p = self.lock().clone();
        if let Some(p) = p {
            self.write(&p, Instant::now());
        }
    }

    fn write(&self, p: &Playing, now: Instant) {
        let position = match (p.position, p.duration) {
            (Some(at), Some(of)) => PlaybackPosition::from_secs(at.as_secs(), of.as_secs()).ok(),
            _ => None,
        };
        let progress = EpisodeProgress {
            position,
            played_ms: position.map(|_| u32::try_from(p.played.as_millis()).unwrap_or(u32::MAX)),
            watched: p.watched,
            updated_at: (self.now)(),
        }
        .clamped();
        if progress.position.is_none() && progress.watched.is_none() {
            return;
        }
        // Decided under the lock, so two writes of the same play never
        // both queue; a play already ended decides by its own copy.
        let queue_update = progress.watched.is_some_and(|mark| {
            self.lock()
                .as_mut()
                .filter(|c| c.load == p.load)
                .map_or(p.queued.is_none(), |c| c.queued.replace(mark).is_none())
        });
        self.sink.record(p.episode, progress, queue_update);
        if let Some(current) = self.lock().as_mut().filter(|c| c.load == p.load) {
            current.saved_at = Some(now);
        }
    }
}

/// Whether the tracks playing are the ones asked for: the language of
/// each, as a name may read differently.
fn same(current: &Selected, wanted: &Selected) -> bool {
    let lang = |c: &Option<TrackChoice>| c.as_ref().map(|c| c.language.clone());
    lang(&current.audio) == lang(&wanted.audio) && lang(&current.subtitle) == lang(&wanted.subtitle)
}

/// `media` from where `before` left it, with the time played before
/// counting toward the watched rule again.
fn resumed(mut media: Media, before: Option<EpisodeProgress>) -> Media {
    if let Some(p) = before {
        if let Some(at) = p.position.and_then(resume_at)
            && let Some(at) = MediaTime::from_secs(at.as_secs_f64())
        {
            media = media.start_at(at);
        }
        if let Some(ms) = p.played_ms {
            media = media.played_before(Duration::from_millis(u64::from(ms)));
        }
    }
    media
}

/// An external track at `location`, tagged as its name said.
fn external(location: Location, language: Option<&str>, label: Option<&str>) -> ExternalTrack {
    let mut track = ExternalTrack::new(location);
    if let Some(lang) = language {
        track = track.lang(lang);
    }
    if let Some(label) = label {
        track = track.titled(label);
    }
    track
}

/// Where a saved position resumes, if it does.
fn resume_at(position: PlaybackPosition) -> Option<Duration> {
    let at = position.position();
    let left = position.duration().saturating_sub(at);
    (at > RESUME_MIN && left > RESUME_TAIL).then_some(at)
}

/// The container of the file at `path`, from its first bytes.
fn sniff_file(path: &Path) -> Option<domain::media::Container> {
    let mut head = Vec::with_capacity(SNIFF_LEN);
    File::open(path)
        .ok()?
        .take(SNIFF_LEN as u64)
        .read_to_end(&mut head)
        .ok()?;
    sniff(&head)
}

mod same_torrent;

#[cfg(test)]
pub(crate) mod tests;
