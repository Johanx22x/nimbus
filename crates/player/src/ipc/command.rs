// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Typed commands and their encoding as JSON arrays.

use std::fmt;
use std::path::Path;

use serde_json::{Value, json};

use super::MAX_TEXT_BYTES;
use super::property::{MediaTime, Property, TrackSelection};
use super::text::clean;
use super::tracks::TrackId;

/// The longest file path accepted as a [`Target`], in bytes.
const MAX_PATH_BYTES: usize = 4096;

/// The longest loopback URL accepted as a [`Target`], in bytes.
const MAX_URL_BYTES: usize = 2048;

/// The volume range accepted by [`Setting::Volume`]; mpv's own
/// `volume-max` default is 130.
const VOLUME: std::ops::RangeInclusive<f64> = 0.0..=130.0;

/// The speed range accepted by [`Setting::Speed`].
const SPEED: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// What mpv may load: an absolute local path, or a URL on the loopback
/// interface. Nothing else reaches `loadfile`, `sub-add` or `audio-add`,
/// so mpv's other protocols (`av://`, `fd://`, `edl://`, `memory://`,
/// remote hosts) cannot be named. Its `Debug` output never shows the
/// path or the URL, which may hold a token.
#[derive(Clone, PartialEq, Eq)]
pub struct Target(TargetKind);

#[derive(Clone, PartialEq, Eq)]
enum TargetKind {
    File(String),
    Loopback(String),
}

/// Why a path or URL is not a [`Target`]. It never repeats the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TargetError {
    /// The path is not valid UTF-8, which the JSON protocol cannot carry.
    #[error("the path is not valid UTF-8")]
    NotUtf8,
    /// The path is relative.
    #[error("the path is not absolute")]
    NotAbsolute,
    /// The URL is not `http://` on 127.0.0.1 or `[::1]` with a port.
    #[error("the URL is not a loopback http URL with a port")]
    NotLoopback,
    /// A control character in a path, or a character a URL may not hold.
    #[error("the path or URL holds a character that is not allowed")]
    BadCharacter,
    /// Over 4 KiB for a path, 2 KiB for a URL.
    #[error("the path or URL is too long")]
    TooLong,
}

impl Target {
    /// An absolute path to a local file.
    ///
    /// # Errors
    ///
    /// When the path is not UTF-8, not absolute, too long, or holds a
    /// control character.
    pub fn file(path: &Path) -> Result<Self, TargetError> {
        let s = path.to_str().ok_or(TargetError::NotUtf8)?;
        if !s.starts_with('/') {
            return Err(TargetError::NotAbsolute);
        }
        if s.len() > MAX_PATH_BYTES {
            return Err(TargetError::TooLong);
        }
        if s.chars().any(char::is_control) {
            return Err(TargetError::BadCharacter);
        }
        Ok(Self(TargetKind::File(s.to_owned())))
    }

    /// An `http://` URL on 127.0.0.1 or `[::1]`, with an explicit port
    /// and a path.
    ///
    /// # Errors
    ///
    /// When the scheme, host or port is not that, the URL is too long, or
    /// it holds a character outside the URL set (no spaces, quotes,
    /// angle brackets, backslashes or controls).
    pub fn loopback(url: &str) -> Result<Self, TargetError> {
        if url.len() > MAX_URL_BYTES {
            return Err(TargetError::TooLong);
        }
        let rest = url
            .strip_prefix("http://127.0.0.1:")
            .or_else(|| url.strip_prefix("http://[::1]:"))
            .ok_or(TargetError::NotLoopback)?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (port, path) = rest.split_at(digits);
        if digits > 5 || !port.parse::<u16>().is_ok_and(|p| p > 0) || !path.starts_with('/') {
            return Err(TargetError::NotLoopback);
        }
        if !path.bytes().all(url_byte) {
            return Err(TargetError::BadCharacter);
        }
        Ok(Self(TargetKind::Loopback(url.to_owned())))
    }

    /// Whether this is a local file.
    #[must_use]
    pub fn is_file(&self) -> bool {
        matches!(self.0, TargetKind::File(_))
    }

    fn as_str(&self) -> &str {
        match &self.0 {
            TargetKind::File(s) | TargetKind::Loopback(s) => s,
        }
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            TargetKind::File(_) => f.write_str("Target::File(..)"),
            TargetKind::Loopback(_) => f.write_str("Target::Loopback(..)"),
        }
    }
}

/// Unreserved and reserved URL characters, and `%` for escapes.
fn url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&b)
}

/// How `loadfile` places the file in the playlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadMode {
    /// Stop what plays and play this (`replace`).
    Replace,
    /// Add it at the end (`append`).
    Append,
    /// Add it at the end, and play it if nothing plays (`append+play`).
    AppendPlay,
}

/// Where `seek` goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeekTarget {
    /// To this time.
    Absolute(MediaTime),
    /// This many seconds forward, or back when negative; finite and
    /// under 48 hours either way.
    Relative(f64),
    /// To this percentage of the file, 0 to 100.
    Percent(f64),
}

/// How exact a seek is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPrecision {
    /// mpv's default for the kind of seek.
    Default,
    /// To a keyframe (fast).
    Keyframes,
    /// To the exact frame (slower).
    Exact,
}

/// `hr-seek`: when seeks are exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HrSeek {
    /// `default`: exact for absolute seeks only.
    Default,
    /// `yes`: always exact.
    Yes,
    /// `no`: never exact.
    No,
    /// `absolute`: exact for absolute seeks.
    Absolute,
}

/// A property set with `set_property`, with a value of its own type.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Setting {
    /// `pause`.
    Pause(bool),
    /// `mute`.
    Mute(bool),
    /// `volume`, 0 to 130.
    Volume(f64),
    /// `speed`, 0.25 to 4.
    Speed(f64),
    /// `sid`.
    Sid(TrackSelection),
    /// `aid`.
    Aid(TrackSelection),
    /// `vid`.
    Vid(TrackSelection),
    /// `force-media-title`, cleaned and capped like text from mpv. A
    /// title with nothing visible left is refused: mpv would read an
    /// empty one as unset and show the file name, which for a stream is
    /// taken from its URL.
    ForceMediaTitle(String),
    /// `hr-seek`.
    HrSeek(HrSeek),
}

/// A property `cycle` steps through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cyclable {
    /// `pause`.
    Pause,
    /// `mute`.
    Mute,
    /// `sub`: the subtitle track, then none.
    Sub,
    /// `audio`: the audio track.
    Audio,
    /// `video`: the video track.
    Video,
}

/// Which way `cycle` steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// `up`.
    Up,
    /// `down`.
    Down,
}

/// What `sub-add` and `audio-add` do with the new track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddFlag {
    /// Select it (`select`).
    Select,
    /// Leave the choice to mpv (`auto`).
    Auto,
    /// Select an already added track of the same file instead of adding
    /// it again (`cached`).
    Cached,
}

/// A command for mpv. Each is sent as a JSON array with one argument
/// per element.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// `loadfile`.
    LoadFile {
        /// What to load.
        target: Target,
        /// Where it goes in the playlist.
        mode: LoadMode,
    },
    /// `seek`.
    Seek {
        /// Where to.
        to: SeekTarget,
        /// How exact.
        precision: SeekPrecision,
    },
    /// `set_property`.
    Set(Setting),
    /// `get_property`; the reply holds the checked value.
    Get(Property),
    /// `cycle`.
    Cycle {
        /// The property.
        property: Cyclable,
        /// Which way.
        direction: Direction,
    },
    /// `sub-add`.
    SubAdd {
        /// The subtitle file.
        target: Target,
        /// Whether to select it.
        flag: AddFlag,
        /// A title for the track list, cleaned and capped.
        title: Option<String>,
        /// A language tag, cleaned and capped.
        lang: Option<String>,
    },
    /// `audio-add`.
    AudioAdd {
        /// The audio file.
        target: Target,
        /// Whether to select it.
        flag: AddFlag,
        /// A title for the track list, cleaned and capped.
        title: Option<String>,
        /// A language tag, cleaned and capped.
        lang: Option<String>,
    },
    /// `sub-remove`: an external subtitle track.
    SubRemove(TrackId),
    /// `audio-remove`: an external audio track.
    AudioRemove(TrackId),
    /// `stop`: unload the file and go idle.
    Stop,
    /// `quit`, with an exit code.
    Quit(Option<u8>),
}

/// Why a command could not be encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EncodeError {
    /// A number is not finite or out of the command's range.
    #[error("{0} is out of range")]
    OutOfRange(&'static str),
    /// A text argument has nothing visible left after cleaning.
    #[error("{0} is empty")]
    Empty(&'static str),
}

impl Command {
    /// The command's name, safe to log: never an argument.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::LoadFile { .. } => "loadfile",
            Self::Seek { .. } => "seek",
            Self::Set(_) => "set_property",
            Self::Get(_) => "get_property",
            Self::Cycle { .. } => "cycle",
            Self::SubAdd { .. } => "sub-add",
            Self::AudioAdd { .. } => "audio-add",
            Self::SubRemove(_) => "sub-remove",
            Self::AudioRemove(_) => "audio-remove",
            Self::Stop => "stop",
            Self::Quit(_) => "quit",
        }
    }

    /// The command as the array mpv receives: the name, then one element
    /// per argument.
    pub(crate) fn args(&self) -> Result<Vec<Value>, EncodeError> {
        let name = json!(self.name());
        Ok(match self {
            Self::LoadFile { target, mode } => {
                let mode = match mode {
                    LoadMode::Replace => "replace",
                    LoadMode::Append => "append",
                    LoadMode::AppendPlay => "append+play",
                };
                vec![name, json!(target.as_str()), json!(mode)]
            }
            Self::Seek { to, precision } => {
                let (secs, mode) = match *to {
                    SeekTarget::Absolute(t) => (t.as_secs(), "absolute"),
                    SeekTarget::Relative(s) => {
                        if !(s.is_finite() && s.abs() < super::MAX_MEDIA_SECONDS) {
                            return Err(EncodeError::OutOfRange("seek offset"));
                        }
                        (s, "relative")
                    }
                    SeekTarget::Percent(p) => {
                        if !(0.0..=100.0).contains(&p) {
                            return Err(EncodeError::OutOfRange("seek percentage"));
                        }
                        (p, "absolute-percent")
                    }
                };
                let flags = match precision {
                    SeekPrecision::Default => mode.to_owned(),
                    SeekPrecision::Keyframes => format!("{mode}+keyframes"),
                    SeekPrecision::Exact => format!("{mode}+exact"),
                };
                vec![name, json!(secs), json!(flags)]
            }
            Self::Set(setting) => {
                let (prop, value) = setting.encode()?;
                vec![name, json!(prop), value]
            }
            Self::Get(property) => vec![name, json!(property.name())],
            Self::Cycle {
                property,
                direction,
            } => {
                let prop = match property {
                    Cyclable::Pause => "pause",
                    Cyclable::Mute => "mute",
                    Cyclable::Sub => "sub",
                    Cyclable::Audio => "audio",
                    Cyclable::Video => "video",
                };
                let dir = match direction {
                    Direction::Up => "up",
                    Direction::Down => "down",
                };
                vec![name, json!(prop), json!(dir)]
            }
            Self::SubAdd {
                target,
                flag,
                title,
                lang,
            }
            | Self::AudioAdd {
                target,
                flag,
                title,
                lang,
            } => {
                let flag = match flag {
                    AddFlag::Select => "select",
                    AddFlag::Auto => "auto",
                    AddFlag::Cached => "cached",
                };
                let title = title.as_deref().and_then(|t| clean(t, MAX_TEXT_BYTES));
                let lang = lang.as_deref().and_then(|l| clean(l, super::MAX_TAG_BYTES));
                let mut args = vec![name, json!(target.as_str()), json!(flag)];
                // Positional: a language needs a title before it.
                if title.is_some() || lang.is_some() {
                    args.push(json!(title.unwrap_or_default()));
                }
                if let Some(lang) = lang {
                    args.push(json!(lang));
                }
                args
            }
            Self::SubRemove(id) | Self::AudioRemove(id) => vec![name, json!(id.get())],
            Self::Stop => vec![name],
            Self::Quit(code) => {
                let mut args = vec![name];
                if let Some(code) = code {
                    args.push(json!(code));
                }
                args
            }
        })
    }
}

impl Setting {
    fn encode(&self) -> Result<(&'static str, Value), EncodeError> {
        Ok(match self {
            Self::Pause(b) => ("pause", json!(b)),
            Self::Mute(b) => ("mute", json!(b)),
            Self::Volume(v) => {
                if !VOLUME.contains(v) {
                    return Err(EncodeError::OutOfRange("volume"));
                }
                ("volume", json!(v))
            }
            Self::Speed(s) => {
                if !SPEED.contains(s) {
                    return Err(EncodeError::OutOfRange("speed"));
                }
                ("speed", json!(s))
            }
            Self::Sid(t) => ("sid", selection(*t)),
            Self::Aid(t) => ("aid", selection(*t)),
            Self::Vid(t) => ("vid", selection(*t)),
            Self::ForceMediaTitle(t) => (
                "force-media-title",
                json!(clean(t, MAX_TEXT_BYTES).ok_or(EncodeError::Empty("media title"))?),
            ),
            Self::HrSeek(h) => (
                "hr-seek",
                json!(match h {
                    HrSeek::Default => "default",
                    HrSeek::Yes => "yes",
                    HrSeek::No => "no",
                    HrSeek::Absolute => "absolute",
                }),
            ),
        })
    }
}

fn selection(t: TrackSelection) -> Value {
    match t {
        TrackSelection::Off => json!("no"),
        TrackSelection::Auto => json!("auto"),
        TrackSelection::Id(id) => json!(id.get()),
    }
}

/// One request line: `{"command": [...], "request_id": id}` and a
/// newline. `serde_json` escapes every control character, so the line
/// holds no other newline.
pub(crate) fn request_line(args: &[Value], request_id: u64) -> Vec<u8> {
    let mut line = serde_json::to_vec(&json!({"command": args, "request_id": request_id}))
        .expect("a JSON value with string keys always serialises");
    line.push(b'\n');
    line
}
