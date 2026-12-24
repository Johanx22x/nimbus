// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the catalogue keeps on disk between runs (ADR 0014): the kinds of
//! read, how long each answer stays fresh, the key an answer is kept
//! under, and a count of the requests each kind sent.
//!
//! The store itself is [`storage::CatalogCache`]; [`super::catalog::Catalog`]
//! decides what goes in. Only the tracker's public catalogue goes in,
//! never list data or tokens; a work page is written without its list
//! entry ([`tracker::MediaDetails::list_entry`] is never serialised).
//!
//! A key is the kind of read, the session it was read under (the
//! account, or none, and the adult policy) and the read's variables, in a
//! canonical order: [`CacheKey`]. A new kind of read, or a new filter on
//! one, needs a [`ReadKind`] (a row in [`ReadKind::ttl`]) and its
//! variables, nothing else.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tracker::{AiringEpisode, EpisodeInfo, MediaDetails, ReleaseStatus};

use super::catalog::{ReadTag, lock};

/// How long each kind of answer stays fresh: the one table of them.
pub mod ttl {
    use std::time::Duration;

    /// The trending list.
    pub const TRENDING: Duration = Duration::from_mins(15);
    /// Every other Discover list.
    pub const DISCOVER_LIST: Duration = Duration::from_hours(1);
    /// The airing schedule.
    pub const AIRING_SCHEDULE: Duration = Duration::from_hours(1);
    /// The page of a work that airs, or has yet to (and its facts and
    /// episodes).
    pub const AIRING_WORK_PAGE: Duration = Duration::from_hours(1);
    /// The page of a work that has ended (and its facts and episodes).
    pub const FINISHED_WORK_PAGE: Duration = Duration::from_hours(24);
    /// A work's characters and staff.
    pub const CREDITS: Duration = Duration::from_hours(24 * 7);
    /// A studio's works, for the studio filter.
    pub const STUDIO_MEDIA: Duration = Duration::from_hours(24 * 7);
    /// The genres and tags Discover filters by.
    pub const FILTER_NAMES: Duration = Duration::from_hours(24 * 7);
    /// After an episode's airing time, how long the tracker is given to
    /// move on to the next before the answer is read again.
    pub const AIRED_GRACE: Duration = Duration::from_mins(1);
    /// How soon an answer read after an airing time, that still names
    /// that time as the next, is read again.
    pub const AIRED_RECHECK: Duration = Duration::from_mins(5);
}

/// A kind of catalogue read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ReadKind {
    /// A work's page.
    WorkPage,
    /// A work's facts, tags and related works.
    WorkFacts,
    /// A page of a work's characters.
    Characters,
    /// A page of a work's staff.
    Staff,
    /// An anime's episodes and their airing times.
    Episodes,
    /// An anime's season chain.
    SeasonChain,
    /// The trending list.
    Trending,
    /// A Discover list other than trending.
    DiscoverList,
    /// The airing schedule.
    Airing,
    /// The genres Discover filters by.
    Genres,
    /// The tags Discover filters by.
    Tags,
    /// A studio's works, for the studio filter.
    StudioMedia,
    /// When works last changed: never kept, only counted.
    Versions,
    /// A text search: never kept, only counted.
    Search,
    /// The connection check: never kept, only counted.
    Probe,
}

impl ReadKind {
    /// Its name, for keys and counts.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::WorkPage => "work_page",
            Self::WorkFacts => "work_facts",
            Self::Characters => "characters",
            Self::Staff => "staff",
            Self::Episodes => "episodes",
            Self::SeasonChain => "season_chain",
            Self::Trending => "trending",
            Self::DiscoverList => "discover_list",
            Self::Airing => "airing",
            Self::Genres => "genres",
            Self::Tags => "tags",
            Self::StudioMedia => "studio_media",
            Self::Versions => "versions",
            Self::Search => "search",
            Self::Probe => "probe",
        }
    }

    /// How long an answer stays fresh; `None` for reads that are never
    /// kept. A work page's depends on whether the work still airs: this
    /// is the shorter, and [`work_ttl`] picks.
    #[must_use]
    pub fn ttl(self) -> Option<Duration> {
        match self {
            Self::WorkPage | Self::WorkFacts | Self::Episodes | Self::SeasonChain => {
                Some(ttl::AIRING_WORK_PAGE)
            }
            Self::Characters | Self::Staff => Some(ttl::CREDITS),
            Self::Trending => Some(ttl::TRENDING),
            Self::DiscoverList => Some(ttl::DISCOVER_LIST),
            Self::Airing => Some(ttl::AIRING_SCHEDULE),
            Self::Genres | Self::Tags => Some(ttl::FILTER_NAMES),
            Self::StudioMedia => Some(ttl::STUDIO_MEDIA),
            Self::Versions | Self::Search | Self::Probe => None,
        }
    }
}

/// How long a work's page stays fresh, by its release status: a work
/// that has ended changes rarely. An unknown status counts as airing.
#[must_use]
pub fn work_ttl(status: Option<ReleaseStatus>) -> Duration {
    match status {
        Some(ReleaseStatus::Finished | ReleaseStatus::Cancelled) => ttl::FINISHED_WORK_PAGE,
        _ => ttl::AIRING_WORK_PAGE,
    }
}

/// Until when an answer read at `now` stays fresh, given the airing
/// times it names: `now` plus `ttl`, but no later than shortly after the
/// first of those times still to come, so an episode that airs makes it
/// stale. A time already past (the tracker has not moved on yet) is
/// checked again soon.
#[must_use]
pub fn fresh_until(now: u64, ttl: Duration, airing_times: impl IntoIterator<Item = u64>) -> u64 {
    let grace = ttl::AIRED_GRACE.as_secs();
    let mut until = now.saturating_add(ttl.as_secs());
    for at in airing_times {
        let due = at.saturating_add(grace);
        let at = if due > now {
            due
        } else {
            now.saturating_add(ttl::AIRED_RECHECK.as_secs())
        };
        until = until.min(at);
    }
    until
}

/// Until when a work page read at `now` stays fresh: [`work_ttl`],
/// capped by its next episode.
#[must_use]
pub fn details_fresh_until(d: &MediaDetails, now: u64) -> u64 {
    fresh_until(
        now,
        work_ttl(d.card.status),
        d.card.next_airing.map(|n| n.airing_at),
    )
}

/// Until when an anime's episodes read at `now` stay fresh: `ttl`,
/// capped by the first episode still to air.
#[must_use]
pub fn episodes_fresh_until(episodes: &[EpisodeInfo], now: u64, ttl: Duration) -> u64 {
    let next = episodes
        .iter()
        .filter_map(|e| e.airing_at)
        .filter(|at| *at > now)
        .min();
    fresh_until(now, ttl, next)
}

/// Until when a schedule read at `now` stays fresh: [`ttl::AIRING_SCHEDULE`],
/// capped, when `capped`, by the first episode still to air. Episodes
/// already aired are what the read found, not a sign it is out of date.
#[must_use]
pub fn airing_fresh_until(episodes: &[AiringEpisode], now: u64, capped: bool) -> u64 {
    let next = episodes
        .iter()
        .map(|e| e.airing_at)
        .filter(|at| *at > now)
        .min()
        .filter(|_| capped);
    fresh_until(now, ttl::AIRING_SCHEDULE, next)
}

/// The variables of one read, in a canonical order: by name, whatever
/// order they were given in. A value is written as JSON with every
/// object's keys sorted ([`canonical_json`]), so every field of a query
/// struct, including fields added later, is part of the key, and the
/// key does not depend on how the standard library formats anything.
/// A change to how a variable serialises changes its keys: only a miss,
/// never a mix, and the schema version is bumped with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    kind: ReadKind,
    vars: BTreeMap<&'static str, serde_json::Value>,
}

/// The version of the key format, written into every key. Bumped when a
/// kept type or a key's meaning changes (3: a work's studios carry their
/// ids, seasons are calendar quarters, and a list of ids goes in as a
/// digest), so answers kept before are never read as current.
pub const KEY_FORMAT: u32 = 3;

/// `value` as JSON text with the keys of every object in byte order and
/// no spaces: one text for one value.
#[must_use]
pub fn canonical_json(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let inner: Vec<String> = entries
                .into_iter()
                .map(|(k, v)| format!("{}:{}", Value::String(k.clone()), canonical_json(v)))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", inner.join(","))
        }
        scalar => scalar.to_string(),
    }
}

fn json(value: &impl Serialize) -> serde_json::Value {
    // Plain data with string keys always serialises; a value that does
    // not becomes null, which still keeps reads of different kinds and
    // other variables apart.
    serde_json::to_value(value).unwrap_or_else(|e| {
        tracing::warn!("a catalogue read's variables do not serialise: {e}");
        serde_json::Value::Null
    })
}

impl CacheKey {
    /// A read of `kind` with no variables yet.
    #[must_use]
    pub fn new(kind: ReadKind) -> Self {
        Self {
            kind,
            vars: BTreeMap::new(),
        }
    }

    /// Adds the variable `name`.
    #[must_use]
    pub fn var(mut self, name: &'static str, value: &impl Serialize) -> Self {
        self.vars.insert(name, json(value));
        self
    }

    /// Adds the variable `name`, a set: its order and repeats do not
    /// matter.
    #[must_use]
    pub fn set<T: Serialize + Ord>(
        mut self,
        name: &'static str,
        values: impl IntoIterator<Item = T>,
    ) -> Self {
        let mut all: Vec<T> = values.into_iter().collect();
        all.sort();
        all.dedup();
        self.vars.insert(name, json(&all));
        self
    }

    /// The kind of read.
    #[must_use]
    pub fn kind(&self) -> ReadKind {
        self.kind
    }

    /// The text the key is made from, for `tag`'s session.
    #[must_use]
    pub fn canonical(&self, tag: ReadTag) -> String {
        let adult = match tag.adult {
            tracker::AdultContent::Include => "include",
            tracker::AdultContent::Exclude => "exclude",
        };
        let vars: serde_json::Map<String, serde_json::Value> = self
            .vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        canonical_json(&serde_json::json!({
            "format": KEY_FORMAT,
            "kind": self.kind.name(),
            "viewer": tag.viewer.map(|v| v.0),
            "adult": adult,
            "vars": vars,
        }))
    }

    /// The key it is kept under for `tag`'s session: its kind, then a
    /// digest of [`CacheKey::canonical`], so keys stay short and say
    /// nothing of what was asked.
    #[must_use]
    pub fn stored(&self, tag: ReadTag) -> String {
        let digest = Sha256::digest(self.canonical(tag).as_bytes());
        let mut key = String::with_capacity(self.kind.name().len() + 65);
        key.push_str(self.kind.name());
        key.push(':');
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(key, "{b:02x}");
        }
        key
    }
}

/// Requests sent to the tracker, by kind of read, since the app started:
/// what the disk cache saves is measured with it.
#[derive(Debug, Default)]
pub struct RequestCounts(Mutex<BTreeMap<ReadKind, u64>>);

impl RequestCounts {
    /// Counts one request of `kind`.
    pub fn add(&self, kind: ReadKind) {
        let mut all = lock(&self.0);
        let n = all.entry(kind).or_default();
        *n += 1;
        tracing::debug!(kind = kind.name(), count = *n, "tracker request");
    }

    /// The requests of `kind` so far.
    #[must_use]
    pub fn of(&self, kind: ReadKind) -> u64 {
        lock(&self.0).get(&kind).copied().unwrap_or(0)
    }

    /// Every request so far.
    #[must_use]
    pub fn total(&self) -> u64 {
        lock(&self.0).values().sum()
    }

    /// The counts, by kind.
    #[must_use]
    pub fn all(&self) -> BTreeMap<ReadKind, u64> {
        lock(&self.0).clone()
    }
}

/// What goes with a value into [`DiskCache::put`].
#[derive(Debug, Clone, Copy)]
pub struct PutMeta<'a> {
    /// When it was read, in Unix seconds.
    pub now: u64,
    /// Until when it is fresh.
    pub fresh_until: u64,
    /// The tracker's version of it.
    pub version: Option<u64>,
    /// The account it was read for ([`owner_of`]).
    pub owner: Option<&'a str>,
    /// [`DiskCache::generation`] when the read started.
    pub generation: u64,
}

/// One answer read back from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept<T> {
    /// The answer.
    pub value: T,
    /// Whether it is still fresh.
    pub fresh: bool,
    /// The tracker's version of it, if any.
    pub version: Option<u64>,
    /// Until when it is fresh, in Unix seconds.
    pub fresh_until: u64,
}

/// The disk cache as the catalogue uses it: typed values, errors logged
/// once and otherwise read as "nothing kept". Without a store (a second
/// instance, no cache folder, tests) it keeps nothing.
#[derive(Clone, Default)]
pub struct DiskCache {
    store: Option<Arc<storage::CatalogCache>>,
    warned: Arc<std::sync::atomic::AtomicBool>,
    resets_logged: Arc<std::sync::atomic::AtomicU32>,
    /// Counts clears and removals of accounts: a read that started
    /// before one does not write its answer after it.
    generation: Arc<std::sync::atomic::AtomicU64>,
}

/// Values larger than this are read on a background thread, not for a
/// screen's first frame: decoding them would hold the frame up.
pub const PEEK_INLINE_MAX: u64 = 64 * 1024;

/// Salts the owner digest. Changing it would orphan every cached row.
const OWNER_SALT: &str = "teno-catalog-owner:"; // Format tag: keeps the former name (ADR 0036).

/// The owner a row read under `tag` is written for: a digest of the
/// account, or none for an anonymous read. Rows of an account are
/// dropped when it signs out or another signs in.
#[must_use]
pub fn owner_of(tag: ReadTag) -> Option<String> {
    let viewer = tag.viewer?;
    let digest = Sha256::digest(format!("{OWNER_SALT}{}", viewer.0).as_bytes());
    Some(digest.iter().take(16).fold(String::new(), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    }))
}

impl DiskCache {
    /// Over `store`.
    #[must_use]
    pub fn new(store: storage::CatalogCache) -> Self {
        let this = Self {
            store: Some(Arc::new(store)),
            ..Self::default()
        };
        this.log_resets();
        this
    }

    /// Opens the user's cache folder; nothing kept if it cannot.
    #[must_use]
    pub fn open_default() -> Self {
        match storage::CatalogCache::open_default() {
            Ok(store) => Self::new(store),
            Err(e) => {
                tracing::warn!("the catalogue is not kept on disk: {e}");
                Self::default()
            }
        }
    }

    /// Whether there is a store.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.store.is_some()
    }

    fn log_resets(&self) {
        let Some(store) = &self.store else { return };
        let resets = store.resets();
        let logged = self
            .resets_logged
            .swap(resets, std::sync::atomic::Ordering::Relaxed);
        if resets > logged {
            tracing::warn!(
                "the catalogue cache {} was damaged and was started again",
                store.path().display()
            );
        }
    }

    fn failed(&self, e: &storage::Error) {
        if !self.warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!("cannot use the catalogue cache: {e}");
        }
    }

    /// The answer under `key` read at `now`, fresh or not. One that no
    /// longer decodes (written by another version) is dropped.
    pub fn get<T: DeserializeOwned>(&self, key: &str, now: u64) -> Option<Kept<T>> {
        let store = self.store.as_ref()?;
        let got = store.get(key, secs(now));
        self.log_resets();
        let cached = match got {
            Ok(c) => c?,
            Err(e) => {
                self.failed(&e);
                return None;
            }
        };
        match serde_json::from_slice::<T>(&cached.value) {
            Ok(value) => {
                let fresh_until = u64::try_from(cached.fresh_until).unwrap_or(0);
                Some(Kept {
                    value,
                    fresh: fresh_until > now,
                    version: cached.version.and_then(|v| u64::try_from(v).ok()),
                    fresh_until,
                })
            }
            Err(e) => {
                tracing::debug!("a kept catalogue answer no longer reads: {e}");
                self.remove(key);
                None
            }
        }
    }

    /// Keeps `value` under `key`, read at `now` and fresh until
    /// `fresh_until`.
    pub fn put<T: Serialize>(&self, key: &str, value: &T, meta: PutMeta<'_>) {
        let PutMeta {
            now,
            fresh_until,
            version,
            owner,
            generation,
        } = meta;
        let Some(store) = &self.store else { return };
        if generation != self.generation() {
            // Cleared, or its account forgotten, while it was read.
            return;
        }
        let bytes = match serde_json::to_vec(value) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("cannot write a catalogue answer: {e}");
                return;
            }
        };
        let version = version.and_then(|v| i64::try_from(v).ok());
        if let Err(e) = store.put(key, &bytes, secs(now), secs(fresh_until), version, owner) {
            self.failed(&e);
        }
        self.log_resets();
    }

    /// Makes the answer under `key` fresh until `fresh_until`, with its
    /// version when given.
    pub fn refresh(&self, key: &str, fresh_until: u64, version: Option<u64>) {
        let Some(store) = &self.store else { return };
        let version = version.and_then(|v| i64::try_from(v).ok());
        if let Err(e) = store.refresh(key, secs(fresh_until), version) {
            self.failed(&e);
        }
    }

    /// Makes the answer under `key` stale: it is read again next time.
    pub fn expire(&self, key: &str) {
        self.refresh(key, 0, None);
    }

    /// Forgets the answer under `key`.
    pub fn remove(&self, key: &str) {
        let Some(store) = &self.store else { return };
        if let Err(e) = store.remove(key) {
            self.failed(&e);
        }
    }

    /// Forgets everything kept.
    ///
    /// # Errors
    ///
    /// The store's, in words.
    pub fn clear(&self) -> Result<(), String> {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let Some(store) = &self.store else {
            return Ok(());
        };
        store.clear().map_err(|e| e.to_string())
    }

    /// The count of clears and removals so far: what a read takes before
    /// it starts and hands back to [`DiskCache::put`].
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The bytes the row under `key` takes, if there is one.
    #[must_use]
    pub fn size_of(&self, key: &str) -> Option<u64> {
        let store = self.store.as_ref()?;
        store.size_of(key).unwrap_or_else(|e| {
            self.failed(&e);
            None
        })
    }

    /// Forgets the rows of every account but `keep`'s ([`owner_of`]);
    /// anonymous rows stay.
    pub fn forget_accounts_except(&self, keep: Option<&str>) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let Some(store) = &self.store else { return };
        if let Err(e) = store.remove_owned_except(keep) {
            self.failed(&e);
        }
    }

    /// The bytes kept on disk.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.store.as_ref().map_or(0, |s| s.disk_size())
    }
}

fn secs(t: u64) -> i64 {
    i64::try_from(t).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use tracker::{AdultContent, UserId};

    use super::*;

    #[test]
    fn a_read_started_before_a_clear_or_a_sign_out_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(
            storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
        );
        let meta = |generation| PutMeta {
            now: 10,
            fresh_until: 20,
            version: None,
            owner: None,
            generation,
        };
        let before = disk.generation();
        disk.clear().unwrap();
        disk.put("k", &1u32, meta(before));
        assert!(
            disk.get::<u32>("k", 11).is_none(),
            "started before the clear"
        );
        let before = disk.generation();
        disk.forget_accounts_except(None);
        disk.put("k", &1u32, meta(before));
        assert!(disk.get::<u32>("k", 11).is_none(), "before the sign-out");
        disk.put("k", &1u32, meta(disk.generation()));
        assert_eq!(disk.get::<u32>("k", 11).map(|k| k.value), Some(1));
    }

    #[test]
    fn a_kept_row_whose_trailer_fails_its_check_reads_as_a_miss_and_goes() {
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(
            storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
        );
        let meta = PutMeta {
            now: 10,
            fresh_until: 20,
            version: None,
            owner: None,
            generation: disk.generation(),
        };
        let facts = tracker::WorkFacts {
            trailer: Some(tracker::Trailer {
                url: "https://video.example.test/watch?v=a1".into(),
                thumbnail: None,
            }),
            ..tracker::WorkFacts::default()
        };
        disk.put("good", &facts, meta);
        assert_eq!(
            disk.get::<tracker::WorkFacts>("good", 11).map(|k| k.value),
            Some(facts.clone())
        );

        // The same row as a hand edit of the file would leave it.
        let mut edited = serde_json::to_value(&facts).unwrap();
        edited["trailer"]["url"] = "file:///etc/passwd".into();
        disk.put("edited", &edited, meta);
        assert!(disk.size_of("edited").is_some());
        assert!(disk.get::<tracker::WorkFacts>("edited", 11).is_none());
        assert!(disk.size_of("edited").is_none(), "the row is dropped");
    }

    fn tag(viewer: Option<u64>, adult: AdultContent) -> ReadTag {
        ReadTag {
            adult,
            viewer: viewer.map(UserId),
        }
    }

    #[test]
    fn variables_are_keyed_in_one_order_and_sets_without_it() {
        let t = tag(None, AdultContent::Exclude);
        let a = CacheKey::new(ReadKind::DiscoverList)
            .var("page", &1)
            .var("list", &"Upcoming")
            .set("genres", ["Drama", "Comedy", "Drama"]);
        let b = CacheKey::new(ReadKind::DiscoverList)
            .set("genres", ["Comedy", "Drama"])
            .var("list", &"Upcoming")
            .var("page", &1);
        assert_eq!(a.canonical(t), b.canonical(t));
        assert_eq!(a.stored(t), b.stored(t));
        let other = b.clone().var("page", &2);
        assert_ne!(a.stored(t), other.stored(t), "a variable is part of it");
        let kind = CacheKey::new(ReadKind::Trending)
            .var("page", &1)
            .var("list", &"Upcoming")
            .set("genres", ["Comedy", "Drama"]);
        assert_ne!(a.stored(t), kind.stored(t), "the kind is part of it");
        assert!(a.stored(t).starts_with("discover_list:"));
        assert_eq!(a.stored(t).len(), "discover_list:".len() + 64);
    }

    #[test]
    fn accounts_and_policies_never_share_a_key() {
        let key = CacheKey::new(ReadKind::WorkPage).var("id", &5);
        let keys = [
            key.stored(tag(None, AdultContent::Exclude)),
            key.stored(tag(None, AdultContent::Include)),
            key.stored(tag(Some(7), AdultContent::Exclude)),
            key.stored(tag(Some(7), AdultContent::Include)),
            key.stored(tag(Some(8), AdultContent::Exclude)),
        ];
        let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), keys.len());
    }

    #[test]
    fn the_table_of_times_is_the_approved_one() {
        let min = |m: u64| Some(Duration::from_secs(m * 60));
        assert_eq!(ReadKind::Trending.ttl(), min(15));
        assert_eq!(ReadKind::DiscoverList.ttl(), min(60));
        assert_eq!(ReadKind::Airing.ttl(), min(60));
        assert_eq!(ReadKind::WorkPage.ttl(), min(60));
        assert_eq!(ReadKind::Characters.ttl(), min(7 * 24 * 60));
        assert_eq!(ReadKind::Staff.ttl(), min(7 * 24 * 60));
        assert_eq!(ReadKind::StudioMedia.ttl(), min(7 * 24 * 60));
        assert_eq!(ReadKind::Search.ttl(), None, "search is never kept");
        assert_eq!(ReadKind::Versions.ttl(), None);
        assert_eq!(
            work_ttl(Some(ReleaseStatus::Releasing)),
            ttl::AIRING_WORK_PAGE
        );
        assert_eq!(
            work_ttl(Some(ReleaseStatus::NotYetReleased)),
            ttl::AIRING_WORK_PAGE
        );
        assert_eq!(work_ttl(None), ttl::AIRING_WORK_PAGE);
        assert_eq!(
            work_ttl(Some(ReleaseStatus::Finished)),
            Duration::from_hours(24)
        );
    }

    #[test]
    fn an_airing_time_ends_freshness_soon_after_it() {
        let hour = Duration::from_hours(1);
        assert_eq!(fresh_until(1000, hour, None), 4600);
        // The next episode in ten minutes: fresh until a minute after.
        assert_eq!(fresh_until(1000, hour, Some(1600)), 1660);
        // One long after the time to live does not extend it.
        assert_eq!(fresh_until(1000, hour, Some(99_000)), 4600);
        // Read after the time, the tracker still naming it: soon again.
        assert_eq!(fresh_until(1000, hour, Some(900)), 1300);
    }

    #[test]
    fn key_strings_are_stable() {
        // Golden: these must not change without a new KEY_FORMAT and a
        // schema version bump, or every kept answer is silently lost.
        let key = CacheKey::new(ReadKind::DiscoverList)
            .var("page", &tracker::PageRequest::first(20))
            .var("kind", &Some(tracker::MediaKind::Anime))
            .set("genres", ["Drama", "Comedy"]);
        let t = tag(Some(7), AdultContent::Exclude);
        assert_eq!(
            key.canonical(t),
            concat!(
                r#"{"adult":"exclude","format":3,"kind":"discover_list","#,
                r#""vars":{"genres":["Comedy","Drama"],"kind":"anime","#,
                r#""page":{"page":1,"per_page":20}},"viewer":7}"#
            )
        );
        assert_eq!(key.stored(t), GOLDEN_STORED);
        let anonymous = CacheKey::new(ReadKind::Genres).canonical(tag(None, AdultContent::Include));
        assert_eq!(
            anonymous,
            r#"{"adult":"include","format":3,"kind":"genres","vars":{},"viewer":null}"#
        );
    }

    const GOLDEN_STORED: &str =
        "discover_list:78f5787602380013c76fd8433b6e6e37709a8b41d0da73e96efeff33364cd8ed";

    #[test]
    fn canonical_json_sorts_nested_keys() {
        let a = serde_json::json!({"b": {"y": 1, "x": [ {"q": 1, "p": 2} ]}, "a": null});
        assert_eq!(
            canonical_json(&a),
            r#"{"a":null,"b":{"x":[{"p":2,"q":1}],"y":1}}"#
        );
    }

    /// The salt of the owner digest (ADR 0036): changing it drops every
    /// cached row of a signed-in account.
    #[test]
    fn the_owner_salt_keeps_the_former_name() {
        assert_eq!(OWNER_SALT, "teno-catalog-owner:"); // Format tag: keeps the former name (ADR 0036).
    }
}
