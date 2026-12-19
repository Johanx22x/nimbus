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
//! The key type and its length limit are the feed fetcher's
//! (`sources::template::ApiKey`), so a key accepted here is one a template
//! can be filled with. The keyring itself is the tracker's item store
//! (`tracker::secret`), with this module's own attributes.
//!
//! Every [`FeedKeys`] call blocks on D-Bus and may show the unlock
//! prompt: run it off the UI thread.

use std::collections::HashMap;
use std::fmt;

pub use sources::template::ApiKey;
use tracker::secret::{Backend, ItemKey, StoreStatus, Unavailable};
use zeroize::Zeroizing;

use super::config::FeedId;

/// Longest key accepted, in bytes: the feed fetcher's limit.
pub const MAX_KEY_LEN: usize = sources::template::MAX_API_KEY_BYTES;

/// What a key, or the address it is in, prints as.
pub const REDACTED: &str = "<redacted>";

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

/// `text` with every copy of `key` replaced by [`REDACTED`], in any of
/// the forms it takes in a URL: as it is, percent-encoded with upper- or
/// lowercase hex digits, form-encoded (a space as `+`), or any mix of
/// these within one copy, as a client that encodes only some characters
/// produces.
#[must_use]
pub fn redact(text: &str, key: &ApiKey) -> String {
    let key = key.expose().as_bytes();
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if let Some(end) = match_key(bytes, at, key) {
            out.extend_from_slice(REDACTED.as_bytes());
            at = end;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    // A match starts at a key's first byte or at '%', and covers whole
    // characters, so the bytes left are still UTF-8.
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Where a copy of `key` that starts at `at` in `text` ends, if one does.
/// Each byte of the key may appear as itself or as `%XX` (either case);
/// a space also as `+`.
fn match_key(text: &[u8], at: usize, key: &[u8]) -> Option<usize> {
    if key.is_empty() {
        return None;
    }
    let mut i = at;
    for &k in key {
        match text.get(i)? {
            &b if b == k => i += 1,
            b'+' if k == b' ' => i += 1,
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                let value = std::str::from_utf8(hex)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())?;
                if value != k {
                    return None;
                }
                i += 3;
            }
            _ => return None,
        }
    }
    Some(i)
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
                    // A secret that is not UTF-8 is not ours.
                    let text = std::str::from_utf8(&raw).map_err(|_| KeyError::Corrupt)?;
                    return parse_key(text).map(Some).map_err(|_| KeyError::Corrupt);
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
        assert!(fake.labels().iter().any(|l| l == "Teno feed key: Renamed"));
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
        assert_eq!(real.label(), "Teno feed key: My indexer");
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
    fn redaction_covers_mixed_and_form_encodings() {
        let k = key();
        for url in [
            // Only some characters encoded, in either case.
            "https://indexer.example/api?apikey=FICTIONAL-feed-key/0001%2Bx&q=a",
            "https://indexer.example/api?apikey=FICTIONAL-feed-key%2F0001+x&q=a",
            "https://indexer.example/api?apikey=FICTIONAL-feed-key%2f0001%2Bx&q=a",
            // Unreserved characters needlessly encoded.
            "https://indexer.example/api?apikey=%46ICTIONAL-feed-key%2f0001%2bx&q=a",
            "https://indexer.example/api?apikey=%46%49CTIONAL%2Dfeed-key/0001+x&q=a",
        ] {
            assert_eq!(
                redact(url, &k),
                "https://indexer.example/api?apikey=<redacted>&q=a",
                "{url}"
            );
        }
        // Twice in one address, and next to text that only looks like it.
        let twice = format!("a={KEY}&b=FICTIONAL-feed-key%2F0001%2Bx&c=FICTIONAL-feed");
        assert_eq!(
            redact(&twice, &k),
            "a=<redacted>&b=<redacted>&c=FICTIONAL-feed"
        );
        // A '+' in the key stands for itself, not a space; a space in a
        // key (none are accepted, but the matcher allows it) as '+'.
        let spaced = ApiKey::new("FICTIONAL").unwrap();
        assert_eq!(redact("x=FICTIONAL%20", &spaced), "x=<redacted>%20");
        // Text that is not a URL, with other characters around it.
        assert_eq!(redact("é FICTIONAL é", &spaced), "é <redacted> é");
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
