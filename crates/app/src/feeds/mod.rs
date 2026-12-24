// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Feeds the user adds (ADR 0018): the `feeds.toml` file ([`config`]),
//! the checks on URL templates ([`template`]), the API keys in the
//! keyring ([`keys`]), and the three wired to the fetcher ([`service`]).
//!
//! The app ships no feed, suggests none and names none (ADR 0004): every
//! feed here is one the user typed in.

pub mod config;
pub mod find;
pub mod keys;
pub mod service;
pub mod template;

pub use config::{
    Feed, FeedDraft, FeedError, FeedId, FeedKind, FeedMedia, FeedsStore, FileState, SaveError,
};
pub use keys::{ApiKey, FeedKeys, KeyError, REDACTED, SecretUrl, parse_key, redact};
pub use service::{FeedsService, KeyEdit};
pub use template::{Placeholder, TemplateError, Transport, UrlTemplate};

/// Why [`delete_feed`] did not finish.
#[derive(Debug)]
pub enum DeleteError {
    /// The feed was not removed; see the error.
    Feed(FeedError),
    /// The key may still be in the keyring, so the feed was kept: the
    /// user can try again once the keyring answers.
    Key(KeyError),
    /// The feed and its key are gone in memory, but the file could not be
    /// written.
    Save(SaveError),
}

impl std::fmt::Display for DeleteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Feed(e) => e.fmt(f),
            Self::Key(e) => write!(f, "the feed's key could not be removed: {e}"),
            Self::Save(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for DeleteError {}

/// Deletes the feed `id` and its key, then saves the file. The key goes
/// first: a feed is never removed while its key may stay behind in the
/// keyring under an id nothing refers to any more. Blocks on D-Bus: run
/// it off the UI thread.
///
/// # Errors
///
/// See [`DeleteError`].
pub fn delete_feed(
    store: &mut FeedsStore,
    keys: &mut FeedKeys,
    id: &FeedId,
) -> Result<Feed, DeleteError> {
    if !store.state().writable() {
        return Err(DeleteError::Feed(FeedError::ReadOnly));
    }
    if store.feed(id).is_none() {
        return Err(DeleteError::Feed(FeedError::NotFound));
    }
    keys.delete(id).map_err(DeleteError::Key)?;
    let feed = store.remove(id).map_err(DeleteError::Feed)?;
    store.save().map_err(DeleteError::Save)?;
    Ok(feed)
}

#[cfg(test)]
mod tests {
    use tracker::secret::Unavailable;

    use super::keys::tests::{Fake, key, keys};
    use super::*;

    fn draft() -> FeedDraft {
        FeedDraft {
            name: "My indexer".into(),
            kind: FeedKind::Torznab,
            url: "https://indexer.example/api?q={query}&apikey={apikey}".into(),
            categories: Vec::new(),
            enabled: true,
            media: vec![FeedMedia::Manga],
        }
    }

    #[test]
    fn deleting_a_feed_deletes_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let fake = Fake::default();
        let mut k = keys(&fake);
        let mut store = FeedsStore::load(path.clone());
        let id = store.add(draft()).unwrap();
        store.save().unwrap();
        k.set(&id, "My indexer", &key());
        assert_eq!(fake.stored().len(), 1);

        // A keyring that does not answer keeps both, so nothing is orphaned.
        fake.go_down(Some(Unavailable::Locked));
        assert!(matches!(
            delete_feed(&mut store, &mut k, &id),
            Err(DeleteError::Key(_))
        ));
        assert!(store.feed(&id).is_some());
        assert_eq!(fake.stored().len(), 1);

        fake.go_down(None);
        delete_feed(&mut store, &mut k, &id).unwrap();
        assert_eq!(fake.stored(), Vec::<String>::new());
        assert_eq!(FeedsStore::load(path).feeds(), []);
        assert!(matches!(
            delete_feed(&mut store, &mut k, &id),
            Err(DeleteError::Feed(FeedError::NotFound))
        ));
    }

    #[test]
    fn the_file_never_holds_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let fake = Fake::default();
        let mut k = keys(&fake);
        let mut store = FeedsStore::load(path.clone());
        let id = store.add(draft()).unwrap();
        k.set(&id, "My indexer", &key());
        store.save().unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains("FICTIONAL"), "{text}");
        assert!(text.contains("{apikey}"), "{text}");
    }
}
