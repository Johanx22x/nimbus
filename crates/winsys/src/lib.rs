// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Win32 calls that std and the safe crates in the tree do not wrap
//! (ADR 0041).
//!
//! Each area is one module, and each module is the only place its
//! `unsafe` code may be (`scripts/unsafe-policy.sh`):
//!
//! - `fs`, for free space, a rename that never replaces, a file's
//!   identity and times, its owner and access list, and a folder made
//!   private to this user.
//!
//! Callers go through the `platform` crate, which picks these on Windows
//! and the Unix calls elsewhere.

// Win32 only. Elsewhere the crate is empty.
#![cfg(windows)]

pub mod fs;
