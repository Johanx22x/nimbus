// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The one error type of the crate.

use std::io;

/// Why a fetch, a prune or a removal failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The URL could not be parsed, or it carries user information.
    #[error("invalid image URL")]
    InvalidUrl,
    /// The URL, or a redirect, is not HTTPS.
    #[error("only HTTPS image URLs are allowed")]
    NotHttps,
    /// The host is not on the caller's allowlist.
    #[error("image host {0} is not allowed")]
    HostNotAllowed(String),
    /// A redirect pointed to another host or port.
    #[error("an image redirect pointed to another host")]
    RedirectToOtherHost,
    /// More than [`crate::MAX_REDIRECTS`] redirects in a row.
    #[error("too many image redirects")]
    TooManyRedirects,
    /// A redirect without a usable `Location`.
    #[error("an image redirect had no usable location")]
    BadRedirect,
    /// The server answered with a status other than 200, 304 or a redirect.
    #[error("the image server answered {0}")]
    Status(u16),
    /// The body is larger than [`crate::Limits::max_body`].
    #[error("the image is larger than {limit} bytes")]
    TooLarge {
        /// The limit that was hit, in bytes.
        limit: u64,
    },
    /// The body was shorter or longer than its `Content-Length`.
    #[error("the image download did not match its declared length")]
    LengthMismatch,
    /// The bytes are not JPEG, PNG, WebP or GIF.
    #[error("the download is not a supported image")]
    UnsupportedType,
    /// The server could not be reached and nothing is cached.
    #[error("offline, and the image is not cached")]
    Offline,
    /// The server stopped answering for longer than the read timeout, or
    /// the whole fetch took longer than the total timeout.
    #[error("the image server timed out")]
    Timeout,
    /// Another transport failure (TLS, protocol).
    #[error("image transport error: {0}")]
    Transport(String),
    /// Another [`crate::Fetcher`], in this process or another, already uses
    /// the cache folder.
    #[error("the image cache folder is already in use")]
    CacheInUse,
    /// The disk cache could not be read or written.
    #[error("image cache: {0}")]
    Io(#[from] io::Error),
}

impl Error {
    /// The server was not reached or stopped answering: a cached copy, even
    /// a stale one, is the right answer.
    pub(crate) fn is_network(&self) -> bool {
        matches!(
            self,
            Self::Offline | Self::Timeout | Self::Transport(_) | Self::LengthMismatch
        )
    }
}

/// The crate's result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
