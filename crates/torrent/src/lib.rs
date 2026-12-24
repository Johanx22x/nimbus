// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//! in memory. Both keep each torrent in its own folder under one of their
//! roots (ADR 0020), as below. [`seeding`] decides when a finished
//! download stops seeding (ADR 0019). [`stream`] is the loopback HTTP
//! server mpv reads streams from, and [`streaming`] how a torrent's file
//! is served there ([`Engine::stream`]).
//!
//! # The engine roots
//!
//! An engine has a root per kind of download ([`RootKind`]): manga and
//! anime, each `<downloads folder>/.engine` (ADR 0020), and the stream
//! cache, `$XDG_CACHE_HOME/<product>/stream` in the app, which is never
//! inside a library folder (ADR 0026). `<root>/<info hash>/` holds one
//! torrent's files; `<root>/.state/` holds what the next start needs to
//! resume the torrents of that root. Every root and its state folder are
//! 0700, ours, and checked when they already exist. A torrent moves
//! between roots with [`Engine::move_to`], journalled, so a crash halfway
//! is settled on the next start. On start, the cache root is swept of
//! whatever no saved torrent of it names; a library root's leftovers are
//! never deleted.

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
pub mod streaming;
mod subscribers;
pub mod trackers;
mod verified;

pub use bencode::DecodeError;
pub use engine::{
    AddRequest, Cancel, Engine, EngineError, FREE_SPACE_MARGIN, Failure, InspectOptions, Listen,
    MIN_RATE_LIMIT, NetworkSettings, RateLimits, RemoveData, RootKind, Roots, Source, Stats,
    TorrentState,
};
pub use seeding::{Clock, Ratio, SeedEnd, SeedLimits, SystemClock, seeding_done};
pub use session::{Session, SessionConfig};
pub use streaming::{StreamHandle, StreamPhase, StreamStatus};

/// Entry points for the fuzz targets (`fuzz/`), built only under
/// `cargo fuzz`, which sets `--cfg fuzzing`. Not an API.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    use crate::metainfo::Metainfo;

    /// What a state file read back to.
    #[derive(Debug)]
    pub struct State {
        /// The saved .torrent, validated.
        pub metainfo: Metainfo,
        /// The selected files.
        pub selected: Vec<usize>,
        /// Whether the state written back for it, with its .torrent as
        /// [`Metainfo::to_torrent`] saves it, reads back the same, as the
        /// next start reads it.
        pub round_trips: bool,
    }

    /// A .torrent read back as the engine reads the one it saved.
    #[must_use]
    pub fn read_saved_torrent(bytes: &[u8]) -> Option<Metainfo> {
        crate::root::read_torrent(bytes)
    }

    /// A saved .torrent and its state file, read as the engine reads them
    /// on start (the info hash in the file names aside).
    #[must_use]
    pub fn read_state(torrent: &[u8], state: &[u8]) -> Option<State> {
        let metainfo = crate::root::read_torrent(torrent)?;
        let saved = crate::root::parse_state(state, metainfo)?;
        let round_trips = crate::root::read_torrent(&saved.metainfo.to_torrent())
            .and_then(|m| crate::root::parse_state(crate::root::state_text(&saved).as_bytes(), m))
            .is_some_and(|again| again == saved);
        Some(State {
            metainfo: saved.metainfo,
            selected: saved.selected,
            round_trips,
        })
    }

    /// The verified-pieces record a complete torrent in `folder` gets
    /// for the pieces in `bits` (`crate::verified`).
    #[must_use]
    pub fn write_verified(
        metainfo: &Metainfo,
        bits: &[u8],
        folder: &std::path::Path,
    ) -> Option<String> {
        crate::verified::record(
            metainfo,
            bits,
            folder,
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    /// A verified-pieces record read as a start reads it: the bitfield
    /// librqbit would be handed, if any.
    #[must_use]
    pub fn read_verified(
        text: &[u8],
        metainfo: &Metainfo,
        folder: &std::path::Path,
    ) -> Option<Vec<u8>> {
        crate::verified::trusted(text, metainfo, folder)
    }
}
