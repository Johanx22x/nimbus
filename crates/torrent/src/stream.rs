// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The loopback stream server mpv reads streams from (spike S3,
//! docs/spikes/s3.md; M3 threat model rows "Loopback stream server" and
//! "Stream URL and token").
//!
//! A [`Server`] serves files registered as [`Route`]s, each read from a
//! [`StreamSource`]. It knows nothing of the engine: the engine binding
//! comes on top, as one more source.
//!
//! The rules, each one tested in `tests/stream.rs`:
//!
//! - It listens on 127.0.0.1 only, on a port the kernel picks.
//! - Every route is `/<token>/<name>`, the token 128 bits from the OS
//!   random source and the name ours ([`RouteName`]). The request target
//!   must match a route exactly, byte for byte, compared in constant time;
//!   anything else is 404.
//! - `Host` must be `127.0.0.1:<port>` (403 otherwise): a web page that
//!   rebinds a name to 127.0.0.1 sends its own name.
//! - GET and HEAD only (405), HTTP/1.1 only, strictly parsed (400); one
//!   request per connection.
//! - At most one byte range, strictly parsed: 206 or 416
//!   ([`request::parse_range`]).
//! - The `Content-Type` comes from the route name's extension, never from
//!   the bytes, and every answer says `X-Content-Type-Options: nosniff`.
//!   No answer carries a CORS header, so no web page may read one.
//! - The request head is at most 16 KiB (431) and must arrive within 2 s.
//!   At most 64 connections may be sending their head at once; more are
//!   closed without an answer.
//! - At most 4 responses stream a body at once (503 for more). A slot is
//!   taken only once the token and `Host` match, so connections without
//!   the token cannot starve playback (S3 findings 5 and 15).
//! - Every write is raced against shutdown and route removal, under a
//!   30 s write timeout; reading from the source is raced against those
//!   and against the client leaving. Removing a route cuts off its
//!   responses in flight; [`Server::shutdown`] cuts off all of them and
//!   closes the port.
//! - A URL holds its route's token: [`StreamUrl`] has no `Display`, and
//!   neither it nor [`Route`] shows the token in `Debug`. Nothing here
//!   logs.

pub mod request;
mod server;

use std::{future::Future, io, pin::Pin, time::Duration};

use tokio::io::AsyncRead;

pub use server::{
    MAX_NAME, MAX_ROUTES, Route, RouteError, RouteName, Server, ServerStats, StreamUrl,
};

/// Time a client gets to send its whole request head. mpv sends it at
/// once.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(2);

/// Connections still sending their head, at most. Kept apart from the
/// stream slots, so that idle connections cannot starve playback.
pub const MAX_PENDING: usize = 64;

/// Responses streaming a body at once, across all routes. Each one holds
/// an engine stream, and each of those one of librqbit's blocking permits,
/// which disk writes need too: this must stay well below them (S3
/// finding 5). mpv reads one stream at a time, plus a short overlap after
/// a seek, and a few companions.
pub const MAX_STREAMS: usize = 4;

/// Time a single write to a client may take. A client that stops reading
/// is dropped, and its slot freed.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// The server's limits. [`Limits::default`] is what the app uses; tests
/// shorten the times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// See [`HEAD_TIMEOUT`].
    pub head_timeout: Duration,
    /// See [`WRITE_TIMEOUT`].
    pub write_timeout: Duration,
    /// See [`MAX_PENDING`].
    pub max_pending: usize,
    /// See [`MAX_STREAMS`].
    pub max_streams: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            head_timeout: HEAD_TIMEOUT,
            write_timeout: WRITE_TIMEOUT,
            max_pending: MAX_PENDING,
            max_streams: MAX_STREAMS,
        }
    }
}

/// A reader positioned in a source.
pub type Reader = Pin<Box<dyn AsyncRead + Send>>;

/// A reader being opened.
pub type Opening = Pin<Box<dyn Future<Output = io::Result<Reader>> + Send>>;

/// The bytes behind a route: one file, of a length fixed when the route is
/// added.
///
/// The server runs on a tokio runtime, and so do the readers: a source may
/// wait inside `open` or a read (for a piece to arrive, say) for as long
/// as it needs. The server drops the reader as soon as the response ends
/// for any reason, which must release whatever it holds.
pub trait StreamSource: Send + Sync + 'static {
    /// The file's length in bytes.
    fn len(&self) -> u64;

    /// Whether the file is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Opens a reader at byte `start`, which is below [`len`](Self::len).
    /// The server reads no further than the response needs. A reader that
    /// ends early, or fails, cuts the response short.
    fn open(&self, start: u64) -> Opening;
}

/// A source held in memory, for tests and for the fake engine.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug)]
pub struct MemorySource(std::sync::Arc<[u8]>);

#[cfg(any(test, feature = "test-support"))]
impl MemorySource {
    /// A source serving `bytes`.
    #[must_use]
    pub fn new(bytes: impl Into<std::sync::Arc<[u8]>>) -> Self {
        Self(bytes.into())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl StreamSource for MemorySource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn open(&self, start: u64) -> Opening {
        let mut cursor = std::io::Cursor::new(self.0.clone());
        cursor.set_position(start);
        Box::pin(async move { Ok(Box::pin(cursor) as Reader) })
    }
}
