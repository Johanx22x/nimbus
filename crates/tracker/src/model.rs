// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The data every tracker adapter maps its API to.

use std::time::SystemTime;

/// Anime or manga: trackers keep a separate list for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MediaKind {
    /// Progress counts episodes.
    Anime,
    /// Progress counts chapters, and volumes.
    Manga,
}

/// A work's id on the tracker. Unique within a [`MediaKind`]; some
/// trackers number anime and manga separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteId(pub u64);

/// A user's id on the tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UserId(pub u64);

/// The logged-in account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// Account id.
    pub id: UserId,
    /// Account name, shown to the user to confirm a login.
    pub name: String,
}

/// A work's title in the forms trackers commonly hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Title {
    /// Romanised original title.
    pub romaji: Option<String>,
    /// English title.
    pub english: Option<String>,
    /// Title in its original script.
    pub native: Option<String>,
}

impl Title {
    /// The first title that is set, in the order English, romaji, native.
    #[must_use]
    pub fn preferred(&self) -> Option<&str> {
        self.english
            .as_deref()
            .or(self.romaji.as_deref())
            .or(self.native.as_deref())
    }
}

/// A work as the tracker describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// Id on the tracker.
    pub id: RemoteId,
    /// Anime or manga.
    pub kind: MediaKind,
    /// Its titles.
    pub title: Title,
    /// Other names, used to link local works to this id.
    pub synonyms: Vec<String>,
    /// Number of episodes (anime), if known.
    pub episodes: Option<u32>,
    /// Number of chapters (manga), if known.
    pub chapters: Option<u32>,
    /// Number of volumes (manga), if known.
    pub volumes: Option<u32>,
    /// Year it started, if known.
    pub start_year: Option<u16>,
    /// Marked as adult content by the tracker.
    pub is_adult: bool,
}

/// Where a work sits in the user's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListStatus {
    /// Watching or reading now.
    Current,
    /// Planned.
    Planning,
    /// Finished.
    Completed,
    /// Abandoned.
    Dropped,
    /// On hold.
    Paused,
    /// Watching or reading again.
    Repeating,
}

/// How far the user got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Progress {
    /// Episodes for anime, chapters for manga.
    pub count: u32,
    /// Volumes for manga; always 0 for anime.
    pub volumes: u32,
}

impl Progress {
    /// The larger value of each field.
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self {
            count: self.count.max(other.count),
            volumes: self.volumes.max(other.volumes),
        }
    }
}

/// A score from 1 to 100, whatever scale the user picked on the tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Score(u8);

impl Score {
    /// `None` outside 1..=100; 0 means "no score" on trackers.
    #[must_use]
    pub fn new(points: u8) -> Option<Self> {
        (1..=100).contains(&points).then_some(Self(points))
    }

    /// The score, from 1 to 100.
    #[must_use]
    pub fn points(self) -> u8 {
        self.0
    }
}

/// One work in the user's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    /// The work, with its remote id and titles.
    pub media: Media,
    /// Where it sits in the list.
    pub status: ListStatus,
    /// How far the user got.
    pub progress: Progress,
    /// The user's score, if any.
    pub score: Option<Score>,
    /// When the tracker last saw a change to this entry.
    pub updated_at: Option<SystemTime>,
}

/// A change to one entry of the user's list. Fields left `None` are not
/// changed; an entry that does not exist yet is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryUpdate {
    /// Anime or manga.
    pub kind: MediaKind,
    /// The work.
    pub media: RemoteId,
    /// New status.
    pub status: Option<ListStatus>,
    /// New progress.
    pub progress: Option<Progress>,
}
