// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The player crate's sandbox files, compiled in unchanged.

#[path = "../../../../crates/player/src/process/sandbox/bwrap.rs"]
pub(crate) mod bwrap;
#[path = "../../../../crates/player/src/process/sandbox/landlock.rs"]
pub(crate) mod landlock;
#[path = "../../../../crates/player/src/process/sandbox/rules.rs"]
pub(crate) mod rules;
