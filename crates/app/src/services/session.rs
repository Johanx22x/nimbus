// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker session: where the token comes from, and who it belongs to.
//!
//! The token is only ever loaded through [`TokenSource`]; in the running
//! app that is [`Keyring`], the tracker crate's secret store (ADR 0006),
//! which never reads or writes a file. Tests hand in a token directly.

use std::{
    sync::{Arc, PoisonError, RwLock},
    time::SystemTime,
};

use tracker::{
    AccessToken, Tracker, Viewer,
    secret::{SessionStore, StoreStatus},
    token::Expiry,
};

/// Where the session's token comes from.
pub trait TokenSource: Send {
    /// The kept token, if there is one. Blocks; may show an unlock prompt.
    fn load(&mut self) -> Option<AccessToken>;

    /// Whether the token survives a restart, for the UI.
    fn persistent(&self) -> bool {
        true
    }
}

/// The system's secret store, through the tracker crate.
pub struct Keyring(SessionStore);

impl Keyring {
    /// The store entry of the tracker with this id. Connects on D-Bus.
    #[must_use]
    pub fn open(tracker_id: &str) -> Self {
        Self(SessionStore::open(tracker_id))
    }
}

impl TokenSource for Keyring {
    fn load(&mut self) -> Option<AccessToken> {
        match self.0.load() {
            Ok(token) => token,
            Err(err) => {
                tracing::warn!("the stored tracker session is unusable: {err}");
                None
            }
        }
    }

    fn persistent(&self) -> bool {
        *self.0.status() == StoreStatus::Persistent
    }
}

/// A fixed token, or none: for tests and for a session that has no store.
pub struct Fixed(pub Option<AccessToken>);

impl TokenSource for Fixed {
    fn load(&mut self) -> Option<AccessToken> {
        self.0.clone()
    }
}

/// Where the session stands, for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionState {
    /// Not checked yet.
    #[default]
    Unknown,
    /// No token is kept: the user has not signed in.
    SignedOut,
    /// Signed in, the token was accepted.
    SignedIn {
        /// The account name.
        name: String,
    },
    /// A token is kept but the tracker could not be asked yet (offline).
    Unverified,
    /// The tracker refused the token, or it has expired: sign in again.
    Expired,
}

/// A usable session.
#[derive(Clone)]
pub struct Session {
    /// The token. Never logged.
    pub token: AccessToken,
    /// Its account.
    pub viewer: Viewer,
}

/// What [`open`] found.
pub enum Opened {
    /// The session is usable.
    Ready(Session),
    /// No session, and why.
    Not(SessionState, Option<tracker::Error>),
}

/// Loads the token and checks whom it belongs to. A token past its
/// expiry is not sent at all.
pub fn open(tokens: &mut dyn TokenSource, tracker: &dyn Tracker, now: SystemTime) -> Opened {
    let Some(token) = tokens.load() else {
        return Opened::Not(SessionState::SignedOut, None);
    };
    check(token, tracker, now)
}

/// Checks a loaded token: not past its expiry, and accepted by the
/// tracker. An expired token is not sent at all.
pub fn check(token: AccessToken, tracker: &dyn Tracker, now: SystemTime) -> Opened {
    if matches!(token.expiry(now), Expiry::Expired { .. }) {
        return Opened::Not(SessionState::Expired, None);
    }
    match tracker.viewer(&token) {
        Ok(viewer) => Opened::Ready(Session { token, viewer }),
        Err(e) if e.needs_login() => Opened::Not(SessionState::Expired, Some(e)),
        Err(e) => Opened::Not(SessionState::Unverified, Some(e)),
    }
}

/// The keyring, opened on first use, so the D-Bus connection is made on
/// the worker thread and not while the window opens.
pub struct LazyKeyring {
    tracker_id: &'static str,
    open: Option<Keyring>,
}

impl LazyKeyring {
    /// The store entry of the tracker with this id, not connected yet.
    #[must_use]
    pub fn new(tracker_id: &'static str) -> Self {
        Self {
            tracker_id,
            open: None,
        }
    }
}

impl TokenSource for LazyKeyring {
    fn load(&mut self) -> Option<AccessToken> {
        self.open
            .get_or_insert_with(|| Keyring::open(self.tracker_id))
            .load()
    }

    fn persistent(&self) -> bool {
        self.open.as_ref().is_none_or(Keyring::persistent)
    }
}

/// The sync worker's current session, shared read-only with the
/// catalogue reads (search, airing, work pages) so they go out with the
/// same token, or with none while there is no session. Kept in memory
/// only, like the session itself.
#[derive(Clone, Default)]
pub struct SharedSession(Arc<RwLock<Option<Session>>>);

impl SharedSession {
    /// Replaces the session, or clears it with `None`.
    pub fn set(&self, session: Option<Session>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = session;
    }

    /// The session, unless its token has expired by `now`.
    #[must_use]
    pub fn get(&self, now: SystemTime) -> Option<Session> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|s| !matches!(s.token.expiry(now), Expiry::Expired { .. }))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use tracker::{UserId, Viewer};

    use super::*;

    #[test]
    fn a_shared_session_is_not_handed_out_past_its_token_expiry() {
        // A token that states it ends at 1 700 000 100 s.
        let token =
            AccessToken::parse("eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjE3MDAwMDAxMDB9.c2ln").unwrap();
        let shared = SharedSession::default();
        shared.set(Some(Session {
            token,
            viewer: Viewer {
                id: UserId(7),
                name: "example-reader".into(),
                display_adult: Some(true),
            },
        }));
        let at = |s| UNIX_EPOCH + Duration::from_secs(s);
        assert!(shared.get(at(1_700_000_100 - 60)).is_some());
        assert!(shared.get(at(1_700_000_100)).is_none(), "expired");
        shared.set(None);
        assert!(shared.get(at(0)).is_none());
    }
}
