// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The few file-system calls that differ between Unix and Windows.
//!
//! On Unix every item here is what the crates called directly before:
//! std's mode extensions, `chmod`, the owner's uid and a folder `fsync`.
//! On Windows they have no direct equivalent and do nothing. Each item
//! says why that is safe enough for now, and what would replace it.

pub mod dirs;
pub mod fs;
