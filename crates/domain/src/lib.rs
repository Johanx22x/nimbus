// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Domain types shared by every crate, and the product identity. No I/O.

use std::error::Error;
use std::fmt;

pub mod absolute;
pub mod conflict;
pub mod download;
pub mod entry;
pub mod episode;
pub mod ids;
pub mod library;
pub mod magnet;
pub mod media;
pub mod net;
pub mod outbox;
pub mod playback;
pub mod product;
pub mod progress;
pub mod text;
pub mod time;
pub mod tracker;
pub mod watched;

/// A value that does not have the expected form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    what: &'static str,
    input: String,
}

impl ParseError {
    /// An error for `input`, which is not a valid `what`.
    #[must_use]
    pub fn new(what: &'static str, input: &str) -> Self {
        // Bound the copy: the input may be untrusted and large.
        let input = input.chars().take(64).collect();
        Self { what, input }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {:?}", self.what, self.input)
    }
}

impl Error for ParseError {}
