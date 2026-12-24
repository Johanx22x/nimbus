// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The account's lists as the last pass read them, kept in the library
//! database (ADR 0016): shown at start before the tracker answers, so the
//! Library never waits for the network, and the base the next pass
//! compares with.
//!
//! Only what the screens show is kept: the entry's notes, dates,
//! priority and section scores are not.
//!
//! The encoding is JSON and lenient: a missing field takes its default,
//! an unknown one is ignored, an entry that does not decode is left out, and image addresses are checked again against the adapter's
//! hosts, as when they came from the tracker. A row that does not decode
//! at all reads as no lists.

use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracker::{
    EntryDetails, EntryId, ImageUrl, ListEntry, ListStatus, Media, MediaKind, Progress, RemoteId,
    Score, Title, TitleLanguage, UserId,
};

use super::model::RemoteSnapshot;

/// The version written; a newer one still decodes what it can.
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Stored {
    v: u32,
    entries: Vec<Value>,
    custom_lists: Vec<(Option<MediaKind>, Vec<String>)>,
    /// The account's title language, so a start shows titles as the
    /// session will: "english", "romaji" or "native".
    title_language: Option<String>,
}

fn language_name(l: TitleLanguage) -> &'static str {
    match l {
        TitleLanguage::English => "english",
        TitleLanguage::Romaji => "romaji",
        TitleLanguage::Native => "native",
    }
}

fn language_of(name: &str) -> Option<TitleLanguage> {
    match name {
        "english" => Some(TitleLanguage::English),
        "romaji" => Some(TitleLanguage::Romaji),
        "native" => Some(TitleLanguage::Native),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct StoredEntry {
    entry_id: Option<u64>,
    id: u64,
    kind: Option<MediaKind>,
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
    synonyms: Vec<String>,
    episodes: Option<u32>,
    chapters: Option<u32>,
    volumes: Option<u32>,
    start_year: Option<u16>,
    is_adult: Option<bool>,
    status: Option<ListStatus>,
    count: u32,
    volumes_read: u32,
    score: Option<u8>,
    /// The score in the account's own format, in tenths.
    format_score: Option<u16>,
    updated_at: Option<u64>,
    custom_lists: Vec<String>,
    hidden: bool,
    cover: Option<String>,
    cover_color: Option<String>,
    banner: Option<String>,
}

fn millis(at: SystemTime) -> Option<u64> {
    u64::try_from(at.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

impl StoredEntry {
    fn of(e: &ListEntry) -> Self {
        Self {
            entry_id: e.entry_id.map(|i| i.0),
            id: e.media.id.0,
            kind: Some(e.media.kind),
            romaji: e.media.title.romaji.clone(),
            english: e.media.title.english.clone(),
            native: e.media.title.native.clone(),
            synonyms: e.media.synonyms.clone(),
            episodes: e.media.episodes,
            chapters: e.media.chapters,
            volumes: e.media.volumes,
            start_year: e.media.start_year,
            is_adult: e.media.is_adult,
            status: Some(e.status),
            count: e.progress.count,
            volumes_read: e.progress.volumes,
            score: e.score.map(Score::points),
            format_score: e.format_score,
            updated_at: e.updated_at.and_then(millis),
            custom_lists: e.custom_lists.clone(),
            hidden: e.hidden_from_status_lists,
            cover: e.cover.as_ref().map(|u| u.as_str().to_owned()),
            cover_color: e
                .cover_color
                .map(|tracker::Rgb(r, g, b)| format!("#{r:02x}{g:02x}{b:02x}")),
            banner: e.banner.as_ref().map(|u| u.as_str().to_owned()),
        }
    }

    /// The entry, if it has what every entry needs: a work id, a kind and
    /// a status.
    fn entry(self, hosts: &[&str]) -> Option<ListEntry> {
        let url = |u: Option<String>| u.and_then(|u| ImageUrl::parse(&u, hosts));
        Some(ListEntry {
            entry_id: self.entry_id.map(EntryId),
            media: Media {
                id: (self.id != 0).then_some(RemoteId(self.id))?,
                kind: self.kind?,
                title: Title {
                    romaji: self.romaji,
                    english: self.english,
                    native: self.native,
                },
                synonyms: self.synonyms,
                episodes: self.episodes,
                chapters: self.chapters,
                volumes: self.volumes,
                start_year: self.start_year,
                is_adult: self.is_adult,
            },
            status: self.status?,
            progress: Progress {
                count: self.count,
                volumes: self.volumes_read,
            },
            score: self.score.and_then(Score::new),
            format_score: self.format_score.filter(|t| (1..=1000).contains(t)),
            updated_at: self
                .updated_at
                .map(|ms| UNIX_EPOCH + Duration::from_millis(ms)),
            custom_lists: self.custom_lists,
            hidden_from_status_lists: self.hidden,
            // Notes, dates and the rest are never kept: no screen shows
            // them, and they are the account's most private data.
            details: EntryDetails::default(),
            cover: url(self.cover),
            cover_color: self
                .cover_color
                .as_deref()
                .and_then(tracker::Rgb::parse_hex),
            banner: url(self.banner),
        })
    }
}

/// `lists`, read for an account whose titles show in `language`, as
/// text to keep.
#[must_use]
pub fn encode(lists: &RemoteSnapshot, language: Option<TitleLanguage>) -> String {
    let stored = Stored {
        title_language: language.map(|l| language_name(l).to_owned()),
        v: VERSION,
        entries: lists
            .entries
            .iter()
            .filter_map(|e| serde_json::to_value(StoredEntry::of(e)).ok())
            .collect(),
        custom_lists: lists
            .custom_lists
            .iter()
            .map(|(k, names)| (Some(*k), names.clone()))
            .collect(),
    };
    serde_json::to_string(&stored).unwrap_or_default()
}

/// The lists in `text`, kept for `owner`, with image addresses checked
/// against `hosts`; whatever does not decode is left out.
#[must_use]
pub fn decode(text: &str, owner: UserId, hosts: &[&str]) -> RemoteSnapshot {
    let stored: Stored = serde_json::from_str(text).unwrap_or_default();
    let entries = stored
        .entries
        .into_iter()
        .filter_map(|v| serde_json::from_value::<StoredEntry>(v).ok())
        .filter_map(|e| e.entry(hosts))
        .collect();
    let custom_lists: BTreeMap<MediaKind, Vec<String>> = stored
        .custom_lists
        .into_iter()
        .filter_map(|(k, names)| Some((k?, names)))
        .collect();
    RemoteSnapshot {
        entries,
        custom_lists,
        owner: Some(owner),
        title_language: stored.title_language.as_deref().and_then(language_of),
    }
}

#[cfg(test)]
mod tests {
    use tracker::fake;

    use super::*;

    const HOSTS: &[&str] = &[fake::IMAGE_HOST];

    fn lists() -> RemoteSnapshot {
        let mut entry = fake::entry(MediaKind::Anime, 12, "Kite Season", ListStatus::Current, 3);
        entry.cover = ImageUrl::parse("https://img.example.test/cover/12.jpg", HOSTS);
        entry.score = Score::new(80);
        entry.format_score = Some(80);
        entry.cover_color = Some(tracker::Rgb(0x12, 0xab, 0xef));
        entry.updated_at = Some(UNIX_EPOCH + Duration::from_millis(1_700_000_000_123));
        let mut lists = RemoteSnapshot {
            entries: vec![entry],
            owner: Some(UserId(7)),
            ..RemoteSnapshot::default()
        };
        lists
            .custom_lists
            .insert(MediaKind::Manga, vec!["Weekend reads".into()]);
        lists
    }

    #[test]
    fn lists_come_back_as_they_were_kept() {
        let kept = lists();
        assert_eq!(decode(&encode(&kept, None), UserId(7), HOSTS), kept);
    }

    #[test]
    fn the_title_language_comes_back_with_the_lists() {
        let mut kept = lists();
        let text = encode(&kept, Some(TitleLanguage::Native));
        kept.title_language = Some(TitleLanguage::Native);
        assert_eq!(decode(&text, UserId(7), HOSTS), kept);
    }

    #[test]
    fn notes_and_the_rest_of_the_details_are_never_kept() {
        let mut kept = lists();
        kept.entries[0].details.notes = Some("a private note".into());
        kept.entries[0].details.private = true;
        let text = encode(&kept, None);
        assert!(!text.contains("a private note"), "{text}");
        let back = decode(&text, UserId(7), HOSTS);
        assert_eq!(back.entries[0].details, EntryDetails::default());
    }

    #[test]
    fn an_old_or_broken_row_decodes_what_it_can() {
        assert_eq!(
            decode("not json", UserId(7), HOSTS),
            RemoteSnapshot {
                owner: Some(UserId(7)),
                ..RemoteSnapshot::default()
            }
        );
        // An entry missing its kind is left out; one missing fields added
        // later, or with an unknown one, still decodes.
        let text = r#"{"entries": [
            {"id": 5, "status": "current"},
            {"id": 6, "kind": "manga", "status": "paused", "count": 4, "added_later": true},
            {"id": 7, "kind": "manga", "status": "no such status"},
            "garbage"
        ], "custom_lists": [[null, ["x"]], ["anime", ["Comfort"]]]}"#;
        let got = decode(text, UserId(7), HOSTS);
        assert_eq!(got.entries.len(), 1);
        assert_eq!(got.entries[0].media.id, RemoteId(6));
        assert_eq!(got.entries[0].progress.count, 4);
        assert_eq!(got.custom_lists[&MediaKind::Anime], ["Comfort"]);
        assert_eq!(got.custom_lists.len(), 1);
    }

    #[test]
    fn an_image_address_off_the_adapters_hosts_is_dropped() {
        let text = encode(&lists(), None);
        let got = decode(&text, UserId(7), &["other.example.test"]);
        assert_eq!(got.entries[0].cover, None);
        assert_eq!(got.entries.len(), 1);
    }
}
