// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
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
    /// The language the account's own settings ask titles to be shown
    /// in; `None` when the tracker did not say or sent a value this
    /// version does not know. Callers treat `None` as the default order
    /// ([`TitleLanguage::default`]).
    pub title_language: Option<TitleLanguage>,
    /// The account's profile picture; `None` when it has none, or sent
    /// one that is missing, malformed or on a host the adapter does not
    /// allow ([`ImageUrl::parse`]).
    pub avatar: Option<ImageUrl>,
}

/// The language a work's title is shown in first. The others follow as
/// fallbacks, so a work with no title in this language still shows one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TitleLanguage {
    /// English first, then romaji, then native: the order used when the
    /// account does not say.
    #[default]
    English,
    /// Romanised original first, then English, then native.
    Romaji,
    /// Original script first, then romaji, then English.
    Native,
}

impl TitleLanguage {
    /// The title forms in the order they are tried.
    #[must_use]
    pub fn order(self) -> [TitleForm; 3] {
        use TitleForm::{English, Native, Romaji};
        match self {
            Self::English => [English, Romaji, Native],
            Self::Romaji => [Romaji, English, Native],
            Self::Native => [Native, Romaji, English],
        }
    }
}

/// One of the forms a [`Title`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleForm {
    /// [`Title::romaji`].
    Romaji,
    /// [`Title::english`].
    English,
    /// [`Title::native`].
    Native,
}

/// A work's title in the forms trackers commonly hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Title {
    /// Romanised original title.
    pub romaji: Option<String>,
    /// English title.
    pub english: Option<String>,
    /// Title in its original script.
    pub native: Option<String>,
}

impl Title {
    /// The first title that is set, in the default order ([`TitleLanguage::default`]:
    /// English, romaji, native).
    #[must_use]
    pub fn preferred(&self) -> Option<&str> {
        self.preferred_in(TitleLanguage::default())
    }

    /// The title in `form`, if set.
    #[must_use]
    pub fn get(&self, form: TitleForm) -> Option<&str> {
        match form {
            TitleForm::Romaji => self.romaji.as_deref(),
            TitleForm::English => self.english.as_deref(),
            TitleForm::Native => self.native.as_deref(),
        }
    }

    /// Every title that is set, `language` first and the others after it
    /// as [`TitleLanguage::order`] says; a title equal to an earlier one
    /// is left out.
    pub fn ordered(&self, language: TitleLanguage) -> impl Iterator<Item = &str> {
        let mut seen: Vec<&str> = Vec::with_capacity(3);
        language
            .order()
            .into_iter()
            .filter_map(|f| self.get(f))
            .filter(move |t| {
                let new = !seen.contains(t);
                seen.push(t);
                new
            })
    }

    /// The title to show for an account that prefers `language`: the
    /// first of [`Title::ordered`].
    #[must_use]
    pub fn preferred_in(&self, language: TitleLanguage) -> Option<&str> {
        self.ordered(language).next()
    }

    /// The titles other than [`Title::preferred_in`], in the same order:
    /// for a line of alternative titles.
    pub fn others_in(&self, language: TitleLanguage) -> impl Iterator<Item = &str> {
        self.ordered(language).skip(1)
    }
}

/// A work as the tracker describes it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    /// The user's score, if any, on the 100-point scale.
    pub score: Option<Score>,
    /// The same score in the list owner's own score format, exactly as
    /// the tracker shows it there, in tenths of the format's unit (8.5 is
    /// 85, 4 stars are 40): see [`domain::entry::FormatScore`]. `None`
    /// when there is no score or the tracker did not send it.
    pub format_score: Option<u16>,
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
    /// The cover's dominant colour, as the tracker sent it with the entry,
    /// for a placeholder while the cover loads. `None` when it sent none or
    /// one that failed [`crate::Rgb::parse_hex`].
    pub cover_color: Option<crate::Rgb>,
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
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, each read on its own"
)]
pub struct Capabilities {
    /// The user's own named lists: list, create, rename, delete, and
    /// membership of entries.
    pub custom_lists: bool,
    /// Removing an entry from the user's list.
    pub remove_entries: bool,
    /// Writing every field of an entry ([`crate::Tracker::save_entry`])
    /// and reading the account's list options
    /// ([`crate::Tracker::list_options`]).
    pub edit_entries: bool,
    /// Reading and setting favourites ([`crate::Tracker::favourite`]).
    pub favourites: bool,
}

pub use domain::entry::{FormatScore, ScoreFormat};

/// The account's list settings that editing an entry needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListOptions {
    /// The scale the account scores on; `None` when the tracker did not
    /// say or sent a value this version does not know: scores are then
    /// shown but cannot be edited.
    pub score_format: Option<ScoreFormat>,
    /// The account's own list names, by kind, in the tracker's order.
    pub custom_lists: std::collections::BTreeMap<MediaKind, Vec<String>>,
}

/// A change to every field of one entry the user can set. Fields left
/// `None` are not sent, so the tracker keeps them; an entry that does
/// not exist yet is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryWrite {
    /// The entry's own id, when known.
    pub entry: Option<EntryId>,
    /// Anime or manga.
    pub kind: MediaKind,
    /// The work.
    pub media: RemoteId,
    /// The status.
    pub status: Option<ListStatus>,
    /// Episodes or chapters.
    pub progress: Option<u32>,
    /// Volumes (manga only).
    pub volumes: Option<u32>,
    /// The score: `Some(None)` clears it. Sent in its own format when
    /// that is [`EntryWrite::account_format`], so the tracker shows
    /// exactly what was picked; otherwise as its 100-point copy.
    pub score: Option<Option<FormatScore>>,
    /// The account's score format now.
    pub account_format: Option<ScoreFormat>,
    /// The start date: `Some(None)` clears it.
    pub started: Option<Option<PartialDate>>,
    /// The finish date: `Some(None)` clears it.
    pub completed: Option<Option<PartialDate>>,
    /// Rewatches or rereads.
    pub repeat: Option<u32>,
    /// The notes: empty clears them.
    pub notes: Option<String>,
    /// Hidden from other users.
    pub private: Option<bool>,
    /// Hidden from the status lists.
    pub hidden: Option<bool>,
    /// The custom lists it is in, whole: the tracker replaces the set.
    pub custom_lists: Option<Vec<String>>,
}

impl EntryWrite {
    /// A write of nothing yet for `media`.
    #[must_use]
    pub fn new(kind: MediaKind, media: RemoteId) -> Self {
        Self {
            entry: None,
            kind,
            media,
            status: None,
            progress: None,
            volumes: None,
            score: None,
            account_format: None,
            started: None,
            completed: None,
            repeat: None,
            notes: None,
            private: None,
            hidden: None,
            custom_lists: None,
        }
    }

    /// Whether it sends any field.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
            && self.progress.is_none()
            && self.volumes.is_none()
            && self.score.is_none()
            && self.started.is_none()
            && self.completed.is_none()
            && self.repeat.is_none()
            && self.notes.is_none()
            && self.private.is_none()
            && self.hidden.is_none()
            && self.custom_lists.is_none()
    }
}

/// Whether a work is one of the user's favourites.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Favourite {
    /// It is.
    pub on: bool,
    /// The tracker does not let it be one (`on` is then `false`).
    pub blocked: bool,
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

    fn title(english: Option<&str>, romaji: Option<&str>, native: Option<&str>) -> Title {
        Title {
            romaji: romaji.map(Into::into),
            english: english.map(Into::into),
            native: native.map(Into::into),
        }
    }

    #[test]
    fn titles_follow_the_preferred_language_then_the_others() {
        let t = title(
            Some("Lantern Atlas"),
            Some("Rantan Atorasu"),
            Some("ランタン"),
        );
        let order = |l| t.ordered(l).collect::<Vec<_>>();
        assert_eq!(
            order(TitleLanguage::English),
            ["Lantern Atlas", "Rantan Atorasu", "ランタン"]
        );
        assert_eq!(
            order(TitleLanguage::Romaji),
            ["Rantan Atorasu", "Lantern Atlas", "ランタン"]
        );
        assert_eq!(
            order(TitleLanguage::Native),
            ["ランタン", "Rantan Atorasu", "Lantern Atlas"]
        );
        assert_eq!(t.preferred_in(TitleLanguage::Native), Some("ランタン"));
        assert_eq!(
            t.others_in(TitleLanguage::Romaji).collect::<Vec<_>>(),
            ["Lantern Atlas", "ランタン"]
        );
        // The default is the order used before accounts could choose.
        assert_eq!(TitleLanguage::default(), TitleLanguage::English);
        assert_eq!(t.preferred(), Some("Lantern Atlas"));
    }

    #[test]
    fn a_missing_preferred_title_falls_back_in_order() {
        let no_english = title(None, Some("Rantan Atorasu"), Some("ランタン"));
        assert_eq!(
            no_english.preferred_in(TitleLanguage::English),
            Some("Rantan Atorasu")
        );
        let only_english = title(Some("Lantern Atlas"), None, None);
        for l in [
            TitleLanguage::English,
            TitleLanguage::Romaji,
            TitleLanguage::Native,
        ] {
            assert_eq!(only_english.preferred_in(l), Some("Lantern Atlas"));
            assert_eq!(only_english.others_in(l).count(), 0);
        }
        let no_native = title(Some("Lantern Atlas"), Some("Rantan Atorasu"), None);
        assert_eq!(
            no_native.preferred_in(TitleLanguage::Native),
            Some("Rantan Atorasu")
        );
        assert_eq!(Title::default().preferred_in(TitleLanguage::Native), None);
    }

    #[test]
    fn a_title_equal_to_an_earlier_one_is_not_repeated() {
        let t = title(Some("Lantern"), Some("Lantern"), Some("ランタン"));
        assert_eq!(
            t.others_in(TitleLanguage::Romaji).collect::<Vec<_>>(),
            ["ランタン"]
        );
    }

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
