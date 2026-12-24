// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video player control: mpv over JSON IPC, later embedded.
//!
//! [`Player`] is the contract the app uses: open a file or a stream,
//! drive playback, and read a coalesced [`Snapshot`] and discrete
//! [`PlayerEvent`]s. [`MpvPlayer`] implements it with an external mpv,
//! [`FakePlayer`] with a scriptable timeline for tests. [`WatchClock`]
//! decides when an episode counts as watched (ADR 0024).
//!
//! Underneath, [`ipc`] speaks mpv's JSON IPC protocol over any byte
//! stream, and [`process`] finds, checks, starts and stops the mpv
//! process and hands [`ipc`] its socket.

mod clock;
mod contract;
mod fake;
pub mod frames;
pub mod ipc;
mod mpv;
pub mod process;

pub use clock::{COVER_SLACK, OVERRUN_SECS, Sample, WatchClock, WatchProgress};
pub use contract::{
    Control, EndReason, ExternalTrack, Failure, LoadId, Location, MAX_EXTERNAL_TRACKS, Media,
    MediaError, Player, PlayerError, PlayerEvent, SeekTo, Snapshot, VideoOutput,
};
pub use fake::{Call, FAKE_TICK, FakeMedia, FakeOutcome, FakePlayer};
#[cfg(feature = "test-support")]
pub use frames::testing;
pub use frames::{
    FrameNotice, FramePresentation, FrameRelease, FrameSink, SessionEnd, is_readable,
};
pub use mpv::{HelperPlayer, MpvPlayer, PUBLISH_EVERY};
