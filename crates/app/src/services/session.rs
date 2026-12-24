// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker session: where the token comes from, and who it belongs to.
//!
//! The token is only ever loaded, saved and removed through
//! [`TokenSource`]; in the running app that is [`Keyring`], the tracker
//! crate's secret store (ADR 0006), which never reads or writes a file.
//! Tests hand in a token directly, or use a fake store.

use std::{
    sync::{Arc, PoisonError, RwLock},
    time::SystemTime,
};

use tracker::{
    AccessToken, ImageUrl, Tracker, Viewer,
    secret::{SessionStore, StoreError, StoreStatus, Unavailable},
    token::Expiry,
};

/// Where the session's token comes from, and where a new one goes.
pub trait TokenSource: Send {
    /// The kept token, if there is one. Blocks; may show an unlock prompt.
    fn load(&mut self) -> Option<AccessToken>;

    /// Keeps `token`, replacing any earlier one, and says where it went.
    /// Blocks; may show an unlock prompt.
    fn save(&mut self, token: &AccessToken) -> StoreStatus;

    /// Forgets the token everywhere (sign out).
    ///
    /// # Errors
    ///
    /// When a stored token may remain because the store cannot be reached.
    fn delete(&mut self) -> Result<(), StoreError>;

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

    fn save(&mut self, token: &AccessToken) -> StoreStatus {
        self.0.save(token).clone()
    }

    fn delete(&mut self) -> Result<(), StoreError> {
        self.0.delete()
    }

    fn persistent(&self) -> bool {
        *self.0.status() == StoreStatus::Persistent
    }
}

/// A fixed token, or none: for tests and for a session that has no store.
/// A saved token replaces it, in memory only.
pub struct Fixed(pub Option<AccessToken>);

impl TokenSource for Fixed {
    fn load(&mut self) -> Option<AccessToken> {
        self.0.clone()
    }

    fn save(&mut self, token: &AccessToken) -> StoreStatus {
        self.0 = Some(token.clone());
        StoreStatus::MemoryOnly(Unavailable::NoService)
    }

    fn delete(&mut self) -> Result<(), StoreError> {
        self.0 = None;
        Ok(())
    }

    fn persistent(&self) -> bool {
        false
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
        /// The account's profile picture, if it has one, as read with the
        /// account when the session opened.
        avatar: Option<ImageUrl>,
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

impl LazyKeyring {
    fn keyring(&mut self) -> &mut Keyring {
        self.open
            .get_or_insert_with(|| Keyring::open(self.tracker_id))
    }
}

impl TokenSource for LazyKeyring {
    fn load(&mut self) -> Option<AccessToken> {
        self.keyring().load()
    }

    fn save(&mut self, token: &AccessToken) -> StoreStatus {
        self.keyring().save(token)
    }

    fn delete(&mut self) -> Result<(), StoreError> {
        self.keyring().delete()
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

/// Who is signed in, for the reading recorded now: the account the
/// update it queues belongs to (ADR 0007). Set by the sync worker at
/// sign-in, before the reply and before any pass, at sign-out, and when a
/// session opens; read by the progress writes. While a sign-in is under
/// way, from the moment it is asked for until the worker has claimed the
/// sync state or refused it, it reads [`Signed::SigningIn`].
#[derive(Clone, Default)]
pub struct SignedInAccount(Arc<RwLock<Known>>);

#[derive(Default)]
struct Known {
    signed: Signed,
    /// Sign-ins asked for and not yet finished by the worker.
    signing_in: usize,
}

/// A sign-in under way ([`SignedInAccount::begin_sign_in`]); dropping it
/// finishes it.
pub struct SigningIn(SignedInAccount);

impl Drop for SigningIn {
    fn drop(&mut self) {
        let mut known = (self.0).0.write().unwrap_or_else(PoisonError::into_inner);
        known.signing_in = known.signing_in.saturating_sub(1);
    }
}

impl std::fmt::Debug for SigningIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SigningIn")
    }
}

/// What [`SignedInAccount`] knows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Signed {
    /// This run has not opened a session or seen a sign-in yet, and the
    /// database says an account was signed in when the last run stopped:
    /// the token kept is the one of the account on record, which a
    /// sign-in claims before it keeps the token.
    #[default]
    OnRecord,
    /// Nobody is signed in: reading stays on the device and is queued for
    /// no account. The first account to sign in on the device still gets
    /// it, as it adopts all the reading there.
    Nobody,
    /// This account is signed in.
    Account(domain::tracker::AccountId),
    /// A sign-in is under way: whose the reading is will be known once
    /// the worker claims the sync state, so none is queued.
    SigningIn,
}

impl SignedInAccount {
    /// Records who is signed in.
    pub fn set(&self, signed: Signed) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .signed = signed;
    }

    /// Notes a sign-in asked for: until the returned guard is dropped,
    /// this reads [`Signed::SigningIn`], whatever the worker sets
    /// meanwhile. The guard travels with the sign-in command, so the
    /// sign-in finishes however the command ends: handled, refused,
    /// never sent, dropped unhandled or lost in a panic.
    #[must_use = "the sign-in finishes when the guard is dropped"]
    pub fn begin_sign_in(&self) -> SigningIn {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .signing_in += 1;
        SigningIn(self.clone())
    }

    /// Who is signed in.
    #[must_use]
    pub fn get(&self) -> Signed {
        let known = self.0.read().unwrap_or_else(PoisonError::into_inner);
        if known.signing_in > 0 {
            Signed::SigningIn
        } else {
            known.signed.clone()
        }
    }
}

/// A secret store for tests: it keeps the token in memory, records what
/// was saved and removed, and can be told to fail.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct FakeSecrets(std::sync::Arc<std::sync::Mutex<FakeSecretsState>>);

#[cfg(test)]
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent failure switches of a test fake"
)]
pub(crate) struct FakeSecretsState {
    pub token: Option<AccessToken>,
    pub saves: usize,
    pub deletes: usize,
    /// Saves land in memory only, as without a secret service.
    pub memory_only: bool,
    /// Deletes fail, as with a locked keyring.
    pub fail_delete: bool,
    /// Saves land in memory only because the keyring stayed locked.
    pub locked: bool,
    /// No secret service runs: deletes answer `Ok` with nothing asked,
    /// and nothing survives a restart.
    pub no_service: bool,
}

#[cfg(test)]
impl FakeSecrets {
    pub(crate) fn state(&self) -> std::sync::MutexGuard<'_, FakeSecretsState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
impl TokenSource for FakeSecrets {
    fn load(&mut self) -> Option<AccessToken> {
        self.state().token.clone()
    }

    fn save(&mut self, token: &AccessToken) -> StoreStatus {
        let mut s = self.state();
        s.token = Some(token.clone());
        s.saves += 1;
        if s.locked {
            StoreStatus::MemoryOnly(Unavailable::Locked)
        } else if s.memory_only {
            StoreStatus::MemoryOnly(Unavailable::NoService)
        } else {
            StoreStatus::Persistent
        }
    }

    fn delete(&mut self) -> Result<(), StoreError> {
        let mut s = self.state();
        s.deletes += 1;
        if s.fail_delete {
            return Err(StoreError::Unavailable(Unavailable::Locked));
        }
        if s.no_service {
            // As the real store: nothing to ask, so nothing is removed.
            return Ok(());
        }
        s.token = None;
        Ok(())
    }

    fn persistent(&self) -> bool {
        !self.state().no_service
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
                title_language: None,
                avatar: None,
            },
        }));
        let at = |s| UNIX_EPOCH + Duration::from_secs(s);
        assert!(shared.get(at(1_700_000_100 - 60)).is_some());
        assert!(shared.get(at(1_700_000_100)).is_none(), "expired");
        shared.set(None);
        assert!(shared.get(at(0)).is_none());
    }
}
