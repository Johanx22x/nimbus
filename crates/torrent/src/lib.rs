// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Torrent engine wrapper, on its own runtime.
//!
//! The checks that run before the engine sees anything: [`metainfo`]
//! validates .torrent files and fetched metadata, and [`names`] holds the
//! rules for the file names inside a torrent. Magnet links and info
//! hashes are [`domain::magnet`] and [`domain::download`] types, shared
//! with the feed sources. Spike S3 (docs/spikes/s3.md) lists why each
//! check exists.
//!
//! The engine itself sits behind the [`Engine`] trait: [`Session`] on
//! librqbit, and, with the `test-support` feature, `fake::FakeEngine`
//! in memory. Both keep each torrent in its own folder under one root
//! (ADR 0020), as below. [`seeding`] decides when a finished download
//! stops seeding (ADR 0019). [`stream`] is the loopback HTTP server mpv
//! reads streams from.
//!
//! # The engine root
//!
//! `<root>/<info hash>/` holds one torrent's files; `<root>/.state/`
//! holds what the next start needs to resume them. The root and the
//! state folder are 0700, ours, and checked when they already exist.

mod bencode;
pub mod engine;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
mod lan;
pub mod metainfo;
pub mod names;
mod root;
pub mod seeding;
pub mod session;
pub mod stream;
mod subscribers;

pub use bencode::DecodeError;
pub use engine::{
    AddRequest, Cancel, Engine, EngineError, FREE_SPACE_MARGIN, Failure, InspectOptions, Listen,
    MIN_RATE_LIMIT, NetworkSettings, RateLimits, RemoveData, Source, Stats, TorrentState,
};
pub use seeding::{Clock, Ratio, SeedEnd, SeedLimits, SystemClock, seeding_done};
pub use session::{Session, SessionConfig};
