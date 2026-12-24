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
//!
//! Two platforms:
//!
//! - **Unix** (Linux): mpv in its own window or the player helper
//!   ([`HelperPlayer`], frames in Nimbus's window), in a sandbox
//!   (`process::sandbox`), over a socket pair.
//! - **Windows**: mpv in its own window only (ADR 0040), in a job object,
//!   over a private pipe. The helper, its frames (`frames`) and the
//!   sandbox are not built there.

#[cfg(not(any(unix, windows)))]
compile_error!("the player runs on Unix and Windows only");

mod clock;
mod contract;
mod fake;
#[cfg(unix)]
pub mod frames;
pub mod ipc;
mod mpv;
pub mod process;
mod session_end;
#[cfg(test)]
mod test_paths;

pub use clock::{COVER_SLACK, OVERRUN_SECS, Sample, WatchClock, WatchProgress};
pub use contract::{
    Control, EndReason, ExternalTrack, Failure, LoadId, Location, MAX_EXTERNAL_TRACKS, Media,
    MediaError, Player, PlayerError, PlayerEvent, SeekTo, Snapshot, VideoOutput,
};
pub use fake::{Call, FAKE_TICK, FakeMedia, FakeOutcome, FakePlayer};
#[cfg(all(unix, feature = "test-support"))]
pub use frames::testing;
#[cfg(unix)]
pub use frames::{FrameNotice, FramePresentation, FrameRelease, FrameSink, is_readable};
#[cfg(unix)]
pub use mpv::HelperPlayer;
pub use mpv::{MpvPlayer, PUBLISH_EVERY};
pub use session_end::SessionEnd;
