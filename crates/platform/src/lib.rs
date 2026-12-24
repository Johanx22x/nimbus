// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The few file-system calls that differ between Unix and Windows.
//!
//! On Unix every item here is what the crates called directly before:
//! std's mode extensions, `chmod`, the owner's uid, a folder `fsync`,
//! `statvfs`, `O_NOFOLLOW` opens and rustix's calls relative to a
//! folder. On Windows each item says what it does instead, through std
//! where std can and the `winsys` crate where it cannot (ADR 0041), and
//! what it gives that is weaker.
//!
//! - [`fs`], for modes, owners and access, folder syncs, free space, opens
//!   that refuse a link, renames that never replace.
//! - [`at`], for files and folders by name inside a folder held open, for
//!   library placement.
//! - [`dirs`], for where the app keeps its settings, database and caches.
//! - [`path`], for writing a path inside a folder the same on every system.

pub mod at;
pub mod dirs;
pub mod fs;
pub mod path;
