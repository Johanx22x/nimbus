// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Torrent engine wrapper with a channel API, on its own runtime.
//!
//! So far only the checks that run before the engine sees anything:
//! [`metainfo`] validates .torrent files and fetched metadata, and
//! [`names`] holds the rules for the file names inside a torrent. Magnet
//! links and info hashes are [`domain::magnet`] and [`domain::download`]
//! types, shared with the feed sources. Spike S3 (docs/spikes/s3.md)
//! lists why each check exists. The engine session comes in a later pull
//! request; see the roadmap in docs/process.md.

mod bencode;
pub mod metainfo;
pub mod names;

pub use bencode::DecodeError;
