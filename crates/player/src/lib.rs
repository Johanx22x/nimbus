// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video player control: mpv over JSON IPC, later embedded.
//!
//! [`ipc`] speaks mpv's JSON IPC protocol over any byte stream.
//! [`process`] finds, checks, starts and stops the mpv process, and
//! hands [`ipc`] its socket.

pub mod ipc;
pub mod process;
