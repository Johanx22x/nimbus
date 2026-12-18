// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local SQLite storage: migrations, the writer thread and repositories.
//!
//! [`Store`] owns one database file in WAL mode. Every write runs on a
//! single writer thread that owns the write connection and takes jobs from
//! a channel; reads use a small pool of read-only connections, so they
//! never wait for a write. The API is synchronous: call it from a
//! background thread, not the UI thread.
//!
//! Records are keyed by the newtype ids in [`domain::ids`]. Folders are
//! never deleted by a scan: files that disappear are marked missing and
//! keep their progress, so they come back if the files reappear.

mod codec;
mod error;
mod library;
mod outbox;
mod progress;
mod schema;
mod search;
mod store;
mod tracker;

pub use error::{Error, Result};
pub use library::ScanReport;
pub use store::{Options, Store};
