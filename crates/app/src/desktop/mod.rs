// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop integration: links, single instance, the reduce-motion
//! preference and the packaging files. None of it needs GPUI.

mod handoff;
pub mod instance;
pub mod packaging;
#[cfg(windows)]
pub mod pipe;
pub mod portal;
#[cfg(unix)]
pub mod socket;
pub mod uri;
