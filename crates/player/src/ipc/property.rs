// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The properties this crate reads, and their checked values.

use serde_json::Value;

use super::text::clean;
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

/// The name of an mpv option read back as a property (`--name` is
/// readable as `name`): lowercase ASCII letters, digits, `-` and `/`,
/// at most 64 bytes. Checked when the constant is built, so a bad name
/// fails to compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OptionName(&'static str);

impl OptionName {
    /// `name` as an option name.
    ///
    /// # Panics
    ///
    /// When `name` is empty, longer than 64 bytes, or holds a character
    /// outside `a-z`, `0-9`, `-` and `/`. In a `const` this is a compile
    /// error.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        let bytes = name.as_bytes();
        assert!(!bytes.is_empty() && bytes.len() <= 64, "option name length");
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            assert!(
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'/',
                "option name character"
            );
            i += 1;
        }
        Self(name)
    }

    /// The name as mpv spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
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
            Self::Option(_) => PropertyValue::Scalar(Scalar::decode(v)?),
        })
    }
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

/// A checked property value.
#[derive(Clone, Debug, PartialEq)]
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
}

/// A scalar option value.
#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    /// A flag.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A finite number.
    Float(f64),
    /// Text, cleaned and capped; empty when nothing visible is left.
    Text(String),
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
            Value::Null | Value::Array(_) | Value::Object(_) => return None,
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
