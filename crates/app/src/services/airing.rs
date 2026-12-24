// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Airing times from the tracker, cached in memory.
//!
//! [`Catalog::airing_view`] answers at once from the cache, so screens may
//! call it on the UI thread on every rebuild. When the cache has nothing
//! fresh for a request, the same call starts one background fetch for it
//! (never two for the same request), and the catalogue's notify callback
//! fires when that fetch ends; [`super::Services`] turns it into
//! [`super::Changed::Upstream`], and the screen asks again.
//!
//! - Data stays fresh for [`CacheTimes::fresh_for`]; after that it is
//!   still served, marked [`AiringState::Refreshing`], while a new fetch
//!   runs.
//! - A failed fetch is not tried again for [`CacheTimes::retry_after`];
//!   an adapter without an airing schedule is never asked again.
//! - A fetch reads a little more than asked (from the start of the day,
//!   UTC, to a day past the end), so a window that moves on with the
//!   clock is still covered on the next rebuild, and the next start of
//!   the app the same day finds it on disk.
//! - Fetches go through the catalogue's disk cache: on the first call
//!   after a start, what the last run read is shown at once, and read
//!   again only if stale. For the user's own works, an episode that airs
//!   makes the answer stale ([`super::catalog_cache::airing_fresh_until`]),
//!   and the screens are woken a minute after each episode shown airs in
//!   the next [`WAKE_HORIZON`], so what airs next is right to the minute.
//! - A request for some works is covered by a fetch for more of them.
//!
//! Home reads it through [`AiringSource`] ([`CatalogAiring`]); the
//! Schedule reads [`super::Services::airing`].

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tracker::{AiringEpisode, AiringScope, Error, MediaCard, MediaKind, RemoteId, TimeRange};

use super::{
    catalog::{AiringFetch, Catalog, ReadTag, lock},
    catalog_cache::{Kept, PEEK_INLINE_MAX},
    covers,
    home::{Airing, AiringAnswer, AiringSource, AiringStatus},
    schedule::{Listing, Query, Schedule, ScheduleError, ScheduleSource},
};
use tracker::sync::WorkKey as RemoteKey;

/// Whose episodes a schedule shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScheduleScope {
    /// Only these works (the anime among them; manga never air). An empty
    /// list shows nothing and asks the tracker nothing.
    Works(Vec<RemoteKey>),
    /// Everything that airs, the user's lists or not: the Schedule's
    /// "Everything".
    Everything,
}

/// A span of time: from `from` included to `until` excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimeWindow {
    /// First moment included.
    pub from: SystemTime,
    /// First moment after the window.
    pub until: SystemTime,
}

/// One episode on a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledEpisode {
    /// The work, its episode number and when it airs.
    pub airing: Airing,
    /// What the work's card shows (titles, cover, format, counts): what
    /// a work outside the user's lists is drawn from. `None` when the
    /// tracker sent no work with the episode.
    pub card: Option<Arc<MediaCard>>,
    /// The work's wide banner, if the tracker sent one.
    pub banner: Option<tracker::ImageUrl>,
}

/// How far the answer can be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiringState {
    /// Fresh data.
    Ready,
    /// Nothing yet: the first fetch runs. Show a loading state.
    Loading,
    /// Older data, while a new fetch runs.
    Refreshing,
    /// Fresh, but cut short: more episodes air in the window than one
    /// fetch reads ([`super::catalog::MAX_AIRING_PAGES`]). Show what there
    /// is and say the list is incomplete.
    Truncated,
    /// The last fetch failed. The episodes are what an earlier fetch
    /// found, if any. Tried again after [`CacheTimes::retry_after`].
    Failed(AiringFailure),
    /// No tracker, or one without an airing schedule.
    Unavailable,
}

/// Why the last airing fetch failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiringFailure {
    /// Why, in words for the log.
    pub why: String,
    /// The tracker could not be reached, or asked to wait: worth trying
    /// again later, nothing wrong with the request.
    pub offline: bool,
}

impl AiringFailure {
    fn new(why: impl Into<String>, offline: bool) -> Self {
        Self {
            why: why.into(),
            offline,
        }
    }
}

/// The answer to [`Catalog::airing_view`] and
/// [`super::Services::airing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiringView {
    /// The episodes airing in the window, earliest first.
    pub episodes: Vec<ScheduledEpisode>,
    /// Whether they are complete and current.
    pub state: AiringState,
}

impl AiringView {
    /// Nothing, because nothing can be asked.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            episodes: Vec::new(),
            state: AiringState::Unavailable,
        }
    }
}

/// How long after a failed tracker read the same read is tried again:
/// [`CacheTimes::retry_after`] by default, and the wait Home and the
/// shared trending list keep too, so every read backs off alike.
pub const RETRY_AFTER: Duration = Duration::from_mins(2);

/// How long the cache keeps and waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheTimes {
    /// How long fetched data counts as fresh.
    pub fresh_for: Duration,
    /// How long after a failure the same request is tried again.
    pub retry_after: Duration,
}

impl Default for CacheTimes {
    fn default() -> Self {
        Self {
            fresh_for: Duration::from_hours(1),
            retry_after: RETRY_AFTER,
        }
    }
}

/// How far ahead the screens are woken for an episode that airs: the
/// rest wait for a later rebuild, at the latest the next day's.
pub const WAKE_HORIZON: Duration = Duration::from_hours(12);

/// Slots the cache keeps at most; the oldest go first.
const MAX_SLOTS: usize = 8;

/// Whose episodes a fetch was for, as the cache compares them.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    All,
    Media(BTreeSet<RemoteId>),
}

impl Key {
    fn of(scope: &ScheduleScope) -> Self {
        match scope {
            ScheduleScope::Everything => Self::All,
            ScheduleScope::Works(works) => Self::Media(
                works
                    .iter()
                    .filter(|w| w.kind == MediaKind::Anime)
                    .map(|w| w.id)
                    .collect(),
            ),
        }
    }

    /// Whether a fetch for `self` holds everything a request for `other`
    /// needs.
    fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::All, Self::All) => true,
            (Self::Media(have), Self::Media(want)) => want.is_subset(have),
            _ => false,
        }
    }

    fn scope(&self) -> AiringScope {
        match self {
            Self::All => AiringScope::All,
            Self::Media(ids) => AiringScope::Media(ids.iter().copied().collect()),
        }
    }
}

fn covers(have: TimeRange, want: TimeRange) -> bool {
    have.start <= want.start && have.end >= want.end
}

/// What one fetch found.
enum Found {
    Episodes {
        episodes: Arc<Vec<AiringEpisode>>,
        /// False when the read was cut at the page limit.
        complete: bool,
        /// Until when it may be shown without asking again, in Unix
        /// seconds.
        fresh_until: u64,
    },
    Failed(AiringFailure),
    /// The adapter has no airing schedule: never asked again.
    Unsupported,
}

struct Slot {
    tag: ReadTag,
    key: Key,
    range: TimeRange,
    at: Instant,
    found: Found,
}

/// The cache. Lives in the [`Catalog`].
///
/// Everything in it was read under one [`ReadTag`]: when the session's
/// tag changes (sign-in, sign-out, another account, another policy), it
/// is emptied, and a fetch that started under the old tag is dropped
/// when it ends.
pub struct AiringCache {
    times: CacheTimes,
    /// The tag of everything held.
    tag: Option<ReadTag>,
    /// Counts tag changes, so a fetch knows whether its answer still fits.
    generation: u64,
    slots: Vec<Slot>,
    pending: Vec<(Key, TimeRange)>,
}

impl AiringCache {
    pub(super) fn new(times: CacheTimes) -> Self {
        Self {
            times,
            tag: None,
            generation: 0,
            slots: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// Forgets everything; a fetch under way is dropped when it ends.
    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.pending.clear();
        self.generation += 1;
    }

    /// Empties the cache when `tag` is not what it holds.
    fn follow(&mut self, tag: ReadTag) {
        if self.tag != Some(tag) {
            self.slots.clear();
            self.pending.clear();
            self.tag = Some(tag);
            self.generation += 1;
        }
    }

    fn store(&mut self, tag: ReadTag, key: Key, range: TimeRange, found: Found) {
        self.pending.retain(|(k, r)| !(*k == key && *r == range));
        // New data for the same request replaces what it had; a failure
        // replaces only an older failure, so the data stays on show.
        let data = matches!(found, Found::Episodes { .. });
        self.slots.retain(|s| {
            !(s.key == key && s.range == range && (data || matches!(s.found, Found::Failed(_))))
        });
        self.slots.push(Slot {
            tag,
            key,
            range,
            at: Instant::now(),
            found,
        });
        if self.slots.len() > MAX_SLOTS {
            self.slots.remove(0);
        }
    }
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The window in whole seconds, rounding the end up.
fn range_of(window: TimeWindow) -> TimeRange {
    let end = window
        .until
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() + u64::from(d.subsec_nanos() > 0));
    TimeRange {
        start: secs(window.from),
        end,
    }
}

/// What a fetch for `want` reads: from the start of its first day to a
/// day past the end of its last day (UTC).
fn padded(want: TimeRange) -> TimeRange {
    const DAY: u64 = 86_400;
    TimeRange {
        start: want.start - want.start % DAY,
        end: want
            .end
            .div_ceil(DAY)
            .saturating_mul(DAY)
            .saturating_add(DAY),
    }
}

fn scheduled(e: &AiringEpisode) -> ScheduledEpisode {
    let kind = e.card.as_ref().map_or(MediaKind::Anime, |c| c.media.kind);
    ScheduledEpisode {
        airing: Airing {
            work: RemoteKey {
                kind,
                id: e.media_id,
            },
            episode: e.episode,
            at: UNIX_EPOCH + Duration::from_secs(e.airing_at),
        },
        card: e.card.clone().map(Arc::new),
        banner: e.banner.clone(),
    }
}

fn pick(episodes: &[AiringEpisode], key: &Key, want: TimeRange) -> Vec<ScheduledEpisode> {
    let mut out: Vec<ScheduledEpisode> = episodes
        .iter()
        .filter(|e| e.airing_at >= want.start && e.airing_at < want.end)
        .filter(|e| match key {
            Key::All => true,
            Key::Media(ids) => ids.contains(&e.media_id),
        })
        .map(scheduled)
        .collect();
    out.sort_by_key(|e| (e.airing.at, e.airing.work.id));
    out
}

impl Catalog {
    /// The episodes of `scope` airing in `window`, from the cache, and a
    /// background fetch started if the cache has nothing fresh for it.
    /// Never blocks on the network: call it from the UI thread as often
    /// as needed.
    pub fn airing_view(self: &Arc<Self>, scope: &ScheduleScope, window: TimeWindow) -> AiringView {
        let key = Key::of(scope);
        let want = range_of(window);
        if matches!(&key, Key::Media(ids) if ids.is_empty()) || want.start >= want.end {
            return AiringView {
                episodes: Vec::new(),
                state: AiringState::Ready,
            };
        }
        let tag = self.tag();
        let wall = self.now_secs();
        let mut cache = lock(&self.airing);
        cache.follow(tag);
        let generation = cache.generation;
        let times = cache.times;
        let now = Instant::now();
        let seed = self.seed_from_disk(&mut cache, tag, &key, want, now);
        let covering = |s: &&Slot| s.tag == tag && s.key.covers(&key) && covers(s.range, want);
        // The newest data that covers the request, and the newest failure.
        let data = cache
            .slots
            .iter()
            .filter(covering)
            .filter_map(|s| match &s.found {
                Found::Episodes {
                    episodes,
                    complete,
                    fresh_until,
                } => Some((s.at, (episodes.clone(), *complete, *fresh_until))),
                _ => None,
            })
            .max_by_key(|(at, _)| *at);
        if cache
            .slots
            .iter()
            .any(|s| matches!(s.found, Found::Unsupported))
        {
            return AiringView::unavailable();
        }
        let failure = cache
            .slots
            .iter()
            .filter(covering)
            .filter_map(|s| match &s.found {
                Found::Failed(why) => Some((s.at, why.clone())),
                _ => None,
            })
            .max_by_key(|(at, _)| *at)
            .filter(|(at, _)| data.as_ref().is_none_or(|(d, _)| at > d));
        let fresh = data.as_ref().is_some_and(|(at, (_, _, until))| {
            now.duration_since(*at) < times.fresh_for && wall < *until
        });
        let waiting = failure
            .as_ref()
            .is_some_and(|(at, _)| now.duration_since(*at) < times.retry_after);
        // A fetch under way covers the request, or is for the same works:
        // one fetch per scope at a time.
        let pending = cache
            .pending
            .iter()
            .any(|(k, r)| *k == key || (k.covers(&key) && covers(*r, want)));
        let mut fetching = pending;
        if !fresh && !waiting && !pending {
            let range = padded(want);
            cache.pending.push((key.clone(), range));
            fetching = true;
            drop(cache);
            let job = AiringJob {
                catalog: Arc::clone(self),
                key: key.clone(),
                range,
                tag,
                generation,
                done: false,
            };
            (self.runner)(Box::new(move || job.run()));
        } else {
            drop(cache);
        }
        if let Some(job) = seed {
            (self.runner)(Box::new(move || job.run()));
        }
        let episodes = data
            .as_ref()
            .map_or_else(Vec::new, |(_, (e, _, _))| pick(e, &key, want));
        self.wake_for(&episodes, wall);
        let state = match (&data, fresh, &failure, fetching) {
            (Some((_, (_, true, _))), true, _, _) => AiringState::Ready,
            (Some((_, (_, false, _))), true, _, _) => AiringState::Truncated,
            (_, _, Some((_, why)), false) => AiringState::Failed(why.clone()),
            // Stale, refreshing now or as soon as it may: still the best
            // there is.
            (Some(_), false, _, _) => AiringState::Refreshing,
            (None, _, _, _) => AiringState::Loading,
        };
        AiringView { episodes, state }
    }

    /// With nothing in memory for the request and nothing asked, puts in
    /// what the last run kept on disk for it, fresh or not: at once when
    /// it is small ([`PEEK_INLINE_MAX`]), else from the runner, with a
    /// notify when it is in.
    fn seed_from_disk(
        self: &Arc<Self>,
        cache: &mut AiringCache,
        tag: ReadTag,
        key: &Key,
        want: TimeRange,
        now: Instant,
    ) -> Option<SeedJob> {
        let known = cache
            .slots
            .iter()
            .any(|s| s.tag == tag && s.key.covers(key) && covers(s.range, want))
            || cache
                .pending
                .iter()
                .any(|(k, r)| k == key || (k.covers(key) && covers(*r, want)));
        if known {
            return None;
        }
        let range = padded(want);
        let scope = key.scope();
        match self.airing_kept_size(&scope, range) {
            None => None,
            // Small: read now, for this frame.
            Some(size) if size <= PEEK_INLINE_MAX => {
                if let Some(k) = self.peek_airing(&scope, range) {
                    cache.slots.push(seeded(tag, key.clone(), range, now, k));
                }
                None
            }
            // Large: read on the runner, so the frame is not held up; the
            // request waits as pending, so no fetch starts meanwhile.
            Some(_) => {
                cache.pending.push((key.clone(), range));
                Some(SeedJob {
                    catalog: Arc::clone(self),
                    key: key.clone(),
                    range,
                    tag,
                    generation: cache.generation,
                    done: false,
                })
            }
        }
    }

    /// Wakes the screens a minute after the next of `episodes` airs, if
    /// within [`WAKE_HORIZON`] of `wall`: it is no longer next, and for
    /// one's own works the answer is read again then.
    fn wake_for(&self, episodes: &[ScheduledEpisode], wall: u64) {
        let grace = super::catalog_cache::ttl::AIRED_GRACE.as_secs();
        if let Some(next) = episodes
            .iter()
            .map(|e| secs(e.airing.at))
            .filter(|at| *at + grace > wall && *at <= wall + WAKE_HORIZON.as_secs())
            .min()
        {
            self.wake_at(UNIX_EPOCH + Duration::from_secs(next + grace));
        }
    }

    /// One fetch, run on the runner, for the session that gave `tag`
    /// when the cache was at `generation`.
    fn fetch_airing(&self, key: Key, range: TimeRange, tag: ReadTag, generation: u64) {
        let (result, used, fresh_until) = self.airing_fetch_until(&key.scope(), range);
        let found = match result {
            // The token was refused and the read went out anonymously:
            // not what this tag may show. Wait as after a failure.
            Ok(_) if used != tag => Found::Failed(AiringFailure::new(
                "the session changed during the read",
                false,
            )),
            Ok(AiringFetch { episodes, complete }) => Found::Episodes {
                episodes: Arc::new(episodes),
                complete,
                fresh_until,
            },
            Err(Error::Unsupported(_)) => Found::Unsupported,
            Err(e) => {
                tracing::info!("cannot read the airing schedule: {e}");
                Found::Failed(AiringFailure::new(e.to_string(), e.is_transient()))
            }
        };
        self.finish(key, range, tag, generation, found);
    }

    /// Stores what a fetch found, unless the session changed while it
    /// ran, and says so.
    fn finish(&self, key: Key, range: TimeRange, tag: ReadTag, generation: u64, found: Found) {
        {
            let mut cache = lock(&self.airing);
            // The session changed while this ran: its answer is not for
            // the session there is now.
            if cache.generation != generation {
                return;
            }
            cache.store(tag, key, range, found);
        }
        (self.notify)();
    }
}

/// A slot from what the disk kept.
fn seeded(tag: ReadTag, key: Key, range: TimeRange, at: Instant, k: Kept<AiringFetch>) -> Slot {
    Slot {
        tag,
        key,
        range,
        at,
        found: Found::Episodes {
            episodes: Arc::new(k.value.episodes),
            complete: k.value.complete,
            fresh_until: k.fresh_until,
        },
    }
}

/// A large kept schedule read off the UI thread. Dropped unrun, it still
/// lets the request go, so a fetch can start.
struct SeedJob {
    catalog: Arc<Catalog>,
    key: Key,
    range: TimeRange,
    tag: ReadTag,
    generation: u64,
    done: bool,
}

impl SeedJob {
    fn run(mut self) {
        let kept = self.catalog.peek_airing(&self.key.scope(), self.range);
        self.finish(kept);
        self.done = true;
        (self.catalog.notify)();
    }

    fn finish(&self, kept: Option<Kept<AiringFetch>>) {
        let mut cache = lock(&self.catalog.airing);
        if cache.generation != self.generation {
            return;
        }
        cache
            .pending
            .retain(|(k, r)| !(*k == self.key && *r == self.range));
        if let Some(k) = kept {
            let slot = seeded(self.tag, self.key.clone(), self.range, Instant::now(), k);
            cache.slots.push(slot);
        }
    }
}

impl Drop for SeedJob {
    fn drop(&mut self) {
        if !self.done {
            self.finish(None);
        }
    }
}

/// One fetch handed to the runner. A runner that drops it (a thread that
/// could not start) or a fetch that panics still ends the fetch, as a
/// failure: otherwise the request would stay pending, and the screen
/// loading, for good.
struct AiringJob {
    catalog: Arc<Catalog>,
    key: Key,
    range: TimeRange,
    tag: ReadTag,
    generation: u64,
    done: bool,
}

impl AiringJob {
    fn run(mut self) {
        self.catalog
            .fetch_airing(self.key.clone(), self.range, self.tag, self.generation);
        self.done = true;
    }
}

impl Drop for AiringJob {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        tracing::warn!("an airing schedule read did not finish");
        self.catalog.finish(
            self.key.clone(),
            self.range,
            self.tag,
            self.generation,
            Found::Failed(AiringFailure::new("the read did not finish", false)),
        );
    }
}

/// The Schedule's [`ScheduleSource`] over the catalogue's cache. It never
/// waits: a window the cache does not have yet answers
/// [`Schedule::pending`], and the read it starts announces itself through
/// the services ([`super::Changed::Upstream`]).
pub struct CatalogSchedule(pub Arc<Catalog>);

impl ScheduleSource for CatalogSchedule {
    fn airing(
        &self,
        query: &Query,
        from: SystemTime,
        until: SystemTime,
    ) -> Result<Schedule, ScheduleError> {
        let scope = match query {
            Query::Works(works) => ScheduleScope::Works(works.clone()),
            Query::Everything => ScheduleScope::Everything,
        };
        let view = self.0.airing_view(&scope, TimeWindow { from, until });
        let language = self.0.title_language();
        let listings = view
            .episodes
            .into_iter()
            .map(|e| Listing {
                title: e
                    .card
                    .as_ref()
                    .and_then(|c| c.media.title.preferred_in(language))
                    .map(str::to_owned),
                cover: e.card.as_ref().and_then(|c| covers::best(&c.cover)),
                banner: e.banner,
                episodes: e.card.as_ref().and_then(|c| c.media.episodes),
                format: e.card.as_ref().and_then(|c| c.format),
                airing: e.airing,
            })
            .collect();
        let answer = |pending, truncated| Schedule {
            listings,
            pending,
            truncated,
        };
        match view.state {
            AiringState::Ready => Ok(answer(false, false)),
            AiringState::Refreshing | AiringState::Loading => Ok(answer(true, false)),
            AiringState::Truncated => Ok(answer(false, true)),
            AiringState::Failed(f) if f.offline => Err(ScheduleError::Offline),
            AiringState::Failed(f) => Err(ScheduleError::Failed(f.why)),
            AiringState::Unavailable => Err(ScheduleError::Failed(
                "the tracker has no airing schedule".into(),
            )),
        }
    }
}

/// Home's [`AiringSource`] over the catalogue's cache.
pub struct CatalogAiring(pub Arc<Catalog>);

impl AiringSource for CatalogAiring {
    fn airings(&self, works: &[RemoteKey], from: SystemTime, until: SystemTime) -> Vec<Airing> {
        self.answer(works, from, until).episodes
    }

    fn answer(&self, works: &[RemoteKey], from: SystemTime, until: SystemTime) -> AiringAnswer {
        let view = self.0.airing_view(
            &ScheduleScope::Works(works.to_vec()),
            TimeWindow { from, until },
        );
        let episodes: Vec<Airing> = view.episodes.into_iter().map(|e| e.airing).collect();
        let status = match view.state {
            AiringState::Loading => AiringStatus::Loading,
            // What an earlier read found still holds; with nothing, the
            // week cannot say that nothing airs.
            AiringState::Failed(_) if episodes.is_empty() => AiringStatus::Failed,
            _ => AiringStatus::Ready,
        };
        AiringAnswer { episodes, status }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::services::{
        catalog::{
            Job, Runner, inline_runner,
            tests::{session, session_of},
        },
        fake_catalog::{self, CatalogFake},
        session::SharedSession,
    };

    const T0: u64 = 1_900_000_000;

    fn at(s: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(s)
    }

    fn window(from: u64, until: u64) -> TimeWindow {
        TimeWindow {
            from: at(from),
            until: at(until),
        }
    }

    fn catalog(fake: &Arc<CatalogFake>, runner: Runner, times: CacheTimes) -> Arc<Catalog> {
        catalog_in(fake, runner, times, SharedSession::default())
    }

    fn catalog_in(
        fake: &Arc<CatalogFake>,
        runner: Runner,
        times: CacheTimes,
        shared: SharedSession,
    ) -> Arc<Catalog> {
        Arc::new(Catalog::with_times(
            fake.clone(),
            shared,
            runner,
            Arc::new(|| {}),
            times,
        ))
    }

    fn queue() -> (Runner, Arc<Mutex<Vec<Job>>>) {
        let queue: Arc<Mutex<Vec<Job>>> = Arc::default();
        let q = queue.clone();
        (Arc::new(move |job| lock(&q).push(job)), queue)
    }

    fn adult_ids(v: &AiringView) -> Vec<u64> {
        v.episodes.iter().map(|e| e.airing.work.id.0).collect()
    }

    #[test]
    fn a_sign_out_drops_what_the_account_could_see() {
        let (fake, _, _) = fixture();
        let shared = SharedSession::default();
        shared.set(Some(session(Some(true))));
        let c = catalog_in(
            &fake,
            inline_runner(),
            CacheTimes::default(),
            shared.clone(),
        );
        let all = ScheduleScope::Everything;
        c.airing_view(&all, window(T0, T0 + 86_400));
        let shown = c.airing_view(&all, window(T0, T0 + 86_400));
        assert_eq!(
            adult_ids(&shown),
            [1, 2, 3],
            "the account shows adult works"
        );
        shared.set(None);
        let after = c.airing_view(&all, window(T0, T0 + 86_400));
        assert_eq!(after.state, AiringState::Loading, "nothing kept");
        assert_eq!(after.episodes, []);
        let again = c.airing_view(&all, window(T0, T0 + 86_400));
        assert_eq!(adult_ids(&again), [1, 2]);
        assert_eq!(
            fake.calls().last().unwrap().adult,
            tracker::AdultContent::Exclude
        );
    }

    #[test]
    fn another_account_never_sees_the_first_ones_schedule() {
        let (fake, mine, _) = fixture();
        let shared = SharedSession::default();
        shared.set(Some(session_of(7, Some(false))));
        let c = catalog_in(
            &fake,
            inline_runner(),
            CacheTimes::default(),
            shared.clone(),
        );
        let scope = ScheduleScope::Works(vec![mine]);
        c.airing_view(&scope, window(T0, T0 + 86_400));
        assert_eq!(
            c.airing_view(&scope, window(T0, T0 + 86_400))
                .episodes
                .len(),
            1
        );
        shared.set(Some(session_of(8, Some(false))));
        let other = c.airing_view(&scope, window(T0, T0 + 86_400));
        assert_eq!(other.episodes, [], "account 7's answer is gone");
        assert_eq!(fake.count("airing"), 2, "account 8 asks for its own");
    }

    #[test]
    fn a_fetch_from_before_a_sign_out_is_not_kept() {
        let (fake, _, _) = fixture();
        let shared = SharedSession::default();
        shared.set(Some(session(Some(true))));
        let (runner, jobs) = queue();
        let c = catalog_in(&fake, runner, CacheTimes::default(), shared.clone());
        let all = ScheduleScope::Everything;
        // A read starts under the signed-in session.
        c.airing_view(&all, window(T0, T0 + 86_400));
        let old = std::mem::take(&mut *lock(&jobs));
        assert_eq!(old.len(), 1);
        shared.set(None);
        c.airing_view(&all, window(T0, T0 + 86_400));
        let new = std::mem::take(&mut *lock(&jobs));
        assert_eq!(new.len(), 1, "the new session asks again");
        // The old job runs now. It reads with the session as it is now,
        // but its generation is gone either way: nothing is stored.
        for job in old {
            job();
        }
        assert!(
            lock(&c.airing).slots.is_empty(),
            "the old answer was dropped"
        );
        let v = c.airing_view(&all, window(T0, T0 + 86_400));
        assert_eq!(v.state, AiringState::Loading);
        assert_eq!(v.episodes, []);
        for job in new {
            job();
        }
        let v = c.airing_view(&all, window(T0, T0 + 86_400));
        assert_eq!(adult_ids(&v), [1, 2]);
    }

    #[test]
    fn one_fetch_per_scope_runs_at_a_time() {
        let (fake, mine, _) = fixture();
        let (runner, jobs) = queue();
        let c = catalog(&fake, runner, CacheTimes::default());
        let scope = ScheduleScope::Works(vec![mine]);
        c.airing_view(&scope, window(T0, T0 + 86_400));
        // Another window of the same works, not covered by the first.
        c.airing_view(&scope, window(T0 + 30 * 86_400, T0 + 31 * 86_400));
        assert_eq!(lock(&jobs).len(), 1);
        c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        assert_eq!(lock(&jobs).len(), 2, "another scope has its own");
    }

    #[test]
    fn a_schedule_cut_at_the_page_limit_says_so() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Endless", false);
        let pages = u64::from(crate::services::catalog::MAX_AIRING_PAGES);
        let per = u64::from(crate::services::catalog::AIRING_PER_PAGE);
        for ep in 0..=(pages * per) {
            fake.put_airing(1, u32::try_from(ep).unwrap() + 1, T0 + ep);
        }
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        let v = c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        assert_eq!(v.state, AiringState::Truncated);
        assert_eq!(v.episodes.len(), usize::try_from(pages * per).unwrap());
    }

    #[test]
    fn an_anonymous_retry_is_not_kept_for_the_signed_in_view() {
        let (fake, _, _) = fixture();
        let shared = SharedSession::default();
        shared.set(Some(session(Some(true))));
        let c = catalog_in(&fake, inline_runner(), CacheTimes::default(), shared);
        fake.fail_next(tracker::Error::Unauthorized);
        let all = ScheduleScope::Everything;
        c.airing_view(&all, window(T0, T0 + 86_400));
        let v = c.airing_view(&all, window(T0, T0 + 86_400));
        assert!(matches!(v.state, AiringState::Failed(_)), "{:?}", v.state);
        assert_eq!(v.episodes, []);
    }

    fn fixture() -> (Arc<CatalogFake>, RemoteKey, RemoteKey) {
        let fake = fake_catalog::shared();
        let mine = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let other = fake.put_work(MediaKind::Anime, 2, "Quiet Station", false);
        fake.put_work(MediaKind::Anime, 3, "Hidden Garden", true);
        fake.put_airing(1, 4, T0 + 100);
        fake.put_airing(2, 9, T0 + 200);
        fake.put_airing(3, 1, T0 + 300);
        fake.put_airing(1, 5, T0 + 7 * 86_400 + 100);
        (fake, mine, other)
    }

    #[test]
    fn the_cache_answers_again_without_asking_the_tracker() {
        let (fake, mine, _) = fixture();
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        let scope = ScheduleScope::Works(vec![mine]);
        let first = c.airing_view(&scope, window(T0, T0 + 86_400));
        // Inline, the fetch ran during the call, after the lookup.
        assert_eq!(first.state, AiringState::Loading);
        assert_eq!(fake.count("airing"), 1);
        // Home rebuilds with a later `now`: still covered.
        for shift in [0, 30, 90] {
            let v = c.airing_view(&scope, window(T0 + shift, T0 + 86_400));
            assert_eq!(v.state, AiringState::Ready);
            assert_eq!(v.episodes.len(), 1);
            assert_eq!(v.episodes[0].airing.episode, 4);
        }
        assert_eq!(fake.count("airing"), 1, "one fetch for all of them");
    }

    #[test]
    fn a_fetch_the_runner_drops_ends_as_a_failure() {
        let (fake, mine, _) = fixture();
        let dropping: Runner = Arc::new(drop);
        let c = catalog(&fake, dropping, CacheTimes::default());
        let scope = ScheduleScope::Works(vec![mine]);
        assert_eq!(
            c.airing_view(&scope, window(T0, T0 + 86_400)).state,
            AiringState::Loading
        );
        // Not pending for good: failed, and asked again after the wait.
        assert!(matches!(
            c.airing_view(&scope, window(T0, T0 + 86_400)).state,
            AiringState::Failed(_)
        ));
    }

    #[test]
    fn a_fetch_for_more_works_covers_a_request_for_fewer() {
        let (fake, mine, other) = fixture();
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        let both = ScheduleScope::Works(vec![mine, other]);
        c.airing_view(&both, window(T0, T0 + 86_400));
        assert_eq!(
            c.airing_view(&both, window(T0, T0 + 86_400)).episodes.len(),
            2
        );
        let one = c.airing_view(&ScheduleScope::Works(vec![mine]), window(T0, T0 + 86_400));
        assert_eq!(one.state, AiringState::Ready);
        assert_eq!(one.episodes.len(), 1);
        assert_eq!(one.episodes[0].airing.work, mine);
        assert_eq!(fake.count("airing"), 1, "no second fetch");
    }

    #[test]
    fn everything_includes_works_outside_the_lists_but_not_adult_ones() {
        let (fake, _, other) = fixture();
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        let v = c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        let works: Vec<_> = v.episodes.iter().map(|e| e.airing.work).collect();
        assert_eq!(works.len(), 2, "the adult work is left out by default");
        assert!(works.contains(&other));
        assert!(v.episodes.iter().all(|e| e.card.is_some()));
        assert!(
            fake.calls()
                .iter()
                .all(|c| c.adult == tracker::AdultContent::Exclude)
        );
    }

    #[test]
    fn one_fetch_runs_per_request_and_the_view_says_loading_meanwhile() {
        let (fake, mine, _) = fixture();
        let queue: Arc<Mutex<Vec<Job>>> = Arc::default();
        let q = queue.clone();
        let runner: Runner = Arc::new(move |job| lock(&q).push(job));
        let c = catalog(&fake, runner, CacheTimes::default());
        let scope = ScheduleScope::Works(vec![mine]);
        for _ in 0..3 {
            let v = c.airing_view(&scope, window(T0, T0 + 86_400));
            assert_eq!(v.state, AiringState::Loading);
            assert_eq!(v.episodes, []);
        }
        let jobs = std::mem::take(&mut *lock(&queue));
        assert_eq!(jobs.len(), 1);
        for job in jobs {
            job();
        }
        let v = c.airing_view(&scope, window(T0, T0 + 86_400));
        assert_eq!(v.state, AiringState::Ready);
        assert_eq!(v.episodes.len(), 1);
    }

    #[test]
    fn stale_data_is_served_while_it_refreshes_and_failures_wait() {
        let (fake, mine, _) = fixture();
        let times = CacheTimes {
            fresh_for: Duration::ZERO,
            retry_after: Duration::from_hours(1),
        };
        let c = catalog(&fake, inline_runner(), times);
        let scope = ScheduleScope::Works(vec![mine]);
        c.airing_view(&scope, window(T0, T0 + 86_400));
        fake.fail_next(Error::Transport("offline".into()));
        let v = c.airing_view(&scope, window(T0, T0 + 86_400));
        assert_eq!(v.state, AiringState::Refreshing, "stale, refetched");
        assert_eq!(v.episodes.len(), 1, "the old data still shows");
        assert_eq!(fake.count("airing"), 2);
        // The refetch failed: no new try until `retry_after`.
        let v = c.airing_view(&scope, window(T0, T0 + 86_400));
        assert!(matches!(v.state, AiringState::Failed(_)), "{:?}", v.state);
        assert_eq!(v.episodes.len(), 1);
        assert_eq!(fake.count("airing"), 2);
    }

    #[test]
    fn an_adapter_without_a_schedule_is_asked_once() {
        let (fake, mine, _) = fixture();
        fake.fail_next(Error::Unsupported("the airing schedule"));
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        let scope = ScheduleScope::Works(vec![mine]);
        c.airing_view(&scope, window(T0, T0 + 86_400));
        let v = c.airing_view(&scope, window(T0, T0 + 86_400));
        assert_eq!(v, AiringView::unavailable());
        assert_eq!(fake.count("airing"), 1);
    }

    #[test]
    fn many_pages_are_read_and_merged() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Long Run", false);
        for ep in 0..120 {
            fake.put_airing(1, ep + 1, T0 + u64::from(ep) * 60);
        }
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        let v = c.airing_view(&ScheduleScope::Everything, window(T0, T0 + 86_400));
        assert_eq!(v.episodes.len(), 120);
        assert_eq!(fake.count("airing"), 3);
        assert!(
            v.episodes
                .windows(2)
                .all(|w| w[0].airing.at <= w[1].airing.at)
        );
    }

    fn schedule_of(c: &Arc<Catalog>, query: &Query) -> Result<Schedule, ScheduleError> {
        CatalogSchedule(Arc::clone(c)).airing(query, at(T0), at(T0 + 86_400))
    }

    #[test]
    fn the_schedule_waits_for_nothing_and_names_the_works() {
        let (fake, mine, _) = fixture();
        let (runner, jobs) = queue();
        let c = catalog(&fake, runner, CacheTimes::default());
        let all = Query::Everything;
        // Nothing yet: pending, and the read is left to the runner.
        assert_eq!(
            schedule_of(&c, &all),
            Ok(Schedule {
                listings: Vec::new(),
                pending: true,
                truncated: false,
            })
        );
        assert_eq!(fake.count("airing"), 0, "it does not wait for the read");
        for job in std::mem::take(&mut *lock(&jobs)) {
            job();
        }
        let got = schedule_of(&c, &all).unwrap();
        assert!(!got.pending && !got.truncated);
        let titles: Vec<_> = got.listings.iter().map(|l| l.title.as_deref()).collect();
        assert_eq!(titles, [Some("Kite Season"), Some("Quiet Station")]);
        // With each work's cover, as the catalogue checked it.
        for l in &got.listings {
            let want = format!(
                "https://{}/cover/{}.png",
                fake_catalog::IMAGE_HOST,
                l.airing.work.id.0
            );
            assert_eq!(
                l.cover.as_ref().map(tracker::ImageUrl::as_str),
                Some(want.as_str())
            );
        }
        // My lists asks for the user's works only.
        let mine = schedule_of(&c, &Query::Works(vec![mine])).unwrap();
        assert!(mine.listings.iter().all(|l| l.airing.work.id.0 == 1));
    }

    #[test]
    fn stale_schedule_data_shows_while_it_refreshes() {
        let (fake, mine, _) = fixture();
        let times = CacheTimes {
            fresh_for: Duration::ZERO,
            retry_after: Duration::from_hours(1),
        };
        let c = catalog(&fake, inline_runner(), times);
        let query = Query::Works(vec![mine]);
        schedule_of(&c, &query).unwrap();
        let got = schedule_of(&c, &query).unwrap();
        assert!(got.pending, "refreshing");
        assert_eq!(got.listings.len(), 1, "the old data still shows");
    }

    #[test]
    fn a_cut_schedule_is_marked_truncated() {
        let fake = fake_catalog::shared();
        fake.put_work(MediaKind::Anime, 1, "Endless", false);
        let pages = u64::from(crate::services::catalog::MAX_AIRING_PAGES);
        let per = u64::from(crate::services::catalog::AIRING_PER_PAGE);
        for ep in 0..=(pages * per) {
            fake.put_airing(1, u32::try_from(ep).unwrap() + 1, T0 + ep);
        }
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        schedule_of(&c, &Query::Everything).unwrap();
        let got = schedule_of(&c, &Query::Everything).unwrap();
        assert!(got.truncated && !got.pending);
        assert_eq!(got.listings.len(), usize::try_from(pages * per).unwrap());
    }

    #[test]
    fn schedule_failures_say_whether_the_tracker_was_reached() {
        let cases = [
            (Error::Transport("offline".into()), true),
            (Error::Decode("bad answer".into()), false),
        ];
        for (error, offline) in cases {
            let (fake, mine, _) = fixture();
            fake.fail_next(error);
            let c = catalog(&fake, inline_runner(), CacheTimes::default());
            let query = Query::Works(vec![mine]);
            schedule_of(&c, &query).unwrap();
            let got = schedule_of(&c, &query);
            if offline {
                assert_eq!(got, Err(ScheduleError::Offline));
            } else {
                assert!(matches!(got, Err(ScheduleError::Failed(_))), "{got:?}");
            }
        }
        // An adapter without a schedule is a failure too, not loading.
        let (fake, mine, _) = fixture();
        fake.fail_next(Error::Unsupported("the airing schedule"));
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        let query = Query::Works(vec![mine]);
        schedule_of(&c, &query).ok();
        assert!(matches!(
            schedule_of(&c, &query),
            Err(ScheduleError::Failed(_))
        ));
    }

    #[test]
    fn home_reads_the_same_cache_through_its_source() {
        let (fake, mine, _) = fixture();
        let c = catalog(&fake, inline_runner(), CacheTimes::default());
        let source = CatalogAiring(c);
        source.airings(&[mine], at(T0), at(T0 + 86_400));
        let got = source.airings(&[mine], at(T0), at(T0 + 86_400));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].work, mine);
        assert_eq!(fake.count("airing"), 1);
    }

    #[test]
    fn the_padding_covers_the_day_before_and_a_day_after() {
        let p = padded(TimeRange {
            start: T0 + 10,
            end: T0 + 20,
        });
        assert!(p.start <= T0 + 10 && p.start.is_multiple_of(86_400));
        // Every start the same day reads the same: one key on disk.
        let later = padded(TimeRange {
            start: T0 + 3 * 3600,
            end: T0 + 20,
        });
        assert_eq!(later.start, p.start);
        assert!(p.end >= T0 + 20 + 86_400);
        assert_eq!(p.end % 86_400, 0);
    }
}
