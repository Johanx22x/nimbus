// SPDX-FileCopyrightText: 2026 The Teno contributors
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
use crate::ids::{DownloadId, WorkId};
use crate::library::{ContentHash, MediaKind, Number};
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

/// Hex, either case: 40 digits for v1, 64 for v2.
impl FromStr for InfoHash {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseError::new("info hash", s);
        if !matches!(s.len(), 40 | 64) {
            return Err(err());
        }
        let digit = |c: u8| char::from(c).to_digit(16).ok_or_else(err);
        let bytes = s
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let (hi, lo) = (digit(pair[0])?, digit(pair[1])?);
                // Two hex digits always fit in a byte.
                Ok(u8::try_from(hi * 16 + lo).unwrap_or(u8::MAX))
            })
            .collect::<Result<Vec<u8>, ParseError>>()?;
        Self::from_bytes(&bytes)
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
    /// When the user started it.
    pub added_at: Timestamp,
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
    /// The volumes our parser read in its name, if any.
    pub volumes: Option<VolumeRange>,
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
            .field("state", &self.state)
            .field("error", &self.error)
            .field("selected_bytes", &self.selected_bytes)
            .field("downloaded", &self.downloaded)
            .field("uploaded", &self.uploaded)
            .field("added_at", &self.added_at)
            .field("completed_at", &self.completed_at)
            .field("seed_until", &self.seed_until)
            .field("delete_library_copy", &self.delete_library_copy)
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
    /// The volumes our parser read in its name.
    pub volumes: Option<VolumeRange>,
    /// What became of it.
    pub status: FileStatus,
    /// The path placement is about to create, relative to the managed
    /// folder of the download's kind; only while [`FileStatus::Pending`].
    /// It is recorded before the link or copy is made, so a crash between
    /// the two leaves a record to reconcile on the next start (ADR 0020).
    pub intent: Option<PathBuf>,
    /// Where it was placed and what it was then; only when
    /// [`FileStatus::Placed`]. This is the only record of what Teno put in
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

        for bad in ["", "ab", &"0".repeat(41), &"g".repeat(40), &"é".repeat(20)] {
            assert!(bad.parse::<InfoHash>().is_err(), "{bad:?} parsed");
        }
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
            state: DownloadState::Metadata,
            error: None,
            selected_bytes: 0,
            downloaded: 0,
            uploaded: 0,
            added_at: Timestamp::from_millis(0),
            completed_at: None,
            seed_until: None,
            delete_library_copy: false,
        };
        let shown = format!("{download:?}");
        assert!(!shown.contains("passkey"), "{shown}");
        assert!(!shown.contains("btih"), "{shown}");
        assert!(shown.contains("Example Series v01"), "{shown}");
    }
}
