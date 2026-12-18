// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Schedule screen, as the approved prototype draws it: a week of day
//! columns or a month grid, for the user's lists or for everything that
//! airs, with previous, next and Today. The layout comes from
//! [`crate::services::schedule`]; this view asks the source for the
//! window on screen and draws what comes back.
//!
//! The source is the [`Schedules`] global, or, without it, Home's airing
//! source through [`crate::services::schedule::FromAiring`]. Results fade in; the system's
//! reduce-motion setting turns the fade off.

use std::time::{Duration, Instant, SystemTime};

use fluent_bundle::FluentArgs;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Entity, EventEmitter,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder as _, px,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};

use super::{Navigate, cover, ghost_button, headline, home::weekday, muted, primary_button};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services,
        catalog::ReadTag,
        home::{self, Airing},
        library::{self, Item},
        schedule::{
            self, Cursor, DayColumn, Entry, Layout, MonthCell, Query, ScheduleError, Scope, State,
            Timetable, View,
        },
        session::SessionState,
    },
    theme::Theme,
};

/// How long a new answer fades in.
pub const FADE: Duration = Duration::from_millis(200);

pub use crate::services::upstream::Schedules;

/// The fade a new answer gets, or none when the system asks for less
/// motion.
fn fade(cx: &App) -> Option<Animation> {
    (!cx.reduce_motion()).then(|| Animation::new(FADE))
}

/// Who an answer is for: the session, and what the catalogue reads
/// under, which also changes with the account's own content setting.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Viewer {
    session: SessionState,
    tag: Option<ReadTag>,
}

impl Viewer {
    fn of(services: &Services) -> Self {
        Self {
            session: services.status().session.clone(),
            tag: services.catalog().map(|c| c.tag()),
        }
    }
}

/// The Schedule screen.
pub struct ScheduleView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    cursor: Cursor,
    scope: Scope,
    /// The source's answer for the window on screen, laid out; `None`
    /// while asked.
    answer: Option<Result<Timetable, ScheduleError>>,
    /// Counts requests, so only the last one's answer is taken.
    generation: u64,
    fetch: Option<Task<()>>,
    /// Redraws when the next episode airs or the day changes.
    refresh: Option<Task<()>>,
    /// Who the last request was made for.
    session: Viewer,
    /// Who the answer shown was made for: an answer for anyone else is
    /// never drawn, as it may hold what they could see and the viewer now
    /// may not.
    answer_for: Option<Viewer>,
    /// Counts the answers that fade in: new windows and scopes only.
    fades: u64,
    /// The fade the last frame drew the schedule with, for tests.
    drawn_fade: Option<u64>,
    /// The screen is on top.
    visible: bool,
    /// What is shown is out of date: ask again when shown.
    stale: bool,
    /// The local date the window on screen was laid out for.
    laid_out_on: Date,
    /// How many times the refresh timer fired, for tests.
    ticks: usize,
    /// A test clock: a start time, moved along by the executor's clock
    /// from the instant it was read. The system clock without it.
    test_clock: Option<(SystemTime, Instant)>,
    tz: TimeZone,
    scroll: SmoothScrollHandle,
}

impl EventEmitter<Navigate> for ScheduleView {}

impl ScheduleView {
    /// The schedule over `services`, drawing covers through `images`, in
    /// the system time zone.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_clock(services, images, None, TimeZone::system(), cx)
    }

    pub(crate) fn with_clock(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        fixed_now: Option<SystemTime>,
        tz: TimeZone,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&services, |this, services, changed, cx| match changed {
            // The library changed, or new airing times may be in: ask
            // again, from what the source now has.
            Changed::Library | Changed::Upstream => this.refresh_data(cx),
            Changed::Status => {
                if Viewer::of(services.read(cx)) != this.session {
                    this.refresh_data(cx);
                }
                cx.notify();
            }
        })
        .detach();
        let session = Viewer::of(services.read(cx));
        let test_clock = fixed_now.map(|t| (t, cx.background_executor().now()));
        let today = home::local_date(fixed_now.unwrap_or_else(SystemTime::now), &tz)
            .unwrap_or_else(|| jiff::civil::date(1970, 1, 1));
        // Nothing is asked until the screen is shown.
        Self {
            services,
            images,
            cursor: Cursor::new(today),
            scope: Scope::default(),
            answer: None,
            generation: 0,
            fetch: None,
            refresh: None,
            session,
            answer_for: None,
            fades: 0,
            drawn_fade: None,
            visible: false,
            stale: true,
            laid_out_on: today,
            ticks: 0,
            test_clock,
            tz,
            scroll: SmoothScrollHandle::new(),
        }
    }

    /// The library, the session or the catalogue changed: ask again, or,
    /// while hidden, note that the answer is out of date.
    fn refresh_data(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.load(false, cx);
        } else {
            self.stale = true;
        }
    }

    /// The screen came on top or went behind another. A hidden schedule
    /// asks nothing and runs no timer; shown again, it catches up on what
    /// changed meanwhile.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if !visible {
            self.refresh = None;
            return;
        }
        let today = self.today(cx);
        let mut moved = false;
        if today != self.laid_out_on {
            let before = self.cursor;
            self.cursor.roll_over(self.laid_out_on, today);
            moved = self.cursor != before;
            self.stale = true;
        }
        if self.stale {
            // A window that moved on with the day is a new one: it fades in.
            self.load(moved || self.answer.is_none(), cx);
        } else {
            self.arm_refresh(cx);
        }
    }

    /// Whether the screen is seen.
    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The fade the last frame drew the schedule with, if any.
    #[must_use]
    pub fn drawn_fade(&self) -> Option<u64> {
        self.drawn_fade
    }

    /// Whether the redraw timer is set, for tests.
    #[must_use]
    pub fn refresh_armed(&self) -> bool {
        self.refresh.is_some()
    }

    fn now(&self, cx: &App) -> SystemTime {
        match self.test_clock {
            Some((start, at)) => {
                start + cx.background_executor().now().saturating_duration_since(at)
            }
            None => SystemTime::now(),
        }
    }

    fn today(&self, cx: &App) -> Date {
        home::local_date(self.now(cx), &self.tz).unwrap_or(self.cursor.anchor)
    }

    fn items(&self, cx: &App) -> Vec<Item> {
        let s = self.services.read(cx);
        MediaKind::ALL
            .into_iter()
            .flat_map(|tab| library::items(s.local(), s.remote(), tab))
            .collect()
    }

    /// Asks the source for the window on screen. `clear` drops what is
    /// shown, for a new window or scope; a refresh keeps it until the
    /// answer comes.
    fn load(&mut self, clear: bool, cx: &mut Context<Self>) {
        self.stale = false;
        self.generation += 1;
        let generation = self.generation;
        self.session = Viewer::of(self.services.read(cx));
        // Another viewer's answer goes at once, not when the new one comes.
        if clear || (self.answer.is_some() && self.answer_for.as_ref() != Some(&self.session)) {
            self.answer = None;
            self.fades += 1;
        }
        cx.notify();
        let Some((from, until)) = self.cursor.window(&self.tz) else {
            self.answer = Some(Ok(Timetable::empty()));
            self.answer_for = Some(self.session.clone());
            return;
        };
        let items = self.items(cx);
        let query = Query::for_scope(self.scope, &items);
        let source = Schedules::get(cx);
        let today = self.today(cx);
        self.laid_out_on = today;
        let (scope, cursor, tz) = (self.scope, self.cursor, self.tz.clone());
        // Replacing the task drops the request before it. The answer is
        // laid out off the UI thread too: a source may return a lot.
        self.fetch = Some(cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move {
                    let answer = source.airing(&query, from, until)?;
                    Ok(schedule::build(&items, scope, &answer, cursor, today, &tz))
                })
                .await;
            let _ = this.update(cx, |this, cx| this.apply(generation, answer, cx));
        }));
    }

    fn apply(
        &mut self,
        generation: u64,
        answer: Result<Timetable, ScheduleError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        if let Err(err) = &answer {
            tracing::warn!(?err, "the schedule could not be read");
        }
        self.answer = Some(answer);
        self.answer_for = Some(self.session.clone());
        self.arm_refresh(cx);
        cx.notify();
    }

    /// Sets the timer for the next change on screen: an episode drawn
    /// turning "aired", or midnight.
    fn arm_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            self.refresh = None;
            return;
        }
        let drawn: &[Airing] = match &self.answer {
            Some(Ok(t)) => &t.drawn,
            _ => &[],
        };
        let now = self.now(cx);
        self.refresh = home::next_refresh(drawn, now, &self.tz).map(|wait| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, Self::tick);
            })
        });
    }

    /// The refresh timer fired: redraw, and after midnight move the
    /// current week or month along with today and lay it out again.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticks += 1;
        let today = self.today(cx);
        if today == self.laid_out_on {
            self.arm_refresh(cx);
        } else {
            self.cursor.roll_over(self.laid_out_on, today);
            self.load(false, cx);
        }
        cx.notify();
    }

    /// How many times the refresh timer fired.
    #[must_use]
    pub fn ticks(&self) -> usize {
        self.ticks
    }

    /// What the screen shows now.
    #[must_use]
    pub fn state(&self, cx: &App) -> State {
        let services = self.services.read(cx);
        schedule::state(
            self.scope,
            &services.status().session,
            self.answer(services),
        )
    }

    /// The answer on hand, if it was made for who is looking now.
    fn answer(&self, services: &Services) -> Option<&Result<Timetable, ScheduleError>> {
        let current = self.answer_for.as_ref() == Some(&Viewer::of(services));
        self.answer.as_ref().filter(|_| current)
    }

    /// The view and the date it is on.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Whose works are shown.
    #[must_use]
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// Shows `scope`'s works.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.load(true, cx);
        }
    }

    /// Switches between the week and the month.
    pub fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.cursor.view != view {
            let today = self.today(cx);
            self.cursor.set_view(view, today);
            self.load(true, cx);
        }
    }

    /// One week or month back or forward.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.cursor.step(forward);
        self.load(true, cx);
    }

    /// Back to today.
    pub fn go_today(&mut self, cx: &mut Context<Self>) {
        let today = self.today(cx);
        self.cursor.today(today);
        self.load(true, cx);
    }

    fn open_day(&mut self, date: Date, cx: &mut Context<Self>) {
        self.cursor.open_day(date);
        self.load(true, cx);
    }
}

/// "18:30" in `tz`.
fn clock(at: SystemTime, tz: &TimeZone) -> String {
    Timestamp::try_from(at).map_or_else(
        |_| String::new(),
        |t| t.to_zoned(tz.clone()).strftime("%H:%M").to_string(),
    )
}

fn month_name(month: i8, short: bool, cx: &App) -> SharedString {
    let id = if short {
        format!("month-short-{month}")
    } else {
        format!("month-{month}")
    };
    // The id is built, so the i18n scan cannot see it: the test below
    // checks every month has both names.
    Translate::t(cx, &id)
}

/// "17 Dec", or "17 Dec 2026" `with_year`.
fn day_month(date: Date, with_year: bool, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("day", date.day());
    args.set("month", month_name(date.month(), true, cx).to_string());
    if with_year {
        args.set("year", date.year().to_string());
        cx.t_args("schedule-day-month-year", &args)
    } else {
        cx.t_args("schedule-day-month", &args)
    }
}

/// What the period button group says: the week's dates or the month.
fn period(cursor: Cursor, cx: &App) -> SharedString {
    match cursor.view {
        View::Week => {
            let last = cursor
                .anchor
                .checked_add(jiff::Span::new().days(6))
                .unwrap_or(cursor.anchor);
            // A week across New Year says which year each end is in.
            let years = cursor.anchor.year() != last.year();
            let mut args = FluentArgs::new();
            args.set("from", day_month(cursor.anchor, years, cx).to_string());
            args.set("until", day_month(last, years, cx).to_string());
            cx.t_args("schedule-week-range", &args)
        }
        View::Month => {
            let mut args = FluentArgs::new();
            args.set(
                "month",
                month_name(cursor.anchor.month(), false, cx).to_string(),
            );
            args.set("year", cursor.anchor.year().to_string());
            cx.t_args("schedule-month-title", &args)
        }
    }
}

impl ScheduleView {
    fn seg_button(
        id: &'static str,
        label: SharedString,
        on: bool,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .h(px(32.0))
            .px(px(14.0))
            .flex()
            .items_center()
            .rounded(px(7.0))
            .text_size(theme.text.small)
            .font_weight(FontWeight::SEMIBOLD)
            .when(on, |d| d.bg(c.border_strong).text_color(c.text))
            .when(!on, move |d| {
                d.text_color(c.text_muted)
                    .hover(move |s| s.text_color(c.text))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| pick(this, cx)))
            .child(label)
            .into_any_element()
    }

    fn segment(buttons: Vec<AnyElement>, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .p(theme.spacing.xs)
            .rounded(theme.radii.lg)
            .bg(theme.colors.surface)
            .children(buttons)
            .into_any_element()
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let mine = self.scope == Scope::Mine;
        let week = self.cursor.view == View::Week;
        let scope = Self::segment(
            vec![
                Self::seg_button(
                    "schedule-scope-mine",
                    cx.t("schedule-scope-mine"),
                    mine,
                    cx,
                    |this, cx| this.set_scope(Scope::Mine, cx),
                ),
                Self::seg_button(
                    "schedule-scope-all",
                    cx.t("schedule-scope-all"),
                    !mine,
                    cx,
                    |this, cx| this.set_scope(Scope::Everything, cx),
                ),
            ],
            cx,
        );
        let view = Self::segment(
            vec![
                Self::seg_button(
                    "schedule-view-week",
                    cx.t("schedule-view-week"),
                    week,
                    cx,
                    |this, cx| this.set_view(View::Week, cx),
                ),
                Self::seg_button(
                    "schedule-view-month",
                    cx.t("schedule-view-month"),
                    !week,
                    cx,
                    |this, cx| this.set_view(View::Month, cx),
                ),
            ],
            cx,
        );
        let nav = Self::segment(
            vec![
                Self::seg_button("schedule-prev", "‹".into(), false, cx, |this, cx| {
                    this.step(false, cx);
                }),
                Self::seg_button(
                    "schedule-today",
                    cx.t("schedule-today"),
                    false,
                    cx,
                    Self::go_today,
                ),
                Self::seg_button("schedule-next", "›".into(), false, cx, |this, cx| {
                    this.step(true, cx);
                }),
            ],
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(div().flex_1().child(headline(cx.t("schedule-title"), cx)))
                    .child(scope)
                    .child(view)
                    .child(nav),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(theme.spacing.md)
                    .child(
                        div()
                            .debug_selector(|| "schedule-period".into())
                            .text_size(theme.text.title)
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.colors.text)
                            .child(period(self.cursor, cx)),
                    )
                    .child(muted(cx.t("schedule-time-zone"), cx)),
            )
            .into_any_element()
    }

    fn entry_card(&self, d: usize, n: usize, e: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let route = e.route;
        let aired = e.aired(self.now(cx));
        let mark = e.mine && self.scope == Scope::Everything;
        let mut args = FluentArgs::new();
        args.set("episode", e.episode);
        let line = if aired {
            cx.t_args("schedule-aired", &args)
        } else {
            cx.t_args("schedule-episode", &args)
        };
        let art = cover::first_of(
            &e.title,
            &cover::sources(e.cover.as_deref(), e.cover_url.as_ref()),
            &self.images,
            false,
            theme.radii.sm,
            cx,
        );
        div()
            .id((SharedString::from(format!("schedule-entry-{d}")), n))
            .debug_selector(move || format!("schedule-entry-{d}-{n}"))
            .flex()
            .gap(theme.spacing.sm)
            .p(theme.spacing.sm)
            .rounded(theme.radii.md)
            .bg(c.surface_raised)
            .hover(move |s| s.bg(c.surface_raised))
            .when(aired, |d| d.opacity(0.55))
            .when(mark, |d| d.border_l_2().border_color(c.accent))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
            .child(
                div()
                    .flex_none()
                    .w(px(38.0))
                    .h(px(54.0))
                    .rounded(theme.radii.sm)
                    .overflow_hidden()
                    .child(art),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .font_weight(FontWeight::BOLD)
                            .text_color(c.accent)
                            .child(clock(e.at, &self.tz)),
                    )
                    .child({
                        let title = e.title.clone();
                        div()
                            .debug_selector(move || format!("schedule-title:{title}"))
                            .text_size(theme.text.small)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text)
                            .line_clamp(2)
                            .child(e.title.clone())
                    })
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .text_color(c.text_muted)
                            .child(line),
                    ),
            )
            .into_any_element()
    }

    fn week_view(&self, days: &[DayColumn], cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let columns: Vec<AnyElement> = days
            .iter()
            .enumerate()
            .map(|(d, day)| {
                let label: SharedString = if day.today {
                    cx.t("schedule-today")
                } else {
                    weekday(day.date.weekday(), cx)
                };
                let cards: Vec<AnyElement> = day
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(n, e)| self.entry_card(d, n, e, cx))
                    .collect();
                let empty = cards.is_empty();
                let today = day.today;
                let more = day.more;
                let mut more_args = FluentArgs::new();
                more_args.set("count", more);
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.sm)
                    .child(
                        div()
                            .when(today, |d| {
                                d.debug_selector(|| "schedule-today-column".into())
                            })
                            .flex()
                            .items_baseline()
                            .gap(theme.spacing.sm)
                            .px(theme.spacing.xs)
                            .py(px(6.0))
                            .border_b_2()
                            .border_color(if today { c.accent } else { c.border_strong })
                            .child(
                                div()
                                    .text_size(theme.text.body)
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if today { c.accent } else { c.text })
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(theme.text.small)
                                    .text_color(c.text_muted)
                                    .child(day_month(day.date, false, cx)),
                            ),
                    )
                    .children(cards)
                    .when(more > 0, |el| {
                        el.child(
                            div()
                                .debug_selector(move || format!("schedule-column-more-{d}"))
                                .px(theme.spacing.xs)
                                .text_size(theme.text.small)
                                .text_color(c.text_muted)
                                .child(cx.t_args("schedule-more", &more_args)),
                        )
                    })
                    .when(empty, |d| d.child(muted(cx.t("schedule-nothing"), cx)))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .gap(theme.spacing.md)
            .children(columns)
            .into_any_element()
    }

    /// One episode in a month cell. A click opens the work, not the day.
    fn mini(&self, i: usize, n: usize, e: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let route = e.route;
        let art = cover::first_of(
            &e.title,
            &cover::sources(e.cover.as_deref(), e.cover_url.as_ref()),
            &self.images,
            false,
            px(3.0),
            cx,
        );
        div()
            .id((SharedString::from(format!("schedule-mini-{i}")), n))
            .debug_selector(move || format!("schedule-mini-{i}-{n}"))
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .rounded(theme.radii.sm)
            .hover(move |s| s.bg(c.surface_raised))
            .text_size(px(11.0))
            .text_color(if e.mine { c.text } else { c.text_sub })
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(Navigate(route));
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(14.0))
                    .h(px(20.0))
                    .rounded(px(3.0))
                    .overflow_hidden()
                    .child(art),
            )
            .child(div().min_w_0().truncate().child(format!(
                "{} {}",
                clock(e.at, &self.tz),
                e.title
            )))
            .into_any_element()
    }

    fn month_view(&self, cells: &[MonthCell], cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let heads: Vec<AnyElement> = cells
            .iter()
            .take(7)
            .map(|cell| {
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(6.0))
                    .text_size(theme.text.small)
                    .font_weight(FontWeight::BOLD)
                    .text_color(c.text_muted)
                    .child(weekday(cell.date.weekday(), cx))
                    .into_any_element()
            })
            .collect();
        let mut rows: Vec<AnyElement> = Vec::new();
        for (r, week) in cells.chunks(7).enumerate() {
            let row: Vec<AnyElement> = week
                .iter()
                .enumerate()
                .map(|(k, cell)| {
                    let i = r * 7 + k;
                    let date = cell.date;
                    let minis: Vec<AnyElement> = cell
                        .shown
                        .iter()
                        .enumerate()
                        .map(|(n, e)| self.mini(i, n, e, cx))
                        .collect();
                    let more = cell.more;
                    let mut args = FluentArgs::new();
                    args.set("count", more);
                    div()
                        .id(("schedule-cell", i))
                        .debug_selector(move || format!("schedule-cell-{i}"))
                        .flex_1()
                        .min_w_0()
                        .min_h(px(110.0))
                        .p(theme.spacing.sm)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .rounded(theme.radii.md)
                        .bg(c.surface)
                        .hover(move |s| s.bg(c.surface_raised))
                        .when(cell.today, |d| d.border_1().border_color(c.accent))
                        .when(!cell.in_month, |d| d.opacity(0.35))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.open_day(date, cx)))
                        .child(
                            div()
                                .text_size(theme.text.small)
                                .font_weight(FontWeight::BOLD)
                                .text_color(if cell.today { c.accent } else { c.text })
                                .child(date.day().to_string()),
                        )
                        .children(minis)
                        .when(more > 0, |d| {
                            d.child(
                                div()
                                    .debug_selector(move || format!("schedule-more-{i}"))
                                    .text_size(px(11.0))
                                    .text_color(c.text_muted)
                                    .child(cx.t_args("schedule-more", &args)),
                            )
                        })
                        .into_any_element()
                })
                .collect();
            rows.push(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .children(row)
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(div().flex().gap(theme.spacing.sm).children(heads))
            .children(rows)
            .into_any_element()
    }

    fn body(&self, state: State, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let message = |id: &'static str, key: &str, cx: &mut Context<Self>| {
            div()
                .debug_selector(move || id.to_owned())
                .child(muted(cx.t(key), cx))
        };
        match state {
            State::Loading => {
                message("schedule-loading", "schedule-loading", cx).into_any_element()
            }
            State::NeedsAccount => div()
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(message(
                    "schedule-needs-account",
                    "schedule-needs-account",
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .gap(theme.spacing.sm)
                        .child(primary_button(
                            "schedule-show-everything",
                            cx.t("schedule-show-everything"),
                            cx,
                            cx.listener(|this, _, _, cx| this.set_scope(Scope::Everything, cx)),
                        ))
                        .child(ghost_button(
                            "schedule-sign-in",
                            cx.t("schedule-sign-in"),
                            cx,
                            cx.listener(|_, _, _, cx| cx.emit(Navigate(Route::Login))),
                        )),
                )
                .into_any_element(),
            State::Failed => div()
                .flex()
                .items_center()
                .gap(theme.spacing.md)
                .child(message("schedule-error", "schedule-error", cx))
                .child(ghost_button(
                    "schedule-retry",
                    cx.t("schedule-retry"),
                    cx,
                    cx.listener(|this, _, _, cx| this.load(true, cx)),
                ))
                .into_any_element(),
            State::Empty(Scope::Mine) => {
                message("schedule-empty-mine", "schedule-empty-mine", cx).into_any_element()
            }
            State::Empty(Scope::Everything) => {
                message("schedule-empty-all", "schedule-empty-all", cx).into_any_element()
            }
            State::Ready => {
                let Some(Ok(t)) = self.answer(self.services.read(cx)) else {
                    return div().into_any_element();
                };
                let view = match &t.layout {
                    Layout::Week(days) => self.week_view(days, cx),
                    Layout::Month(cells) => self.month_view(cells, cx),
                };
                if !t.truncated {
                    return view;
                }
                // Cut short by the source: what there is, and a quiet line.
                div()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.md)
                    .child(message("schedule-truncated", "schedule-truncated", cx))
                    .child(view)
                    .into_any_element()
            }
        }
    }
}

impl Render for ScheduleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let header = self.header(cx);
        let state = self.state(cx);
        let body = self.body(state, cx);
        // A new window or scope fades in; a quiet refresh of the same one
        // does not, nor anything under reduced motion.
        let animation = (state == State::Ready).then(|| fade(cx)).flatten();
        self.drawn_fade = animation.as_ref().map(|_| self.fades);
        let body = match animation {
            Some(animation) => div()
                .child(body)
                .with_animation(
                    ("schedule-fade", self.fades),
                    animation,
                    gpui::Styled::opacity,
                )
                .into_any_element(),
            None => body,
        };
        let content = div()
            .id("schedule")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .px(theme.spacing.xl + px(16.0))
            .pt(px(26.0))
            .pb(px(40.0))
            .child(header)
            .child(body);
        div()
            .size_full()
            .child(smooth_scroll(&self.scroll, content))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use jiff::civil::date;
    use tracker::{ListStatus, MediaKind as RKind, RemoteId, fake, sync::WorkKey as RemoteKey};

    use super::*;
    use crate::{
        desktop::portal::MotionPreference,
        i18n::{I18n, LOCALES},
        nav::WorkKey,
        prefs::Prefs,
        services::{
            model::RemoteSnapshot,
            schedule::{FixedSchedule, Listing, Schedule, ScheduleSource},
            sync::SyncStatus,
            worker::Event,
        },
        ui::library::tests::init,
    };

    const HOUR: Duration = Duration::from_secs(3600);

    /// 2026-12-17, a Thursday, 12:00 UTC.
    fn noon() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_hours(499_284 + 24)
    }

    fn key(id: u64) -> RemoteKey {
        RemoteKey {
            kind: RKind::Anime,
            id: RemoteId(id),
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
        }
    }

    /// A source whose answer the test sets, counting the calls.
    #[derive(Default)]
    struct Switch {
        answer: Mutex<Option<Result<Vec<Listing>, ScheduleError>>>,
        calls: Mutex<Vec<Query>>,
        /// Answer with everything, whatever the window, as a broken
        /// source might.
        ignore_window: bool,
        /// Say the read is still under way.
        pending: AtomicBool,
        /// Say the answer was cut short.
        truncated: AtomicBool,
    }

    impl ScheduleSource for Switch {
        fn airing(
            &self,
            query: &Query,
            from: SystemTime,
            until: SystemTime,
        ) -> Result<Schedule, ScheduleError> {
            self.calls.lock().unwrap().push(query.clone());
            let answer = match self.answer.lock().unwrap().clone() {
                Some(Ok(all)) if self.ignore_window => Ok(Schedule::ready(all)),
                Some(Ok(all)) => FixedSchedule(all).airing(query, from, until),
                Some(Err(e)) => Err(e),
                None => Ok(Schedule::default()),
            };
            answer.map(|a| Schedule {
                pending: self.pending.load(Ordering::SeqCst),
                truncated: self.truncated.load(Ordering::SeqCst),
                ..a
            })
        }
    }

    fn timetable() -> Vec<Listing> {
        vec![
            // Kite Season, on the list: today 18:00, and an aired one.
            listing(1, 5, noon() + HOUR * 6, None),
            listing(1, 4, noon() - HOUR * 2, None),
            // Not on the lists: tomorrow.
            listing(7, 1, noon() + HOUR * 24, Some("Paper Moon")),
        ]
    }

    fn signed_in() -> SessionState {
        SessionState::SignedIn {
            name: "example-reader".into(),
        }
    }

    fn set_session(services: &Entity<Services>, session: SessionState, cx: &mut VisualTestContext) {
        services.update(cx, |s, cx| {
            s.apply(
                Event::Status(SyncStatus {
                    session,
                    ..SyncStatus::default()
                }),
                cx,
            );
        });
        cx.run_until_parked();
    }

    struct Rig<'a> {
        view: Entity<ScheduleView>,
        services: Entity<Services>,
        source: Arc<Switch>,
        cx: &'a mut VisualTestContext,
        opened: Arc<Mutex<Vec<Route>>>,
    }

    fn rig(cx: &mut TestAppContext, answer: Result<Vec<Listing>, ScheduleError>) -> Rig<'_> {
        init(cx);
        let source = Arc::new(Switch::default());
        *source.answer.lock().unwrap() = Some(answer);
        let global = source.clone();
        cx.update(|cx| cx.set_global(Schedules(global)));
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![crate::ui::cover::testing::with_art(fake::entry(
                RKind::Anime,
                1,
                "Kite Season",
                ListStatus::Current,
                3,
            ))],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        let (view, cx) = cx.add_window_view(|_, cx| {
            ScheduleView::with_clock(s, images, Some(noon()), TimeZone::UTC, cx)
        });
        view.update(cx, |v, cx| v.set_visible(true, cx));
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route), _| {
                seen.lock().unwrap().push(*route);
            })
            .detach();
        });
        Rig {
            view,
            services,
            source,
            cx,
            opened,
        }
    }

    impl Rig<'_> {
        fn click(&mut self, selector: &'static str) {
            self.cx.run_until_parked();
            let bounds = self
                .cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"));
            self.cx.simulate_click(bounds.center(), Modifiers::none());
            self.cx.run_until_parked();
        }

        fn state(&mut self) -> State {
            self.view.read_with(self.cx, ScheduleView::state)
        }

        fn cursor(&mut self) -> Cursor {
            self.view.read_with(self.cx, |v, _| v.cursor())
        }

        fn drawn(&mut self, selector: &'static str) -> bool {
            self.cx.run_until_parked();
            self.cx.debug_bounds(selector).is_some()
        }
    }

    #[gpui::test]
    fn the_wheel_scrolls_the_schedule_smoothly(cx: &mut TestAppContext) {
        // Forty episodes today: a column taller than the window.
        let many = (1..=40)
            .map(|n| listing(1, n, noon() + Duration::from_secs(u64::from(n) * 60), None))
            .collect();
        let r = rig(cx, Ok(many));
        r.cx.run_until_parked();
        assert_eq!(r.view.read_with(r.cx, ScheduleView::state), State::Ready);
        let scroll = r.view.read_with(r.cx, |v, _| v.scroll.clone());
        crate::scroll::testing::assert_wheel_is_eased(
            r.cx,
            &scroll,
            gpui::point(px(600.0), px(400.0)),
        );
    }

    #[gpui::test]
    fn the_week_view_is_the_default_and_an_entry_opens_its_work(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Ready);
        assert_eq!(r.cursor(), Cursor::new(date(2026, 12, 17)));
        assert!(r.drawn("schedule-today-column"));
        // My lists: the two Kite Season episodes today, nothing tomorrow.
        assert!(r.drawn("schedule-entry-0-0"));
        assert!(r.drawn("schedule-entry-0-1"));
        assert!(!r.drawn("schedule-entry-1-0"), "not on my lists");
        assert_eq!(
            r.source.calls.lock().unwrap().as_slice(),
            [Query::Works(vec![key(1)])]
        );
        r.click("schedule-entry-0-1");
        assert_eq!(
            r.opened.lock().unwrap().as_slice(),
            [Route::Work(WorkKey::Remote(key(1)))]
        );
    }

    #[gpui::test]
    fn entries_on_my_lists_show_the_list_cover_in_both_views(cx: &mut TestAppContext) {
        use crate::ui::cover::testing::{Recorder, url};
        let cover = url("list-cover/1.png");
        let week = Recorder::install(cx);
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        assert!(r.drawn("schedule-entry-0-0"));
        assert!(week.asked(&cover), "the week view");

        // In the month view, with a fresh downloader and the cover gone
        // from the image cache, the month view asks for it itself.
        r.click("schedule-view-month");
        let month = Arc::new(crate::ui::cover::testing::Recorder::default());
        let fetch: Arc<dyn crate::services::covers::CoverFetch> = month.clone();
        r.cx.update(|_, cx| {
            cx.set_global(crate::services::covers::Covers::with(fetch));
        });
        let images = r.view.read_with(r.cx, |v, _| v.images.clone());
        images.update(r.cx, |c, cx| {
            let key = crate::ui::cover::remote_key(&cover, crate::images::art::Kind::Cover, c);
            c.forget(&key.into(), cx);
        });
        r.view.update(r.cx, |_, cx| cx.notify());
        r.cx.run_until_parked();
        assert_eq!(r.cursor().view, View::Month);
        assert!(month.asked(&cover), "the month view");
    }

    #[gpui::test]
    fn everything_shows_works_off_my_lists(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.click("schedule-scope-all");
        assert_eq!(r.view.read_with(r.cx, |v, _| v.scope()), Scope::Everything);
        assert_eq!(
            r.source.calls.lock().unwrap().last(),
            Some(&Query::Everything)
        );
        r.click("schedule-entry-1-0");
        assert_eq!(
            r.opened.lock().unwrap().as_slice(),
            [Route::Work(WorkKey::Remote(key(7)))]
        );
    }

    #[gpui::test]
    fn previous_next_and_today_move_the_window(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.click("schedule-next");
        assert_eq!(r.cursor().anchor, date(2026, 12, 24));
        assert_eq!(r.state(), State::Empty(Scope::Mine));
        assert!(!r.drawn("schedule-today-column"));
        r.click("schedule-prev");
        r.click("schedule-prev");
        assert_eq!(r.cursor().anchor, date(2026, 12, 10));
        r.click("schedule-today");
        assert_eq!(r.cursor().anchor, date(2026, 12, 17));
        assert!(r.drawn("schedule-today-column"));

        r.click("schedule-view-month");
        assert_eq!(r.cursor().view, View::Month);
        r.click("schedule-next");
        assert_eq!(r.cursor().anchor, date(2027, 1, 1));
        r.click("schedule-today");
        assert_eq!(r.cursor().anchor, date(2026, 12, 17));
        // The window asked for follows: one request per move.
        assert_eq!(r.source.calls.lock().unwrap().len(), 8);
    }

    #[gpui::test]
    fn the_month_view_lists_three_a_day_and_a_day_opens_its_week(cx: &mut TestAppContext) {
        let busy: Vec<Listing> = (1..=5)
            .map(|n| {
                listing(
                    n,
                    1,
                    noon() + HOUR * u32::try_from(n).unwrap(),
                    Some("Show"),
                )
            })
            .collect();
        let mut r = rig(cx, Ok(busy));
        r.click("schedule-scope-all");
        r.click("schedule-view-month");
        // December 2026's grid starts on Monday 30 November: the 17th is
        // cell 17.
        assert!(r.drawn("schedule-mini-17-2"));
        assert!(!r.drawn("schedule-mini-17-3"));
        assert!(r.drawn("schedule-more-17"));
        r.click("schedule-mini-17-0");
        assert_eq!(
            r.opened.lock().unwrap().as_slice(),
            [Route::Work(WorkKey::Remote(key(1)))]
        );
        assert_eq!(r.cursor().view, View::Month, "the entry, not the day");
        r.click("schedule-cell-3");
        assert_eq!(
            r.cursor(),
            Cursor {
                view: View::Week,
                anchor: date(2026, 12, 3)
            }
        );
    }

    #[gpui::test]
    fn a_crowded_day_lists_its_first_episodes_and_counts_the_rest(cx: &mut TestAppContext) {
        use crate::services::schedule::COLUMN_LIMIT;
        let crowd: Vec<Listing> = (0..1500u32)
            .map(|n| {
                let at = noon() + Duration::from_secs(u64::from(n));
                listing(u64::from(n) + 100, 1, at, Some("Show"))
            })
            .collect();
        let mut r = rig(cx, Ok(crowd));
        r.click("schedule-scope-all");
        assert_eq!(COLUMN_LIMIT, 60, "the selectors below");
        assert!(r.drawn("schedule-entry-0-59"));
        assert!(!r.drawn("schedule-entry-0-60"));
        assert!(r.drawn("schedule-column-more-0"));
    }

    #[gpui::test]
    fn the_screen_redraws_as_each_episode_airs_and_moves_on_at_midnight(cx: &mut TestAppContext) {
        let soon = vec![
            listing(1, 5, noon() + HOUR, None),
            listing(1, 6, noon() + HOUR * 2, None),
        ];
        let mut r = rig(cx, Ok(soon));
        let ticks = |r: &mut Rig<'_>| r.view.read_with(r.cx, |v, _| v.ticks());
        let wait = |r: &mut Rig<'_>, d| {
            r.cx.executor().advance_clock(d);
            r.cx.run_until_parked();
        };
        wait(&mut r, Duration::from_secs(3599));
        assert_eq!(ticks(&mut r), 0, "not before the first airs");
        wait(&mut r, Duration::from_secs(1));
        assert_eq!(ticks(&mut r), 1);
        wait(&mut r, HOUR);
        assert_eq!(ticks(&mut r), 2, "the timer was set again");
        let calls = r.source.calls.lock().unwrap().len();
        // Then midnight: this week starts on the new today.
        wait(&mut r, HOUR * 10);
        assert_eq!(ticks(&mut r), 3);
        assert_eq!(r.cursor().anchor, date(2026, 12, 18));
        assert_eq!(r.source.calls.lock().unwrap().len(), calls + 1);
    }

    #[gpui::test]
    fn a_hidden_schedule_asks_nothing_and_catches_up_when_shown(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        let calls = |r: &mut Rig<'_>| r.source.calls.lock().unwrap().len();
        let armed = |r: &mut Rig<'_>| r.view.read_with(r.cx, |v, _| v.refresh_armed());
        assert_eq!(calls(&mut r), 1);
        assert!(armed(&mut r));
        r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
        assert!(!armed(&mut r), "no timer while hidden");
        let services = r.services.clone();
        services.update(r.cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(RemoteSnapshot::default())), cx);
        });
        set_session(&services, signed_in(), r.cx);
        assert_eq!(calls(&mut r), 1, "changes while hidden ask nothing");
        r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
        r.cx.run_until_parked();
        assert_eq!(calls(&mut r), 2, "one request on show");
        assert!(armed(&mut r));
        r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
        r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
        r.cx.run_until_parked();
        assert_eq!(calls(&mut r), 2, "nothing changed: no request");
        assert!(armed(&mut r), "the timer is set again");
    }

    #[gpui::test]
    fn the_root_shows_and_hides_the_schedule(cx: &mut TestAppContext) {
        use crate::ui::root::AppRoot;
        init(cx);
        let source = Arc::new(Switch::default());
        let global = source.clone();
        cx.update(|cx| cx.set_global(Schedules(global)));
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, s, window, cx));
        cx.run_until_parked();
        assert_eq!(source.calls.lock().unwrap().len(), 0, "Home is on top");
        root.update(cx, |r, cx| r.navigate(Route::Schedule, cx));
        cx.run_until_parked();
        assert_eq!(source.calls.lock().unwrap().len(), 1);
        root.update(cx, |r, cx| r.navigate(Route::Home, cx));
        services.update(cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(RemoteSnapshot::default())), cx);
        });
        cx.run_until_parked();
        assert_eq!(source.calls.lock().unwrap().len(), 1, "hidden again");
    }

    #[gpui::test]
    fn an_answer_outside_the_window_shows_as_empty(cx: &mut TestAppContext) {
        init(cx);
        let source = Arc::new(Switch {
            answer: Mutex::new(Some(Ok(vec![listing(1, 9, noon() + HOUR * 24 * 40, None)]))),
            ignore_window: true,
            ..Switch::default()
        });
        cx.update(|cx| cx.set_global(Schedules(source)));
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                1,
                "Kite Season",
                ListStatus::Current,
                3,
            )],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| {
            ScheduleView::with_clock(services, images, Some(noon()), TimeZone::UTC, cx)
        });
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, ScheduleView::state),
            State::Empty(Scope::Mine)
        );
        assert!(cx.debug_bounds("schedule-empty-mine").is_some());
    }

    #[gpui::test]
    fn the_first_run_keeps_the_schedule_hidden(cx: &mut TestAppContext) {
        use crate::{settings::FirstRunStep, ui::root::AppRoot};
        init(cx);
        cx.update(|cx| Prefs::update(cx, |s| s.first_run = Some(FirstRunStep::Folders)));
        let source = Arc::new(Switch::default());
        let global = source.clone();
        cx.update(|cx| cx.set_global(Schedules(global)));
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        root.update(cx, |r, cx| r.navigate(Route::Schedule, cx));
        cx.run_until_parked();
        assert_eq!(source.calls.lock().unwrap().len(), 0, "under the first run");
    }

    #[gpui::test]
    fn a_failure_is_quiet_and_retry_asks_again(cx: &mut TestAppContext) {
        let mut r = rig(cx, Err(ScheduleError::Offline));
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Failed);
        assert!(r.drawn("schedule-error"));
        *r.source.answer.lock().unwrap() = Some(Ok(timetable()));
        r.click("schedule-retry");
        assert_eq!(r.state(), State::Ready);
        assert!(r.drawn("schedule-entry-0-0"));
    }

    fn announce_new_data(r: &mut Rig<'_>) {
        let services = r.services.clone();
        services.update(r.cx, |s, cx| s.apply(Event::Upstream, cx));
        r.cx.run_until_parked();
    }

    #[gpui::test]
    fn a_read_under_way_loads_until_the_catalogue_brings_it(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(Vec::new()));
        r.source.pending.store(true, Ordering::SeqCst);
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Loading, "nothing yet, still reading");
        assert!(r.drawn("schedule-loading"));
        *r.source.answer.lock().unwrap() = Some(Ok(timetable()));
        r.source.pending.store(false, Ordering::SeqCst);
        announce_new_data(&mut r);
        assert_eq!(r.state(), State::Ready);
        assert!(r.drawn("schedule-entry-0-0"));
    }

    #[gpui::test]
    fn older_episodes_show_while_they_refresh(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.source.pending.store(true, Ordering::SeqCst);
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Ready);
        assert!(r.drawn("schedule-entry-0-0"));
        assert!(!r.drawn("schedule-loading"));
    }

    #[gpui::test]
    fn a_cut_schedule_says_so_quietly(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        assert!(!r.drawn("schedule-truncated"));
        r.source.truncated.store(true, Ordering::SeqCst);
        announce_new_data(&mut r);
        assert_eq!(r.state(), State::Ready);
        assert!(r.drawn("schedule-truncated"));
        assert!(r.drawn("schedule-entry-0-0"), "what there is still shows");
    }

    #[gpui::test]
    fn new_data_while_hidden_is_asked_for_only_when_shown(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        let calls = |r: &mut Rig<'_>| r.source.calls.lock().unwrap().len();
        assert_eq!(calls(&mut r), 1);
        announce_new_data(&mut r);
        assert_eq!(calls(&mut r), 2, "shown: asked again");
        r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
        announce_new_data(&mut r);
        announce_new_data(&mut r);
        assert_eq!(calls(&mut r), 2, "hidden: nothing asked");
        r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
        r.cx.run_until_parked();
        assert_eq!(calls(&mut r), 3, "one request on show");
    }

    /// Changes the session without letting the new request run.
    fn change_session(r: &mut Rig<'_>, session: SessionState) {
        let services = r.services.clone();
        services.update(r.cx, |s, cx| {
            s.apply(
                Event::Status(SyncStatus {
                    session,
                    ..SyncStatus::default()
                }),
                cx,
            );
        });
    }

    #[gpui::test]
    fn the_last_sessions_answer_is_never_shown_after_a_change(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        set_session(&r.services.clone(), signed_in(), r.cx);
        r.click("schedule-scope-all");
        assert_eq!(r.state(), State::Ready);
        // Signed out: the old answer goes before the new one comes.
        change_session(&mut r, SessionState::SignedOut);
        assert_eq!(r.state(), State::Loading);
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Ready, "the new answer");

        // Hidden meanwhile: shown again, it does not draw the old answer
        // while it asks.
        r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
        change_session(&mut r, signed_in());
        r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
        assert_eq!(r.state(), State::Loading);
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Ready);
    }

    #[gpui::test]
    fn an_answer_for_another_tag_is_not_shown(cx: &mut TestAppContext) {
        use crate::services::{catalog::tests::catalog, fake_catalog};
        let mut r = rig(cx, Ok(timetable()));
        r.click("schedule-scope-all");
        assert_eq!(r.state(), State::Ready);
        // The catalogue now reads under another tag, as when the account's
        // content setting changed: the answer is not for this viewer.
        let services = r.services.clone();
        services.update(r.cx, |s, _| {
            s.set_catalog(catalog(
                &fake_catalog::shared(),
                Some(crate::services::catalog::tests::session(Some(true))),
            ));
        });
        assert_eq!(r.state(), State::Loading);
        // The status that comes with it asks again, even with the same
        // session state.
        let before = r.source.calls.lock().unwrap().len();
        let session = services.read_with(r.cx, |s, _| s.status().session.clone());
        set_session(&services, session, r.cx);
        assert_eq!(r.source.calls.lock().unwrap().len(), before + 1);
        assert_eq!(r.state(), State::Ready);
    }

    #[gpui::test]
    fn each_scope_has_its_own_empty_message(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(Vec::new()));
        assert!(r.drawn("schedule-empty-mine"));
        r.click("schedule-scope-all");
        assert!(r.drawn("schedule-empty-all"));
        assert!(!r.drawn("schedule-empty-mine"));
    }

    #[gpui::test]
    fn my_lists_without_an_account_offers_everything(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        let services = r.services.clone();
        set_session(&services, SessionState::SignedOut, r.cx);
        assert_eq!(r.state(), State::NeedsAccount);
        assert!(r.drawn("schedule-needs-account"));
        r.click("schedule-sign-in");
        assert_eq!(r.opened.lock().unwrap().as_slice(), [Route::Login]);
        r.click("schedule-show-everything");
        assert_eq!(r.state(), State::Ready);
        assert!(r.drawn("schedule-entry-1-0"));

        // Signing in reloads My lists.
        r.click("schedule-scope-mine");
        let before = r.source.calls.lock().unwrap().len();
        set_session(&services, signed_in(), r.cx);
        assert_eq!(r.source.calls.lock().unwrap().len(), before + 1);
        assert_eq!(r.state(), State::Ready);
    }

    #[gpui::test]
    fn the_screen_says_it_is_loading_until_the_source_answers(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.view.update(r.cx, |v, cx| v.step(true, cx));
        assert_eq!(r.state(), State::Loading, "asked, not answered");
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Empty(Scope::Mine));
    }

    #[gpui::test]
    fn a_late_answer_for_an_old_window_is_dropped(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.view.update(r.cx, |v, cx| {
            v.step(true, cx);
            let stale = v.generation - 1;
            let late = schedule::build(
                &[],
                Scope::Everything,
                &Schedule::ready(timetable()),
                Cursor::new(date(2026, 12, 17)),
                date(2026, 12, 17),
                &TimeZone::UTC,
            );
            v.apply(stale, Ok(late), cx);
        });
        assert_eq!(r.state(), State::Loading, "the old answer is not taken");
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Empty(Scope::Mine));
    }

    #[gpui::test]
    fn a_new_window_fades_in_and_a_refresh_does_not(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        let drawn = |r: &mut Rig<'_>| {
            r.cx.run_until_parked();
            r.view.read_with(r.cx, |v, _| v.drawn_fade())
        };
        let start = drawn(&mut r).expect("the answer fades in");
        r.click("schedule-scope-all");
        let first = drawn(&mut r).expect("a new scope fades in");
        assert_eq!(first, start + 1);
        let services = r.services.clone();
        services.update(r.cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(RemoteSnapshot::default())), cx);
        });
        r.view.update(r.cx, |_, cx| cx.notify());
        assert_eq!(r.state(), State::Ready, "the old answer stays while asked");
        assert_eq!(drawn(&mut r), Some(first), "a refresh keeps its fade");
        r.click("schedule-view-month");
        assert_eq!(drawn(&mut r), Some(first + 1), "a new window fades in");
    }

    #[gpui::test]
    fn shown_again_after_midnight_the_new_week_fades_in(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        // Everything: the next week still has Paper Moon in it.
        r.click("schedule-scope-all");
        let before = r.view.read_with(r.cx, |v, _| v.drawn_fade()).unwrap();
        r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
        r.cx.executor().advance_clock(HOUR * 13);
        r.cx.run_until_parked();
        r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
        r.cx.run_until_parked();
        r.view.update(r.cx, |_, cx| cx.notify());
        r.cx.run_until_parked();
        assert_eq!(r.cursor().anchor, date(2026, 12, 18));
        assert_eq!(
            r.view.read_with(r.cx, |v, _| v.drawn_fade()),
            Some(before + 1)
        );
    }

    #[gpui::test]
    fn reduced_motion_turns_the_fade_off(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        r.cx.update(|_, cx| {
            assert!(fade(cx).is_some());
            Prefs::set_system_motion(MotionPreference::Reduced, cx);
            assert!(fade(cx).is_none());
        });
        r.view.update(r.cx, |_, cx| cx.notify());
        r.cx.run_until_parked();
        assert_eq!(r.view.read_with(r.cx, |v, _| v.drawn_fade()), None);
        assert!(
            r.drawn("schedule-entry-0-0"),
            "still drawn, without the fade"
        );
    }

    #[test]
    fn every_month_has_a_long_and_a_short_name() {
        for (code, _) in LOCALES {
            let i18n = I18n::new(code);
            for m in 1..=12 {
                for id in [format!("month-{m}"), format!("month-short-{m}")] {
                    let text = i18n.message(&id, None);
                    assert!(!text.is_empty() && text != id, "{code}: {id}");
                }
            }
        }
    }

    #[gpui::test]
    fn the_period_names_the_week_or_month_in_the_language(cx: &mut TestAppContext) {
        init(cx);
        let week = |d| Cursor::new(d);
        let month = |d| Cursor {
            view: View::Month,
            anchor: d,
        };
        cx.update(|cx| {
            assert_eq!(period(week(date(2026, 12, 17)), cx), "17 Dec – 23 Dec");
            assert_eq!(
                period(week(date(2026, 12, 29)), cx),
                "29 Dec 2026 – 4 Jan 2027",
                "across New Year"
            );
            assert_eq!(period(month(date(2026, 12, 17)), cx), "December 2026");
            cx.set_global(I18n::new("es"));
            assert_eq!(period(month(date(2026, 12, 17)), cx), "diciembre de 2026");
            assert_eq!(
                period(week(date(2026, 12, 29)), cx),
                "29 dic 2026 – 4 ene 2027"
            );
        });
    }

    #[test]
    fn times_are_local() {
        let west = TimeZone::fixed(jiff::tz::offset(-5));
        assert_eq!(clock(noon(), &TimeZone::UTC), "12:00");
        assert_eq!(clock(noon(), &west), "07:00");
    }
}
