// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The properties this crate reads, and their checked values.

use serde_json::Value;

use super::text::{Hidden, clean, hidden};
use super::tracks::{ChapterList, Metadata, TrackId, TrackList};
use super::{MAX_MEDIA_SECONDS, MAX_TEXT_BYTES};

/// A point or a length in a media file, in seconds: finite, not
/// negative, and under [`MAX_MEDIA_SECONDS`].
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Default)]
pub struct MediaTime(f64);

impl MediaTime {
    /// The start.
    pub const ZERO: Self = Self(0.0);

    /// `secs` if it is a valid media time.
    #[must_use]
    pub fn from_secs(secs: f64) -> Option<Self> {
        (secs.is_finite() && (0.0..MAX_MEDIA_SECONDS).contains(&secs)).then_some(Self(secs + 0.0))
    }

    /// The time in seconds.
    #[must_use]
    pub fn as_secs(self) -> f64 {
        self.0
    }

    /// A time reported by mpv. mpv reports a position a few
    /// milliseconds before zero around the start of some files (audio
    /// delay, B-frames), so values in (-1, 0) are read as zero; anything
    /// else outside the range is refused.
    pub(crate) fn from_mpv(v: &Value) -> Option<Self> {
        let secs = v.as_f64()?;
        if secs < 0.0 && secs > -1.0 {
            return Some(Self::ZERO);
        }
        Self::from_secs(secs)
    }
}

/// The name of an mpv option read back as a property, in mpv's
/// `options/` namespace (`--name` is readable as `options/name`).
///
/// Only the namespace can be named, so a property that holds the
/// current file's path or URL (`path`, `stream-open-filename`,
/// `filename`) never can. Options that may hold credentials, headers or
/// other files to open are refused too ([`OptionName::DENIED`]): the
/// user's own configuration may set them. After the prefix: lowercase
/// ASCII letters, digits and `-`, 1 to 56 bytes. Checked when the
/// constant is built, so a bad name fails to compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OptionName(&'static str);

/// The namespace every [`OptionName`] starts with.
const OPTIONS_PREFIX: &[u8] = b"options/";

impl OptionName {
    /// Options never read back: they may hold credentials or headers
    /// (`http-header-fields`, `http-proxy`, `referrer`, the raw `*-o`
    /// option lists, `script-opts`) or name other files and URLs to
    /// open (`playlist`, `external-files`, `sub-files`, `audio-files`,
    /// `cover-art-files`). `demuxer-lavf-o` is not among them: the
    /// launch set replaces it with the demuxer allowlist and reads it
    /// back.
    pub const DENIED: [&'static str; 11] = [
        "http-header-fields",
        "http-proxy",
        "referrer",
        "ytdl-raw-options",
        "stream-lavf-o",
        "script-opts",
        "playlist",
        "external-files",
        "sub-files",
        "audio-files",
        "cover-art-files",
    ];

    /// `name` as an option name.
    ///
    /// # Panics
    ///
    /// When `name` does not start with `options/`, the rest is empty,
    /// longer than 56 bytes or holds a character outside `a-z`, `0-9`
    /// and `-`, or it names an option in [`OptionName::DENIED`]. In a
    /// `const` this is a compile error.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        let bytes = name.as_bytes();
        assert!(starts_with(bytes, OPTIONS_PREFIX), "option name prefix");
        let rest = bytes.len() - OPTIONS_PREFIX.len();
        assert!(rest > 0 && rest <= 56, "option name length");
        let mut i = OPTIONS_PREFIX.len();
        while i < bytes.len() {
            let b = bytes[i];
            assert!(
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-',
                "option name character"
            );
            i += 1;
        }
        let mut d = 0;
        while d < Self::DENIED.len() {
            assert!(
                !ends_as(bytes, OPTIONS_PREFIX.len(), Self::DENIED[d].as_bytes()),
                "option name denied"
            );
            d += 1;
        }
        Self(name)
    }

    /// The name as mpv spells it, with its `options/` prefix.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

const fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    if bytes.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if bytes[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `bytes[from..]` is exactly `want`.
const fn ends_as(bytes: &[u8], from: usize, want: &[u8]) -> bool {
    if bytes.len() - from != want.len() {
        return false;
    }
    let mut i = 0;
    while i < want.len() {
        if bytes[from + i] != want[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A property this crate can read or observe. Each has one decoder that
/// checks the value's type and range. Properties that hold a path or a
/// URL (`path`, `stream-open-filename`, `external-filename`) are left
/// out on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Property {
    /// `time-pos`: the position in the current file.
    TimePos,
    /// `duration`: the length of the current file.
    Duration,
    /// `pause`.
    Pause,
    /// `mute`.
    Mute,
    /// `volume`, 0 to 1000.
    Volume,
    /// `speed`, 0.01 to 100.
    Speed,
    /// `idle-active`: no file is loaded.
    IdleActive,
    /// `eof-reached`: playback stopped at the end (with `keep-open`).
    EofReached,
    /// `seeking`.
    Seeking,
    /// `paused-for-cache`: waiting for data.
    PausedForCache,
    /// `cache-buffering-state`, a percentage.
    CacheBufferingState,
    /// `chapter`: the current chapter index.
    Chapter,
    /// `sid`: the selected subtitle track.
    Sid,
    /// `aid`: the selected audio track.
    Aid,
    /// `vid`: the selected video track.
    Vid,
    /// `track-list`.
    TrackList,
    /// `chapter-list`.
    ChapterList,
    /// `media-title`.
    MediaTitle,
    /// `metadata`: the file's tags.
    Metadata,
    /// `hwdec-current`: the hardware decoder in use, `no` for software.
    HwdecCurrent,
    /// An option, read back as a scalar.
    Option(OptionName),
}

impl Property {
    /// The name mpv knows the property by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TimePos => "time-pos",
            Self::Duration => "duration",
            Self::Pause => "pause",
            Self::Mute => "mute",
            Self::Volume => "volume",
            Self::Speed => "speed",
            Self::IdleActive => "idle-active",
            Self::EofReached => "eof-reached",
            Self::Seeking => "seeking",
            Self::PausedForCache => "paused-for-cache",
            Self::CacheBufferingState => "cache-buffering-state",
            Self::Chapter => "chapter",
            Self::Sid => "sid",
            Self::Aid => "aid",
            Self::Vid => "vid",
            Self::TrackList => "track-list",
            Self::ChapterList => "chapter-list",
            Self::MediaTitle => "media-title",
            Self::Metadata => "metadata",
            Self::HwdecCurrent => "hwdec-current",
            Self::Option(name) => name.as_str(),
        }
    }

    /// `v` checked as this property's value; `None` when its type or
    /// range is wrong.
    pub(crate) fn decode(self, v: &Value) -> Option<PropertyValue> {
        Some(match self {
            Self::TimePos | Self::Duration => PropertyValue::Time(MediaTime::from_mpv(v)?),
            Self::Pause
            | Self::Mute
            | Self::IdleActive
            | Self::EofReached
            | Self::Seeking
            | Self::PausedForCache => PropertyValue::Flag(v.as_bool()?),
            Self::Volume => PropertyValue::Number(in_range(v, 0.0, 1000.0)?),
            Self::Speed => PropertyValue::Number(in_range(v, 0.01, 100.0)?),
            Self::CacheBufferingState => {
                PropertyValue::Percent(u8::try_from(v.as_u64()?).ok().filter(|p| *p <= 100)?)
            }
            Self::Chapter => chapter(v)?,
            Self::Sid | Self::Aid | Self::Vid => PropertyValue::Track(TrackSelection::decode(v)?),
            Self::TrackList => PropertyValue::Tracks(TrackList::decode(v)?),
            Self::ChapterList => PropertyValue::Chapters(ChapterList::decode(v)?),
            Self::MediaTitle => PropertyValue::Text(clean(v.as_str()?, MAX_TEXT_BYTES)),
            Self::Metadata => PropertyValue::Metadata(Metadata::decode(v)?),
            Self::HwdecCurrent => PropertyValue::Text(Some(hwdec_name(v.as_str()?)?)),
            Self::Option(_) => PropertyValue::Scalar(Scalar::decode(v)?),
        })
    }
}

/// A decoder name as mpv spells them (`nvdec`, `vaapi-copy`, `no`):
/// lowercase ASCII, digits and dashes, at most 32 bytes. Anything else
/// is refused rather than cleaned, since it is not one.
fn hwdec_name(s: &str) -> Option<String> {
    let ok = !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then(|| s.to_owned())
}

fn in_range(v: &Value, min: f64, max: f64) -> Option<f64> {
    let n = v.as_f64()?;
    (n.is_finite() && (min..=max).contains(&n)).then_some(n + 0.0)
}

/// mpv reports -1 before the first chapter, or when there are none.
fn chapter(v: &Value) -> Option<PropertyValue> {
    let n = v.as_i64()?;
    if n == -1 {
        return Some(PropertyValue::Chapter(None));
    }
    let n = u16::try_from(n).ok()?;
    (usize::from(n) < super::MAX_LIST_ENTRIES).then_some(PropertyValue::Chapter(Some(n)))
}

/// A checked property value. `Debug` never shows text from mpv, only
/// its length.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum PropertyValue {
    /// `time-pos`, `duration`.
    Time(MediaTime),
    /// The yes-or-no properties.
    Flag(bool),
    /// `volume`, `speed`: finite and in the property's range.
    Number(f64),
    /// `cache-buffering-state`: 0 to 100.
    Percent(u8),
    /// `chapter`: `None` before the first one or without chapters.
    Chapter(Option<u16>),
    /// `sid`, `aid`, `vid`.
    Track(TrackSelection),
    /// `track-list`.
    Tracks(TrackList),
    /// `chapter-list`.
    Chapters(ChapterList),
    /// `media-title`, cleaned; `None` when nothing visible is left.
    Text(Option<String>),
    /// `metadata`.
    Metadata(Metadata),
    /// An option's value.
    Scalar(Scalar),
    /// The playlist entry `loadfile` created.
    Entry(super::message::PlaylistEntryId),
}

impl std::fmt::Debug for PropertyValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Time(t) => f.debug_tuple("Time").field(t).finish(),
            Self::Flag(b) => f.debug_tuple("Flag").field(b).finish(),
            Self::Number(n) => f.debug_tuple("Number").field(n).finish(),
            Self::Percent(p) => f.debug_tuple("Percent").field(p).finish(),
            Self::Chapter(c) => f.debug_tuple("Chapter").field(c).finish(),
            Self::Track(t) => f.debug_tuple("Track").field(t).finish(),
            Self::Tracks(t) => f.debug_tuple("Tracks").field(t).finish(),
            Self::Chapters(c) => f.debug_tuple("Chapters").field(c).finish(),
            Self::Text(t) => f.debug_tuple("Text").field(&hidden(t.as_ref())).finish(),
            Self::Metadata(m) => f.debug_tuple("Metadata").field(m).finish(),
            Self::Scalar(s) => f.debug_tuple("Scalar").field(s).finish(),
            Self::Entry(e) => f.debug_tuple("Entry").field(e).finish(),
        }
    }
}

/// A scalar option value. `Debug` shows a text value's length only.
#[derive(Clone, PartialEq)]
pub enum Scalar {
    /// A flag.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A finite number.
    Float(f64),
    /// Text, cleaned and capped; empty when nothing visible is left.
    Text(String),
    /// A key-value list (`demuxer-lavf-o`): at most
    /// [`MAX_METADATA_ENTRIES`](super::MAX_METADATA_ENTRIES) pairs in
    /// mpv's key order, keys cleaned and capped like tags, values like
    /// text. A list with a value that is not text is refused.
    Pairs(Vec<(String, String)>),
    /// A list of text (`scripts`, `hwdec`): at most
    /// [`MAX_METADATA_ENTRIES`](super::MAX_METADATA_ENTRIES) items in
    /// mpv's order, each cleaned and capped like text. A list with an
    /// item that is not text (`vo`, `ao`) is refused.
    List(Vec<String>),
}

impl std::fmt::Debug for Scalar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bool(b) => f.debug_tuple("Bool").field(b).finish(),
            Self::Int(i) => f.debug_tuple("Int").field(i).finish(),
            Self::Float(x) => f.debug_tuple("Float").field(x).finish(),
            Self::Text(t) => f.debug_tuple("Text").field(&Hidden(t)).finish(),
            Self::Pairs(p) => f.debug_tuple("Pairs").field(&p.len()).finish(),
            Self::List(l) => f.debug_tuple("List").field(&l.len()).finish(),
        }
    }
}

impl Scalar {
    fn decode(v: &Value) -> Option<Self> {
        Some(match v {
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Self::Int(i),
                None => Self::Float(Some(n.as_f64()?).filter(|f| f.is_finite())?),
            },
            Value::String(s) => Self::Text(clean(s, MAX_TEXT_BYTES).unwrap_or_default()),
            Value::Object(map) => {
                if map.len() > super::MAX_METADATA_ENTRIES {
                    return None;
                }
                let mut pairs = Vec::with_capacity(map.len());
                for (k, v) in map {
                    let key = clean(k, super::MAX_TAG_BYTES)?;
                    let value = clean(v.as_str()?, MAX_TEXT_BYTES).unwrap_or_default();
                    pairs.push((key, value));
                }
                Self::Pairs(pairs)
            }
            Value::Array(items) => {
                if items.len() > super::MAX_METADATA_ENTRIES {
                    return None;
                }
                let list: Option<Vec<String>> = items
                    .iter()
                    .map(|v| Some(clean(v.as_str()?, MAX_TEXT_BYTES).unwrap_or_default()))
                    .collect();
                Self::List(list?)
            }
            Value::Null => return None,
        })
    }
}

/// Which track of a kind plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackSelection {
    /// None (`no`).
    Off,
    /// mpv's own choice (`auto`).
    Auto,
    /// This track.
    Id(TrackId),
}

impl TrackSelection {
    fn decode(v: &Value) -> Option<Self> {
        match v {
            Value::Bool(false) => Some(Self::Off),
            Value::String(s) if s == "no" => Some(Self::Off),
            Value::String(s) if s == "auto" => Some(Self::Auto),
            _ => TrackId::decode(v).map(Self::Id),
        }
    }
}
