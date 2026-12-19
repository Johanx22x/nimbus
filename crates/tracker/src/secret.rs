// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the token is kept between runs (ADR 0006).
//!
//! The Secret Service through `oo7`, which uses the Secret portal under
//! Flatpak. When no secret service answers, or the user dismisses the
//! unlock prompt, the token stays in memory for this session only and
//! [`SessionStore::status`] says so, for the UI to tell the user. There is
//! **no** file fallback: a year-long, full-access token is never written
//! in plain text.
//!
//! Every call blocks on D-Bus and may show the unlock prompt: run it off
//! the UI thread.
//!
//! The item store underneath ([`ItemKey`], [`Backend`], [`connect`]) is
//! shared: the app keeps its feed API keys through it too (ADR 0018), so
//! there is one Secret Service adapter and one mapping of its errors.

use std::fmt;

use zeroize::Zeroizing;

use crate::{error::clean, token::AccessToken};

/// Where the token lives right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreStatus {
    /// In the system's secret store: the next start finds it.
    Persistent,
    /// In memory only: the user logs in again on the next start.
    MemoryOnly(Unavailable),
}

/// Why the secret store cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// No secret service on the session bus (and no portal in a sandbox).
    NoService,
    /// The collection stayed locked: the user dismissed the unlock prompt.
    Locked,
    /// Anything else, with the store's message.
    Failed(String),
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoService => f.write_str("no secret service is running"),
            Self::Locked => f.write_str("the keyring stayed locked"),
            Self::Failed(m) => write!(f, "the secret store failed: {m}"),
        }
    }
}

/// Why a store operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The secret store cannot be reached; see [`Unavailable`].
    Unavailable(Unavailable),
    /// The stored item is not a token this app wrote.
    Corrupt,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(u) => write!(f, "secret store unavailable: {u}"),
            Self::Corrupt => f.write_str("the stored token is not valid"),
        }
    }
}

impl std::error::Error for StoreError {}

/// One item's identity in the secret store: the label the keyring app
/// shows, and the attributes that find it again.
#[derive(Debug, Clone)]
pub struct ItemKey {
    label: String,
    attributes: Vec<(&'static str, String)>,
}

impl ItemKey {
    /// An item labelled `label`, found by `attributes`. The attributes
    /// should start with `("application", <app id>)`, so items of other
    /// apps never match.
    #[must_use]
    pub fn new(label: String, attributes: Vec<(&'static str, String)>) -> Self {
        Self { label, attributes }
    }

    /// The label shown in the keyring app.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    fn session(tracker_id: &str) -> Self {
        Self {
            label: format!("{} tracker session ({tracker_id})", domain::product::NAME),
            attributes: vec![
                ("application", domain::product::APP_ID.to_owned()),
                ("tracker", tracker_id.to_owned()),
            ],
        }
    }

    /// The attributes, as the secret store takes them.
    #[must_use]
    pub fn attrs(&self) -> Vec<(&str, &str)> {
        self.attributes
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect()
    }
}

/// A secret store of items keyed by attributes: the Secret Service
/// through [`connect`], or a fake in tests. Every call may block on D-Bus.
pub trait Backend: Send {
    /// Stores `secret` as the item `key`, replacing one with the same
    /// attributes.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn save(&self, key: &ItemKey, secret: &str) -> Result<(), Unavailable>;
    /// The secret of the item `key`, as stored: the caller checks it
    /// (it may not even be UTF-8 if another program wrote it).
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<Vec<u8>>>, Unavailable>;
    /// Deletes the item `key`; succeeds if there was none.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn delete(&self, key: &ItemKey) -> Result<(), Unavailable>;
}

/// Connects to the Secret Service (or the Secret portal in a sandbox).
///
/// # Errors
///
/// [`Unavailable`] when there is no store to connect to.
pub fn connect() -> Result<Box<dyn Backend>, Unavailable> {
    Oo7::connect()
}

/// The token of one tracker, in the secret store or, failing that, in
/// memory.
pub struct SessionStore {
    key: ItemKey,
    backend: Option<Box<dyn Backend>>,
    status: StoreStatus,
    memory: Option<AccessToken>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionStore")
            .field("status", &self.status)
            .field("in_memory", &self.memory.is_some())
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// Connects to the secret store for the tracker with this
    /// [`crate::Tracker::id`]. Never fails: when the store is unavailable
    /// the status is [`StoreStatus::MemoryOnly`].
    #[must_use]
    pub fn open(tracker_id: &str) -> Self {
        Self::with_backend(ItemKey::session(tracker_id), Oo7::connect())
    }

    fn with_backend(key: ItemKey, backend: Result<Box<dyn Backend>, Unavailable>) -> Self {
        match backend {
            Ok(b) => Self {
                key,
                backend: Some(b),
                status: StoreStatus::Persistent,
                memory: None,
            },
            Err(why) => Self {
                key,
                backend: None,
                status: StoreStatus::MemoryOnly(why),
                memory: None,
            },
        }
    }

    /// Where the token lives right now, for the UI.
    #[must_use]
    pub fn status(&self) -> &StoreStatus {
        &self.status
    }

    /// Tries the secret store again after [`StoreStatus::MemoryOnly`],
    /// e.g. when the user asks to retry. A token held in memory is moved
    /// to the store if it now works.
    pub fn retry(&mut self) -> &StoreStatus {
        if self.status == StoreStatus::Persistent {
            return &self.status;
        }
        if self.backend.is_some() {
            if let Some(t) = self.memory.clone() {
                self.save(&t);
            } else if let Some(b) = &self.backend {
                match b.load(&self.key) {
                    Ok(_) => self.status = StoreStatus::Persistent,
                    Err(why) => self.fall_back(why),
                }
            }
            return &self.status;
        }
        match Oo7::connect() {
            Ok(b) => {
                self.backend = Some(b);
                self.status = StoreStatus::Persistent;
                if let Some(t) = self.memory.clone() {
                    self.save(&t);
                }
            }
            Err(why) => self.status = StoreStatus::MemoryOnly(why),
        }
        &self.status
    }

    /// Records a failed store operation. The backend is kept: a dismissed
    /// unlock prompt or a passing failure must not turn later saves into
    /// memory-only ones, or the old item would outlive a new login.
    fn fall_back(&mut self, why: Unavailable) {
        self.status = StoreStatus::MemoryOnly(why);
    }

    /// Keeps the token, replacing any earlier one: in the secret store if
    /// it works, else in memory. Returns where it went.
    ///
    /// When this returns [`StoreStatus::MemoryOnly`] with a store present,
    /// an older token may still be stored. The token kept in memory wins
    /// over it for this session, and replaces it at the next successful
    /// [`load`](Self::load) or [`retry`](Self::retry); the UI should say
    /// that the new session was not saved.
    pub fn save(&mut self, token: &AccessToken) -> &StoreStatus {
        if let Some(b) = &self.backend {
            match b.save(&self.key, token.expose()) {
                Ok(()) => {
                    self.memory = None;
                    self.status = StoreStatus::Persistent;
                    return &self.status;
                }
                Err(why) => self.fall_back(why),
            }
        }
        self.memory = Some(token.clone());
        &self.status
    }

    /// The kept token, `None` if there is none.
    ///
    /// # Errors
    ///
    /// [`StoreError::Corrupt`] when the stored item is not a token. A store
    /// that became unavailable is not an error: the status changes to
    /// [`StoreStatus::MemoryOnly`] and the token in memory, if any, is
    /// returned.
    pub fn load(&mut self) -> Result<Option<AccessToken>, StoreError> {
        // A token saved in memory this session is newer than anything in
        // the store: write it there if the store works again.
        if let Some(t) = self.memory.clone() {
            if self.backend.is_some() {
                self.save(&t);
            }
            return Ok(Some(t));
        }
        if let Some(b) = &self.backend {
            match b.load(&self.key) {
                Ok(None) => return Ok(None),
                Ok(Some(raw)) => {
                    // A secret that is not UTF-8 is not ours; parse then
                    // refuses the replacement characters.
                    let text = Zeroizing::new(String::from_utf8_lossy(&raw).into_owned());
                    return AccessToken::parse(&text)
                        .map(Some)
                        .map_err(|_| StoreError::Corrupt);
                }
                Err(why) => self.fall_back(why),
            }
        }
        Ok(self.memory.clone())
    }

    /// Forgets the token everywhere (logout). Succeeds if there was none.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unavailable`] when a token may still be in the secret
    /// store but the store cannot be reached to remove it. The copy in
    /// memory is gone either way.
    pub fn delete(&mut self) -> Result<(), StoreError> {
        self.memory = None;
        match &self.backend {
            Some(b) => {
                let r = b.delete(&self.key).map_err(StoreError::Unavailable);
                if r.is_ok() {
                    // The store answered: it is usable again.
                    self.status = StoreStatus::Persistent;
                }
                r
            }
            None => match Oo7::connect() {
                // The store may have come back, holding a token from an
                // earlier run.
                Ok(b) => {
                    let r = b.delete(&self.key).map_err(StoreError::Unavailable);
                    if r.is_ok() {
                        self.backend = Some(b);
                        self.status = StoreStatus::Persistent;
                    }
                    r
                }
                Err(Unavailable::NoService) => Ok(()),
                Err(why) => Err(StoreError::Unavailable(why)),
            },
        }
    }
}

/// The Secret Service (or the portal) through oo7.
struct Oo7 {
    keyring: oo7::Keyring,
}

impl Oo7 {
    fn connect() -> Result<Box<dyn Backend>, Unavailable> {
        futures_lite::future::block_on(async {
            let keyring = oo7::Keyring::new().await.map_err(classify)?;
            Ok(Box::new(Self { keyring }) as Box<dyn Backend>)
        })
    }
}

impl Backend for Oo7 {
    fn save(&self, key: &ItemKey, secret: &str) -> Result<(), Unavailable> {
        futures_lite::future::block_on(async {
            // Shows the unlock prompt if the collection is locked.
            self.keyring.unlock().await.map_err(classify)?;
            self.keyring
                .create_item(&key.label, &key.attrs(), secret.as_bytes(), true)
                .await
                .map_err(classify)
        })
    }

    fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<Vec<u8>>>, Unavailable> {
        futures_lite::future::block_on(async {
            self.keyring.unlock().await.map_err(classify)?;
            let items = self
                .keyring
                .search_items(&key.attrs())
                .await
                .map_err(classify)?;
            let Some(item) = items.first() else {
                return Ok(None);
            };
            let secret = item.secret().await.map_err(classify)?;
            Ok(Some(Zeroizing::new(secret.as_bytes().to_vec())))
        })
    }

    fn delete(&self, key: &ItemKey) -> Result<(), Unavailable> {
        futures_lite::future::block_on(async {
            self.keyring.unlock().await.map_err(classify)?;
            self.keyring.delete(&key.attrs()).await.map_err(classify)
        })
    }
}

/// Maps oo7's errors to what the UI can act on. D-Bus errors carry no
/// secret bytes, so their text is safe to show (docs/spikes/s4.md,
/// finding 12).
fn classify(e: oo7::Error) -> Unavailable {
    match e {
        oo7::Error::DBus(
            oo7::dbus::Error::Dismissed
            | oo7::dbus::Error::Service(oo7::dbus::ServiceError::IsLocked(_)),
        ) => Unavailable::Locked,
        other => {
            let text = other.to_string();
            if text.contains("ServiceUnknown")
                || text.contains("NameHasNoOwner")
                || text.contains("PortalNotFound")
            {
                Unavailable::NoService
            } else {
                Unavailable::Failed(clean(&text))
            }
        }
    }
}

/// An in-memory [`Backend`] whose availability tests switch, for this
/// crate's tests and the app's.
#[cfg(any(test, feature = "test-support"))]
pub mod fake {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use zeroize::Zeroizing;

    use super::{Backend, ItemKey, Unavailable};

    /// Attributes as owned pairs.
    pub type Attributes = Vec<(String, String)>;

    /// One stored item: attributes, label, secret.
    type Item = (Attributes, String, Vec<u8>);

    /// The fake store. Clones share their items.
    #[derive(Clone, Default)]
    pub struct Fake {
        items: Arc<Mutex<Vec<Item>>>,
        /// `Some` makes every call fail with that reason.
        pub down: Arc<Mutex<Option<Unavailable>>>,
    }

    impl Fake {
        fn check(&self) -> Result<(), Unavailable> {
            self.down
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .map_or(Ok(()), Err)
        }

        fn items(&self) -> MutexGuard<'_, Vec<Item>> {
            self.items.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn attrs(key: &ItemKey) -> Attributes {
            key.attrs()
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        }

        /// Makes every call fail with `why`, or work again with `None`.
        pub fn go_down(&self, why: Option<Unavailable>) {
            *self.down.lock().unwrap_or_else(PoisonError::into_inner) = why;
        }

        /// The secret of every item, oldest first.
        #[must_use]
        pub fn stored(&self) -> Vec<String> {
            self.items()
                .iter()
                .map(|i| String::from_utf8_lossy(&i.2).into_owned())
                .collect()
        }

        /// The label of every item, oldest first.
        #[must_use]
        pub fn labels(&self) -> Vec<String> {
            self.items().iter().map(|i| i.1.clone()).collect()
        }

        /// The attributes of every item, oldest first.
        #[must_use]
        pub fn attributes(&self) -> Vec<Attributes> {
            self.items().iter().map(|i| i.0.clone()).collect()
        }

        /// Stores raw bytes, as another program might.
        pub fn save_bytes(&self, key: &ItemKey, secret: &[u8]) {
            let a = Self::attrs(key);
            let mut items = self.items();
            items.retain(|i| i.0 != a);
            items.push((a, key.label.clone(), secret.to_vec()));
        }
    }

    impl Backend for Fake {
        fn save(&self, key: &ItemKey, secret: &str) -> Result<(), Unavailable> {
            self.check()?;
            self.save_bytes(key, secret.as_bytes());
            Ok(())
        }

        fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<Vec<u8>>>, Unavailable> {
            self.check()?;
            let a = Self::attrs(key);
            Ok(self
                .items()
                .iter()
                .find(|i| i.0 == a)
                .map(|i| Zeroizing::new(i.2.clone())))
        }

        fn delete(&self, key: &ItemKey) -> Result<(), Unavailable> {
            self.check()?;
            let a = Self::attrs(key);
            self.items().retain(|i| i.0 != a);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::fake::Fake;

    const TOK: &str = "FICTIONAL-session-token-0001";

    fn store(fake: &Fake) -> SessionStore {
        SessionStore::with_backend(ItemKey::session("faketracker"), Ok(Box::new(fake.clone())))
    }

    fn tok() -> AccessToken {
        AccessToken::parse(TOK).unwrap()
    }

    #[test]
    fn saves_loads_and_deletes_in_the_store() {
        let fake = Fake::default();
        let mut s = store(&fake);
        assert_eq!(s.load().unwrap().map(|t| t.expose().to_owned()), None);
        assert_eq!(s.save(&tok()), &StoreStatus::Persistent);
        assert_eq!(fake.stored(), vec![TOK.to_owned()]);
        assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
        // Saving again replaces, not duplicates.
        s.save(&tok());
        assert_eq!(fake.stored().len(), 1);
        s.delete().unwrap();
        assert_eq!(fake.stored(), Vec::<String>::new());
        assert!(s.load().unwrap().is_none());
    }

    #[test]
    fn items_are_keyed_by_app_and_tracker() {
        let key = ItemKey::session("faketracker");
        assert_eq!(
            key.attrs(),
            vec![
                ("application", domain::product::APP_ID),
                ("tracker", "faketracker")
            ]
        );
        assert!(key.label.contains("faketracker"));
    }

    #[test]
    fn no_service_means_memory_only() {
        let mut s = SessionStore::with_backend(
            ItemKey::session("faketracker"),
            Err(Unavailable::NoService),
        );
        assert_eq!(s.status(), &StoreStatus::MemoryOnly(Unavailable::NoService));
        assert_eq!(
            s.save(&tok()),
            &StoreStatus::MemoryOnly(Unavailable::NoService)
        );
        assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
        assert!(!format!("{s:?}").contains("FICTIONAL"));
    }

    #[test]
    fn a_store_that_fails_later_falls_back_to_memory() {
        let fake = Fake::default();
        let mut s = store(&fake);
        *fake.down.lock().unwrap() = Some(Unavailable::Locked);
        assert_eq!(
            s.save(&tok()),
            &StoreStatus::MemoryOnly(Unavailable::Locked)
        );
        assert!(fake.stored().is_empty(), "nothing may reach the store");
        assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
    }

    #[test]
    fn a_dismissed_prompt_at_load_does_not_strand_the_old_token() {
        let fake = Fake::default();
        let mut s = store(&fake);
        fake.save(
            &ItemKey::session("faketracker"),
            "FICTIONAL-old-account-token",
        )
        .unwrap();
        // The user dismisses the unlock prompt at start.
        *fake.down.lock().unwrap() = Some(Unavailable::Locked);
        assert!(s.load().unwrap().is_none());
        assert_eq!(s.status(), &StoreStatus::MemoryOnly(Unavailable::Locked));
        // The next login saves through the store again, replacing the old
        // account's token.
        *fake.down.lock().unwrap() = None;
        assert_eq!(s.save(&tok()), &StoreStatus::Persistent);
        assert_eq!(fake.stored(), vec![TOK.to_owned()]);
    }

    #[test]
    fn a_token_kept_in_memory_wins_and_is_written_later() {
        let fake = Fake::default();
        let mut s = store(&fake);
        fake.save(
            &ItemKey::session("faketracker"),
            "FICTIONAL-old-account-token",
        )
        .unwrap();
        *fake.down.lock().unwrap() = Some(Unavailable::Locked);
        assert_eq!(
            s.save(&tok()),
            &StoreStatus::MemoryOnly(Unavailable::Locked)
        );
        // Still locked: the new token is what load returns, not the old one.
        assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
        *fake.down.lock().unwrap() = None;
        assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
        assert_eq!(s.status(), &StoreStatus::Persistent);
        assert_eq!(fake.stored(), vec![TOK.to_owned()]);
    }

    #[test]
    fn a_working_delete_clears_a_memory_only_status() {
        let fake = Fake::default();
        let mut s = store(&fake);
        *fake.down.lock().unwrap() = Some(Unavailable::Locked);
        assert_eq!(
            s.save(&tok()),
            &StoreStatus::MemoryOnly(Unavailable::Locked)
        );
        *fake.down.lock().unwrap() = None;
        s.delete().unwrap();
        assert_eq!(s.status(), &StoreStatus::Persistent);
    }

    #[test]
    fn a_load_failure_is_a_status_not_an_error() {
        let fake = Fake::default();
        let mut s = store(&fake);
        s.save(&tok());
        *fake.down.lock().unwrap() = Some(Unavailable::Failed("x".into()));
        assert!(s.load().unwrap().is_none());
        assert_eq!(
            s.status(),
            &StoreStatus::MemoryOnly(Unavailable::Failed("x".into()))
        );
    }

    #[test]
    fn a_foreign_item_is_corrupt() {
        let fake = Fake::default();
        let mut s = store(&fake);
        fake.save(&ItemKey::session("faketracker"), "not a token")
            .unwrap();
        assert_eq!(s.load().unwrap_err(), StoreError::Corrupt);
    }

    #[test]
    fn delete_reports_a_store_it_cannot_reach() {
        let fake = Fake::default();
        let mut s = store(&fake);
        s.save(&tok());
        *fake.down.lock().unwrap() = Some(Unavailable::Locked);
        assert_eq!(
            s.delete().unwrap_err(),
            StoreError::Unavailable(Unavailable::Locked)
        );
        assert_eq!(fake.stored(), vec![TOK.to_owned()]);
    }

    /// Opt-in: saves, reads back and deletes a fictional token in the real
    /// Secret Service, under a test-only item that it removes again.
    /// `TRACKER_SECRET_TESTS=1 cargo test -p tracker -- --ignored secret_`
    #[test]
    #[ignore = "uses the session's Secret Service; set TRACKER_SECRET_TESTS=1"]
    fn secret_service_round_trip() {
        if std::env::var_os("TRACKER_SECRET_TESTS").is_none() {
            return;
        }
        let key = ItemKey {
            label: format!("{} test item, safe to delete", domain::product::NAME),
            attributes: vec![
                ("application", format!("{}.Test", domain::product::APP_ID)),
                ("tracker", "test-only".to_owned()),
            ],
        };
        let mut s = SessionStore::with_backend(key, Oo7::connect());
        match s.status().clone() {
            StoreStatus::MemoryOnly(why) => {
                // No service: check the fallback instead.
                eprintln!("secret store unavailable: {why}");
                assert_eq!(s.save(&tok()), &StoreStatus::MemoryOnly(why));
                assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
            }
            StoreStatus::Persistent => {
                assert_eq!(s.save(&tok()), &StoreStatus::Persistent);
                assert_eq!(s.load().unwrap().unwrap().expose(), TOK);
                s.delete().unwrap();
                assert!(s.load().unwrap().is_none());
            }
        }
    }
}
