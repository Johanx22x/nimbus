// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Schedule screen's data and layout. Pure: no I/O, no GPUI.
//!
//! # The data seam
//!
//! Airing times reach the screen through [`ScheduleSource`]: one call per
//! window on screen, with a [`Query`] that says whose works to ask about.
//!
//! - [`Query::Works`] carries the user's works, picked by [`my_works`],
//!   so the rule for which lists count lives here, in [`counts_as_mine`].
//! - [`Query::Everything`] asks for every work that airs in the window.
//!   The source names the works it returns in [`Listing::title`], as they
//!   need not be in the library.
//!
//! The call never blocks: a source backed by the network answers from
//! what it has and says, in [`Schedule::pending`], that a read is still
//! under way. The screen asks again when the services announce new data
//! ([`super::Changed::Upstream`]). It may fail: such a source answers
//! [`ScheduleError::Offline`] when it cannot reach the tracker, and marks
//! an answer cut short with [`Schedule::truncated`].
//!
//! With a tracker the app uses the catalogue's source
//! ([`super::airing::CatalogSchedule`]); without one, [`FromAiring`] over
//! Home's [`AiringSource`], which answers [`Query::Works`] and has nothing
//! for [`Query::Everything`]. Tests use [`FixedSchedule`].
//!
//! # Days and weeks
//!
//! Times are shown in the system time zone. A week is the calendar week,
//! Monday to Sunday ([`week_start`]): seven local days, measured as
//! Home's "This week" is ([`home::days_span`]), though that one starts
//! today. A week that crosses a daylight saving change is an hour short
//! or long and every episode still lands on its local day. The month grid
//! runs Monday to Sunday too, with the days of the neighbouring months
//! that fill its first and last rows.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::SystemTime,
};

use jiff::{Span, civil::Date, tz::TimeZone};
use tracker::{ListStatus, MediaFormat, sync::WorkKey as RemoteKey};

use super::{
    home::{self, Airing, AiringSource},
    library::Item,
    session::SessionState,
};
use crate::nav::{MediaKind, Route, WorkKey};

/// How the schedule is laid out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum View {
    /// Seven day columns. The default.
    #[default]
    Week,
    /// A calendar month.
    Month,
}

/// Whose works the schedule shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scope {
    /// Works on the user's lists. The default.
    #[default]
    Mine,
    /// Every work that airs.
    Everything,
}

/// Whether a work on a list with `status` shows under "My lists": the
/// shows being watched (a rewatch too) or planned, so a planned show's
/// premiere is on the schedule. Paused, finished and dropped shows are
/// not (ADR 0012).
#[must_use]
pub fn counts_as_mine(status: ListStatus) -> bool {
    matches!(
        status,
        ListStatus::Current | ListStatus::Repeating | ListStatus::Planning
    )
}

/// The works "My lists" asks airing times for: anime on the tracker whose
/// list [`counts_as_mine`].
#[must_use]
pub fn my_works(items: &[Item]) -> Vec<RemoteKey> {
    items
        .iter()
        .filter(|i| i.tab == MediaKind::Anime && counts_as_mine(i.status))
        .filter_map(|i| i.remote)
        .collect()
}

/// What a [`ScheduleSource`] is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    /// The episodes of these works.
    Works(Vec<RemoteKey>),
    /// Every episode that airs.
    Everything,
}

impl Query {
    /// The query for `scope` over the user's `items`.
    #[must_use]
    pub fn for_scope(scope: Scope, items: &[Item]) -> Self {
        match scope {
            Scope::Mine => Self::Works(my_works(items)),
            Scope::Everything => Self::Everything,
        }
    }
}

/// One episode a source returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The work, episode and time.
    pub airing: Airing,
    /// The work's title, if the source knows it. Works in the library show
    /// the library's title, so a source may leave this out for them.
    pub title: Option<String>,
    /// The work's cover, if the source sent one: already checked against
    /// the image hosts and the adult setting like the rest of the listing.
    pub cover: Option<tracker::ImageUrl>,
    /// The work's wide banner, if the source sent one, checked like the
    /// cover.
    pub banner: Option<tracker::ImageUrl>,
    /// How many episodes the work has, if known: "Episode 11 of 12", and
    /// which episode is the finale.
    pub episodes: Option<u32>,
    /// How the work is released (TV, film, ...), if known.
    pub format: Option<MediaFormat>,
}

/// What a source answered for one window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schedule {
    /// The episodes it has, in any order.
    pub listings: Vec<Listing>,
    /// A read for the window is still under way: the source will have
    /// more, or newer, episodes when the services announce new data.
    /// Without listings the screen shows that it is loading; with some it
    /// draws them meanwhile.
    pub pending: bool,
    /// More episodes air in the window than the source could read: what
    /// there is shows, with a note that it is incomplete.
    pub truncated: bool,
}

impl Schedule {
    /// A complete answer of `listings`.
    #[must_use]
    pub fn ready(listings: Vec<Listing>) -> Self {
        Self {
            listings,
            pending: false,
            truncated: false,
        }
    }
}

/// Why the schedule could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleError {
    /// The tracker could not be reached.
    Offline,
    /// The tracker answered with an error, described for the log.
    Failed(String),
}

/// Where the schedule's airing times come from.
///
/// [`ScheduleSource::airing`] never blocks: it answers from what the source
/// has, and a source that reads the network starts the read elsewhere and
/// says it is [`Schedule::pending`].
pub trait ScheduleSource: Send + Sync {
    /// The episodes that air in `from..until` for `query`.
    ///
    /// # Errors
    ///
    /// [`ScheduleError`] when the times cannot be read.
    fn airing(
        &self,
        query: &Query,
        from: SystemTime,
        until: SystemTime,
    ) -> Result<Schedule, ScheduleError>;
}

/// The schedule from Home's [`AiringSource`]: the user's works only.
/// [`Query::Everything`] gets nothing until the tracker-backed source
/// replaces this one.
#[derive(Clone)]
pub struct FromAiring(pub Arc<dyn AiringSource>);

impl ScheduleSource for FromAiring {
    fn airing(
        &self,
        query: &Query,
        from: SystemTime,
        until: SystemTime,
    ) -> Result<Schedule, ScheduleError> {
        Ok(Schedule::ready(match query {
            Query::Works(works) => self
                .0
                .airings(works, from, until)
                .into_iter()
                .map(|airing| Listing {
                    airing,
                    title: None,
                    cover: None,
                    banner: None,
                    episodes: None,
                    format: None,
                })
                .collect(),
            Query::Everything => Vec::new(),
        }))
    }
}

/// A fixed timetable, for tests and previews: [`Query::Works`] gets the
/// listings of those works, [`Query::Everything`] all of them.
#[derive(Debug, Clone, Default)]
pub struct FixedSchedule(pub Vec<Listing>);

impl ScheduleSource for FixedSchedule {
    fn airing(
        &self,
        query: &Query,
        from: SystemTime,
        until: SystemTime,
    ) -> Result<Schedule, ScheduleError> {
        Ok(Schedule::ready(
            self.0
                .iter()
                .filter(|l| match query {
                    Query::Works(works) => works.contains(&l.airing.work),
                    Query::Everything => true,
                })
                .filter(|l| l.airing.at >= from && l.airing.at < until)
                .cloned()
                .collect(),
        ))
    }
}

/// One episode on the schedule, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The work on the tracker.
    pub work: RemoteKey,
    /// The screen a click opens: the work's page.
    pub route: Route,
    /// The title to show.
    pub title: String,
    /// The file whose first page is the cover, for works on disk.
    pub cover: Option<PathBuf>,
    /// The cover the tracker sent with the work's list entry, for works
    /// on the user's lists; drawn when there is no file.
    pub cover_url: Option<tracker::ImageUrl>,
    /// The episode number.
    pub episode: u32,
    /// When it airs.
    pub at: SystemTime,
    /// The work is on the user's lists.
    pub mine: bool,
    /// The work's wide banner, for the week's episode cards.
    pub banner: Option<tracker::ImageUrl>,
    /// How many episodes the work has, if known.
    pub episodes: Option<u32>,
    /// How the work is released, if known.
    pub format: Option<MediaFormat>,
}

impl Entry {
    /// Whether the episode has aired by `now`.
    #[must_use]
    pub fn aired(&self, now: SystemTime) -> bool {
        self.at <= now
    }

    /// The work's first episode.
    #[must_use]
    pub fn premiere(&self) -> bool {
        self.episode == 1
    }

    /// The work's last episode, when its episode count is known.
    #[must_use]
    pub fn finale(&self) -> bool {
        self.episodes.is_some_and(|n| n > 0 && n == self.episode)
    }

    /// The episode as an [`Airing`].
    #[must_use]
    pub fn airing(&self) -> Airing {
        Airing {
            work: self.work,
            episode: self.episode,
            at: self.at,
        }
    }
}

/// How many entries one window keeps, earliest first. A busy month of
/// everything that airs is well under a thousand; past this the source is
/// answering nonsense, and the rest is dropped rather than laid out.
pub const WINDOW_LIMIT: usize = 5000;

/// The entries for `scope` from what a source returned for
/// `from..until`, earliest first.
///
/// "My lists" keeps only works on the user's lists whose status
/// [`counts_as_mine`]. "Everything" keeps every listing, marking the
/// user's own; a work in neither the library nor the listing's title has
/// no name to show and is left out. The source is not trusted: listings
/// outside the window are dropped, the same episode at the same time
/// shows once, and at most [`WINDOW_LIMIT`] are kept.
#[must_use]
pub fn entries(
    items: &[Item],
    scope: Scope,
    listings: &[Listing],
    from: SystemTime,
    until: SystemTime,
) -> Vec<Entry> {
    let mut by_key: HashMap<RemoteKey, &Item> = HashMap::with_capacity(items.len());
    for item in items {
        if let Some(key) = item.remote {
            // The first item for a key wins, as a search from the front would.
            by_key.entry(key).or_insert(item);
        }
    }
    let mut out: Vec<Entry> = listings
        .iter()
        .filter(|l| l.airing.at >= from && l.airing.at < until)
        .filter_map(|l| {
            let work = l.airing.work;
            let item = by_key.get(&work).copied();
            let mine = item.is_some_and(|i| counts_as_mine(i.status));
            if scope == Scope::Mine && !mine {
                return None;
            }
            let (route, title, cover, cover_url) = match item {
                Some(item) => (
                    home::open_target(item),
                    item.title.clone(),
                    item.cover.clone(),
                    // The list's cover first; a linked work whose entry is
                    // not held still has the listing's.
                    item.list_cover().or(l.cover.as_ref()).cloned(),
                ),
                None => (
                    Route::Work(WorkKey::Remote(work)),
                    l.title.clone().filter(|t| !t.is_empty())?,
                    None,
                    l.cover.clone(),
                ),
            };
            Some(Entry {
                work,
                route,
                title,
                cover,
                cover_url,
                episode: l.airing.episode,
                at: l.airing.at,
                mine,
                // The list's banner first, as for the cover.
                banner: item
                    .and_then(Item::list_banner)
                    .or(l.banner.as_ref())
                    .cloned(),
                episodes: l.episodes,
                format: l.format,
            })
        })
        .collect();
    // Before the sort: copies of one episode may carry different titles,
    // which the sort would set apart.
    let mut seen = HashSet::with_capacity(out.len());
    out.retain(|e| seen.insert((e.work, e.episode, e.at)));
    out.sort_by(|a, b| {
        a.at.cmp(&b.at)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.work.id.0.cmp(&b.work.id.0))
            .then_with(|| a.episode.cmp(&b.episode))
    });
    out.truncate(WINDOW_LIMIT);
    out
}

/// Puts each entry on its local day among `days`, which are consecutive.
/// Entries outside them are dropped; each day keeps the entries' order.
fn bucket(days: &[Date], entries: &[Entry], tz: &TimeZone) -> Vec<Vec<Entry>> {
    let index: HashMap<Date, usize> = days.iter().enumerate().map(|(i, d)| (*d, i)).collect();
    let mut out = vec![Vec::new(); days.len()];
    for e in entries {
        let Some(date) = home::local_date(e.at, tz) else {
            continue;
        };
        if let Some(&ix) = index.get(&date) {
            out[ix].push(e.clone());
        }
    }
    out
}

fn dates(first: Date, count: i64) -> Vec<Date> {
    (0..count)
        .filter_map(|n| first.checked_add(Span::new().days(n)).ok())
        .collect()
}

/// One day column of the week view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayColumn {
    /// The local date.
    pub date: Date,
    /// It is today.
    pub today: bool,
    /// The first [`COLUMN_LIMIT`] entries, earliest first.
    pub entries: Vec<Entry>,
    /// How many more air that day.
    pub more: usize,
}

/// How many entries a week column lists before "+N more": more than the
/// busiest real day, few enough that a column stays cheap to draw.
pub const COLUMN_LIMIT: usize = 60;

/// The week from `first`: seven days with what airs on each.
#[must_use]
pub fn week(first: Date, today: Date, entries: &[Entry], tz: &TimeZone) -> Vec<DayColumn> {
    let days = dates(first, 7);
    let buckets = bucket(&days, entries, tz);
    days.into_iter()
        .zip(buckets)
        .map(|(date, mut entries)| {
            let more = entries.len().saturating_sub(COLUMN_LIMIT);
            entries.truncate(COLUMN_LIMIT);
            DayColumn {
                date,
                today: date == today,
                entries,
                more,
            }
        })
        .collect()
}

/// How many entries a month cell lists before "+N more".
pub const CELL_LIMIT: usize = 3;

/// One cell of the month grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthCell {
    /// The local date.
    pub date: Date,
    /// The date is in the month shown, not a neighbouring one.
    pub in_month: bool,
    /// It is today.
    pub today: bool,
    /// The first [`CELL_LIMIT`] entries, earliest first.
    pub shown: Vec<Entry>,
    /// How many more air that day.
    pub more: usize,
    /// A work's first episode airs that day, shown or not.
    pub premiere: bool,
}

/// The Monday of `date`'s calendar week, which runs Monday to Sunday.
#[must_use]
pub fn week_start(date: Date) -> Date {
    let back = i64::from(date.weekday().to_monday_zero_offset());
    date.checked_sub(Span::new().days(back)).unwrap_or(date)
}

/// The Monday the grid of `month`'s month starts on: the first of the
/// month, or the last Monday of the month before.
#[must_use]
pub fn grid_start(month: Date) -> Date {
    week_start(month.first_of_month())
}

/// How many days the grid of `month`'s month has: whole weeks, from
/// [`grid_start`] to the Sunday on or after the month's last day.
#[must_use]
pub fn grid_days(month: Date) -> i64 {
    let first = month.first_of_month();
    let lead = i64::from(first.weekday().to_monday_zero_offset());
    let used = lead + i64::from(first.days_in_month());
    (used + 6) / 7 * 7
}

/// The month grid of `month`'s month, with what airs on each day.
#[must_use]
pub fn month(month: Date, today: Date, entries: &[Entry], tz: &TimeZone) -> Vec<MonthCell> {
    let days = dates(grid_start(month), grid_days(month));
    let buckets = bucket(&days, entries, tz);
    days.into_iter()
        .zip(buckets)
        .map(|(date, mut all)| {
            let more = all.len().saturating_sub(CELL_LIMIT);
            let premiere = all.iter().any(Entry::premiere);
            all.truncate(CELL_LIMIT);
            MonthCell {
                date,
                in_month: date.year() == month.year() && date.month() == month.month(),
                today: date == today,
                shown: all,
                more,
                premiere,
            }
        })
        .collect()
}

/// What the schedule shows and where: the view and the date it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Week or month.
    pub view: View,
    /// The week's Monday ([`week_start`]); in the month view, any day of
    /// the month.
    pub anchor: Date,
}

impl Cursor {
    /// The week view of the week with `today` in it.
    #[must_use]
    pub fn new(today: Date) -> Self {
        Self {
            view: View::Week,
            anchor: week_start(today),
        }
    }

    /// Moves one week or month back, or forward.
    pub fn step(&mut self, forward: bool) {
        let sign = if forward { 1 } else { -1 };
        let next = match self.view {
            View::Week => week_start(self.anchor).checked_add(Span::new().days(7 * sign)),
            View::Month => self
                .anchor
                .first_of_month()
                .checked_add(Span::new().months(sign)),
        };
        if let Ok(date) = next {
            self.anchor = date;
        }
    }

    /// Back to the week or month with `today` in it.
    pub fn today(&mut self, today: Date) {
        self.anchor = match self.view {
            View::Week => week_start(today),
            View::Month => today,
        };
    }

    /// Switches to `view`. A month opens on today's month if the week has
    /// today, else on the month most of the week is in (its Thursday's); a
    /// week opens on the week with today if the month has it, or else on
    /// the week with the month's first day.
    pub fn set_view(&mut self, view: View, today: Date) {
        if view == View::Month && self.view == View::Week {
            self.anchor = if self.on_today(today) {
                today
            } else {
                week_start(self.anchor)
                    .checked_add(Span::new().days(3))
                    .unwrap_or(self.anchor)
            };
        }
        if view == View::Week && self.view == View::Month {
            let first = self.anchor.first_of_month();
            self.anchor = week_start(if today.first_of_month() == first {
                today
            } else {
                first
            });
        }
        self.view = view;
    }

    /// Opens the week with `date` in it, as a click on a month cell does.
    pub fn open_day(&mut self, date: Date) {
        self.view = View::Week;
        self.anchor = week_start(date);
    }

    /// Whether the week or month on screen is the one with `today`: the
    /// week with today in it, or today's month.
    #[must_use]
    pub fn on_today(&self, today: Date) -> bool {
        match self.view {
            View::Week => week_start(self.anchor) == week_start(today),
            View::Month => self.anchor.first_of_month() == today.first_of_month(),
        }
    }

    /// The day changed from `was` to `now`: a schedule on the current
    /// period moves along with it; one the user moved away from stays.
    pub fn roll_over(&mut self, was: Date, now: Date) {
        if self.on_today(was) {
            self.today(now);
        }
    }

    /// The first day on screen and how many days there are.
    #[must_use]
    pub fn days(&self) -> (Date, i64) {
        match self.view {
            View::Week => (week_start(self.anchor), 7),
            View::Month => (grid_start(self.anchor), grid_days(self.anchor)),
        }
    }

    /// The span of time on screen, in `tz`.
    #[must_use]
    pub fn window(&self, tz: &TimeZone) -> Option<(SystemTime, SystemTime)> {
        let (first, days) = self.days();
        home::days_span(first, days, tz)
    }
}

/// The schedule for one window, laid out and ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// Seven day columns.
    Week(Vec<DayColumn>),
    /// The month grid.
    Month(Vec<MonthCell>),
}

/// What one answer of the source turns into: the layout, and what it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timetable {
    /// The view to draw.
    pub layout: Layout,
    /// How many entries the window has, drawn or counted in "+N more".
    pub count: usize,
    /// The episodes drawn, for the next redraw as one airs.
    pub drawn: Vec<Airing>,
    /// The source is still reading the window ([`Schedule::pending`]).
    pub pending: bool,
    /// The source could not read all of the window
    /// ([`Schedule::truncated`]).
    pub truncated: bool,
    /// The week's first episodes, earliest first, at most
    /// [`PREMIERE_LIMIT`]; none in the month view.
    pub premieres: Vec<Entry>,
}

/// How many premieres the week lists under its columns.
pub const PREMIERE_LIMIT: usize = 24;

/// Lays out what the source answered for `cursor`'s window. All of it, so
/// it runs off the UI thread with the answer.
#[must_use]
pub fn build(
    items: &[Item],
    scope: Scope,
    answer: &Schedule,
    cursor: Cursor,
    today: Date,
    tz: &TimeZone,
) -> Timetable {
    build_for(items, scope, None, answer, cursor, today, tz)
}

/// [`build`] with only the works released as `format`, when one is
/// given: a work whose format is not known is left out then.
#[must_use]
pub fn build_for(
    items: &[Item],
    scope: Scope,
    format: Option<MediaFormat>,
    answer: &Schedule,
    cursor: Cursor,
    today: Date,
    tz: &TimeZone,
) -> Timetable {
    let Some((from, until)) = cursor.window(tz) else {
        return Timetable::empty();
    };
    let mut all = entries(items, scope, &answer.listings, from, until);
    if let Some(format) = format {
        all.retain(|e| e.format == Some(format));
    }
    let premieres = match cursor.view {
        View::Week => all
            .iter()
            .filter(|e| e.premiere())
            .take(PREMIERE_LIMIT)
            .cloned()
            .collect(),
        View::Month => Vec::new(),
    };
    let layout = match cursor.view {
        View::Week => Layout::Week(week(week_start(cursor.anchor), today, &all, tz)),
        View::Month => Layout::Month(month(cursor.anchor, today, &all, tz)),
    };
    let drawn = match &layout {
        Layout::Week(days) => days
            .iter()
            .flat_map(|d| &d.entries)
            .map(Entry::airing)
            .collect(),
        Layout::Month(cells) => cells
            .iter()
            .flat_map(|c| &c.shown)
            .map(Entry::airing)
            .collect(),
    };
    Timetable {
        layout,
        count: all.len(),
        drawn,
        pending: answer.pending,
        truncated: answer.truncated,
        premieres,
    }
}

impl Timetable {
    /// Nothing to draw, and nothing more to come.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            layout: Layout::Week(Vec::new()),
            count: 0,
            drawn: Vec::new(),
            pending: false,
            truncated: false,
            premieres: Vec::new(),
        }
    }
}

/// What the screen shows in place of, or with, the schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The source has not answered yet, or has nothing yet and is still
    /// reading.
    Loading,
    /// "My lists" without an account: offer "Everything".
    NeedsAccount,
    /// The source failed: a quiet line with a retry.
    Failed,
    /// Nothing airs in the window for this scope.
    Empty(Scope),
    /// Something to show.
    Ready,
}

/// The state for `scope`, given the session and the laid-out answer for
/// the window on screen (`None` while it has not come).
#[must_use]
pub fn state(
    scope: Scope,
    session: &SessionState,
    answer: Option<&Result<Timetable, ScheduleError>>,
) -> State {
    if scope == Scope::Mine && *session == SessionState::SignedOut {
        return State::NeedsAccount;
    }
    match answer {
        None => State::Loading,
        Some(Ok(t)) if t.count == 0 && t.pending => State::Loading,
        Some(Err(_)) => State::Failed,
        Some(Ok(t)) if t.count == 0 => State::Empty(scope),
        Some(Ok(_)) => State::Ready,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use domain::ids::WorkId;
    use jiff::civil::date;
    use tracker::{MediaKind as RKind, RemoteId};

    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    /// 2026-12-17, a Thursday, 12:00 UTC.
    fn noon() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_hours(499_284 + 24)
    }

    /// `h` hours after 2026-12-17 00:00 UTC.
    fn at(h: u32) -> SystemTime {
        noon() - HOUR * 12 + HOUR * h
    }

    fn key(id: u64) -> RemoteKey {
        RemoteKey {
            kind: RKind::Anime,
            id: RemoteId(id),
        }
    }

    fn item(id: u64, title: &str, status: ListStatus) -> Item {
        Item {
            key: WorkKey::Remote(key(id)),
            tab: MediaKind::Anime,
            title: title.into(),
            status,
            custom_lists: Vec::new(),
            progress: 0,
            total: Some(12),
            on_disk: false,
            remote: Some(key(id)),
            entry: None,
            local: None,
            cover: None,
            activity: None,
            added: None,
        }
    }

    fn listing(id: u64, episode: u32, at: SystemTime, title: Option<&str>) -> Listing {
        Listing {
            airing: Airing {
                work: key(id),
                episode,
                at,
            },
            title: title.map(Into::into),
            cover: None,
            banner: None,
            episodes: None,
            format: None,
        }
    }

    fn entry(id: u64, at: SystemTime) -> Entry {
        Entry {
            work: key(id),
            route: Route::Work(WorkKey::Remote(key(id))),
            title: format!("Show {id}"),
            cover: None,
            cover_url: None,
            episode: 1,
            at,
            mine: true,
            banner: None,
            episodes: None,
            format: None,
        }
    }

    fn cet() -> TimeZone {
        TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()
    }

    fn ids(entries: &[Entry]) -> Vec<u64> {
        entries.iter().map(|e| e.work.id.0).collect()
    }

    #[test]
    fn watching_and_planning_count_as_mine_and_paused_does_not() {
        for (status, mine) in [
            (ListStatus::Current, true),
            (ListStatus::Repeating, true),
            (ListStatus::Paused, false),
            (ListStatus::Planning, true),
            (ListStatus::Completed, false),
            (ListStatus::Dropped, false),
        ] {
            assert_eq!(counts_as_mine(status), mine, "{status:?}");
        }
        let mut book = item(9, "A book", ListStatus::Current);
        book.tab = MediaKind::Manga;
        let items = vec![
            item(1, "Watching", ListStatus::Current),
            item(2, "Someday", ListStatus::Planning),
            item(3, "Done", ListStatus::Completed),
            item(4, "Gave up", ListStatus::Dropped),
            item(5, "On hold", ListStatus::Paused),
            book,
        ];
        assert_eq!(my_works(&items), [key(1), key(2)]);
        assert_eq!(
            Query::for_scope(Scope::Mine, &items),
            Query::Works(vec![key(1), key(2)])
        );
        assert_eq!(
            Query::for_scope(Scope::Everything, &items),
            Query::Everything
        );
    }

    #[test]
    fn completed_and_dropped_shows_stay_off_my_lists() {
        let items = vec![
            item(1, "Done", ListStatus::Completed),
            item(2, "Gave up", ListStatus::Dropped),
        ];
        let listings = vec![listing(1, 13, at(1), None), listing(2, 5, at(2), None)];
        assert_eq!(entries(&items, Scope::Mine, &listings, at(0), at(48)), []);
        let all = entries(&items, Scope::Everything, &listings, at(0), at(48));
        assert_eq!(ids(&all), [1, 2]);
        assert!(all.iter().all(|e| !e.mine), "not marked as mine either");
    }

    #[test]
    fn my_lists_keeps_only_my_works_and_everything_marks_them() {
        let items = vec![
            item(1, "Kite Season", ListStatus::Current),
            item(2, "Someday", ListStatus::Planning),
            item(3, "Old Harbour", ListStatus::Dropped),
        ];
        let listings = vec![
            listing(4, 1, at(20), Some("Paper Moon")),
            listing(1, 5, at(18), None),
            listing(2, 1, at(19), Some("Tracker title")),
            listing(3, 9, at(21), None),
            listing(5, 1, at(22), None),
        ];
        let mine = entries(&items, Scope::Mine, &listings, at(0), at(48));
        assert_eq!(ids(&mine), [1, 2], "earliest first, only my lists");
        assert_eq!(mine[1].title, "Someday", "the library's title wins");
        assert!(mine.iter().all(|e| e.mine));

        let all = entries(&items, Scope::Everything, &listings, at(0), at(48));
        assert_eq!(ids(&all), [1, 2, 4, 3], "the untitled unknown is dropped");
        let marks: Vec<bool> = all.iter().map(|e| e.mine).collect();
        assert_eq!(marks, [true, true, false, false]);
        assert_eq!(all[2].title, "Paper Moon");
    }

    #[test]
    fn entries_take_the_list_cover_else_the_listings() {
        let url = |p: &str| {
            tracker::ImageUrl::parse(
                &format!("https://img.example.test/{p}"),
                &["img.example.test"],
            )
        };
        let mut listed = item(1, "Kite Season", ListStatus::Current);
        let mut entry =
            tracker::fake::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 0);
        entry.cover = url("list/1.png");
        listed.entry = Some(entry);
        // Linked, but its entry is not held.
        let linked = item(2, "Someday", ListStatus::Planning);
        let with_cover = |id, title| Listing {
            cover: url(&format!("airing/{id}.png")),
            ..listing(id, 1, at(18), title)
        };
        let listings = vec![
            with_cover(1, None),
            with_cover(2, None),
            with_cover(4, Some("Paper Moon")),
            listing(5, 1, at(19), Some("Bare")),
        ];
        let all = entries(
            &[listed, linked],
            Scope::Everything,
            &listings,
            at(0),
            at(48),
        );
        let cover = |id: u64| {
            all.iter()
                .find(|e| e.work.id.0 == id)
                .and_then(|e| e.cover_url.clone())
        };
        assert_eq!(cover(1), url("list/1.png"), "the list's cover first");
        assert_eq!(cover(2), url("airing/2.png"), "else the listing's");
        assert_eq!(cover(4), url("airing/4.png"), "off the lists too");
        assert_eq!(cover(5), None);
    }

    #[test]
    fn an_entry_opens_its_work_page() {
        let mut linked = item(1, "Kite Season", ListStatus::Current);
        linked.key = WorkKey::Local(WorkId::from_raw(7));
        let items = vec![linked, item(2, "Someday", ListStatus::Planning)];
        let listings = vec![
            listing(1, 1, at(1), None),
            listing(2, 1, at(2), None),
            listing(3, 1, at(3), Some("Paper Moon")),
        ];
        let routes: Vec<Route> = entries(&items, Scope::Everything, &listings, at(0), at(48))
            .into_iter()
            .map(|e| e.route)
            .collect();
        assert_eq!(
            routes,
            [
                Route::Work(WorkKey::Local(WorkId::from_raw(7))),
                Route::Work(WorkKey::Remote(key(2))),
                Route::Work(WorkKey::Remote(key(3))),
            ]
        );
    }

    #[test]
    fn the_source_is_not_trusted_with_the_window_or_duplicates() {
        let items = vec![item(1, "Kite Season", ListStatus::Current)];
        let listings = vec![
            listing(1, 5, at(18), None),
            listing(1, 5, at(18), Some("Again")),
            listing(1, 6, at(18), None),
            listing(1, 4, at(0) - HOUR, None),
            listing(1, 7, at(24), None),
        ];
        let got = entries(&items, Scope::Mine, &listings, at(0), at(24));
        let eps: Vec<u32> = got.iter().map(|e| e.episode).collect();
        assert_eq!(eps, [5, 6], "one episode 5, nothing outside the day");

        // Only out-of-window answers leave the window empty.
        let cursor = Cursor::new(date(2026, 12, 17));
        let late = [listing(1, 9, at(24 * 30), None)];
        let t = build(
            &items,
            Scope::Mine,
            &Schedule::ready(late.to_vec()),
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        assert_eq!(t.count, 0);
        assert_eq!(
            state(Scope::Mine, &SessionState::Unknown, Some(&Ok(t))),
            State::Empty(Scope::Mine)
        );
    }

    #[test]
    fn copies_of_an_episode_under_other_titles_show_once() {
        let listings = vec![
            listing(1, 1, at(5), Some("A")),
            listing(2, 1, at(5), Some("B")),
            listing(1, 1, at(5), Some("C")),
        ];
        let got = entries(&[], Scope::Everything, &listings, at(0), at(24));
        let titles: Vec<&str> = got.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["A", "B"], "the first copy wins");
    }

    #[test]
    fn a_huge_answer_is_capped_per_window_and_per_column() {
        let items: Vec<Item> = (0..2000)
            .map(|n| item(n, &format!("Show {n}"), ListStatus::Current))
            .collect();
        // Fifty thousand listings, all on one day.
        let listings: Vec<Listing> = (0..50_000u32)
            .map(|n| {
                listing(
                    u64::from(n % 2000),
                    n,
                    at(1) + Duration::from_secs(u64::from(n)),
                    Some("x"),
                )
            })
            .collect();
        let all = entries(&items, Scope::Everything, &listings, at(0), at(24));
        assert_eq!(all.len(), WINDOW_LIMIT);
        assert!(
            all.windows(2).all(|w| w[0].at <= w[1].at),
            "the earliest kept"
        );
        let cursor = Cursor::new(date(2026, 12, 17));
        let t = build(
            &items,
            Scope::Everything,
            &Schedule::ready(listings.clone()),
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        let Layout::Week(days) = &t.layout else {
            panic!("a week");
        };
        // Thursday, the week's fourth day.
        assert_eq!(days[3].entries.len(), COLUMN_LIMIT);
        assert_eq!(days[3].more, WINDOW_LIMIT - COLUMN_LIMIT);
        assert_eq!(t.count, WINDOW_LIMIT);
        assert_eq!(t.drawn.len(), COLUMN_LIMIT, "only what is drawn");
    }

    #[test]
    fn the_layout_follows_the_view() {
        let items = vec![item(1, "Kite Season", ListStatus::Current)];
        let listings = [listing(1, 5, at(18), None)];
        let mut cursor = Cursor::new(date(2026, 12, 17));
        let t = build(
            &items,
            Scope::Mine,
            &Schedule::ready(listings.to_vec()),
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        assert!(matches!(&t.layout, Layout::Week(days) if days.len() == 7 && days[0].today));
        cursor.set_view(View::Month, cursor.anchor);
        let t = build(
            &items,
            Scope::Mine,
            &Schedule::ready(listings.to_vec()),
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        assert!(matches!(&t.layout, Layout::Month(cells) if cells.len() == 35));
        assert_eq!(t.drawn.len(), 1);
    }

    #[test]
    fn a_format_keeps_its_works_and_the_week_lists_its_premieres() {
        let listings: Vec<Listing> = [
            (1, 1, Some(MediaFormat::Tv), Some(12)),
            (2, 12, Some(MediaFormat::Tv), Some(12)),
            (3, 1, Some(MediaFormat::Movie), Some(1)),
            (4, 1, None, None),
        ]
        .into_iter()
        .map(|(id, episode, format, episodes)| Listing {
            episodes,
            format,
            ..listing(
                id,
                episode,
                at(18 + u32::try_from(id).unwrap()),
                Some("Show"),
            )
        })
        .collect();
        let mut cursor = Cursor::new(date(2026, 12, 17));
        let answer = Schedule::ready(listings);
        let all = build(
            &[],
            Scope::Everything,
            &answer,
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        assert_eq!(all.count, 4);
        assert_eq!(ids(&all.premieres), [1, 3, 4]);
        let tv = build_for(
            &[],
            Scope::Everything,
            Some(MediaFormat::Tv),
            &answer,
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        assert_eq!(tv.count, 2, "an unknown format is not TV");
        assert_eq!(ids(&tv.premieres), [1]);
        let Layout::Week(days) = &tv.layout else {
            panic!("a week");
        };
        let shown: Vec<&Entry> = days.iter().flat_map(|d| &d.entries).collect();
        assert!(shown[0].premiere() && !shown[0].finale());
        assert!(shown[1].finale() && !shown[1].premiere());
        let movie = build_for(
            &[],
            Scope::Everything,
            Some(MediaFormat::Movie),
            &answer,
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        let Layout::Week(days) = &movie.layout else {
            panic!("a week");
        };
        let one = days.iter().flat_map(|d| &d.entries).next().unwrap();
        assert!(one.premiere() && one.finale(), "a film is both");
        cursor.set_view(View::Month, cursor.anchor);
        let month = build(
            &[],
            Scope::Everything,
            &answer,
            cursor,
            cursor.anchor,
            &TimeZone::UTC,
        );
        assert!(month.premieres.is_empty(), "the month lists none");
    }

    #[test]
    fn midnight_moves_the_current_period_and_leaves_others() {
        let (was, now) = (date(2026, 12, 17), date(2026, 12, 18));
        let mut c = Cursor::new(was);
        c.roll_over(was, now);
        assert_eq!(c.anchor, date(2026, 12, 14), "still this week");
        assert!(c.on_today(now));
        // Sunday night into Monday: this week moves on to the next.
        c.roll_over(date(2026, 12, 20), date(2026, 12, 21));
        assert_eq!(c.anchor, date(2026, 12, 21), "this week follows today");
        c.step(true);
        c.roll_over(date(2026, 12, 21), date(2026, 12, 22));
        assert_eq!(c.anchor, date(2026, 12, 28), "next week stays put");
        let mut m = Cursor::new(was);
        m.set_view(View::Month, was);
        m.roll_over(date(2026, 12, 31), date(2027, 1, 1));
        assert_eq!(m.anchor.first_of_month(), date(2027, 1, 1), "into January");
        m.step(true);
        m.roll_over(date(2027, 1, 1), date(2027, 1, 2));
        assert_eq!(m.anchor, date(2027, 2, 1));
    }

    #[test]
    fn a_week_runs_monday_to_sunday() {
        let monday = date(2026, 12, 14);
        assert_eq!(week_start(monday), monday, "a Monday");
        assert_eq!(week_start(date(2026, 12, 20)), monday, "a Sunday");
        assert_eq!(week_start(date(2026, 12, 18)), monday, "mid-week");
        assert_eq!(
            week_start(date(2026, 12, 3)),
            date(2026, 11, 30),
            "across a month's end"
        );
        assert_eq!(
            week_start(date(2027, 1, 1)),
            date(2026, 12, 28),
            "across a year's end"
        );
        let days = week(monday, date(2026, 12, 18), &[], &TimeZone::UTC);
        let names: Vec<i8> = days
            .iter()
            .map(|d| d.date.weekday().to_monday_one_offset())
            .collect();
        assert_eq!(names, [1, 2, 3, 4, 5, 6, 7], "Monday to Sunday");
        let today: Vec<bool> = days.iter().map(|d| d.today).collect();
        assert_eq!(today, [false, false, false, false, true, false, false]);
        // A week cursor set on any of its days still shows from Monday.
        let mid = Cursor {
            view: View::Week,
            anchor: date(2026, 12, 17),
        };
        assert_eq!(mid.days(), (monday, 7));
        assert!(mid.on_today(date(2026, 12, 20)));
    }

    #[test]
    fn a_week_opens_the_month_of_today_or_of_most_of_its_days() {
        // Today Thursday 3 December: the week starts on 30 November, the
        // month is still December.
        let today = date(2026, 12, 3);
        let mut c = Cursor::new(today);
        assert_eq!(c.anchor, date(2026, 11, 30));
        c.set_view(View::Month, today);
        assert_eq!(c.anchor, today);
        assert_eq!(c.days().0, date(2026, 11, 30), "December's grid");
        // Today 1 January 2027: the week starts in December, the month is
        // January.
        let today = date(2027, 1, 1);
        let mut c = Cursor::new(today);
        c.set_view(View::Month, today);
        assert_eq!(c.anchor.first_of_month(), date(2027, 1, 1));
        assert!(c.on_today(today));
        // A past week browsed to, 27 April to 3 May 2026: mostly April.
        let mut c = Cursor::new(date(2026, 12, 17));
        c.anchor = date(2026, 4, 27);
        c.set_view(View::Month, date(2026, 12, 17));
        assert_eq!(c.anchor.first_of_month(), date(2026, 4, 1));
        // 28 September to 4 October 2026: mostly October.
        let mut c = Cursor::new(date(2026, 9, 28));
        c.set_view(View::Month, date(2026, 12, 17));
        assert_eq!(c.anchor.first_of_month(), date(2026, 10, 1));
    }

    #[test]
    fn the_week_reads_monday_to_next_monday_and_lays_out_both_ends() {
        // Friday 18 December 2026, 12:00 in Central Europe.
        let tz = cet();
        let local = |d: Date, h, m| {
            SystemTime::from(d.at(h, m, 0, 0).to_zoned(tz.clone()).unwrap().timestamp())
        };
        let today = date(2026, 12, 18);
        let cursor = Cursor::new(today);
        let (from, until) = cursor.window(&tz).unwrap();
        assert_eq!(from, local(date(2026, 12, 14), 0, 0));
        assert_eq!(until, local(date(2026, 12, 21), 0, 0));
        let items = vec![item(1, "Kite Season", ListStatus::Current)];
        let listings = [
            listing(1, 1, local(date(2026, 12, 14), 0, 30), None),
            listing(1, 2, local(date(2026, 12, 18), 9, 0), None),
            listing(1, 3, local(date(2026, 12, 20), 23, 30), None),
            listing(1, 4, local(date(2026, 12, 21), 0, 0), None),
            listing(1, 5, local(date(2026, 12, 13), 23, 59), None),
        ];
        let t = build(
            &items,
            Scope::Mine,
            &Schedule::ready(listings.to_vec()),
            cursor,
            today,
            &tz,
        );
        let Layout::Week(days) = &t.layout else {
            panic!("a week");
        };
        let episodes: Vec<Vec<u32>> = days
            .iter()
            .map(|d| d.entries.iter().map(|e| e.episode).collect())
            .collect();
        assert_eq!(
            episodes,
            [vec![1], vec![], vec![], vec![], vec![2], vec![], vec![3]],
            "Monday, today and Sunday; neither neighbouring week"
        );
        let now = local(today, 12, 0);
        assert!(days[0].entries[0].aired(now), "earlier this week");
        assert!(!days[6].entries[0].aired(now), "later this week");
        assert!(days[4].today);
    }

    #[test]
    fn homes_this_week_still_starts_today() {
        // Home's strip is seven days from today, whatever the weekday.
        let tz = cet();
        let friday = SystemTime::from(
            date(2026, 12, 18)
                .at(12, 0, 0, 0)
                .to_zoned(tz.clone())
                .unwrap()
                .timestamp(),
        );
        let (from, until) = home::week_span(friday, &tz).unwrap();
        assert_eq!(
            (from, until),
            home::days_span(date(2026, 12, 18), 7, &tz).unwrap()
        );
        let strip = home::week(&[], &[], friday, &tz);
        assert_eq!(strip.first().map(|d| d.date), Some(date(2026, 12, 18)));
        assert_eq!(strip.last().map(|d| d.date), Some(date(2026, 12, 24)));
    }

    #[test]
    fn an_episode_has_aired_from_its_time_on() {
        let e = entry(1, noon());
        assert!(!e.aired(noon() - Duration::from_secs(1)));
        assert!(e.aired(noon()));
        assert!(e.aired(noon() + HOUR));
    }

    #[test]
    fn the_week_buckets_local_days_across_the_new_year() {
        // 23:30 UTC on 31 December is already 1 January in Central Europe.
        let new_year = SystemTime::from(
            date(2026, 12, 31)
                .at(23, 30, 0, 0)
                .to_zoned(TimeZone::UTC)
                .unwrap()
                .timestamp(),
        );
        let es = [entry(1, new_year), entry(2, new_year + HOUR * 24)];
        let first = date(2026, 12, 29);
        let days = week(first, date(2026, 12, 30), &es, &cet());
        let dates: Vec<Date> = days.iter().map(|d| d.date).collect();
        assert_eq!(dates[0], date(2026, 12, 29));
        assert_eq!(dates[6], date(2027, 1, 4));
        assert_eq!(ids(&days[3].entries), [1], "1 January");
        assert_eq!(ids(&days[4].entries), [2]);
        assert!(days[2].entries.is_empty(), "not 31 December");
        let today: Vec<bool> = days.iter().map(|d| d.today).collect();
        assert_eq!(today, [false, true, false, false, false, false, false]);
        // In UTC the first one stays on 31 December.
        let days = week(first, date(2026, 12, 30), &es, &TimeZone::UTC);
        assert_eq!(ids(&days[2].entries), [1]);
    }

    #[test]
    fn the_week_buckets_local_days_across_a_daylight_saving_change() {
        // Summer time starts on Sunday 28 March 2027 at 02:00.
        let tz = cet();
        let local = |d: Date, h, m| {
            SystemTime::from(d.at(h, m, 0, 0).to_zoned(tz.clone()).unwrap().timestamp())
        };
        let es = [
            entry(1, local(date(2027, 3, 28), 23, 30)),
            entry(2, local(date(2027, 3, 29), 0, 30)),
            entry(3, local(date(2027, 3, 27), 23, 30)),
        ];
        // Thursday 25 March: the week is Monday 22 to Sunday 28.
        let mut cursor = Cursor::new(date(2027, 3, 25));
        assert_eq!(cursor.anchor, date(2027, 3, 22));
        let days = week(cursor.anchor, date(2027, 3, 25), &es, &tz);
        assert_eq!(ids(&days[5].entries), [3], "Saturday");
        assert_eq!(ids(&days[6].entries), [1], "Sunday, after the change");
        assert!(
            days.iter().all(|d| !ids(&d.entries).contains(&2)),
            "next Monday"
        );
        let (from, until) = cursor.window(&tz).unwrap();
        assert_eq!(until.duration_since(from).unwrap(), HOUR * (7 * 24 - 1));
        assert_eq!(from, local(date(2027, 3, 22), 0, 0));
        assert_eq!(until, local(date(2027, 3, 29), 0, 0));
        // Summer time ends on Sunday 31 October 2027 at 03:00: that week
        // is an hour long.
        let autumn = Cursor::new(date(2027, 10, 29));
        assert_eq!(autumn.anchor, date(2027, 10, 25));
        let (from, until) = autumn.window(&tz).unwrap();
        assert_eq!(until.duration_since(from).unwrap(), HOUR * (7 * 24 + 1));
        assert_eq!(until, local(date(2027, 11, 1), 0, 0));
        cursor.view = View::Month;
        let cells = month(cursor.anchor, cursor.anchor, &es, &tz);
        let on = |d| cells.iter().find(|c| c.date == d).unwrap();
        assert_eq!(ids(&on(date(2027, 3, 28)).shown), [1]);
        assert_eq!(ids(&on(date(2027, 3, 29)).shown), [2]);
        let (from, until) = cursor.window(&tz).unwrap();
        // March 2027 starts on a Monday: five weeks, to Sunday 4 April.
        assert_eq!(until.duration_since(from).unwrap(), HOUR * (35 * 24 - 1));
    }

    #[test]
    fn the_month_grid_fills_whole_weeks_with_the_neighbouring_months() {
        // December 2026 starts on a Tuesday and ends on a Thursday.
        let cells = month(date(2026, 12, 17), date(2026, 12, 17), &[], &TimeZone::UTC);
        assert_eq!(cells.len(), 35);
        assert_eq!(cells[0].date, date(2026, 11, 30));
        assert_eq!(cells[34].date, date(2027, 1, 3));
        let outside: Vec<Date> = cells
            .iter()
            .filter(|c| !c.in_month)
            .map(|c| c.date)
            .collect();
        assert_eq!(
            outside,
            [
                date(2026, 11, 30),
                date(2027, 1, 1),
                date(2027, 1, 2),
                date(2027, 1, 3)
            ]
        );
        let today: Vec<Date> = cells.iter().filter(|c| c.today).map(|c| c.date).collect();
        assert_eq!(today, [date(2026, 12, 17)]);
        // A month starting on a Sunday takes six rows.
        assert_eq!(grid_days(date(2026, 11, 5)), 42);
        assert_eq!(grid_start(date(2026, 11, 5)), date(2026, 10, 26));
        // February 2027 starts on a Monday and fills exactly four.
        assert_eq!(grid_days(date(2027, 2, 1)), 28);
        assert_eq!(grid_start(date(2027, 2, 1)), date(2027, 2, 1));
    }

    #[test]
    fn a_month_cell_lists_three_and_counts_the_rest() {
        let mut es: Vec<Entry> = (1..=5u32)
            .map(|n| entry(u64::from(n), at(10 + n)))
            .collect();
        es.extend((6..=8u32).map(|n| entry(u64::from(n), at(24 + n))));
        // On 1 January, in the trailing days of the December grid.
        es.push(entry(9, at(15 * 24 + 1)));
        let cells = month(date(2026, 12, 1), date(2026, 12, 17), &es, &TimeZone::UTC);
        let today = cells.iter().find(|c| c.today).unwrap();
        assert_eq!(ids(&today.shown), [1, 2, 3]);
        assert_eq!(today.more, 2);
        let next = cells.iter().find(|c| c.date == date(2026, 12, 18)).unwrap();
        assert_eq!((next.shown.len(), next.more), (3, 0), "exactly three");
        let jan = cells.iter().find(|c| c.date == date(2027, 1, 1)).unwrap();
        assert!(!jan.in_month);
        assert_eq!(ids(&jan.shown), [9], "neighbouring days still list");
    }

    #[test]
    fn previous_next_and_today_move_by_weeks_and_months() {
        let today = date(2026, 12, 17);
        let monday = date(2026, 12, 14);
        let mut c = Cursor::new(today);
        assert_eq!((c.view, c.anchor), (View::Week, monday));
        assert_eq!(c.days(), (monday, 7));
        c.step(true);
        assert_eq!(c.anchor, date(2026, 12, 21));
        assert!(!c.on_today(today));
        c.step(true);
        assert_eq!(c.anchor, date(2026, 12, 28), "into the new year");
        assert_eq!(c.days(), (date(2026, 12, 28), 7));
        c.step(false);
        c.step(false);
        c.step(false);
        assert_eq!(c.anchor, date(2026, 12, 7));
        c.today(today);
        assert_eq!(c.anchor, monday);
        assert!(c.on_today(today));

        c.set_view(View::Month, today);
        assert_eq!(c.view, View::Month);
        c.step(true);
        assert_eq!(c.anchor, date(2027, 1, 1));
        assert_eq!(c.days(), (date(2026, 12, 28), 35));
        c.step(false);
        c.step(false);
        assert_eq!(c.anchor, date(2026, 11, 1));
        c.set_view(View::Week, today);
        // November 2026 starts on a Sunday.
        assert_eq!(c.anchor, date(2026, 10, 26), "a month without today");
        c.set_view(View::Month, today);
        c.today(today);
        assert_eq!(c.anchor, today);
        c.set_view(View::Week, today);
        assert_eq!(c.anchor, monday, "the month with today opens on its week");

        c.set_view(View::Month, today);
        c.open_day(date(2026, 12, 3));
        assert_eq!((c.view, c.anchor), (View::Week, date(2026, 11, 30)));
        c.open_day(date(2026, 12, 20));
        assert_eq!(c.anchor, monday, "a Sunday opens the week it ends");
    }

    #[test]
    fn the_state_follows_the_account_and_the_answer() {
        let signed_in = SessionState::SignedIn {
            name: "reader".into(),
            avatar: None,
        };
        let out = SessionState::SignedOut;
        let table = |entries: Vec<Entry>| {
            let mut cursor = Cursor::new(date(2026, 12, 17));
            cursor.view = View::Week;
            let listings: Vec<Listing> = entries
                .iter()
                .map(|e| listing(e.work.id.0, e.episode, e.at, Some("Show")))
                .collect();
            build(
                &[],
                Scope::Everything,
                &Schedule::ready(listings.clone()),
                cursor,
                cursor.anchor,
                &TimeZone::UTC,
            )
        };
        let some = Ok(table(vec![entry(1, noon())]));
        let none = Ok(table(Vec::new()));
        let failed = Err(ScheduleError::Offline);
        assert_eq!(state(Scope::Mine, &signed_in, None), State::Loading);
        assert_eq!(state(Scope::Mine, &signed_in, Some(&some)), State::Ready);
        assert_eq!(
            state(Scope::Mine, &signed_in, Some(&none)),
            State::Empty(Scope::Mine)
        );
        assert_eq!(
            state(Scope::Everything, &signed_in, Some(&none)),
            State::Empty(Scope::Everything)
        );
        assert_eq!(state(Scope::Mine, &signed_in, Some(&failed)), State::Failed);
        // Still reading: loading while there is nothing, drawn once there
        // is something.
        let reading =
            |t: Result<Timetable, ScheduleError>| t.map(|t| Timetable { pending: true, ..t });
        assert_eq!(
            state(Scope::Mine, &signed_in, Some(&reading(none.clone()))),
            State::Loading
        );
        assert_eq!(
            state(Scope::Mine, &signed_in, Some(&reading(some.clone()))),
            State::Ready
        );
        assert_eq!(state(Scope::Mine, &out, Some(&some)), State::NeedsAccount);
        assert_eq!(state(Scope::Mine, &out, None), State::NeedsAccount);
        assert_eq!(state(Scope::Everything, &out, Some(&some)), State::Ready);
    }

    #[test]
    fn sources_answer_for_the_query_and_window() {
        let fixed = FixedSchedule(vec![
            listing(1, 1, at(1), None),
            listing(2, 1, at(2), Some("Paper Moon")),
            listing(1, 2, at(30), None),
        ]);
        let mine = fixed
            .airing(&Query::Works(vec![key(1)]), at(0), at(24))
            .unwrap();
        assert_eq!(mine, Schedule::ready(vec![listing(1, 1, at(1), None)]));
        let all = fixed.airing(&Query::Everything, at(0), at(24)).unwrap();
        assert_eq!(all.listings.len(), 2);

        let home = FromAiring(Arc::new(home::FixedAiring(vec![Airing {
            work: key(1),
            episode: 4,
            at: at(5),
        }])));
        let mine = home
            .airing(&Query::Works(vec![key(1)]), at(0), at(24))
            .unwrap();
        assert_eq!(mine, Schedule::ready(vec![listing(1, 4, at(5), None)]));
        assert_eq!(
            home.airing(&Query::Everything, at(0), at(24)),
            Ok(Schedule::default())
        );
    }
}
