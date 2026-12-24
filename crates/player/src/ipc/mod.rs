// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! mpv's JSON IPC protocol, over any byte stream.
//!
//! [`connect`] takes the two halves of a stream (a Unix socket, a
//! socketpair, or an in-memory pipe in tests) and returns a [`Client`]
//! that sends typed [`Command`]s and an [`EventLoop`] that reads mpv's
//! lines on a thread of the caller's choosing. Nothing here starts a
//! process or opens a socket.
//!
//! mpv parses hostile media, so everything it sends is treated as
//! hostile too (docs/process.md, "Security baseline"):
//!
//! - a line is at most [`MAX_LINE_BYTES`]; a longer one is skipped
//!   without being kept;
//! - at most [`MAX_PENDING`] requests wait for a reply, and a reply is
//!   matched to its request by `request_id`, in any order;
//! - events are typed, and the ones this crate does not know are dropped
//!   and counted ([`Stats`]);
//! - numbers are range-checked: times are finite, not negative and under
//!   48 hours ([`MediaTime`]);
//! - track, chapter and metadata lists are capped ([`MAX_LIST_ENTRIES`]),
//!   and every string goes through `domain::text::single_line` and a
//!   length cap before it leaves this module.
//!
//! Commands are sent as JSON arrays, one argument per element, so mpv
//! never splits or parses an argument as a command line. What may be
//! loaded is limited to an absolute file path or a loopback URL
//! ([`Target`]), and neither is ever shown in `Debug` output or errors.

mod client;
mod command;
mod frame;
mod message;
mod property;
mod text;
mod tracks;

pub use client::{Client, EndCause, Ended, Error, EventLoop, ObserverId, Stats, Ticket, connect};
pub use command::{
    AddFlag, Command, Cyclable, Demuxer, Demuxers, Direction, EncodeError, FileOptions, FontsDir,
    HrSeek, LoadMode, MediaTitle, ScreenshotKind, SeekPrecision, SeekTarget, Setting, Step, Target,
    TargetError,
};
pub use frame::{Frame, LineReader};
pub use message::{EndReason, Event, MpvError, PlaylistEntryId};
pub use property::{MediaTime, OptionName, Property, PropertyValue, Scalar, TrackSelection};
pub(crate) use text::clean as clean_text;
pub use tracks::{Chapter, ChapterList, Metadata, Track, TrackId, TrackKind, TrackList};

/// The longest line read from mpv, without its newline: 1 MiB.
pub const MAX_LINE_BYTES: usize = 1 << 20;

/// The most requests waiting for a reply at once.
pub const MAX_PENDING: usize = 256;

/// The most properties observed at once.
pub const MAX_OBSERVERS: usize = 64;

/// The most entries kept from a track or chapter list.
pub const MAX_LIST_ENTRIES: usize = 256;

/// The most entries kept from a metadata map.
pub const MAX_METADATA_ENTRIES: usize = 64;

/// The longest text kept from mpv (titles, `media-title`, metadata
/// values, option values), in bytes.
pub const MAX_TEXT_BYTES: usize = 512;

/// The longest track language or metadata key kept, in bytes.
pub const MAX_TAG_BYTES: usize = 64;

/// The longest media time accepted, in seconds: 48 hours, exclusive.
pub const MAX_MEDIA_SECONDS: f64 = 48.0 * 3600.0;

#[cfg(test)]
mod tests;
