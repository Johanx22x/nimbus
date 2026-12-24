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

// The mpv process, its IPC socket, the player helper and the sandbox are
// written for Unix (Linux for the helper and the sandbox). On Windows mpv
// will run in its own window over a named pipe, without the helper; until
// then this crate does not build there.
#[cfg(not(unix))]
compile_error!(
    "the player runs mpv over Unix sockets and Linux sandboxes: not ported to Windows yet"
);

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
