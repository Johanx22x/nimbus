// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Feed API keys: one Secret Service item per feed (ADR 0018).
//!
//! The same rules as the tracker token (ADR 0006): the Secret Service
//! through `oo7`, and when no secret service answers, or the user
//! dismisses the unlock prompt, keys stay in memory for this session only
//! and [`FeedKeys::status`] says so. There is no file fallback.
//!
//! A key is never logged, shown or put in an error: [`ApiKey`] prints as
//! `<redacted>`, and [`SecretUrl`] holds an address with a key in it next
//! to the same address with the key redacted, which is all it prints.
//!
//! The key type and its length limit are the feed fetcher's
//! (`sources::template::ApiKey`), so a key accepted here is one a template
//! can be filled with. The keyring itself is the tracker's item store
//! (`tracker::secret`), with this module's own attributes.
//!
//! Every [`FeedKeys`] call blocks on D-Bus and may show the unlock
//! prompt: run it off the UI thread.

use std::collections::HashMap;
use std::fmt;

pub use sources::template::{ApiKey, REDACTED, redact};
use tracker::secret::{Backend, ItemKey, StoreStatus, Unavailable};
use zeroize::Zeroizing;

use super::config::FeedId;

/// Longest key accepted, in bytes: the feed fetcher's limit.
pub const MAX_KEY_LEN: usize = sources::template::MAX_API_KEY_BYTES;

/// Checks a key as the user typed it, without its surrounding spaces.
/// Use this rather than [`ApiKey::new`]: it also refuses invisible
/// characters (`domain::text::is_hidden`), which the fetcher's check
/// does not look for.
///
/// # Errors
///
/// [`KeyError::Invalid`] if it is empty, longer than [`MAX_KEY_LEN`]
/// bytes, or has whitespace, control or invisible characters inside.
pub fn parse_key(raw: &str) -> Result<ApiKey, KeyError> {
    // `ApiKey::new` refuses whitespace and control characters only; the
    // shared list also covers the invisible ones.
    if raw.trim().chars().any(domain::text::is_hidden) {
        return Err(KeyError::Invalid);
    }
    ApiKey::new(raw).map_err(|_| KeyError::Invalid)
}

/// Why a key cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// Not a key this app accepts; see [`parse_key`].
    Invalid,
    /// The stored item is not a key this app wrote.
    Corrupt,
    /// The secret store cannot be reached.
    Unavailable(Unavailable),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => write!(
                f,
                "a key is 1 to {MAX_KEY_LEN} characters without spaces or control characters"
            ),
            Self::Corrupt => f.write_str("the stored feed key is not valid"),
            Self::Unavailable(u) => write!(f, "secret store unavailable: {u}"),
        }
    }
}

impl std::error::Error for KeyError {}

/// An address that may hold a key: the full address for the HTTP client
/// only, and the same address redacted for everything else. `Debug` and
/// `Display` print the redacted one.
#[derive(Clone)]
pub struct SecretUrl {
    full: Zeroizing<String>,
    shown: String,
}

impl SecretUrl {
    /// Wraps `full`, an address built with `key` (if any).
    #[must_use]
    pub fn new(full: String, key: Option<&ApiKey>) -> Self {
        let shown = key.map_or_else(|| full.clone(), |k| redact(&full, k));
        Self {
            full: Zeroizing::new(full),
            shown,
        }
    }

    /// The full address, for the request only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.full
    }

    /// The address with its key redacted.
    #[must_use]
    pub fn shown(&self) -> &str {
        &self.shown
    }
}

impl fmt::Debug for SecretUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SecretUrl").field(&self.shown).finish()
    }
}

impl fmt::Display for SecretUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.shown)
    }
}

/// The keyring item of the feed `id`'s key, for the app `app`.
fn feed_item(app: &str, id: &FeedId, name: &str) -> ItemKey {
    ItemKey::new(
        format!("{} feed key: {name}", domain::product::NAME),
        vec![
            ("application", app.to_owned()),
            ("kind", "feed-api-key".to_owned()),
            ("feed", id.as_str().to_owned()),
        ],
    )
}

/// The keys of every feed, in the secret store or, failing that, in
/// memory for this session.
pub struct FeedKeys {
    app: &'static str,
    backend: Option<Box<dyn Backend>>,
    status: StoreStatus,
    memory: HashMap<FeedId, ApiKey>,
    connect: fn() -> Result<Box<dyn Backend>, Unavailable>,
}

impl fmt::Debug for FeedKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeedKeys")
            .field("status", &self.status)
            .field("in_memory", &self.memory.len())
            .finish_non_exhaustive()
    }
}

impl FeedKeys {
    /// Connects to the secret store. Never fails: when the store is
    /// unavailable the status is [`StoreStatus::MemoryOnly`].
    #[must_use]
    pub fn open() -> Self {
        Self::with_backend(
            domain::product::APP_ID,
            tracker::secret::connect(),
            tracker::secret::connect,
        )
    }

    /// Keys in memory only, with no secret store: for sessions that must
    /// not reach the system's (tests, a store that failed to start).
    #[must_use]
    pub fn memory_only() -> Self {
        Self::with_backend(domain::product::APP_ID, Err(Unavailable::NoService), || {
            Err(Unavailable::NoService)
        })
    }

    fn with_backend(
        app: &'static str,
        backend: Result<Box<dyn Backend>, Unavailable>,
        connect: fn() -> Result<Box<dyn Backend>, Unavailable>,
    ) -> Self {
        let (backend, status) = match backend {
            Ok(b) => (Some(b), StoreStatus::Persistent),
            Err(why) => (None, StoreStatus::MemoryOnly(why)),
        };
        Self {
            app,
            backend,
            status,
            memory: HashMap::new(),
            connect,
        }
    }

    fn item(&self, id: &FeedId, name: &str) -> ItemKey {
        feed_item(self.app, id, name)
    }

    /// Where keys live right now, for the UI.
    #[must_use]
    pub fn status(&self) -> &StoreStatus {
        &self.status
    }

    fn fall_back(&mut self, id: &FeedId, why: Unavailable) {
        // The feed id and the store's message only: never the key.
        tracing::warn!("feed {id}: key kept in memory for this session: {why}");
        self.status = StoreStatus::MemoryOnly(why);
    }

    /// Keeps `key` for the feed `id`, named `name` in the keyring's label,
    /// replacing any earlier one: in the secret store if it works, else in
    /// memory. Call it again after a rename to update the label. Returns
    /// where it went.
    pub fn set(&mut self, id: &FeedId, name: &str, key: &ApiKey) -> &StoreStatus {
        if let Some(b) = &self.backend {
            match b.save(&self.item(id, name), key.expose()) {
                Ok(()) => {
                    self.memory.remove(id);
                    self.status = StoreStatus::Persistent;
                    return &self.status;
                }
                Err(why) => self.fall_back(id, why),
            }
        }
        self.memory.insert(id.clone(), key.clone());
        &self.status
    }

    /// The key of the feed `id`, `None` if it has none. A key kept in
    /// memory this session wins over a stored one, and is written to the
    /// store if it works again; `name` labels it there.
    ///
    /// # Errors
    ///
    /// [`KeyError::Corrupt`] when the stored item is not a key. A store
    /// that became unavailable is not an error: the status changes to
    /// [`StoreStatus::MemoryOnly`] and the key in memory, if any, is
    /// returned. Use [`FeedKeys::lookup`] where "no key" and "cannot
    /// tell" must differ.
    pub fn get(&mut self, id: &FeedId, name: &str) -> Result<Option<ApiKey>, KeyError> {
        match self.lookup(id, name) {
            Err(KeyError::Unavailable(_)) => Ok(None),
            found => found,
        }
    }

    /// As [`FeedKeys::get`], but a store that cannot be reached is an
    /// error: the key may be in it.
    ///
    /// # Errors
    ///
    /// [`KeyError::Corrupt`] when the stored item is not a key, and
    /// [`KeyError::Unavailable`] when a store exists but does not answer
    /// (the status changes as with `get`). With no secret service at all
    /// a key can only be in memory, so its absence is `Ok(None)`.
    pub fn lookup(&mut self, id: &FeedId, name: &str) -> Result<Option<ApiKey>, KeyError> {
        if let Some(k) = self.memory.get(id).cloned() {
            if self.backend.is_some() {
                self.set(id, name, &k);
            }
            return Ok(Some(k));
        }
        let Some(b) = &self.backend else {
            return match &self.status {
                StoreStatus::MemoryOnly(Unavailable::NoService) | StoreStatus::Persistent => {
                    Ok(None)
                }
                StoreStatus::MemoryOnly(why) => Err(KeyError::Unavailable(why.clone())),
            };
        };
        match b.load(&self.item(id, name)) {
            Ok(None) => Ok(None),
            Ok(Some(raw)) => {
                // A secret that is not UTF-8 is not ours.
                let text = std::str::from_utf8(&raw).map_err(|_| KeyError::Corrupt)?;
                parse_key(text).map(Some).map_err(|_| KeyError::Corrupt)
            }
            Err(why) => {
                self.fall_back(id, why.clone());
                Err(KeyError::Unavailable(why))
            }
        }
    }

    /// Forgets the key of the feed `id` everywhere, as when the feed is
    /// deleted or its key cleared. Succeeds if there was none.
    ///
    /// # Errors
    ///
    /// [`KeyError::Unavailable`] when a key may still be in the secret
    /// store but the store cannot be reached to remove it. The copy in
    /// memory is gone either way.
    pub fn delete(&mut self, id: &FeedId) -> Result<(), KeyError> {
        self.memory.remove(id);
        let item = self.item(id, "");
        if self.backend.is_none() {
            match (self.connect)() {
                Ok(b) => self.backend = Some(b),
                // Nothing can be stored where no store exists.
                Err(Unavailable::NoService) => return Ok(()),
                Err(why) => return Err(KeyError::Unavailable(why)),
            }
        }
        let Some(b) = &self.backend else {
            return Ok(());
        };
        // Under the former app id too, while the keyring may hold it.
        let r =
            tracker::secret::delete_with_former(b.as_ref(), &item).map_err(KeyError::Unavailable);
        if r.is_ok() && self.memory.is_empty() {
            self.status = StoreStatus::Persistent;
        }
        r
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    pub(crate) use tracker::secret::fake::Fake;

    pub(crate) const KEY: &str = "FICTIONAL-feed-key/0001+x";

    type Attributes = Vec<(String, String)>;

    fn no_service() -> Result<Box<dyn Backend>, Unavailable> {
        Err(Unavailable::NoService)
    }

    pub(crate) fn keys(fake: &Fake) -> FeedKeys {
        FeedKeys::with_backend("test.app", Ok(Box::new(fake.clone())), no_service)
    }

    pub(crate) fn id(n: u8) -> FeedId {
        FeedId::parse(&format!("f-{n:032x}")).unwrap()
    }

    pub(crate) fn key() -> ApiKey {
        parse_key(KEY).unwrap()
    }

    #[test]
    fn keys_are_saved_loaded_and_deleted_per_feed() {
        let fake = Fake::default();
        let mut k = keys(&fake);
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), None);
        assert_eq!(
            k.set(&id(1), "My indexer", &key()),
            &StoreStatus::Persistent
        );
        k.set(&id(2), "Other", &parse_key("FICTIONAL-two").unwrap());
        assert_eq!(fake.stored().len(), 2);
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        // Saving again replaces; a rename updates the label.
        k.set(&id(1), "Renamed", &key());
        assert_eq!(fake.stored().len(), 2);
        let renamed = format!("{} feed key: Renamed", domain::product::NAME);
        assert!(fake.labels().contains(&renamed));
        k.delete(&id(1)).unwrap();
        assert_eq!(k.get(&id(1), "Renamed").unwrap(), None);
        assert_eq!(
            k.get(&id(2), "Other").unwrap().unwrap().expose(),
            "FICTIONAL-two",
            "other feeds keep theirs"
        );
    }

    #[test]
    fn items_carry_the_app_the_kind_and_the_feed() {
        let fake = Fake::default();
        let mut k = keys(&fake);
        k.set(&id(7), "My indexer", &key());
        let expect: Attributes = vec![
            ("application".into(), "test.app".into()),
            ("kind".into(), "feed-api-key".into()),
            ("feed".into(), id(7).as_str().into()),
        ];
        assert_eq!(fake.attributes(), vec![expect]);
        let real = feed_item(domain::product::APP_ID, &id(7), "My indexer");
        assert_eq!(real.attrs()[0], ("application", domain::product::APP_ID));
        assert_eq!(
            real.label(),
            format!("{} feed key: My indexer", domain::product::NAME)
        );
    }

    #[test]
    fn no_service_keeps_keys_in_memory() {
        let mut k = FeedKeys::with_backend("test.app", no_service(), no_service);
        let memory = StoreStatus::MemoryOnly(Unavailable::NoService);
        assert_eq!(k.status(), &memory);
        assert_eq!(k.set(&id(1), "My indexer", &key()), &memory);
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        k.delete(&id(1)).unwrap();
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), None);
    }

    #[test]
    fn a_key_kept_in_memory_wins_and_is_written_later() {
        let fake = Fake::default();
        let mut k = keys(&fake);
        k.set(&id(1), "My indexer", &parse_key("FICTIONAL-old").unwrap());
        fake.go_down(Some(Unavailable::Locked));
        assert_eq!(
            k.set(&id(1), "My indexer", &key()),
            &StoreStatus::MemoryOnly(Unavailable::Locked)
        );
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        fake.go_down(None);
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        assert_eq!(k.status(), &StoreStatus::Persistent);
        assert_eq!(fake.stored()[0], KEY);
    }

    #[test]
    fn a_lookup_tells_no_key_from_cannot_tell() {
        let fake = Fake::default();
        let mut k = keys(&fake);
        assert_eq!(k.lookup(&id(1), "My indexer").unwrap(), None);
        fake.go_down(Some(Unavailable::Locked));
        assert_eq!(
            k.lookup(&id(1), "My indexer").unwrap_err(),
            KeyError::Unavailable(Unavailable::Locked)
        );
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), None, "get forgives");
        // A key kept in memory is known either way.
        k.set(&id(1), "My indexer", &key());
        assert_eq!(k.lookup(&id(1), "My indexer").unwrap(), Some(key()));

        // A store that was locked from the start may hold any key.
        let mut locked = FeedKeys::with_backend("test.app", Err(Unavailable::Locked), no_service);
        assert_eq!(
            locked.lookup(&id(1), "My indexer").unwrap_err(),
            KeyError::Unavailable(Unavailable::Locked)
        );
        // With no store at all, only memory can hold one.
        let mut none = FeedKeys::with_backend("test.app", no_service(), no_service);
        assert_eq!(none.lookup(&id(1), "My indexer").unwrap(), None);
    }

    #[test]
    fn a_delete_the_store_cannot_take_is_reported() {
        let fake = Fake::default();
        let mut k = keys(&fake);
        k.set(&id(1), "My indexer", &key());
        fake.go_down(Some(Unavailable::Locked));
        assert_eq!(
            k.delete(&id(1)).unwrap_err(),
            KeyError::Unavailable(Unavailable::Locked)
        );
        assert_eq!(fake.stored().len(), 1, "still there, and the caller knows");
    }

    #[test]
    fn a_foreign_item_is_corrupt() {
        let fake = Fake::default();
        let mut k = keys(&fake);
        fake.save(&k.item(&id(1), "x"), "two words").unwrap();
        assert_eq!(k.get(&id(1), "x").unwrap_err(), KeyError::Corrupt);
        // Not UTF-8: refused, not read with replacement characters.
        fake.save_bytes(&k.item(&id(1), "x"), b"FICTIONAL\xff");
        assert_eq!(k.get(&id(1), "x").unwrap_err(), KeyError::Corrupt);
    }

    #[test]
    fn keys_are_checked() {
        assert_eq!(parse_key("  FICTIONAL  ").unwrap().expose(), "FICTIONAL");
        for bad in [
            "",
            "   ",
            "two words",
            "a\u{7}b",
            "a\u{200b}b",
            &"x".repeat(MAX_KEY_LEN + 1),
        ] {
            assert_eq!(parse_key(bad).unwrap_err(), KeyError::Invalid);
        }
        // One limit with the fetcher: what it takes, this takes.
        assert_eq!(MAX_KEY_LEN, 256);
        assert!(parse_key(&"x".repeat(256)).is_ok());
        assert!(parse_key(&"x".repeat(257)).is_err());
    }

    #[test]
    fn redaction_covers_the_raw_and_encoded_key() {
        let k = key();
        let raw = format!("https://indexer.example/api?apikey={KEY}");
        assert_eq!(
            redact(&raw, &k),
            "https://indexer.example/api?apikey=<redacted>"
        );
        let upper = "https://indexer.example/api?apikey=FICTIONAL-feed-key%2F0001%2Bx&q=a";
        let lower = "https://indexer.example/api?apikey=FICTIONAL-feed-key%2f0001%2bx&q=a";
        for url in [upper, lower] {
            let shown = redact(url, &k);
            assert_eq!(
                shown, "https://indexer.example/api?apikey=<redacted>&q=a",
                "{url}"
            );
        }
        let secret = SecretUrl::new(upper.to_owned(), Some(&k));
        assert_eq!(secret.expose(), upper);
        for printed in [
            format!("{secret}"),
            format!("{secret:?}"),
            secret.shown().into(),
        ] {
            assert!(!printed.contains("FICTIONAL"), "{printed}");
            assert!(printed.contains(REDACTED), "{printed}");
        }
        let plain = SecretUrl::new("https://feeds.example/rss".into(), None);
        assert_eq!(plain.to_string(), "https://feeds.example/rss");
    }

    #[test]
    fn a_key_never_reaches_debug_output_or_the_log() {
        use std::io::Write;

        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let fake = Fake::default();
        let mut k = keys(&fake);
        tracing::subscriber::with_default(subscriber, || {
            k.set(&id(1), "My indexer", &key());
            fake.go_down(Some(Unavailable::Failed("bus said no".into())));
            k.set(&id(1), "My indexer", &key());
            let got = k.get(&id(1), "My indexer").unwrap();
            tracing::info!("loaded {got:?}");
            let _ = k.delete(&id(1));
        });
        let log = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            log.contains("kept in memory"),
            "the fallback is logged: {log}"
        );
        assert!(!log.contains("FICTIONAL"), "{log}");
        for printed in [format!("{:?}", key()), format!("{k:?}")] {
            assert!(!printed.contains("FICTIONAL"), "{printed}");
        }
    }
}
