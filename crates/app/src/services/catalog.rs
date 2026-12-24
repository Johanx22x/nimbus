// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker's read-only catalogue, as the app uses it: a work's page,
//! search, the Discover lists and the airing schedule. Every read goes through [`Catalog`],
//! which picks the token and the adult content policy, so both are
//! decided in one place.
//!
//! - The token is the sync worker's session ([`SharedSession`]), or none
//!   while there is no session: the catalogue can be read anonymously. A
//!   token the tracker refuses is not retried; the read is made again
//!   without it.
//! - Whether adult works are shown follows the account's own setting,
//!   fail-closed: see [`adult_content`].
//! - The adapter's HTTP client owns the rate limiter, so every read here
//!   waits its turn with the sync worker's requests.
//!
//! - Answers are kept on disk ([`super::catalog_cache`], ADR 0014): a
//!   fresh one is served without a request, a stale one is read again
//!   and served as it was if the read fails. [`Catalog::peek_details`]
//!   and its kin read only the disk, so a screen can draw what it last
//!   showed on its first frame while the read runs. A search is never
//!   served from it.
//!
//! Calls block. The screens make them off the UI thread; the airing cache
//! ([`super::airing`]) runs its fetches on the [`Runner`] it is given.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Serialize, de::DeserializeOwned};

use tracker::{
    AccessToken, AdultContent, AiringEpisode, AiringQuery, AiringScope, BrowseQuery,
    CharacterCredit, Credits, DiscoverFilters, DiscoverList, EpisodeInfo, Error, Genre, MediaCard,
    MediaDetails, MediaKind, PageRequest, RemoteId, ResultPage, SearchQuery, StaffCredit, StudioId,
    Tag, TimeRange, TitleLanguage, Tracker, UserId, WorkFacts, sync::WorkKey as RemoteKey,
};

use super::{
    activity::{Connectivity, Reach},
    airing::{AiringCache, CacheTimes},
    catalog_cache::{
        self as kept, CacheKey, DiskCache, Kept, ReadKind, RequestCounts, details_fresh_until,
        episodes_fresh_until, work_ttl,
    },
    session::{Session, SharedSession},
};

/// Work for a background thread.
pub type Job = Box<dyn FnOnce() + Send>;

/// Runs [`Job`]s somewhere other than the UI thread: a thread each in the
/// app ([`thread_runner`]), at once in tests ([`inline_runner`]).
pub type Runner = Arc<dyn Fn(Job) + Send + Sync>;

/// A runner that starts a named thread for each job.
#[must_use]
pub fn thread_runner() -> Runner {
    Arc::new(|job: Job| {
        if let Err(e) = std::thread::Builder::new()
            .name("catalog".into())
            .spawn(job)
        {
            tracing::warn!("cannot start a catalogue read: {e}");
        }
    })
}

/// A runner that runs each job at once, on the caller's thread.
#[must_use]
pub fn inline_runner() -> Runner {
    Arc::new(|job: Job| job())
}

/// Whether the catalogue shows adult works: the one place this is
/// decided.
///
/// Fail-closed: [`AdultContent::Include`] only when there is a session
/// and the account's own settings say yes. Signed out, an account that
/// does not say, or a session that could not be opened (no viewer, so no
/// [`Session`]) all exclude them. There is no setting in the app.
#[must_use]
pub fn adult_content(session: Option<&Session>) -> AdultContent {
    match session {
        Some(s) if s.viewer.display_adult == Some(true) => AdultContent::Include,
        _ => AdultContent::Exclude,
    }
}

/// The language titles are shown in first, from the session: the one
/// place this is decided. The account's own setting when there is a
/// session and the tracker said; otherwise the default order
/// ([`TitleLanguage::default`]). There is no setting in the app. The
/// catalogue reads it for search hits and airing listings, the services
/// ([`super::Services::title_language`]) for everything the screens
/// build from the lists, both from the same shared session.
#[must_use]
pub fn title_language(session: Option<&Session>) -> TitleLanguage {
    session
        .and_then(|s| s.viewer.title_language)
        .unwrap_or_default()
}

/// What a read was made under: the adult policy it carried and whose
/// token went with it. Anything cached from a read is kept only while
/// the session still gives the same tag, so nothing one account (or a
/// signed-in policy) could see outlives a sign-out or a switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReadTag {
    /// The adult policy sent.
    pub adult: AdultContent,
    /// The account whose token went with it; `None` for an anonymous read.
    pub viewer: Option<UserId>,
}

impl ReadTag {
    fn of(session: Option<&Session>) -> Self {
        Self {
            adult: adult_content(session),
            viewer: session.map(|s| s.viewer.id),
        }
    }

    /// An anonymous read: no token, adult works excluded.
    #[must_use]
    pub fn anonymous() -> Self {
        Self::of(None)
    }
}

/// Every episode an airing read found.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AiringFetch {
    /// The episodes, in the tracker's order.
    pub episodes: Vec<AiringEpisode>,
    /// False when the read stopped at [`MAX_AIRING_PAGES`] with more to go.
    pub complete: bool,
}

/// Results a search asks for, per kind.
pub const SEARCH_PER_PAGE: u8 = 6;

/// Results an airing page asks for: the largest page adapters accept.
pub const AIRING_PER_PAGE: u8 = 50;

/// Most airing pages read for one window. A week of everything that
/// airs is a few hundred episodes, well under this.
pub const MAX_AIRING_PAGES: u32 = 40;

/// Called after a background read finishes, from its thread, so screens
/// can ask again.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// The time now: the system clock in the app, a fixed one in tests.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Asks for [`Catalog`]'s notify callback to be called at a time: when
/// an episode shown airs. The app sleeps on a thread; tests record it.
pub type Waker = Arc<dyn Fn(SystemTime, Notify) + Send + Sync>;

/// A waker that sleeps on a thread until the time, then calls.
#[must_use]
pub fn thread_waker() -> Waker {
    Arc::new(|at: SystemTime, notify: Notify| {
        let spawned = std::thread::Builder::new()
            .name("catalog-wake".into())
            .spawn(move || {
                while let Ok(left) = at.duration_since(SystemTime::now()) {
                    if left.is_zero() {
                        break;
                    }
                    std::thread::sleep(left.min(Duration::from_mins(1)));
                }
                notify();
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot wait for an airing time: {e}");
        }
    })
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Most kept pages one [`Catalog::revalidate_details`] reads again; the
/// rest stay stale until shown or the next check.
pub const MAX_REFETCH_PER_PASS: usize = 10;

/// The pause between two background requests of a check, so a read the
/// user asks for meanwhile is not queued behind all of them.
pub const REVALIDATE_PACE: Duration = Duration::from_secs(1);

/// What [`Catalog::revalidate_details`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Revalidated {
    /// Kept pages that were stale and were asked about.
    pub checked: usize,
    /// Of those, the ones the tracker had not changed: fresh again,
    /// without being read.
    pub unchanged: usize,
    /// The ones read again.
    pub refetched: usize,
    /// Requests sent for the versions.
    pub version_requests: usize,
    /// Changed pages left for later: past [`MAX_REFETCH_PER_PASS`].
    pub deferred: usize,
}

/// The catalogue reads. Shared behind an [`Arc`]; every method takes
/// `&self` and may block.
pub struct Catalog {
    tracker: Arc<dyn Tracker>,
    session: SharedSession,
    pub(super) runner: Runner,
    pub(super) notify: Notify,
    pub(super) airing: Mutex<AiringCache>,
    /// Where every read reports whether the tracker answered.
    connectivity: Arc<Connectivity>,
    /// What is kept on disk between runs.
    disk: DiskCache,
    /// Requests sent, by kind.
    requests: RequestCounts,
    clock: Clock,
    waker: Waker,
    /// The airing times a wake is already asked for.
    wakes: Mutex<std::collections::BTreeSet<u64>>,
    /// The pause between background requests ([`REVALIDATE_PACE`]).
    pace: Duration,
}

impl Catalog {
    /// Reads from `tracker` with the session in `session`, running
    /// background fetches on `runner` and calling `notify` when one ends.
    #[must_use]
    pub fn new(
        tracker: Arc<dyn Tracker>,
        session: SharedSession,
        runner: Runner,
        notify: Notify,
    ) -> Self {
        Self::with_times(tracker, session, runner, notify, CacheTimes::default())
    }

    /// Like [`Catalog::new`], with the airing cache's times.
    #[must_use]
    pub fn with_times(
        tracker: Arc<dyn Tracker>,
        session: SharedSession,
        runner: Runner,
        notify: Notify,
        times: CacheTimes,
    ) -> Self {
        Self {
            tracker,
            session,
            runner,
            notify,
            airing: Mutex::new(AiringCache::new(times)),
            connectivity: Arc::default(),
            disk: DiskCache::default(),
            requests: RequestCounts::default(),
            clock: Arc::new(SystemTime::now),
            waker: thread_waker(),
            wakes: Mutex::default(),
            pace: REVALIDATE_PACE,
        }
    }

    /// Pauses `pace` between background requests, for tests.
    #[must_use]
    pub fn with_pace(mut self, pace: Duration) -> Self {
        self.pace = pace;
        self
    }

    /// Keeps answers in `disk` between runs.
    #[must_use]
    pub fn keeping_in(mut self, disk: DiskCache) -> Self {
        self.disk = disk;
        self
    }

    /// Reads the time from `clock`, for tests.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Waits for airing times with `waker`, for tests.
    #[must_use]
    pub fn with_waker(mut self, waker: Waker) -> Self {
        self.waker = waker;
        self
    }

    /// The time now, by the catalogue's clock.
    #[must_use]
    pub fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// The time now, in Unix seconds, by the catalogue's clock.
    pub(super) fn now_secs(&self) -> u64 {
        unix(self.now())
    }

    /// The requests sent to the tracker so far, by kind.
    #[must_use]
    pub fn requests(&self) -> &RequestCounts {
        &self.requests
    }

    /// Whether answers are kept on disk.
    #[must_use]
    pub fn keeps_on_disk(&self) -> bool {
        self.disk.is_on()
    }

    /// The bytes the disk cache takes.
    #[must_use]
    pub fn cache_size(&self) -> u64 {
        self.disk.size()
    }

    /// Forgets every answer kept on disk, and in memory the airing
    /// schedule: the next reads ask the tracker.
    ///
    /// # Errors
    ///
    /// The disk's, in words.
    pub fn clear_cache(&self) -> Result<(), String> {
        lock(&self.airing).clear();
        self.disk.clear()
    }

    /// Calls the notify callback at `at`, once however often asked.
    pub(super) fn wake_at(&self, at: SystemTime) {
        let secs = unix(at);
        if at <= self.now() || !lock(&self.wakes).insert(secs) {
            return;
        }
        (self.waker)(at, Arc::clone(&self.notify));
    }

    /// Reports whether each read reached the tracker into `connectivity`,
    /// the app's one offline signal.
    #[must_use]
    pub fn reporting_to(mut self, connectivity: Arc<Connectivity>) -> Self {
        self.connectivity = connectivity;
        self
    }

    /// Runs `job` on the catalogue's runner, for a blocking read a
    /// screen makes: never on the UI thread, nor on GPUI's shared pool.
    pub fn run(&self, job: Job) {
        (self.runner)(job);
    }

    /// The adult content policy for the session as it is now.
    #[must_use]
    pub fn adult(&self) -> AdultContent {
        self.tag().adult
    }

    /// The title language for the session as it is now
    /// ([`title_language`]).
    #[must_use]
    pub fn title_language(&self) -> TitleLanguage {
        title_language(self.session.get(SystemTime::now()).as_ref())
    }

    /// The tag a read made now would carry.
    #[must_use]
    pub fn tag(&self) -> ReadTag {
        ReadTag::of(self.session.get(SystemTime::now()).as_ref())
    }

    /// Runs `read` with the session's token and policy, and says which it
    /// used. If the tracker refuses the token, runs it once more
    /// anonymously, with adult works excluded: the account's setting
    /// cannot be trusted without it.
    fn read<T>(
        &self,
        kind: ReadKind,
        read: impl Fn(Option<&AccessToken>, AdultContent) -> Result<T, Error>,
    ) -> (Result<T, Error>, ReadTag) {
        let session = self.session.get(SystemTime::now());
        let tag = ReadTag::of(session.as_ref());
        self.requests.add(kind);
        let (result, tag) = match read(session.as_ref().map(|s| &s.token), tag.adult) {
            Err(e) if e.needs_login() && session.is_some() => {
                let anonymous = ReadTag::anonymous();
                self.requests.add(kind);
                (read(None, anonymous.adult), anonymous)
            }
            other => (other, tag),
        };
        self.connectivity.report(Reach::of(&result));
        (result, tag)
    }

    /// The answer kept on disk under `key` for the session now, fresh or
    /// not; never a request.
    fn peek<T: DeserializeOwned>(&self, key: &CacheKey) -> Option<Kept<T>> {
        self.disk.get(&key.stored(self.tag()), self.now_secs())
    }

    /// [`Catalog::read`] through the disk cache. A fresh answer kept for
    /// the session is served without a request. Otherwise the tracker is
    /// read: a good answer is kept (as `public` writes it, until `fresh`
    /// says), a gone or hidden work is forgotten, and any other failure
    /// serves the stale answer, if there is one, as if it were new.
    fn cached<T: Serialize + DeserializeOwned>(
        &self,
        key: &CacheKey,
        read: impl Fn(Option<&AccessToken>, AdultContent) -> Result<T, Error>,
        fresh: impl Fn(&T, u64) -> u64,
        version: impl Fn(&T) -> Option<u64>,
    ) -> (Result<T, Error>, ReadTag) {
        let (result, tag, _) = self.cached_until(key, read, fresh, version);
        (result, tag)
    }

    /// Forgets what the disk keeps for every account, for a sign-out or
    /// a switch of account; anonymous answers stay. Every account's, not
    /// all but the one signed in now: at a switch the session this sees
    /// may still be the old one, and the new one loses only some reads.
    /// Reads under way when it runs do not write. Blocking.
    pub fn forget_accounts(&self) {
        self.disk.forget_accounts_except(None);
    }

    /// [`Catalog::cached`], saying until when the answer may be shown
    /// without asking again: its freshness, or after a failed read that
    /// served a stale answer, the back-off before the next try.
    fn cached_until<T: Serialize + DeserializeOwned>(
        &self,
        key: &CacheKey,
        read: impl Fn(Option<&AccessToken>, AdultContent) -> Result<T, Error>,
        fresh: impl Fn(&T, u64) -> u64,
        version: impl Fn(&T) -> Option<u64>,
    ) -> (Result<T, Error>, ReadTag, u64) {
        let now = self.now_secs();
        let tag = self.tag();
        let stored = key.stored(tag);
        let kept = match self.disk.get::<T>(&stored, now) {
            Some(k) if k.fresh => return (Ok(k.value), tag, k.fresh_until),
            other => other,
        };
        let generation = self.disk.generation();
        let (result, used) = self.read(key.kind(), read);
        let mut until = now;
        match &result {
            Ok(value) => {
                until = fresh(value, now);
                let owner = kept::owner_of(used);
                self.disk.put(
                    &key.stored(used),
                    value,
                    kept::PutMeta {
                        now,
                        fresh_until: until,
                        version: version(value),
                        owner: owner.as_deref(),
                        generation,
                    },
                );
            }
            Err(Error::NotFound | Error::AdultHidden) => self.disk.remove(&stored),
            Err(e) => {
                if let Some(k) = kept {
                    tracing::debug!("serving a kept answer after a failed read: {e}");
                    let wait = now + super::airing::RETRY_AFTER.as_secs();
                    return (Ok(k.value), tag, wait);
                }
            }
        }
        (result, used, until)
    }

    /// The release status the page kept for `key` says, if any.
    fn kept_status(&self, key: RemoteKey) -> Option<tracker::ReleaseStatus> {
        self.peek::<MediaDetails>(&details_key(key))
            .and_then(|k| k.value.card.status)
    }

    /// Everything a work's page shows.
    ///
    /// # Errors
    ///
    /// The tracker's: [`Error::AdultHidden`] when the policy hides it,
    /// [`Error::NotFound`], [`Error::Unsupported`] and the transient ones.
    pub fn details(&self, key: RemoteKey) -> Result<MediaDetails, Error> {
        self.details_tagged(key).0
    }

    /// [`Catalog::details`], with the tag the read was made under, for a
    /// page that must not outlive the policy it was loaded with.
    pub fn details_tagged(&self, key: RemoteKey) -> (Result<MediaDetails, Error>, ReadTag) {
        self.cached(
            &details_key(key),
            |token, adult| self.tracker.media_details(token, key.kind, key.id, adult),
            details_fresh_until,
            |d| d.updated_at,
        )
    }

    /// The page kept on disk for `key`, fresh or not, without its list
    /// entry; never a request.
    #[must_use]
    pub fn peek_details(&self, key: RemoteKey) -> Option<Kept<MediaDetails>> {
        self.peek(&details_key(key))
    }

    /// The facts, tags and links of a work's page, with the tag the read
    /// was made under.
    pub fn facts_tagged(&self, key: RemoteKey) -> (Result<WorkFacts, Error>, ReadTag) {
        let ttl = work_ttl(self.kept_status(key));
        self.cached(
            &part_key(ReadKind::WorkFacts, key),
            |token, adult| self.tracker.media_facts(token, key.kind, key.id, adult),
            |_, now| now + ttl.as_secs(),
            |_| None,
        )
    }

    /// The facts kept on disk for `key`; never a request.
    #[must_use]
    pub fn peek_facts(&self, key: RemoteKey) -> Option<Kept<WorkFacts>> {
        self.peek(&part_key(ReadKind::WorkFacts, key))
    }

    /// One page of a work's characters, with the tag the read was made
    /// under.
    pub fn characters_tagged(
        &self,
        key: RemoteKey,
        page: PageRequest,
    ) -> (Result<Credits<CharacterCredit>, Error>, ReadTag) {
        self.cached(
            &credits_key(ReadKind::Characters, key, page),
            |token, _| self.tracker.characters(token, key.kind, key.id, page),
            |_, now| now + kept::ttl::CREDITS.as_secs(),
            |_| None,
        )
    }

    /// The page of characters kept on disk; never a request.
    #[must_use]
    pub fn peek_characters(
        &self,
        key: RemoteKey,
        page: PageRequest,
    ) -> Option<Kept<Credits<CharacterCredit>>> {
        self.peek(&credits_key(ReadKind::Characters, key, page))
    }

    /// One page of a work's staff, with the tag the read was made under.
    pub fn staff_tagged(
        &self,
        key: RemoteKey,
        page: PageRequest,
    ) -> (Result<Credits<StaffCredit>, Error>, ReadTag) {
        self.cached(
            &credits_key(ReadKind::Staff, key, page),
            |token, _| self.tracker.staff(token, key.kind, key.id, page),
            |_, now| now + kept::ttl::CREDITS.as_secs(),
            |_| None,
        )
    }

    /// The page of staff kept on disk; never a request.
    #[must_use]
    pub fn peek_staff(
        &self,
        key: RemoteKey,
        page: PageRequest,
    ) -> Option<Kept<Credits<StaffCredit>>> {
        self.peek(&credits_key(ReadKind::Staff, key, page))
    }

    /// What the tracker knows of an anime's episodes, with the tag the
    /// read was made under.
    pub fn episodes_tagged(&self, key: RemoteKey) -> (Result<Vec<EpisodeInfo>, Error>, ReadTag) {
        let ttl = work_ttl(self.kept_status(key));
        self.cached(
            &part_key(ReadKind::Episodes, key),
            |token, _| self.tracker.episodes(token, key.id),
            |e, now| episodes_fresh_until(e, now, ttl),
            |_| None,
        )
    }

    /// The episodes kept on disk for `key`; never a request.
    #[must_use]
    pub fn peek_episodes(&self, key: RemoteKey) -> Option<Kept<Vec<EpisodeInfo>>> {
        self.peek(&part_key(ReadKind::Episodes, key))
    }

    /// The season chain of the anime `id` ([`tracker::Tracker::season_chain`]),
    /// kept on disk as a work's page is, so "Find episodes" places
    /// releases on it offline too.
    ///
    /// # Errors
    ///
    /// The tracker's.
    pub fn season_chain(&self, id: RemoteId) -> Result<tracker::SeasonChain, Error> {
        let key = RemoteKey {
            kind: MediaKind::Anime,
            id,
        };
        let ttl = work_ttl(self.kept_status(key));
        self.cached(
            &part_key(ReadKind::SeasonChain, key),
            |token, adult| self.tracker.season_chain(token, id, adult),
            |_, now| now.saturating_add(ttl.as_secs()),
            |_| None,
        )
        .0
    }

    /// The first page of a text search of one kind.
    ///
    /// # Errors
    ///
    /// The tracker's.
    pub fn search(&self, kind: MediaKind, text: &str) -> Result<ResultPage<MediaCard>, Error> {
        self.search_tagged(kind, text).0
    }

    /// [`Catalog::search`], with the tag the read was made under, so the
    /// answer can be dropped if the session changed before it arrives.
    pub fn search_tagged(
        &self,
        kind: MediaKind,
        text: &str,
    ) -> (Result<ResultPage<MediaCard>, Error>, ReadTag) {
        // Always the tracker: a search is never served from the disk.
        let (result, tag) = self.read(ReadKind::Search, |token, adult| {
            self.tracker.search_page(
                token,
                &SearchQuery {
                    kind,
                    text: text.to_owned(),
                    adult,
                    page: PageRequest::first(SEARCH_PER_PAGE),
                },
            )
        });
        if let Ok(page) = &result {
            self.expire_changed(&page.items, tag);
        }
        (result, tag)
    }

    /// Makes stale the kept page of every work whose card in `cards`
    /// (read just now, under `tag`) differs from the page's: the next
    /// time the page is shown, it is read again.
    fn expire_changed(&self, cards: &[MediaCard], tag: ReadTag) {
        let now = self.now_secs();
        for card in cards {
            let key = details_key(RemoteKey {
                kind: card.media.kind,
                id: card.media.id,
            })
            .stored(tag);
            if let Some(k) = self.disk.get::<MediaDetails>(&key, now)
                && k.value.card != *card
            {
                self.disk.expire(&key);
            }
        }
    }

    /// One page of a Discover list, with the tag it was read under, so
    /// the caller can hold the answer to it.
    ///
    /// The result is the tracker's: [`Error::Invalid`] for filters that
    /// do not fit together, [`Error::Unsupported`] and the transient ones.
    pub fn browse(
        &self,
        kind: MediaKind,
        list: DiscoverList,
        filters: &DiscoverFilters,
        page: PageRequest,
    ) -> (Result<ResultPage<MediaCard>, Error>, ReadTag) {
        self.browse_kinds(Some(kind), list, filters, page)
    }

    /// [`Catalog::browse`] over anime and manga at once: one read, one
    /// list in the list's order, each card saying its kind. A format or
    /// a season narrows it to that format's kind, or to anime.
    pub fn browse_mixed(
        &self,
        list: DiscoverList,
        filters: &DiscoverFilters,
        page: PageRequest,
    ) -> (Result<ResultPage<MediaCard>, Error>, ReadTag) {
        self.browse_kinds(None, list, filters, page)
    }

    fn browse_kinds(
        &self,
        kind: Option<MediaKind>,
        list: DiscoverList,
        filters: &DiscoverFilters,
        page: PageRequest,
    ) -> (Result<ResultPage<MediaCard>, Error>, ReadTag) {
        let read = |token: Option<&AccessToken>, adult| {
            let mut filters = filters.clone();
            // Read anonymously (a refused token), there are no lists to
            // look in: the list filter goes, rather than fail the read.
            if token.is_none() {
                filters.on_list = None;
            }
            self.tracker.browse(
                token,
                &BrowseQuery {
                    kind,
                    list,
                    filters,
                    adult,
                    page,
                },
            )
        };
        // A text search is always the tracker's answer now, and a list
        // narrowed to the user's lists (or away from them) says what is
        // in them: neither is read from the disk nor written to it.
        if filters.search.is_some() || filters.on_list.is_some() {
            let counted = if filters.search.is_some() {
                ReadKind::Search
            } else {
                ReadKind::DiscoverList
            };
            let (result, tag) = self.read(counted, read);
            if let Ok(found) = &result {
                self.expire_changed(&found.items, tag);
            }
            return (result, tag);
        }
        let key = browse_key(kind, list, filters, page);
        let ttl = key.kind().ttl().unwrap_or(kept::ttl::DISCOVER_LIST);
        self.cached(&key, read, |_, now| now + ttl.as_secs(), |_| None)
    }

    /// The page of a Discover list kept on disk ([`Catalog::browse`],
    /// or with no `kind` [`Catalog::browse_mixed`]); never a request.
    #[must_use]
    pub fn peek_browse(
        &self,
        kind: Option<MediaKind>,
        list: DiscoverList,
        filters: &DiscoverFilters,
        page: PageRequest,
    ) -> Option<Kept<ResultPage<MediaCard>>> {
        if filters.search.is_some() || filters.on_list.is_some() {
            return None;
        }
        self.peek(&browse_key(kind, list, filters, page))
    }

    /// One page of a studio's works, by id, with the tag it was read
    /// under: what a Discover list of the studio is narrowed to. A read
    /// of its own, apart from the lists it narrows.
    pub fn studio_media(
        &self,
        studio: StudioId,
        page: PageRequest,
    ) -> (Result<ResultPage<RemoteId>, Error>, ReadTag) {
        self.read(ReadKind::StudioMedia, |token, _| {
            self.tracker.studio_media(token, studio, page)
        })
    }

    /// The works of `studio` a run collected to the end, kept on disk for
    /// the session now, fresh or not; never a request. What a Discover
    /// list of the studio is narrowed to, whatever its other filters.
    #[must_use]
    pub fn peek_studio_works(&self, studio: StudioId) -> Option<Kept<Vec<RemoteId>>> {
        self.peek(&studio_works_key(studio))
    }

    /// Keeps the works of `studio` collected to the end, for
    /// [`kept::ttl::STUDIO_MEDIA`], so the next run need not read its
    /// pages again (a large studio takes a hundred). Blocking.
    pub fn keep_studio_works(&self, studio: StudioId, ids: &[RemoteId]) {
        let now = self.now_secs();
        let tag = self.tag();
        let owner = kept::owner_of(tag);
        self.disk.put(
            &studio_works_key(studio).stored(tag),
            &ids,
            kept::PutMeta {
                now,
                fresh_until: now + kept::ttl::STUDIO_MEDIA.as_secs(),
                version: None,
                owner: owner.as_deref(),
                generation: self.disk.generation(),
            },
        );
    }

    /// The genres a Discover list can be narrowed by.
    ///
    /// # Errors
    ///
    /// The tracker's.
    pub fn genres(&self) -> Result<Vec<Genre>, Error> {
        self.cached(
            &CacheKey::new(ReadKind::Genres),
            |_, _| self.tracker.genres(),
            |_, now| now + kept::ttl::FILTER_NAMES.as_secs(),
            |_| None,
        )
        .0
    }

    /// Checks the connection with one small read, never served from the
    /// disk; the read reports whether the tracker answered.
    pub fn probe(&self) {
        let _ = self.read(ReadKind::Probe, |_, _| self.tracker.genres());
    }

    /// The tags a Discover list can be narrowed by, adult ones marked.
    ///
    /// # Errors
    ///
    /// The tracker's.
    pub fn tags(&self) -> Result<Vec<Tag>, Error> {
        self.cached(
            &CacheKey::new(ReadKind::Tags),
            |_, _| self.tracker.tags(),
            |_, now| now + kept::ttl::FILTER_NAMES.as_secs(),
            |_| None,
        )
        .0
    }

    /// Every episode airing in `range` for `scope`, reading page after
    /// page, at most [`MAX_AIRING_PAGES`].
    ///
    /// # Errors
    ///
    /// The tracker's, for the first page that fails.
    pub fn airing_episodes(
        &self,
        scope: &AiringScope,
        range: TimeRange,
    ) -> Result<Vec<AiringEpisode>, Error> {
        self.airing_fetch(scope, range).0.map(|f| f.episodes)
    }

    /// [`Catalog::airing_episodes`], saying whether the read was complete
    /// and which tag it was made under.
    pub fn airing_fetch(
        &self,
        scope: &AiringScope,
        range: TimeRange,
    ) -> (Result<AiringFetch, Error>, ReadTag) {
        let (result, tag, _) = self.airing_fetch_until(scope, range);
        (result, tag)
    }

    /// [`Catalog::airing_fetch`], saying until when (Unix seconds) the
    /// answer may be shown without asking again.
    pub fn airing_fetch_until(
        &self,
        scope: &AiringScope,
        range: TimeRange,
    ) -> (Result<AiringFetch, Error>, ReadTag, u64) {
        let capped = matches!(scope, AiringScope::Media(_));
        self.cached_until(
            &airing_key(scope, range),
            |token, adult| self.read_airing(scope, range, token, adult),
            |f, now| kept::airing_fresh_until(&f.episodes, now, capped),
            |_| None,
        )
    }

    /// The airing read kept on disk for `scope` and `range`, fresh or
    /// not; never a request.
    #[must_use]
    pub fn peek_airing(&self, scope: &AiringScope, range: TimeRange) -> Option<Kept<AiringFetch>> {
        self.peek(&airing_key(scope, range))
    }

    /// The bytes the airing read kept for `scope` and `range` takes, if
    /// kept: to tell whether reading it would hold a frame up.
    #[must_use]
    pub fn airing_kept_size(&self, scope: &AiringScope, range: TimeRange) -> Option<u64> {
        self.disk
            .size_of(&airing_key(scope, range).stored(self.tag()))
    }

    fn read_airing(
        &self,
        scope: &AiringScope,
        range: TimeRange,
        token: Option<&AccessToken>,
        adult: AdultContent,
    ) -> Result<AiringFetch, Error> {
        let mut page = PageRequest::first(AIRING_PER_PAGE);
        let mut all = Vec::new();
        let complete = loop {
            let got = self.tracker.airing(
                token,
                &AiringQuery {
                    range,
                    scope: scope.clone(),
                    adult,
                    page,
                },
            )?;
            all.extend(got.items);
            if !got.has_next {
                break true;
            }
            if page.page >= MAX_AIRING_PAGES {
                tracing::info!("the airing schedule was cut at {MAX_AIRING_PAGES} pages");
                break false;
            }
            page = page.next();
            self.requests.add(ReadKind::Airing);
        };
        Ok(AiringFetch {
            episodes: all,
            complete,
        })
    }

    /// Checks the pages kept on disk for `keys` that are no longer fresh,
    /// with one request per [`tracker::MAX_VERSION_IDS`] works rather
    /// than one each: a page the tracker has not changed since is fresh
    /// again without being read, the others are read again. Pages that
    /// are fresh, or not kept, are left alone, and so is everything once
    /// a request fails. Blocking.
    pub fn revalidate_details(&self, keys: &[RemoteKey]) -> Revalidated {
        let mut done = Revalidated::default();
        let now = self.now_secs();
        let tag = self.tag();
        let mut stale: std::collections::BTreeMap<MediaKind, Vec<(RemoteKey, Kept<MediaDetails>)>> =
            std::collections::BTreeMap::new();
        for key in keys {
            if let Some(k) = self.peek_details(*key).filter(|k| !k.fresh) {
                stale.entry(key.kind).or_default().push((*key, k));
            }
        }
        for (kind, pages) in stale {
            for chunk in pages.chunks(usize::from(tracker::MAX_VERSION_IDS)) {
                let ids: Vec<tracker::RemoteId> = chunk.iter().map(|(k, _)| k.id).collect();
                if done.version_requests + done.refetched > 0 {
                    std::thread::sleep(self.pace);
                }
                done.version_requests += 1;
                let (versions, used) = self.read(ReadKind::Versions, |token, _| {
                    self.tracker.media_versions(token, kind, &ids)
                });
                let Ok(versions) = versions else {
                    return done;
                };
                if used != tag {
                    return done;
                }
                for (key, page) in chunk {
                    done.checked += 1;
                    let now_version = versions
                        .iter()
                        .find(|(id, _)| *id == key.id)
                        .map(|(_, v)| *v);
                    // An episode aired since: the tracker may not count it
                    // as a change, so the page is read again whatever.
                    let aired = page
                        .value
                        .card
                        .next_airing
                        .is_some_and(|n| n.airing_at <= now);
                    match now_version {
                        Some(v) if Some(v) == page.version && !aired => {
                            let until = details_fresh_until(&page.value, now);
                            self.disk
                                .refresh(&details_key(*key).stored(tag), until, Some(v));
                            done.unchanged += 1;
                        }
                        Some(_) if done.refetched >= MAX_REFETCH_PER_PASS => done.deferred += 1,
                        Some(_) => {
                            std::thread::sleep(self.pace);
                            let _ = self.details_tagged(*key);
                            done.refetched += 1;
                        }
                        // Gone, hidden or undated: read when shown.
                        None => {}
                    }
                }
            }
        }
        done
    }
}

/// The key of a work's page.
fn details_key(key: RemoteKey) -> CacheKey {
    part_key(ReadKind::WorkPage, key)
}

/// The key of one read about one work.
fn part_key(kind: ReadKind, key: RemoteKey) -> CacheKey {
    CacheKey::new(kind)
        .var("kind", &key.kind)
        .var("id", &key.id.0)
}

fn credits_key(kind: ReadKind, key: RemoteKey, page: PageRequest) -> CacheKey {
    part_key(kind, key).var("page", &page)
}

pub(super) fn browse_key(
    kind: Option<MediaKind>,
    list: DiscoverList,
    filters: &DiscoverFilters,
    page: PageRequest,
) -> CacheKey {
    let read = if list == DiscoverList::Trending {
        ReadKind::Trending
    } else {
        ReadKind::DiscoverList
    };
    // Up to two thousand ids (a studio's works) would make a key of
    // kilobytes: they go in as a digest of the set.
    let mut filters = filters.clone();
    let ids = filters.ids.take();
    let key = CacheKey::new(read)
        .var("kind", &kind)
        .var("list", &list)
        .var("filters", &filters)
        .var("page", &page);
    match ids {
        Some(ids) => key.var("ids", &ids_digest(&ids)),
        None => key,
    }
}

/// A digest of a set of work ids: the same for the same set in any order.
fn ids_digest(ids: &[RemoteId]) -> String {
    use sha2::{Digest as _, Sha256};
    let set: std::collections::BTreeSet<u64> = ids.iter().map(|id| id.0).collect();
    let mut hash = Sha256::new();
    for id in set {
        hash.update(id.to_be_bytes());
    }
    hash.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// The key of a studio's works collected to the end.
fn studio_works_key(studio: StudioId) -> CacheKey {
    CacheKey::new(ReadKind::StudioMedia).var("studio", &studio)
}

fn airing_key(scope: &AiringScope, range: TimeRange) -> CacheKey {
    let key = CacheKey::new(ReadKind::Airing).var("range", &range);
    match scope {
        AiringScope::All => key.var("scope", &"all"),
        AiringScope::Media(ids) => key.set("media", ids.iter().map(|id| id.0)),
    }
}

/// A lock that a panicking reader cannot poison for the rest.
pub(super) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use tracker::{UserId, Viewer, fake::FakeTracker};

    use super::*;
    use crate::services::{
        fake_catalog::CatalogFake,
        session::{Fixed, SharedSession},
        sync::{Engine, tests as fixtures},
    };

    pub(crate) fn session(display_adult: Option<bool>) -> Session {
        session_of(7, display_adult)
    }

    /// A session of the account `id`.
    pub(crate) fn session_of(id: u64, display_adult: Option<bool>) -> Session {
        Session {
            token: fixtures::token(),
            viewer: Viewer {
                id: UserId(id),
                name: "example-reader".into(),
                display_adult,
                title_language: None,
                avatar: None,
            },
        }
    }

    pub(crate) fn catalog(fake: &Arc<CatalogFake>, session: Option<Session>) -> Arc<Catalog> {
        let shared = SharedSession::default();
        shared.set(session);
        Arc::new(Catalog::new(
            fake.clone(),
            shared,
            inline_runner(),
            Arc::new(|| {}),
        ))
    }

    #[test]
    fn every_read_tells_the_shared_connection_state() {
        use crate::services::activity::{Connectivity, Network};
        let fake = Arc::new(CatalogFake::new());
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let net = Arc::new(Connectivity::default());
        let shared = SharedSession::default();
        let catalog = Catalog::new(fake.clone(), shared, inline_runner(), Arc::new(|| {}))
            .reporting_to(Arc::clone(&net));
        fake.fail_next(Error::Transport("offline".into()));
        assert!(catalog.details(key).is_err());
        assert_eq!(net.get(), Network::Offline, "a screen that failed offline");
        catalog.details(key).unwrap();
        assert_eq!(net.get(), Network::Online, "and the next read that works");
        fake.fail_next(Error::Transport("offline".into()));
        assert!(catalog.genres().is_err());
        assert_eq!(net.get(), Network::Offline, "genres too");
    }

    #[test]
    fn adult_works_are_shown_only_when_the_account_says_yes() {
        assert_eq!(
            adult_content(Some(&session(Some(true)))),
            AdultContent::Include
        );
        assert_eq!(
            adult_content(Some(&session(Some(false)))),
            AdultContent::Exclude
        );
        assert_eq!(adult_content(Some(&session(None))), AdultContent::Exclude);
        assert_eq!(adult_content(None), AdultContent::Exclude, "signed out");
    }

    #[test]
    fn every_read_carries_the_policy_and_the_token() {
        let fake = Arc::new(CatalogFake::new());
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let open = catalog(&fake, Some(session(Some(true))));
        open.details(key).unwrap();
        open.search(MediaKind::Anime, "kite").unwrap();
        open.airing_episodes(
            &AiringScope::All,
            TimeRange {
                start: 0,
                end: 1000,
            },
        )
        .unwrap();
        let calls = fake.calls();
        assert_eq!(calls.len(), 3);
        assert!(
            calls
                .iter()
                .all(|c| c.adult == AdultContent::Include && c.token)
        );

        let closed = catalog(&fake, None);
        closed.details(key).unwrap();
        let last = fake.calls().pop().unwrap();
        assert_eq!(last.adult, AdultContent::Exclude);
        assert!(!last.token, "signed out reads go anonymously");
    }

    #[test]
    fn a_refused_token_is_retried_anonymously_and_fail_closed() {
        let fake = Arc::new(CatalogFake::new());
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        fake.fail_next(Error::Unauthorized);
        let c = catalog(&fake, Some(session(Some(true))));
        c.details(key).unwrap();
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].adult, AdultContent::Exclude);
        assert!(!calls[1].token);
    }

    #[test]
    fn a_refused_token_reads_again_without_the_list_filter() {
        let fake = Arc::new(CatalogFake::new());
        fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        fake.fail_next(Error::Unauthorized);
        let c = catalog(&fake, Some(session(Some(true))));
        let filters = DiscoverFilters {
            on_list: Some(false),
            ..DiscoverFilters::default()
        };
        let (got, tag) = c.browse(
            MediaKind::Anime,
            DiscoverList::Browse,
            &filters,
            PageRequest::first(10),
        );
        assert!(got.is_ok());
        assert_eq!(tag, ReadTag::anonymous());
        let sent: Vec<_> = fake.browses().iter().map(|q| q.filters.on_list).collect();
        assert_eq!(sent.last(), Some(&None), "anonymous: no lists to look in");
    }

    #[test]
    fn a_mixed_browse_reads_both_kinds_at_once() {
        let fake = Arc::new(CatalogFake::new());
        fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        fake.put_work(MediaKind::Manga, 2, "Paper Lantern", false);
        let c = catalog(&fake, None);
        let (page, filters) = (PageRequest::first(10), DiscoverFilters::default());
        let (got, _) = c.browse_mixed(DiscoverList::Trending, &filters, page);
        let kinds: Vec<_> = got.unwrap().items.iter().map(|w| w.media.kind).collect();
        assert_eq!(kinds, [MediaKind::Anime, MediaKind::Manga]);
        let (got, _) = c.browse(MediaKind::Manga, DiscoverList::Trending, &filters, page);
        assert_eq!(got.unwrap().items.len(), 1);
        let kinds: Vec<_> = fake.browses().iter().map(|q| q.kind).collect();
        assert_eq!(kinds, [None, Some(MediaKind::Manga)], "one read each");
    }

    #[test]
    fn discover_reads_carry_the_policy_and_say_which_tag_they_used() {
        let fake = Arc::new(CatalogFake::new());
        fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        fake.put_work(MediaKind::Anime, 2, "Night Garden", true);
        fake.set_genres(&[("Drama", false)]);
        let page = PageRequest::first(10);
        let filters = DiscoverFilters::default();
        let browse = |c: &Catalog| {
            let (got, tag) = c.browse(MediaKind::Anime, DiscoverList::Trending, &filters, page);
            (got.unwrap().items.len(), tag)
        };

        let open = catalog(&fake, Some(session(Some(true))));
        assert_eq!(browse(&open), (2, open.tag()));
        assert_eq!(open.tag().adult, AdultContent::Include);
        let names: Vec<_> = open.genres().unwrap().into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Drama"]);

        let closed = catalog(&fake, None);
        assert_eq!(browse(&closed), (1, ReadTag::anonymous()));

        // A refused token reads again anonymously, and says so.
        fake.fail_next(Error::Unauthorized);
        assert_eq!(browse(&open), (1, ReadTag::anonymous()));
        let last = fake.browses().pop().unwrap();
        assert_eq!(last.adult, AdultContent::Exclude);
    }

    #[test]
    fn the_title_language_is_the_accounts_or_the_default() {
        assert_eq!(title_language(None), TitleLanguage::English);
        let mut s = session(None);
        assert_eq!(title_language(Some(&s)), TitleLanguage::English);
        s.viewer.title_language = Some(TitleLanguage::Native);
        assert_eq!(title_language(Some(&s)), TitleLanguage::Native);
        let shared = SharedSession::default();
        let catalog = Catalog::new(
            Arc::new(FakeTracker::new(s.viewer.clone())),
            shared.clone(),
            inline_runner(),
            Arc::new(|| {}),
        );
        assert_eq!(catalog.title_language(), TitleLanguage::English);
        shared.set(Some(s));
        assert_eq!(catalog.title_language(), TitleLanguage::Native);
        shared.set(None);
        assert_eq!(catalog.title_language(), TitleLanguage::English);
    }

    /// The worker publishes what the viewer said, and nothing when the
    /// viewer could not be read.
    #[test]
    fn the_policy_follows_the_session_the_sync_worker_opened() {
        let policy = |viewer: Result<Option<bool>, Error>, token: bool| {
            let f = fixtures::fixture();
            let fake = Arc::new(FakeTracker::new(Viewer {
                id: UserId(7),
                name: "example-reader".into(),
                display_adult: viewer.as_ref().ok().copied().flatten(),
                title_language: None,
                avatar: None,
            }));
            if let Err(e) = viewer {
                fake.fail_next(e);
            }
            let tokens = Fixed(token.then(fixtures::token));
            let mut engine =
                Engine::new(f.store.clone(), fake.clone(), Box::new(tokens), f.backups);
            let shared = SharedSession::default();
            engine.share_session(shared.clone());
            engine.cycle(SystemTime::now());
            adult_content(shared.get(SystemTime::now()).as_ref())
        };
        assert_eq!(policy(Ok(Some(true)), true), AdultContent::Include);
        assert_eq!(policy(Ok(Some(false)), true), AdultContent::Exclude);
        assert_eq!(policy(Ok(None), true), AdultContent::Exclude, "missing");
        assert_eq!(
            policy(Err(Error::Transport("offline".into())), true),
            AdultContent::Exclude,
            "error"
        );
        assert_eq!(
            policy(Ok(Some(true)), false),
            AdultContent::Exclude,
            "signed out"
        );
    }
}
