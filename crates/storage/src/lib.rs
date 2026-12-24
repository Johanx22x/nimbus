// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//!
//! # How a scan is matched to stored records
//!
//! A record's id carries its progress, tracker links and pending outbox
//! entries, so a wrong match can send progress to the wrong tracker entry.
//! The rules prefer a new record, which only loses progress, over a wrong
//! match, which corrupts it.
//!
//! 1. **Folder.** Paths are normalised lexically (no `.`, no repeated or
//!    trailing separators; `..` is rejected). Symbolic links are not
//!    resolved: storage never reads the file system.
//! 2. **Work, by content.** A file is *distinctive* when it is not empty,
//!    exactly one record has its hash, and exactly one scanned file does.
//!    Hashes are compared under their scheme (ADR 0025): an episode's
//!    partial hash never names a whole-file one.
//!    A scanned work that holds more than half of an old work's files (its
//!    present files, or all of them if it was already missing), counted by
//!    distinctive files, is that old work, whatever its path. This is how
//!    a renamed folder keeps its id.
//! 3. **Work, by path.** Otherwise a scanned work is the old work at the
//!    same path, unless rule 2 gave that work to another scanned work. So
//!    when a folder is renamed and its old name reused for another series,
//!    the id follows the content and the newcomer gets a new id.
//!    - If the old work was present in the previous scan, the path match
//!      stands even with no shared files, so a series whose files were all
//!      re-encoded keeps its id.
//!    - If the old work was already missing, the path match needs at least
//!      one distinctive file in common. Otherwise the folder now holds
//!      something else, which gets a new id: a reused folder name must not
//!      inherit a missing series' links and progress.
//! 4. **Chapter, by content.** A distinctive file is the record with its
//!    hash, if that record belongs to the same work. Chapters never change
//!    work: a file moved into another series becomes a new record there.
//! 5. **Chapter, by path.** Otherwise a file is the record of the same work
//!    at the same path, not already matched by content; a changed file at
//!    an unchanged path keeps its record.
//! 6. **Everything else.** Unmatched scanned items are new records;
//!    unmatched records are marked missing, never deleted.

mod cache;
mod catalog_cache;
mod codec;
mod conflict;
mod copy;
mod download;
mod entry;
mod error;
mod library;
mod lock;
mod outbox;
mod playback;
mod progress;
mod schema;
mod search;
mod store;
mod tracker;

pub use catalog_cache::{Cached, CatalogCache, DEFAULT_MAX_BYTES as CATALOG_CACHE_MAX_BYTES};
pub use copy::copy_database;
pub use download::Added;
pub use entry::{EditQueued, NewEdit};
pub use error::{Error, Result};
pub use library::ScanReport;
pub use lock::WriterLock;
pub use outbox::Enqueued;
pub use playback::EpisodeRef;
pub use progress::Queue;
pub use store::{Options, Store};
