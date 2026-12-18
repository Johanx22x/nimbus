// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracker trait and its adapters: login, lists, metadata and progress sync.
//!
//! - [`Tracker`] is what the app talks to; every adapter maps its API to
//!   the types in [`model`]. Calls block: run them off the UI thread.
//! - [`login`] holds the login flow pieces of ADR 0006, as functions; the
//!   app owns the window, the URI scheme and the handoff.
//! - [`secret`] keeps the token in the Secret Service, or in memory only
//!   when there is none, and says which.
//! - [`sync`] decides, without I/O, what to push and what to pull.
//! - [`limiter`] paces requests by the server's rate-limit headers.
//!
//! Security baseline (docs/process.md): tokens live only in
//! [`AccessToken`]; HTTP is HTTPS-only, never follows redirects, and has
//! bounded bodies and timeouts.

pub mod anilist;
mod error;
mod http;
pub mod limiter;
pub mod login;
pub mod model;
pub mod secret;
pub mod sync;
#[cfg(test)]
mod test_server;
pub mod token;

pub use error::Error;
pub use model::{
    EntryUpdate, ListEntry, ListStatus, Media, MediaKind, Progress, RemoteId, Score, Title, UserId,
    Viewer,
};
pub use token::AccessToken;

/// Which registered client a login goes through (ADR 0006, fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginFlow {
    /// The client whose redirect is the app's URI scheme.
    Redirect,
    /// The client whose redirect is the tracker's PIN page, for the
    /// copy-and-paste fallback.
    Pin,
}

/// A list tracker. Each adapter implements this; the rest of the app never
/// names a tracker.
///
/// Every call blocks until the response arrives, waiting for the rate
/// limiter first. Run them on a background thread.
pub trait Tracker: Send + Sync {
    /// Stable machine id of the adapter, e.g. for the secret store entry.
    fn id(&self) -> &'static str;

    /// The tracker's name, for the UI.
    fn display_name(&self) -> &'static str;

    /// The URL to open in the browser to log in, carrying `state` from
    /// [`login::PendingLogin::state`]. `None` when no client is configured
    /// for `flow`.
    fn authorize_url(&self, flow: LoginFlow, state: &str) -> Option<String>;

    /// Who the token belongs to. Also the check a new token passes before
    /// it is saved.
    ///
    /// # Errors
    ///
    /// [`Error::Unauthorized`] when the token is not (or no longer) valid.
    fn viewer(&self, token: &AccessToken) -> Result<Viewer, Error>;

    /// The user's whole list of one kind.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn list(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
    ) -> Result<Vec<ListEntry>, Error>;

    /// One work's details.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when there is no such work.
    fn media(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
    ) -> Result<Media, Error>;

    /// Works whose title matches `title`, best match first, for linking a
    /// local work to a remote id.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty or overlong title; see [`Error`].
    fn search(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        title: &str,
    ) -> Result<Vec<Media>, Error>;

    /// Changes progress and status of one entry, creating it if needed.
    /// Returns the entry as the tracker now has it.
    ///
    /// # Errors
    ///
    /// See [`Error`].
    fn update_entry(&self, token: &AccessToken, update: &EntryUpdate) -> Result<ListEntry, Error>;
}
