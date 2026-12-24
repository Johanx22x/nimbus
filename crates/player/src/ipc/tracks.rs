// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The track list, the chapter list and metadata, cleaned and capped.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::property::MediaTime;
use super::text::{clean, hidden};
use super::{MAX_LIST_ENTRIES, MAX_METADATA_ENTRIES, MAX_TAG_BYTES, MAX_TEXT_BYTES};

/// A track's id as `sid`, `aid` and `vid` use it: unique within one kind
/// of track, from 1 to 65535.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackId(u16);

impl TrackId {
    /// `id` if it is in range.
    #[must_use]
    pub fn new(id: u16) -> Option<Self> {
        (id > 0).then_some(Self(id))
    }

    /// The id as a number.
    #[must_use]
    pub fn get(self) -> u16 {
        self.0
    }

    pub(crate) fn decode(v: &Value) -> Option<Self> {
        Self::new(u16::try_from(v.as_u64()?).ok()?)
    }
}

/// What a track carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// Video.
    Video,
    /// Audio.
    Audio,
    /// Subtitles.
    Sub,
}

impl TrackKind {
    fn decode(v: &Value) -> Option<Self> {
        match v.as_str()? {
            "video" => Some(Self::Video),
            "audio" => Some(Self::Audio),
            "sub" => Some(Self::Sub),
            _ => None,
        }
    }
}

/// One entry of the track list. `Debug` shows the lengths of its
/// language and title, never the text.
#[derive(Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mpv's own track flags, one each"
)]
pub struct Track {
    /// The id, unique within `kind`.
    pub id: TrackId,
    /// What the track carries.
    pub kind: TrackKind,
    /// The language tag, cleaned and capped at [`MAX_TAG_BYTES`].
    pub lang: Option<String>,
    /// The title, cleaned and capped at [`MAX_TEXT_BYTES`].
    pub title: Option<String>,
    /// The file marks it as the default track.
    pub default: bool,
    /// The file marks it as forced.
    pub forced: bool,
    /// It comes from a separate file (`sub-add`, `audio-add`).
    pub external: bool,
    /// It is playing.
    pub selected: bool,
}

impl std::fmt::Debug for Track {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Track")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("lang", &hidden(self.lang.as_ref()))
            .field("title", &hidden(self.title.as_ref()))
            .field("default", &self.default)
            .field("forced", &self.forced)
            .field("external", &self.external)
            .field("selected", &self.selected)
            .finish()
    }
}

/// The `track-list` property: at most [`MAX_LIST_ENTRIES`] tracks.
/// Entries with a missing or out-of-range id, an unknown kind, or an id
/// already seen for their kind are dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackList {
    /// The tracks, in mpv's order.
    pub tracks: Vec<Track>,
    /// mpv listed more entries than were looked at.
    pub truncated: bool,
}

impl TrackList {
    /// The tracks of one kind.
    pub fn of_kind(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(move |t| t.kind == kind)
    }

    /// The first selected track of one kind.
    #[must_use]
    pub fn selected(&self, kind: TrackKind) -> Option<&Track> {
        self.of_kind(kind).find(|t| t.selected)
    }

    pub(crate) fn decode(v: &Value) -> Option<Self> {
        let entries = v.as_array()?;
        let looked_at = entries.len().min(MAX_LIST_ENTRIES);
        let mut seen = HashSet::new();
        let tracks = entries[..looked_at]
            .iter()
            .filter_map(|e| {
                let e = e.as_object()?;
                let track = Track {
                    id: TrackId::decode(e.get("id")?)?,
                    kind: TrackKind::decode(e.get("type")?)?,
                    lang: text(e, "lang", MAX_TAG_BYTES),
                    title: text(e, "title", MAX_TEXT_BYTES),
                    default: flag(e, "default"),
                    forced: flag(e, "forced"),
                    external: flag(e, "external"),
                    selected: flag(e, "selected"),
                };
                seen.insert((track.kind, track.id)).then_some(track)
            })
            .collect();
        Some(Self {
            tracks,
            truncated: entries.len() > looked_at,
        })
    }
}

/// One entry of the chapter list. `Debug` shows the length of its
/// title, never the text.
#[derive(Clone, PartialEq)]
pub struct Chapter {
    /// The title, cleaned and capped at [`MAX_TEXT_BYTES`].
    pub title: Option<String>,
    /// Where it starts.
    pub time: MediaTime,
}

impl std::fmt::Debug for Chapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chapter")
            .field("title", &hidden(self.title.as_ref()))
            .field("time", &self.time)
            .finish()
    }
}

/// The `chapter-list` property: at most [`MAX_LIST_ENTRIES`] chapters,
/// by their start. Entries without a valid time are dropped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChapterList {
    /// The chapters, in mpv's order.
    pub chapters: Vec<Chapter>,
    /// mpv listed more entries than were looked at.
    pub truncated: bool,
}

impl ChapterList {
    pub(crate) fn decode(v: &Value) -> Option<Self> {
        let entries = v.as_array()?;
        let looked_at = entries.len().min(MAX_LIST_ENTRIES);
        let mut chapters: Vec<Chapter> = entries[..looked_at]
            .iter()
            .filter_map(|e| {
                let e = e.as_object()?;
                Some(Chapter {
                    title: text(e, "title", MAX_TEXT_BYTES),
                    time: MediaTime::from_mpv(e.get("time")?)?,
                })
            })
            .collect();
        // mpv sorts them (checked on 0.42 with a file listing them out of
        // order); chapter steps rely on it, so a reply that is not sorted
        // is.
        chapters.sort_by(|a, b| a.time.as_secs().total_cmp(&b.time.as_secs()));
        Some(Self {
            chapters,
            truncated: entries.len() > looked_at,
        })
    }
}

/// The `metadata` property: at most [`MAX_METADATA_ENTRIES`] tags.
/// Keys are cleaned and capped at [`MAX_TAG_BYTES`], values at
/// [`MAX_TEXT_BYTES`]; tags whose key or value is empty after cleaning,
/// or whose value is not text, are dropped, and so is a key that cleans
/// to one already kept. `Debug` shows how many tags there are, never
/// their keys or values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// The tags, sorted by mpv's key.
    pub tags: Vec<(String, String)>,
    /// mpv sent more tags than were looked at.
    pub truncated: bool,
}

impl std::fmt::Debug for Metadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Metadata")
            .field("tags", &self.tags.len())
            .field("truncated", &self.truncated)
            .finish()
    }
}

impl Metadata {
    /// The value of the first tag named `key`, ignoring ASCII case.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn decode(v: &Value) -> Option<Self> {
        let map = v.as_object()?;
        let mut keys = HashSet::new();
        let tags = map
            .iter()
            .take(MAX_METADATA_ENTRIES)
            .filter_map(|(k, v)| {
                let key = clean(k, MAX_TAG_BYTES)?;
                let value = clean(v.as_str()?, MAX_TEXT_BYTES)?;
                keys.insert(key.clone()).then_some((key, value))
            })
            .collect();
        Some(Self {
            tags,
            truncated: map.len() > MAX_METADATA_ENTRIES,
        })
    }
}

fn text(e: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    clean(e.get(key)?.as_str()?, max)
}

fn flag(e: &Map<String, Value>, key: &str) -> bool {
    e.get(key).and_then(Value::as_bool).unwrap_or(false)
}
