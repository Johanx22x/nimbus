// SPDX-FileCopyrightText: 2026 The Teno contributors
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
//! The tracker's lists are per medium, so this reads the first page of
//! the anime list and of the manga list and interleaves them by rank
//! ([`Trending::cards`]). Each read goes through [`Discover`]'s list
//! state, which filters every answer by the stricter of the policy it
//! was read with and the current one; [`Trending::cards`] filters again
//! with the policy now, fail-closed.
//!
//! A failed read is not tried again before [`RETRY`], however often it
//! is wanted.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui::{Context, Entity, Task};
use tracker::MediaCard;

use super::{
    Services,
    catalog::ReadTag,
    discover::{self, Discover, FeedKey, FeedState, Mode, Request, seasons_at},
};
use crate::nav::MediaKind;

/// How long after a failed read it may be tried again: the catalogue's
/// back-off for airing reads, so every tracker read waits alike. The
/// list notifies when it is up, so a screen still showing it asks again.
pub const RETRY: Duration = super::airing::RETRY_AFTER;

/// How long the list waits, once one medium has answered, for the other
/// before it shows what it has: the cards would reshuffle when the
/// second lands, so the row stays a skeleton until both answer, but not
/// for long.
pub const SETTLE: Duration = Duration::from_secs(3);

/// What [`Trending::cards`] holds, as a screen draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendingState {
    /// No tracker: nothing can be read.
    Unavailable,
    /// Nothing yet: not asked for, or the reads run.
    Loading,
    /// Works to show (one medium may still be loading or have failed).
    Ready,
    /// The tracker has nothing trending.
    Empty,
    /// Both reads failed. Tried again when wanted after [`RETRY`].
    Failed,
}

fn key(tab: MediaKind) -> FeedKey {
    FeedKey {
        tab,
        mode: Mode::Trending,
        genre: None,
    }
}

/// The shared trending list.
pub struct Trending {
    services: Entity<Services>,
    lists: Discover,
    reads: HashMap<MediaKind, Task<()>>,
    /// When a read last failed, for the back-off.
    failed_at: Option<Instant>,
    /// When the first medium answered with works, for [`SETTLE`].
    first_ready: Option<Instant>,
    /// Wakes the screens when the back-off or the settling time is up.
    timer: Option<Task<()>>,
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
            lists: Discover::new(tag, seasons_at(SystemTime::now())),
            reads: HashMap::new(),
            failed_at: None,
            first_ready: None,
            timer: None,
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
        if !self
            .lists
            .reset_if_changed(tag, seasons_at(SystemTime::now()))
        {
            return false;
        }
        // Reads under the old tag are dropped with their tasks; the
        // list's state drops their answers too.
        self.reads.clear();
        self.failed_at = None;
        self.first_ready = None;
        self.timer = None;
        true
    }

    /// Reads what is not there yet: called by a screen while it shows
    /// the list. Cheap when everything is read or being read; a failed
    /// read is tried again only after [`RETRY`].
    pub fn want(&mut self, cx: &mut Context<Self>) {
        self.sync_tag(cx);
        if self.services.read(cx).catalog().is_none() {
            return;
        }
        let now = cx.background_executor().now();
        let due = self
            .failed_at
            .is_none_or(|at| now.saturating_duration_since(at) >= RETRY);
        let mut started = false;
        for tab in MediaKind::ALL {
            if self.reads.contains_key(&tab) {
                continue;
            }
            let k = key(tab);
            let failed = self.lists.feed(&k).and_then(discover::Feed::failure);
            let request = match failed {
                Some(f) if due && f.retryable() => self.lists.retry(&k),
                Some(_) => None,
                None => self.lists.open(&k),
            };
            if let Some(r) = request {
                self.run(r, cx);
                started = true;
            }
        }
        if started {
            cx.notify();
        }
    }

    fn run(&mut self, r: Request, cx: &mut Context<Self>) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        let Request {
            key,
            generation,
            kind,
            list,
            filters,
            page,
        } = r;
        // A blocking read: on the catalogue's own runner.
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.browse(kind, list, &filters, page));
        }));
        let tab = key.tab;
        let task = cx.spawn(async move |this, cx| {
            let answer = rx.recv().await.ok();
            let _ = this.update(cx, |this, cx| {
                this.reads.remove(&tab);
                let done = if let Some(answer) = answer {
                    this.lists.finish(&key, generation, answer)
                } else {
                    tracing::warn!("a trending read ended without an answer");
                    this.lists.lost(&key, generation)
                };
                if !done {
                    return;
                }
                let now = cx.background_executor().now();
                if this
                    .lists
                    .feed(&key)
                    .and_then(discover::Feed::failure)
                    .is_some()
                {
                    this.failed_at = Some(now);
                    this.wake_in(RETRY, cx);
                } else if this.lists.feed(&key).is_some_and(|f| f.items().is_empty()) {
                    // A first page the policy emptied: read the next.
                    if let Some(r) = this.lists.open(&key) {
                        this.run(r, cx);
                    }
                } else if this.first_ready.is_none() {
                    this.first_ready = Some(now);
                    this.wake_in(SETTLE, cx);
                }
                cx.notify();
            });
        });
        self.reads.insert(tab, task);
    }

    /// Notifies the screens after `wait`, once: they ask again
    /// ([`Trending::want`]) or draw what settled.
    fn wake_in(&mut self, wait: Duration, cx: &mut Context<Self>) {
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// What the list holds now.
    #[must_use]
    pub fn state(&self, cx: &gpui::App) -> TrendingState {
        if self.services.read(cx).catalog().is_none() {
            return TrendingState::Unavailable;
        }
        let states: Vec<FeedState> = MediaKind::ALL
            .into_iter()
            .map(|tab| {
                self.lists
                    .feed(&key(tab))
                    .map_or(FeedState::Loading, discover::Feed::state)
            })
            .collect();
        let loading = states.contains(&FeedState::Loading);
        if states.contains(&FeedState::Ready) {
            // Both answered, or the other is late: show what there is.
            let settled = self.first_ready.is_some_and(|at| {
                cx.background_executor().now().saturating_duration_since(at) >= SETTLE
            });
            if loading && !settled {
                TrendingState::Loading
            } else {
                TrendingState::Ready
            }
        } else if loading {
            TrendingState::Loading
        } else if states.iter().all(|s| *s == FeedState::Empty) {
            TrendingState::Empty
        } else {
            // A failure, perhaps beside a medium with nothing.
            TrendingState::Failed
        }
    }

    /// The trending works, anime and manga taking turns by rank, each
    /// card keeping its own medium. Only works the current policy allows.
    #[must_use]
    pub fn cards(&self, cx: &gpui::App) -> Vec<MediaCard> {
        let adult = Self::tag_of(&self.services, cx).adult;
        let lists: Vec<&[MediaCard]> = MediaKind::ALL
            .into_iter()
            .map(|tab| {
                self.lists
                    .feed(&key(tab))
                    .map_or(&[][..], discover::Feed::items)
            })
            .collect();
        let longest = lists.iter().map(|l| l.len()).max().unwrap_or(0);
        (0..longest)
            .flat_map(|rank| lists.iter().filter_map(move |l| l.get(rank)))
            .filter(|c| discover::allowed(c, adult))
            .cloned()
            .collect()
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
        cx.run_until_parked();
        assert_eq!(f.fake.count("browse"), 0, "not wanted yet");
        for _ in 0..5 {
            want(&f, cx);
        }
        assert_eq!(f.fake.count("browse"), 2, "anime and manga, once each");
        assert_eq!(ids(&f, cx), [1]);
    }

    #[gpui::test]
    fn anime_and_manga_take_turns_by_rank(cx: &mut TestAppContext) {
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
        assert_eq!(ids(&f, cx), [1, 10, 2, 11, 3]);
        let kinds: Vec<RKind> = f.trending.read_with(cx, |t, cx| {
            t.cards(cx).iter().map(|c| c.media.kind).collect()
        });
        assert_eq!(kinds[1], RKind::Manga, "each card keeps its medium");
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
        assert_eq!(f.fake.count("browse"), 4, "read again under the new tag");
        assert_eq!(ids(&f, cx), [1, 2]);
    }

    #[gpui::test]
    fn a_failed_read_waits_for_the_back_off(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.fail_next(Error::Transport("offline".into()));
        f.fake.fail_next(Error::Transport("offline".into()));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 2);
        assert_eq!(
            f.trending.read_with(cx, Trending::state),
            TrendingState::Failed
        );
        want(&f, cx);
        cx.executor()
            .advance_clock(RETRY.saturating_sub(Duration::from_secs(1)));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 2, "not before the back-off");
        cx.executor().advance_clock(Duration::from_secs(1));
        want(&f, cx);
        assert_eq!(f.fake.count("browse"), 4, "tried again");
        assert_eq!(
            f.trending.read_with(cx, Trending::state),
            TrendingState::Ready
        );
    }

    #[gpui::test]
    fn the_list_says_loading_while_the_reads_run(cx: &mut TestAppContext) {
        let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
        let held = jobs.clone();
        let f = fixture(Arc::new(move |job| held.lock().unwrap().push(job)), cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        want(&f, cx);
        assert_eq!(
            f.trending.read_with(cx, Trending::state),
            TrendingState::Loading
        );
        for job in std::mem::take(&mut *jobs.lock().unwrap()) {
            job();
        }
        cx.run_until_parked();
        assert_eq!(
            f.trending.read_with(cx, Trending::state),
            TrendingState::Ready
        );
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
        f.fake.put_work(RKind::Anime, 999, "Allowed", false);
        f.fake.leak_adult();
        want(&f, cx);
        assert_eq!(ids(&f, cx), [999]);
        let anime_pages: Vec<u32> = f
            .fake
            .browses()
            .iter()
            .filter(|q| q.kind == RKind::Anime)
            .map(|q| q.page.page)
            .collect();
        assert_eq!(anime_pages, [1, 2]);
    }

    #[gpui::test]
    fn a_change_of_account_mid_read_drops_the_old_answer(cx: &mut TestAppContext) {
        let (f, jobs) = held(cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        want(&f, cx);
        assert_eq!(jobs.lock().unwrap().len(), 2, "both reads under way");
        f.shared.set(Some(session(Some(true))));
        f.services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        want(&f, cx);
        assert_eq!(
            jobs.lock().unwrap().len(),
            4,
            "read again for the new account"
        );
        // The old reads answer first: dropped.
        run_jobs(&jobs, 2, cx);
        assert!(ids(&f, cx).is_empty(), "{:?}", ids(&f, cx));
        assert_eq!(state(&f, cx), TrendingState::Loading);
        run_jobs(&jobs, 2, cx);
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
    fn one_medium_alone_waits_a_moment_for_the_other(cx: &mut TestAppContext) {
        let (f, jobs) = held(cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Manga, 10, "Ten", false);
        want(&f, cx);
        run_jobs(&jobs, 1, cx);
        assert_eq!(
            state(&f, cx),
            TrendingState::Loading,
            "manga still on its way"
        );
        let notified = Arc::new(Mutex::new(0));
        let seen = notified.clone();
        cx.update(|cx| {
            cx.observe(&f.trending, move |_, _| *seen.lock().unwrap() += 1)
                .detach();
        });
        cx.executor().advance_clock(SETTLE);
        cx.run_until_parked();
        assert!(*notified.lock().unwrap() > 0, "the screens are woken");
        assert_eq!(state(&f, cx), TrendingState::Ready, "the anime shows");
        run_jobs(&jobs, 1, cx);
        assert_eq!(ids(&f, cx), [1, 10]);
    }

    #[gpui::test]
    fn both_media_answered_is_ready_at_once(cx: &mut TestAppContext) {
        let (f, jobs) = held(cx);
        f.fake.put_work(RKind::Anime, 1, "One", false);
        f.fake.put_work(RKind::Manga, 10, "Ten", false);
        want(&f, cx);
        run_jobs(&jobs, 2, cx);
        assert_eq!(state(&f, cx), TrendingState::Ready);
    }

    #[gpui::test]
    fn the_screens_are_woken_when_a_retry_is_due(cx: &mut TestAppContext) {
        let f = fixture(inline_runner(), cx);
        f.fake.fail_next(Error::Transport("offline".into()));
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
}
