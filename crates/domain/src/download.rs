// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads: a torrent the user picked from one of their feeds, the
//! files it holds, and where each readable file ended up.
//!
//! Everything a torrent says about itself (its name, its file names, its
//! folder layout) is untrusted. These types only carry it; the torrent
//! crate validates it before it gets here, and nothing here builds a path
//! on disk from it.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use crate::ParseError;
use crate::episode::{EpisodeRange, Season};
use crate::ids::{DownloadId, WorkId};
use crate::library::{ContentHash, MediaKind, Number};
use crate::playback::EpisodeProgress;
use crate::time::Timestamp;
use crate::tracker::{RemoteId, TrackerKey};

/// Largest `.torrent` file, or metadata fetched for a magnet, that is kept.
pub const MAX_TORRENT_BYTES: usize = 8 * 1024 * 1024;
/// Longest magnet link kept, in bytes.
pub const MAX_MAGNET_LEN: usize = 8 * 1024;
/// Most files one download may list.
pub const MAX_FILES: usize = 10_000;
/// Longest display name or release title kept, in characters; longer
/// ones are cut on a character boundary, not refused, since a feed may
/// carry titles of up to 4 KiB.
pub const MAX_NAME_LEN: usize = 512;
/// Longest feed id kept, in bytes.
pub const MAX_FEED_ID_LEN: usize = 64;
/// Longest error message kept, in characters; longer ones are cut.
pub const MAX_ERROR_LEN: usize = 1024;

/// The info hash that names a torrent: SHA-1 of the info dictionary for a
/// version 1 torrent, SHA-256 for a version 2 one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InfoHash {
    /// Version 1 of the protocol (BEP 3): 20 bytes.
    V1([u8; 20]),
    /// Version 2 of the protocol (BEP 52): 32 bytes.
    V2([u8; 32]),
}

impl InfoHash {
    /// The hash from its raw bytes: 20 for v1, 32 for v2.
    ///
    /// # Errors
    ///
    /// [`ParseError`] for any other length.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ParseError> {
        if let Ok(v1) = <[u8; 20]>::try_from(bytes) {
            Ok(Self::V1(v1))
        } else if let Ok(v2) = <[u8; 32]>::try_from(bytes) {
            Ok(Self::V2(v2))
        } else {
            Err(ParseError::new(
                "info hash",
                &format!("{} bytes", bytes.len()),
            ))
        }
    }

    /// The raw bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::V1(b) => b,
            Self::V2(b) => b,
        }
    }
}

impl fmt::Debug for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InfoHash({self})")
    }
}

/// Lowercase hex: 40 digits for v1, 64 for v2. This is the name of the
/// engine's folder for the torrent (ADR 0020).
impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_bytes()
            .iter()
            .try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// Hex, either case: 40 digits for v1, 64 for v2; or, for v1, 32
/// base32 characters (RFC 4648, either case), as magnet links may write
/// it.
impl FromStr for InfoHash {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseError::new("info hash", s);
        match s.len() {
            40 => hex::<20>(s).map(Self::V1).ok_or_else(err),
            64 => hex::<32>(s).map(Self::V2).ok_or_else(err),
            32 => base32(s).map(Self::V1).ok_or_else(err),
            _ => Err(err()),
        }
    }
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `N` bytes from exactly `2 * N` hex digits, either case.
pub(crate) fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let bytes = text.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        out[i] = hex_digit(pair[0])? << 4 | hex_digit(pair[1])?;
    }
    Some(out)
}

/// 20 bytes from exactly 32 base32 characters (RFC 4648), either case.
fn base32(text: &str) -> Option<[u8; 20]> {
    if text.len() != 32 {
        return None;
    }
    let mut out = [0u8; 20];
    let mut buffer: u64 = 0;
    let mut bits = 0;
    let mut at = 0;
    for b in text.bytes() {
        let value = match b {
            b'a'..=b'z' => b - b'a',
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5 | u64::from(value)) & 0xffff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[at] = u8::try_from((buffer >> bits) & 0xff).ok()?;
            at += 1;
        }
    }
    Some(out)
}

/// The info hashes of one torrent: v1, v2 or both (a hybrid). There is
/// always at least one, and each is of its own version: the constructors
/// make any other value impossible.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct InfoHashes {
    v1: Option<[u8; 20]>,
    v2: Option<[u8; 32]>,
}

impl InfoHashes {
    /// A v1 torrent.
    #[must_use]
    pub const fn from_v1(v1: [u8; 20]) -> Self {
        Self {
            v1: Some(v1),
            v2: None,
        }
    }

    /// A v2 torrent.
    #[must_use]
    pub const fn from_v2(v2: [u8; 32]) -> Self {
        Self {
            v1: None,
            v2: Some(v2),
        }
    }

    /// A hybrid torrent, with both.
    #[must_use]
    pub const fn hybrid(v1: [u8; 20], v2: [u8; 32]) -> Self {
        Self {
            v1: Some(v1),
            v2: Some(v2),
        }
    }

    /// Whichever are given, or `None` when neither is.
    #[must_use]
    pub const fn new(v1: Option<[u8; 20]>, v2: Option<[u8; 32]>) -> Option<Self> {
        if v1.is_none() && v2.is_none() {
            None
        } else {
            Some(Self { v1, v2 })
        }
    }

    /// The v1 hash, if the torrent has one.
    #[must_use]
    pub fn v1(&self) -> Option<InfoHash> {
        self.v1.map(InfoHash::V1)
    }

    /// The v2 hash, if the torrent has one.
    #[must_use]
    pub fn v2(&self) -> Option<InfoHash> {
        self.v2.map(InfoHash::V2)
    }

    /// The hash that names the torrent: v1 when present, as engines and
    /// trackers use it for hybrids, else v2.
    #[must_use]
    pub fn primary(&self) -> InfoHash {
        match (self.v1, self.v2) {
            (Some(v1), _) => InfoHash::V1(v1),
            (None, Some(v2)) => InfoHash::V2(v2),
            // The constructors never build this value.
            (None, None) => InfoHash::V1([0; 20]),
        }
    }

    /// Whether `hash` is one of these.
    #[must_use]
    pub fn contains(&self, hash: InfoHash) -> bool {
        match hash {
            InfoHash::V1(h) => self.v1 == Some(h),
            InfoHash::V2(h) => self.v2 == Some(h),
        }
    }

    /// Whether `other` names the same torrent: some version is set in
    /// both and equal, and no version is set in both and different.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        fn agree<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<bool> {
            Some(a? == b?)
        }
        let v1 = agree(self.v1, other.v1);
        let v2 = agree(self.v2, other.v2);
        v1 != Some(false) && v2 != Some(false) && (v1 == Some(true) || v2 == Some(true))
    }
}

impl fmt::Debug for InfoHashes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InfoHashes")
            .field("v1", &self.v1())
            .field("v2", &self.v2())
            .finish()
    }
}

/// Where a download is in its life.
///
/// Only [`DownloadState::Removed`] is final: a removed download is never
/// started again, and its row only waits for the engine folder (and, if
/// the user asked, the library copy) to be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DownloadState {
    /// Waiting for the metadata of a magnet link.
    Metadata,
    /// Ready, waiting for its turn.
    Queued,
    /// Receiving pieces.
    Downloading,
    /// Stopped by the user.
    Paused,
    /// Checking pieces on disk, as after a restart.
    Verifying,
    /// Complete; readable files are being checked and placed.
    Placing,
    /// Placed, and uploading to the swarm under the seeding policy.
    Seeding,
    /// Placed, seeding over.
    Done,
    /// Stopped by an error, kept with its reason.
    Failed,
    /// Removed by the user; the engine's copy is being cleaned up.
    Removed,
}

impl DownloadState {
    /// Every state, in life order.
    pub const ALL: [Self; 10] = [
        Self::Metadata,
        Self::Queued,
        Self::Downloading,
        Self::Paused,
        Self::Verifying,
        Self::Placing,
        Self::Seeding,
        Self::Done,
        Self::Failed,
        Self::Removed,
    ];

    /// Stable lowercase name, used when the state is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Verifying => "verifying",
            Self::Placing => "placing",
            Self::Seeding => "seeding",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Removed => "removed",
        }
    }

    /// Whether every selected file has been received: the download got
    /// as far as placing at least once.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Placing | Self::Seeding | Self::Done)
    }
}

impl FromStr for DownloadState {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|state| state.as_str() == s)
            .ok_or_else(|| ParseError::new("download state", s))
    }
}

/// What became of one file of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileStatus {
    /// Selected; not placed yet.
    Pending,
    /// In the downloads library folder.
    Placed,
    /// Selected, but not a format the reader opens, or it failed the
    /// reader's checks: kept in the engine folder, never placed.
    Unreadable,
    /// Not selected: never downloaded.
    Skipped,
}

impl FileStatus {
    /// Every status.
    pub const ALL: [Self; 4] = [Self::Pending, Self::Placed, Self::Unreadable, Self::Skipped];

    /// Stable lowercase name, used when the status is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Placed => "placed",
            Self::Unreadable => "unreadable",
            Self::Skipped => "skipped",
        }
    }
}

impl FromStr for FileStatus {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| ParseError::new("file status", s))
    }
}

/// The volumes a file covers, as our parser read its name: `from` to
/// `to`, both included. One volume has `from == to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VolumeRange {
    from: Number,
    to: Number,
}

impl VolumeRange {
    /// The range `from..=to`, or `None` if `to` comes before `from`.
    #[must_use]
    pub fn new(from: Number, to: Number) -> Option<Self> {
        (from <= to).then_some(Self { from, to })
    }

    /// One volume.
    #[must_use]
    pub const fn single(volume: Number) -> Self {
        Self {
            from: volume,
            to: volume,
        }
    }

    /// The first volume.
    #[must_use]
    pub const fn from(self) -> Number {
        self.from
    }

    /// The last volume.
    #[must_use]
    pub const fn to(self) -> Number {
        self.to
    }
}

/// Why a download exists (ADR 0026).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DownloadPurpose {
    /// The user downloaded it: its files are placed in the managed
    /// library folder of its kind.
    #[default]
    Download,
    /// An episode the user played that was not on disk: it stays in the
    /// engine's stream cache and is never placed, unless promoted to a
    /// [`DownloadPurpose::Download`]. Anime only.
    Cache,
}

impl DownloadPurpose {
    /// Every purpose.
    pub const ALL: [Self; 2] = [Self::Download, Self::Cache];

    /// Stable lowercase name, used when the purpose is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Cache => "cache",
        }
    }
}

impl FromStr for DownloadPurpose {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|purpose| purpose.as_str() == s)
            .ok_or_else(|| ParseError::new("download purpose", s))
    }
}

/// What one file of an anime torrent is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileRole {
    /// An episode, or several.
    Video,
    /// External subtitles.
    Subtitle,
    /// An external audio track.
    Audio,
    /// A font the subtitles use.
    Font,
    /// Anything else: never played, never placed as a companion.
    Other,
}

impl FileRole {
    /// Every role.
    pub const ALL: [Self; 5] = [
        Self::Video,
        Self::Subtitle,
        Self::Audio,
        Self::Font,
        Self::Other,
    ];

    /// Stable lowercase name, used when the role is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Subtitle => "subtitle",
            Self::Audio => "audio",
            Self::Font => "font",
            Self::Other => "other",
        }
    }

    /// Whether a file of this role may belong to a video
    /// ([`AnimeFile::companion_of`]).
    #[must_use]
    pub const fn is_companion(self) -> bool {
        matches!(self, Self::Subtitle | Self::Audio | Self::Font)
    }
}

impl FromStr for FileRole {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|role| role.as_str() == s)
            .ok_or_else(|| ParseError::new("file role", s))
    }
}

/// What our parser read of one file of an anime torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AnimeFile {
    /// What the file is.
    pub role: FileRole,
    /// For a subtitle, audio or font file, the index of the video it
    /// goes with, in the same torrent.
    pub companion_of: Option<u32>,
    /// The season its name gives, if any.
    pub season: Option<Season>,
    /// The episodes its name gives, if any.
    pub episodes: Option<EpisodeRange>,
}

/// One cached download, as the stream cache's eviction sees it
/// (ADR 0026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheEntry {
    /// The download.
    pub id: DownloadId,
    /// Bytes it holds on disk, as far as the store knows: what it
    /// received, at most its selected bytes.
    pub bytes: u64,
    /// Whether every video it selected was watched.
    pub watched: bool,
    /// When one of its files was last played, or when it was added if
    /// none was.
    pub last_played_at: Timestamp,
}

/// How a download was added.
#[derive(Clone, PartialEq, Eq)]
pub enum DownloadSource {
    /// A `.torrent` file, already validated.
    Torrent(Vec<u8>),
    /// A magnet link, already validated; the metadata comes from peers.
    Magnet(String),
}

impl fmt::Debug for DownloadSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A torrent can be megabytes long, and neither is useful in a log.
        match self {
            Self::Torrent(bytes) => write!(f, "Torrent({} bytes)", bytes.len()),
            Self::Magnet(link) => write!(f, "Magnet({} bytes)", link.len()),
        }
    }
}

/// The tracker entry a download was picked for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DownloadTarget {
    /// The tracker.
    pub tracker: TrackerKey,
    /// The entry on it.
    pub remote_id: RemoteId,
}

/// A download to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDownload {
    /// The torrent's info hash; at most one download per hash.
    pub info_hash: InfoHash,
    /// Manga or anime: which managed folder its files go to.
    pub kind: MediaKind,
    /// Name to show, sanitised by the caller: no control or bidirectional
    /// formatting characters.
    pub name: String,
    /// The torrent or magnet link.
    pub source: DownloadSource,
    /// The id of the feed it came from, if any. The feed may be deleted
    /// later; the id is then only a note.
    pub feed: Option<String>,
    /// The feed item's title, sanitised as `name`.
    pub release_title: String,
    /// The tracker entry it was picked for, if any.
    pub target: Option<DownloadTarget>,
    /// The local work it was picked for, if there is one already.
    pub work: Option<WorkId>,
    /// The title of the work it was picked for, in the user's title
    /// language when it was started: placement names the work's folder
    /// after it (ADR 0020). Sanitised as `name`.
    pub work_title: Option<String>,
    /// When the user started it.
    pub added_at: Timestamp,
    /// Why it exists; [`DownloadPurpose::Cache`] only for anime.
    pub purpose: DownloadPurpose,
}

/// One file of a torrent, as the user selected it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile {
    /// Its index in the torrent's file list.
    pub index: u32,
    /// Its path inside the engine folder, relative and validated.
    pub rel_path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Whether to download it.
    pub selected: bool,
    /// The volumes our parser read in its name, if any; manga only.
    pub volumes: Option<VolumeRange>,
    /// What it is in an anime torrent; anime only.
    pub anime: Option<AnimeFile>,
}

/// A stored download.
///
/// Its `Debug` output leaves out the magnet link, which may carry a
/// private tracker's passkey, as [`DownloadSource`] does.
#[derive(Clone, PartialEq, Eq)]
pub struct Download {
    /// Its id.
    pub id: DownloadId,
    /// The torrent's info hash.
    pub info_hash: InfoHash,
    /// Manga or anime: which managed folder its placed paths are in.
    pub kind: MediaKind,
    /// Name to show.
    pub name: String,
    /// The magnet link, when it was added by one.
    pub magnet: Option<String>,
    /// Whether the torrent's metadata is stored: always for a `.torrent`,
    /// and for a magnet once its metadata arrived.
    pub has_torrent: bool,
    /// The id of the feed it came from.
    pub feed: Option<String>,
    /// The feed item's title.
    pub release_title: String,
    /// The tracker entry it was picked for.
    pub target: Option<DownloadTarget>,
    /// The local work its files went to, or were picked for.
    pub work: Option<WorkId>,
    /// The title of the work it was picked for, as started
    /// ([`NewDownload::work_title`]).
    pub work_title: Option<String>,
    /// The managed folder its files were first placed into, absolute;
    /// `None` until placement starts. Placed paths are relative to it,
    /// whatever the setting says later.
    pub library_root: Option<PathBuf>,
    /// Where it is in its life.
    pub state: DownloadState,
    /// Why it failed; only in [`DownloadState::Failed`].
    pub error: Option<String>,
    /// Bytes of the selected files.
    pub selected_bytes: u64,
    /// Bytes received over its whole life. Never goes down.
    pub downloaded: u64,
    /// Bytes sent over its whole life. Never goes down.
    pub uploaded: u64,
    /// When the user started it.
    pub added_at: Timestamp,
    /// When it first became complete.
    pub completed_at: Option<Timestamp>,
    /// When seeding stops under the policy, if it has a deadline.
    pub seed_until: Option<Timestamp>,
    /// Whether removing it also deletes its files from the library
    /// folder; only ever set on a removed download.
    pub delete_library_copy: bool,
    /// Whether placement found its work linked to another entry of the
    /// tracker it was picked for and left the link as it was; cleared
    /// once the user keeps the link.
    pub link_conflict: bool,
    /// Why it exists.
    pub purpose: DownloadPurpose,
}

impl fmt::Debug for Download {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Download")
            .field("id", &self.id)
            .field("info_hash", &self.info_hash)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field(
                "magnet",
                &self.magnet.as_ref().map(|m| format!("<{} bytes>", m.len())),
            )
            .field("has_torrent", &self.has_torrent)
            .field("feed", &self.feed)
            .field("release_title", &self.release_title)
            .field("target", &self.target)
            .field("work", &self.work)
            .field("work_title", &self.work_title)
            .field("library_root", &self.library_root)
            .field("state", &self.state)
            .field("error", &self.error)
            .field("selected_bytes", &self.selected_bytes)
            .field("downloaded", &self.downloaded)
            .field("uploaded", &self.uploaded)
            .field("added_at", &self.added_at)
            .field("completed_at", &self.completed_at)
            .field("seed_until", &self.seed_until)
            .field("delete_library_copy", &self.delete_library_copy)
            .field("link_conflict", &self.link_conflict)
            .field("purpose", &self.purpose)
            .finish()
    }
}

/// A stored file of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFile {
    /// Its index in the torrent's file list.
    pub index: u32,
    /// Its path inside the engine folder.
    pub rel_path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Whether it is downloaded.
    pub selected: bool,
    /// The volumes our parser read in its name; manga only.
    pub volumes: Option<VolumeRange>,
    /// What it is in an anime torrent; anime only.
    pub anime: Option<AnimeFile>,
    /// Where playback of it got to while it is in the engine (a video
    /// only). It moves to the library chapter when the file is placed and
    /// linked (`storage::Store::download_set_work`).
    pub playback: Option<EpisodeProgress>,
    /// When it was last played, if ever; the stream cache's eviction
    /// order. Kept after its playback moved to the library.
    pub last_played_at: Option<Timestamp>,
    /// What became of it.
    pub status: FileStatus,
    /// The path placement is about to create, relative to the managed
    /// folder of the download's kind; only while [`FileStatus::Pending`].
    /// It is recorded before the link or copy is made, so a crash between
    /// the two leaves a record to reconcile on the next start (ADR 0020).
    pub intent: Option<PathBuf>,
    /// Where it was placed and what it was then; only when
    /// [`FileStatus::Placed`]. This is the only record of what Nimbus put in
    /// a folder that may also hold the user's own files: removal deletes
    /// nothing else.
    pub placed: Option<PlacedFile>,
}

/// A file placement put in a managed folder, as it was when placed.
///
/// Removal with "also delete files" deletes the file at `path` only if
/// its size (the [`DownloadFile::size`]), modification time and content
/// hash all still match: a file the user edited or replaced is left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedFile {
    /// Relative to the managed folder of the download's kind.
    pub path: PathBuf,
    /// Its modification time right after placement.
    pub modified: Timestamp,
    /// Digest of its content, with the scanner's algorithm.
    pub hash: ContentHash,
}

/// What placement did with a selected file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// It is in the managed folder of the download's kind, at the path
    /// recorded as the file's intent, put there without replacing
    /// anything.
    Placed(PlacedFile),
    /// It cannot be read, so it stays in the engine folder.
    Unreadable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_hashes_take_20_or_32_bytes() {
        assert!(matches!(
            InfoHash::from_bytes(&[1; 20]),
            Ok(InfoHash::V1(_))
        ));
        assert!(matches!(
            InfoHash::from_bytes(&[1; 32]),
            Ok(InfoHash::V2(_))
        ));
        for len in [0, 19, 21, 31, 33, 64] {
            assert!(InfoHash::from_bytes(&vec![0; len]).is_err(), "{len} bytes");
        }
        assert_eq!(InfoHash::V1([7; 20]).as_bytes(), [7; 20]);
        assert_eq!(InfoHash::V2([9; 32]).as_bytes(), [9; 32]);
    }

    #[test]
    fn info_hashes_print_and_parse_as_hex() {
        let mut bytes = [0u8; 20];
        bytes[0] = 0xab;
        bytes[19] = 0x0f;
        let hash = InfoHash::V1(bytes);
        let text = hash.to_string();
        assert_eq!(text, format!("ab{}0f", "00".repeat(18)));
        assert_eq!(text.parse::<InfoHash>().unwrap(), hash);
        assert_eq!(text.to_uppercase().parse::<InfoHash>().unwrap(), hash);
        assert_eq!(format!("{hash:?}"), format!("InfoHash({text})"));

        let v2 = InfoHash::V2([0xfe; 32]);
        assert_eq!(v2.to_string().len(), 64);
        assert_eq!(v2.to_string().parse::<InfoHash>().unwrap(), v2);

        for bad in [
            "",
            "ab",
            &"0".repeat(41),
            &"g".repeat(40),
            &"é".repeat(20),
            &"é".repeat(16),
            "AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQ1",
        ] {
            assert!(bad.parse::<InfoHash>().is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn info_hashes_parse_from_base32() {
        let bytes: [u8; 20] = std::array::from_fn(|i| u8::try_from(i).unwrap());
        for text in [
            "AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQT",
            "aaaqeayeaudaocajbifqydiob4ibceqt",
        ] {
            assert_eq!(text.parse::<InfoHash>().unwrap(), InfoHash::V1(bytes));
        }
        let all_ones = "7".repeat(32).parse::<InfoHash>().unwrap();
        assert_eq!(all_ones, InfoHash::V1([0xff; 20]));
    }

    #[test]
    fn info_hash_sets_always_hold_one_of_their_own_version() {
        assert_eq!(InfoHashes::new(None, None), None);
        let v1 = InfoHashes::from_v1([1; 20]);
        let v2 = InfoHashes::from_v2([2; 32]);
        let both = InfoHashes::hybrid([1; 20], [2; 32]);
        assert_eq!(v1.primary(), InfoHash::V1([1; 20]));
        assert_eq!(v2.primary(), InfoHash::V2([2; 32]));
        assert_eq!(both.primary(), InfoHash::V1([1; 20]));
        assert_eq!((v2.v1(), v2.v2()), (None, Some(InfoHash::V2([2; 32]))));
        assert_eq!(InfoHashes::new(Some([1; 20]), None), Some(v1));
        assert!(both.contains(InfoHash::V2([2; 32])));
        assert!(!v1.contains(InfoHash::V2([2; 32])));
        assert!(both.matches(&v1) && both.matches(&v2) && v1.matches(&both));
        assert!(!v1.matches(&v2));
        assert!(!both.matches(&InfoHashes::hybrid([1; 20], [3; 32])));
        assert!(!v1.matches(&InfoHashes::from_v1([9; 20])));
    }

    #[test]
    fn states_and_statuses_round_trip() {
        for state in DownloadState::ALL {
            assert_eq!(state.as_str().parse::<DownloadState>().unwrap(), state);
        }
        assert!("finished".parse::<DownloadState>().is_err());
        for status in FileStatus::ALL {
            assert_eq!(status.as_str().parse::<FileStatus>().unwrap(), status);
        }
        assert!("moved".parse::<FileStatus>().is_err());
    }

    #[test]
    fn only_placing_seeding_and_done_are_complete() {
        let complete: Vec<_> = DownloadState::ALL
            .into_iter()
            .filter(|s| s.is_complete())
            .collect();
        assert_eq!(
            complete,
            [
                DownloadState::Placing,
                DownloadState::Seeding,
                DownloadState::Done
            ]
        );
    }

    #[test]
    fn purposes_and_roles_round_trip() {
        for purpose in DownloadPurpose::ALL {
            assert_eq!(purpose.as_str().parse::<DownloadPurpose>(), Ok(purpose));
        }
        assert!("stream".parse::<DownloadPurpose>().is_err());
        assert_eq!(DownloadPurpose::default(), DownloadPurpose::Download);
        for role in FileRole::ALL {
            assert_eq!(role.as_str().parse::<FileRole>(), Ok(role));
        }
        assert!("Video".parse::<FileRole>().is_err());
        let companions: Vec<_> = FileRole::ALL
            .into_iter()
            .filter(|r| r.is_companion())
            .collect();
        assert_eq!(
            companions,
            [FileRole::Subtitle, FileRole::Audio, FileRole::Font]
        );
    }

    #[test]
    fn volume_ranges_never_run_backwards() {
        let n = |v: u32| Number::whole(v).unwrap();
        let range = VolumeRange::new(n(3), n(5)).unwrap();
        assert_eq!((range.from(), range.to()), (n(3), n(5)));
        assert!(VolumeRange::new(n(5), n(3)).is_none());
        assert_eq!(
            VolumeRange::new(n(4), n(4)),
            Some(VolumeRange::single(n(4)))
        );
    }

    #[test]
    fn sources_do_not_print_their_content() {
        let torrent = DownloadSource::Torrent(vec![b'd'; 100]);
        assert_eq!(format!("{torrent:?}"), "Torrent(100 bytes)");
        let magnet = DownloadSource::Magnet("magnet:?xt=urn:btih:secret".into());
        let shown = format!("{magnet:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn a_download_does_not_print_its_magnet() {
        let download = Download {
            id: DownloadId::from_raw(1),
            info_hash: InfoHash::V1([1; 20]),
            kind: MediaKind::Manga,
            name: "Example Series".into(),
            magnet: Some("magnet:?xt=urn:btih:00&tr=https://t.example/passkey-0000".into()),
            has_torrent: false,
            feed: None,
            release_title: "Example Series v01".into(),
            target: None,
            work: None,
            work_title: None,
            library_root: None,
            state: DownloadState::Metadata,
            error: None,
            selected_bytes: 0,
            downloaded: 0,
            uploaded: 0,
            added_at: Timestamp::from_millis(0),
            completed_at: None,
            seed_until: None,
            delete_library_copy: false,
            link_conflict: false,
            purpose: DownloadPurpose::Download,
        };
        let shown = format!("{download:?}");
        assert!(!shown.contains("passkey"), "{shown}");
        assert!(!shown.contains("btih"), "{shown}");
        assert!(shown.contains("Example Series v01"), "{shown}");
    }
}
