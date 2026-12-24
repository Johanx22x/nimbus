// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The feeds as the app uses them: the file ([`FeedsStore`]), the keys
//! ([`FeedKeys`]) and the fetcher (`sources`), behind one handle that
//! screens share.
//!
//! Every call blocks (the file, D-Bus, the network): run it off the UI
//! thread. The file and the keyring are opened on first use, so making a
//! [`FeedsService`] costs nothing at start.
//!
//! A save that finds the file changed on disk ([`SaveError::ChangedOnDisk`])
//! loads it again and redoes the edit once, as ADR 0018 asks; a save that
//! fails otherwise leaves the feeds in memory as they were.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sources::{
    FeedConfig, Network, Query, SearchError,
    feed::FeedKind as Format,
    search::{FetchLimits, HttpFeed, Limiter, TestReport},
};
use tracker::secret::StoreStatus;

use super::{
    ApiKey, DeleteError, Feed, FeedDraft, FeedError, FeedId, FeedKeys, FeedKind, FeedMedia,
    FeedsStore, FileState, KeyError, SaveError, delete_feed,
};

/// Opens a feed for the fetcher from its configuration: [`HttpOpener`]
/// for real, an in-memory feed in tests.
pub trait FeedOpener: Send + Sync {
    /// The feed `config` describes.
    ///
    /// # Errors
    ///
    /// A [`SearchError`] when the feed cannot be built (a key is
    /// missing, its address is not one its network allows).
    fn open(&self, config: FeedConfig) -> Result<Arc<dyn sources::Feed>, SearchError>;
}

impl<F> FeedOpener for F
where
    F: Fn(FeedConfig) -> Result<Arc<dyn sources::Feed>, SearchError> + Send + Sync,
{
    fn open(&self, config: FeedConfig) -> Result<Arc<dyn sources::Feed>, SearchError> {
        self(config)
    }
}

/// Feeds over HTTP, all sharing one [`Limiter`].
#[derive(Debug, Default)]
pub struct HttpOpener {
    limiter: Limiter,
    limits: FetchLimits,
}

impl FeedOpener for HttpOpener {
    fn open(&self, config: FeedConfig) -> Result<Arc<dyn sources::Feed>, SearchError> {
        let feed = HttpFeed::new(config, self.limiter.clone(), self.limits)?;
        Ok(Arc::new(feed))
    }
}

/// The fetcher's configuration of `feed`, with its key.
///
/// # Errors
///
/// [`SearchError::Template`] when the fetcher refuses the template, and
/// the errors of [`Network::of`].
pub fn feed_config(feed: &Feed, key: Option<ApiKey>) -> Result<FeedConfig, SearchError> {
    let template = sources::template::UrlTemplate::parse(feed.url().as_str())
        .map_err(SearchError::Template)?;
    let network = Network::of(&template)?;
    Ok(FeedConfig {
        id: feed.id().as_str().to_owned(),
        name: feed.name().to_owned(),
        template,
        api_key: key,
        categories: feed.categories().to_vec(),
        network,
        kind: format_of(feed.kind()),
        enabled: feed.enabled(),
    })
}

/// The fetcher's name for a kind.
#[must_use]
pub fn format_of(kind: FeedKind) -> Format {
    match kind {
        FeedKind::Rss => Format::Rss,
        FeedKind::Atom => Format::Atom,
        FeedKind::Torznab => Format::Torznab,
    }
}

/// What to do with a feed's key on save or test.
#[derive(Clone, Debug)]
pub enum KeyEdit {
    /// Leave the stored key, if any, as it is.
    Keep,
    /// Use this key (and store it, on save).
    Set(ApiKey),
    /// No key (and delete the stored one, on save).
    Remove,
}

/// The feeds and the file's state, for a screen to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Every feed, in the file's order.
    pub feeds: Vec<Feed>,
    /// What was found on disk.
    pub state: FileState,
}

/// A save that went through.
#[derive(Debug)]
pub struct Saved {
    /// The feed's id (new when it was added).
    pub id: FeedId,
    /// Where a key given with the save went: memory only when the
    /// keyring did not answer.
    pub key: Option<StoreStatus>,
    /// The stored key could not be removed; the feed itself was saved.
    pub key_error: Option<KeyError>,
}

/// Why a save did not go through.
#[derive(Debug)]
pub enum EditError {
    /// The draft fails the checks, or the file may not be written.
    Feed(FeedError),
    /// The address needs a key and there is none.
    NeedsKey,
    /// The fetcher refuses the address, though the file's checks pass.
    Address(SearchError),
    /// Writing the file failed; nothing changed.
    Save(SaveError),
}

/// Why a test did not run.
#[derive(Debug)]
pub enum TestError {
    /// The draft fails the checks.
    Feed(FeedError),
    /// The stored key could not be read.
    Key(KeyError),
    /// The feed answered with an error, or could not be reached.
    Search(SearchError),
}

/// A feed opened for searching, or why it could not be.
pub type Opened = Result<Arc<dyn sources::Feed>, OpenError>;

/// The handle: clones share the same feeds.
#[derive(Clone)]
pub struct FeedsService(Arc<Inner>);

struct Inner {
    store: Mutex<Option<FeedsStore>>,
    load: Box<dyn Fn() -> FeedsStore + Send + Sync>,
    keys: Mutex<Option<FeedKeys>>,
    open_keys: Box<dyn Fn() -> FeedKeys + Send + Sync>,
    opener: Box<dyn FeedOpener>,
}

/// The app's feeds, shared by the screens that use them.
impl gpui::Global for FeedsService {}

impl std::fmt::Debug for FeedsService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedsService").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An id for checking a draft that has none yet.
fn draft_id() -> FeedId {
    FeedId::parse("draft").unwrap_or_else(|_| unreachable!("a valid id"))
}

impl FeedsService {
    /// The user's feeds file, the system keyring and feeds over HTTP.
    #[must_use]
    pub fn open() -> Self {
        Self::new(
            || FeedsStore::default_path().map_or_else(FeedsStore::memory, FeedsStore::load),
            FeedKeys::open,
            HttpOpener::default(),
        )
    }

    /// No file, keys in memory, feeds over HTTP: for a session with no
    /// configuration, and screens built in tests.
    #[must_use]
    pub fn detached() -> Self {
        Self::new(
            FeedsStore::memory,
            FeedKeys::memory_only,
            HttpOpener::default(),
        )
    }

    /// A service over these parts, each used on first need.
    pub fn new(
        load: impl Fn() -> FeedsStore + Send + Sync + 'static,
        open_keys: impl Fn() -> FeedKeys + Send + Sync + 'static,
        opener: impl FeedOpener + 'static,
    ) -> Self {
        Self(Arc::new(Inner {
            store: Mutex::new(None),
            load: Box::new(load),
            keys: Mutex::new(None),
            open_keys: Box::new(open_keys),
            opener: Box::new(opener),
        }))
    }

    fn store(&self) -> MutexGuard<'_, Option<FeedsStore>> {
        let mut guard = lock(&self.0.store);
        if guard.is_none() {
            *guard = Some((self.0.load)());
        }
        guard
    }

    fn with_store<T>(&self, f: impl FnOnce(&mut FeedsStore) -> T) -> T {
        let mut guard = self.store();
        let store = guard.as_mut().unwrap_or_else(|| unreachable!("loaded"));
        f(store)
    }

    fn with_keys<T>(&self, f: impl FnOnce(&mut FeedKeys) -> T) -> T {
        let mut guard = lock(&self.0.keys);
        let keys = guard.get_or_insert_with(|| (self.0.open_keys)());
        f(keys)
    }

    /// The feeds as they are now.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.with_store(|s| Snapshot {
            feeds: s.feeds().to_vec(),
            state: s.state().clone(),
        })
    }

    /// Where keys go right now.
    #[must_use]
    pub fn key_status(&self) -> StoreStatus {
        self.with_keys(|k| k.status().clone())
    }

    /// Whether the feed `id` has a key stored.
    ///
    /// # Errors
    ///
    /// [`KeyError::Corrupt`] when the stored item is not a key, and
    /// [`KeyError::Unavailable`] when the keyring cannot say.
    pub fn has_key(&self, id: &FeedId) -> Result<bool, KeyError> {
        let name = self.with_store(|s| s.feed(id).map(|f| f.name().to_owned()));
        let Some(name) = name else {
            return Ok(false);
        };
        self.with_keys(|k| k.lookup(id, &name)).map(|k| k.is_some())
    }

    /// Adds a feed (`id` `None`) or replaces the feed `id` with `draft`,
    /// saves the file, then applies `key`.
    ///
    /// # Errors
    ///
    /// See [`EditError`]; on an error nothing was written.
    pub fn save(
        &self,
        id: Option<&FeedId>,
        draft: &FeedDraft,
        key: KeyEdit,
    ) -> Result<Saved, EditError> {
        let checked = Feed::new(id.cloned().unwrap_or_else(draft_id), draft.clone())
            .map_err(EditError::Feed)?;
        feed_config(&checked, None).map_err(EditError::Address)?;
        if checked.needs_key() && matches!(key, KeyEdit::Keep | KeyEdit::Remove) {
            let stored = match (&key, id) {
                (KeyEdit::Keep, Some(id)) => match self.has_key(id) {
                    Ok(has) => has,
                    // The keyring cannot say: a feed that was saved with
                    // a key keeps it.
                    Err(KeyError::Unavailable(_)) => {
                        self.with_store(|s| s.feed(id).is_some_and(Feed::needs_key))
                    }
                    Err(_) => false,
                },
                _ => false,
            };
            if !stored {
                return Err(EditError::NeedsKey);
            }
        }
        let renamed =
            id.and_then(|id| self.with_store(|s| s.feed(id).map(|f| f.name() != checked.name())));
        let id = self.apply(|store| match id {
            None => store.add(draft.clone()),
            Some(id) => store.update(id, draft.clone()).map(|()| id.clone()),
        })?;
        let name = checked.name().to_owned();
        let mut saved = Saved {
            id: id.clone(),
            key: None,
            key_error: None,
        };
        self.with_keys(|keys| match key {
            KeyEdit::Set(k) => saved.key = Some(keys.set(&id, &name, &k).clone()),
            KeyEdit::Remove => saved.key_error = keys.delete(&id).err(),
            // A rename updates the keyring item's label.
            KeyEdit::Keep if renamed == Some(true) => {
                if let Ok(Some(k)) = keys.get(&id, &name) {
                    keys.set(&id, &name, &k);
                }
            }
            KeyEdit::Keep => {}
        });
        Ok(saved)
    }

    /// Turns the feed `id` on or off for searches, and saves.
    ///
    /// # Errors
    ///
    /// As [`FeedsService::save`].
    pub fn set_enabled(&self, id: &FeedId, enabled: bool) -> Result<(), EditError> {
        self.apply(|store| {
            let mut draft = store.feed(id).ok_or(FeedError::NotFound)?.draft();
            draft.enabled = enabled;
            store.update(id, draft).map(|()| id.clone())
        })
        .map(drop)
    }

    /// Runs `edit` on the store and saves; on a file changed on disk,
    /// loads it again and runs `edit` once more. On any failure the
    /// feeds in memory are put back as they were (as read again, after a
    /// change on disk).
    fn apply(
        &self,
        edit: impl Fn(&mut FeedsStore) -> Result<FeedId, FeedError>,
    ) -> Result<FeedId, EditError> {
        let mut guard = self.store();
        let store = guard.as_mut().unwrap_or_else(|| unreachable!("loaded"));
        match attempt(store, &edit) {
            Err(EditError::Save(SaveError::ChangedOnDisk)) => {}
            done => return done,
        }
        tracing::info!("the feeds file changed on disk; reading it again");
        *store = FeedsStore::load(store.path().to_owned());
        attempt(store, &edit)
    }

    /// Deletes the feed `id` and its key. On a failure the feeds in
    /// memory stay as the file has them.
    ///
    /// # Errors
    ///
    /// See [`DeleteError`].
    pub fn delete(&self, id: &FeedId) -> Result<(), DeleteError> {
        let mut guard = self.store();
        let store = guard.as_mut().unwrap_or_else(|| unreachable!("loaded"));
        let before = store.clone();
        let first = self.with_keys(|keys| delete_feed(store, keys, id));
        match first {
            Ok(_) => Ok(()),
            Err(DeleteError::Save(SaveError::ChangedOnDisk)) => {
                // The key is gone already: remove the feed from the file
                // as it is now.
                *store = FeedsStore::load(store.path().to_owned());
                if store.feed(id).is_none() {
                    return Ok(());
                }
                let before = store.clone();
                store.remove(id).map_err(DeleteError::Feed)?;
                store.save().map_err(|e| {
                    *store = before;
                    DeleteError::Save(e)
                })
            }
            Err(e) => {
                *store = before;
                Err(e)
            }
        }
    }

    /// Runs one test query on `draft` as it would be saved: the key is
    /// the one given, or the stored one of `id`.
    ///
    /// # Errors
    ///
    /// See [`TestError`].
    pub fn test(
        &self,
        id: Option<&FeedId>,
        draft: FeedDraft,
        key: KeyEdit,
        query: &str,
    ) -> Result<TestReport, TestError> {
        let feed =
            Feed::new(id.cloned().unwrap_or_else(draft_id), draft).map_err(TestError::Feed)?;
        let key = match (key, id) {
            (KeyEdit::Set(k), _) => Some(k),
            (KeyEdit::Remove, _) | (KeyEdit::Keep, None) => None,
            // No keyring prompt for a feed that takes no key.
            (KeyEdit::Keep, Some(_)) if !feed.needs_key() => None,
            (KeyEdit::Keep, Some(id)) => {
                let name = self.with_store(|s| s.feed(id).map(|f| f.name().to_owned()));
                match name {
                    // A keyring that does not answer is said as such, not
                    // as a missing key.
                    Some(name) => self
                        .with_keys(|k| k.lookup(id, &name))
                        .map_err(TestError::Key)?,
                    None => None,
                }
            }
        };
        let config = feed_config(&feed, key).map_err(TestError::Search)?;
        let opened = self.open_feed(config).map_err(TestError::Search)?;
        let query = Query::text(query.trim());
        // A feed's code failing unexpectedly fails this test only.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| opened.test(&query)))
            .unwrap_or(Err(SearchError::Failed))
            .map_err(TestError::Search)
    }

    /// The enabled feeds searched for `media`, opened for searching, with
    /// their keys, in the file's order; a feed that cannot be opened
    /// comes with its error. A key is read with [`FeedKeys::lookup`], so a
    /// keyring that does not answer is said as such, not as a missing
    /// key. With the feeds, how many of the file's are searched for
    /// `media`, enabled or not.
    #[must_use]
    pub fn searchable(&self, media: FeedMedia) -> Searchable {
        let (feeds, total): (Vec<Feed>, usize) = self.with_store(|s| {
            (
                s.feeds()
                    .iter()
                    .filter(|f| f.serves(media))
                    .cloned()
                    .collect(),
                s.feeds()
                    .iter()
                    .filter(|f| f.media().contains(&media))
                    .count(),
            )
        });
        let feeds = feeds
            .into_iter()
            .map(|feed| {
                let key = if feed.needs_key() {
                    self.with_keys(|k| k.lookup(feed.id(), feed.name()))
                        .map_err(OpenError::Key)
                } else {
                    Ok(None)
                };
                let opened = key.and_then(|key| {
                    let config = feed_config(&feed, key).map_err(OpenError::Search)?;
                    self.open_feed(config).map_err(OpenError::Search)
                });
                SearchFeed {
                    id: feed.id().clone(),
                    name: feed.name().to_owned(),
                    opened,
                }
            })
            .collect();
        Searchable { feeds, total }
    }

    /// The enabled feed `id`, opened as [`FeedsService::searchable`] opens
    /// each: to fetch a picked release's .torrent through the feed that
    /// returned it, and no other. `None` when the file no longer has it
    /// enabled. Blocks on the keyring.
    #[must_use]
    pub fn open_one(&self, id: &FeedId) -> Option<Opened> {
        let feed = self.with_store(|s| {
            s.feeds()
                .iter()
                .find(|f| f.id() == id && f.enabled())
                .cloned()
        })?;
        let key = if feed.needs_key() {
            self.with_keys(|k| k.lookup(feed.id(), feed.name()))
                .map_err(OpenError::Key)
        } else {
            Ok(None)
        };
        Some(key.and_then(|key| {
            let config = feed_config(&feed, key).map_err(OpenError::Search)?;
            self.open_feed(config).map_err(OpenError::Search)
        }))
    }

    /// Opens a feed through the opener; an opener that panics fails this
    /// feed only.
    fn open_feed(&self, config: FeedConfig) -> Result<Arc<dyn sources::Feed>, SearchError> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.0.opener.open(config)))
            .unwrap_or(Err(SearchError::Failed))
    }

    /// Where keys go right now, if the keyring was opened already: never
    /// opens it, so a screen can ask without a prompt or a D-Bus call.
    #[must_use]
    pub fn key_status_if_open(&self) -> Option<StoreStatus> {
        lock(&self.0.keys).as_ref().map(|k| k.status().clone())
    }
}

/// Why an enabled feed could not be opened for a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// Its key could not be read: the keyring is locked or failed, or
    /// the stored item is not a key.
    Key(KeyError),
    /// The fetcher refused it, or the opener failed.
    Search(SearchError),
}

/// One enabled feed, opened for a search or not.
pub struct SearchFeed {
    /// Its id.
    pub id: FeedId,
    /// The user's name for it.
    pub name: String,
    /// The feed, or why it could not be opened.
    pub opened: Opened,
}

impl std::fmt::Debug for SearchFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchFeed")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("opened", &self.opened.as_ref().map(|_| ()))
            .finish()
    }
}

/// What [`FeedsService::searchable`] gives.
#[derive(Debug, Default)]
pub struct Searchable {
    /// The enabled feeds of the media asked for, in the file's order.
    pub feeds: Vec<SearchFeed>,
    /// How many feeds of the file are searched for that media, enabled
    /// or not.
    pub total: usize,
}

/// Runs `edit` on `store` and saves it; on any failure `store` is put
/// back as it was.
fn attempt(
    store: &mut FeedsStore,
    edit: impl Fn(&mut FeedsStore) -> Result<FeedId, FeedError>,
) -> Result<FeedId, EditError> {
    let before = store.clone();
    let done = edit(store)
        .map_err(EditError::Feed)
        .and_then(|id| store.save().map(|()| id).map_err(EditError::Save));
    if done.is_err() {
        *store = before;
    }
    done
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use sources::fake::{FakeFeed, release};
    use tracker::secret::{Unavailable, fake::Fake};

    use super::*;
    use crate::feeds::keys::tests::keys;

    pub(crate) const KEY: &str = "FICTIONAL-feed-key/0001+x";

    /// What a [`fake_service`] gives tests to look at.
    pub(crate) struct Rig {
        pub(crate) service: FeedsService,
        pub(crate) keyring: Fake,
        pub(crate) feed: Arc<FakeFeed>,
        pub(crate) configs: Arc<Mutex<Vec<FeedConfig>>>,
        pub(crate) path: PathBuf,
        pub(crate) _dir: tempfile::TempDir,
    }

    /// A service over a file in a new folder, the fake keyring, and one
    /// [`FakeFeed`] that every opened feed is.
    pub(crate) fn fake_service() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let keyring = Fake::default();
        let feed = Arc::new(FakeFeed::new("any", "Fake"));
        let configs: Arc<Mutex<Vec<FeedConfig>>> = Arc::default();
        let service = {
            let (path, keyring, feed, configs) =
                (path.clone(), keyring.clone(), feed.clone(), configs.clone());
            FeedsService::new(
                move || FeedsStore::load(path.clone()),
                move || keys(&keyring),
                move |config: FeedConfig| -> Result<Arc<dyn sources::Feed>, SearchError> {
                    lock(&configs).push(config);
                    Ok(feed.clone())
                },
            )
        };
        Rig {
            service,
            keyring,
            feed,
            configs,
            path,
            _dir: dir,
        }
    }

    pub(crate) fn draft(url: &str) -> FeedDraft {
        FeedDraft {
            name: "My indexer".into(),
            kind: FeedKind::Torznab,
            url: url.into(),
            categories: Vec::new(),
            enabled: true,
            media: vec![FeedMedia::Manga],
        }
    }

    const KEYED: &str = "https://feed.example.test/api?t=search&q={query}&apikey={apikey}";

    fn key() -> ApiKey {
        crate::feeds::parse_key(KEY).unwrap()
    }

    #[test]
    fn a_feed_and_its_key_are_saved_apart() {
        let rig = fake_service();
        let saved = rig
            .service
            .save(None, &draft(KEYED), KeyEdit::Set(key()))
            .unwrap();
        assert_eq!(saved.key, Some(StoreStatus::Persistent));
        assert_eq!(rig.keyring.stored(), [KEY]);
        let text = std::fs::read_to_string(&rig.path).unwrap();
        assert!(!text.contains("FICTIONAL"), "{text}");
        assert!(rig.service.has_key(&saved.id).unwrap());
        assert_eq!(rig.service.snapshot().feeds.len(), 1);

        // Removing the key keeps the feed only if it does not need one.
        assert!(matches!(
            rig.service
                .save(Some(&saved.id), &draft(KEYED), KeyEdit::Remove),
            Err(EditError::NeedsKey)
        ));
        let plain = "https://feed.example.test/rss?q={query}";
        rig.service
            .save(Some(&saved.id), &draft(plain), KeyEdit::Remove)
            .unwrap();
        assert_eq!(rig.keyring.stored(), Vec::<String>::new());
    }

    #[test]
    fn a_feed_that_needs_a_key_is_not_saved_without_one() {
        let rig = fake_service();
        assert!(matches!(
            rig.service.save(None, &draft(KEYED), KeyEdit::Keep),
            Err(EditError::NeedsKey)
        ));
        assert!(!rig.path.exists());
    }

    #[test]
    fn a_file_changed_on_disk_is_read_again_and_the_edit_redone() {
        let rig = fake_service();
        let plain = "https://feed.example.test/rss?q={query}";
        let first = rig
            .service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        // Another writer adds a feed behind our back.
        let mut other = FeedsStore::load(rig.path.clone());
        let mut d = draft(plain);
        d.name = "Other".into();
        other.add(d).unwrap();
        other.save().unwrap();
        rig.service.set_enabled(&first.id, false).unwrap();
        let on_disk = FeedsStore::load(rig.path.clone());
        assert_eq!(on_disk.feeds().len(), 2, "neither change is lost");
        assert!(!on_disk.feed(&first.id).unwrap().enabled());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_save_leaves_the_feeds_as_they_were() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        // A folder the file cannot be written in.
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let path = locked.join("feeds.toml");
        let keyring = Fake::default();
        let service = FeedsService::new(
            move || FeedsStore::load(path.clone()),
            move || keys(&keyring),
            HttpOpener::default(),
        );
        let plain = "https://feed.example.test/rss?q={query}";
        assert!(matches!(
            service.save(None, &draft(plain), KeyEdit::Keep),
            Err(EditError::Save(SaveError::Io(_)))
        ));
        assert_eq!(service.snapshot().feeds, []);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn tests_reach_the_feed_with_the_stored_or_the_typed_key() {
        let rig = fake_service();
        rig.feed.put([release("any", "Example Manga v01", 1)]);
        let saved = rig
            .service
            .save(None, &draft(KEYED), KeyEdit::Set(key()))
            .unwrap();
        let report = rig
            .service
            .test(Some(&saved.id), draft(KEYED), KeyEdit::Keep, " example ")
            .unwrap();
        assert_eq!(report.sample, ["Example Manga v01"]);
        assert_eq!(rig.feed.queries()[0].text, "example");
        let config = lock(&rig.configs).pop().unwrap();
        assert_eq!(config.api_key.as_ref().map(ApiKey::expose), Some(KEY));
        assert_eq!(config.network, Network::Public);
        assert_eq!(config.kind, Format::Torznab);

        // An unsaved draft with a typed key.
        let typed = crate::feeds::parse_key("FICTIONAL-typed").unwrap();
        rig.service
            .test(None, draft(KEYED), KeyEdit::Set(typed), "")
            .unwrap();
        let config = lock(&rig.configs).pop().unwrap();
        assert_eq!(
            config.api_key.as_ref().map(ApiKey::expose),
            Some("FICTIONAL-typed")
        );

        rig.feed.fail_next(SearchError::Unauthorized(401));
        assert!(matches!(
            rig.service
                .test(Some(&saved.id), draft(KEYED), KeyEdit::Keep, ""),
            Err(TestError::Search(SearchError::Unauthorized(401)))
        ));
    }

    #[test]
    fn a_locked_keyring_does_not_turn_a_saved_key_into_a_missing_one() {
        let rig = fake_service();
        let saved = rig
            .service
            .save(None, &draft(KEYED), KeyEdit::Set(key()))
            .unwrap();
        rig.keyring.go_down(Some(Unavailable::Locked));
        let mut renamed = draft(KEYED);
        renamed.name = "Renamed".into();
        rig.service
            .save(Some(&saved.id), &renamed, KeyEdit::Keep)
            .expect("the key may well be there: the keyring cannot say");
        assert_eq!(rig.service.snapshot().feeds[0].name(), "Renamed");
        assert!(matches!(
            rig.service.has_key(&saved.id),
            Err(KeyError::Unavailable(Unavailable::Locked))
        ));
        // A test says the keyring is the problem, not a missing key.
        assert!(matches!(
            rig.service
                .test(Some(&saved.id), draft(KEYED), KeyEdit::Keep, ""),
            Err(TestError::Key(KeyError::Unavailable(Unavailable::Locked)))
        ));
        // A feed that needs no key is tested without asking the keyring.
        let plain = "https://feed.example.test/rss?q={query}";
        rig.service
            .test(Some(&saved.id), draft(plain), KeyEdit::Keep, "")
            .unwrap();

        // Still refused where no key can be stored: a new feed, and a feed
        // that was saved without one.
        assert!(matches!(
            rig.service.save(None, &draft(KEYED), KeyEdit::Keep),
            Err(EditError::NeedsKey)
        ));
        let keyless = rig
            .service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        assert!(matches!(
            rig.service
                .save(Some(&keyless.id), &draft(KEYED), KeyEdit::Keep),
            Err(EditError::NeedsKey)
        ));
    }

    #[test]
    fn a_rename_relabels_the_key_and_keeps_it() {
        let rig = fake_service();
        let saved = rig
            .service
            .save(None, &draft(KEYED), KeyEdit::Set(key()))
            .unwrap();
        let mut renamed = draft(KEYED);
        renamed.name = "Renamed".into();
        rig.service
            .save(Some(&saved.id), &renamed, KeyEdit::Keep)
            .unwrap();
        assert_eq!(rig.keyring.stored(), [KEY]);
        assert!(
            rig.keyring
                .labels()
                .iter()
                .any(|l| l.ends_with("feed key: Renamed")),
            "{:?}",
            rig.keyring.labels()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_delete_that_cannot_write_keeps_the_feed_in_memory() {
        use std::os::unix::fs::PermissionsExt as _;
        let rig = fake_service();
        let plain = "https://feed.example.test/rss?q={query}";
        let saved = rig
            .service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        let dir = rig.path.parent().unwrap().to_owned();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let deleted = rig.service.delete(&saved.id);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            matches!(deleted, Err(DeleteError::Save(SaveError::Io(_)))),
            "{deleted:?}"
        );
        assert_eq!(FeedsStore::load(rig.path.clone()).feeds().len(), 1);
        assert_eq!(
            rig.service.snapshot().feeds.len(),
            1,
            "memory says what the file says"
        );
        // And the next save does not drop it from the file.
        rig.service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        assert_eq!(FeedsStore::load(rig.path.clone()).feeds().len(), 2);
    }

    #[test]
    fn an_edit_of_a_feed_removed_on_disk_leaves_the_file_as_read() {
        let rig = fake_service();
        let plain = "https://feed.example.test/rss?q={query}";
        let first = rig
            .service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        // Another writer replaces the feed with its own.
        let mut other = FeedsStore::load(rig.path.clone());
        other.remove(&first.id).unwrap();
        let mut d = draft(plain);
        d.name = "Other".into();
        other.add(d).unwrap();
        other.save().unwrap();
        assert!(matches!(
            rig.service.set_enabled(&first.id, false),
            Err(EditError::Feed(FeedError::NotFound))
        ));
        let names: Vec<String> = rig
            .service
            .snapshot()
            .feeds
            .iter()
            .map(|f| f.name().to_owned())
            .collect();
        assert_eq!(names, ["Other"], "the file as it is now");
        // And it is saved from there, not refused as changed again.
        rig.service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        assert_eq!(FeedsStore::load(rig.path.clone()).feeds().len(), 2);
    }

    #[test]
    fn a_local_feed_gets_the_local_network() {
        let rig = fake_service();
        let mut d = draft("http://127.0.0.1:9117/api?q={query}");
        d.kind = FeedKind::Rss;
        rig.service.test(None, d, KeyEdit::Keep, "").unwrap();
        let config = lock(&rig.configs).pop().unwrap();
        assert_eq!(config.network, Network::Local { plain_http: true });
    }

    #[test]
    fn deleting_takes_the_key_and_keeps_both_if_the_keyring_is_down() {
        let rig = fake_service();
        let saved = rig
            .service
            .save(None, &draft(KEYED), KeyEdit::Set(key()))
            .unwrap();
        rig.keyring.go_down(Some(Unavailable::Locked));
        assert!(matches!(
            rig.service.delete(&saved.id),
            Err(DeleteError::Key(_))
        ));
        assert_eq!(rig.service.snapshot().feeds.len(), 1);
        rig.keyring.go_down(None);
        rig.service.delete(&saved.id).unwrap();
        assert_eq!(rig.keyring.stored(), Vec::<String>::new());
        assert_eq!(FeedsStore::load(rig.path.clone()).feeds(), []);
    }

    #[test]
    fn only_enabled_feeds_are_searchable() {
        let rig = fake_service();
        let plain = "https://feed.example.test/rss?q={query}";
        let on = rig
            .service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        let off = rig
            .service
            .save(None, &draft(plain), KeyEdit::Keep)
            .unwrap();
        rig.service.set_enabled(&off.id, false).unwrap();
        let searchable = rig.service.searchable(FeedMedia::Manga);
        let ids: Vec<FeedId> = searchable.feeds.into_iter().map(|f| f.id).collect();
        assert_eq!(ids, [on.id]);
        assert_eq!(searchable.total, 2);
    }

    #[test]
    fn a_search_uses_only_the_feeds_of_its_media() {
        let rig = fake_service();
        let plain = "https://feeds.example/search?q={query}";
        let with = |media: Vec<FeedMedia>| FeedDraft {
            media,
            ..draft(plain)
        };
        let manga = rig
            .service
            .save(None, &with(vec![FeedMedia::Manga]), KeyEdit::Keep)
            .unwrap();
        let anime = rig
            .service
            .save(None, &with(vec![FeedMedia::Anime]), KeyEdit::Keep)
            .unwrap();
        let both = rig
            .service
            .save(
                None,
                &with(vec![FeedMedia::Manga, FeedMedia::Anime]),
                KeyEdit::Keep,
            )
            .unwrap();
        let off = rig
            .service
            .save(None, &with(vec![FeedMedia::Anime]), KeyEdit::Keep)
            .unwrap();
        rig.service.set_enabled(&off.id, false).unwrap();
        let ids = |media| {
            let s = rig.service.searchable(media);
            let ids: Vec<FeedId> = s.feeds.into_iter().map(|f| f.id).collect();
            (ids, s.total)
        };
        assert_eq!(
            ids(FeedMedia::Manga),
            (vec![manga.id.clone(), both.id.clone()], 2)
        );
        assert_eq!(ids(FeedMedia::Anime), (vec![anime.id, both.id], 3));
        // Turning a feed off keeps its media.
        let back = FeedsStore::load(rig.path.clone());
        assert_eq!(back.feed(&off.id).unwrap().media(), [FeedMedia::Anime]);
        // A torrent link is still fetched through the feed that gave it.
        assert!(rig.service.open_one(&manga.id).is_some());
    }
}
