// SPDX-FileCopyrightText: 2026 The Teno contributors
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
//! Calls block. The screens make them off the UI thread; the airing cache
//! ([`super::airing`]) runs its fetches on the [`Runner`] it is given.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};

use tracker::{
    AccessToken, AdultContent, AiringEpisode, AiringQuery, AiringScope, BrowseQuery,
    CharacterCredit, Credits, DiscoverFilters, DiscoverList, EpisodeInfo, Error, Genre, MediaCard,
    MediaDetails, MediaKind, PageRequest, RemoteId, ResultPage, SearchQuery, StaffCredit, StudioId,
    Tag, TimeRange, TitleLanguage, Tracker, UserId, WorkFacts, sync::WorkKey as RemoteKey,
};

use super::{
    activity::{Connectivity, Reach},
    airing::{AiringCache, CacheTimes},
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
        }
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
        read: impl Fn(Option<&AccessToken>, AdultContent) -> Result<T, Error>,
    ) -> (Result<T, Error>, ReadTag) {
        let session = self.session.get(SystemTime::now());
        let tag = ReadTag::of(session.as_ref());
        let (result, tag) = match read(session.as_ref().map(|s| &s.token), tag.adult) {
            Err(e) if e.needs_login() && session.is_some() => {
                let anonymous = ReadTag::anonymous();
                (read(None, anonymous.adult), anonymous)
            }
            other => (other, tag),
        };
        self.connectivity.report(Reach::of(&result));
        (result, tag)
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
        self.read(|token, adult| self.tracker.media_details(token, key.kind, key.id, adult))
    }

    /// The facts, tags and links of a work's page, with the tag the read
    /// was made under.
    pub fn facts_tagged(&self, key: RemoteKey) -> (Result<WorkFacts, Error>, ReadTag) {
        self.read(|token, adult| self.tracker.media_facts(token, key.kind, key.id, adult))
    }

    /// One page of a work's characters, with the tag the read was made
    /// under.
    pub fn characters_tagged(
        &self,
        key: RemoteKey,
        page: PageRequest,
    ) -> (Result<Credits<CharacterCredit>, Error>, ReadTag) {
        self.read(|token, _| self.tracker.characters(token, key.kind, key.id, page))
    }

    /// One page of a work's staff, with the tag the read was made under.
    pub fn staff_tagged(
        &self,
        key: RemoteKey,
        page: PageRequest,
    ) -> (Result<Credits<StaffCredit>, Error>, ReadTag) {
        self.read(|token, _| self.tracker.staff(token, key.kind, key.id, page))
    }

    /// What the tracker knows of an anime's episodes, with the tag the
    /// read was made under.
    pub fn episodes_tagged(&self, key: RemoteKey) -> (Result<Vec<EpisodeInfo>, Error>, ReadTag) {
        self.read(|token, _| self.tracker.episodes(token, key.id))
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
        self.read(|token, adult| {
            self.tracker.search_page(
                token,
                &SearchQuery {
                    kind,
                    text: text.to_owned(),
                    adult,
                    page: PageRequest::first(SEARCH_PER_PAGE),
                },
            )
        })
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
        self.read(|token, adult| {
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
        })
    }

    /// One page of a studio's works, by id, with the tag it was read
    /// under: what a Discover list of the studio is narrowed to. A read
    /// of its own, apart from the lists it narrows.
    pub fn studio_media(
        &self,
        studio: StudioId,
        page: PageRequest,
    ) -> (Result<ResultPage<RemoteId>, Error>, ReadTag) {
        self.read(|token, _| self.tracker.studio_media(token, studio, page))
    }

    /// The genres a Discover list can be narrowed by.
    ///
    /// # Errors
    ///
    /// The tracker's.
    pub fn genres(&self) -> Result<Vec<Genre>, Error> {
        let result = self.tracker.genres();
        self.connectivity.report(Reach::of(&result));
        result
    }

    /// The tags a Discover list can be narrowed by, adult ones marked.
    ///
    /// # Errors
    ///
    /// The tracker's.
    pub fn tags(&self) -> Result<Vec<Tag>, Error> {
        let result = self.tracker.tags();
        self.connectivity.report(Reach::of(&result));
        result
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
        self.read(|token, adult| {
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
            };
            Ok(AiringFetch {
                episodes: all,
                complete,
            })
        })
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
