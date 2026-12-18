// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The data every tracker adapter maps its API to.

use std::time::SystemTime;

use crate::ImageUrl;

/// Anime or manga: trackers keep a separate list for each.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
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

/// A list entry's own id on the tracker, distinct from the work's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(pub u64);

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
    /// Whether the account's own settings ask to see adult works; `None`
    /// when the tracker did not say. Callers must treat `None` as no.
    pub display_adult: Option<bool>,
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
    /// Marked as adult content by the tracker: `None` when it did not
    /// say. Anything that hides adult works treats `None` as adult.
    pub is_adult: Option<bool>,
}

/// Where a work sits in the user's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// A date the tracker may know only in part.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartialDate {
    /// The year.
    pub year: Option<u16>,
    /// The month, 1 to 12.
    pub month: Option<u8>,
    /// The day of the month.
    pub day: Option<u8>,
}

/// The rest of what the user set on an entry, kept so a backup can bring
/// a removed entry back whole.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntryDetails {
    /// The user's notes.
    pub notes: Option<String>,
    /// When the user started.
    pub started: Option<PartialDate>,
    /// When the user finished.
    pub completed: Option<PartialDate>,
    /// Rewatches or rereads.
    pub repeat: u32,
    /// The user's priority.
    pub priority: u32,
    /// Hidden from other users.
    pub private: bool,
    /// Per-section scores, in the tracker's own shape. Whether they can be
    /// written back is unverified, see [`EntryDetails::has_advanced_scores`].
    pub advanced_scores: Option<serde_json::Value>,
}

impl EntryDetails {
    /// Whether any per-section score is set (not zero).
    #[must_use]
    pub fn has_advanced_scores(&self) -> bool {
        let set = |v: &serde_json::Value| v.as_f64().is_some_and(|x| x != 0.0);
        match &self.advanced_scores {
            Some(serde_json::Value::Object(m)) => m.values().any(set),
            Some(serde_json::Value::Array(a)) => a.iter().any(set),
            _ => false,
        }
    }
}

/// One work in the user's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    /// The entry's own id, when the tracker has one.
    pub entry_id: Option<EntryId>,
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
    /// The user's own lists this entry is in, by name.
    pub custom_lists: Vec<String>,
    /// Shown only in the user's own lists, not in the status lists.
    pub hidden_from_status_lists: bool,
    /// Notes, dates, repeats, priority, privacy and section scores.
    pub details: EntryDetails,
    /// The work's cover, as the tracker sent it with the entry: work
    /// metadata, not something the user set, so never written back.
    /// `None` when the tracker sent none, or an address that failed
    /// [`ImageUrl::parse`].
    pub cover: Option<ImageUrl>,
    /// The work's wide banner, like [`ListEntry::cover`].
    pub banner: Option<ImageUrl>,
}

/// A change to one entry of the user's list. Fields left `None` are not
/// changed; an entry that does not exist yet is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryUpdate {
    /// The entry's own id, when known; `None` creates or finds the entry
    /// by work.
    pub entry: Option<EntryId>,
    /// Anime or manga.
    pub kind: MediaKind,
    /// The work.
    pub media: RemoteId,
    /// New status.
    pub status: Option<ListStatus>,
    /// New progress.
    pub progress: Option<Progress>,
}

/// What an adapter supports beyond lists, progress and status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// The user's own named lists: list, create, rename, delete, and
    /// membership of entries.
    pub custom_lists: bool,
    /// Removing an entry from the user's list.
    pub remove_entries: bool,
}

/// Longest custom list name accepted, in characters.
pub const MAX_LIST_NAME: usize = 64;

/// Checks a custom list name: 1 to [`MAX_LIST_NAME`] characters, no
/// control characters, and no whitespace at either end (refused rather
/// than trimmed, so what is sent is exactly what the user typed). Returns
/// the name.
///
/// The tracker's own rules are unknown; writes also check that the name
/// came back unchanged.
#[must_use]
pub fn valid_list_name(name: &str) -> Option<&str> {
    let ok = !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= MAX_LIST_NAME
        && !name.chars().any(char::is_control);
    ok.then_some(name)
}

/// Whether two list names are the same when case is ignored, which is how
/// duplicates are judged.
#[must_use]
pub fn same_list_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_names_are_taken_as_typed_or_refused() {
        assert_eq!(valid_list_name("Shelf A"), Some("Shelf A"));
        assert_eq!(
            valid_list_name(&"x".repeat(MAX_LIST_NAME)).map(str::len),
            Some(MAX_LIST_NAME)
        );
        for bad in [
            "",
            " ",
            " Shelf",
            "Shelf ",
            "a\tb",
            "a\u{7}b",
            &"x".repeat(MAX_LIST_NAME + 1),
        ] {
            assert_eq!(valid_list_name(bad), None, "{bad:?}");
        }
        assert!(same_list_name("Shelf A", "shelf a"));
        assert!(same_list_name("ÉTÉ", "été"));
        assert!(!same_list_name("Shelf A", "Shelf B"));
    }
}
