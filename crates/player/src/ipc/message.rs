// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Lines from mpv: replies and events.

use serde_json::{Map, Value};

use super::property::{Property, PropertyValue};
use super::text::{clean, hidden};

/// The longest `file_error` text kept from an `end-file` event, in bytes.
const MAX_FILE_ERROR_BYTES: usize = 128;

/// The id of an observed property, chosen by this crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObserverId(pub(crate) u64);

impl ObserverId {
    /// The id as mpv sees it.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

/// mpv's id for a playlist entry: positive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlaylistEntryId(pub(crate) u64);

impl PlaylistEntryId {
    /// The id as a number.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn decode(v: Option<&Value>) -> Option<Self> {
        let id = v?.as_u64()?;
        (id > 0 && i64::try_from(id).is_ok()).then_some(Self(id))
    }
}

/// Why a file stopped playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// It reached its end (`eof`); with `keep-open` this comes only when
    /// the file is replaced or stopped.
    Eof,
    /// A command ended it (`stop`).
    Stop,
    /// mpv is quitting (`quit`).
    Quit,
    /// It failed to load or play (`error`).
    Error,
    /// It was a playlist or similar, replaced by its entries
    /// (`redirect`). With `--access-references=no` this should not
    /// happen.
    Redirect,
    /// Missing or a reason this crate does not know.
    Unknown,
}

impl EndReason {
    fn decode(v: Option<&Value>) -> Self {
        match v.and_then(Value::as_str) {
            Some("eof") => Self::Eof,
            Some("stop") => Self::Stop,
            Some("quit") => Self::Quit,
            Some("error") => Self::Error,
            Some("redirect") => Self::Redirect,
            _ => Self::Unknown,
        }
    }
}

/// An event from mpv, with every field checked. `Debug` shows the
/// length of mpv's error text, never the text.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A file is about to load (`start-file`).
    StartFile {
        /// Its playlist entry.
        entry: Option<PlaylistEntryId>,
    },
    /// The file loaded and playback begins (`file-loaded`).
    FileLoaded,
    /// Playback starts after a load or a seek (`playback-restart`).
    PlaybackRestart,
    /// A file was unloaded (`end-file`).
    EndFile {
        /// Why.
        reason: EndReason,
        /// Its playlist entry.
        entry: Option<PlaylistEntryId>,
        /// mpv's error text, cleaned and capped at 128 bytes.
        error: Option<String>,
    },
    /// A seek began (`seek`).
    Seek,
    /// No file is loaded (`idle`, which mpv deprecates in favour of
    /// observing `idle-active`).
    Idle,
    /// mpv is quitting (`shutdown`).
    Shutdown,
    /// An observed property changed (`property-change`).
    PropertyChange {
        /// The observer it was registered as.
        observer: ObserverId,
        /// The property.
        property: Property,
        /// The checked value; `None` when mpv says it is unavailable.
        value: Option<PropertyValue>,
    },
}

impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StartFile { entry } => f.debug_struct("StartFile").field("entry", entry).finish(),
            Self::FileLoaded => f.write_str("FileLoaded"),
            Self::PlaybackRestart => f.write_str("PlaybackRestart"),
            Self::EndFile {
                reason,
                entry,
                error,
            } => f
                .debug_struct("EndFile")
                .field("reason", reason)
                .field("entry", entry)
                .field("error", &hidden(error.as_ref()))
                .finish(),
            Self::Seek => f.write_str("Seek"),
            Self::Idle => f.write_str("Idle"),
            Self::Shutdown => f.write_str("Shutdown"),
            Self::PropertyChange {
                observer,
                property,
                value,
            } => f
                .debug_struct("PropertyChange")
                .field("observer", observer)
                .field("property", property)
                .field("value", value)
                .finish(),
        }
    }
}

/// An error mpv reported for a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MpvError {
    /// The property exists but has no value now.
    #[error("property unavailable")]
    PropertyUnavailable,
    /// No such property.
    #[error("property not found")]
    PropertyNotFound,
    /// The value has the wrong type for the property.
    #[error("unsupported format for the property")]
    PropertyFormat,
    /// The property could not be read or set.
    #[error("error accessing the property")]
    PropertyAccess,
    /// No such option.
    #[error("option not found")]
    OptionNotFound,
    /// A bad argument or request.
    #[error("invalid parameter")]
    InvalidParameter,
    /// The command failed.
    #[error("error running the command")]
    CommandFailed,
    /// The file could not be loaded.
    #[error("error loading the file")]
    LoadingFailed,
    /// The file's format is not one mpv reads.
    #[error("unrecognized file format")]
    UnknownFormat,
    /// mpv does not implement this.
    #[error("not implemented")]
    NotImplemented,
    /// An error text this crate does not know; never kept, since mpv
    /// may put anything there.
    #[error("another mpv error")]
    Other,
}

impl MpvError {
    fn from_text(s: &str) -> Self {
        match s {
            "property unavailable" => Self::PropertyUnavailable,
            "property not found" => Self::PropertyNotFound,
            "unsupported format for accessing property" => Self::PropertyFormat,
            "error accessing property" => Self::PropertyAccess,
            "option not found" => Self::OptionNotFound,
            "invalid parameter" => Self::InvalidParameter,
            "error running command" => Self::CommandFailed,
            "loading failed" | "error loading file" => Self::LoadingFailed,
            "unrecognized file format" => Self::UnknownFormat,
            "not implemented" => Self::NotImplemented,
            _ => Self::Other,
        }
    }
}

/// A line from mpv, parsed but not yet matched to a request or observer.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// A command's reply.
    Reply {
        /// The request it answers; 0 when mpv got a request without one.
        id: u64,
        /// The `data` on success.
        outcome: Result<Value, MpvError>,
    },
    /// A typed event.
    Event(Event),
    /// A `property-change`, to be decoded against its observer.
    PropertyChange {
        id: u64,
        name: String,
        data: Option<Value>,
    },
    /// An event mpv sends that this crate does not use.
    Ignored,
    /// An event this crate does not know.
    Unknown,
    /// Not JSON, not an object, or neither a reply nor an event.
    Invalid,
}

/// Events mpv sends unasked that carry nothing this crate uses.
const IGNORED_EVENTS: &[&str] = &[
    "audio-reconfig",
    "video-reconfig",
    "tick",
    "log-message",
    "client-message",
    "hook",
    "command-reply",
    "get-property-reply",
    "set-property-reply",
];

/// Parses one line. Invalid UTF-8 is replaced rather than refused: mpv
/// passes broken text from files through in corner cases, and one bad
/// title must not lose a whole track list.
pub(crate) fn parse(line: &[u8]) -> Incoming {
    let text = String::from_utf8_lossy(line);
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&text) else {
        return Incoming::Invalid;
    };
    if let Some(event) = obj.get("event") {
        let Some(name) = event.as_str() else {
            return Incoming::Invalid;
        };
        let name = name.to_owned();
        return event_from(&name, &mut obj);
    }
    let Some(error) = obj.get("error").and_then(Value::as_str) else {
        return Incoming::Invalid;
    };
    let outcome = if error == "success" {
        Ok(obj.remove("data").unwrap_or(Value::Null))
    } else {
        Err(MpvError::from_text(error))
    };
    let id = match obj.get("request_id") {
        None => 0,
        Some(id) => match id.as_u64() {
            Some(id) => id,
            None => return Incoming::Invalid,
        },
    };
    Incoming::Reply { id, outcome }
}

fn event_from(name: &str, obj: &mut Map<String, Value>) -> Incoming {
    let event = match name {
        "start-file" => Event::StartFile {
            entry: PlaylistEntryId::decode(obj.get("playlist_entry_id")),
        },
        "file-loaded" => Event::FileLoaded,
        "playback-restart" => Event::PlaybackRestart,
        "end-file" => Event::EndFile {
            reason: EndReason::decode(obj.get("reason")),
            entry: PlaylistEntryId::decode(obj.get("playlist_entry_id")),
            error: obj
                .get("file_error")
                .and_then(Value::as_str)
                .and_then(|e| clean(e, MAX_FILE_ERROR_BYTES)),
        },
        "seek" => Event::Seek,
        "idle" => Event::Idle,
        "shutdown" => Event::Shutdown,
        "property-change" => {
            let (Some(id), Some(prop)) = (
                obj.get("id").and_then(Value::as_u64),
                obj.get("name").and_then(Value::as_str),
            ) else {
                return Incoming::Invalid;
            };
            let name = prop.to_owned();
            let data = obj.remove("data").filter(|d| !d.is_null());
            return Incoming::PropertyChange { id, name, data };
        }
        _ if IGNORED_EVENTS.contains(&name) => return Incoming::Ignored,
        _ => return Incoming::Unknown,
    };
    Incoming::Event(event)
}
