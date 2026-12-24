// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5d: the frame message the sandboxed player helper sends Teno,
//! and the pure validator that stands between it and `linux-dmabuf-v1`
//! requests on GPUI's Wayland connection. No I/O, no dependencies.

#![forbid(unsafe_code)]

pub mod validate;
pub mod wire;
