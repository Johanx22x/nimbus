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
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Div, Entity,
    EventEmitter, InteractiveElement, IntoElement, ParentElement, Pixels, Render, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Task, Transformation, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use tracker::MediaFormat;

use super::{
    ButtonKind, Navigate,
    art_frame::{self, ArtFrame},
    cover, focusable, ghost_button, headline, hint,
    home::weekday,
    icons::{Icon, icon},
    layout::{self, ContentBox, Grid, page_row},
    primary_button, segmented,
    select::{Select, SelectEvent},
    state_panel,
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        AddFailure, Changed, Services,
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
    /// Only works released so, when set.
    format: Option<MediaFormat>,
    /// The Format filter.
    formats: Entity<Select>,
    /// Redraws on the minute while a countdown is on screen.
    clock: Option<Task<()>>,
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
    /// The countdowns the last frame drew, for tests.
    #[cfg(test)]
    drawn_countdowns: std::cell::RefCell<Vec<String>>,
    /// How many frames drew the screen, for tests.
    #[cfg(test)]
    renders: std::cell::Cell<usize>,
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
        let formats = cx.new(|cx| {
            Select::new(
                "schedule-format",
                format_options(cx),
                Some(0),
                cx.t("schedule-format-all"),
                cx,
            )
        });
        // The filter's labels follow the language when it changes.
        cx.observe_global::<crate::i18n::I18n>(|this, cx| {
            let options = format_options(cx);
            this.formats.update(cx, |f, cx| f.set_options(options, cx));
            cx.notify();
        })
        .detach();
        cx.subscribe(&formats, |this, _, SelectEvent::Picked(ix), cx| {
            let format = ix.checked_sub(1).and_then(|i| FORMATS.get(i).copied());
            this.set_format(format, cx);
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
            format: None,
            formats,
            clock: None,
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
            #[cfg(test)]
            drawn_countdowns: std::cell::RefCell::default(),
            #[cfg(test)]
            renders: std::cell::Cell::default(),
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
            self.clock = None;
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
        let (scope, format, cursor, tz) = (self.scope, self.format, self.cursor, self.tz.clone());
        // Replacing the task drops the request before it. The answer is
        // laid out off the UI thread too: a source may return a lot.
        self.fetch = Some(cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move {
                    let answer = source.airing(&query, from, until)?;
                    Ok(schedule::build_for(
                        &items, scope, format, &answer, cursor, today, &tz,
                    ))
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
        self.arm_clock(cx);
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

    /// Whether the minute timer is set, for tests.
    #[cfg(test)]
    fn clock_armed(&self) -> bool {
        self.clock.is_some()
    }

    /// Sets the minute timer while the week shows an episode still to
    /// air, so its countdown keeps up: it fires on the next minute and
    /// sets itself again.
    fn arm_clock(&mut self, cx: &mut Context<Self>) {
        self.clock = None;
        if !self.visible || self.cursor.view != View::Week {
            return;
        }
        let now = self.now(cx);
        // The cards and the premieres below them both count down.
        let ahead = matches!(&self.answer, Some(Ok(t))
            if t.drawn.iter().any(|a| a.at > now) || t.premieres.iter().any(|e| e.at > now));
        if !ahead {
            return;
        }
        let secs = now
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let wait = Duration::from_secs(60 - secs % 60);
        self.clock = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                cx.notify();
                this.arm_clock(cx);
            });
        }));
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
            let (first, _) = cursor.days();
            let last = first
                .checked_add(jiff::Span::new().days(6))
                .unwrap_or(first);
            // A week across New Year says which year each end is in.
            let years = first.year() != last.year();
            let mut args = FluentArgs::new();
            args.set("from", day_month(first, years, cx).to_string());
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

/// The least a week column is wide: under seven of these the week is
/// laid out as an agenda, one day under another.
const COLUMN_MIN: Pixels = px(150.0);
/// The space between the week's columns and between its cards.
const WEEK_GAP: Pixels = px(12.0);
/// The least an episode card is wide in the agenda.
const AGENDA_MIN: Pixels = px(200.0);
/// The least a premiere card is wide.
const PREMIERE_MIN: Pixels = px(300.0);
/// The space between the month's cells.
const MONTH_GAP: Pixels = px(8.0);
/// Under this a month cell shows its covers without their titles.
const CELL_TITLES_MIN: Pixels = px(104.0);

/// The formats the Format filter offers, after "All formats".
const FORMATS: [MediaFormat; 7] = [
    MediaFormat::Tv,
    MediaFormat::TvShort,
    MediaFormat::Movie,
    MediaFormat::Special,
    MediaFormat::Ova,
    MediaFormat::Ona,
    MediaFormat::Music,
];

fn format_label(f: MediaFormat) -> &'static str {
    match f {
        MediaFormat::Tv => "format-tv",
        MediaFormat::TvShort => "format-tv-short",
        MediaFormat::Movie => "format-movie",
        MediaFormat::Special => "format-special",
        MediaFormat::Ova => "format-ova",
        MediaFormat::Ona => "format-ona",
        MediaFormat::Music => "format-music",
        MediaFormat::Manga => "format-manga",
        MediaFormat::Novel => "format-novel",
        MediaFormat::OneShot => "format-one-shot",
    }
}

/// The Format filter's options: "All formats", then [`FORMATS`].
fn format_options(cx: &App) -> Vec<SharedString> {
    std::iter::once(cx.t("schedule-format-all"))
        .chain(FORMATS.iter().map(|f| cx.t(format_label(*f))))
        .collect()
}

/// What a narrow month cell's count says when pointed at: "4 episodes",
/// and "· Premiere" when one of them is a first episode.
fn tally_label(cell: &MonthCell, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("count", cell.shown.len() + cell.more);
    let count = cx.t_args("schedule-episodes", &args);
    if cell.premiere {
        format!("{count} · {}", cx.t("schedule-premiere")).into()
    } else {
        count
    }
}

/// Whether the week is wide enough for seven columns.
fn seven_columns(width: Pixels) -> bool {
    width + px(0.01) >= COLUMN_MIN * 7.0 + WEEK_GAP * 6.0
}

/// "in 3 h 05 min", "in 2 d 4 h" or "in 12 min" from `now` to `at`;
/// `None` once it has aired.
fn until(at: SystemTime, now: SystemTime, cx: &App) -> Option<SharedString> {
    let secs = at.duration_since(now).ok()?.as_secs();
    let mins = secs.div_ceil(60);
    if mins == 0 {
        return None;
    }
    let (d, h, m) = (mins / 1440, mins % 1440 / 60, mins % 60);
    let mut args = FluentArgs::new();
    Some(if d > 0 {
        args.set("days", d);
        args.set("hours", h);
        cx.t_args("schedule-in-days", &args)
    } else if h > 0 {
        args.set("hours", h);
        args.set("minutes", format!("{m:02}"));
        cx.t_args("schedule-in-hours", &args)
    } else {
        args.set("minutes", m);
        cx.t_args("schedule-in-minutes", &args)
    })
}

/// "Episode 11 of 12", or "Episode 11" when the count is not known.
fn episode_line(e: &Entry, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("episode", e.episode);
    match e.episodes.filter(|n| *n > 0) {
        Some(total) => {
            args.set("total", total);
            cx.t_args("schedule-episode-of", &args)
        }
        None => cx.t_args("schedule-episode", &args),
    }
}

/// The tag an episode card wears, if any: premiere before finale.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tag {
    Premiere,
    Finale,
}

impl Tag {
    fn of(e: &Entry) -> Option<Self> {
        if e.premiere() {
            Some(Self::Premiere)
        } else if e.finale() {
            Some(Self::Finale)
        } else {
            None
        }
    }

    /// The tag's fill and text.
    fn colours(self, theme: &Theme) -> (gpui::Rgba, gpui::Rgba) {
        match self {
            Self::Premiere => (theme.colors.accent, theme.colors.on_accent),
            Self::Finale => theme.colors.finale,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Premiere => "schedule-premiere",
            Self::Finale => "schedule-finale",
        }
    }
}

impl ScheduleView {
    /// Shows only works released as `format`, or every work.
    pub fn set_format(&mut self, format: Option<MediaFormat>, cx: &mut Context<Self>) {
        if self.format != format {
            self.format = format;
            self.load(true, cx);
        }
    }

    /// The format shown, if the filter is on.
    #[must_use]
    pub fn format(&self) -> Option<MediaFormat> {
        self.format
    }

    /// One segment of the period group: an icon or a label, 34 px tall.
    fn nav_button(
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        press: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let el = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .h(theme.layout.chip)
            .px(px(11.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.0))
            .text_size(theme.text.caption)
            .line_height(relative(theme.line.control))
            .font_weight(theme.weights.semibold)
            .whitespace_nowrap()
            .when(on, |d| d.bg(c.border_strong).text_color(c.text))
            .when(!on, move |d| {
                d.text_color(c.text_muted)
                    .hover(move |s| s.text_color(c.text).bg(c.surface_raised))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| press(this, cx)));
        focusable(el, theme)
    }

    /// What the centre of the period group says: "This week" on the
    /// current week, else the week's dates or the month.
    fn nav_label(&self, cx: &App) -> SharedString {
        match self.cursor.view {
            View::Week if self.cursor.on_today(self.today(cx)) => cx.t("schedule-this-week"),
            _ => period(self.cursor, cx),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let this = cx.entity().downgrade();
        let scope = segmented(
            &[
                ("schedule-scope-mine", cx.t("schedule-scope-mine")),
                ("schedule-scope-all", cx.t("schedule-scope-all")),
            ],
            usize::from(self.scope == Scope::Everything),
            cx,
            {
                let this = this.clone();
                move |ix, cx| {
                    let scope = if ix == 0 {
                        Scope::Mine
                    } else {
                        Scope::Everything
                    };
                    let _ = this.update(cx, |v, cx| v.set_scope(scope, cx));
                }
            },
        );
        let view = segmented(
            &[
                ("schedule-view-week", cx.t("schedule-view-week")),
                ("schedule-view-month", cx.t("schedule-view-month")),
            ],
            usize::from(self.cursor.view == View::Month),
            cx,
            move |ix, cx| {
                let view = if ix == 0 { View::Week } else { View::Month };
                let _ = this.update(cx, |v, cx| v.set_view(view, cx));
            },
        );
        let chevron = |turn: f32| {
            icon(Icon::ChevronDown, 16.0, c.text_sub)
                .with_transformation(Transformation::rotate(gpui::radians(turn)))
        };
        let label = self.nav_label(cx);
        let nav = div()
            .flex()
            .flex_none()
            .gap(px(3.0))
            .p(theme.spacing.xs)
            .rounded(theme.radii.lg)
            .bg(c.surface)
            .child(
                Self::nav_button("schedule-prev", false, cx, |this, cx| this.step(false, cx))
                    .child(chevron(std::f32::consts::FRAC_PI_2)),
            )
            .child(
                Self::nav_button("schedule-today", true, cx, Self::go_today).child(
                    div()
                        .debug_selector(|| "schedule-period".into())
                        .child(label),
                ),
            )
            .child(
                Self::nav_button("schedule-next", false, cx, |this, cx| this.step(true, cx))
                    .child(chevron(-std::f32::consts::FRAC_PI_2)),
            );
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.0))
                    .child(headline(cx.t("schedule-title"), cx)),
            )
            .child(scope)
            .child(view)
            .child(nav)
            .child(div().flex_none().w(px(176.0)).child(self.formats.clone()))
            .into_any_element()
    }

    /// The legend under the toolbar, and the time zone note with the time
    /// now.
    fn legend(&self, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let swatch = |color: gpui::Rgba, round: bool, label: SharedString| {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_none()
                        .size(px(10.0))
                        .rounded(if round { px(5.0) } else { px(3.0) })
                        .bg(color),
                )
                .child(label)
        };
        let now = self.now(cx);
        let today = self.today(cx);
        let mut args = FluentArgs::new();
        args.set(
            "now",
            format!(
                "{} {}, {}",
                weekday(today.weekday(), cx),
                day_month(today, false, cx),
                clock(now, &self.tz)
            ),
        );
        div()
            .debug_selector(|| "schedule-legend".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(theme.spacing.lg)
            .gap_y(theme.spacing.xs)
            .text_size(theme.text.small)
            .line_height(relative(theme.line.base))
            .text_color(c.text_muted)
            .child(swatch(c.accent, false, cx.t("schedule-legend-mine")))
            .child(swatch(c.accent, true, cx.t("schedule-premiere")))
            .child(swatch(c.finale.0, true, cx.t("schedule-finale")))
            .child(cx.t_args("schedule-time-zone", &args))
            .into_any_element()
    }

    /// One episode of the week: a card `width` wide with the work's banner,
    /// the time and any Premiere or Finale tag over it, then the title, the
    /// episode and how long until it airs.
    #[allow(clippy::too_many_lines)] // The card's parts, top to bottom.
    fn slot(
        &self,
        d: usize,
        n: usize,
        e: &Entry,
        width: Pixels,
        today: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let route = e.route;
        let now = self.now(cx);
        let left = until(e.at, now, cx);
        let aired = left.is_none();
        let mark = e.mine && self.scope == Scope::Everything;
        let tag = Tag::of(e);
        // The banner is the card's top: only its top corners are the
        // card's, and nothing is drawn under it.
        let frame = ArtFrame::new(art_frame::top(theme.radii.card));
        let art = cover::card_banner(
            &e.title,
            e.banner.as_ref(),
            &cover::sources(e.cover.as_deref(), e.cover_url.as_ref()),
            &self.images,
            frame.corners(),
            cx,
        )
        .art;
        let group = SharedString::from(format!("schedule-entry-{d}-{n}"));
        let mark_selector = format!("schedule-entry-{d}-{n}-mine");
        let chip = |text: SharedString, bg: gpui::Rgba, fg: gpui::Rgba| {
            div()
                .absolute()
                .top(px(7.0))
                .h(px(22.0))
                .px(px(7.0))
                .flex()
                .items_center()
                .rounded(px(11.0))
                .bg(bg)
                .text_color(fg)
                .text_size(theme.text.micro)
                .line_height(relative(theme.line.control))
                .font_weight(theme.weights.bold)
                .whitespace_nowrap()
                .child(text)
        };
        let soon = today && !aired;
        #[cfg(test)]
        self.drawn_countdowns
            .borrow_mut()
            .extend(left.as_ref().map(ToString::to_string));
        let el = div()
            .id((SharedString::from(format!("schedule-entry-{d}")), n))
            .debug_selector(move || format!("schedule-entry-{d}-{n}"))
            .relative()
            .w(width)
            .flex_none()
            .flex()
            .flex_col()
            .group(group.clone())
            .rounded(theme.radii.card)
            .when(aired, |d| d.opacity(0.55))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
            .child({
                let frame = frame
                    .art(art)
                    .child(chip(clock(e.at, &self.tz).into(), c.overlay, c.text).left(px(7.0)));
                let frame = match tag {
                    Some(tag) => {
                        let (bg, fg) = tag.colours(&theme);
                        frame.child(chip(cx.t(tag.label()), bg, fg).right(px(7.0)))
                    }
                    None => frame,
                };
                frame.render().w_full().h(width * (9.0 / 16.0))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded_b(theme.radii.card)
                    .bg(c.surface)
                    .group_hover(group, move |s| s.bg(c.surface_raised))
                    .pt(px(9.0))
                    .px(px(10.0))
                    .pb(px(11.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .debug_selector({
                                let title = e.title.clone();
                                move || format!("schedule-title:{title}")
                            })
                            .text_size(theme.text.caption)
                            .line_height(relative(theme.line.card))
                            .font_weight(theme.weights.semibold)
                            .text_color(c.text)
                            .line_clamp(2)
                            .text_ellipsis()
                            .child(e.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.text.small)
                            .line_height(relative(theme.line.card))
                            .text_color(c.text_muted)
                            .child(episode_line(e, cx)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.text.small)
                            .line_height(relative(theme.line.card))
                            .text_color(if soon { c.accent } else { c.text_muted })
                            .when(soon, |d| d.font_weight(theme.weights.semibold))
                            .child(left.unwrap_or_else(|| cx.t("schedule-aired"))),
                    ),
            )
            .when(mark, |d| {
                d.child(
                    // Clear of the card's rounded corners: a square bar
                    // flush with them would stand past them.
                    div()
                        .debug_selector(move || mark_selector.clone())
                        .absolute()
                        .left_0()
                        .top(theme.radii.card)
                        .bottom(theme.radii.card)
                        .w(px(3.0))
                        .rounded_r(px(1.5))
                        .bg(c.accent),
                )
            });
        focusable(el, &theme).into_any_element()
    }

    /// A day's heading: its name (or Today) and its date, over a rule.
    fn day_head(day: &DayColumn, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let today = day.today;
        let label: SharedString = if today {
            cx.t("schedule-today")
        } else {
            weekday(day.date.weekday(), cx)
        };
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
                    .font_weight(theme.weights.bold)
                    .text_color(if today { c.accent } else { c.text })
                    .child(label),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(day_month(day.date, false, cx)),
            )
            .into_any_element()
    }

    /// What a day lists under its heading: its cards `width` wide, "+N
    /// more", or that nothing airs.
    fn day_cards(
        &self,
        d: usize,
        day: &DayColumn,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, Option<AnyElement>) {
        let theme = Theme::get(cx).clone();
        let cards: Vec<AnyElement> = day
            .entries
            .iter()
            .enumerate()
            .map(|(n, e)| self.slot(d, n, e, width, day.today, cx))
            .collect();
        let tail = if day.more > 0 {
            let mut args = FluentArgs::new();
            args.set("count", day.more);
            Some(
                div()
                    .debug_selector(move || format!("schedule-column-more-{d}"))
                    .px(theme.spacing.xs)
                    .text_size(theme.text.small)
                    .text_color(theme.colors.text_muted)
                    .child(cx.t_args("schedule-more", &args))
                    .into_any_element(),
            )
        } else if cards.is_empty() {
            Some(
                hint(cx.t("schedule-nothing"), cx)
                    .px(theme.spacing.xs)
                    .py(px(6.0))
                    .into_any_element(),
            )
        } else {
            None
        };
        (cards, tail)
    }

    /// The week across `width`: seven columns when they fit at
    /// [`COLUMN_MIN`], else an agenda of the days one under another, each
    /// a wrapping row of cards.
    fn week_view(&self, days: &[DayColumn], width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        if seven_columns(width) {
            let col = ((width - WEEK_GAP * 6.0) / 7.0).floor();
            let columns: Vec<AnyElement> = days
                .iter()
                .enumerate()
                .map(|(d, day)| {
                    let (cards, tail) = self.day_cards(d, day, col, cx);
                    let date = day.date;
                    div()
                        .debug_selector(move || format!("schedule-day-{date}"))
                        .w(col)
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(Self::day_head(day, cx))
                        .children(cards)
                        .children(tail)
                        .into_any_element()
                })
                .collect();
            return div()
                .debug_selector(|| "schedule-week".into())
                .flex()
                .gap(WEEK_GAP)
                .children(columns)
                .into_any_element();
        }
        let grid = Grid::fit(width, AGENDA_MIN, WEEK_GAP);
        let rows: Vec<AnyElement> = days
            .iter()
            .enumerate()
            .map(|(d, day)| {
                let (cards, tail) = self.day_cards(d, day, grid.card, cx);
                let date = day.date;
                div()
                    .debug_selector(move || format!("schedule-day-{date}"))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(Self::day_head(day, cx))
                    .when(!cards.is_empty(), |el| {
                        el.child(div().flex().flex_wrap().gap(WEEK_GAP).children(cards))
                    })
                    .children(tail)
                    .into_any_element()
            })
            .collect();
        div()
            .debug_selector(|| "schedule-agenda".into())
            .flex()
            .flex_col()
            .gap(theme.spacing.xl)
            .children(rows)
            .into_any_element()
    }

    /// A premiere's line about the lists: "✓ In <status>" for a work in
    /// them, else "Add to Planning", which reads the work's page and adds
    /// it through the outbox ([`Services::add_by_key`]), and why the last
    /// add did not happen. Nothing while adds cannot be offered (signed
    /// out, say): the work's page says why.
    fn premiere_list(&self, i: usize, e: &Entry, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::get(cx).clone();
        let s = self.services.read(cx);
        let key = e.work;
        if let Some(entry) = s.listed(key) {
            let mut args = FluentArgs::new();
            let status =
                super::library::status_label(entry.status, MediaKind::Anime, cx).to_string();
            args.set("status", status);
            return Some(
                div()
                    .debug_selector(move || format!("schedule-premiere-{i}-listed"))
                    .child(hint(cx.t_args("schedule-premiere-in", &args), cx))
                    .into_any_element(),
            );
        }
        s.can_offer_add().ok()?;
        let reading = s.add_reading(key);
        let failure = s.add_failure(key);
        let label = cx.t(if reading {
            "schedule-premiere-adding"
        } else {
            "schedule-premiere-add"
        });
        let services = self.services.clone();
        let button = super::action_button(
            ("schedule-premiere-add", i),
            label,
            ButtonKind::Secondary,
            cx,
        )
        .debug_selector(move || format!("schedule-premiere-{i}-add"))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            services.update(cx, |s, cx| {
                s.add_by_key(key, tracker::ListStatus::Planning, cx);
            });
        });
        let note = failure.map(|f| {
            let message = match f {
                AddFailure::Refused => "remote-work-add-refused",
                AddFailure::SignedOut => "remote-work-add-signed-out",
                AddFailure::Hidden => "remote-work-add-hidden",
                AddFailure::Failed => "remote-work-add-failed",
            };
            div()
                .debug_selector(move || format!("schedule-premiere-{i}-failure:{f:?}"))
                .text_size(theme.text.small)
                .text_color(theme.colors.error)
                .child(cx.t(message))
        });
        Some(
            div()
                .pt(theme.spacing.xs)
                .flex()
                .flex_col()
                .items_start()
                .gap(theme.spacing.xs)
                .child(button)
                .children(note)
                .into_any_element(),
        )
    }

    /// The week's premieres: a card per first episode, cover, when, title
    /// and what is known of the work, and, as the prototype's, "Add to
    /// Planning" for a work not in the lists or where it is for one that
    /// is ([`Self::premiere_list`]).
    #[allow(clippy::too_many_lines)] // One card's parts, then the section.
    fn premieres(&self, list: &[Entry], width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let now = self.now(cx);
        let grid = Grid::fit(width, PREMIERE_MIN, theme.spacing.lg);
        let cards: Vec<AnyElement> = list
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let route = e.route;
                let art = cover::first_of(
                    &e.title,
                    &cover::sources(e.cover.as_deref(), e.cover_url.as_ref()),
                    &self.images,
                    false,
                    px(7.0),
                    cx,
                );
                let day = home::local_date(e.at, &self.tz)
                    .map_or_else(SharedString::default, |d| weekday(d.weekday(), cx));
                let mut args = FluentArgs::new();
                args.set("day", day.to_string());
                args.set("time", clock(e.at, &self.tz));
                let when = cx.t_args("schedule-premiere-at", &args).to_uppercase();
                let mut meta: Vec<String> = Vec::new();
                if let Some(f) = e.format {
                    meta.push(cx.t(format_label(f)).to_string());
                }
                if let Some(n) = e.episodes.filter(|n| *n > 0) {
                    let mut args = FluentArgs::new();
                    args.set("count", n);
                    meta.push(cx.t_args("schedule-episodes", &args).to_string());
                }
                meta.push(
                    until(e.at, now, cx)
                        .unwrap_or_else(|| cx.t("schedule-aired"))
                        .to_string(),
                );
                let el = div()
                    .id(("schedule-premiere", i))
                    .debug_selector(move || format!("schedule-premiere-{i}"))
                    .w(grid.card)
                    .flex_none()
                    .flex()
                    .gap(px(14.0))
                    .p(theme.spacing.md)
                    .rounded(theme.radii.xl)
                    .bg(c.surface)
                    .hover(move |s| s.bg(c.surface_raised))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
                    .child(div().flex_none().w(px(84.0)).h(px(126.0)).child(art))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div().flex().child(
                                    div()
                                        .px(px(7.0))
                                        .py(theme.spacing.xxs)
                                        .rounded(theme.radii.sm)
                                        .bg(c.anime.1)
                                        .text_color(c.anime.0)
                                        .text_size(theme.text.micro)
                                        .line_height(relative(theme.line.control))
                                        .font_weight(theme.weights.bold)
                                        .whitespace_nowrap()
                                        .child(when),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .line_height(relative(theme.line.card))
                                    .font_weight(theme.weights.bold)
                                    .text_color(c.text)
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .child(e.title.clone()),
                            )
                            .child(hint(meta.join(" · ").into(), cx))
                            .children(self.premiere_list(i, e, cx)),
                    );
                focusable(el, &theme).into_any_element()
            })
            .collect();
        let note = if self.scope == Scope::Everything {
            "schedule-premieres-all"
        } else {
            "schedule-premieres-mine"
        };
        div()
            .debug_selector(|| "schedule-premieres".into())
            .pt(theme.layout.section_gap - theme.spacing.lg)
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap(theme.spacing.md)
                    .child(super::section_title(cx.t("schedule-premieres"), cx))
                    .child(hint(cx.t(note), cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.lg)
                    .children(cards),
            )
            .into_any_element()
    }

    /// One episode in a month cell: a dot for a premiere or finale, the
    /// cover and, when the cell has room, the title. A click opens the
    /// work, not the day.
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
        let tag = Tag::of(e);
        div()
            .id((SharedString::from(format!("schedule-mini-{i}")), n))
            .debug_selector(move || format!("schedule-mini-{i}-{n}"))
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .rounded(theme.radii.sm)
            .hover(move |s| s.bg(c.surface_raised))
            .text_size(theme.text.micro)
            .line_height(relative(theme.line.control))
            .text_color(if e.mine { c.text } else { c.text_sub })
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(Navigate(route));
            }))
            .when_some(tag, |d, tag| {
                d.child(
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(tag.colours(&theme).0),
                )
            })
            .child(div().flex_none().w(px(18.0)).h(px(27.0)).child(art))
            .child(div().min_w_0().truncate().child(e.title.clone()))
            .into_any_element()
    }

    /// What a cell too narrow for titles shows: a dot per episode it
    /// lists, in the premiere or finale colour when it is one, and how
    /// many air that day. `None` on a day with none.
    fn tally(i: usize, cell: &MonthCell, cx: &App) -> Option<AnyElement> {
        let total = cell.shown.len() + cell.more;
        if total == 0 {
            return None;
        }
        let theme = Theme::get(cx);
        let c = theme.colors;
        let label = tally_label(cell, cx);
        // A premiere anywhere that day, under +N more too, rings the count.
        let count = div()
            .flex_none()
            .px(px(4.0))
            .rounded(theme.radii.pill)
            .border_1()
            .text_size(theme.text.micro)
            .line_height(relative(theme.line.control))
            .map(|d| {
                if cell.premiere {
                    d.debug_selector(move || format!("schedule-count-premiere-{i}"))
                        .border_color(c.accent)
                        .text_color(c.accent)
                } else {
                    d.border_color(gpui::transparent_black())
                        .text_color(c.text_muted)
                }
            })
            .child(total.to_string());
        Some(
            div()
                .id(("schedule-count", i))
                .debug_selector(move || format!("schedule-count-{i}"))
                .tooltip(super::activity::tooltip(label))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .children(cell.shown.iter().map(|e| {
                    let color = Tag::of(e).map_or(c.text_muted, |t| t.colours(theme).0);
                    div().flex_none().size(px(6.0)).rounded_full().bg(color)
                }))
                .child(count)
                .into_any_element(),
        )
    }

    /// The month grid across `width`.
    #[allow(clippy::too_many_lines)] // The heads, then each cell's parts.
    fn month_view(&self, cells: &[MonthCell], width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let cell_w = ((width - MONTH_GAP * 6.0) / 7.0).floor();
        let titled = cell_w >= CELL_TITLES_MIN;
        let heads: Vec<AnyElement> = cells
            .iter()
            .take(7)
            .map(|cell| {
                div()
                    .w(cell_w)
                    .flex_none()
                    .px(px(6.0))
                    .text_size(theme.text.small)
                    .font_weight(theme.weights.bold)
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
                    // Too narrow for titles, a cell shows no covers either:
                    // a dot per episode and how many there are.
                    let minis: Vec<AnyElement> = if titled {
                        cell.shown
                            .iter()
                            .enumerate()
                            .map(|(n, e)| self.mini(i, n, e, cx))
                            .collect()
                    } else {
                        Self::tally(i, cell, cx).into_iter().collect()
                    };
                    let premiere = titled && cell.premiere;
                    let more = cell.more;
                    let mut args = FluentArgs::new();
                    args.set("count", more);
                    let el = div()
                        .id(("schedule-cell", i))
                        .debug_selector(move || format!("schedule-cell-{i}"))
                        .w(cell_w)
                        .flex_none()
                        .min_h(px(if titled { 128.0 } else { 80.0 }))
                        .p(theme.spacing.sm)
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .rounded(theme.radii.card)
                        .bg(c.surface)
                        // A ring on every cell, clear but today's, so
                        // nothing moves.
                        .border_1()
                        .border_color(if cell.today {
                            c.accent
                        } else {
                            gpui::transparent_black().into()
                        })
                        .hover(move |s| s.bg(c.surface_raised))
                        .when(!cell.in_month, |d| d.opacity(0.35))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.open_day(date, cx)))
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .items_baseline()
                                .gap(px(4.0))
                                .text_size(theme.text.caption)
                                .font_weight(theme.weights.bold)
                                .text_color(if cell.today { c.accent } else { c.text })
                                .child(date.day().to_string())
                                .when(premiere, |d| {
                                    d.child(
                                        div()
                                            .debug_selector(move || {
                                                format!("schedule-premiere-mark-{i}")
                                            })
                                            .min_w_0()
                                            .truncate()
                                            .text_size(theme.text.micro)
                                            .text_color(c.accent)
                                            .child(cx.t("schedule-premiere")),
                                    )
                                }),
                        )
                        .children(minis)
                        .when(titled && more > 0, |d| {
                            d.child(
                                div()
                                    .debug_selector(move || format!("schedule-more-{i}"))
                                    .truncate()
                                    .text_size(theme.text.micro)
                                    .text_color(c.text_muted)
                                    .child(cx.t_args("schedule-more", &args)),
                            )
                        });
                    focusable(el, &theme).into_any_element()
                })
                .collect();
            rows.push(div().flex().gap(MONTH_GAP).children(row).into_any_element());
        }
        div()
            .debug_selector(|| "schedule-month".into())
            .flex()
            .flex_col()
            .gap(MONTH_GAP)
            .child(div().flex().gap(MONTH_GAP).pb(px(4.0)).children(heads))
            .children(rows)
            .into_any_element()
    }

    /// Placeholder cards while the source has not answered, shaped as the
    /// week or the month will be.
    fn skeleton(&self, width: Pixels, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let fill = theme.colors.surface;
        let block = |w: Pixels, h: Pixels| {
            div()
                .w(w)
                .h(h)
                .flex_none()
                .rounded(theme.radii.card)
                .bg(fill)
        };
        let el =
            match self.cursor.view {
                View::Month => {
                    let cell = ((width - MONTH_GAP * 6.0) / 7.0).floor();
                    let h = if cell >= CELL_TITLES_MIN { 128.0 } else { 80.0 };
                    div()
                        .flex()
                        .flex_col()
                        .gap(MONTH_GAP)
                        .children((0..5).map(|_| {
                            div()
                                .flex()
                                .gap(MONTH_GAP)
                                .children((0..7).map(|_| block(cell, px(h))))
                        }))
                }
                View::Week if seven_columns(width) => {
                    let col = ((width - WEEK_GAP * 6.0) / 7.0).floor();
                    div().flex().gap(WEEK_GAP).children((0..7).map(|_| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(block(col, px(34.0)))
                            .children((0..3).map(|_| block(col, col * (9.0 / 16.0) + px(70.0))))
                    }))
                }
                View::Week => {
                    let grid = Grid::fit(width, AGENDA_MIN, WEEK_GAP);
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.xl)
                        .children((0..3).map(|_| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .child(block(width, px(34.0)))
                                .child(div().flex().gap(WEEK_GAP).children(
                                    (0..grid.cols.min(4)).map(|_| {
                                        block(grid.card, grid.card * (9.0 / 16.0) + px(70.0))
                                    }),
                                ))
                        }))
                }
            };
        el.debug_selector(|| "schedule-loading".into())
            .into_any_element()
    }

    fn body(&self, state: State, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let actions = || {
            div()
                .pt(theme.spacing.sm)
                .flex()
                .flex_wrap()
                .justify_center()
                .gap(theme.spacing.sm)
        };
        match state {
            State::Loading => self.skeleton(width, cx),
            State::NeedsAccount => state_panel(
                "schedule-needs-account",
                Some(Icon::SignIn),
                cx.t("schedule-needs-account-title"),
                Some(cx.t("schedule-needs-account")),
                cx,
            )
            .child(
                actions()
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
            State::Failed => state_panel(
                "schedule-error",
                Some(Icon::Alert),
                cx.t("schedule-error-title"),
                Some(cx.t("schedule-error")),
                cx,
            )
            .child(actions().child(ghost_button(
                "schedule-retry",
                cx.t("schedule-retry"),
                cx,
                cx.listener(|this, _, _, cx| this.load(true, cx)),
            )))
            .into_any_element(),
            State::Empty(scope) => {
                let id = match scope {
                    Scope::Mine => "schedule-empty-mine",
                    Scope::Everything => "schedule-empty-all",
                };
                state_panel(
                    id,
                    Some(Icon::Schedule),
                    cx.t("schedule-nothing"),
                    Some(cx.t(id)),
                    cx,
                )
                .into_any_element()
            }
            State::Ready => {
                let Some(Ok(t)) = self.answer(self.services.read(cx)) else {
                    return div().into_any_element();
                };
                let t = t.clone();
                let view = match &t.layout {
                    Layout::Week(days) => self.week_view(days, width, cx),
                    Layout::Month(cells) => self.month_view(cells, width, cx),
                };
                let premieres =
                    (!t.premieres.is_empty()).then(|| self.premieres(&t.premieres, width, cx));
                div()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.lg)
                    .when(t.truncated, |d| {
                        d.child(
                            hint(cx.t("schedule-truncated"), cx)
                                .debug_selector(|| "schedule-truncated".into()),
                        )
                    })
                    .child(view)
                    .children(premieres)
                    .into_any_element()
            }
        }
    }

    /// The screen in an area `area` wide: the toolbar, the legend and the
    /// schedule, in the centred content box.
    fn page(&mut self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        #[cfg(test)]
        {
            self.drawn_countdowns.borrow_mut().clear();
            self.renders.set(self.renders.get() + 1);
        }
        let header = self.header(cx);
        let legend = self.legend(cx);
        let state = self.state(cx);
        let body = self.body(state, cb.width, cx);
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
            .debug_selector(|| "schedule-content".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(header)
            .child(legend)
            .child(body);
        let scroller = div()
            .id("schedule")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .pt(theme.layout.page_top)
            .pb(theme.layout.page_bottom)
            .child(page_row(cb, content));
        div()
            .size_full()
            .child(super::scrollbar::scrollbar(
                "schedule",
                self.scroll.handle(),
                smooth_scroll(&self.scroll, scroller),
            ))
            .into_any_element()
    }
}

impl Render for ScheduleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.page(size.width, window, cx))
        })
        .size_full()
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
            banner: None,
            episodes: None,
            format: None,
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
            avatar: None,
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
        rig_beside(cx, answer, None)
    }

    /// [`rig`] with the screen beside a panel `left` wide, as beside the
    /// sidebar, when given.
    fn rig_beside(
        cx: &mut TestAppContext,
        answer: Result<Vec<Listing>, ScheduleError>,
        left: Option<gpui::Pixels>,
    ) -> Rig<'_> {
        rig_at(cx, answer, left, noon())
    }

    /// [`rig_beside`] with the clock at `now`.
    fn rig_at(
        cx: &mut TestAppContext,
        answer: Result<Vec<Listing>, ScheduleError>,
        left: Option<gpui::Pixels>,
        now: SystemTime,
    ) -> Rig<'_> {
        rig_cached(cx, answer, left, now, 1024 * 1024)
    }

    /// [`rig_at`] with an image cache of `budget` bytes.
    fn rig_cached(
        cx: &mut TestAppContext,
        answer: Result<Vec<Listing>, ScheduleError>,
        left: Option<gpui::Pixels>,
        now: SystemTime,
        budget: usize,
    ) -> Rig<'_> {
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
        let images = cx.new(|_| ImageCache::new(budget));
        let s = services.clone();
        let (view, cx) = match left {
            None => cx.add_window_view(|_, cx| {
                ScheduleView::with_clock(s, images, Some(now), TimeZone::UTC, cx)
            }),
            Some(left) => {
                let view =
                    cx.new(|cx| ScheduleView::with_clock(s, images, Some(now), TimeZone::UTC, cx));
                let screen = view.clone();
                let (_, cx) = cx.add_window_view(move |_, _| crate::ui::layout::testing::Beside {
                    left,
                    right: px(0.0),
                    screen: screen.into(),
                });
                (view, cx)
            }
        };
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

    /// A busy week, Monday 14 to Sunday 20 December: three episodes a
    /// day, a premiere and a finale.
    fn busy_week() -> Vec<Listing> {
        let monday = noon() - HOUR * 72;
        (0..7_u32)
            .flat_map(|d| {
                (0..3_u32).map(move |k| Listing {
                    episodes: Some(12),
                    format: Some(MediaFormat::Tv),
                    ..listing(
                        u64::from(10 + d * 3 + k),
                        if k == 0 { 1 } else { 12 },
                        monday + HOUR * (24 * d + 1 + k),
                        Some("A rather long title that needs two lines to fit"),
                    )
                })
            })
            .collect()
    }

    fn bounds(r: &mut Rig<'_>, selector: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        r.cx.run_until_parked();
        r.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        r.cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
    }

    /// Every card, cell and heading drawn lies within `[from, to]`.
    fn all_within(r: &mut Rig<'_>, from: gpui::Pixels, to: gpui::Pixels) -> usize {
        let mut seen = 0;
        let mut names: Vec<String> = Vec::new();
        for d in 0..7 {
            for n in 0..3 {
                names.push(format!("schedule-entry-{d}-{n}"));
            }
        }
        names.extend((0..42).map(|i| format!("schedule-cell-{i}")));
        names.extend((0..7).map(|i| format!("schedule-premiere-{i}")));
        names.extend(
            [
                "schedule-legend",
                "schedule-period",
                "schedule-format",
                "schedule-next",
                "schedule-view-month",
            ]
            .map(str::to_owned),
        );
        for name in names {
            if let Some(b) = bounds(r, &name) {
                seen += 1;
                assert!(
                    b.left() >= from - px(0.5) && b.right() <= to + px(0.5),
                    "{name} {b:?} not within {from:?}..{to:?}"
                );
            }
        }
        seen
    }

    #[gpui::test]
    fn on_a_wide_window_the_schedule_is_centred_in_its_box(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(busy_week()));
        r.click("schedule-scope-all");
        r.cx.simulate_resize(gpui::size(px(2560.0), px(1440.0)));
        let content = bounds(&mut r, "schedule-content").expect("drawn");
        assert!(content.size.width <= px(1500.0) + px(0.5), "{content:?}");
        let (left, right) = (content.left(), px(2560.0) - content.right());
        assert!((left - right).abs() <= px(1.0), "{left:?} {right:?}");
        assert!(bounds(&mut r, "schedule-week").is_some(), "seven columns");
        assert!(bounds(&mut r, "schedule-premieres").is_some());
        assert!(all_within(&mut r, content.left(), content.right()) > 21);
        // Each card is a column wide and shows its banner at 16:9.
        let card = bounds(&mut r, "schedule-entry-0-0").unwrap();
        let col = (content.size.width - px(12.0 * 6.0)) / 7.0;
        assert!((card.size.width - col.floor()).abs() < px(1.0), "{card:?}");
        r.click("schedule-view-month");
        let content = bounds(&mut r, "schedule-content").expect("drawn");
        assert!(bounds(&mut r, "schedule-month").is_some());
        assert!(all_within(&mut r, content.left(), content.right()) > 35);
        let (left, right) = (content.left(), px(2560.0) - content.right());
        assert!((left - right).abs() <= px(1.0), "{left:?} {right:?}");
    }

    #[gpui::test]
    fn at_the_smallest_window_nothing_runs_off_the_side(cx: &mut TestAppContext) {
        let sidebar = px(232.0);
        let mut r = rig_beside(cx, Ok(busy_week()), Some(sidebar));
        r.click("schedule-scope-all");
        r.cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
        let content = bounds(&mut r, "schedule-content").expect("drawn");
        assert!(
            content.left() > sidebar && content.right() < px(880.0),
            "{content:?}"
        );
        assert!(
            bounds(&mut r, "schedule-agenda").is_some(),
            "too narrow for seven columns: the days stack"
        );
        assert!(all_within(&mut r, content.left(), content.right()) > 21);
        r.click("schedule-view-month");
        let content = bounds(&mut r, "schedule-content").expect("drawn");
        assert!(all_within(&mut r, content.left(), content.right()) > 35);
        assert!(
            bounds(&mut r, "schedule-mini-0-0").is_none(),
            "the cells are too narrow for titles or covers"
        );
    }

    /// The dates of a Monday-to-Sunday week's days, as their selectors.
    fn week_days(monday: Date) -> Vec<String> {
        (0..7)
            .map(|n| {
                format!(
                    "schedule-day-{}",
                    monday.checked_add(jiff::Span::new().days(n)).unwrap()
                )
            })
            .collect()
    }

    #[gpui::test]
    fn on_a_friday_the_week_runs_monday_to_sunday_with_today_fifth(cx: &mut TestAppContext) {
        // Friday 18 December 2026, 12:00 UTC: one episode on Monday, one
        // today, one on Sunday.
        let friday = noon() + HOUR * 24;
        let listings = vec![
            listing(1, 1, friday - HOUR * 24 * 4, None),
            listing(1, 2, friday + HOUR * 2, None),
            listing(1, 3, friday + HOUR * 24 * 2, None),
        ];
        let mut r = rig_at(cx, Ok(listings), None, friday);
        r.cx.simulate_resize(gpui::size(px(2560.0), px(1440.0)));
        r.cx.run_until_parked();
        assert_eq!(r.cursor(), Cursor::new(date(2026, 12, 14)));
        assert_eq!(
            r.source.calls.lock().unwrap().len(),
            1,
            "one read for the whole week"
        );
        let names = week_days(date(2026, 12, 14));
        let columns: Vec<_> = names
            .iter()
            .map(|n| bounds(&mut r, n).unwrap_or_else(|| panic!("{n} is drawn")))
            .collect();
        assert!(
            columns.windows(2).all(|w| w[0].right() < w[1].left()),
            "Monday to Sunday, left to right: {columns:?}"
        );
        let today = bounds(&mut r, "schedule-today-column").unwrap();
        assert!(
            columns[4].left() <= today.left() && today.right() <= columns[4].right(),
            "today is the fifth column"
        );
        // Monday's episode has aired; today's and Sunday's count down.
        for d in [0, 4, 6] {
            let name = format!("schedule-entry-{d}-0");
            assert!(bounds(&mut r, &name).is_some(), "{name}");
        }
        let (counting, expected) = r.view.read_with(r.cx, |v, cx| {
            let mut drawn = v.drawn_countdowns.borrow().clone();
            drawn.sort();
            drawn.dedup();
            let mut expected: Vec<String> = [friday + HOUR * 2, friday + HOUR * 48]
                .into_iter()
                .filter_map(|at| until(at, v.now(cx), cx).map(|s| s.to_string()))
                .collect();
            expected.sort();
            (drawn, expected)
        });
        assert_eq!(expected.len(), 2);
        assert_eq!(counting, expected);

        // Narrow, the days stack in the same order, today fifth.
        r.cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
        assert!(bounds(&mut r, "schedule-agenda").is_some());
        let rows: Vec<_> = names.iter().map(|n| bounds(&mut r, n).unwrap()).collect();
        assert!(
            rows.windows(2).all(|w| w[0].bottom() <= w[1].top()),
            "Monday to Sunday, top to bottom: {rows:?}"
        );
        let today = bounds(&mut r, "schedule-today-column").unwrap();
        assert!(rows[4].top() <= today.top() && today.bottom() <= rows[4].bottom());

        // Next goes to the whole next week, previous back past this one.
        r.click("schedule-next");
        assert_eq!(r.cursor().anchor, date(2026, 12, 21));
        assert!(!r.drawn("schedule-today-column"));
        r.click("schedule-prev");
        r.click("schedule-prev");
        assert_eq!(r.cursor().anchor, date(2026, 12, 7));
        r.click("schedule-today");
        assert_eq!(r.cursor().anchor, date(2026, 12, 14));
        assert!(r.drawn("schedule-today-column"));
    }

    #[gpui::test]
    fn the_month_grid_starts_on_monday(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.simulate_resize(gpui::size(px(2560.0), px(1440.0)));
        r.click("schedule-view-month");
        // December 2026's grid starts on Monday 30 November.
        let first = bounds(&mut r, "schedule-cell-0").unwrap();
        let sunday = bounds(&mut r, "schedule-cell-6").unwrap();
        let next = bounds(&mut r, "schedule-cell-7").unwrap();
        assert!(first.left() < sunday.left());
        assert!(
            (next.left() - first.left()).abs() < px(1.0),
            "a row is a week"
        );
        let (start, _) = r.cursor().days();
        assert_eq!(start.weekday(), jiff::civil::Weekday::Monday);
        assert_eq!(start, date(2026, 11, 30));
    }

    #[gpui::test]
    fn the_format_filter_asks_again_for_that_format(cx: &mut TestAppContext) {
        let mut listings = busy_week();
        listings[0].format = Some(MediaFormat::Movie);
        let mut r = rig(cx, Ok(listings));
        r.click("schedule-scope-all");
        assert!(r.drawn("schedule-entry-0-2"));
        r.click("schedule-format");
        let movie = 1 + FORMATS
            .iter()
            .position(|f| *f == MediaFormat::Movie)
            .unwrap();
        let option: &'static str =
            Box::leak(format!("schedule-format-option-{movie}").into_boxed_str());
        r.click(option);
        assert_eq!(
            r.view.read_with(r.cx, |v, _| v.format()),
            Some(MediaFormat::Movie)
        );
        assert!(r.drawn("schedule-entry-0-0"));
        assert!(!r.drawn("schedule-entry-0-1"), "only the film is left");
    }

    #[gpui::test]
    fn the_week_counts_down_on_the_minute(cx: &mut TestAppContext) {
        let soon = vec![listing(1, 5, noon() + Duration::from_secs(150), None)];
        let r = rig(cx, Ok(soon));
        r.cx.run_until_parked();
        let text = |r: &Rig<'_>| {
            r.view.read_with(r.cx, |v, cx| {
                until(noon() + Duration::from_secs(150), v.now(cx), cx).map(|s| s.to_string())
            })
        };
        assert_eq!(text(&r).as_deref(), Some("in 3 min"));
        let drawn = |r: &Rig<'_>| {
            r.view
                .read_with(r.cx, |v, _| v.drawn_countdowns.borrow().clone())
        };
        assert_eq!(drawn(&r), ["in 3 min"]);
        let armed = r.view.read_with(r.cx, |v, _| v.clock_armed());
        assert!(armed, "a countdown keeps the minute timer set");
        r.cx.executor().advance_clock(Duration::from_secs(60));
        r.cx.run_until_parked();
        assert_eq!(text(&r).as_deref(), Some("in 2 min"));
        assert_eq!(drawn(&r), ["in 2 min"], "the screen was drawn again");
        r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
        assert!(
            !r.view.read_with(r.cx, |v, _| v.clock_armed()),
            "no minute timer while hidden"
        );
        r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
        r.cx.run_until_parked();
        r.cx.executor().advance_clock(Duration::from_secs(120));
        r.cx.run_until_parked();
        assert_eq!(text(&r), None);
        let armed = r.view.read_with(r.cx, |v, _| v.clock_armed());
        assert!(!armed, "nothing left to count down to");
    }

    #[gpui::test]
    fn a_premiere_past_the_drawn_cards_keeps_the_clock_going(cx: &mut TestAppContext) {
        // Sixty aired episodes fill today's column; the premiere after
        // them is listed under the week only.
        let mut day: Vec<Listing> = (1..=60_u32)
            .map(|n| {
                listing(
                    1,
                    n + 1,
                    noon() - Duration::from_secs(u64::from(n) * 60),
                    None,
                )
            })
            .collect();
        day.push(listing(
            7,
            1,
            noon() + Duration::from_secs(150),
            Some("Paper Moon"),
        ));
        let mut r = rig(cx, Ok(day));
        r.click("schedule-scope-all");
        assert!(!r.drawn("schedule-entry-3-60"), "not among the cards");
        assert!(r.drawn("schedule-premiere-0"));
        assert!(r.view.read_with(r.cx, |v, _| v.clock_armed()));
    }

    #[gpui::test]
    fn a_premiere_under_more_still_marks_its_day(cx: &mut TestAppContext) {
        let mut busy: Vec<Listing> = (1..=3)
            .map(|n| {
                listing(
                    n,
                    5,
                    noon() + HOUR * u32::try_from(n).unwrap(),
                    Some("Show"),
                )
            })
            .collect();
        busy.push(listing(9, 1, noon() + HOUR * 6, Some("New show")));
        let mut r = rig(cx, Ok(busy));
        r.click("schedule-scope-all");
        r.click("schedule-view-month");
        assert!(r.drawn("schedule-more-17"));
        assert!(r.drawn("schedule-premiere-mark-17"));
        assert!(!r.drawn("schedule-premiere-mark-18"));
    }

    #[gpui::test]
    fn narrow_month_cells_show_a_tally_and_wide_ones_covers(cx: &mut TestAppContext) {
        // Today, the 17th, has four: one more than a cell lists. The
        // fourth is a premiere, hidden under +1 more.
        let mut week = busy_week();
        week.retain(|l| l.airing.episode != 1);
        week.push(listing(90, 5, noon() + HOUR * 5, Some("Fourth")));
        week.push(listing(91, 5, noon() + HOUR * 6, Some("Fifth")));
        week.push(listing(92, 1, noon() + HOUR * 7, Some("Premiere")));
        let mut r = rig_beside(cx, Ok(week), Some(px(232.0)));
        r.click("schedule-scope-all");
        r.click("schedule-view-month");
        r.cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
        assert!(!r.drawn("schedule-mini-17-0"), "no covers in a narrow cell");
        assert!(r.drawn("schedule-count-17"));
        assert!(!r.drawn("schedule-more-17"), "the count says it all");
        assert!(
            r.drawn("schedule-count-premiere-17"),
            "the premiere under the count still shows"
        );
        assert!(r.drawn("schedule-count-18") && !r.drawn("schedule-count-premiere-18"));
        let labels = r.view.read_with(r.cx, |v, cx| {
            let Some(Ok(t)) = v.answer.as_ref() else {
                panic!("an answer");
            };
            let Layout::Month(cells) = &t.layout else {
                panic!("a month");
            };
            (tally_label(&cells[17], cx), tally_label(&cells[18], cx))
        });
        assert_eq!(labels.0, "5 episodes · Premiere");
        assert_eq!(labels.1, "2 episodes");
        r.cx.simulate_resize(gpui::size(px(1920.0), px(1080.0)));
        assert!(r.drawn("schedule-mini-17-0"));
        assert!(r.drawn("schedule-more-17"), "wide, the rest is +N more");
        assert!(r.drawn("schedule-premiere-mark-17"));
        assert!(!r.drawn("schedule-count-17"));
    }

    #[gpui::test]
    fn the_format_filter_follows_the_language(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.cx.run_until_parked();
        let first = |r: &mut Rig<'_>| {
            r.view
                .read_with(r.cx, |v, cx| v.formats.read(cx).options()[0].to_string())
        };
        assert_eq!(first(&mut r), "All formats");
        r.cx.update(|_, cx| Prefs::update(cx, |s| s.language = Some("es".into())));
        r.cx.run_until_parked();
        assert_eq!(first(&mut r), "Todos los formatos");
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
        assert!(r.drawn("schedule-entry-3-0"));
        assert!(r.drawn("schedule-entry-3-1"));
        assert!(!r.drawn("schedule-entry-4-0"), "not on my lists");
        assert_eq!(
            r.source.calls.lock().unwrap().as_slice(),
            [Query::Works(vec![key(1)])]
        );
        r.click("schedule-entry-3-1");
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
        assert!(r.drawn("schedule-entry-3-0"));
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
        r.click("schedule-entry-4-0");
        assert_eq!(
            r.opened.lock().unwrap().as_slice(),
            [Route::Work(WorkKey::Remote(key(7)))]
        );
    }

    #[gpui::test]
    fn the_mark_of_a_work_of_mine_stays_clear_of_the_cards_corners(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.click("schedule-scope-all");
        let radius = Theme::shelf_dark("sans-serif".into()).radii.card;
        let mut marks = 0;
        for d in 0..7 {
            for n in 0..6 {
                let Some(bar) = bounds(&mut r, &format!("schedule-entry-{d}-{n}-mine")) else {
                    continue;
                };
                let card = bounds(&mut r, &format!("schedule-entry-{d}-{n}")).expect("its card");
                assert!(
                    bar.top() >= card.top() + radius - px(0.01),
                    "{bar:?} {card:?}"
                );
                assert!(
                    bar.bottom() <= card.bottom() - radius + px(0.01),
                    "{bar:?} {card:?}"
                );
                assert!(bar.size.height > px(0.0));
                marks += 1;
            }
        }
        assert!(marks > 0, "a work of mine is marked");
    }

    #[gpui::test]
    fn previous_next_and_today_move_the_window(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.click("schedule-next");
        assert_eq!(r.cursor().anchor, date(2026, 12, 21));
        assert_eq!(r.state(), State::Empty(Scope::Mine));
        assert!(!r.drawn("schedule-today-column"));
        r.click("schedule-prev");
        r.click("schedule-prev");
        assert_eq!(r.cursor().anchor, date(2026, 12, 7));
        r.click("schedule-today");
        assert_eq!(r.cursor().anchor, date(2026, 12, 14));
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
        // Thursday 3 December opens its week, from Monday 30 November.
        r.click("schedule-cell-3");
        assert_eq!(
            r.cursor(),
            Cursor {
                view: View::Week,
                anchor: date(2026, 11, 30)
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
        assert!(r.drawn("schedule-entry-3-59"));
        assert!(!r.drawn("schedule-entry-3-60"));
        assert!(r.drawn("schedule-column-more-3"));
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
        // Then midnight: the same week, laid out again for the new today.
        wait(&mut r, HOUR * 10);
        assert_eq!(ticks(&mut r), 3);
        assert_eq!(r.cursor().anchor, date(2026, 12, 14));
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
        assert!(r.drawn("schedule-entry-3-0"));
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
        assert!(r.drawn("schedule-entry-3-0"));
    }

    #[gpui::test]
    fn older_episodes_show_while_they_refresh(cx: &mut TestAppContext) {
        let mut r = rig(cx, Ok(timetable()));
        r.source.pending.store(true, Ordering::SeqCst);
        r.cx.run_until_parked();
        assert_eq!(r.state(), State::Ready);
        assert!(r.drawn("schedule-entry-3-0"));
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
        assert!(r.drawn("schedule-entry-3-0"), "what there is still shows");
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
        assert!(r.drawn("schedule-entry-4-0"));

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
        let mut listings = timetable();
        // Next Tuesday, so the next week has something to draw.
        listings.push(listing(7, 2, noon() + HOUR * 24 * 5, Some("Paper Moon")));
        let mut r = rig(cx, Ok(listings));
        r.click("schedule-scope-all");
        let before = r.view.read_with(r.cx, |v, _| v.drawn_fade()).unwrap();
        let away = |r: &mut Rig<'_>, d| {
            r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
            r.cx.executor().advance_clock(d);
            r.cx.run_until_parked();
            r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
            r.cx.run_until_parked();
            r.view.update(r.cx, |_, cx| cx.notify());
            r.cx.run_until_parked();
        };
        // Into Friday: the same week, refreshed in place.
        away(&mut r, HOUR * 13);
        assert_eq!(r.cursor().anchor, date(2026, 12, 14));
        assert_eq!(r.view.read_with(r.cx, |v, _| v.drawn_fade()), Some(before));
        // Into Monday: the next week, which fades in.
        away(&mut r, HOUR * 72);
        assert_eq!(r.cursor().anchor, date(2026, 12, 21));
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
            r.drawn("schedule-entry-3-0"),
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
            assert_eq!(period(week(date(2026, 12, 18)), cx), "14 Dec – 20 Dec");
            assert_eq!(period(week(date(2026, 12, 14)), cx), "14 Dec – 20 Dec");
            assert_eq!(period(week(date(2026, 12, 20)), cx), "14 Dec – 20 Dec");
            assert_eq!(
                period(week(date(2026, 12, 3)), cx),
                "30 Nov – 6 Dec",
                "across a month's end"
            );
            assert_eq!(
                period(week(date(2026, 12, 29)), cx),
                "28 Dec 2026 – 3 Jan 2027",
                "across New Year"
            );
            assert_eq!(period(month(date(2026, 12, 17)), cx), "December 2026");
            cx.set_global(I18n::new("es"));
            assert_eq!(period(month(date(2026, 12, 17)), cx), "diciembre de 2026");
            assert_eq!(
                period(week(date(2026, 12, 29)), cx),
                "28 dic 2026 – 3 ene 2027"
            );
        });
    }

    #[test]
    fn times_are_local() {
        let west = TimeZone::fixed(jiff::tz::offset(-5));
        assert_eq!(clock(noon(), &TimeZone::UTC), "12:00");
        assert_eq!(clock(noon(), &west), "07:00");
    }

    /// The screen over services with the sync worker run by hand, signed
    /// in or not, the catalogue holding the work 40 (adult or not), and a
    /// week with two premieres: Kite Season (12), being watched, and
    /// Paper Harbour (40), in no list.
    struct AddRig<'a> {
        f: crate::services::sync::tests::Fixture,
        services: Entity<Services>,
        worker: crate::services::worker::Inline,
        cx: &'a mut VisualTestContext,
        opened: Arc<Mutex<Vec<Route>>>,
    }

    fn add_rig(cx: &mut TestAppContext, signed_in: bool, adult: bool) -> AddRig<'_> {
        use crate::services::{
            Config,
            catalog::{Catalog, inline_runner, tests::session},
            fake_catalog,
            session::{Fixed, SharedSession},
            sync::tests as fixtures,
        };
        init(cx);
        let source = Arc::new(Switch::default());
        *source.answer.lock().unwrap() = Some(Ok(vec![
            listing(12, 1, noon() + HOUR * 6, Some("Kite Season")),
            listing(40, 1, noon() + HOUR * 24, Some("Paper Harbour")),
        ]));
        cx.update(|cx| cx.set_global(Schedules(source)));
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(signed_in.then(fixtures::token))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.expect("a tracker is configured");
        let pages = fake_catalog::shared();
        pages.put_work(RKind::Anime, 40, "Paper Harbour", adult);
        let shared = SharedSession::default();
        shared.set(signed_in.then(|| session(Some(false))));
        let catalog = Arc::new(Catalog::new(
            pages,
            shared,
            inline_runner(),
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(catalog));
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        let (view, cx) = cx.add_window_view(|_, cx| {
            ScheduleView::with_clock(s, images, Some(noon()), TimeZone::UTC, cx)
        });
        cx.simulate_resize(gpui::size(px(1400.0), px(1000.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route), _| {
                seen.lock().unwrap().push(*route);
            })
            .detach();
        });
        let mut r = AddRig {
            f,
            services,
            worker,
            cx,
            opened,
        };
        r.click("schedule-scope-all");
        r
    }

    impl AddRig<'_> {
        fn draw(&mut self) {
            self.cx.run_until_parked();
            self.cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        }

        fn drawn(&mut self, selector: &'static str) -> bool {
            self.draw();
            self.cx.debug_bounds(selector).is_some()
        }

        fn click(&mut self, selector: &'static str) {
            self.draw();
            let bounds = self
                .cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"));
            self.cx.simulate_click(bounds.center(), Modifiers::none());
            self.draw();
        }

        fn adds(&self) -> Vec<domain::outbox::OutboxEntry> {
            let key = crate::services::sync::tracker_key(self.f.fake.as_ref());
            self.f
                .store
                .outbox_dequeue(&key, 10)
                .unwrap()
                .into_iter()
                .filter(|o| o.adds)
                .collect()
        }
    }

    #[gpui::test]
    fn a_premiere_not_in_the_lists_is_added_to_planning(cx: &mut TestAppContext) {
        let mut r = add_rig(cx, true, false);
        assert!(
            r.drawn("schedule-premiere-0-listed"),
            "Kite Season is watched"
        );
        assert!(!r.drawn("schedule-premiere-0-add"));
        r.click("schedule-premiere-1-add");
        assert_eq!(r.opened.lock().unwrap().len(), 0, "the card stays");
        // Read, then shown in the lists at once.
        assert!(r.drawn("schedule-premiere-1-listed"));
        let listed = r
            .services
            .read_with(r.cx, |s, _| s.listed(key(40)).map(|e| e.status));
        assert_eq!(listed, Some(ListStatus::Planning));
        r.worker.pump();
        let adds = r.adds();
        assert_eq!(adds.len(), 1);
        assert_eq!(
            adds[0].update.status,
            Some(domain::tracker::ListStatus::Planning)
        );
        r.worker.pass();
        assert_eq!(r.adds().len(), 0, "sent");
        assert!(r.drawn("schedule-premiere-1-listed"));
    }

    #[gpui::test]
    fn a_premiere_the_read_does_not_vouch_for_is_not_added(cx: &mut TestAppContext) {
        let mut r = add_rig(cx, true, true);
        r.click("schedule-premiere-1-add");
        r.worker.pump();
        assert_eq!(r.adds().len(), 0);
        assert!(r.drawn("schedule-premiere-1-failure:Hidden"));
        let listed = r
            .services
            .read_with(r.cx, |s, _| s.listed(key(40)).is_some());
        assert!(!listed);
    }

    #[gpui::test]
    fn signed_out_a_premiere_offers_no_add(cx: &mut TestAppContext) {
        let mut r = add_rig(cx, false, false);
        assert!(r.drawn("schedule-premiere-1"));
        assert!(!r.drawn("schedule-premiere-1-add"));
        assert!(!r.drawn("schedule-premiere-0-add"));
    }

    /// Serves every work its own art, `Work <id>` getting a banner
    /// [`BANNER_WIDTH`] + id pixels wide, as wide as the tracker's (about
    /// 3 MB decoded at full size), and a cover [`COVER_WIDTH`] + id wide,
    /// both of a colour whose red is the id; counts what it serves.
    struct Gallery {
        made: Mutex<std::collections::HashMap<(u64, bool), Vec<u8>>>,
        served: std::sync::atomic::AtomicUsize,
    }

    const BANNER_WIDTH: u32 = 1840;
    const COVER_WIDTH: u32 = 200;

    /// The work an address of [`busy_art_week`] is for, and whether it is
    /// its banner.
    fn art_of(url: &tracker::ImageUrl) -> (u64, bool) {
        let path = url.as_str().rsplit('/').next().unwrap();
        let id = path.trim_end_matches(".png").parse().unwrap();
        (id, url.as_str().contains("/banner/"))
    }

    impl crate::services::covers::CoverFetch for Gallery {
        fn fetch(&self, url: &tracker::ImageUrl) -> Result<Vec<u8>, String> {
            self.served.fetch_add(1, Ordering::SeqCst);
            let (id, banner) = art_of(url);
            let extra = u32::try_from(id).unwrap();
            let (w, h) = if banner {
                (BANNER_WIDTH + extra, 400)
            } else {
                (COVER_WIDTH + extra, 300)
            };
            let red = u8::try_from(id).unwrap();
            Ok(self
                .made
                .lock()
                .unwrap()
                .entry((id, banner))
                .or_insert_with(|| {
                    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([red, 7, 9, 255]));
                    let mut out = Vec::new();
                    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                        .unwrap();
                    out
                })
                .clone())
        }
    }

    /// This week, Monday 14 to Sunday 20 December, with `per_day` episodes
    /// a day, each work with its own banner and cover, as the tracker's
    /// busy weeks have.
    fn busy_art_week(per_day: u32) -> Vec<Listing> {
        use crate::ui::cover::testing::url;
        let monday = noon() - HOUR * 72;
        (0..7_u32)
            .flat_map(|d| {
                (0..per_day).map(move |k| {
                    let id = u64::from(100 + d * per_day + k);
                    Listing {
                        cover: Some(url(&format!("cover/{id}.png"))),
                        banner: Some(url(&format!("banner/{id}.png"))),
                        episodes: Some(12),
                        format: Some(MediaFormat::Tv),
                        ..listing(
                            id,
                            if k == 0 { 1 } else { 5 },
                            monday + HOUR * (24 * d) + Duration::from_secs(300 * u64::from(k)),
                            Some(&format!("Work {id}")),
                        )
                    }
                })
            })
            .collect()
    }

    /// Runs what is due, at most `limit` steps; whether everything
    /// settled. An image cache that keeps evicting what the screen shows
    /// never does: each image loaded pushes out another the next frame
    /// asks for again.
    fn settle(cx: &mut VisualTestContext, limit: usize) -> bool {
        for _ in 0..limit {
            if !cx.executor().tick() {
                return true;
            }
        }
        false
    }

    #[gpui::test]
    fn a_full_week_of_banners_loads_once_and_stays_still(cx: &mut TestAppContext) {
        use crate::images::{
            DEFAULT_BUDGET,
            art::{CARD_BANNER_SLOT, Kind},
        };
        // 63 cards at the owner's window, and 154, a very busy week, at a
        // wide one: before, the first evicted the banners it showed, and
        // the second, at full size, held more than the whole budget.
        for (per_day, w, h) in [(9, 1600.0, 1044.0), (22, 2560.0, 1440.0)] {
            let gallery = Arc::new(Gallery {
                made: Mutex::default(),
                served: std::sync::atomic::AtomicUsize::new(0),
            });
            let fetch: Arc<dyn crate::services::covers::CoverFetch> = gallery.clone();
            cx.update(|cx| cx.set_global(crate::services::covers::Covers::with(fetch)));
            let week = busy_art_week(per_day);
            let banners = week.len();
            let mut r = rig_cached(cx, Ok(week), None, noon(), DEFAULT_BUDGET);
            r.cx.simulate_resize(gpui::size(px(w), px(h)));
            r.view
                .update(r.cx, |v, cx| v.set_scope(Scope::Everything, cx));
            assert!(settle(r.cx, 50_000), "{banners} at {w}: never settled");
            r.cx.run_until_parked();
            let images = r.view.read_with(r.cx, |v, _| v.images.clone());
            let (held, scale) = images.read_with(r.cx, |c, _| (c.used_bytes(), c.scale()));
            // The cards' banners are decoded at the card's size: well
            // within the budget, with nothing evicted.
            assert!(
                held <= DEFAULT_BUDGET,
                "{banners} at {w}: {held} bytes held"
            );

            // Frame after frame, nothing loads, nothing goes, and every
            // card draws its own work's banner, at the card's size.
            let counts = |r: &mut Rig<'_>| {
                let (loads, evictions) =
                    images.read_with(r.cx, |c, _| (c.artwork_finished(), c.evictions()));
                (loads, evictions, gallery.served.load(Ordering::SeqCst))
            };
            let before = counts(&mut r);
            assert_eq!(before.1, 0, "{banners} at {w}: nothing evicted");
            assert_eq!(
                before.2,
                banners + 7,
                "{banners} at {w}: each banner and premiere's cover downloaded once"
            );
            let slot = Kind::CardBanner.target(scale);
            assert_eq!(
                slot.max_width,
                CARD_BANNER_SLOT.0 * 2,
                "at the tests' scale"
            );
            let card_width = i32::try_from(slot.max_width).unwrap();
            crate::ui::cover::testing::drawn();
            for frame in 0..3 {
                r.cx.update(|window, _| window.refresh());
                r.cx.run_until_parked();
                assert_eq!(
                    counts(&mut r),
                    before,
                    "{banners} at {w}: frame {frame} loaded or evicted"
                );
                let mut cards = 0;
                for (title, kind, shown) in crate::ui::cover::testing::drawn() {
                    let id: u32 = title.trim_start_matches("Work ").parse().unwrap();
                    let width = match kind {
                        Kind::CardBanner => {
                            cards += 1;
                            card_width
                        }
                        Kind::Cover => i32::try_from(COVER_WIDTH + id).unwrap(),
                        Kind::Banner | Kind::Backdrop => panic!("{title} drawn as {kind:?}"),
                    };
                    let red = u8::try_from(id).unwrap();
                    assert_eq!(
                        shown,
                        Some((width, red)),
                        "{banners} at {w}: {title} as {kind:?}"
                    );
                }
                assert_eq!(cards, banners, "{banners} at {w}: every card is drawn");
            }

            // Idle, the screen does not draw again by itself.
            let renders = r.view.read_with(r.cx, |v, _| v.renders.get());
            for _ in 0..20 {
                r.cx.executor().advance_clock(Duration::from_millis(500));
                r.cx.run_until_parked();
            }
            assert_eq!(
                r.view.read_with(r.cx, |v, _| v.renders.get()),
                renders,
                "{banners} at {w}: idle frames"
            );
            assert_eq!(counts(&mut r), before, "{banners} at {w}: idle loads");
        }
    }
}
