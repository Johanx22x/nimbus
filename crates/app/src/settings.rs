// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The small settings store: a TOML file in the XDG config directory
//! (`~/.config/<binary>/settings.toml`). It holds UI preferences and the
//! window geometry only; the library lives in the storage crate's database.
//!
//! Unknown keys are ignored and missing ones take their defaults, so older
//! and newer versions can share the file. A file that does not parse is
//! left alone: the app runs with defaults and does not overwrite it.

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

use domain::product;
use platform::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use serde::{Deserialize, Serialize};

pub mod player;

pub use player::PlayerSettings;

/// Everything the store keeps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// UI language as a language tag (`en`, `es`), or `None` for the
    /// system's.
    pub language: Option<String>,
    /// Frame pacing.
    pub performance: Performance,
    /// The main window's last geometry.
    pub window: Option<WindowGeometry>,
    /// The library folders.
    pub library: LibrarySettings,
    /// Reader defaults.
    pub reader: ReaderSettings,
    /// The first-run step to show, while the first run is not finished.
    /// `None` once it is, and for files from before it existed.
    pub first_run: Option<FirstRunStep>,
    /// Whether the notice before the first download was answered (flow
    /// F5): it is shown once.
    pub download_notice_seen: bool,
    /// Which Home sections show, in which order.
    pub home: HomeSettings,
    /// What the reader remembers per work.
    pub reading: ReadingMemory,
    /// How the reader was left: kept for the next session.
    pub reader_layout: ReaderLayout,
    /// The sidebar's state.
    pub sidebar: SidebarSettings,
    /// How the download engine reaches the network.
    pub network: NetworkPrefs,
    /// What playing an episode that is not downloaded keeps, and how big
    /// the stream cache may grow (ADR 0026).
    pub stream_cache: StreamCacheSettings,
    /// Settings → Player.
    pub player: PlayerSettings,
}

/// What playing an episode that is not on disk keeps (ADR 0026): the
/// setting "When I play an episode that isn't downloaded".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayKeeps {
    /// It stays in the stream cache.
    #[default]
    Cache,
    /// It is saved to the library, as a download.
    Library,
    /// The user is asked at the end.
    Ask,
}

/// The stream cache's settings, saved as `[stream_cache]`. A value a
/// hand edit broke reads as its default, never as a broken file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamCacheSettings {
    /// What playing keeps.
    #[serde(deserialize_with = "lenient_play")]
    pub play: PlayKeeps,
    /// The cache's cap, GiB; held to [`CACHE_CAP_GIB`].
    #[serde(deserialize_with = "lenient_cap")]
    pub cap_gib: u32,
}

/// The stream cache caps accepted, GiB: at least one episode, at most a
/// large disk.
pub const CACHE_CAP_GIB: std::ops::RangeInclusive<u32> = 1..=4096;

impl Default for StreamCacheSettings {
    fn default() -> Self {
        Self {
            play: PlayKeeps::default(),
            cap_gib: 20,
        }
    }
}

impl StreamCacheSettings {
    /// The cap in bytes, held to [`CACHE_CAP_GIB`].
    #[must_use]
    pub fn cap_bytes(&self) -> u64 {
        let gib = self
            .cap_gib
            .clamp(*CACHE_CAP_GIB.start(), *CACHE_CAP_GIB.end());
        u64::from(gib) * 1024 * 1024 * 1024
    }
}

/// The stream cache's folder, `$XDG_CACHE_HOME/<product>/stream`: the
/// engine's alone, never a library folder (ADR 0026). `None` without a
/// home directory.
#[must_use]
pub fn stream_cache_root() -> Option<PathBuf> {
    platform::dirs::AppDirs::new(product::BINARY, product::NAME)
        .map(|dirs| dirs.cache.join("stream"))
}

/// A play choice; anything else reads as the default.
fn lenient_play<'de, D: serde::Deserializer<'de>>(d: D) -> Result<PlayKeeps, D::Error> {
    Ok(Lenient::deserialize(d)?.0.unwrap_or_default())
}

/// A cache cap; one that is not a number reads as the default.
fn lenient_cap<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(Lenient::deserialize(d)?
        .0
        .unwrap_or(StreamCacheSettings::default().cap_gib))
}

/// The download engine's network choices the user makes. Saved as
/// `[network]`; Settings → Network and downloads edits them (M2 plan,
/// PR 17). Each default is the engine's own safe one
/// ([`torrent::NetworkSettings::default`]); a value a hand edit broke
/// reads as its default, never as a broken file, but for the port
/// range, which is kept as saved ([`SavedPorts`]) for the user to see
/// and fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent switches, each a setting the user sees"
)]
pub struct NetworkPrefs {
    /// Connect to peers on this machine or the local network, and let
    /// them connect. Off by default: a torrent from a public feed must
    /// not make the engine probe the user's LAN.
    #[serde(deserialize_with = "lenient_off")]
    pub allow_lan: bool,
    /// Find peers through the DHT.
    #[serde(deserialize_with = "lenient_off")]
    pub dht: bool,
    /// Ask the torrents' trackers for peers.
    #[serde(deserialize_with = "lenient_on")]
    pub trackers: bool,
    /// Accept incoming connections, on every interface, at the first
    /// free port of [`NetworkPrefs::ports`].
    #[serde(deserialize_with = "lenient_off")]
    pub listen: bool,
    /// The ports to listen on, while [`NetworkPrefs::listen`], as saved:
    /// a broken range is kept as it is, never replaced unasked.
    pub ports: SavedPorts,
    /// Ask the router to forward the port (`UPnP`), while listening.
    #[serde(deserialize_with = "lenient_off")]
    pub upnp: bool,
    /// Receive cap for every download together, KiB/s; 0 is none.
    #[serde(deserialize_with = "lenient_rate")]
    pub download_kib: u32,
    /// Send cap, KiB/s; 0 is none.
    #[serde(deserialize_with = "lenient_rate")]
    pub upload_kib: u32,
    /// Stop seeding at this upload ratio, in hundredths; `None` is no
    /// ratio limit, 0 no seeding. Saved as a number (`1.5`) or `"none"`.
    #[serde(with = "seed_ratio")]
    pub seed_ratio: Option<u32>,
    /// Stop seeding after this many hours of it; `None` is no time
    /// limit, 0 no seeding. Saved as a number or `"none"`.
    #[serde(with = "seed_hours")]
    pub seed_hours: Option<u32>,
}

/// A port range, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortRange {
    /// The first port tried.
    pub from: u16,
    /// The last port tried.
    pub to: u16,
}

impl PortRange {
    /// The range used until the user picks one.
    pub const DEFAULT: Self = Self {
        from: 6881,
        to: 6889,
    };

    /// The lowest port listened on: those below need privileges the app
    /// does not have, so a listener there could never start.
    pub const MIN_PORT: u16 = 1024;

    /// Whether the engine can use it: no port below
    /// [`PortRange::MIN_PORT`], `from` up to `to`.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.from >= Self::MIN_PORT && self.from <= self.to
    }
}

impl Default for PortRange {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The listening ports as saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedPorts {
    /// Two ports, valid or not ([`PortRange::is_valid`]).
    Range(PortRange),
    /// What a hand edit left that is not two ports: each end the whole
    /// number it is (outside 0 to 65535), or `None` when it is not one
    /// or is missing. Saved back as it is, but for ends that are not
    /// numbers, which are left out.
    Unreadable {
        /// The first port, as saved.
        from: Option<i64>,
        /// The last port, as saved.
        to: Option<i64>,
    },
}

impl SavedPorts {
    /// The range the engine can use, if this is one.
    #[must_use]
    pub fn usable(self) -> Option<PortRange> {
        match self {
            Self::Range(range) if range.is_valid() => Some(range),
            _ => None,
        }
    }

    /// Both ends as saved, when they are whole numbers.
    #[must_use]
    pub fn ends(self) -> (Option<i64>, Option<i64>) {
        match self {
            Self::Range(range) => (Some(range.from.into()), Some(range.to.into())),
            Self::Unreadable { from, to } => (from, to),
        }
    }
}

impl Default for SavedPorts {
    fn default() -> Self {
        Self::Range(PortRange::DEFAULT)
    }
}

impl From<PortRange> for SavedPorts {
    fn from(range: PortRange) -> Self {
        Self::Range(range)
    }
}

/// The saved form of [`SavedPorts`]: a table of two whole numbers.
#[derive(Serialize)]
struct PortsTable {
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<i64>,
}

impl Serialize for SavedPorts {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let (from, to) = self.ends();
        PortsTable { from, to }.serialize(s)
    }
}

impl<'de> Deserialize<'de> for SavedPorts {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Ends {
            #[serde(default)]
            from: Option<Lenient<i64>>,
            #[serde(default)]
            to: Option<Lenient<i64>>,
        }
        let Some(ends) = Lenient::<Ends>::deserialize(d)?.0 else {
            return Ok(Self::Unreadable {
                from: None,
                to: None,
            });
        };
        let (from, to) = (ends.from.and_then(|e| e.0), ends.to.and_then(|e| e.0));
        let port = |v: Option<i64>| v.and_then(|v| u16::try_from(v).ok());
        Ok(match (port(from), port(to)) {
            (Some(from), Some(to)) => Self::Range(PortRange { from, to }),
            _ => Self::Unreadable { from, to },
        })
    }
}

/// The highest rate cap, KiB/s: the engine counts bytes per second in a
/// `u32`.
pub const MAX_RATE_KIB: u32 = u32::MAX / 1024;
/// The highest seeding ratio limit, in hundredths.
pub const MAX_SEED_RATIO: u32 = 100 * 100;
/// The longest seeding time limit, in hours: a year.
pub const MAX_SEED_HOURS: u32 = 24 * 365;

impl Default for NetworkPrefs {
    fn default() -> Self {
        let engine = torrent::NetworkSettings::default();
        let seeding = torrent::SeedLimits::DEFAULT;
        Self {
            allow_lan: engine.allow_lan,
            dht: engine.dht,
            trackers: engine.trackers,
            listen: false,
            ports: SavedPorts::default(),
            upnp: engine.upnp,
            download_kib: 0,
            upload_kib: 0,
            seed_ratio: seeding.ratio.map(torrent::Ratio::hundredths),
            seed_hours: seeding
                .time
                .map(|t| u32::try_from(t.as_secs() / 3600).unwrap_or(MAX_SEED_HOURS)),
        }
    }
}

/// Whether this system takes IPv6 sockets: asked once, by binding a
/// TCP socket to `[::]` on a port the system picks, then closing it.
fn ipv6_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE
        .get_or_init(|| std::net::TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, 0)).is_ok())
}

/// Where a listener binds: every interface, both families (`[::]`,
/// which the engine opens dual-stack) when the system has IPv6, else
/// every IPv4 interface.
#[must_use]
pub fn listen_address(ipv6: bool) -> std::net::IpAddr {
    if ipv6 {
        std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
    } else {
        std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
    }
}

impl NetworkPrefs {
    /// The engine's settings for these choices. A port range the engine
    /// cannot use, from a hand edit, gives the default range. A listener
    /// binds [`listen_address`] for this system.
    #[must_use]
    pub fn engine_settings(&self) -> torrent::NetworkSettings {
        self.engine_settings_with(ipv6_available())
    }

    /// [`Self::engine_settings`] on a system with IPv6 or without.
    #[must_use]
    pub fn engine_settings_with(&self, ipv6: bool) -> torrent::NetworkSettings {
        let ports = self.ports.usable().unwrap_or(PortRange::DEFAULT);
        let bytes = |kib: u32| kib.min(MAX_RATE_KIB) * 1024;
        torrent::NetworkSettings {
            listen: if self.listen {
                torrent::Listen::On {
                    address: listen_address(ipv6),
                    ports: ports.from..=ports.to,
                }
            } else {
                torrent::Listen::Off
            },
            upnp: self.listen && self.upnp,
            dht: self.dht,
            trackers: self.trackers,
            allow_lan: self.allow_lan,
            rate_limits: torrent::RateLimits::from_bytes_per_second(
                bytes(self.download_kib),
                bytes(self.upload_kib),
            ),
            seeding: torrent::SeedLimits {
                ratio: self
                    .seed_ratio
                    .map(|r| torrent::Ratio::from_hundredths(r.min(MAX_SEED_RATIO))),
                time: self
                    .seed_hours
                    .map(|h| Duration::from_secs(u64::from(h.min(MAX_SEED_HOURS)) * 3600)),
            },
        }
    }
}

/// A saved value, or `None` for one of another type, as a hand edit may
/// leave: one broken value must not make the whole file unreadable.
struct Lenient<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either<T> {
            Value(T),
            Other(serde::de::IgnoredAny),
        }
        Ok(Self(match Either::deserialize(d)? {
            Either::Value(v) => Some(v),
            Either::Other(_) => None,
        }))
    }
}

/// A switch that is off by default; anything but `true` or `false`
/// reads as off.
fn lenient_off<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Lenient::deserialize(d)?.0.unwrap_or(false))
}

/// A switch that is on by default; anything but `true` or `false` reads
/// as on.
fn lenient_on<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Lenient::deserialize(d)?.0.unwrap_or(true))
}

/// A rate cap as saved; anything but a whole number reads as no cap.
fn lenient_rate<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(match Stored::deserialize(d)? {
        Stored::Number(n) if n.is_finite() && n >= 0.0 => {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to the range first"
            )]
            let kib = n.min(f64::from(MAX_RATE_KIB)).round() as u32;
            kib
        }
        _ => 0,
    })
}

/// A number or a word, as a hand-edited limit may be; anything else is
/// kept as unreadable.
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Number(f64),
    Word(String),
    Other(serde::de::IgnoredAny),
}

/// The word that saves "no limit".
const NO_LIMIT: &str = "none";

/// A seeding limit read back: a number within `max` (scaled by
/// `scale`), or "none"; anything else is the default.
fn read_limit(stored: Stored, scale: f64, max: u32, default: Option<u32>) -> Option<u32> {
    match stored {
        Stored::Number(n) if n.is_finite() && n >= 0.0 => {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to the range first"
            )]
            let v = (n * scale).min(f64::from(max)).round() as u32;
            Some(v)
        }
        Stored::Word(w) if w == NO_LIMIT => None,
        _ => default,
    }
}

mod seed_ratio {
    use serde::{Deserialize as _, Deserializer, Serializer};

    use super::{MAX_SEED_RATIO, NO_LIMIT, NetworkPrefs, Stored, read_limit};

    #[allow(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's signature"
    )]
    pub fn serialize<S: Serializer>(v: &Option<u32>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(h) => s.serialize_f64(f64::from(*h) / 100.0),
            None => s.serialize_str(NO_LIMIT),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
        let default = NetworkPrefs::default().seed_ratio;
        Ok(read_limit(
            Stored::deserialize(d)?,
            100.0,
            MAX_SEED_RATIO,
            default,
        ))
    }
}

mod seed_hours {
    use serde::{Deserialize as _, Deserializer, Serializer};

    use super::{MAX_SEED_HOURS, NO_LIMIT, NetworkPrefs, Stored, read_limit};

    #[allow(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's signature"
    )]
    pub fn serialize<S: Serializer>(v: &Option<u32>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(h) => s.serialize_u32(*h),
            None => s.serialize_str(NO_LIMIT),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
        let default = NetworkPrefs::default().seed_hours;
        Ok(read_limit(
            Stored::deserialize(d)?,
            1.0,
            MAX_SEED_HOURS,
            default,
        ))
    }
}

/// The sidebar, as the user left it. Saved as `[sidebar]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarSettings {
    /// Folded to its rail of icons. Expanded by default; a window too
    /// narrow for the full sidebar shows the rail whatever this says.
    pub collapsed: bool,
}

/// How the reader lays a book out. The settings file names modes by
/// [`ReadingMode::key`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadingMode {
    /// One page at a time.
    #[default]
    Single,
    /// Two pages side by side.
    Spread,
    /// One vertical strip.
    Webtoon,
}

impl ReadingMode {
    /// Every mode.
    pub const ALL: [Self; 3] = [Self::Single, Self::Spread, Self::Webtoon];

    /// The mode's name in the settings file.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Spread => "spread",
            Self::Webtoon => "webtoon",
        }
    }

    /// The mode a name in the settings file stands for, if this version
    /// knows it.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }
}

/// The reader's memory: the layout mode last used for each work, by the
/// work's library id. Saved as `[reading.modes]`. Works not listed, or
/// listed with a mode this version does not know, open in the default of
/// [`ReaderSettings::mode`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadingMemory {
    /// Mode names by work id, both as strings: TOML keys are strings, and
    /// a name from a newer version must not break the file.
    pub modes: std::collections::BTreeMap<String, String>,
}

impl ReadingMemory {
    /// The mode `work` was last read in, if it was chosen for it and
    /// this version knows it.
    #[must_use]
    pub fn mode(&self, work: domain::ids::WorkId) -> Option<ReadingMode> {
        self.modes
            .get(&work.raw().to_string())
            .and_then(|k| ReadingMode::from_key(k))
    }

    /// Remembers `mode` for `work`: a choice made for the work outlives a
    /// later change of the default.
    pub fn set_mode(&mut self, work: domain::ids::WorkId, mode: ReadingMode) {
        self.modes
            .insert(work.raw().to_string(), mode.key().to_owned());
    }
}

/// How the user left the reader's layout, for the next session. Saved as
/// `[reader_layout]`; every value a hand edit broke reads as its default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderLayout {
    /// The fit last picked for each layout mode, by mode name
    /// ([`ReadingMode::key`]): `page`, `width`, `height` or `original`.
    /// Both are strings, so that a name from a newer version reads as the
    /// default rather than breaking the file. Modes not listed use
    /// [`ReaderSettings::fit`]; changing that default clears the list.
    pub fits: std::collections::BTreeMap<String, String>,
    /// The full reader hides its bars.
    #[serde(deserialize_with = "lenient_off")]
    pub immersive: bool,
    /// The docked reader's width in logical pixels, as last dragged;
    /// `None` for the default. The window narrows it as it must.
    #[serde(
        deserialize_with = "lenient_width",
        skip_serializing_if = "Option::is_none"
    )]
    pub dock_width: Option<f32>,
    /// The mini card's width in logical pixels; `None` for the default.
    #[serde(
        deserialize_with = "lenient_width",
        skip_serializing_if = "Option::is_none"
    )]
    pub mini_width: Option<f32>,
    /// The corner the mini card rests in: `top-left`, `top-right`,
    /// `bottom-left` or `bottom-right`; `None`, or a name this version
    /// does not know, for the default.
    #[serde(
        deserialize_with = "lenient_word",
        skip_serializing_if = "Option::is_none"
    )]
    pub mini_corner: Option<String>,
}

/// A word as saved; anything else reads as none.
fn lenient_word<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Stored::deserialize(d)? {
        Stored::Word(word) => Some(word),
        _ => None,
    })
}

/// A width in logical pixels as saved; anything but a positive number
/// reads as none.
fn lenient_width<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f32>, D::Error> {
    Ok(match Stored::deserialize(d)? {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped to a window's width first"
        )]
        Stored::Number(n) if n.is_finite() && n > 0.0 => Some(n.min(100_000.0) as f32),
        _ => None,
    })
}

/// A section of Home. The settings file names sections by
/// [`HomeSection::key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HomeSection {
    /// The Spotlight carousel.
    Spotlight,
    /// The next episode of each show being watched that is still airing,
    /// soonest first.
    Airing,
    /// Anime being watched that are not airing.
    AnimeInProgress,
    /// Manga being read.
    MangaInProgress,
    /// Seven days of episodes from the user's lists.
    ThisWeek,
    /// What is new in the library folders.
    RecentlyAdded,
    /// One row of what is trending on the tracker now.
    Trending,
}

impl HomeSection {
    /// Every section, in the default order.
    pub const ALL: [Self; 7] = [
        Self::Spotlight,
        Self::Airing,
        Self::AnimeInProgress,
        Self::MangaInProgress,
        Self::ThisWeek,
        Self::RecentlyAdded,
        Self::Trending,
    ];

    /// The section's name in the settings file.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Spotlight => "spotlight",
            Self::Airing => "airing",
            Self::AnimeInProgress => "anime_in_progress",
            Self::MangaInProgress => "manga_in_progress",
            Self::ThisWeek => "this_week",
            Self::RecentlyAdded => "recently_added",
            Self::Trending => "trending",
        }
    }

    /// The section a name in the settings file stands for, if this
    /// version knows it.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// Whether the section shows until the user hides it. "This week"
    /// starts hidden: "Airing" carries its countdowns.
    #[must_use]
    pub fn shown_by_default(self) -> bool {
        self != Self::ThisWeek
    }
}

/// Home's layout, by section name. A section missing from `order` goes
/// right after the section before it in the default order, so a section
/// added later shows up where it belongs without a migration; names this
/// version does not know are kept as they are, so a newer version finds
/// its sections where it left them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeSettings {
    /// Section names in the order the user put them.
    pub order: Vec<String>,
    /// Names of the sections the user hid.
    pub hidden: Vec<String>,
    /// Names of the sections hidden by default that the user showed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<String>,
}

impl HomeSettings {
    /// Every known section once, in display order, with whether it shows.
    #[must_use]
    pub fn layout(&self) -> Vec<(HomeSection, bool)> {
        let mut out: Vec<HomeSection> = Vec::new();
        for s in self.order.iter().filter_map(|k| HomeSection::from_key(k)) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        for (at, s) in HomeSection::ALL.into_iter().enumerate() {
            if out.contains(&s) {
                continue;
            }
            // Right after the section before it by default, which is
            // placed by now; the first one goes first.
            let after = at
                .checked_sub(1)
                .and_then(|p| out.iter().position(|o| *o == HomeSection::ALL[p]))
                .map_or(0, |p| p + 1);
            out.insert(after, s);
        }
        out.into_iter().map(|s| (s, self.is_shown(s))).collect()
    }

    fn is_shown(&self, section: HomeSection) -> bool {
        let key = section.key();
        if self.hidden.iter().any(|h| h == key) {
            return false;
        }
        section.shown_by_default() || self.shown.iter().any(|h| h == key)
    }

    /// Shows a hidden section, or hides a shown one.
    pub fn toggle(&mut self, section: HomeSection) {
        let key = section.key();
        if self.is_shown(section) {
            self.shown.retain(|h| h != key);
            if section.shown_by_default() {
                self.hidden.push(key.to_owned());
            }
        } else {
            self.hidden.retain(|h| h != key);
            if !section.shown_by_default() {
                self.shown.push(key.to_owned());
            }
        }
    }

    /// Moves `section` one place up (`by` -1) or down (`by` 1) among the
    /// known sections, if it can. Unknown names keep their places.
    pub fn shift(&mut self, section: HomeSection, by: isize) {
        let mut known: Vec<HomeSection> = self.layout().into_iter().map(|(s, _)| s).collect();
        let Some(at) = known.iter().position(|s| *s == section) else {
            return;
        };
        let Some(to) = at.checked_add_signed(by).filter(|to| *to < known.len()) else {
            return;
        };
        known.swap(at, to);
        // Known names fill the slots known names held; unknown ones stay.
        let mut next = known.into_iter();
        let mut order: Vec<String> = Vec::new();
        for key in &self.order {
            if HomeSection::from_key(key).is_some() {
                if let Some(s) = next.next() {
                    order.push(s.key().to_owned());
                }
            } else if !order.contains(key) {
                order.push(key.clone());
            }
        }
        order.extend(next.map(|s| s.key().to_owned()));
        self.order = order;
    }
}

/// The steps of the first run, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirstRunStep {
    /// What the app is.
    #[default]
    Welcome,
    /// Add library folders.
    Folders,
    /// Connect the tracker, or skip it.
    Tracker,
    /// Ready.
    Done,
}

impl FirstRunStep {
    /// The step after this one; `None` after the last.
    #[must_use]
    pub fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::Folders),
            Self::Folders => Some(Self::Tracker),
            Self::Tracker => Some(Self::Done),
            Self::Done => None,
        }
    }

    /// The step before this one; `None` before the first.
    #[must_use]
    pub fn previous(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::Folders => Some(Self::Welcome),
            Self::Tracker => Some(Self::Folders),
            Self::Done => Some(Self::Tracker),
        }
    }
}

/// How the reader lays pages out by default, for books that do not say
/// their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderSettings {
    /// Page layout.
    pub mode: ReadMode,
    /// Right to left page order, the way most manga reads.
    pub rtl: bool,
    /// How a page fits the view.
    pub fit: PageFit,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self {
            mode: ReadMode::default(),
            rtl: true,
            fit: PageFit::default(),
        }
    }
}

/// Page layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode {
    /// One page at a time.
    #[default]
    Single,
    /// Two pages side by side.
    Spread,
    /// One long vertical strip.
    Webtoon,
}

/// How a page fits the view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageFit {
    /// The whole page is visible.
    #[default]
    Page,
    /// The page fills the width.
    Width,
    /// The page fills the height.
    Height,
}

/// The library folders, scanned at start. The settings screen and the
/// first run edit them; relative paths are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySettings {
    /// Absolute paths of the folders.
    pub folders: Vec<PathBuf>,
    /// The managed folder downloaded manga goes to (ADR 0020), absolute;
    /// `None`, or a relative path, means `~/Manga`. The engine keeps its
    /// own files in `.engine` inside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloads_folder: Option<PathBuf>,
    /// The managed folder downloaded anime goes to (ADR 0020), absolute;
    /// `None`, or a relative path, means `~/Anime`. The engine keeps its
    /// own files in `.engine` inside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anime_downloads_folder: Option<PathBuf>,
}

impl LibrarySettings {
    /// The managed downloads folder, or `None` without a home directory.
    #[must_use]
    pub fn downloads_folder(&self) -> Option<PathBuf> {
        match &self.downloads_folder {
            Some(path) if path.is_absolute() => Some(path.clone()),
            _ => directories::UserDirs::new().map(|dirs| dirs.home_dir().join("Manga")),
        }
    }

    /// The download engine's root inside the downloads folder (ADR 0020).
    #[must_use]
    pub fn engine_root(&self) -> Option<PathBuf> {
        self.downloads_folder().map(|folder| folder.join(".engine"))
    }

    /// The anime folder: `library.anime_downloads_folder` if absolute,
    /// else `~/Anime` (ADR 0020), or `None` without a home directory. It
    /// is scanned with the library folders whenever it is there, and
    /// holds the engine's anime root.
    #[must_use]
    pub fn anime_downloads_folder(&self) -> Option<PathBuf> {
        match &self.anime_downloads_folder {
            Some(path) if path.is_absolute() => Some(path.clone()),
            _ => directories::UserDirs::new().map(|dirs| dirs.home_dir().join("Anime")),
        }
    }

    /// The download engine's anime root inside the anime downloads
    /// folder (ADR 0020).
    #[must_use]
    pub fn anime_engine_root(&self) -> Option<PathBuf> {
        self.anime_downloads_folder()
            .map(|folder| folder.join(".engine"))
    }
}

/// Frame pacing. The embedded player will lift the unfocused-window cap
/// while video plays (spike S1, finding 1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Performance {
    /// Minimum frame interval of an unfocused window, in milliseconds.
    /// Absent means GPUI's default (about 30 fps); 0 means no cap. Other
    /// values are clamped to [`INACTIVE_FRAME_MS`].
    pub inactive_frame_interval_ms: Option<u32>,
}

/// The unfocused-window frame caps accepted, in milliseconds: from 250 fps,
/// faster than common displays, down to one frame a second, so a typo
/// cannot leave an unfocused window that never redraws.
pub const INACTIVE_FRAME_MS: std::ops::RangeInclusive<u32> = 4..=1000;

/// A window's size and position in logical pixels. Wayland does not let
/// clients place windows, so the position only applies on X11.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
    /// Whether the window was maximized; the size is then the restore size.
    #[serde(default)]
    pub maximized: bool,
}

/// Sizes outside this range are ignored, so a broken file cannot open an
/// invisible or huge window.
const MIN_SIDE: f32 = 320.0;
const MAX_SIDE: f32 = 16_384.0;

impl WindowGeometry {
    /// Whether the geometry is plausible enough to restore.
    #[must_use]
    pub fn is_sane(&self) -> bool {
        let side = |v: f32| v.is_finite() && (MIN_SIDE..=MAX_SIDE).contains(&v);
        let coordinate = |v: f32| v.is_finite() && v.abs() <= MAX_SIDE * 4.0;
        side(self.width) && side(self.height) && coordinate(self.x) && coordinate(self.y)
    }
}

impl Settings {
    /// The unfocused-window frame cap to open windows with.
    #[must_use]
    pub fn inactive_frame_interval(&self, gpui_default: Option<Duration>) -> Option<Duration> {
        match self.performance.inactive_frame_interval_ms {
            None => gpui_default,
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(u64::from(
                ms.clamp(*INACTIVE_FRAME_MS.start(), *INACTIVE_FRAME_MS.end()),
            ))),
        }
    }

    /// The saved window geometry, if it is worth restoring.
    #[must_use]
    pub fn window(&self) -> Option<WindowGeometry> {
        self.window.filter(WindowGeometry::is_sane)
    }
}

/// The settings and the file they came from.
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    settings: Settings,
    /// False when the file exists but did not parse: never overwrite it.
    writable: bool,
}

impl SettingsStore {
    /// `~/.config/<binary>/settings.toml`, or `None` without a home.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        platform::dirs::AppDirs::new(product::BINARY, product::NAME)
            .map(|dirs| dirs.config.join("settings.toml"))
    }

    /// Defaults that are never saved, for a session without a home
    /// directory.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            path: PathBuf::new(),
            settings: Settings::default(),
            writable: false,
        }
    }

    /// Reads the file at `path`. A missing file gives the defaults, and
    /// starts the first run.
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let (settings, writable) = match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str(&text) {
                Ok(settings) => (settings, true),
                Err(err) => {
                    tracing::warn!(
                        "{} does not parse, using defaults and leaving it untouched: {err}",
                        path.display()
                    );
                    (Settings::default(), false)
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => (
                Settings {
                    first_run: Some(FirstRunStep::Welcome),
                    ..Settings::default()
                },
                true,
            ),
            Err(err) => {
                tracing::warn!("cannot read {}: {err}", path.display());
                (Settings::default(), false)
            }
        };
        Self {
            path,
            settings,
            writable,
        }
    }

    /// The current settings.
    #[must_use]
    pub fn get(&self) -> &Settings {
        &self.settings
    }

    /// Changes the settings in memory; call [`SettingsStore::save`] after.
    pub fn update(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the file atomically: a temporary file in the same directory,
    /// flushed to disk, then a rename. Does nothing if the file on disk
    /// did not parse. The file is private (0600), as is a folder created
    /// for it (0700): it lists the library folders and what was read.
    ///
    /// # Errors
    ///
    /// Fails if the directory or the file cannot be written.
    pub fn save(&self) -> io::Result<()> {
        if !self.writable {
            return Ok(());
        }
        let text = toml::to_string_pretty(&self.settings).map_err(io::Error::other)?;
        let dir = self.path.parent().unwrap_or(Path::new("."));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let tmp = self.path.with_extension("toml.tmp");
        // A leftover from a crash is replaced, never written through.
        match fs::remove_file(&tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, &self.path)?;
        // The rename itself lasts only once the folder is on disk.
        platform::fs::sync_dir(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saves under `mask` as the process umask, restoring it after; the
    /// modes asked for must come out whatever the umask lets through.
    #[cfg(unix)]
    fn save_under_umask(mask: u32) {
        use rustix::fs::Mode;
        use std::os::unix::fs::PermissionsExt as _;
        let before = rustix::process::umask(Mode::from_raw_mode(mask));
        let result = std::panic::catch_unwind(|| {
            let dir = tempfile::tempdir().unwrap();
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;

            // A stale temporary file from a crash, readable by anyone.
            let path = dir.path().join("made").join("settings.toml");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let tmp = path.with_extension("toml.tmp");
            fs::write(&tmp, "stale").unwrap();
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).unwrap();
            SettingsStore::load(path.clone()).save().unwrap();
            assert_eq!(mode(&path), 0o600, "umask {mask:o}");
            assert!(!tmp.exists());

            let fresh = dir.path().join("new").join("deeper").join("settings.toml");
            SettingsStore::load(fresh.clone()).save().unwrap();
            assert_eq!(mode(&fresh), 0o600, "umask {mask:o}");
            for folder in [fresh.parent().unwrap(), &dir.path().join("new")] {
                assert_eq!(mode(folder), 0o700, "umask {mask:o}: {folder:?}");
            }
        });
        rustix::process::umask(before);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_file_and_the_folders_made_for_it_are_private_under_any_umask() {
        // 000 lets everything through; 077 is the usual private one.
        for mask in [0o000, 0o077] {
            save_under_umask(mask);
        }
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.toml");
        let mut store = SettingsStore::load(path.clone());
        assert_eq!(
            store.get(),
            &Settings {
                first_run: Some(FirstRunStep::Welcome),
                ..Settings::default()
            }
        );
        store.update(|s| {
            s.language = Some("es".into());
            s.library.folders = vec![PathBuf::from("/srv/books")];
            s.reader = ReaderSettings {
                mode: ReadMode::Webtoon,
                rtl: true,
                fit: PageFit::Width,
            };
            s.window = Some(WindowGeometry {
                x: 10.0,
                y: 20.0,
                width: 1200.0,
                height: 800.0,
                maximized: true,
            });
        });
        store.save().unwrap();
        assert_eq!(SettingsStore::load(path).get(), store.get());
    }

    #[test]
    fn only_a_missing_file_starts_the_first_run_and_its_step_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut store = SettingsStore::load(path.clone());
        assert_eq!(store.get().first_run, Some(FirstRunStep::Welcome));
        store.update(|s| s.first_run = Some(FirstRunStep::Tracker));
        store.save().unwrap();
        assert_eq!(
            SettingsStore::load(path.clone()).get().first_run,
            Some(FirstRunStep::Tracker),
            "a restart resumes at the saved step"
        );
        store.update(|s| s.first_run = None);
        store.save().unwrap();
        assert_eq!(SettingsStore::load(path.clone()).get().first_run, None);

        // A file from before the first run existed: the app is set up.
        fs::write(&path, "language = \"en\"\n").unwrap();
        assert_eq!(SettingsStore::load(path).get().first_run, None);
        assert_eq!(SettingsStore::memory().get().first_run, None);
    }

    #[test]
    fn the_sidebar_starts_expanded_and_keeps_its_fold() {
        assert!(
            !Settings::default().sidebar.collapsed,
            "expanded by default"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        // A file from before the setting existed.
        fs::write(&path, "language = \"en\"\n").unwrap();
        let mut store = SettingsStore::load(path.clone());
        assert!(!store.get().sidebar.collapsed);
        store.update(|s| s.sidebar.collapsed = true);
        store.save().unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[sidebar]\ncollapsed = true"), "{saved}");
        assert!(SettingsStore::load(path).get().sidebar.collapsed);
    }

    #[test]
    fn first_run_steps_go_in_order() {
        let mut step = FirstRunStep::default();
        let mut seen = vec![step];
        while let Some(next) = step.next() {
            assert_eq!(next.previous(), Some(step));
            seen.push(next);
            step = next;
        }
        assert_eq!(
            seen,
            [
                FirstRunStep::Welcome,
                FirstRunStep::Folders,
                FirstRunStep::Tracker,
                FirstRunStep::Done
            ]
        );
    }

    #[test]
    fn unknown_keys_are_ignored_and_missing_ones_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(
            &path,
            "future_key = 1\n[scrolling]\nold = true\n[performance]\ninactive_frame_interval_ms = 5\n",
        )
        .unwrap();
        let store = SettingsStore::load(path);
        assert_eq!(store.get().performance.inactive_frame_interval_ms, Some(5));
        assert_eq!(store.get().language, None);
    }

    #[test]
    fn lan_peers_stay_off_unless_the_file_turns_them_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "language = \"en\"\n").unwrap();
        let store = SettingsStore::load(path.clone());
        assert!(!store.get().network.allow_lan);
        assert!(!store.get().network.engine_settings().allow_lan);
        assert_eq!(
            store.get().network.engine_settings(),
            torrent::NetworkSettings::default()
        );

        fs::write(&path, "[network]\nallow_lan = true\n").unwrap();
        let mut store = SettingsStore::load(path.clone());
        let engine = store.get().network.engine_settings();
        assert!(engine.allow_lan);
        assert_eq!(
            engine.listen,
            torrent::Listen::Off,
            "only the LAN switch moves"
        );
        assert!(!engine.dht && !engine.upnp);

        store.update(|s| s.network.allow_lan = false);
        store.save().unwrap();
        assert!(!SettingsStore::load(path).get().network.allow_lan);
    }

    #[test]
    fn network_choices_round_trip_and_default_to_the_engines() {
        let defaults = NetworkPrefs::default().engine_settings();
        assert_eq!(defaults, torrent::NetworkSettings::default());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut store = SettingsStore::load(path.clone());
        let chosen = NetworkPrefs {
            allow_lan: true,
            dht: true,
            trackers: false,
            listen: true,
            ports: PortRange {
                from: 50_000,
                to: 50_010,
            }
            .into(),
            upnp: true,
            download_kib: 2048,
            upload_kib: 4,
            seed_ratio: Some(150),
            seed_hours: None,
        };
        store.update(|s| s.network = chosen);
        store.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("seed_ratio = 1.5"), "{text}");
        assert!(text.contains("seed_hours = \"none\""), "{text}");
        assert_eq!(SettingsStore::load(path.clone()).get().network, chosen);

        let engine = chosen.engine_settings_with(true);
        assert_eq!(
            engine.listen,
            torrent::Listen::On {
                address: std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
                ports: 50_000..=50_010,
            },
            "both families where the system has IPv6"
        );
        assert_eq!(
            chosen.engine_settings_with(false).listen,
            torrent::Listen::On {
                address: std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
                ports: 50_000..=50_010,
            }
        );
        assert_eq!(
            chosen.engine_settings(),
            chosen.engine_settings_with(ipv6_available())
        );
        assert!(engine.upnp && engine.dht && !engine.trackers && engine.allow_lan);
        assert_eq!(
            engine.rate_limits,
            torrent::RateLimits::from_bytes_per_second(2048 * 1024, 4096)
        );
        assert_eq!(
            engine.seeding,
            torrent::SeedLimits {
                ratio: Some(torrent::Ratio::from_hundredths(150)),
                time: None,
            }
        );
        let quiet = NetworkPrefs {
            listen: false,
            ..chosen
        };
        assert!(!quiet.engine_settings().upnp, "no UPnP without a listener");
    }

    #[test]
    fn broken_network_values_read_as_their_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(
            &path,
            "language = \"en\"\n[network]\ndownload_kib = -5\nupload_kib = \"fast\"\n\
             seed_ratio = \"lots\"\nseed_hours = -1\nports = { from = 9000, to = 10 }\n",
        )
        .unwrap();
        let store = SettingsStore::load(path);
        assert_eq!(
            store.get().language.as_deref(),
            Some("en"),
            "the file parsed"
        );
        let network = store.get().network;
        assert_eq!((network.download_kib, network.upload_kib), (0, 0));
        assert_eq!(network.seed_ratio, NetworkPrefs::default().seed_ratio);
        assert_eq!(network.seed_hours, NetworkPrefs::default().seed_hours);
        let engine = NetworkPrefs {
            listen: true,
            ..network
        }
        .engine_settings();
        engine.check().expect("a range the engine takes");
    }

    #[test]
    fn broken_switches_and_ports_keep_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let unreadable = |from, to| SavedPorts::Unreadable { from, to };
        for (network, ports) in [
            (
                "listen = \"yes\"\ndht = 1\ntrackers = [true]\nupnp = { on = true }\nallow_lan = \"no\"\n",
                SavedPorts::default(),
            ),
            (
                "ports = { from = 70000, to = 6889 }\n",
                unreadable(Some(70_000), Some(6889)),
            ),
            (
                "ports = { from = -1, to = \"high\" }\n",
                unreadable(Some(-1), None),
            ),
            ("ports = { from = 7000 }\n", unreadable(Some(7000), None)),
            ("ports = 6881\n", unreadable(None, None)),
        ] {
            fs::write(&path, format!("language = \"en\"\n[network]\n{network}")).unwrap();
            let mut store = SettingsStore::load(path.clone());
            assert_eq!(
                store.get().language.as_deref(),
                Some("en"),
                "the file parsed: {network}"
            );
            let expected = NetworkPrefs {
                ports,
                ..NetworkPrefs::default()
            };
            assert_eq!(store.get().network, expected, "{network}");
            // Kept as it is, not replaced by the default, when the file
            // is written again for another change.
            store.update(|s| s.network.dht = true);
            store.save().unwrap();
            assert_eq!(
                SettingsStore::load(path.clone()).get().network.ports,
                ports,
                "{network}"
            );
            // The engine listens on the default range meanwhile.
            let engine = NetworkPrefs {
                listen: true,
                ports,
                ..NetworkPrefs::default()
            }
            .engine_settings();
            assert!(matches!(
                engine.listen,
                torrent::Listen::On { ref ports, .. } if *ports == (6881..=6889)
            ));
        }
    }

    #[test]
    fn ports_below_1024_are_not_used() {
        let low = NetworkPrefs {
            listen: true,
            ports: PortRange { from: 80, to: 90 }.into(),
            ..NetworkPrefs::default()
        };
        assert_eq!(low.ports.usable(), None);
        assert!(matches!(
            low.engine_settings().listen,
            torrent::Listen::On { ref ports, .. } if *ports == (6881..=6889)
        ));
        assert!(
            PortRange {
                from: 1024,
                to: 1024
            }
            .is_valid()
        );
    }

    #[test]
    fn the_engine_lives_in_the_downloads_folder() {
        let library = LibrarySettings {
            folders: Vec::new(),
            downloads_folder: Some(crate::test_paths::abs("/srv/books")),
            anime_downloads_folder: Some(crate::test_paths::abs("/srv/shows")),
        };
        assert_eq!(
            library.anime_engine_root(),
            Some(crate::test_paths::abs("/srv/shows/.engine"))
        );
        assert_eq!(
            library.engine_root(),
            Some(crate::test_paths::abs("/srv/books/.engine"))
        );
        let relative = LibrarySettings {
            folders: Vec::new(),
            downloads_folder: Some(PathBuf::from("books")),
            anime_downloads_folder: Some(PathBuf::from("shows")),
        };
        if let Some(root) = relative.engine_root() {
            assert!(root.is_absolute(), "{root:?}");
            assert!(root.ends_with("Manga/.engine"), "{root:?}");
        }
        if let Some(root) = relative.anime_engine_root() {
            assert!(root.is_absolute(), "{root:?}");
            assert!(root.ends_with("Anime/.engine"), "{root:?}");
        }
    }

    #[test]
    fn the_stream_cache_settings_read_safely() {
        let read = |text: &str| -> StreamCacheSettings {
            toml::from_str::<Settings>(text)
                .expect("parses")
                .stream_cache
        };
        assert_eq!(read(""), StreamCacheSettings::default());
        assert_eq!(read("").cap_bytes(), 20 * 1024 * 1024 * 1024);
        let chosen = read("[stream_cache]\nplay = \"ask\"\ncap_gib = 50\n");
        assert_eq!(chosen.play, PlayKeeps::Ask);
        assert_eq!(chosen.cap_bytes(), 50 * 1024 * 1024 * 1024);
        // Broken values read as their defaults; caps are held in range.
        let broken = read("[stream_cache]\nplay = \"never\"\ncap_gib = \"lots\"\n");
        assert_eq!(broken, StreamCacheSettings::default());
        assert_eq!(
            read("[stream_cache]\ncap_gib = 0\n").cap_bytes(),
            1024 * 1024 * 1024
        );
        assert_eq!(
            read("[stream_cache]\ncap_gib = 99999\n").cap_bytes(),
            4096 * 1024 * 1024 * 1024
        );
        // Saved and read back the same.
        let text = toml::to_string(&Settings {
            stream_cache: chosen,
            ..Settings::default()
        })
        .expect("serialises");
        assert_eq!(read(&text), chosen);
        if let Some(root) = stream_cache_root() {
            // `~/.cache/<binary>`, or `%LOCALAPPDATA%\<name>\cache`.
            #[cfg(unix)]
            let tail = format!("{}/stream", product::BINARY);
            #[cfg(not(unix))]
            let tail = format!("{}/cache/stream", product::NAME);
            assert!(root.ends_with(tail), "{root:?}");
        }
    }

    #[test]
    fn a_stray_tracker_section_parses_and_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "language = \"es\"\n\n[tracker]\nsigned_out = true\n").unwrap();
        let store = SettingsStore::load(path.clone());
        assert_eq!(
            store.get().language.as_deref(),
            Some("es"),
            "the rest of the file is read, not replaced by defaults"
        );
        store.save().unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(
            !saved.contains("signed_out"),
            "and not written back: {saved}"
        );
    }

    #[test]
    fn a_broken_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "this is = = not toml").unwrap();
        let mut store = SettingsStore::load(path.clone());
        store.update(|s| s.language = Some("en".into()));
        store.save().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "this is = = not toml");
    }

    #[test]
    fn home_sections_keep_their_order_and_new_ones_follow() {
        use HomeSection::{
            Airing, AnimeInProgress, MangaInProgress, RecentlyAdded, Spotlight, ThisWeek, Trending,
        };
        let mut home: HomeSettings =
            toml::from_str("order = [\"recently_added\", \"from_the_future\"]\n").unwrap();
        assert_eq!(
            home.layout(),
            [
                (Spotlight, true),
                (Airing, true),
                (AnimeInProgress, true),
                (MangaInProgress, true),
                (ThisWeek, false),
                (RecentlyAdded, true),
                (Trending, true)
            ]
        );
        home.toggle(Spotlight);
        home.shift(RecentlyAdded, -1);
        home.shift(RecentlyAdded, -1);
        let order: Vec<_> = home.layout().into_iter().collect();
        assert_eq!(
            order,
            [
                (Spotlight, false),
                (Airing, true),
                (AnimeInProgress, true),
                (RecentlyAdded, true),
                (MangaInProgress, true),
                (ThisWeek, false),
                (Trending, true)
            ]
        );
        home.toggle(Spotlight);
        home.toggle(ThisWeek);
        assert!(home.layout().iter().all(|(_, shown)| *shown));
    }

    #[test]
    fn a_saved_layout_gets_the_new_sections_after_the_spotlight() {
        use HomeSection::{
            Airing, AnimeInProgress, MangaInProgress, RecentlyAdded, Spotlight, ThisWeek, Trending,
        };
        // What an earlier version wrote: the four sections it knew.
        let text = "order = [\"recently_added\", \"spotlight\", \"this_week\", \"trending\"]\n";
        let home: HomeSettings = toml::from_str(text).unwrap();
        assert_eq!(
            home.layout(),
            [
                (RecentlyAdded, true),
                (Spotlight, true),
                (Airing, true),
                (AnimeInProgress, true),
                (MangaInProgress, true),
                (ThisWeek, false),
                (Trending, true)
            ],
            "the user's order kept, the new ones shown, This week hidden"
        );
    }

    #[test]
    fn this_week_starts_hidden_and_shows_with_one_toggle() {
        let mut home = HomeSettings::default();
        let week = |h: &HomeSettings| {
            h.layout()
                .into_iter()
                .find(|(s, _)| *s == HomeSection::ThisWeek)
                .unwrap()
                .1
        };
        assert!(!week(&home));
        home.toggle(HomeSection::ThisWeek);
        assert!(week(&home));
        let back: HomeSettings = toml::from_str(&toml::to_string(&home).unwrap()).unwrap();
        assert!(week(&back), "saved");
        home.toggle(HomeSection::ThisWeek);
        assert!(!week(&home));
        assert_eq!(home, HomeSettings::default());
    }

    #[test]
    fn a_duplicated_hidden_section_shows_again_with_one_toggle() {
        let mut home: HomeSettings =
            toml::from_str("hidden = [\"spotlight\", \"spotlight\"]\n").unwrap();
        assert!(!home.layout()[0].1);
        home.toggle(HomeSection::Spotlight);
        assert!(home.layout()[0].1);
    }

    #[test]
    fn unknown_sections_survive_edits_and_the_file() {
        let text = "order = [\"from_the_future\", \"this_week\"]\nhidden = [\"also_new\"]\n";
        let mut home: HomeSettings = toml::from_str(text).unwrap();
        home.shift(HomeSection::ThisWeek, 1);
        home.toggle(HomeSection::RecentlyAdded);
        let saved = toml::to_string(&home).unwrap();
        let back: HomeSettings = toml::from_str(&saved).unwrap();
        assert_eq!(back.order[0], "from_the_future");
        assert!(back.hidden.contains(&"also_new".to_owned()));
        let shown: Vec<_> = back.layout().into_iter().map(|(_, s)| s).collect();
        assert_eq!(shown, [true, true, true, true, false, false, true]);
    }

    #[test]
    fn the_inactive_frame_cap_defaults_to_gpui() {
        let gpui = Some(Duration::from_micros(33_333));
        let mut settings = Settings::default();
        assert_eq!(settings.inactive_frame_interval(gpui), gpui);
        settings.performance.inactive_frame_interval_ms = Some(0);
        assert_eq!(settings.inactive_frame_interval(gpui), None);
        settings.performance.inactive_frame_interval_ms = Some(8);
        assert_eq!(
            settings.inactive_frame_interval(gpui),
            Some(Duration::from_millis(8))
        );
    }

    #[test]
    fn the_inactive_frame_cap_is_clamped() {
        let cap = |ms| {
            let mut settings = Settings::default();
            settings.performance.inactive_frame_interval_ms = Some(ms);
            settings.inactive_frame_interval(None)
        };
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(cap(1), ms(4));
        assert_eq!(cap(4), ms(4));
        assert_eq!(cap(1000), ms(1000));
        // A huge value would mean an unfocused window never redraws.
        assert_eq!(cap(1001), ms(1000));
        assert_eq!(cap(u32::MAX), ms(1000));
    }

    #[test]
    fn implausible_window_geometry_is_not_restored() {
        let mut settings = Settings {
            window: Some(WindowGeometry {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 800.0,
                maximized: false,
            }),
            ..Settings::default()
        };
        assert_eq!(settings.window(), None);
        settings.window = settings.window.map(|w| WindowGeometry {
            width: f32::NAN,
            ..w
        });
        assert_eq!(settings.window(), None);
        settings.window = settings
            .window
            .map(|w| WindowGeometry { width: 1000.0, ..w });
        assert!(settings.window().is_some());
    }

    #[test]
    fn reading_modes_are_remembered_per_work_through_the_file() {
        use domain::ids::WorkId;
        let (one, two) = (WorkId::from_raw(1), WorkId::from_raw(2));
        let mut reader = ReadingMemory::default();
        reader.set_mode(one, ReadingMode::Webtoon);
        reader.set_mode(two, ReadingMode::Spread);
        reader.set_mode(two, ReadingMode::Single);
        let text = toml::to_string(&reader).unwrap();
        assert!(text.contains("1 = \"webtoon\""), "{text}");
        let back: ReadingMemory = toml::from_str(&text).unwrap();
        assert_eq!(back.mode(one), Some(ReadingMode::Webtoon));
        assert_eq!(
            back.mode(two),
            Some(ReadingMode::Single),
            "a choice is kept"
        );
        assert_eq!(back.mode(WorkId::from_raw(9)), None);
        let unknown: ReadingMemory = toml::from_str("[modes]\n3 = \"sideways\"\n").unwrap();
        assert_eq!(unknown.mode(WorkId::from_raw(3)), None);
    }
}
