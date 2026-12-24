// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! User-added feeds (RSS and Torznab) that return releases.
//!
//! Nimbus ships no sources (ADR 0004): users add feed URL templates, and
//! this crate turns what those feeds return into neutral release items.
//!
//! - [`feed`] parses RSS 2.0, Atom 1.0 and Torznab documents into
//!   [`feed::Feed`], and Torznab capabilities into [`feed::Caps`].
//! - [`template`] expands a user's URL template with a query, season,
//!   episode, category and API key.
//! - Magnet links and info hashes are [`domain::magnet::Magnet`] and
//!   [`domain::download::InfoHash`], shared with the torrent crate.
//! - [`size`] reads sizes such as `734003200` or `1.5 GiB`.
//! - [`link`] holds the link rules: which item links may be followed.
//! - [`search`] fetches feeds over HTTP behind the [`Feed`] trait, with
//!   the network rules of [`Network`], and searches several at once;
//!   `fake` (feature `test-support`) is an in-memory [`Feed`].
//!
//! All input is untrusted: [`Limits`] bounds documents, items and fields,
//! no DTD is ever processed (so no entity expansion), text fields lose
//! control and invisible characters ([`domain::text::single_line`]), and
//! malformed input gives an error or a partial result, never a panic.

#[cfg(any(test, feature = "test-support"))]
pub mod fake;
pub mod feed;
mod limits;
pub mod link;
mod net;
pub mod search;
pub mod size;
pub mod template;
#[cfg(test)]
mod test_server;
mod text;

pub use limits::Limits;
pub use search::{
    Cancel, Feed, FeedConfig, HttpFeed, Network, Query, SearchError, search_all, search_all_until,
};
