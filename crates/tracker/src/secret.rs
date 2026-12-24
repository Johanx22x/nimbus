// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the token is kept between runs (ADR 0006).
//!
//! The Secret Service through `oo7`, which uses the Secret portal under
//! Flatpak; on Windows, the Credential Manager (`credentials`). When no secret service answers, or the user dismisses the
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

use std::borrow::Cow;
use std::fmt;

use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
use crate::error::clean;

#[cfg(windows)]
mod credentials;
use crate::token::AccessToken;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemKey {
    label: String,
    attributes: Vec<(Cow<'static, str>, String)>,
}

impl ItemKey {
    /// An item labelled `label`, found by `attributes`. The attributes
    /// should start with `("application", <app id>)`, so items of other
    /// apps never match.
    #[must_use]
    pub fn new(label: String, attributes: Vec<(&'static str, String)>) -> Self {
        Self {
            label,
            attributes: attributes
                .into_iter()
                .map(|(k, v)| (Cow::Borrowed(k), v))
                .collect(),
        }
    }

    /// An item as the store reported it: attribute names it chose.
    fn found(label: String, attributes: Vec<(String, String)>) -> Self {
        Self {
            label,
            attributes: attributes
                .into_iter()
                .map(|(k, v)| (Cow::Owned(k), v))
                .collect(),
        }
    }

    /// The label shown in the keyring app.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    fn session(tracker_id: &str) -> Self {
        Self::session_of(domain::product::APP_ID, domain::product::NAME, tracker_id)
    }

    fn session_of(app_id: &str, name: &str, tracker_id: &str) -> Self {
        Self::new(
            format!("{name} tracker session ({tracker_id})"),
            vec![
                ("application", app_id.to_owned()),
                ("tracker", tracker_id.to_owned()),
            ],
        )
    }

    /// The same item as written under the former app id, while the
    /// keyring may still hold it (ADR 0036). `None` once the ids are the
    /// same.
    #[must_use]
    pub fn former(&self) -> Option<Self> {
        if domain::product::FORMER_APP_ID == domain::product::APP_ID {
            return None;
        }
        let mut old = self.clone();
        for (k, v) in &mut old.attributes {
            if k == APPLICATION && v == domain::product::APP_ID {
                domain::product::FORMER_APP_ID.clone_into(v);
            }
        }
        (old != *self).then_some(old)
    }

    /// The attributes, as the secret store takes them.
    #[must_use]
    pub fn attrs(&self) -> Vec<(&str, &str)> {
        self.attributes
            .iter()
            .map(|(k, v)| (k.as_ref(), v.as_str()))
            .collect()
    }
}

/// The attribute every item of the app carries, holding its app id.
const APPLICATION: &str = "application";

/// An item [`Backend::find`] returned: its key and its secret.
pub struct Found {
    /// The item's label and every attribute it has.
    pub key: ItemKey,
    /// The secret, as stored.
    pub secret: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the secret.
        f.debug_struct("Found")
            .field("key", &self.key)
            .finish_non_exhaustive()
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
    /// Deletes every item whose attributes include all of `key`'s, as
    /// the Secret Service matches them; succeeds if there was none.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn delete(&self, key: &ItemKey) -> Result<(), Unavailable>;
    /// Deletes only the items whose attributes are exactly `key`'s (the
    /// service's own `xdg:schema` aside), never one that merely has more:
    /// for deleting one item found by [`Backend::find`].
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn delete_exact(&self, key: &ItemKey) -> Result<(), Unavailable>;
    /// Every item whose attributes include all of `attributes`, with its
    /// label, all its attributes and its secret.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn find(&self, attributes: &[(&str, &str)]) -> Result<Vec<Found>, Unavailable>;
    /// Stores raw bytes as the item `key`, replacing one with the same
    /// attributes: [`Backend::save`] for a secret that may not be UTF-8.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the store cannot be used.
    fn save_raw(&self, key: &ItemKey, secret: &[u8]) -> Result<(), Unavailable>;
}

/// What [`migrate_app_id`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Migrated {
    /// Items now under the new app id, their old copies deleted.
    pub moved: usize,
    /// Items written under the new id whose old copy is kept: the read
    /// back did not match. The next run retries.
    pub kept: usize,
    /// Old items left alone because the new id already holds a different
    /// secret, written since (a sign-in under the new name): it is never
    /// overwritten.
    pub newer: usize,
}

/// Moves every item of the app id `from` to the app id `to` (ADR 0036):
/// the same secret and attributes, `application` changed, and a label
/// that started with `from_name` starting with `to_name` instead. Each
/// item is written, read back by its new attributes and compared, and
/// only then is the old one deleted, so a failure at any point leaves
/// the secret in the keyring at least once. An item already under the
/// new id is never overwritten: the old one is deleted only if it holds
/// the same secret. Running it again is safe.
///
/// Finds the items before it asks to unlock, so a keyring with nothing
/// to move never shows a prompt.
///
/// # Errors
///
/// [`Unavailable`] when the store cannot be used: nothing more was
/// deleted, and a later run carries on.
pub fn migrate_app_id(
    backend: &dyn Backend,
    from: (&str, &str),
    to: (&str, &str),
) -> Result<Migrated, Unavailable> {
    let ((from_id, from_name), (to_id, to_name)) = (from, to);
    let mut done = Migrated::default();
    if from_id == to_id {
        return Ok(done);
    }
    for item in backend.find(&[(APPLICATION, from_id)])? {
        let label = item
            .key
            .label
            .strip_prefix(from_name)
            .map_or_else(|| item.key.label.clone(), |rest| format!("{to_name}{rest}"));
        let attributes = item
            .key
            .attributes
            .iter()
            .map(|(k, v)| {
                let v = if k == APPLICATION { to_id } else { v.as_str() };
                (k.clone().into_owned(), v.to_owned())
            })
            .collect();
        let new = ItemKey::found(label, attributes);
        match backend.load(&new)? {
            Some(there) if there.as_slice() == item.secret.as_slice() => {}
            Some(_) => {
                done.newer += 1;
                continue;
            }
            None => {
                backend.save_raw(&new, &item.secret)?;
                let back = backend.load(&new)?;
                if back.as_deref().map(Vec::as_slice) != Some(item.secret.as_slice()) {
                    done.kept += 1;
                    continue;
                }
            }
        }
        backend.delete_exact(&item.key)?;
        done.moved += 1;
    }
    Ok(done)
}

/// Connects to the Secret Service (or the Secret portal in a sandbox).
///
/// # Errors
///
/// [`Unavailable`] when there is no store to connect to.
pub fn connect() -> Result<Box<dyn Backend>, Unavailable> {
    #[cfg(windows)]
    return credentials::Credentials::connect();
    #[cfg(not(windows))]
    return Oo7::connect();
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
        Self::with_backend(ItemKey::session(tracker_id), connect())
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
        match connect() {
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
                let r = delete_with_former(b.as_ref(), &self.key).map_err(StoreError::Unavailable);
                if r.is_ok() {
                    // The store answered: it is usable again.
                    self.status = StoreStatus::Persistent;
                }
                r
            }
            None => match connect() {
                // The store may have come back, holding a token from an
                // earlier run.
                Ok(b) => {
                    let r =
                        delete_with_former(b.as_ref(), &self.key).map_err(StoreError::Unavailable);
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

/// Deletes `key`, and its copy under the former app id if the keyring
/// may still hold one: signing out never leaves a token behind under
/// either name (ADR 0006, criterion 1; ADR 0036).
///
/// # Errors
///
/// [`Unavailable`] when the store cannot be used.
pub fn delete_with_former(backend: &dyn Backend, key: &ItemKey) -> Result<(), Unavailable> {
    backend.delete(key)?;
    match key.former() {
        Some(old) => backend.delete(&old),
        None => Ok(()),
    }
}

/// The Secret Service (or the portal) through oo7.
#[cfg(target_os = "linux")]
struct Oo7 {
    keyring: oo7::Keyring,
}

#[cfg(target_os = "linux")]
impl Oo7 {
    fn connect() -> Result<Box<dyn Backend>, Unavailable> {
        futures_lite::future::block_on(async {
            let keyring = oo7::Keyring::new().await.map_err(classify)?;
            Ok(Box::new(Self { keyring }) as Box<dyn Backend>)
        })
    }
}

#[cfg(target_os = "linux")]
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

    fn delete_exact(&self, key: &ItemKey) -> Result<(), Unavailable> {
        futures_lite::future::block_on(async {
            self.keyring.unlock().await.map_err(classify)?;
            let schema = oo7::XDG_SCHEMA_ATTRIBUTE;
            let want: std::collections::BTreeMap<&str, &str> = key
                .attrs()
                .into_iter()
                .filter(|(k, _)| *k != schema)
                .collect();
            let search = key.attrs();
            for item in self.keyring.search_items(&search).await.map_err(classify)? {
                let have = item.attributes().await.map_err(classify)?;
                let have: std::collections::BTreeMap<&str, &str> = have
                    .iter()
                    .filter(|(k, _)| k.as_str() != schema)
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                if have == want {
                    item.delete().await.map_err(classify)?;
                }
            }
            Ok(())
        })
    }

    fn find(&self, attributes: &[(&str, &str)]) -> Result<Vec<Found>, Unavailable> {
        futures_lite::future::block_on(async {
            let attributes = attributes.to_vec();
            // Searching needs no unlock: a keyring with nothing to find
            // shows no prompt.
            if self
                .keyring
                .search_items(&attributes)
                .await
                .map_err(classify)?
                .is_empty()
            {
                return Ok(Vec::new());
            }
            self.keyring.unlock().await.map_err(classify)?;
            let mut found = Vec::new();
            for item in self
                .keyring
                .search_items(&attributes)
                .await
                .map_err(classify)?
            {
                let mut attrs: Vec<(String, String)> = item
                    .attributes()
                    .await
                    .map_err(classify)?
                    .into_iter()
                    .collect();
                attrs.sort();
                let label = item.label().await.map_err(classify)?;
                let secret = item.secret().await.map_err(classify)?;
                found.push(Found {
                    key: ItemKey::found(label, attrs),
                    secret: Zeroizing::new(secret.as_bytes().to_vec()),
                });
            }
            Ok(found)
        })
    }

    fn save_raw(&self, key: &ItemKey, secret: &[u8]) -> Result<(), Unavailable> {
        futures_lite::future::block_on(async {
            self.keyring.unlock().await.map_err(classify)?;
            self.keyring
                .create_item(&key.label, &key.attrs(), secret, true)
                .await
                .map_err(classify)
        })
    }
}

/// Maps oo7's errors to what the UI can act on. D-Bus errors carry no
/// secret bytes, so their text is safe to show (docs/spikes/s4.md,
/// finding 12).
#[cfg(target_os = "linux")]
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

/// No secret store but on Linux and Windows: the token stays in memory
/// for the session, and the status says so, as when no Secret Service
/// answers.
#[cfg(not(any(target_os = "linux", windows)))]
struct Oo7;

#[cfg(not(any(target_os = "linux", windows)))]
impl Oo7 {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the same signature as the Secret Service's"
    )]
    fn connect() -> Result<Box<dyn Backend>, Unavailable> {
        Err(Unavailable::NoService)
    }
}

/// An in-memory [`Backend`] whose availability tests switch, for this
/// crate's tests and the app's.
#[cfg(any(test, feature = "test-support"))]
pub mod fake {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use zeroize::Zeroizing;

    use super::{Backend, Found, ItemKey, Unavailable};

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
        /// `Some` makes every call fail with that reason once this many
        /// more calls have worked.
        pub down_after: Arc<Mutex<Option<(usize, Unavailable)>>>,
        /// When set, [`Backend::load`] returns these bytes instead of
        /// what is stored: a store that reads back wrong.
        pub garble_loads: Arc<Mutex<Option<Vec<u8>>>>,
    }

    impl Fake {
        fn check(&self) -> Result<(), Unavailable> {
            {
                let mut after = self
                    .down_after
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match after.as_mut() {
                    Some((0, why)) => return Err(why.clone()),
                    Some((n, _)) => *n -= 1,
                    None => {}
                }
            }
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

        /// Stores an item with these attributes and label, as another
        /// program might.
        pub fn insert(&self, label: &str, attributes: &[(&str, &str)], secret: &[u8]) {
            let a: Attributes = attributes
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            let mut items = self.items();
            items.retain(|i| i.0 != a);
            items.push((a, label.to_owned(), secret.to_vec()));
        }

        /// Stores raw bytes, as another program might.
        pub fn save_bytes(&self, key: &ItemKey, secret: &[u8]) {
            let a = Self::attrs(key);
            let mut items = self.items();
            items.retain(|i| i.0 != a);
            items.push((a, key.label.clone(), secret.to_vec()));
        }
    }

    /// Whether `have` holds every attribute of `want`: how the Secret
    /// Service matches a search.
    fn covers(have: &Attributes, want: &Attributes) -> bool {
        want.iter().all(|w| have.contains(w))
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
            let garble = self
                .garble_loads
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            Ok(self
                .items()
                .iter()
                .find(|i| covers(&i.0, &a))
                .map(|i| Zeroizing::new(garble.unwrap_or_else(|| i.2.clone()))))
        }

        fn delete(&self, key: &ItemKey) -> Result<(), Unavailable> {
            self.check()?;
            let a = Self::attrs(key);
            // As the Secret Service: every item with at least these.
            self.items().retain(|i| !covers(&i.0, &a));
            Ok(())
        }

        fn delete_exact(&self, key: &ItemKey) -> Result<(), Unavailable> {
            self.check()?;
            let mut a = Self::attrs(key);
            a.sort();
            self.items().retain(|i| {
                let mut have = i.0.clone();
                have.sort();
                have != a
            });
            Ok(())
        }

        fn find(&self, attributes: &[(&str, &str)]) -> Result<Vec<Found>, Unavailable> {
            self.check()?;
            Ok(self
                .items()
                .iter()
                .filter(|i| {
                    attributes
                        .iter()
                        .all(|(k, v)| i.0.iter().any(|(ik, iv)| ik == k && iv == v))
                })
                .map(|i| Found {
                    key: ItemKey::found(i.1.clone(), i.0.clone()),
                    secret: Zeroizing::new(i.2.clone()),
                })
                .collect())
        }

        fn save_raw(&self, key: &ItemKey, secret: &[u8]) -> Result<(), Unavailable> {
            self.check()?;
            self.save_bytes(key, secret);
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

    // The migration's ids, written out so the tests mean something even
    // while the former and the current product constants are the same.
    const OLD: (&str, &str) = ("org.example.Old", "Old");
    const NEW: (&str, &str) = ("org.example.New", "New");

    fn old_items(fake: &Fake) {
        fake.insert(
            "Old tracker session (faketracker)",
            &[("application", OLD.0), ("tracker", "faketracker")],
            b"FICTIONAL-session-token-0001",
        );
        fake.insert(
            "Old feed key: Mine",
            &[
                ("application", OLD.0),
                ("kind", "feed-api-key"),
                ("feed", "f1"),
            ],
            b"FICTIONAL-feed-key-0001",
        );
        fake.insert(
            "Somebody else's",
            &[
                ("application", "org.example.Other"),
                ("tracker", "faketracker"),
            ],
            b"FICTIONAL-other-0001",
        );
    }

    fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn migration_moves_items_with_their_attributes() {
        let fake = Fake::default();
        old_items(&fake);
        let done = migrate_app_id(&fake, OLD, NEW).unwrap();
        assert_eq!(
            done,
            Migrated {
                moved: 2,
                kept: 0,
                newer: 0
            }
        );
        let mut now: Vec<_> = fake
            .attributes()
            .into_iter()
            .zip(fake.labels())
            .zip(fake.stored())
            .map(|((a, l), s)| (a, l, s))
            .collect();
        now.sort();
        let mut want = vec![
            (
                owned(&[
                    ("application", "org.example.Other"),
                    ("tracker", "faketracker"),
                ]),
                "Somebody else's".to_owned(),
                "FICTIONAL-other-0001".to_owned(),
            ),
            (
                owned(&[("application", NEW.0), ("tracker", "faketracker")]),
                "New tracker session (faketracker)".to_owned(),
                "FICTIONAL-session-token-0001".to_owned(),
            ),
            (
                owned(&[
                    ("application", NEW.0),
                    ("kind", "feed-api-key"),
                    ("feed", "f1"),
                ]),
                "New feed key: Mine".to_owned(),
                "FICTIONAL-feed-key-0001".to_owned(),
            ),
        ];
        want.sort();
        assert_eq!(now, want);
        // A second run finds nothing to move.
        assert_eq!(
            migrate_app_id(&fake, OLD, NEW).unwrap(),
            Migrated::default()
        );
        assert_eq!(fake.stored().len(), 3);
    }

    #[test]
    fn migration_with_the_same_ids_touches_nothing() {
        let fake = Fake::default();
        old_items(&fake);
        fake.go_down(Some(Unavailable::Locked));
        // Not even a call: a locked store would fail it.
        assert_eq!(
            migrate_app_id(&fake, OLD, OLD).unwrap(),
            Migrated::default()
        );
    }

    #[test]
    fn a_locked_store_keeps_the_old_items_for_a_later_run() {
        let fake = Fake::default();
        old_items(&fake);
        fake.go_down(Some(Unavailable::Locked));
        assert_eq!(
            migrate_app_id(&fake, OLD, NEW).unwrap_err(),
            Unavailable::Locked
        );
        fake.go_down(None);
        assert_eq!(fake.stored().len(), 3);
        assert!(fake.labels().iter().all(|l| !l.starts_with("New")));
        // Unlocked later, the next start moves them.
        assert_eq!(migrate_app_id(&fake, OLD, NEW).unwrap().moved, 2);
    }

    #[test]
    fn an_item_that_reads_back_wrong_keeps_its_old_copy() {
        let fake = Fake::default();
        old_items(&fake);
        *fake.garble_loads.lock().unwrap() = Some(b"something else".to_vec());
        let done = migrate_app_id(&fake, OLD, NEW).unwrap();
        assert_eq!(
            done,
            Migrated {
                moved: 0,
                kept: 2,
                newer: 0
            }
        );
        let old = fake
            .attributes()
            .iter()
            .filter(|a| a.contains(&("application".to_owned(), OLD.0.to_owned())))
            .count();
        assert_eq!(old, 2, "both old items are still there");
        *fake.garble_loads.lock().unwrap() = None;
        assert_eq!(migrate_app_id(&fake, OLD, NEW).unwrap().moved, 2);
        assert_eq!(fake.stored().len(), 3);
    }

    #[test]
    fn a_store_that_fails_before_the_delete_keeps_the_old_copy() {
        let fake = Fake::default();
        old_items(&fake);
        // find, save and load work; the delete fails.
        *fake.down_after.lock().unwrap() = Some((3, Unavailable::Locked));
        assert!(migrate_app_id(&fake, OLD, NEW).is_err());
        *fake.down_after.lock().unwrap() = None;
        let secrets = fake.stored();
        assert_eq!(
            secrets
                .iter()
                .filter(|s| *s == "FICTIONAL-session-token-0001" || *s == "FICTIONAL-feed-key-0001")
                .count(),
            3,
            "one item written twice, the other not yet moved: {secrets:?}"
        );
        assert_eq!(migrate_app_id(&fake, OLD, NEW).unwrap().moved, 2);
        assert_eq!(fake.stored().len(), 3);
    }

    #[test]
    fn an_item_already_under_the_new_id_is_never_overwritten() {
        let fake = Fake::default();
        old_items(&fake);
        // The keyring was locked on the first start, and the user signed
        // in again under the new name.
        fake.insert(
            "New tracker session (faketracker)",
            &[("application", NEW.0), ("tracker", "faketracker")],
            b"FICTIONAL-newer-token-0002",
        );
        let done = migrate_app_id(&fake, OLD, NEW).unwrap();
        assert_eq!(
            done,
            Migrated {
                moved: 1,
                kept: 0,
                newer: 1
            }
        );
        let new_key = ItemKey::new(
            String::new(),
            vec![
                ("application", NEW.0.to_owned()),
                ("tracker", "faketracker".to_owned()),
            ],
        );
        assert_eq!(
            fake.load(&new_key).unwrap().as_deref().map(Vec::as_slice),
            Some(b"FICTIONAL-newer-token-0002".as_slice())
        );
        // The old one stays: it is not the same secret.
        assert!(
            fake.stored()
                .contains(&"FICTIONAL-session-token-0001".to_owned())
        );
    }

    #[test]
    fn an_old_item_equal_to_the_new_one_is_deleted() {
        let fake = Fake::default();
        old_items(&fake);
        fake.insert(
            "New tracker session (faketracker)",
            &[("application", NEW.0), ("tracker", "faketracker")],
            b"FICTIONAL-session-token-0001",
        );
        let done = migrate_app_id(&fake, OLD, NEW).unwrap();
        assert_eq!(
            done,
            Migrated {
                moved: 2,
                kept: 0,
                newer: 0
            }
        );
        assert_eq!(fake.stored().len(), 3);
    }

    #[test]
    fn migrating_one_item_never_deletes_another_with_more_attributes() {
        let fake = Fake::default();
        fake.insert(
            "Old tracker session (faketracker)",
            &[("application", OLD.0), ("tracker", "faketracker")],
            b"FICTIONAL-a",
        );
        fake.insert(
            "Old tracker session (faketracker, other)",
            &[
                ("application", OLD.0),
                ("tracker", "faketracker"),
                ("account", "2"),
            ],
            b"FICTIONAL-b",
        );
        // The first item moves; then the store goes away.
        *fake.down_after.lock().unwrap() = Some((5, Unavailable::Locked));
        assert!(migrate_app_id(&fake, OLD, NEW).is_err());
        *fake.down_after.lock().unwrap() = None;
        assert!(
            fake.stored().contains(&"FICTIONAL-b".to_owned()),
            "the second item is still somewhere: {:?}",
            fake.stored()
        );
        assert_eq!(migrate_app_id(&fake, OLD, NEW).unwrap().moved, 1);
        let mut left = fake.stored();
        left.sort();
        assert_eq!(left, ["FICTIONAL-a", "FICTIONAL-b"]);
    }

    #[test]
    fn signing_out_deletes_under_the_former_app_id_too() {
        let fake = Fake::default();
        let key = ItemKey::session("faketracker");
        fake.save(&key, TOK).unwrap();
        if let Some(old) = key.former() {
            fake.save(&old, TOK).unwrap();
        }
        delete_with_former(&fake, &key).unwrap();
        assert_eq!(fake.stored(), Vec::<String>::new());
    }

    #[test]
    fn the_former_key_differs_only_in_the_app_id() {
        let key = ItemKey::session("faketracker");
        match key.former() {
            None => assert_eq!(domain::product::FORMER_APP_ID, domain::product::APP_ID),
            Some(old) => {
                assert_eq!(old.label(), key.label());
                assert_eq!(
                    old.attrs(),
                    [
                        ("application", domain::product::FORMER_APP_ID),
                        ("tracker", "faketracker")
                    ]
                );
            }
        }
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
        let key = ItemKey::new(
            format!("{} test item, safe to delete", domain::product::NAME),
            vec![
                ("application", format!("{}.Test", domain::product::APP_ID)),
                ("tracker", "test-only".to_owned()),
            ],
        );
        let mut s = SessionStore::with_backend(key, connect());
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
