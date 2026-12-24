// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Errors from tracker calls, in terms the UI can act on.

use std::{fmt, time::Duration};

/// Longest server message kept in an error, in characters.
const MAX_MESSAGE: usize = 300;

/// Why a tracker call failed. Never carries the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The token is missing, invalid, expired or revoked: log in again.
    /// Keep the stored token until a new one replaces it (docs/spikes/s4.md,
    /// re-login UX).
    Unauthorized,
    /// The tracker asks us to wait longer than one call may block, or it
    /// stayed limited after the retries.
    RateLimited {
        /// How long the server asked to wait, if it said.
        retry_in: Option<Duration>,
    },
    /// The tracker's API is switched off for now.
    Unavailable(String),
    /// The work or user does not exist.
    NotFound,
    /// Any other error the tracker reported.
    Server {
        /// HTTP status, or the status the GraphQL error carried.
        status: u16,
        /// The server's message, shortened and without control characters.
        message: String,
    },
    /// The request did not complete: DNS, TLS, connection or timeout.
    Transport(String),
    /// The response is not what the adapter expects.
    Decode(String),
    /// The request was refused before it was sent, e.g. no client id
    /// configured or a search text that is too long.
    Invalid(&'static str),
    /// The adapter does not support this call; see
    /// [`crate::Capabilities`].
    Unsupported(&'static str),
    /// The change would collide with something that exists, e.g. a list
    /// with that name.
    Conflict(&'static str),
    /// A write changed more than it should have. Nothing was undone: the
    /// report shows what to check by hand.
    UnexpectedChange(Box<UnexpectedChange>),
    /// The tracker stored a list name other than the one sent.
    NameAltered {
        /// The name sent.
        sent: String,
        /// What the tracker holds instead, if anything resembling it.
        stored: Option<String>,
    },
    /// The backup before a list write failed, so the write was not made.
    Backup(String),
    /// The work is marked adult, or not marked either way, and adult
    /// works are hidden ([`crate::AdultContent::Exclude`]).
    AdultHidden,
    /// The token belongs to another account than the one asked for.
    WrongAccount {
        /// The user the caller meant.
        expected: u64,
        /// The user the token is for.
        token_owner: u64,
    },
}

/// What a list write changed beyond its intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnexpectedChange {
    /// The operation, e.g. `"UpdateUser"`.
    pub operation: &'static str,
    /// Each field that differs, in words.
    pub differences: Vec<String>,
    /// The state read before the write.
    pub before: serde_json::Value,
    /// The state read after it.
    pub after: serde_json::Value,
}

impl Error {
    /// Whether the user has to log in again.
    #[must_use]
    pub fn needs_login(&self) -> bool {
        matches!(self, Self::Unauthorized)
    }

    /// Whether the same call may succeed later without any change.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. } | Self::Unavailable(_) | Self::Transport(_)
        ) || matches!(self, Self::Server { status, .. } if *status >= 500)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("the session is no longer valid; log in again"),
            Self::RateLimited { retry_in: Some(d) } => write!(
                f,
                "rate limited by the tracker; try again in {} s",
                d.as_secs().max(1)
            ),
            Self::RateLimited { retry_in: None } => {
                f.write_str("rate limited by the tracker; try again later")
            }
            Self::Unavailable(m) => write!(f, "the tracker API is unavailable: {m}"),
            Self::NotFound => f.write_str("not found on the tracker"),
            Self::Server { status, message } => write!(f, "tracker error {status}: {message}"),
            Self::Transport(m) => write!(f, "network error: {m}"),
            Self::Decode(m) => write!(f, "unexpected response from the tracker: {m}"),
            Self::Invalid(m) => write!(f, "request refused: {m}"),
            Self::Unsupported(what) => write!(f, "this tracker does not support {what}"),
            Self::Conflict(m) => write!(f, "conflict: {m}"),
            Self::UnexpectedChange(c) => write!(
                f,
                "{} changed more than intended: {}",
                c.operation,
                c.differences.join("; ")
            ),
            Self::NameAltered { sent, stored } => match stored {
                Some(s) => write!(f, "the tracker stored the list name {s:?} for {sent:?}"),
                None => write!(f, "the tracker did not store the list name {sent:?}"),
            },
            Self::Backup(m) => write!(f, "backup failed, nothing was changed: {m}"),
            Self::AdultHidden => f.write_str("this work is hidden because it may be adult content"),
            Self::WrongAccount {
                expected,
                token_owner,
            } => write!(
                f,
                "the login is for user {token_owner}, not {expected}: nothing was changed"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// A server-provided message made safe to show: control characters
/// replaced and length bounded.
pub(crate) fn clean(message: &str) -> String {
    let mut out: String = message
        .chars()
        .take(MAX_MESSAGE)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if message.chars().nth(MAX_MESSAGE).is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_cleaned_and_bounded() {
        assert_eq!(clean("bad\r\nthing\u{1b}[31m"), "bad  thing [31m");
        let long = "x".repeat(MAX_MESSAGE + 10);
        let c = clean(&long);
        assert_eq!(c.chars().count(), MAX_MESSAGE + 1);
        assert!(c.ends_with('…'));
        assert_eq!(clean(&"y".repeat(MAX_MESSAGE)), "y".repeat(MAX_MESSAGE));
    }

    #[test]
    fn classification_helpers() {
        assert!(Error::Unauthorized.needs_login());
        assert!(!Error::NotFound.needs_login());
        assert!(Error::RateLimited { retry_in: None }.is_transient());
        assert!(
            Error::Server {
                status: 502,
                message: String::new()
            }
            .is_transient()
        );
        assert!(
            !Error::Server {
                status: 400,
                message: String::new()
            }
            .is_transient()
        );
        assert!(!Error::Unauthorized.is_transient());
    }
}
