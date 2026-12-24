// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracker adapters. The rest of the spike only sees `active`, so the
//! tracker's name stays in this directory.

pub mod anilist;

pub use anilist as active;
