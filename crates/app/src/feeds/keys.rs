// SPDX-FileCopyrightText: 2026 The Teno contributors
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
//! Every [`FeedKeys`] call blocks on D-Bus and may show the unlock
//! prompt: run it off the UI thread.

use std::collections::HashMap;
use std::fmt;

use tracker::secret::{StoreStatus, Unavailable};
use zeroize::Zeroizing;

use super::config::FeedId;

/// Longest key accepted, in bytes.
pub const MAX_KEY_LEN: usize = 512;

/// What a key, or the address it is in, prints as.
pub const REDACTED: &str = "<redacted>";

/// A feed's API key. Wiped from memory when dropped; prints as
/// [`REDACTED`] and has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(Zeroizing<String>);

impl ApiKey {
    /// Checks a key as the user typed it, without its surrounding spaces.
    ///
    /// # Errors
    ///
    /// [`KeyError::Invalid`] if it is empty, longer than [`MAX_KEY_LEN`]
    /// bytes, or has whitespace or control characters inside.
    pub fn parse(raw: &str) -> Result<Self, KeyError> {
        let key = raw.trim();
        let valid = !key.is_empty()
            && key.len() <= MAX_KEY_LEN
            && !key
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || tracker::text::is_invisible(c));
        if valid {
            Ok(Self(Zeroizing::new(key.to_owned())))
        } else {
            Err(KeyError::Invalid)
        }
    }

    /// The key itself, to fill a template in. Never log or show it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApiKey({REDACTED})")
    }
}

/// Why a key cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// Not a key this app accepts; see [`ApiKey::parse`].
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

/// `text` with every copy of `key` replaced by [`REDACTED`]: the key as
/// it is, and percent-encoded, with upper- or lowercase hex digits, as it
/// appears in a URL built from a template.
#[must_use]
pub fn redact(text: &str, key: &ApiKey) -> String {
    let raw = key.expose();
    let upper = percent_encode(raw, true);
    let lower = percent_encode(raw, false);
    let mut out = text.replace(raw, REDACTED);
    for form in [&*upper, &*lower] {
        if form != raw {
            out = out.replace(form, REDACTED);
        }
    }
    out
}

/// Percent-encodes everything but RFC 3986's unreserved characters.
fn percent_encode(s: &str, upper: bool) -> Zeroizing<String> {
    let digits: &[u8; 16] = if upper {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut out = Zeroizing::new(String::with_capacity(s.len() * 3));
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(digits[usize::from(b >> 4)]));
            out.push(char::from(digits[usize::from(b & 0xf)]));
        }
    }
    out
}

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

/// One feed key's identity in the secret store.
#[derive(Debug, Clone)]
pub(crate) struct ItemKey {
    label: String,
    attributes: Vec<(&'static str, String)>,
}

impl ItemKey {
    fn feed(id: &FeedId, name: &str) -> Self {
        Self {
            label: format!("{} feed key: {name}", domain::product::NAME),
            attributes: Self::attributes(domain::product::APP_ID, id),
        }
    }

    fn attributes(app: &str, id: &FeedId) -> Vec<(&'static str, String)> {
        vec![
            ("application", app.to_owned()),
            ("kind", "feed-api-key".to_owned()),
            ("feed", id.as_str().to_owned()),
        ]
    }

    fn attrs(&self) -> Vec<(&str, &str)> {
        self.attributes
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect()
    }
}

/// The secret store behind [`FeedKeys`]; faked in tests.
pub(crate) trait Backend: Send {
    fn save(&self, key: &ItemKey, secret: &str) -> Result<(), Unavailable>;
    fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<String>>, Unavailable>;
    fn delete(&self, key: &ItemKey) -> Result<(), Unavailable>;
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
        Self::with_backend(domain::product::APP_ID, Oo7::connect(), Oo7::connect)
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
        let mut item = ItemKey::feed(id, name);
        item.attributes = ItemKey::attributes(self.app, id);
        item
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
    /// returned.
    pub fn get(&mut self, id: &FeedId, name: &str) -> Result<Option<ApiKey>, KeyError> {
        if let Some(k) = self.memory.get(id).cloned() {
            if self.backend.is_some() {
                self.set(id, name, &k);
            }
            return Ok(Some(k));
        }
        if let Some(b) = &self.backend {
            match b.load(&self.item(id, name)) {
                Ok(None) => return Ok(None),
                Ok(Some(raw)) => {
                    return ApiKey::parse(&raw).map(Some).map_err(|_| KeyError::Corrupt);
                }
                Err(why) => self.fall_back(id, why),
            }
        }
        Ok(None)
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
        let r = b.delete(&item).map_err(KeyError::Unavailable);
        if r.is_ok() && self.memory.is_empty() {
            self.status = StoreStatus::Persistent;
        }
        r
    }
}

/// The Secret Service (or the portal) through oo7, as the tracker token's
/// store does (`tracker::secret`).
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
            self.keyring.unlock().await.map_err(classify)?;
            self.keyring
                .create_item(&key.label, &key.attrs(), secret.as_bytes(), true)
                .await
                .map_err(classify)
        })
    }

    fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<String>>, Unavailable> {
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
            // A secret that is not UTF-8 is not ours: an empty text, which
            // `ApiKey::parse` refuses, so the caller sees it as corrupt.
            let text = std::str::from_utf8(secret.as_bytes()).unwrap_or_default();
            Ok(Some(Zeroizing::new(text.to_owned())))
        })
    }

    fn delete(&self, key: &ItemKey) -> Result<(), Unavailable> {
        futures_lite::future::block_on(async {
            self.keyring.unlock().await.map_err(classify)?;
            self.keyring.delete(&key.attrs()).await.map_err(classify)
        })
    }
}

/// Maps oo7's errors to what the UI can act on, as `tracker::secret`
/// does. D-Bus errors carry no secret bytes.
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
                Unavailable::Failed(tracker::text::label(&text, 200))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    pub(crate) const KEY: &str = "FICTIONAL-feed-key/0001+x";

    type Attributes = Vec<(String, String)>;

    /// An in-memory secret store whose availability tests switch.
    #[derive(Clone, Default)]
    pub(crate) struct Fake {
        items: Arc<Mutex<Vec<(Attributes, String, String)>>>,
        down: Arc<Mutex<Option<Unavailable>>>,
    }

    impl Fake {
        fn check(&self) -> Result<(), Unavailable> {
            self.down.lock().unwrap().clone().map_or(Ok(()), Err)
        }
        fn attrs(key: &ItemKey) -> Attributes {
            key.attrs()
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        }
        pub(crate) fn go_down(&self, why: Option<Unavailable>) {
            *self.down.lock().unwrap() = why;
        }
        /// (label, secret) of every item.
        pub(crate) fn stored(&self) -> Vec<(String, String)> {
            self.items
                .lock()
                .unwrap()
                .iter()
                .map(|i| (i.1.clone(), i.2.clone()))
                .collect()
        }
        fn attributes(&self) -> Vec<Attributes> {
            self.items
                .lock()
                .unwrap()
                .iter()
                .map(|i| i.0.clone())
                .collect()
        }
    }

    impl Backend for Fake {
        fn save(&self, key: &ItemKey, secret: &str) -> Result<(), Unavailable> {
            self.check()?;
            let a = Self::attrs(key);
            let mut items = self.items.lock().unwrap();
            items.retain(|i| i.0 != a);
            items.push((a, key.label.clone(), secret.to_owned()));
            Ok(())
        }
        fn load(&self, key: &ItemKey) -> Result<Option<Zeroizing<String>>, Unavailable> {
            self.check()?;
            let a = Self::attrs(key);
            Ok(self
                .items
                .lock()
                .unwrap()
                .iter()
                .find(|i| i.0 == a)
                .map(|i| Zeroizing::new(i.2.clone())))
        }
        fn delete(&self, key: &ItemKey) -> Result<(), Unavailable> {
            self.check()?;
            let a = Self::attrs(key);
            self.items.lock().unwrap().retain(|i| i.0 != a);
            Ok(())
        }
    }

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
        ApiKey::parse(KEY).unwrap()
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
        k.set(&id(2), "Other", &ApiKey::parse("FICTIONAL-two").unwrap());
        assert_eq!(fake.stored().len(), 2);
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        // Saving again replaces; a rename updates the label.
        k.set(&id(1), "Renamed", &key());
        assert_eq!(fake.stored().len(), 2);
        assert!(
            fake.stored()
                .iter()
                .any(|(l, _)| l == "Teno feed key: Renamed")
        );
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
        let real = ItemKey::feed(&id(7), "My indexer");
        assert_eq!(real.attrs()[0], ("application", domain::product::APP_ID));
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
        k.set(
            &id(1),
            "My indexer",
            &ApiKey::parse("FICTIONAL-old").unwrap(),
        );
        fake.go_down(Some(Unavailable::Locked));
        assert_eq!(
            k.set(&id(1), "My indexer", &key()),
            &StoreStatus::MemoryOnly(Unavailable::Locked)
        );
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        fake.go_down(None);
        assert_eq!(k.get(&id(1), "My indexer").unwrap(), Some(key()));
        assert_eq!(k.status(), &StoreStatus::Persistent);
        assert_eq!(fake.stored()[0].1, KEY);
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
    }

    #[test]
    fn keys_are_checked() {
        assert_eq!(
            ApiKey::parse("  FICTIONAL  ").unwrap().expose(),
            "FICTIONAL"
        );
        for bad in [
            "",
            "   ",
            "two words",
            "a\u{7}b",
            "a\u{200b}b",
            &"x".repeat(MAX_KEY_LEN + 1),
        ] {
            assert_eq!(ApiKey::parse(bad).unwrap_err(), KeyError::Invalid);
        }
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
