// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Win32 calls the player needs on Windows, behind safe types
//! (ADR 0039).
//!
//! - `Job`: a job object that kills mpv when Nimbus goes, even when it
//!   crashes, and keeps mpv from starting other processes.
//! - `Pipe`: a private duplex pipe, one end ours and overlapped, the
//!   other for mpv's standard input (`--input-ipc-client=fd://0`).
//! - `file_security` and `current_user_sid`: who owns a file and who
//!   may change it, for the checks on the mpv binary and the run folder,
//!   judged by [`acl`].
//!
//! The first three are Windows only. Every `unsafe` block is in
//! `src/ffi.rs`, the one module allowed to hold one
//! (`scripts/unsafe-policy.sh`). Elsewhere only [`acl`] is built, so its
//! rules are tested on every platform.

pub mod acl;
#[cfg(windows)]
mod ffi;

#[cfg(windows)]
pub use ffi::{Job, Pipe, current_user_sid, file_security};

#[cfg(all(test, windows))]
mod tests;
