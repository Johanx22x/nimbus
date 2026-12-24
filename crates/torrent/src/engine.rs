// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine seam: what the app asks of a torrent engine, whichever
//! implements it.
//!
//! [`crate::session::Session`] is the real one, on librqbit;
//! `fake::FakeEngine` (feature `test-support`) is an in-memory one for tests and for
//! building screens before the engine is wired in. Both keep the same
//! rules:
//!
//! - Nothing reaches the engine unchecked: a .torrent goes through
//!   [`Metainfo::from_torrent`], fetched metadata through
//!   [`Metainfo::from_torrent`] on what the engine fetched, and a magnet
//!   link is a [`Magnet`], which already dropped what it does not allow.
//! - Every torrent lives in its own folder under one of the engine
//!   roots ([`RootKind`]: one per kind of download, plus the stream
//!   cache), named by its info hash in lowercase hex ([`InfoHash`]'s
//!   `Display`), created empty by us (spike S3, finding 6; ADR 0020).
//!   Nothing is written outside the roots
//!   ([the engine roots](crate#the-engine-roots)).
//! - Torrent names never reach a path we build or a log line. Our own
//!   errors name the step that failed, not the file; the engine's own
//!   words ([`EngineError::Engine`], [`Failure::Engine`]) are cleaned to
//!   one line and meant for the UI only. librqbit 9.1.0 logs torrent
//!   file names through `tracing` at every level up to `error`
//!   (`librqbit::session` at `info`, `librqbit::torrent_state::initializing`
//!   at `warn`, `librqbit::torrent_state::live` at `error` when a write
//!   fails), and tracker URLs, which can hold a personal key, at `debug`
//!   (`librqbit_tracker_comms`, through reqwest's errors). The app's
//!   subscriber must drop every `librqbit` and `librqbit_*` target
//!   whatever `RUST_LOG` says; the engine reports through [`Stats`] and
//!   [`Failure`] instead.
//!
//! The methods block. Call them off the UI thread; each returns once the
//! engine has done what was asked (or failed), except
//! [`Engine::inspect`] for a magnet link, which waits for the metadata
//! up to its timeout.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use domain::download::InfoHash;
use domain::library::MediaKind;
use domain::magnet::Magnet;

use crate::metainfo::{Metainfo, MetainfoError};
use crate::seeding::{SeedEnd, SeedLimits};
use crate::stream::RouteError;
use crate::streaming::StreamHandle;

/// Which engine root a torrent lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum RootKind {
    /// `<manga downloads folder>/.engine` (ADR 0020).
    #[default]
    Manga,
    /// `<anime downloads folder>/.engine` (ADR 0020).
    Anime,
    /// The stream cache (ADR 0026): episodes played, not downloaded.
    /// Private to the engine, never inside a library folder.
    Cache,
}

impl RootKind {
    /// Every kind, in order.
    pub const ALL: [Self; 3] = [Self::Manga, Self::Anime, Self::Cache];

    /// Stable lowercase name, as the engine writes it in its own files.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manga => "manga",
            Self::Anime => "anime",
            Self::Cache => "cache",
        }
    }

    /// The kind named by [`RootKind::as_str`].
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == name)
    }

    /// The library root downloads of `kind` go to.
    #[must_use]
    pub const fn library(kind: MediaKind) -> Self {
        match kind {
            MediaKind::Manga => Self::Manga,
            MediaKind::Anime => Self::Anime,
        }
    }

    /// Whether it is the root of a library folder, not the cache.
    #[must_use]
    pub const fn is_library(self) -> bool {
        !matches!(self, Self::Cache)
    }
}

impl fmt::Display for RootKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The engine roots an engine starts with. A kind left out has no root
/// this run: adding to it or moving into it fails with
/// [`EngineError::NoRoot`], and torrents saved in it stay where they are,
/// unseen, until a run that has it.
///
/// Each root is created 0700 when missing and refused when it is not
/// ours or open to others. No root may be inside another, and the stream
/// cache is never inside a library folder (the folder a library root is
/// in) nor holds one: the cache is not part of the library until a
/// torrent is moved out of it ([`Engine::move_to`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roots {
    /// The manga root.
    pub manga: Option<PathBuf>,
    /// The anime root.
    pub anime: Option<PathBuf>,
    /// The stream cache's root.
    pub cache: Option<PathBuf>,
}

impl Roots {
    /// Only a manga root, as before anime (M2).
    #[must_use]
    pub fn manga(path: PathBuf) -> Self {
        Self {
            manga: Some(path),
            ..Self::default()
        }
    }

    /// The root of `kind`, if there is one.
    #[must_use]
    pub fn get(&self, kind: RootKind) -> Option<&Path> {
        match kind {
            RootKind::Manga => self.manga.as_deref(),
            RootKind::Anime => self.anime.as_deref(),
            RootKind::Cache => self.cache.as_deref(),
        }
    }

    /// The roots there are, in [`RootKind::ALL`] order.
    pub fn iter(&self) -> impl Iterator<Item = (RootKind, &Path)> {
        RootKind::ALL
            .into_iter()
            .filter_map(|kind| self.get(kind).map(|path| (kind, path)))
    }
}

/// What [`EngineError::UnsafeRoot`] says when the stream cache is in a
/// library folder, or holds one ([`Roots`]).
pub const CACHE_IN_LIBRARY: &str = "the stream cache is inside a library folder";

/// A torrent to look at before adding it.
#[derive(Debug, Clone)]
pub enum Source {
    /// A magnet link: the metadata is fetched from peers.
    Magnet(Magnet),
    /// A .torrent file, already validated.
    Torrent(Metainfo),
}

impl Source {
    /// Validates a .torrent file into a source.
    ///
    /// # Errors
    ///
    /// [`EngineError::Metainfo`] when the file is refused.
    pub fn from_torrent(bytes: &[u8]) -> Result<Self, EngineError> {
        Ok(Self::Torrent(Metainfo::from_torrent(bytes)?))
    }

    /// The hash that will name the torrent and its folder.
    #[must_use]
    pub fn info_hash(&self) -> InfoHash {
        match self {
            Self::Magnet(m) => m.info_hashes().primary(),
            Self::Torrent(t) => t.info_hashes.primary(),
        }
    }
}

/// How [`Engine::inspect`] looks for metadata.
#[derive(Debug, Clone)]
pub struct InspectOptions {
    /// How long to wait for a magnet link's metadata.
    pub timeout: Duration,
    /// Peers to ask first, besides trackers and DHT: chosen by the app,
    /// as the local swarm in tests. Never a magnet link's `x.pe`, which
    /// [`Magnet`] drops. Peers on local networks are still refused unless
    /// [`NetworkSettings::allow_lan`].
    pub peers: Vec<SocketAddr>,
    /// Stops the wait early with [`EngineError::Cancelled`].
    pub cancel: Cancel,
}

impl Default for InspectOptions {
    fn default() -> Self {
        Self {
            timeout: METADATA_TIMEOUT,
            peers: Vec::new(),
            cancel: Cancel::new(),
        }
    }
}

/// The metadata wait of the M2 plan (flow F3).
pub const METADATA_TIMEOUT: Duration = Duration::from_secs(60);

/// Space left free on the disk after the selected files, beyond their
/// own size (M2 plan, "Disk" in the threat model): [`Engine::add`] and a
/// larger [`Engine::select`] are refused without it.
pub const FREE_SPACE_MARGIN: u64 = 1024 * 1024 * 1024;

/// A flag that cancels a wait. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    /// A flag not raised yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the flag: the wait it was given to ends.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether [`Cancel::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// A torrent to add, after [`Engine::inspect`].
#[derive(Debug, Clone)]
pub struct AddRequest {
    /// The validated metainfo, as `inspect` returned it.
    pub metainfo: Metainfo,
    /// Indices into [`Metainfo::files`] to download: at least one, none
    /// of them padding.
    pub selected: Vec<usize>,
    /// Added paused: [`Engine::resume`] starts it. Otherwise it starts at
    /// once.
    pub paused: bool,
    /// Peers to ask first, as in [`InspectOptions::peers`].
    pub peers: Vec<SocketAddr>,
    /// This torrent's own seeding limits; `None` follows
    /// [`NetworkSettings::seeding`], whatever it is at the time.
    pub seeding: Option<SeedLimits>,
    /// The root its folder is made in: a library root for a download,
    /// [`RootKind::Cache`] for a stream (ADR 0026).
    pub root: RootKind,
}

/// What [`Engine::remove`] does with the torrent's folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveData {
    /// Leave the folder and its files.
    Keep,
    /// Delete the torrent's folder and everything in it.
    Delete,
}

/// Where a torrent is in the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentState {
    /// Checking the files on disk against the piece hashes, as after a
    /// restart.
    Checking,
    /// Receiving the selected files.
    Downloading,
    /// Every selected file received and checked; uploading to the swarm.
    Seeding,
    /// Stopped by [`Engine::pause`] or added paused.
    Paused,
    /// Being moved to another root ([`Engine::move_to`]): out of the
    /// swarm until its files are in place there. Every other call on it
    /// but [`Engine::stream`] fails with [`EngineError::Moving`]
    /// meanwhile; its [`Stats::have_bytes`] are those it had when the
    /// move began.
    Moving,
    /// Done seeding, for the reason given: no longer in the swarm, its
    /// files left in its folder for the app to place. Final: it is never
    /// started again, after a restart included, unless files are added
    /// to it ([`Engine::select`]); else [`Engine::remove`] is what is
    /// left to do with it.
    Finished(SeedEnd),
    /// Stopped by an error.
    Failed(Failure),
}

/// Why a torrent stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Its folder is gone, as when it was removed by hand: it is not
    /// downloaded again silently (M2 plan, flow F7).
    FolderMissing,
    /// Its saved state could not be read back.
    BadState,
    /// The engine stopped it. The engine's own words, on one line with
    /// hidden characters removed: they may quote a file name, so they are
    /// for the UI, never for logs.
    Engine(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FolderMissing => f.write_str("the download's folder is missing"),
            Self::BadState => f.write_str("the download's saved state is unreadable"),
            Self::Engine(e) => f.write_str(e),
        }
    }
}

/// One torrent's numbers, as of when they were taken.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    /// The torrent.
    pub info_hash: InfoHash,
    /// The root its folder is in.
    pub root: RootKind,
    /// Its state.
    pub state: TorrentState,
    /// Total size of the selected files.
    pub selected_bytes: u64,
    /// Bytes of the selected files received and checked.
    pub have_bytes: u64,
    /// Bytes uploaded since it was added, over every run.
    pub uploaded_bytes: u64,
    /// Receive rate, bytes per second.
    pub download_rate: u64,
    /// Send rate, bytes per second.
    pub upload_rate: u64,
    /// Peers connected now.
    pub peers: u32,
    /// Of those, peers that have every piece.
    pub seeders: u32,
    /// How long it has seeded, over every run.
    pub seeding_time: Duration,
    /// The seeding limits it follows: its own, or the engine's default
    /// for it ([`SeedLimits::default_for`]).
    pub seed_limits: SeedLimits,
    /// Whether it is private (BEP 27): peers come from its trackers only,
    /// and by default it has no ratio limit.
    pub private: bool,
    /// It has no ratio limit only because it is private: it follows the
    /// engine's default, whose ratio limit a private torrent does without
    /// ([`SeedLimits::waives_ratio`]). Never set for its own limits.
    pub ratio_waived: bool,
}

impl Stats {
    /// Whether every selected file has been received.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.selected_bytes > 0 && self.have_bytes >= self.selected_bytes
    }

    /// The upload ratio: bytes uploaded over the selected size, as
    /// [`crate::seeding`] counts it. 0 with nothing selected.
    #[must_use]
    #[allow(clippy::cast_precision_loss, reason = "a ratio shown to the user")]
    pub fn ratio(&self) -> f64 {
        if self.selected_bytes == 0 {
            0.0
        } else {
            self.uploaded_bytes as f64 / self.selected_bytes as f64
        }
    }

    /// Progress from 0 to 1.
    #[must_use]
    #[allow(clippy::cast_precision_loss, reason = "a progress bar")]
    pub fn progress(&self) -> f64 {
        if self.selected_bytes == 0 {
            0.0
        } else {
            (self.have_bytes as f64 / self.selected_bytes as f64).min(1.0)
        }
    }
}

/// Where the engine listens for incoming peer connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listen {
    /// Nowhere: only outgoing connections (the default, spike S3's
    /// decision on network exposure).
    Off,
    /// TCP on one address, at the first free port of a range.
    On {
        /// The address to bind: an interface's address, never chosen for
        /// the user.
        address: IpAddr,
        /// Ports to try, in order; `0..=0` lets the system pick one.
        ports: RangeInclusive<u16>,
    },
}

/// Rate caps for the whole engine, bytes per second; `None` is no cap.
/// Applied at once by [`Engine::set_network`], without restarting
/// anything. A cap below [`MIN_RATE_LIMIT`] is raised to it, and
/// [`Engine::network`] reports the raised value, so a settings screen
/// shows the cap that applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RateLimits {
    /// Receive cap.
    pub download: Option<NonZeroU32>,
    /// Send cap.
    pub upload: Option<NonZeroU32>,
}

/// The lowest rate cap, bytes per second: one `BitTorrent` block (16 KiB).
/// librqbit 9.1.0 takes a whole block from its limiter at once, and a
/// limiter smaller than a block fails every transfer, so the engines
/// raise a lower cap to this ([`RateLimits::raised`]).
pub const MIN_RATE_LIMIT: u32 = 16 * 1024;

impl RateLimits {
    /// Caps from plain numbers, as a settings screen holds them: 0 is no
    /// cap.
    #[must_use]
    pub fn from_bytes_per_second(download: u32, upload: u32) -> Self {
        Self {
            download: NonZeroU32::new(download),
            upload: NonZeroU32::new(upload),
        }
    }

    /// These caps with any below [`MIN_RATE_LIMIT`] raised to it: what
    /// the engines apply and report. Raising rather than refusing keeps a
    /// "slowest possible" choice working; the value shown says what it
    /// became.
    #[must_use]
    pub fn raised(self) -> Self {
        const MIN: NonZeroU32 = match NonZeroU32::new(MIN_RATE_LIMIT) {
            Some(min) => min,
            None => panic!("the lowest cap is not zero"),
        };
        let raise = |cap: Option<NonZeroU32>| cap.map(|c| c.max(MIN));
        Self {
            download: raise(self.download),
            upload: raise(self.upload),
        }
    }
}

/// The engine's network settings.
///
/// Local service discovery (LAN multicast) is always off and is not a
/// setting (spike S3, finding 7). Whatever the settings, the engine
/// holds one UDP socket on every interface while it runs: see
/// [`crate::session`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent switches, each a setting the user sees"
)]
pub struct NetworkSettings {
    /// Incoming connections.
    pub listen: Listen,
    /// Ask the router to forward the listening port (`UPnP`). Off by
    /// default; ignored while [`Listen::Off`].
    pub upnp: bool,
    /// Find peers through the DHT. Off by default: a magnet link then
    /// needs a tracker or a peer to fetch its metadata.
    pub dht: bool,
    /// Ask the torrents' trackers for peers. On by default. Tests turn it
    /// off.
    pub trackers: bool,
    /// Connect to peers on this machine or the local network, and let
    /// them connect. Off by default: a torrent from a public feed must not
    /// make the engine probe the user's LAN through the peer addresses a
    /// tracker, the DHT or another peer hands out. See [`crate::session`]
    /// for what librqbit lets this cover.
    pub allow_lan: bool,
    /// Rate caps for every torrent together.
    pub rate_limits: RateLimits,
    /// When torrents stop seeding, unless they have limits of their own
    /// ([`crate::seeding`]).
    pub seeding: SeedLimits,
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            listen: Listen::Off,
            upnp: false,
            dht: false,
            trackers: true,
            allow_lan: false,
            rate_limits: RateLimits::default(),
            seeding: SeedLimits::DEFAULT,
        }
    }
}

impl NetworkSettings {
    /// Settings that keep everything on this machine: no DHT, no
    /// trackers, a listener on 127.0.0.1 at any free port, and peers on
    /// this machine allowed. For tests and local swarms.
    #[must_use]
    pub fn local_only() -> Self {
        Self {
            listen: Listen::On {
                address: IpAddr::V4(Ipv4Addr::LOCALHOST),
                ports: 0..=0,
            },
            upnp: false,
            dht: false,
            trackers: false,
            allow_lan: true,
            rate_limits: RateLimits::default(),
            seeding: SeedLimits::DEFAULT,
        }
    }

    /// Checks the settings.
    ///
    /// # Errors
    ///
    /// [`EngineError::Settings`] for an empty port range, or one that
    /// holds port 0 but is not `0..=0`. A rate cap below
    /// [`MIN_RATE_LIMIT`] is not an error: the engines raise it.
    pub fn check(&self) -> Result<(), EngineError> {
        if let Listen::On { ports, .. } = &self.listen
            && (ports.is_empty() || (*ports.start() == 0 && *ports != (0..=0)))
        {
            return Err(EngineError::Settings("listen ports"));
        }
        Ok(())
    }

    /// Whether going from these settings to `new` needs the session
    /// restarted: anything but the rate caps and the seeding limits,
    /// which apply live.
    #[must_use]
    pub fn needs_restart(&self, new: &Self) -> bool {
        let live = Self {
            rate_limits: self.rate_limits,
            seeding: self.seeding,
            ..new.clone()
        };
        live != *self
    }
}

/// Why an engine call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// The torrent or its fetched metadata was refused.
    Metainfo(MetainfoError),
    /// The engine cannot handle this torrent, as a v2-only one.
    Unsupported(&'static str),
    /// A magnet link with no way to find peers: no peers given, DHT off,
    /// and no trackers (or trackers off).
    NoPeerSource,
    /// The metadata did not arrive in time.
    MetadataTimeout,
    /// The wait was cancelled.
    Cancelled,
    /// What the engine fetched or parsed is not the torrent asked for.
    Mismatch(&'static str),
    /// The engine read the torrent's private flag (BEP 27) otherwise
    /// than it is, so it could not be trusted to keep a private torrent
    /// off DHT and peer exchange: the torrent was not added.
    PrivateMismatch,
    /// The torrent is already in the engine.
    AlreadyAdded,
    /// No such torrent in the engine.
    NotFound,
    /// The file selection is empty, or names a file that does not exist
    /// or is padding.
    InvalidSelection,
    /// Something is already where the torrent's folder must be created.
    FolderExists,
    /// The torrent is done seeding ([`TorrentState::Finished`]): it can
    /// only be removed, or reopened by files added ([`Engine::select`]).
    Finished,
    /// The call needs every selected file in, and some are not.
    NotComplete,
    /// The torrent is being moved to another root
    /// ([`TorrentState::Moving`]): try again once it is in place.
    Moving,
    /// The disk lacks room for the selected files plus
    /// [`FREE_SPACE_MARGIN`]; nothing was written.
    NoSpace {
        /// Bytes the selection needs, without the margin.
        needed: u64,
        /// Bytes free when it was checked.
        available: u64,
    },
    /// The engine root is not a folder of ours, closed to others, or the
    /// roots overlap.
    UnsafeRoot(&'static str),
    /// The engine was started without a root of this kind.
    NoRoot(RootKind),
    /// A folder or state file could not be read or written.
    Io(&'static str, std::io::ErrorKind),
    /// The settings are invalid.
    Settings(&'static str),
    /// The engine refused or failed the call, in its own words, as
    /// [`Failure::Engine`]: for the UI, never for logs.
    Engine(String),
    /// The engine panicked on this call; it was contained.
    Panicked,
    /// The engine was shut down.
    Stopped,
    /// A stream route could not be added to the loopback server.
    Route(RouteError),
    /// The file's first bytes are not a container the player is given
    /// ([`domain::media::sniff`]; ADR 0026, Q14).
    NotPlayable,
    /// The stream's bytes did not arrive in time.
    StreamTimeout,
    /// The stream was closed: its handle dropped, or its torrent removed.
    StreamClosed,
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Metainfo(e) => e.fmt(f),
            Self::Unsupported(what) => write!(f, "unsupported torrent: {what}"),
            Self::NoPeerSource => {
                f.write_str("no way to find peers: no trackers, DHT or known peers")
            }
            Self::MetadataTimeout => f.write_str("the torrent's metadata did not arrive in time"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Mismatch(what) => write!(f, "the engine's {what} does not match the torrent"),
            Self::PrivateMismatch => {
                f.write_str("the engine read the torrent's private flag otherwise than it is")
            }
            Self::AlreadyAdded => f.write_str("the torrent is already downloading"),
            Self::NotFound => f.write_str("no such download"),
            Self::InvalidSelection => f.write_str("invalid file selection"),
            Self::FolderExists => f.write_str("the download's folder already exists"),
            Self::Finished => f.write_str("the download is finished"),
            Self::NotComplete => f.write_str("the download is not complete"),
            Self::Moving => f.write_str("the download is being moved"),
            Self::NoSpace { needed, available } => write!(
                f,
                "not enough free space: {needed} bytes needed, {available} free, \
                 and {FREE_SPACE_MARGIN} must stay free"
            ),
            Self::UnsafeRoot(why) => write!(f, "unsafe download folder: {why}"),
            Self::NoRoot(kind) => write!(f, "no {kind} download folder"),
            Self::Io(what, kind) => write!(f, "could not {what}: {kind}"),
            Self::Settings(what) => write!(f, "invalid network setting: {what}"),
            Self::Engine(e) => write!(f, "engine error: {e}"),
            Self::Panicked => f.write_str("the engine failed unexpectedly"),
            Self::Stopped => f.write_str("the engine is stopped"),
            Self::Route(e) => e.fmt(f),
            Self::NotPlayable => f.write_str("the file is not a video the player is given"),
            Self::StreamTimeout => f.write_str("the stream's bytes did not arrive in time"),
            Self::StreamClosed => f.write_str("the stream is closed"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<MetainfoError> for EngineError {
    fn from(e: MetainfoError) -> Self {
        Self::Metainfo(e)
    }
}

/// A torrent engine.
pub trait Engine: Send + Sync {
    /// Fetches and validates a torrent's metadata without adding it or
    /// touching the disk: a .torrent is checked again against the
    /// engine's own reading of it, a magnet link's metadata is fetched
    /// from peers (the engine's `list_only`).
    ///
    /// # Errors
    ///
    /// [`EngineError::Metainfo`] when the metadata is refused,
    /// [`EngineError::NoPeerSource`], [`EngineError::MetadataTimeout`], [`EngineError::Cancelled`],
    /// [`EngineError::Unsupported`], [`EngineError::Mismatch`].
    fn inspect(&self, source: Source, options: &InspectOptions) -> Result<Metainfo, EngineError>;

    /// Adds a torrent in its own new folder, and starts it unless
    /// [`AddRequest::paused`]. The torrent is saved, so the next start
    /// resumes it.
    ///
    /// # Errors
    ///
    /// [`EngineError::AlreadyAdded`], [`EngineError::InvalidSelection`],
    /// [`EngineError::FolderExists`] when a folder of that name is
    /// already there, [`EngineError::NoSpace`], [`EngineError::Io`],
    /// [`EngineError::Engine`].
    fn add(&self, request: AddRequest) -> Result<InfoHash, EngineError>;

    /// Changes which files are downloaded.
    ///
    /// Files added to a torrent done seeding ([`TorrentState::Finished`]),
    /// as another episode of a cached batch, reopen it: no longer
    /// finished, after a restart included, it is started again from its
    /// folder, keeping what it has, to fetch them. Its seeding counts
    /// carry over, so it may finish again as soon as they are in. A
    /// selection that adds no file leaves a finished torrent as it is.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`], [`EngineError::Moving`],
    /// [`EngineError::InvalidSelection`], [`EngineError::NoSpace`] when
    /// the files added to the selection do not fit, [`EngineError::Engine`].
    fn select(&self, torrent: InfoHash, files: &[usize]) -> Result<(), EngineError>;

    /// Stops a torrent, keeping it.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`], [`EngineError::Moving`],
    /// [`EngineError::Engine`].
    fn pause(&self, torrent: InfoHash) -> Result<(), EngineError>;

    /// Starts a paused torrent.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`], [`EngineError::Finished`],
    /// [`EngineError::Moving`], [`EngineError::Engine`] (a failed torrent
    /// cannot be resumed; remove it).
    fn resume(&self, torrent: InfoHash) -> Result<(), EngineError>;

    /// Gives a torrent its own seeding limits, or with `None` puts it back
    /// on the engine's default. Applies from the next stats tick: a
    /// torrent already past the new limits finishes then.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`], [`EngineError::Finished`],
    /// [`EngineError::Moving`], [`EngineError::Io`] when the state cannot
    /// be saved.
    fn set_seeding(&self, torrent: InfoHash, limits: Option<SeedLimits>)
    -> Result<(), EngineError>;

    /// Stops a complete torrent's seeding now:
    /// [`TorrentState::Finished`] with [`SeedEnd::Stopped`]. A finished
    /// torrent is left as it is.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`], [`EngineError::NotComplete`] while
    /// files are still missing (or the torrent failed),
    /// [`EngineError::Moving`], [`EngineError::Io`], [`EngineError::Engine`].
    fn stop_seeding(&self, torrent: InfoHash) -> Result<(), EngineError>;

    /// Removes a torrent from the engine and from the saved state, and,
    /// with [`RemoveData::Delete`], its folder. A torrent the engine has
    /// is removed from the root it is in. One it no longer has is looked
    /// for only in `root`, the root the caller's records put it in: there
    /// its saved state is dropped and, with `Delete`, a folder an earlier
    /// run left behind is deleted. No other root is touched, so a
    /// library root's leftovers are never deleted for another root's
    /// torrent (ADR 0026).
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`] when there was nothing to remove,
    /// [`EngineError::Moving`] while it is being moved (nothing is
    /// touched), [`EngineError::Io`].
    fn remove(
        &self,
        torrent: InfoHash,
        data: RemoveData,
        root: RootKind,
    ) -> Result<(), EngineError>;

    /// Moves a torrent and its files to the root `to`, as "Keep" moves a
    /// cached episode into the anime root (ADR 0026), without fetching
    /// anything again. The files are renamed when both roots are on one
    /// file system; otherwise copied, each copy read back and compared,
    /// and only then the originals deleted. The torrent then goes on from
    /// its new folder as it was (seeding a complete one, paused if it
    /// was), once the engine has checked the pieces there. A finished
    /// torrent moves too, and stays finished.
    ///
    /// The move is journalled first: an engine stopped halfway (a crash,
    /// a power cut) finishes it or undoes it on its next start, so the
    /// torrent is always in exactly one root, whole. Moving to the root it
    /// is in does nothing.
    ///
    /// The copy holds up nothing else: while it runs, the torrent is
    /// [`TorrentState::Moving`], calls on it fail with
    /// [`EngineError::Moving`] (its streams wait, and find it again in its
    /// new folder), and every other call and torrent goes on as usual.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`]; [`EngineError::Moving`] while it is
    /// being moved already; [`EngineError::NoRoot`] without a root of
    /// `to`; [`EngineError::FolderExists`] when something is already
    /// where its folder goes; [`EngineError::NoSpace`] for a copy that
    /// does not fit; [`EngineError::Engine`] for a failed torrent, or what
    /// the engine failed with; [`EngineError::Io`], with the torrent left
    /// where it was.
    fn move_to(&self, torrent: InfoHash, to: RootKind) -> Result<(), EngineError>;

    /// Every torrent's numbers, now. Also a policy tick: seeding time is
    /// counted and the seeding limits applied ([`crate::seeding`]), as on
    /// every tick of the stream.
    fn stats(&self) -> Vec<Stats>;

    /// A stream of [`Engine::stats`] snapshots. Only the latest one is
    /// kept while the receiver is not read, so a slow reader never
    /// holds the engine back. Dropping the receiver ends the stream.
    fn subscribe(&self) -> async_channel::Receiver<Vec<Stats>>;

    /// The network settings in force.
    fn network(&self) -> NetworkSettings;

    /// Applies new network settings, rate caps raised to
    /// [`MIN_RATE_LIMIT`] ([`RateLimits::raised`]). Rate caps and seeding
    /// limits apply live; for anything else ([`NetworkSettings::needs_restart`]) the
    /// real engine restarts its session, and torrents resume from their
    /// saved state.
    ///
    /// # Errors
    ///
    /// [`EngineError::Settings`], or what restarting failed with.
    fn set_network(&self, settings: NetworkSettings) -> Result<(), EngineError>;

    /// Opens a stream of one selected file of a torrent: a route on the
    /// engine's loopback stream server, under a fresh 128-bit token
    /// ([`crate::stream`]), which the player reads by HTTP ranges. Works
    /// for a torrent in any root: the stream cache, or a library root
    /// for a batch still downloading. It does not resume a paused
    /// torrent: the caller does, when it means to fetch. A torrent done
    /// seeding ([`TorrentState::Finished`]) streams from its files.
    ///
    /// The engine fetches the file's head and tail first, for the
    /// container's index, then the pieces ahead of each read; a read
    /// waits for its piece, and every piece is checked against its hash
    /// before a byte of it is served. Dropping the handle removes the
    /// route, cuts off its responses in flight and drops their priority;
    /// so does [`Engine::remove`] on the torrent. See [`crate::streaming`].
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`]; [`EngineError::InvalidSelection`] when
    /// `file` is not a selected file; [`EngineError::Engine`] for a failed
    /// torrent; [`EngineError::Route`]; [`EngineError::Io`] when the
    /// server cannot start; [`EngineError::Stopped`].
    fn stream(&self, torrent: InfoHash, file: usize) -> Result<StreamHandle, EngineError>;

    /// Stops the engine: connections closed, sockets released, state
    /// saved. Every later call fails with [`EngineError::Stopped`].
    fn shutdown(&self);
}

/// Whether a magnet link has some way to find peers under `network`.
pub(crate) fn has_peer_source(
    magnet: &Magnet,
    network: &NetworkSettings,
    options: &InspectOptions,
) -> bool {
    !options.peers.is_empty() || network.dht || (network.trackers && !magnet.trackers().is_empty())
}

/// Checks that `metainfo` still says what its info dictionary says: its
/// fields are public, so a caller could have changed a path, a hash or a
/// tracker after validation. The trackers matter as much as the paths:
/// [`Metainfo::to_torrent`] hands every one of them to the engine, so a
/// tracker added by hand would skip the rules of
/// [`domain::magnet::check_tracker`] (no LAN addresses among them). Runs
/// before anything touches the disk. Read back as the engine's saved copy
/// is, since [`Metainfo::to_torrent`] does not keep `piece layers`: a
/// hybrid torrent with a file larger than a piece would fail otherwise.
pub(crate) fn revalidate(metainfo: &Metainfo) -> Result<(), EngineError> {
    let fresh = Metainfo::from_saved(&metainfo.to_torrent())?;
    if fresh.info_hashes != metainfo.info_hashes
        || fresh.files != metainfo.files
        || fresh.name != metainfo.name
        || fresh.piece_length != metainfo.piece_length
        || fresh.total_size != metainfo.total_size
        || fresh.multi_file != metainfo.multi_file
        || fresh.private != metainfo.private
        || fresh.trackers != metainfo.trackers
    {
        return Err(EngineError::Mismatch("metainfo"));
    }
    Ok(())
}

/// Checks a selection against the files: not empty, every index a file
/// that is not padding. Returns it sorted, without repeats.
pub(crate) fn check_selection(
    metainfo: &Metainfo,
    selected: &[usize],
) -> Result<Vec<usize>, EngineError> {
    let mut out: Vec<usize> = selected.to_vec();
    out.sort_unstable();
    out.dedup();
    if out.is_empty()
        || out
            .iter()
            .any(|&i| metainfo.files.get(i).is_none_or(|f| f.pad))
    {
        return Err(EngineError::InvalidSelection);
    }
    Ok(out)
}

/// The bytes `new` selects that `old` did not.
pub(crate) fn added_bytes(metainfo: &Metainfo, old: &[usize], new: &[usize]) -> u64 {
    let fresh: Vec<usize> = new.iter().copied().filter(|i| !old.contains(i)).collect();
    selected_bytes(metainfo, &fresh)
}

/// The total size of the selected files.
pub(crate) fn selected_bytes(metainfo: &Metainfo, selected: &[usize]) -> u64 {
    selected
        .iter()
        .filter_map(|&i| metainfo.files.get(i))
        .map(|f| f.length)
        .sum()
}

/// An engine message made fit for [`EngineError::Engine`] and
/// [`Failure::Engine`]: one line, no hidden characters, cut short.
pub(crate) fn engine_message(raw: &str) -> String {
    let mut line = domain::text::single_line(raw);
    if let Some((cut, _)) = line.char_indices().nth(domain::download::MAX_ERROR_LEN) {
        line.truncate(cut);
    }
    line
}
