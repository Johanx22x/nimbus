// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What Home shows, picked from the library: the Spotlight slides, the
//! seven days of "This week" and "Recently added". Pure: no I/O, no GPUI.
//!
//! Airing times come through [`AiringSource`]: the catalogue's cache
//! ([`super::airing::CatalogAiring`]) in the app, [`NoAiring`] without a
//! tracker, and [`FixedAiring`] in tests.

use std::time::SystemTime;

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use tracker::{ListStatus, sync::WorkKey as RemoteKey};

use super::library::Item;
use crate::nav::{MediaKind, Route};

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
/// kind, news comes first, then the most recent activity.
#[must_use]
pub fn spotlight(items: &[Item], airings: &[Airing], now: SystemTime, tz: &TimeZone) -> Vec<Slide> {
    let mut by_kind: Vec<Vec<Slide>> = MediaKind::ALL
        .into_iter()
        .map(|tab| {
            let mut slides: Vec<Slide> = items
                .iter()
                .filter(|i| i.tab == tab)
                .filter(|i| !matches!(i.status, ListStatus::Completed | ListStatus::Dropped))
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
            anime(3, "Paper Moon", ListStatus::Paused, 2),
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
    fn a_planned_show_is_never_behind() {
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
        assert_eq!(titles(&slides), ["On Hold"]);
        assert_eq!(slides[0].chip, Chip::Behind(2));
    }

    #[test]
    fn home_refreshes_at_midnight_or_the_next_airing() {
        let tz = TimeZone::UTC;
        assert_eq!(next_refresh(&[], noon(), &tz), Some(HOUR * 12));
        let at = |h| Airing {
            work: key(1),
            episode: 1,
            at: noon() + HOUR * h,
        };
        assert_eq!(next_refresh(&[at(30), at(3)], noon(), &tz), Some(HOUR * 3));
        assert_eq!(next_refresh(&[at(20)], noon(), &tz), Some(HOUR * 12));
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
}
