// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Torrent engine wrapper with a channel API, on its own runtime.
//!
//! So far only the checks that run before the engine sees anything:
//! [`metainfo`] validates .torrent files and fetched metadata, [`magnet`]
//! magnet links, and [`names`] holds the rules for the file names inside
//! a torrent. Spike S3 (docs/spikes/s3.md) lists why each check exists.
//! The engine session comes in a later pull request; see the roadmap in
//! docs/process.md.

use std::fmt;

mod bencode;
pub mod magnet;
pub mod metainfo;
pub mod names;

pub use bencode::DecodeError;

/// A torrent's info hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InfoHash {
    /// Version 1 of the protocol: SHA-1 of the info dictionary.
    V1([u8; 20]),
    /// Version 2 (BEP 52): SHA-256 of the info dictionary.
    V2([u8; 32]),
}

impl InfoHash {
    /// The hash bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::V1(hash) => hash,
            Self::V2(hash) => hash,
        }
    }
}

/// Lowercase hex, as folder names and logs use it.
impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_bytes()
            .iter()
            .try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// The info hashes of one torrent: v1, v2 or both (hybrid). At least one
/// is set in every value this crate returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InfoHashes {
    /// The v1 hash.
    pub v1: Option<InfoHash>,
    /// The v2 hash.
    pub v2: Option<InfoHash>,
}

impl InfoHashes {
    /// The hash that names the torrent: v1 when present, as engines and
    /// trackers use it for hybrids, else v2.
    ///
    /// # Panics
    ///
    /// Never for values from this crate, which always set one.
    #[must_use]
    pub fn primary(&self) -> InfoHash {
        self.v1.or(self.v2).expect("at least one info hash")
    }

    /// Whether `other` names the same torrent: some version is set in
    /// both and equal, and no version is set in both and different.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        let agree = |a: Option<InfoHash>, b: Option<InfoHash>| match (a, b) {
            (Some(a), Some(b)) => Some(a == b),
            _ => None,
        };
        let v1 = agree(self.v1, other.v1);
        let v2 = agree(self.v2, other.v2);
        v1 != Some(false) && v2 != Some(false) && (v1 == Some(true) || v2 == Some(true))
    }
}
