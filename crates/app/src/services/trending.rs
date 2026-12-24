// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What is trending on the tracker now, anime and manga together, read
//! once and shared by every screen that shows it.
//!
//! One [`Trending`] entity is owned by the app root and handed to the
//! screens. A screen calls [`Trending::want`] while it is seen; the
//! first call reads, later ones find the answer kept. Screens observe
//! the entity: it notifies when a read starts or ends, and when a change
//! of account or adult policy drops what was read. Nothing is read on
//! its own: a hidden screen never causes a read.
//!
//! It is one read of the tracker's mixed trending list: anime and manga
//! in one ranking, each card saying its medium. Every answer is filtered
//! by the stricter of the policy it was read with and the current one,
//! and [`Trending::cards`] filters again with the policy now,
//! fail-closed.
//!
//! The list is ranked as a medium's own trending list is, so the works
//! of one medium in it, in order, are the top of that medium's list:
//! Discover's trending view starts from them ([`Trending::shared`]) and
//! reads its own pages only past them.
//!
//! A failed read is not tried again before [`RETRY`], however often it
//! is wanted.
//!
//! The first time it is wanted, the list the last run kept on disk is
//! there at once ([`super::catalog::Catalog::peek_browse`]); it is read
//! again only once stale. What is kept is read again when wanted after
//! [`super::catalog_cache::ttl::TRENDING`].

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{Context, Entity, Task};
use tracker::{DiscoverFilters, DiscoverList, MediaCard, MediaKind, PageRequest, RemoteId};

use super::{
    Services,
    catalog::ReadTag,
    discover::{self, Failure, MAX_PAGES, PER_PAGE},
};

/// How long after a failed read it may be tried again: the catalogue's
/// back-off for airing reads, so every tracker read waits alike. The
/// list notifies when it is up, so a screen still showing it asks again.
pub const RETRY: Duration = super::airing::RETRY_AFTER;

/// How long what was read may start another list ([`Trending::shared`]):
/// the ranking moves slowly, so a list read a few minutes ago is still
/// the top of a medium's own; an older one is left alone and that list
/// reads itself.
pub const SHARE_FOR: Duration = Duration::from_mins(5);

/// What [`Trending::cards`] holds, as a screen draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendingState {
    /// No tracker: nothing can be read.
    Unavailable,
    /// Nothing yet: not asked for, or the read runs.
    Loading,
    /// Works to show.
    Ready,
    /// The tracker has nothing trending.
    Empty,
    /// The read failed. Tried again when wanted after [`RETRY`].
    Failed,
}

/// What was read, as [`Trending::shared`] hands it to another list.
#[derive(Debug, Clone, Copy)]
pub struct Shared<'a> {
    /// The account and policy it was read under.
    pub tag: ReadTag,
    /// The works, anime and manga, in the tracker's order.
    pub cards: &'a [MediaCard],
    /// The works of each medium the policy left out.
    pub hidden: &'a HashMap<MediaKind, HashSet<RemoteId>>,
}

/// The shared trending list.
pub struct Trending {
    services: Entity<Services>,
    /// The account and policy what is kept was read under.
    tag: ReadTag,
    /// The read under way, if any, and its generation.
    read: Option<(u64, Task<()>)>,
    generation: u64,
    /// The works kept, in the tracker's order, without repeats.
    cards: Vec<MediaCard>,
    ids: HashSet<RemoteId>,
    hidden: HashMap<MediaKind, HashSet<RemoteId>>,
    /// When the works kept were read, for [`SHARE_FOR`].
    read_at: Option<Instant>,
    /// The page to read while nothing is kept; `None` once one kept
    /// something or the list ran out.
    next: Option<PageRequest>,
    failure: Option<Failure>,
    /// When the read last failed, for the back-off.
    failed_at: Option<Instant>,
    /// Wakes the screens when the back-off is up.
    timer: Option<Task<()>>,
    /// When what is kept goes stale and is read again when wanted.
    stale_at: Option<Instant>,
    /// Whether the disk was looked at, under this tag.
    peeked: bool,
}

impl Trending {
    /// The list over `services`' catalogue. It reads nothing until a
    /// screen [wants](Trending::want) it.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&services, |this, _, _, cx| {
            // A session that opened or closed may change the policy.
            if this.sync_tag(cx) {
                cx.notify();
            }
        })
        .detach();
        let tag = Self::tag_of(&services, cx);
        Self {
            services,
            tag,
            read: None,
            generation: 0,
            cards: Vec::new(),
            ids: HashSet::new(),
            hidden: HashMap::new(),
            read_at: None,
            next: Some(PageRequest::first(PER_PAGE)),
            failure: None,
            failed_at: None,
            timer: None,
            stale_at: None,
            peeked: false,
        }
    }

    fn tag_of(services: &Entity<Services>, cx: &gpui::App) -> ReadTag {
        services
            .read(cx)
            .catalog()
            .map_or_else(ReadTag::anonymous, |c| c.tag())
    }

    /// Drops what was read under another account or policy. Returns
    /// whether it did.
    fn sync_tag(&mut self, cx: &mut Context<Self>) -> bool {
        let tag = Self::tag_of(&self.services, cx);
        if tag == self.tag {
            return false;
        }
        // A read under the old tag is dropped with its task, and its
        // generation no longer matches.
        *self = Self {
            services: self.services.clone(),
            tag,
            read: None,
            generation: self.generation + 1,
            cards: Vec::new(),
            ids: HashSet::new(),
            hidden: HashMap::new(),
            read_at: None,
            next: Some(PageRequest::first(PER_PAGE)),
            failure: None,
            failed_at: None,
            timer: None,
            stale_at: None,
            peeked: false,
        };
        true
    }

    /// Reads what is not there yet: called by a screen while it shows
    /// the list. Cheap when it is read or being read; a failed read is
    /// tried again only after [`RETRY`].
    pub fn want(&mut self, cx: &mut Context<Self>) {
        self.sync_tag(cx);
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        if self.read.is_some() {
            return;
        }
        let now = cx.background_executor().now();
        if !self.peeked && self.cards.is_empty() {
            self.peeked = true;
            let first = PageRequest::first(PER_PAGE);
            let filters = DiscoverFilters::default();
            if let Some(k) = catalog.peek_browse(None, DiscoverList::Trending, &filters, first) {
                let left = k.fresh_until.saturating_sub(catalog.now_secs());
                let tag = self.tag;
                self.absorb(k.value, tag, first, now);
                self.stale_at = Some(now + Duration::from_secs(left));
                cx.notify();
            }
        }
        // What is kept went stale: the first page again, replacing it.
        if !self.cards.is_empty()
            && self.failure.is_none()
            && self.stale_at.is_some_and(|at| now >= at)
        {
            self.next = Some(PageRequest::first(PER_PAGE));
        }
        if let Some(f) = self.failure {
            let now = cx.background_executor().now();
            let due = self
                .failed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= RETRY);
            if !(due && f.retryable()) {
                return;
            }
            self.failure = None;
        }
        if let Some(page) = self.next {
            self.run(page, cx);
            cx.notify();
        }
    }

    fn run(&mut self, page: PageRequest, cx: &mut Context<Self>) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        self.generation += 1;
        let generation = self.generation;
        // A blocking read: on the catalogue's own runner.
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.browse_mixed(
                DiscoverList::Trending,
                &DiscoverFilters::default(),
                page,
            ));
        }));
        let task = cx.spawn(async move |this, cx| {
            let answer = rx.recv().await.ok();
            let _ = this.update(cx, |this, cx| {
                if this.read.as_ref().is_none_or(|(g, _)| *g != generation) {
                    return;
                }
                this.read = None;
                let now = cx.background_executor().now();
                match answer {
                    None => {
                        tracing::warn!("a trending read ended without an answer");
                        this.fail(Failure::Other, now, cx);
                    }
                    Some((Err(e), _)) => {
                        tracing::info!("cannot read the trending list: {e}");
                        this.fail(Failure::of(&e), now, cx);
                    }
                    Some((Ok(answer), read_with)) => {
                        this.absorb(answer, read_with, page, now);
                        this.stale_at = Some(now + super::catalog_cache::ttl::TRENDING);
                        // A page the policy emptied: read the next.
                        if let Some(next) = this.next {
                            this.run(next, cx);
                        }
                    }
                }
                cx.notify();
            });
        });
        self.read = Some((generation, task));
    }

    /// Takes the page `page` of the list, read under `read_with`. The
    /// first page starts the list again.
    fn absorb(
        &mut self,
        answer: tracker::ResultPage<MediaCard>,
        read_with: ReadTag,
        page: PageRequest,
        now: Instant,
    ) {
        if page.page <= 1 {
            self.cards.clear();
            self.ids.clear();
            self.hidden.clear();
        }
        let adult = discover::stricter(self.tag.adult, read_with.adult);
        for card in answer.items {
            if !discover::allowed(&card, adult) {
                self.hidden
                    .entry(card.media.kind)
                    .or_default()
                    .insert(card.media.id);
            } else if self.ids.insert(card.media.id) {
                self.cards.push(card);
            }
        }
        self.next = Some(page)
            .filter(|p| self.cards.is_empty() && answer.has_next && p.page < MAX_PAGES)
            .map(PageRequest::next);
        if !self.cards.is_empty() {
            self.read_at = Some(now);
        }
    }

    fn fail(&mut self, failure: Failure, now: Instant, cx: &mut Context<Self>) {
        self.failure = Some(failure);
        self.failed_at = Some(now);
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RETRY).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// What the list holds now.
    #[must_use]
    pub fn state(&self, cx: &gpui::App) -> TrendingState {
        if self.services.read(cx).catalog().is_none() {
            TrendingState::Unavailable
        } else if !self.cards.is_empty() {
            TrendingState::Ready
        } else if self.read.is_some() {
            TrendingState::Loading
        } else if self.failure.is_some() {
            TrendingState::Failed
        } else if self.next.is_none() {
            TrendingState::Empty
        } else {
            TrendingState::Loading
        }
    }

    /// The trending works, anime and manga in the tracker's order, each
    /// card keeping its own medium. Only works the current policy allows.
    #[must_use]
    pub fn cards(&self, cx: &gpui::App) -> Vec<MediaCard> {
        let adult = Self::tag_of(&self.services, cx).adult;
        self.cards
            .iter()
            .filter(|c| discover::allowed(c, adult))
            .cloned()
            .collect()
    }

    /// What was read, for another list to start from at `now`: `None`
    /// until a read kept works, and once it is older than [`SHARE_FOR`].
    /// Whoever takes it checks the tag and filters by its own policy.
    #[must_use]
    pub fn shared(&self, now: Instant) -> Option<Shared<'_>> {
        let fresh = self
            .read_at
            .is_some_and(|at| now.saturating_duration_since(at) <= SHARE_FOR);
        (fresh && !self.cards.is_empty()).then_some(Shared {
            tag: self.tag,
            cards: &self.cards,
            hidden: &self.hidden,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use gpui::{AppContext as _, TestAppContext};
    use tracker::{Error, MediaKind as RKind};

    use super::*;
    use crate::services::{
        catalog::{Catalog, Job, Runner, inline_runner, tests::session},
        fake_catalog::{self, CatalogFake},
        session::SharedSession,
        worker::Event,
    };

    struct Fixture {
        fake: Arc<CatalogFake>,
        shared: SharedSession,
        services: Entity<Services>,
        trending: Entity<Trending>,
    }

    fn fixture(runner: Runner, cx: &mut TestAppContext) -> Fixture {
        let fake = fake_catalog::shared();
        let shared = SharedSession::default();
        let catalog = Arc::new(Catalog::new(
            fake.clone(),
            shared.clone(),
            runner,
            Arc::new(|| {}),
        ));
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(catalog));
        let trending = cx.new(|cx| Trending::new(services.clone(), cx));
        Fixture {
            fake,
            shared,
            services,
            trending,
        }
    }

    fn want(f: &Fixture, cx: &mut TestAppContext) {
        f.trending.update(cx, Trending::want);
        cx.run_until_parked();
    }

    fn ids(f: &Fixture, cx: &mut TestAppContext) -> Vec<u64> {
        f.trending.read_with(cx, |t, cx| {
            t.cards(cx).iter().map(|c| c.media.id.0).collect()
        })
    }

    #[gpui::test]
    fn nothing_is_read_until_wanted_and_then_once(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Manga, 10, "Ten", false);
        cx.run_until_parked();
        assert_eq!(f.fake.count("browse"), 0, "not wanted yet");
        for _ in 0..5 {
            want(&f, cx);
        }
        assert_eq!(f.fake.count("browse"), 1, "one read, once");
        let q = &f.fake.browses()[0];
        assert_eq!(q.kind, None, "anime and manga in one list");
        assert_eq!(q.list, DiscoverList::Trending);
        assert_eq!(ids(&f, cx), [1, 10]);
    }

    #[gpui::test]
    fn the_works_keep_the_trackers_order_and_their_medium(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        for (kind, id) in [
            (RKind::Anime, 1),
            (RKind::Manga, 10),
            (RKind::Anime, 2),
            (RKind::Anime, 3),
            (RKind::Manga, 11),
        ] {
            f.fake.put_work(kind, id, &format!("Work {id}"), false);
        }
        want(&f, cx);
        assert_eq!(ids(&f, cx), [1, 10, 2, 3, 11]);
        let kinds: Vec<RKind> = f.trending.read_with(cx, |t, cx| {
            t.cards(cx).iter().map(|c| c.media.kind).collect()
        });
        assert_eq!(kinds[1], RKind::Manga, "each card keeps its medium");
        assert_eq!(kinds[2], RKind::Anime);
    }

    #[gpui::test]
    fn a_change_of_account_or_policy_drops_the_list(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Anime, 2, "Adult", true);
        f.fake.leak_adult();
        want(&f, cx);
        assert_eq!(ids(&f, cx), [1], "adult works stay out signed out");
        let notified = Arc::new(Mutex::new(0));
        let seen = notified.clone();
        cx.update(|cx| {
            cx.observe(&f.trending, move |_, _| *seen.lock().unwrap() += 1)
                .detach();
        });
        // A session that allows adult works opens.
        f.shared.set(Some(session(Some(true))));
        f.services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        cx.run_until_parked();
        assert!(*notified.lock().unwrap() > 0, "screens are told");
        assert!(ids(&f, cx).is_empty(), "what was read is dropped");
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 2, "read again under the new tag");
        assert_eq!(ids(&f, cx), [1, 2]);
    }

    #[gpui::test]
    fn a_failed_read_waits_for_the_back_off(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.fail_next(Error::Transport("offline".into()));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 1);
        assert_eq!(state(&f, cx), TrendingState::Failed);
        want(&f, cx);
        cx.executor()
            .advance_clock(RETRY.saturating_sub(Duration::from_secs(1)));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 1, "not before the back-off");
        cx.executor().advance_clock(Duration::from_secs(1));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 2, "tried again");
        assert_eq!(state(&f, cx), TrendingState::Ready);
    }

    #[gpui::test]
    fn a_tracker_without_the_list_is_not_asked_again(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.fail_next(Error::Unsupported("no lists"));
        want(&f, cx);
        cx.executor().advance_clock(RETRY);
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 1);
        assert_eq!(state(&f, cx), TrendingState::Failed);
    }

    #[gpui::test]
    fn nothing_trending_is_empty(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        want(&f, cx);
        assert_eq!(state(&f, cx), TrendingState::Empty);
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 1, "an empty answer is kept");
    }

    #[gpui::test]
    fn the_list_says_loading_while_the_read_runs(cx: &mut TestAppContext) {
        let (f, jobs) = held(cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        want(&f, cx);
        assert_eq!(state(&f, cx), TrendingState::Loading);
        assert!(f.trending.read_with(cx, |t, cx| {
            t.shared(cx.background_executor().now()).is_none()
        }));
        run_jobs(&jobs, 1, cx);
        assert_eq!(state(&f, cx), TrendingState::Ready);
    }

    #[gpui::test]
    fn without_a_tracker_nothing_is_read(cx: &mut TestAppContext) {
        let services = cx.new(|_| Services::detached());
        let trending = cx.new(|cx| Trending::new(services.clone(), cx));
        trending.update(cx, Trending::want);
        assert_eq!(
            trending.read_with(cx, Trending::state),
            TrendingState::Unavailable
        );
    }

    fn held(cx: &mut TestAppContext) -> (Fixture, Arc<Mutex<Vec<Job>>>) {
        let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
        let queue = jobs.clone();
        let f = fixture(Arc::new(move |job| queue.lock().unwrap().push(job)), cx);
        (f, jobs)
    }

    fn run_jobs(jobs: &Arc<Mutex<Vec<Job>>>, n: usize, cx: &mut TestAppContext) {
        let ready: Vec<Job> = {
            let mut q = jobs.lock().unwrap();
            let n = n.min(q.len());
            q.drain(..n).collect()
        };
        for job in ready {
            job();
        }
        cx.run_until_parked();
    }

    fn state(f: &Fixture, cx: &mut TestAppContext) -> TrendingState {
        f.trending.read_with(cx, Trending::state)
    }

    #[gpui::test]
    fn a_first_page_the_policy_emptied_reads_the_next(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        // A full first page of adult works, which the fake leaves in.
        for id in 1..=u64::from(discover::PER_PAGE) {
            f.fake.put_work(RKind::Anime, id, "Adult", true);
        }
        f.fake.put_work(RKind::Manga, 999, "Allowed", false);
        f.fake.leak_adult();
        want(&f, cx);
        assert_eq!(ids(&f, cx), [999]);
        let pages: Vec<u32> = f.fake.browses().iter().map(|q| q.page.page).collect();
        assert_eq!(pages, [1, 2]);
        let hidden = f.trending.read_with(cx, |t, cx| {
            t.shared(cx.background_executor().now())
                .map(|s| s.hidden.get(&RKind::Anime).map(HashSet::len))
        });
        assert_eq!(hidden, Some(Some(usize::from(discover::PER_PAGE))));
    }

    #[gpui::test]
    fn a_change_of_account_mid_read_drops_the_old_answer(cx: &mut TestAppContext) {
        let (f, jobs) = held(cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        want(&f, cx);
        assert_eq!(jobs.lock().unwrap().len(), 1, "the read under way");
        f.shared.set(Some(session(Some(true))));
        f.services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        want(&f, cx);
        assert_eq!(
            jobs.lock().unwrap().len(),
            2,
            "read again for the new account"
        );
        // The old read answers first: dropped.
        run_jobs(&jobs, 1, cx);
        assert!(ids(&f, cx).is_empty(), "{:?}", ids(&f, cx));
        assert_eq!(state(&f, cx), TrendingState::Loading);
        run_jobs(&jobs, 1, cx);
        assert_eq!(ids(&f, cx), [1]);
        assert_eq!(state(&f, cx), TrendingState::Ready);
    }

    #[gpui::test]
    fn cards_hold_to_the_policy_now(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Anime, 2, "Adult", true);
        f.shared.set(Some(session(Some(true))));
        want(&f, cx);
        assert_eq!(ids(&f, cx), [1, 2]);
        // Signed out, before anything tells the list: the cards it hands
        // out already leave the adult work out.
        f.shared.set(None);
        assert_eq!(ids(&f, cx), [1]);
    }

    #[gpui::test]
    fn what_is_shared_carries_the_tag_it_was_read_under(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Manga, 10, "Ten", false);
        f.shared.set(Some(session(Some(true))));
        f.services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        want(&f, cx);
        let (tag, shared) = f.trending.read_with(cx, |t, cx| {
            let s = t.shared(cx.background_executor().now()).expect("read");
            (
                s.tag,
                s.cards.iter().map(|c| c.media.id.0).collect::<Vec<_>>(),
            )
        });
        let now = f
            .services
            .read_with(cx, |s, _| s.catalog().map(|c| c.tag()));
        assert_eq!(Some(tag), now);
        assert_eq!(shared, [1, 10], "both media, as read");
    }

    #[gpui::test]
    fn a_work_twice_in_the_answer_is_kept_once(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Manga, 10, "Ten", false);
        f.fake.put_work(RKind::Anime, 1, "One again", false);
        want(&f, cx);
        assert_eq!(ids(&f, cx), [1, 10]);
    }

    #[gpui::test]
    fn an_answer_read_under_a_stricter_policy_keeps_to_it(cx: &mut TestAppContext) {
        let (f, jobs) = held(cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Anime, 2, "Adult", true);
        f.fake.leak_adult();
        // The list asks under a session that allows adult works.
        f.shared.set(Some(session(Some(true))));
        f.services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        want(&f, cx);
        // The read itself runs once the account turned adult works off,
        // before anything told the list.
        f.shared.set(Some(session(Some(false))));
        run_jobs(&jobs, 1, cx);
        let kept: Vec<u64> = f.trending.read_with(cx, |t, cx| {
            let s = t.shared(cx.background_executor().now()).expect("read");
            s.cards.iter().map(|c| c.media.id.0).collect()
        });
        assert_eq!(kept, [1], "the stricter of the two policies");
        let hidden = f.trending.read_with(cx, |t, cx| {
            t.shared(cx.background_executor().now())
                .and_then(|s| s.hidden.get(&RKind::Anime).map(HashSet::len))
        });
        assert_eq!(hidden, Some(1));
    }

    #[gpui::test]
    fn the_screens_are_woken_when_a_retry_is_due(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.fail_next(Error::Transport("offline".into()));
        want(&f, cx);
        let notified = Arc::new(Mutex::new(0));
        let seen = notified.clone();
        cx.update(|cx| {
            cx.observe(&f.trending, move |_, _| *seen.lock().unwrap() += 1)
                .detach();
        });
        cx.executor()
            .advance_clock(RETRY.saturating_sub(Duration::from_secs(1)));
        cx.run_until_parked();
        assert_eq!(*notified.lock().unwrap(), 0);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(*notified.lock().unwrap(), 1);
    }

    #[test]
    fn every_read_backs_off_alike() {
        assert_eq!(
            RETRY,
            crate::services::airing::CacheTimes::default().retry_after
        );
    }

    #[gpui::test]
    fn what_is_kept_is_read_again_after_its_time_to_live(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        want(&f, cx);
        f.fake.put_work(RKind::Anime, 2, "Two", false);
        cx.executor().advance_clock(Duration::from_mins(14));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 1, "still fresh");
        cx.executor().advance_clock(Duration::from_mins(2));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 2);
        assert_eq!(ids(&f, cx), [1, 2], "the new list, not added to the old");
    }

    #[gpui::test]
    fn the_list_the_last_run_kept_is_there_before_any_read(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "One", false);
        fake.put_work(RKind::Manga, 10, "Ten", false);
        let dir = tempfile::tempdir().unwrap();
        let disk = || {
            crate::services::catalog_cache::DiskCache::new(
                storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
            )
        };
        let last = Catalog::new(
            fake.clone(),
            SharedSession::default(),
            inline_runner(),
            Arc::new(|| {}),
        )
        .keeping_in(disk());
        let filters = DiscoverFilters::default();
        last.browse_mixed(
            DiscoverList::Trending,
            &filters,
            PageRequest::first(PER_PAGE),
        )
        .0
        .unwrap();
        drop(last);

        let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
        let queue = jobs.clone();
        let runner: Runner = Arc::new(move |job| queue.lock().unwrap().push(job));
        let catalog = Arc::new(
            Catalog::new(
                fake.clone(),
                SharedSession::default(),
                runner,
                Arc::new(|| {}),
            )
            .keeping_in(disk()),
        );
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(Arc::clone(&catalog)));
        let trending = cx.new(|cx| Trending::new(services.clone(), cx));
        trending.update(cx, Trending::want);
        let shown = trending.read_with(cx, |t, cx| {
            (
                t.state(cx),
                t.cards(cx).iter().map(|c| c.media.id.0).collect::<Vec<_>>(),
            )
        });
        assert_eq!(shown, (TrendingState::Ready, vec![1, 10]));
        assert!(jobs.lock().unwrap().is_empty(), "fresh: nothing read");
        assert_eq!(catalog.requests().total(), 0);
    }

    #[gpui::test]
    fn a_stale_kept_list_is_replaced_by_the_first_page_read_again(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "One", false);
        fake.put_work(RKind::Manga, 10, "Ten", false);
        let dir = tempfile::tempdir().unwrap();
        let disk = || {
            crate::services::catalog_cache::DiskCache::new(
                storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
            )
        };
        let t0 = std::time::UNIX_EPOCH + Duration::from_secs(1_900_000_000);
        let last = Catalog::new(
            fake.clone(),
            SharedSession::default(),
            inline_runner(),
            Arc::new(|| {}),
        )
        .keeping_in(disk())
        .with_clock(Arc::new(move || t0));
        let first = PageRequest::first(PER_PAGE);
        last.browse_mixed(DiscoverList::Trending, &DiscoverFilters::default(), first)
            .0
            .unwrap();
        drop(last);
        // Work 10 left the list since.
        fake.edit_card(10, |c| c.media.is_adult = Some(true));

        let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
        let queue = jobs.clone();
        let runner: Runner = Arc::new(move |job| queue.lock().unwrap().push(job));
        let later = t0 + Duration::from_mins(20);
        let catalog = Arc::new(
            Catalog::new(
                fake.clone(),
                SharedSession::default(),
                runner,
                Arc::new(|| {}),
            )
            .keeping_in(disk())
            .with_clock(Arc::new(move || later)),
        );
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(Arc::clone(&catalog)));
        let trending = cx.new(|cx| Trending::new(services.clone(), cx));
        trending.update(cx, Trending::want);
        let ids = |cx: &mut TestAppContext| {
            trending.read_with(cx, |t, cx| {
                t.cards(cx).iter().map(|c| c.media.id.0).collect::<Vec<_>>()
            })
        };
        assert_eq!(ids(cx), [1, 10], "the kept list, at once");
        assert_eq!(jobs.lock().unwrap().len(), 1, "stale: read again");
        for job in std::mem::take(&mut *jobs.lock().unwrap()) {
            job();
        }
        cx.run_until_parked();
        assert_eq!(ids(cx), [1], "replaced, not added to");
    }
}
