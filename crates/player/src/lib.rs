// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video player control: mpv over JSON IPC, later embedded.
//!
//! [`WatchClock`] decides when an episode counts as watched (ADR 0024).
//!
//! Underneath, [`ipc`] speaks mpv's JSON IPC protocol over any byte
//! stream, and [`process`] finds, checks, starts and stops the mpv
//! process and hands [`ipc`] its socket.

mod clock;
pub mod ipc;
pub mod process;

pub use clock::{COVER_SLACK, OVERRUN_SECS, Sample, WatchClock, WatchProgress};
