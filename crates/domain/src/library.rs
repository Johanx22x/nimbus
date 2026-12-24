// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The local library: folders, works, volumes, chapters and their files.
//!
//! The scanner turns a folder on disk into a [`ScannedLibrary`]; storage
//! merges it into what it already knows and hands back the stored records.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use crate::ParseError;
use crate::episode::Season;
use crate::ids::{ChapterId, FolderId, VolumeId, WorkId};
use crate::time::Timestamp;

/// What kind of media a work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    /// Pages read in the reader.
    Manga,
    /// Episodes watched in the player (from M3 on).
    Anime,
}

impl MediaKind {
    /// Stable lowercase name, used when the kind is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manga => "manga",
            Self::Anime => "anime",
        }
    }
}

impl FromStr for MediaKind {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "manga" => Ok(Self::Manga),
            "anime" => Ok(Self::Anime),
            _ => Err(ParseError::new("media kind", s)),
        }
    }
}

/// A chapter or volume number with up to three decimals, such as `10`,
/// `10.5` or `0.25`.
///
/// Kept as thousandths so numbers compare and hash exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Number(u32);

impl Number {
    const SCALE: u32 = 1000;

    /// A whole number.
    #[must_use]
    pub const fn whole(n: u32) -> Option<Self> {
        match n.checked_mul(Self::SCALE) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// A number from thousandths: `10_500` is `10.5`.
    #[must_use]
    pub const fn from_thousandths(thousandths: u32) -> Self {
        Self(thousandths)
    }

    /// The number in thousandths.
    #[must_use]
    pub const fn thousandths(self) -> u32 {
        self.0
    }

    /// The whole part, rounded down: `10.5` gives `10`.
    #[must_use]
    pub const fn floor(self) -> u32 {
        self.0 / Self::SCALE
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (whole, frac) = (self.0 / Self::SCALE, self.0 % Self::SCALE);
        if frac == 0 {
            write!(f, "{whole}")
        } else {
            let digits = format!("{frac:03}");
            write!(f, "{whole}.{}", digits.trim_end_matches('0'))
        }
    }
}

impl FromStr for Number {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseError::new("number", s);
        let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
        let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
        if whole.is_empty() || !digits(whole) || !digits(frac) || frac.len() > 3 {
            return Err(err());
        }
        if s.contains('.') && frac.is_empty() {
            return Err(err());
        }
        let whole: u32 = whole.parse().map_err(|_| err())?;
        let frac: u32 = if frac.is_empty() {
            0
        } else {
            format!("{frac:0<3}").parse().map_err(|_| err())?
        };
        whole
            .checked_mul(Self::SCALE)
            .and_then(|w| w.checked_add(frac))
            .map(Self)
            .ok_or_else(err)
    }
}

/// A content digest of a file: 32 bytes, such as SHA-256 or BLAKE3.
///
/// The scanner picks the algorithm; storage only compares digests, to
/// recognise a file that was renamed or moved.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Wraps a digest.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The digest bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({self})")
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// A folder the user added to the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFolder {
    /// Its id.
    pub id: FolderId,
    /// Absolute path on disk.
    pub path: PathBuf,
}

/// A work: one series, found as a folder or file inside a library folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    /// Its id.
    pub id: WorkId,
    /// The library folder it was found in.
    pub folder: FolderId,
    /// Manga or anime.
    pub kind: MediaKind,
    /// Display title.
    pub title: String,
    /// Path relative to the library folder.
    pub path: PathBuf,
    /// When the last scan no longer found any of its chapters. The record
    /// and its progress are kept, so the work comes back if they reappear.
    pub missing_since: Option<Timestamp>,
}

/// A volume of a work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// Its id.
    pub id: VolumeId,
    /// The work it belongs to.
    pub work: WorkId,
    /// Volume number.
    pub number: Number,
}

/// A file on disk, as the scanner saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterFile {
    /// Path relative to the library folder.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Modification time.
    pub modified: Timestamp,
    /// Digest of the content.
    pub hash: ContentHash,
}

/// A chapter: one readable file. A volume shipped as a single file is a
/// chapter with a volume and no chapter number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    /// Its id.
    pub id: ChapterId,
    /// The work it belongs to.
    pub work: WorkId,
    /// The volume it belongs to, if known.
    pub volume: Option<VolumeId>,
    /// Chapter number, if known.
    pub number: Option<Number>,
    /// Chapter title, if known.
    pub title: Option<String>,
    /// The file.
    pub file: ChapterFile,
    /// When the last scan no longer found the file.
    pub missing_since: Option<Timestamp>,
}

/// The result of scanning one library folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedLibrary {
    /// Absolute path of the folder.
    pub folder: PathBuf,
    /// Every work found in it.
    pub works: Vec<ScannedWork>,
}

/// A work found by the scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedWork {
    /// Path relative to the library folder; identifies the work across scans.
    pub path: PathBuf,
    /// Display title.
    pub title: String,
    /// Manga or anime.
    pub kind: MediaKind,
    /// Its readable files.
    pub chapters: Vec<ScannedChapter>,
}

/// A chapter found by the scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedChapter {
    /// Volume number, if known.
    pub volume: Option<Number>,
    /// Chapter number, if known.
    pub number: Option<Number>,
    /// Chapter title, if known.
    pub title: Option<String>,
    /// The file.
    pub file: ChapterFile,
    /// For an episode file, what the scanner found beside it; `None` for
    /// a readable file.
    pub video: Option<ScannedVideo>,
}

/// How a file's [`ContentHash`] was taken (ADR 0025).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HashScheme {
    /// SHA-256 of the whole file: readable files, and every file
    /// placement records.
    #[default]
    Whole,
    /// SHA-256 of the file's size, its first 16 MiB and its last 16 MiB:
    /// video files the scanner finds.
    Partial,
}

impl HashScheme {
    /// The number stored for it.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Whole => 1,
            Self::Partial => 2,
        }
    }

    /// The scheme stored as `code`, if there is one.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Whole),
            2 => Some(Self::Partial),
            _ => None,
        }
    }
}

/// What an external file beside an episode adds to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompanionRole {
    /// Subtitles.
    Subtitle,
    /// An audio track.
    Audio,
}

impl CompanionRole {
    /// Every role.
    pub const ALL: [Self; 2] = [Self::Subtitle, Self::Audio];

    /// Stable lowercase name, used when the role is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Subtitle => "subtitle",
            Self::Audio => "audio",
        }
    }
}

impl FromStr for CompanionRole {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|role| role.as_str() == s)
            .ok_or_else(|| ParseError::new("companion role", s))
    }
}

/// An external subtitle or audio file beside an episode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Companion {
    /// Path relative to the library folder, as the episode's.
    pub path: PathBuf,
    /// What it adds.
    pub role: CompanionRole,
    /// The language its name gives, 1 to 16 bytes.
    pub language: Option<String>,
    /// A label to show, cleaned, 1 to 128 characters.
    pub label: Option<String>,
}

/// What the scanner found for an episode file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScannedVideo {
    /// The season its name gives, if any.
    pub season: Option<Season>,
    /// The subtitle and audio files beside it.
    pub companions: Vec<Companion>,
}

/// What is stored of a chapter beyond [`Chapter`]: how its hash was
/// taken and, for an episode, its season and companions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChapterExtras {
    /// How its hash was taken.
    pub hash_scheme: HashScheme,
    /// The season of an episode, if known.
    pub season: Option<Season>,
    /// The subtitle and audio files beside an episode, by path.
    pub companions: Vec<Companion>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_schemes_and_companion_roles_round_trip() {
        for scheme in [HashScheme::Whole, HashScheme::Partial] {
            assert_eq!(HashScheme::from_code(scheme.code()), Some(scheme));
        }
        assert_eq!(HashScheme::from_code(0), None);
        assert_eq!(HashScheme::from_code(3), None);
        for role in CompanionRole::ALL {
            assert_eq!(role.as_str().parse::<CompanionRole>(), Ok(role));
        }
        assert!("font".parse::<CompanionRole>().is_err());
    }

    #[test]
    fn numbers_parse_and_print_exactly() {
        for (text, thousandths) in [
            ("10", 10_000),
            ("10.5", 10_500),
            ("0.25", 250),
            ("3.125", 3_125),
        ] {
            let n: Number = text.parse().unwrap();
            assert_eq!(n.thousandths(), thousandths, "{text}");
            assert_eq!(n.to_string(), text);
        }
        assert_eq!("10.50".parse::<Number>().unwrap().to_string(), "10.5");
        assert_eq!(Number::whole(4), Some(Number::from_thousandths(4_000)));
        assert_eq!("7.9".parse::<Number>().unwrap().floor(), 7);
    }

    #[test]
    fn numbers_reject_malformed_text() {
        for bad in [
            "", ".5", "5.", "1.2345", "-1", "1e3", "x", "1.2.3", "99999999",
        ] {
            assert!(bad.parse::<Number>().is_err(), "{bad:?} parsed");
        }
        assert!(Number::whole(u32::MAX).is_none());
    }

    #[test]
    fn numbers_order_numerically() {
        let a: Number = "9.5".parse().unwrap();
        let b: Number = "10".parse().unwrap();
        assert!(a < b);
    }

    #[test]
    fn media_kind_round_trips() {
        for kind in [MediaKind::Manga, MediaKind::Anime] {
            assert_eq!(kind.as_str().parse::<MediaKind>().unwrap(), kind);
        }
        assert!("book".parse::<MediaKind>().is_err());
    }

    #[test]
    fn content_hash_prints_as_hex() {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[31] = 0x01;
        let text = ContentHash::from_bytes(bytes).to_string();
        assert_eq!(text.len(), 64);
        assert!(text.starts_with("ab00"));
        assert!(text.ends_with("01"));
    }
}
