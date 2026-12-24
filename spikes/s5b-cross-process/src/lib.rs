// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5b: the helper's frames on Teno's subsurface, across a process
//! boundary. The library is the socket protocol and the capture decoder,
//! shared by both binaries; neither has `unsafe`.

#![forbid(unsafe_code)]

pub mod pattern;
pub mod proto;
