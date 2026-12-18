// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! User-added feeds (RSS and Torznab) that return releases.
//!
//! Teno ships no sources (ADR 0004): users add feed URL templates, and
//! this crate turns what those feeds return into neutral release items.
//! Everything here is pure and synchronous; fetching lives elsewhere.
//!
//! - [`feed`] parses RSS 2.0, Atom 1.0 and Torznab documents into
//!   [`feed::Feed`], and Torznab capabilities into [`feed::Caps`].
//! - [`template`] expands a user's URL template with a query, season,
//!   episode, category and API key.
//! - [`magnet`] validates magnet links and torrent info hashes.
//! - [`size`] reads sizes such as `734003200` or `1.5 GiB`.
//!
//! All input is untrusted: [`Limits`] bounds documents, items and fields,
//! no DTD is ever processed (so no entity expansion), and malformed input
//! gives an error or a partial result, never a panic.

pub mod feed;
mod limits;
pub mod magnet;
pub mod size;
pub mod template;
mod text;

pub use limits::Limits;
