// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Win32 calls that std and the safe crates in the tree do not wrap,
//! behind safe types (ADR 0039, ADR 0041).
//!
//! Each area is one module, and each module is the only place its
//! `unsafe` code may be (`scripts/unsafe-policy.sh`):
//!
//! - `ffi`, for the player (ADR 0039): `Job`, a job object that kills mpv
//!   when Nimbus goes, even when it crashes, and keeps mpv from starting
//!   other processes; `Pipe`, a private duplex pipe, one end ours and
//!   overlapped, the other for mpv's standard input
//!   (`--input-ipc-client=fd://0`); `InstancePipe` and
//!   `connect_instance`, the pipe a running Nimbus listens on, so a later
//!   launch hands it its links and exits; `file_security` and
//!   `current_user_sid`, who owns a file and who may change it, judged by
//!   [`acl`]. Also `animations_on`, the system's motion setting, for the
//!   app.
//! - `fs` (ADR 0041): free space, a rename that never replaces, a file's
//!   identity and times, its owner and access list, and a folder made
//!   private to this user. Callers go through the `platform` crate, which
//!   picks these on Windows and the Unix calls elsewhere.
//!
//! Elsewhere only [`acl`] is built, so its rules are tested on every
//! platform.

pub mod acl;
#[cfg(windows)]
mod ffi;
#[cfg(windows)]
pub mod fs;

#[cfg(windows)]
pub use ffi::{
    InstancePipe, Job, Pipe, animations_on, connect_instance, current_user_sid, file_security,
};

#[cfg(all(test, windows))]
mod tests;
