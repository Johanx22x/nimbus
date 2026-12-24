// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What Home shows, picked from the library: the Spotlight slides,
//! "Airing", "Anime in progress" and "Manga in progress", the seven days
//! of "This week" and "Recently added". Pure: no I/O, no GPUI.
//!
//! No work shows in two of the list sections ([`feed`]): a show still
//! airing is only in "Airing", new files are a badge on an in-progress
//! card rather than a card in "Recently added", and a paused work shows
//! nowhere.
//!
//! Airing times come through [`AiringSource`]: the catalogue's cache
//! ([`super::airing::CatalogAiring`]) in the app, [`NoAiring`] without a
//! tracker, and [`FixedAiring`] in tests.

use std::{collections::HashSet, time::SystemTime};

use jiff::{
    Timestamp,
    civil::{Date, Weekday},
    tz::TimeZone,
};
use tracker::{ListStatus, sync::WorkKey as RemoteKey};

use super::library::Item;
use crate::{
    nav::{MediaKind, Route, WorkKey},
    settings::HomeSection,
};

/// One episode's airing time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Airing {
    /// The work on the tracker.
    pub work: RemoteKey,
    /// The episode number.
    pub episode: u32,
    /// When it airs, or aired.
    pub at: SystemTime,
}

/// Where airing times come from.
///
/// A call never waits on the network and may be made on the UI thread:
/// the real source answers from memory and fetches in the background,
/// and [`super::Changed::Upstream`] says when new times arrived.
pub trait AiringSource: Send + Sync {
    /// The episodes of `works` that air in `from..until`, in any order.
    fn airings(&self, works: &[RemoteKey], from: SystemTime, until: SystemTime) -> Vec<Airing>;

    /// [`AiringSource::airings`], saying whether the answer can be
    /// trusted yet: an empty answer while the first read runs is not "no
    /// episodes". A source that always knows answers [`AiringStatus::Ready`].
    fn answer(&self, works: &[RemoteKey], from: SystemTime, until: SystemTime) -> AiringAnswer {
        AiringAnswer {
            episodes: self.airings(works, from, until),
            status: AiringStatus::Ready,
        }
    }
}

/// How far an airing answer can be trusted, as Home draws it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AiringStatus {
    /// The episodes are known (possibly none).
    #[default]
    Ready,
    /// Nothing yet: the first read runs.
    Loading,
    /// The read failed and nothing earlier is kept.
    Failed,
}

/// What an [`AiringSource`] answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiringAnswer {
    /// The episodes, in any order.
    pub episodes: Vec<Airing>,
    /// Whether they can be trusted yet.
    pub status: AiringStatus,
}

/// No airing times: what the app uses without a tracker.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAiring;

impl AiringSource for NoAiring {
    fn airings(&self, _: &[RemoteKey], _: SystemTime, _: SystemTime) -> Vec<Airing> {
        Vec::new()
    }
}

/// A fixed timetable, for tests and previews.
#[derive(Debug, Clone, Default)]
pub struct FixedAiring(pub Vec<Airing>);

impl AiringSource for FixedAiring {
    fn airings(&self, works: &[RemoteKey], from: SystemTime, until: SystemTime) -> Vec<Airing> {
        self.0
            .iter()
            .filter(|a| works.contains(&a.work) && a.at >= from && a.at < until)
            .copied()
            .collect()
    }
}

/// How many slides the Spotlight holds.
pub const SPOTLIGHT_SLIDES: usize = 6;

/// How far back airing times are read to tell how far behind a work is.
pub const LOOKBACK: std::time::Duration = std::time::Duration::from_hours(7 * 24);

/// The line on a slide that says why it is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    /// The next episode airs later today, at this time.
    AirsToday {
        /// The episode number.
        episode: u32,
        /// When it airs.
        at: SystemTime,
    },
    /// Episodes that aired and are not watched yet.
    Behind(u32),
    /// Chapters on disk that are not read yet.
    NewChapters(u32),
    /// Nothing new: the next episode or chapter, by number.
    UpNext(u32),
}

impl Chip {
    /// Whether the chip reports something new, which ranks a slide first.
    #[must_use]
    pub fn is_news(self) -> bool {
        !matches!(self, Self::UpNext(_))
    }
}

/// One Spotlight slide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slide {
    /// The work.
    pub item: Item,
    /// Why it is there.
    pub chip: Chip,
}

/// The screen a card's main action opens. Every work has a page, so no
/// card is ever dead; a manga with files opens straight in the reader.
#[must_use]
pub fn open_target(item: &Item) -> Route {
    match play_target(item) {
        Some(route) => route,
        None => Route::Work(item.key),
    }
}

/// Where Play or Continue goes, if the work can be played or read here:
/// the reader for a manga with files. `None` hides the button. Anime has
/// no player until milestone 3.
#[must_use]
pub fn play_target(item: &Item) -> Option<Route> {
    (item.tab == MediaKind::Manga && item.on_disk).then_some(Route::Reader(item.key))
}

/// The local date of `at` in `tz`.
pub(crate) fn local_date(at: SystemTime, tz: &TimeZone) -> Option<Date> {
    Timestamp::try_from(at)
        .ok()
        .map(|t| t.to_zoned(tz.clone()).date())
}

fn chip_for(item: &Item, airings: &[Airing], now: SystemTime, tz: &TimeZone) -> Chip {
    let mine = |a: &&Airing| item.remote == Some(a.work);
    if item.tab == MediaKind::Anime {
        let aired = airings
            .iter()
            .filter(mine)
            .filter(|a| a.at <= now)
            .map(|a| a.episode)
            .max();
        // Only a show being watched can be behind; a planned one is not.
        if let Some(latest) = aired
            && latest > item.progress
            && matches!(
                item.status,
                ListStatus::Current | ListStatus::Repeating | ListStatus::Paused
            )
        {
            return Chip::Behind(latest - item.progress);
        }
        let today = local_date(now, tz);
        let next = airings
            .iter()
            .filter(mine)
            .filter(|a| a.at > now && local_date(a.at, tz) == today)
            .min_by_key(|a| a.at);
        if let Some(a) = next {
            return Chip::AirsToday {
                episode: a.episode,
                at: a.at,
            };
        }
    } else if let Some(local) = &item.local {
        let p = &local.progress;
        let unread = p.chapters_total.saturating_sub(p.chapters_completed);
        if unread > 0 && (p.chapters_completed > 0 || item.progress > 0) {
            return Chip::NewChapters(unread);
        }
    }
    Chip::UpNext(item.progress + 1)
}

fn in_progress(status: ListStatus) -> bool {
    matches!(status, ListStatus::Current | ListStatus::Repeating)
}

/// The works whose airing times Home needs: anime in the user's lists.
#[must_use]
pub fn airing_works(items: &[Item]) -> Vec<RemoteKey> {
    items
        .iter()
        .filter(|i| i.tab == MediaKind::Anime)
        .filter_map(|i| i.remote)
        .collect()
}

/// The Spotlight: up to [`SPOTLIGHT_SLIDES`] works in progress or with
/// something new, anime first and the two kinds taking turns. Within a
/// kind, news comes first, then the most recent activity. Paused works
/// never show.
#[must_use]
pub fn spotlight(items: &[Item], airings: &[Airing], now: SystemTime, tz: &TimeZone) -> Vec<Slide> {
    let mut by_kind: Vec<Vec<Slide>> = MediaKind::ALL
        .into_iter()
        .map(|tab| {
            let mut slides: Vec<Slide> = items
                .iter()
                .filter(|i| i.tab == tab)
                .filter(|i| {
                    !matches!(
                        i.status,
                        ListStatus::Completed | ListStatus::Dropped | ListStatus::Paused
                    )
                })
                .filter_map(|i| {
                    let chip = chip_for(i, airings, now, tz);
                    (in_progress(i.status) || chip.is_news()).then(|| Slide {
                        item: i.clone(),
                        chip,
                    })
                })
                .collect();
            slides.sort_by(|a, b| {
                b.chip
                    .is_news()
                    .cmp(&a.chip.is_news())
                    .then_with(|| b.item.activity.cmp(&a.item.activity))
                    .then_with(|| a.item.title.cmp(&b.item.title))
            });
            slides.reverse();
            slides
        })
        .collect();
    let mut out = Vec::new();
    while out.len() < SPOTLIGHT_SLIDES && by_kind.iter().any(|k| !k.is_empty()) {
        for kind in &mut by_kind {
            if out.len() < SPOTLIGHT_SLIDES
                && let Some(slide) = kind.pop()
            {
                out.push(slide);
            }
        }
    }
    out
}

/// One episode on a day card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayEpisode {
    /// The work, from the user's lists.
    pub item: Item,
    /// The episode number.
    pub episode: u32,
    /// When it airs.
    pub at: SystemTime,
}

/// One day of "This week".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    /// The local date.
    pub date: Date,
    /// What airs that day, earliest first.
    pub episodes: Vec<DayEpisode>,
}

/// When the local day of `date` starts.
fn day_start(date: Date, tz: &TimeZone) -> Option<SystemTime> {
    date.to_zoned(tz.clone())
        .ok()
        .map(|z| SystemTime::from(z.timestamp()))
}

/// The span of `days` local days from the start of `first`. Days are
/// counted on the calendar, so a span across a daylight saving change is
/// an hour shorter or longer than `days` times 24 hours.
#[must_use]
pub fn days_span(first: Date, days: i64, tz: &TimeZone) -> Option<(SystemTime, SystemTime)> {
    let end = first.checked_add(jiff::Span::new().days(days)).ok()?;
    Some((day_start(first, tz)?, day_start(end, tz)?))
}

/// The span "This week" covers: from the start of today, seven days.
#[must_use]
pub fn week_span(now: SystemTime, tz: &TimeZone) -> Option<(SystemTime, SystemTime)> {
    days_span(local_date(now, tz)?, 7, tz)
}

/// How long until what Home shows goes out of date: the next local
/// midnight, or the next airing after `now` if that comes first.
#[must_use]
pub fn next_refresh(
    airings: &[Airing],
    now: SystemTime,
    tz: &TimeZone,
) -> Option<std::time::Duration> {
    let tomorrow = local_date(now, tz)?.tomorrow().ok()?;
    let midnight = day_start(tomorrow, tz)?;
    let next = airings
        .iter()
        .map(|a| a.at)
        .filter(|at| *at > now)
        .min()
        .map_or(midnight, |at| at.min(midnight));
    next.duration_since(now).ok()
}

/// [`next_refresh`] for Home, whose "Airing" also changes when an episode
/// that just aired leaves it ([`JUST_AIRED`]).
#[must_use]
pub fn next_home_refresh(
    airings: &[Airing],
    now: SystemTime,
    tz: &TimeZone,
) -> Option<std::time::Duration> {
    let leaves = airings
        .iter()
        .filter_map(|a| a.at.checked_add(JUST_AIRED))
        .filter(|at| *at > now)
        .min()
        .and_then(|at| at.duration_since(now).ok());
    match (next_refresh(airings, now, tz), leaves) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Seven days from today, with the episodes of the user's works on each.
/// Airings of works not in `items` are dropped: a card always opens.
#[must_use]
pub fn week(items: &[Item], airings: &[Airing], now: SystemTime, tz: &TimeZone) -> Vec<Day> {
    let Some(today) = local_date(now, tz) else {
        return Vec::new();
    };
    let mut days: Vec<Day> = (0..7)
        .filter_map(|n| today.checked_add(jiff::Span::new().days(n)).ok())
        .map(|date| Day {
            date,
            episodes: Vec::new(),
        })
        .collect();
    for a in airings {
        let Some(item) = items.iter().find(|i| i.remote == Some(a.work)) else {
            continue;
        };
        let Some(date) = local_date(a.at, tz) else {
            continue;
        };
        if let Some(day) = days.iter_mut().find(|d| d.date == date) {
            day.episodes.push(DayEpisode {
                item: item.clone(),
                episode: a.episode,
                at: a.at,
            });
        }
    }
    for day in &mut days {
        day.episodes.sort_by_key(|e| e.at);
    }
    days
}

/// Works with files in the library folders, the newest files first.
#[must_use]
pub fn recently_added(items: &[Item], limit: usize) -> Vec<Item> {
    let mut out: Vec<&Item> = items
        .iter()
        .filter(|i| i.on_disk && i.added.is_some())
        .collect();
    out.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.title.cmp(&b.title)));
    out.into_iter().take(limit).cloned().collect()
}

/// How long an episode that aired and is not watched keeps its card in
/// "Airing", before the card moves on to the next episode.
pub const JUST_AIRED: std::time::Duration = std::time::Duration::from_hours(6);

/// How far ahead Home reads airing times at least: a week and a day, so
/// a weekly show whose episode today is watched still has its next one.
pub const AIRING_AHEAD: std::time::Duration = std::time::Duration::from_hours(8 * 24);

/// How many cards an in-progress grid holds: two rows of six.
pub const IN_PROGRESS_MAX: usize = 12;

/// A card of "Airing": a show being watched and its next episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiringCard {
    /// The work, from the user's lists.
    pub item: Item,
    /// The episode the card counts down to, or that just aired.
    pub episode: u32,
    /// When it airs, or aired.
    pub at: SystemTime,
    /// The newest episode that has aired, as far as is known.
    pub aired: u32,
    /// Episodes that aired and are not watched yet.
    pub behind: u32,
}

impl AiringCard {
    /// Whether the episode is the show's last.
    #[must_use]
    pub fn finale(&self) -> bool {
        self.item.total == Some(self.episode)
    }

    /// Whether the episode has aired already (and is not watched).
    #[must_use]
    pub fn out(&self, now: SystemTime) -> bool {
        self.at <= now
    }

    /// How much of what has aired is watched, 0 to 1; `None` before the
    /// first episode.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Episode counts.
    pub fn watched(&self) -> Option<f32> {
        (self.aired > 0).then(|| (self.item.progress as f32 / self.aired as f32).min(1.0))
    }
}

/// A card of an in-progress grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressCard {
    /// The work.
    pub item: Item,
    /// Chapters on disk not read yet, shown as a badge; 0 for none.
    pub new: u32,
}

/// What Home's sections show, each work in one list section only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    /// The Spotlight's slides.
    pub slides: Vec<Slide>,
    /// "Airing", soonest first.
    pub airing: Vec<AiringCard>,
    /// "Anime in progress": watched shows not in "Airing".
    pub anime: Vec<ProgressCard>,
    /// "Manga in progress".
    pub manga: Vec<ProgressCard>,
    /// "This week".
    pub days: Vec<Day>,
    /// "Recently added": works with new files not shown above.
    pub recent: Vec<Item>,
}

/// Chapters on disk that are not read yet, for a manga being read.
fn new_on_disk(item: &Item) -> u32 {
    item.local.as_ref().map_or(0, |local| {
        let p = &local.progress;
        let unread = p.chapters_total.saturating_sub(p.chapters_completed);
        if p.chapters_completed > 0 || item.progress > 0 {
            unread
        } else {
            0
        }
    })
}

/// The "Airing" card of `item`, if it is a show being watched with an
/// episode ahead in `airings`, or one that aired under [`JUST_AIRED`] ago
/// and is not watched.
fn airing_card(item: &Item, airings: &[Airing], now: SystemTime) -> Option<AiringCard> {
    if item.tab != MediaKind::Anime || !in_progress(item.status) {
        return None;
    }
    let work = item.remote?;
    let mine: Vec<&Airing> = airings.iter().filter(|a| a.work == work).collect();
    let latest = mine
        .iter()
        .filter(|a| a.at <= now)
        .map(|a| a.episode)
        .max()
        .unwrap_or(0);
    let since = now
        .checked_sub(JUST_AIRED)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let just = mine
        .iter()
        .filter(|a| a.at > since && a.at <= now && a.episode > item.progress)
        .min_by_key(|a| a.episode);
    let next = mine.iter().filter(|a| a.at > now).min_by_key(|a| a.at);
    let shown = just.or(next)?;
    // What has aired is at least everything before the episode shown,
    // even when it aired before the airing times read: the badge then
    // agrees with the bar after a long break.
    let aired = latest.max(shown.episode.saturating_sub(1));
    Some(AiringCard {
        item: item.clone(),
        episode: shown.episode,
        at: shown.at,
        aired,
        behind: aired.saturating_sub(item.progress),
    })
}

/// "Airing": the shows being watched or rewatched that have an episode
/// ahead, each once with its next episode, soonest first.
#[must_use]
pub fn airing(items: &[Item], airings: &[Airing], now: SystemTime) -> Vec<AiringCard> {
    let mut out: Vec<AiringCard> = items
        .iter()
        .filter_map(|i| airing_card(i, airings, now))
        .collect();
    out.sort_by(|a, b| {
        a.at.cmp(&b.at)
            .then_with(|| a.item.title.cmp(&b.item.title))
    });
    out
}

/// The works of `tab` being watched or read, most recent activity first,
/// leaving out those in `skip`.
fn in_progress_of(items: &[Item], tab: MediaKind, skip: &HashSet<WorkKey>) -> Vec<ProgressCard> {
    let mut out: Vec<&Item> = items
        .iter()
        .filter(|i| i.tab == tab && in_progress(i.status) && !skip.contains(&i.key))
        .collect();
    out.sort_by(|a, b| {
        b.activity
            .cmp(&a.activity)
            .then_with(|| a.title.cmp(&b.title))
    });
    out.into_iter()
        .take(IN_PROGRESS_MAX)
        .map(|i| ProgressCard {
            item: i.clone(),
            new: new_on_disk(i),
        })
        .collect()
}

/// Everything Home shows, for the sections in `shown`. A work is in one
/// list section at most: one still airing only in "Airing", the other
/// shows being watched in "Anime in progress", and "Recently added"
/// skips what an in-progress section above shows. A section that is
/// hidden takes no works away from the others. The Spotlight prefers
/// works no section below shows, and repeats one only for a slot nothing
/// else fills. Paused works show nowhere.
#[must_use]
pub fn feed(
    items: &[Item],
    airings: &[Airing],
    now: SystemTime,
    tz: &TimeZone,
    shown: &[HomeSection],
    recent: usize,
) -> Feed {
    let on = |s: HomeSection| shown.contains(&s);
    let items: Vec<Item> = items
        .iter()
        .filter(|i| i.status != ListStatus::Paused)
        .cloned()
        .collect();
    let all_airing = airing(&items, airings, now);
    let airing_keys: HashSet<WorkKey> = all_airing.iter().map(|c| c.item.key).collect();
    // An airing show leaves "Anime in progress" only for "Airing".
    let anime = if on(HomeSection::Airing) {
        in_progress_of(&items, MediaKind::Anime, &airing_keys)
    } else {
        in_progress_of(&items, MediaKind::Anime, &HashSet::new())
    };
    let manga = in_progress_of(&items, MediaKind::Manga, &HashSet::new());
    let days = week(&items, airings, now, tz);
    let mut above: HashSet<WorkKey> = HashSet::new();
    if on(HomeSection::Airing) {
        above.extend(airing_keys.iter().copied());
    }
    if on(HomeSection::AnimeInProgress) {
        above.extend(anime.iter().map(|c| c.item.key));
    }
    if on(HomeSection::MangaInProgress) {
        above.extend(manga.iter().map(|c| c.item.key));
    }
    let fresh: Vec<Item> = items
        .iter()
        .filter(|i| !above.contains(&i.key))
        .cloned()
        .collect();
    let recent = recently_added(&fresh, recent);
    let mut below = above;
    if on(HomeSection::RecentlyAdded) {
        below.extend(recent.iter().map(|i| i.key));
    }
    if on(HomeSection::ThisWeek) {
        below.extend(
            days.iter()
                .flat_map(|d| d.episodes.iter().map(|e| e.item.key)),
        );
    }
    let (unseen, seen): (Vec<Item>, Vec<Item>) =
        items.iter().cloned().partition(|i| !below.contains(&i.key));
    let mut slides = spotlight(&unseen, airings, now, tz);
    for slide in spotlight(&seen, airings, now, tz) {
        if slides.len() >= SPOTLIGHT_SLIDES {
            break;
        }
        slides.push(slide);
    }
    Feed {
        slides,
        airing: if on(HomeSection::Airing) {
            all_airing
        } else {
            Vec::new()
        },
        anime,
        manga,
        days,
        recent,
    }
}

/// When an "Airing" card's episode airs, as the card says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// It aired this long ago.
    Ago(std::time::Duration),
    /// It airs in this long, under a day: a live countdown.
    In(std::time::Duration),
    /// It airs tomorrow, at this time.
    Tomorrow(SystemTime),
    /// It airs later this week, on this day, at this time.
    Day(Weekday, SystemTime),
}

const DAY: std::time::Duration = std::time::Duration::from_hours(24);
const MINUTE: std::time::Duration = std::time::Duration::from_secs(60);

/// How a card says when `at` is, seen at `now` in `tz`.
#[must_use]
pub fn when(at: SystemTime, now: SystemTime, tz: &TimeZone) -> When {
    match at.duration_since(now) {
        Err(e) => When::Ago(e.duration()),
        Ok(left) if left.is_zero() => When::Ago(left),
        Ok(left) if left < DAY => When::In(left),
        Ok(_) => {
            let tomorrow = local_date(now, tz).and_then(|d| d.tomorrow().ok());
            match local_date(at, tz) {
                Some(d) if Some(d) == tomorrow => When::Tomorrow(at),
                Some(d) => When::Day(d.weekday(), at),
                None => When::Tomorrow(at),
            }
        }
    }
}

/// How long until what [`when`] says of `at` changes: the minute of a
/// countdown or of an "aired ago", or the moment a day and a time turns
/// into a countdown. The day itself changes at midnight, when Home builds
/// again.
#[must_use]
pub fn next_tick(at: SystemTime, now: SystemTime) -> std::time::Duration {
    // Into the current minute, as a part of `d`.
    let into = |d: std::time::Duration| {
        std::time::Duration::from_nanos(
            u64::try_from(d.as_nanos() % MINUTE.as_nanos()).unwrap_or(0),
        )
    };
    match at.duration_since(now) {
        // "Aired 20 min ago" counts whole minutes up.
        Err(e) => MINUTE.saturating_sub(into(e.duration())),
        // "in 2h 10m" counts minutes down, rounded up.
        Ok(left) if left < DAY => {
            let r = into(left);
            if r.is_zero() { MINUTE } else { r }
        }
        Ok(left) => left.saturating_sub(DAY),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use domain::{
        ids::{FolderId, WorkId},
        library::{MediaKind as Kind, Work},
        progress::WorkProgress,
    };
    use tracker::{MediaKind as RKind, RemoteId};

    use super::*;
    use crate::{nav::WorkKey, services::model::LocalWork};

    const HOUR: Duration = Duration::from_secs(3600);

    /// 2026-12-16, a Wednesday, 12:00 UTC.
    fn noon() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_hours(499_284)
    }

    fn key(id: u64) -> RemoteKey {
        RemoteKey {
            kind: RKind::Anime,
            id: RemoteId(id),
        }
    }

    pub(crate) fn anime(id: u64, title: &str, status: ListStatus, progress: u32) -> Item {
        Item {
            key: WorkKey::Remote(key(id)),
            tab: MediaKind::Anime,
            title: title.into(),
            status,
            custom_lists: Vec::new(),
            progress,
            total: Some(12),
            on_disk: false,
            remote: Some(key(id)),
            entry: None,
            local: None,
            cover: None,
            activity: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(id)),
            added: None,
        }
    }

    pub(crate) fn manga(id: i64, title: &str, total: u32, done: u32, added: u64) -> Item {
        let local = LocalWork {
            work: Work {
                id: WorkId::from_raw(id),
                folder: FolderId::from_raw(1),
                kind: Kind::Manga,
                title: title.into(),
                path: title.into(),
                missing_since: None,
            },
            progress: WorkProgress {
                work: WorkId::from_raw(id),
                chapters_total: total,
                chapters_completed: done,
                highest_completed: None,
                last_read: None,
                updated_at: None,
            },
            link: None,
            cover: None,
            link_cover: None,
            added: None,
        };
        Item {
            key: WorkKey::Local(WorkId::from_raw(id)),
            tab: MediaKind::Manga,
            title: title.into(),
            status: if done > 0 {
                ListStatus::Current
            } else {
                ListStatus::Planning
            },
            custom_lists: Vec::new(),
            progress: done,
            total: Some(total),
            on_disk: true,
            remote: None,
            entry: None,
            local: Some(local),
            cover: None,
            activity: None,
            added: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(added)),
        }
    }

    fn titles(slides: &[Slide]) -> Vec<&str> {
        slides.iter().map(|s| s.item.title.as_str()).collect()
    }

    #[test]
    fn the_spotlight_takes_turns_anime_first_and_stops_at_six() {
        let mut items: Vec<Item> = (1..=5)
            .map(|n| anime(n, &format!("Anime {n}"), ListStatus::Current, 1))
            .collect();
        items.extend((1..=5).map(|n| manga(n, &format!("Manga {n}"), 9, 2, 0)));
        let slides = spotlight(&items, &[], noon(), &TimeZone::UTC);
        assert_eq!(slides.len(), SPOTLIGHT_SLIDES);
        let tabs: Vec<_> = slides.iter().map(|s| s.item.tab).collect();
        assert_eq!(
            tabs,
            [
                MediaKind::Anime,
                MediaKind::Manga,
                MediaKind::Anime,
                MediaKind::Manga,
                MediaKind::Anime,
                MediaKind::Manga
            ]
        );
        // Most recent activity first among anime.
        assert_eq!(slides[0].item.title, "Anime 5");
    }

    #[test]
    fn news_ranks_first_and_brings_in_works_not_in_progress() {
        let items = vec![
            anime(1, "Kite Season", ListStatus::Current, 3),
            anime(2, "Quiet Station", ListStatus::Current, 5),
            anime(3, "Paper Moon", ListStatus::Current, 2),
            anime(4, "Old Harbour", ListStatus::Completed, 12),
            anime(5, "Someday", ListStatus::Planning, 0),
        ];
        let airings = vec![
            // Quiet Station: episode 6 airs today at 18:00.
            Airing {
                work: key(2),
                episode: 6,
                at: noon() + HOUR * 6,
            },
            // Paper Moon: episode 3 aired yesterday, one behind.
            Airing {
                work: key(3),
                episode: 3,
                at: noon() - HOUR * 20,
            },
            // A finished work's news is not shown.
            Airing {
                work: key(4),
                episode: 13,
                at: noon() - HOUR,
            },
        ];
        let slides = spotlight(&items, &airings, noon(), &TimeZone::UTC);
        assert_eq!(
            titles(&slides),
            ["Paper Moon", "Quiet Station", "Kite Season"]
        );
        assert_eq!(slides[0].chip, Chip::Behind(1));
        assert_eq!(
            slides[1].chip,
            Chip::AirsToday {
                episode: 6,
                at: noon() + HOUR * 6
            }
        );
        assert_eq!(slides[2].chip, Chip::UpNext(4));
    }

    #[test]
    fn an_episode_tomorrow_is_not_today() {
        let items = vec![anime(1, "Kite Season", ListStatus::Current, 3)];
        let airings = vec![Airing {
            work: key(1),
            episode: 4,
            at: noon() + HOUR * 13,
        }];
        let slides = spotlight(&items, &airings, noon(), &TimeZone::UTC);
        assert_eq!(slides[0].chip, Chip::UpNext(4));
        // Ten hours behind UTC, 01:00 tomorrow UTC is still today.
        let west = TimeZone::fixed(jiff::tz::offset(-10));
        let slides = spotlight(&items, &airings, noon(), &west);
        assert!(matches!(slides[0].chip, Chip::AirsToday { episode: 4, .. }));
    }

    #[test]
    fn a_planned_show_is_never_behind_and_a_paused_one_never_shows() {
        let items = vec![
            anime(1, "Someday", ListStatus::Planning, 0),
            anime(2, "On Hold", ListStatus::Paused, 1),
        ];
        let aired = |id, episode| Airing {
            work: key(id),
            episode,
            at: noon() - HOUR,
        };
        let slides = spotlight(&items, &[aired(1, 3), aired(2, 3)], noon(), &TimeZone::UTC);
        assert!(slides.is_empty(), "{:?}", titles(&slides));
    }

    #[test]
    fn home_refreshes_at_midnight_or_the_next_airing() {
        let tz = TimeZone::UTC;
        assert_eq!(next_refresh(&[], noon(), &tz), Some(HOUR * 12));
        let at = |h: i32| Airing {
            work: key(1),
            episode: 1,
            at: if h >= 0 {
                noon() + HOUR * h.unsigned_abs()
            } else {
                noon() - HOUR * h.unsigned_abs()
            },
        };
        assert_eq!(next_refresh(&[at(30), at(3)], noon(), &tz), Some(HOUR * 3));
        assert_eq!(next_refresh(&[at(20)], noon(), &tz), Some(HOUR * 12));
        // An episode that aired two hours ago leaves "Airing" in four;
        // the schedule has nothing to do then.
        assert_eq!(next_home_refresh(&[at(-2)], noon(), &tz), Some(HOUR * 4));
        assert_eq!(next_refresh(&[at(-2)], noon(), &tz), Some(HOUR * 12));
        assert_eq!(next_home_refresh(&[at(3)], noon(), &tz), Some(HOUR * 3));
    }

    #[test]
    fn the_week_spans_a_daylight_saving_change() {
        // Central European time; summer time starts on 28 March 2027.
        let tz = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 2027-03-25, a Thursday, 12:00 UTC.
        let now = SystemTime::UNIX_EPOCH + Duration::from_hours(499_284 + 99 * 24);
        let (from, until) = week_span(now, &tz).unwrap();
        assert_eq!(until.duration_since(from).unwrap(), HOUR * (7 * 24 - 1));
        let days = week(&[], &[], now, &tz);
        assert_eq!(days.len(), 7);
        assert_eq!(days[0].date, jiff::civil::date(2027, 3, 25));
        assert_eq!(days[6].date, jiff::civil::date(2027, 3, 31));
    }

    #[test]
    fn unread_chapters_on_disk_are_news() {
        let items = vec![
            manga(1, "Lantern Atlas", 10, 7, 0),
            manga(2, "Salt Road", 4, 0, 0),
        ];
        let slides = spotlight(&items, &[], noon(), &TimeZone::UTC);
        assert_eq!(titles(&slides), ["Lantern Atlas"]);
        assert_eq!(slides[0].chip, Chip::NewChapters(3));
    }

    #[test]
    fn every_card_opens_a_page_and_play_shows_only_when_it_can_read() {
        let book = manga(1, "Lantern Atlas", 10, 7, 0);
        let show = anime(1, "Kite Season", ListStatus::Current, 3);
        assert_eq!(play_target(&book), Some(Route::Reader(book.key)));
        assert_eq!(open_target(&book), Route::Reader(book.key));
        assert_eq!(play_target(&show), None);
        assert_eq!(open_target(&show), Route::Work(show.key));
    }

    #[test]
    fn the_week_has_seven_local_days_and_only_my_works() {
        let items = vec![anime(1, "Kite Season", ListStatus::Current, 3)];
        let airings = vec![
            Airing {
                work: key(1),
                episode: 5,
                at: noon() + HOUR * 50,
            },
            Airing {
                work: key(1),
                episode: 4,
                at: noon() + HOUR * 2,
            },
            Airing {
                work: key(99),
                episode: 1,
                at: noon() + HOUR,
            },
        ];
        let days = week(&items, &airings, noon(), &TimeZone::UTC);
        assert_eq!(days.len(), 7);
        assert_eq!(days[0].date, jiff::civil::date(2026, 12, 16));
        assert_eq!(days[6].date, jiff::civil::date(2026, 12, 22));
        assert_eq!(days[0].episodes.len(), 1, "the unknown work is dropped");
        assert_eq!(days[0].episodes[0].episode, 4);
        assert_eq!(days[2].episodes[0].episode, 5);
        let (from, until) = week_span(noon(), &TimeZone::UTC).unwrap();
        assert_eq!(until.duration_since(from).unwrap(), HOUR * 24 * 7);
    }

    #[test]
    fn fixed_airing_answers_only_for_the_works_and_span_asked() {
        let source = FixedAiring(vec![
            Airing {
                work: key(1),
                episode: 1,
                at: noon(),
            },
            Airing {
                work: key(2),
                episode: 1,
                at: noon(),
            },
        ]);
        assert_eq!(
            source
                .airings(&[key(1)], noon() - HOUR, noon() + HOUR)
                .len(),
            1
        );
        assert_eq!(
            source.airings(&[key(1)], noon() + HOUR, noon() + HOUR * 2),
            []
        );
        assert_eq!(
            NoAiring.airings(&[key(1)], noon() - HOUR, noon() + HOUR),
            []
        );
    }

    #[test]
    fn recently_added_is_newest_first_and_only_on_disk() {
        let items = vec![
            manga(1, "Old", 1, 0, 10),
            manga(2, "New", 1, 0, 30),
            manga(3, "Middle", 1, 0, 20),
            anime(4, "Tracker only", ListStatus::Current, 1),
        ];
        let added: Vec<_> = recently_added(&items, 2)
            .into_iter()
            .map(|i| i.title)
            .collect();
        assert_eq!(added, ["New", "Middle"]);
    }

    #[test]
    fn a_show_that_is_caught_up_is_not_behind() {
        let items = vec![anime(1, "Kite Season", ListStatus::Current, 3)];
        let airings = vec![Airing {
            work: key(1),
            episode: 3,
            at: noon() - HOUR,
        }];
        let slides = spotlight(&items, &airings, noon(), &TimeZone::UTC);
        assert_eq!(slides[0].chip, Chip::UpNext(4), "no \"0 behind\" chip");
    }

    #[test]
    fn a_rewatch_is_in_progress_and_can_be_behind() {
        let items = vec![
            anime(1, "Second Lap", ListStatus::Repeating, 2),
            anime(2, "Catching Up", ListStatus::Repeating, 1),
        ];
        let airings = vec![Airing {
            work: key(2),
            episode: 4,
            at: noon() - HOUR,
        }];
        let slides = spotlight(&items, &airings, noon(), &TimeZone::UTC);
        assert_eq!(titles(&slides), ["Catching Up", "Second Lap"]);
        assert_eq!(slides[0].chip, Chip::Behind(3));
        // In progress with no news: still a slide.
        assert_eq!(slides[1].chip, Chip::UpNext(3));
    }

    #[test]
    fn a_tracker_only_work_is_never_recently_added() {
        let mut remote = anime(4, "Tracker only", ListStatus::Current, 1);
        remote.added = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(99));
        let items = vec![manga(1, "On disk", 1, 0, 10), remote];
        let added: Vec<_> = recently_added(&items, 5)
            .into_iter()
            .map(|i| i.title)
            .collect();
        assert_eq!(added, ["On disk"]);
    }

    const ALL: [HomeSection; 7] = HomeSection::ALL;

    fn on_air(id: u64, episode: u32, at: SystemTime) -> Airing {
        Airing {
            work: key(id),
            episode,
            at,
        }
    }

    fn keys<T>(cards: &[T], item: impl Fn(&T) -> &Item) -> Vec<&str> {
        cards.iter().map(|c| item(c).title.as_str()).collect()
    }

    #[test]
    fn a_show_airing_and_watched_is_only_in_airing() {
        let items = vec![
            anime(1, "Kite Season", ListStatus::Current, 7),
            anime(2, "Quiet Station", ListStatus::Current, 5),
            anime(3, "Second Lap", ListStatus::Repeating, 2),
        ];
        let airings = vec![
            on_air(1, 8, noon() - HOUR * 30),
            on_air(1, 9, noon() + HOUR * 2),
            on_air(3, 3, noon() + HOUR),
        ];
        let feed = feed(&items, &airings, noon(), &TimeZone::UTC, &ALL, 16);
        assert_eq!(
            keys(&feed.airing, |c| &c.item),
            ["Second Lap", "Kite Season"]
        );
        assert_eq!(keys(&feed.anime, |c| &c.item), ["Quiet Station"]);
        let kite = &feed.airing[1];
        assert_eq!((kite.episode, kite.aired, kite.behind), (9, 8, 1));
        assert_eq!(kite.watched(), Some(7.0 / 8.0));
        // With Airing hidden, its shows are in Anime in progress: a hidden
        // section takes no works from the others.
        let without: Vec<_> = ALL
            .into_iter()
            .filter(|s| *s != HomeSection::Airing)
            .collect();
        let feed = super::feed(&items, &airings, noon(), &TimeZone::UTC, &without, 16);
        assert_eq!(feed.airing, []);
        assert_eq!(
            keys(&feed.anime, |c| &c.item),
            ["Second Lap", "Quiet Station", "Kite Season"]
        );
    }

    #[test]
    fn an_episode_that_just_aired_stays_for_six_hours() {
        let items = vec![anime(1, "Snow Gorge", ListStatus::Current, 5)];
        let airings = vec![
            on_air(1, 6, noon() - HOUR * 2),
            on_air(1, 7, noon() + HOUR * 166),
        ];
        let card = &airing(&items, &airings, noon())[0];
        assert_eq!(card.episode, 6);
        assert!(card.out(noon()));
        let later = noon() + HOUR * 3;
        assert_eq!(airing(&items, &airings, later)[0].episode, 6);
        let gone = noon() + HOUR * 4 + Duration::from_secs(1);
        assert_eq!(airing(&items, &airings, gone)[0].episode, 7, "next date");
        // Watched: on to the next one at once.
        let watched = vec![anime(1, "Snow Gorge", ListStatus::Current, 6)];
        assert_eq!(airing(&watched, &airings, noon())[0].episode, 7);
    }

    #[test]
    fn a_just_aired_episode_is_gone_at_exactly_six_hours() {
        let items = vec![anime(1, "Snow Gorge", ListStatus::Current, 5)];
        let aired = noon() - HOUR;
        let airings = vec![on_air(1, 6, aired), on_air(1, 7, aired + HOUR * 168)];
        let edge = aired + JUST_AIRED;
        // A tick before: Windows clocks count in 100 ns, so less is no time.
        let before = edge - Duration::from_nanos(100);
        assert_eq!(airing(&items, &airings, before)[0].episode, 6);
        assert_eq!(
            airing(&items, &airings, edge)[0].episode,
            7,
            "at the refresh instant itself the card has moved on"
        );
        assert_eq!(
            next_home_refresh(&airings, aired, &TimeZone::UTC),
            Some(JUST_AIRED),
            "Home builds again then"
        );
    }

    #[test]
    fn behind_counts_what_aired_before_a_long_break() {
        // Watched 3; the read starts after episode 7, so the last aired
        // one is not in it. The next is episode 8.
        let items = vec![anime(1, "Long Break", ListStatus::Current, 3)];
        let card = &airing(&items, &[on_air(1, 8, noon() + HOUR)], noon())[0];
        assert_eq!(card.aired, 7);
        assert_eq!(card.behind, 4, "the badge agrees with the bar");
        assert_eq!(card.watched(), Some(3.0 / 7.0));
    }

    #[test]
    fn the_last_episode_is_the_finale() {
        let items = vec![anime(1, "Koi in Winter", ListStatus::Current, 11)];
        let card = &airing(&items, &[on_air(1, 12, noon() + HOUR)], noon())[0];
        assert!(card.finale());
        assert_eq!(card.behind, 0);
    }

    #[test]
    fn paused_works_show_nowhere() {
        let mut paused = manga(9, "On Hold", 10, 3, 500);
        paused.status = ListStatus::Paused;
        let items = vec![
            anime(1, "Paused Show", ListStatus::Paused, 1),
            paused,
            anime(2, "Kite Season", ListStatus::Current, 1),
        ];
        let airings = vec![on_air(1, 3, noon() + HOUR), on_air(1, 2, noon() - HOUR)];
        let feed = feed(&items, &airings, noon(), &TimeZone::UTC, &ALL, 16);
        let everywhere: Vec<&str> = keys(&feed.slides, |s| &s.item)
            .into_iter()
            .chain(keys(&feed.airing, |c| &c.item))
            .chain(keys(&feed.anime, |c| &c.item))
            .chain(keys(&feed.manga, |c| &c.item))
            .chain(keys(&feed.recent, |i| i))
            .chain(
                feed.days
                    .iter()
                    .flat_map(|d| d.episodes.iter().map(|e| e.item.title.as_str())),
            )
            .collect();
        assert!(
            !everywhere.contains(&"Paused Show") && !everywhere.contains(&"On Hold"),
            "{everywhere:?}"
        );
    }

    #[test]
    fn new_files_are_a_badge_in_progress_not_recently_added() {
        let items = vec![
            manga(1, "Ink and Iron", 34, 31, 900),
            manga(2, "Rust Garden", 12, 0, 800),
        ];
        let feed = feed(&items, &[], noon(), &TimeZone::UTC, &ALL, 16);
        assert_eq!(keys(&feed.manga, |c| &c.item), ["Ink and Iron"]);
        assert_eq!(feed.manga[0].new, 3);
        assert_eq!(keys(&feed.recent, |i| i), ["Rust Garden"]);
        // With Manga in progress hidden, Recently added shows it again.
        let without: Vec<_> = ALL
            .into_iter()
            .filter(|s| *s != HomeSection::MangaInProgress)
            .collect();
        let feed = super::feed(&items, &[], noon(), &TimeZone::UTC, &without, 16);
        assert_eq!(keys(&feed.recent, |i| i), ["Ink and Iron", "Rust Garden"]);
    }

    #[test]
    fn the_spotlight_prefers_works_not_shown_below() {
        // Two in progress (shown below) and one planned with new chapters.
        let mut planned = manga(3, "Planned Book", 10, 2, 0);
        planned.status = ListStatus::Planning;
        planned.on_disk = false;
        let items = vec![
            anime(1, "Kite Season", ListStatus::Current, 1),
            manga(2, "Ink and Iron", 9, 2, 0),
            planned,
        ];
        let feed = feed(&items, &[], noon(), &TimeZone::UTC, &ALL, 16);
        assert_eq!(
            keys(&feed.slides, |s| &s.item)[0],
            "Planned Book",
            "the work no section shows comes first"
        );
        // The other slots are filled with works shown below.
        assert_eq!(feed.slides.len(), 3);
        let only_below = vec![anime(1, "Kite Season", ListStatus::Current, 1)];
        let feed = super::feed(&only_below, &[], noon(), &TimeZone::UTC, &ALL, 16);
        assert_eq!(keys(&feed.slides, |s| &s.item), ["Kite Season"], "a repeat");
    }

    #[test]
    fn in_progress_is_most_recent_first_and_holds_two_rows() {
        let items: Vec<Item> = (1..=20)
            .map(|n| anime(n, &format!("Show {n}"), ListStatus::Current, 1))
            .collect();
        let feed = feed(&items, &[], noon(), &TimeZone::UTC, &ALL, 16);
        assert_eq!(feed.anime.len(), IN_PROGRESS_MAX);
        assert_eq!(feed.anime[0].item.title, "Show 20");
    }

    #[test]
    fn the_countdown_says_minutes_under_a_day_then_the_day() {
        let tz = TimeZone::UTC;
        let m = |n: u64| Duration::from_secs(60 * n);
        assert_eq!(when(noon() + m(130), noon(), &tz), When::In(m(130)));
        assert_eq!(when(noon() - m(20), noon(), &tz), When::Ago(m(20)));
        // 2026-12-17 05:30: under a day, still a countdown.
        assert!(matches!(when(noon() + HOUR * 17, noon(), &tz), When::In(_)));
        let tomorrow = noon() + HOUR * 29;
        assert_eq!(when(tomorrow, noon(), &tz), When::Tomorrow(tomorrow));
        let saturday = noon() + HOUR * 72;
        assert_eq!(
            when(saturday, noon(), &tz),
            When::Day(Weekday::Saturday, saturday)
        );
    }

    #[test]
    fn the_countdown_ticks_once_a_minute() {
        let s = Duration::from_secs;
        // 2h 10m left: "in 2h 10m" until 2h 09m.
        assert_eq!(next_tick(noon() + s(7800), noon()), s(60));
        assert_eq!(next_tick(noon() + s(7830), noon()), s(30));
        assert_eq!(next_tick(noon() - s(1210), noon()), s(50));
        // Two days off: nothing changes until it is a day off.
        assert_eq!(next_tick(noon() + HOUR * 48, noon()), HOUR * 24);
    }
}
