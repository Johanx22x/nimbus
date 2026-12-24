// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Home, as arrangement A draws it: the Spotlight carousel, "Airing",
//! "Anime in progress" beside "Manga in progress", "Recently added",
//! "Trending now", and a quiet "Customize home" link at the bottom. "This
//! week" is still there to turn on. Both kinds mix here, anime first.
//!
//! "Airing" counts down to each episode. Its text changes once a minute
//! at most, so it redraws on a timer to the next change
//! ([`home::next_tick`]), never every frame.
//!
//! The Spotlight moves on every [`INTERVAL`] and holds still while the
//! pointer is over it; the current thumbnail fills up as the slide's time
//! runs. Slides cross-fade over [`FADE`]. The system's reduce-motion
//! setting turns off both the autoplay and the fade.

use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime},
};

use fluent_bundle::FluentArgs;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Context, Div, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Render, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Task, Window, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px, relative,
};
use jiff::{
    Timestamp,
    civil::{Date, Weekday},
    tz::TimeZone,
};
use tracker::{MediaCard, sync::WorkKey as RemoteKey};

#[cfg(test)]
mod plus_one_tests;
mod sections;

pub use sections::pair_fits;

use super::{
    ButtonKind, Navigate, action_button, art_frame, cover,
    cover_row::CoverRow,
    icons::{Icon, icon},
    kind_badge,
    layout::{self, CardFocus, ContentBox, Grid, page_row},
    muted, primary_button,
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route},
    prefs::Prefs,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services, discover,
        home::{self, AiringCard, AiringStatus, Chip, Day, LOOKBACK, ProgressCard, Slide},
        library::{self, Item},
        trending::{Trending, TrendingState},
        upstream::Upstream,
    },
    settings::HomeSection,
    theme::Theme,
};

/// How long a Spotlight slide stays.
pub const INTERVAL: Duration = Duration::from_secs(7);

/// How long slides cross-fade.
pub const FADE: Duration = Duration::from_millis(400);

/// How many works "Recently added" holds; those past the width scroll.
const RECENT: usize = 16;

/// How long after a failed read Home asks again: the catalogue's own
/// back-off, so the ask finds it ready to read again.
const AIRING_RETRY: Duration = crate::services::airing::RETRY_AFTER;

/// The line under a "Trending now" card. The row mixes anime and manga,
/// so it names the medium, then what the work holds when known ("Anime ·
/// 12 episodes", "Manga · 40 chapters"), else Discover's line.
fn trending_meta(card: &MediaCard, cx: &App) -> SharedString {
    let anime = card.media.kind == tracker::MediaKind::Anime;
    let count = if anime {
        card.media.episodes
    } else {
        card.media.chapters
    }
    .filter(|n| *n > 0);
    let Some(count) = count else {
        return super::discover::card_meta(card, cx);
    };
    let mut args = FluentArgs::new();
    args.set("count", count);
    let what = cx.t_args(
        if anime {
            "card-episodes"
        } else {
            "card-chapters"
        },
        &args,
    );
    let kind = cx.t(if anime {
        "trending-kind-anime"
    } else {
        "trending-kind-manga"
    });
    format!("{kind} · {what}").into()
}

/// Asks to open Discover on its trending list: "View all" of "Trending
/// now". The app shows Discover with that list picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenTrending;

/// Asks to open the Library on a media tab's list in progress (watching
/// or reading): "Show all" of "Anime in progress" or "Manga in progress".
/// The app picks that tab and list, then shows the Library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenInProgress(pub MediaKind);

/// Where a section heading's link goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeaderLink {
    /// A page as it was left.
    Page(Route),
    /// Discover's trending list.
    Trending,
    /// The Library's list in progress of a media tab.
    InProgress(MediaKind),
}

/// The Spotlight's state: which slide shows, how long it has shown, and
/// the timers that move it on.
struct Carousel {
    index: usize,
    /// The slide fading out, while a fade runs.
    previous: Option<usize>,
    /// Counts fades, so each runs as a new animation.
    fades: usize,
    /// Time the current slide has shown, up to the last pause.
    elapsed: Duration,
    /// When the slide last started or resumed; `None` while it is still.
    since: Option<Instant>,
    hovered: bool,
    /// Counts restarts of the progress bar.
    runs: usize,
    timer: Option<Task<()>>,
    fade_timer: Option<Task<()>>,
}

/// The Home screen.
pub struct HomeView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    slides: Vec<Slide>,
    days: Vec<Day>,
    /// Whether the week's airing times are known yet.
    week_status: AiringStatus,
    recent: Vec<Item>,
    /// "Airing", soonest first.
    airing: Vec<AiringCard>,
    /// "Anime in progress" and "Manga in progress".
    anime: Vec<ProgressCard>,
    manga: Vec<ProgressCard>,
    /// The layout the sections were picked for: which sections show
    /// decides which works the others leave out.
    built_layout: Vec<(HomeSection, bool)>,
    airing_row: CoverRow,
    /// Redraws "Airing" when its countdowns change.
    tick: Option<Task<()>>,
    /// The wall clock, for tests: a time and the executor's instant it
    /// stood at, so the clock moves with the test executor. `None` reads
    /// the system's.
    clock: Option<(SystemTime, Instant)>,
    /// Frames drawn, for tests.
    frames: usize,
    /// The library's works by tracker key, for "Trending now".
    index: HashMap<RemoteKey, Item>,
    /// "Trending now", shared with the other screens that show it.
    trending: Entity<Trending>,
    carousel: Carousel,
    customizing: bool,
    /// Home is the screen on top.
    visible: bool,
    /// The window is focused.
    active: bool,
    /// Rebuilds at the next local midnight or airing time.
    refresh: Option<Task<()>>,
    rebuilds: usize,
    /// The local date of the last rebuild.
    built_on: Option<Date>,
    scroll: SmoothScrollHandle,
    week_scroll: SmoothScrollHandle,
    recent_scroll: SmoothScrollHandle,
    recent_focus: CardFocus,
    /// The recent card that had focus at the last frame.
    recent_shown: Option<usize>,
}

/// Today's local date.
fn today() -> Option<Date> {
    Timestamp::try_from(SystemTime::now())
        .ok()
        .map(|t| t.to_zoned(TimeZone::system()).date())
}

impl EventEmitter<Navigate> for HomeView {}
impl EventEmitter<OpenTrending> for HomeView {}
impl EventEmitter<OpenInProgress> for HomeView {}

fn motion(cx: &App) -> bool {
    !cx.reduce_motion()
}

fn section_shown(section: HomeSection, cx: &App) -> bool {
    Prefs::settings(cx).home.layout().contains(&(section, true))
}

fn spotlight_shown(cx: &App) -> bool {
    section_shown(HomeSection::Spotlight, cx)
}

impl HomeView {
    /// Home over `services`, drawing art through `images`, with its own
    /// trending list.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let trending = gpui::AppContext::new(cx, |cx| Trending::new(services.clone(), cx));
        Self::with_trending(services, images, trending, window, cx)
    }

    /// Home over `services`, drawing art through `images`, showing the
    /// app's shared `trending` list.
    pub fn with_trending(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        trending: Entity<Trending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // A read that ended, or a change of account that dropped the list.
        cx.observe(&trending, |this, _, cx| {
            this.ensure_trending(cx);
            cx.notify();
        })
        .detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            // New airing times come in as upstream changes.
            if matches!(*changed, Changed::Library | Changed::Upstream) {
                this.refresh_data(cx);
            }
            // A session that opened or closed may change the policy.
            this.ensure_trending(cx);
            cx.notify();
        })
        .detach();
        cx.observe_global::<Prefs>(|this, cx| {
            // Which sections show decides what the others leave out.
            if Prefs::settings(cx).home.layout() != this.built_layout {
                this.refresh_data(cx);
            }
            this.sync_playing(cx);
            this.ensure_trending(cx);
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            this.active = window.is_window_active();
            // The midnight timer waits on a monotonic clock, which stops
            // while the machine sleeps: catch up on a day change here.
            if this.active && this.built_on != today() {
                this.refresh_data(cx);
                cx.notify();
            }
            this.sync_playing(cx);
        })
        .detach();
        let mut this = Self {
            services,
            images,
            slides: Vec::new(),
            days: Vec::new(),
            week_status: AiringStatus::Ready,
            recent: Vec::new(),
            airing: Vec::new(),
            anime: Vec::new(),
            manga: Vec::new(),
            built_layout: Vec::new(),
            airing_row: CoverRow::new(),
            tick: None,
            clock: None,
            frames: 0,
            index: HashMap::new(),
            trending,
            carousel: Carousel {
                index: 0,
                previous: None,
                fades: 0,
                elapsed: Duration::ZERO,
                since: None,
                hovered: false,
                runs: 0,
                timer: None,
                fade_timer: None,
            },
            customizing: false,
            visible: true,
            active: window.is_window_active(),
            refresh: None,
            rebuilds: 0,
            built_on: None,
            scroll: SmoothScrollHandle::new(),
            week_scroll: SmoothScrollHandle::new(),
            recent_scroll: SmoothScrollHandle::new(),
            recent_focus: CardFocus::default(),
            recent_shown: None,
        };
        // Nothing is read for "Trending now" until the app says Home is
        // seen (`set_visible`): it may start under the first run.
        this.rebuild(cx);
        this
    }

    /// Something Home shows changed: build again, or, while hidden, note
    /// that it is out of date (no build date). A hidden Home reads
    /// nothing, so it starts no airing fetch.
    fn refresh_data(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.rebuild(cx);
        } else {
            self.built_on = None;
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.rebuilds += 1;
        self.built_on = today();
        let s = self.services.read(cx);
        let items: Vec<Item> = MediaKind::ALL
            .into_iter()
            .flat_map(|tab| library::items(s.local(), s.remote(), tab))
            .collect();
        let now = self.now(cx);
        let tz = TimeZone::system();
        // To the end of the week, and at least a week and a day ahead:
        // "Airing" needs a weekly show's next episode on its air day too.
        let answer = home::week_span(now, &tz).map_or_default(|(_, until)| {
            let until = now
                .checked_add(home::AIRING_AHEAD)
                .map_or(until, |ahead| ahead.max(until));
            Upstream::get(cx).airing.answer(
                &home::airing_works(&items),
                now.checked_sub(LOOKBACK).unwrap_or(now),
                until,
            )
        });
        self.week_status = answer.status;
        let airings = answer.episodes;
        let old = self.slides.get(self.carousel.index).map(|s| s.item.key);
        let layout = Prefs::settings(cx).home.layout();
        let shown: Vec<HomeSection> = layout
            .iter()
            .filter(|(_, on)| *on)
            .map(|(s, _)| *s)
            .collect();
        let feed = home::feed(&items, &airings, now, &tz, &shown, RECENT);
        self.built_layout = layout;
        self.slides = feed.slides;
        self.days = feed.days;
        self.airing = feed.airing;
        self.anime = feed.anime;
        self.manga = feed.manga;
        let before: Vec<_> = self.recent.iter().map(|i| i.key).collect();
        self.recent = feed.recent;
        let after: Vec<_> = self.recent.iter().map(|i| i.key).collect();
        self.recent_focus.remap(&before, &after);
        self.recent_shown = None;
        self.index = items
            .iter()
            .filter_map(|i| Some((i.remote?, i.clone())))
            .collect();
        // Days and chips change at midnight and as episodes air.
        // A failed read is tried again by the cache after its back-off:
        // build again then, rather than at midnight.
        let next = home::next_home_refresh(&airings, now, &tz);
        let next = if self.week_status == AiringStatus::Failed {
            Some(next.map_or(AIRING_RETRY, |w| w.min(AIRING_RETRY)))
        } else {
            next
        };
        self.refresh = next.map(|wait| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.refresh_data(cx);
                    cx.notify();
                });
            })
        });
        // Keep showing the same work if it is still there.
        let index = old
            .and_then(|k| self.slides.iter().position(|s| s.item.key == k))
            .unwrap_or(0);
        if index != self.carousel.index || self.carousel.timer.is_none() {
            self.carousel.index = index;
            self.carousel.previous = None;
            self.carousel.since = None;
            self.carousel.elapsed = Duration::ZERO;
            self.schedule(cx);
        }
        self.schedule_tick(cx);
    }

    /// The wall clock: the system's, or the test's.
    fn now(&self, cx: &App) -> SystemTime {
        match self.clock {
            Some((wall, at)) => wall + cx.background_executor().now().saturating_duration_since(at),
            None => SystemTime::now(),
        }
    }

    /// Sets the wall clock to `wall` from now on, moving with the test
    /// executor, and builds again.
    #[cfg(test)]
    pub(crate) fn set_clock(&mut self, wall: SystemTime, cx: &mut Context<Self>) {
        self.clock = Some((wall, cx.background_executor().now()));
        self.rebuild(cx);
        // What is on screen was drawn by the system clock.
        cx.notify();
    }

    /// Frames Home drew, for tests.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Redraws "Airing" when the next of its countdowns changes, while it
    /// is seen. A little late rather than early, so the text has changed
    /// when it draws.
    fn schedule_tick(&mut self, cx: &mut Context<Self>) {
        self.tick = None;
        if !self.visible || !section_shown(HomeSection::Airing, cx) {
            return;
        }
        let now = self.now(cx);
        let Some(wait) = self.airing.iter().map(|c| home::next_tick(c.at, now)).min() else {
            return;
        };
        let wait = wait + Duration::from_millis(10);
        self.tick = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                cx.notify();
                this.schedule_tick(cx);
            });
        }));
    }

    /// The Spotlight's slides.
    #[must_use]
    pub fn slides(&self) -> &[Slide] {
        &self.slides
    }

    /// The slide on screen.
    #[must_use]
    pub fn index(&self) -> usize {
        self.carousel.index
    }

    /// Whether a cross-fade is running.
    #[must_use]
    pub fn fading(&self) -> bool {
        self.carousel.previous.is_some()
    }

    /// Whether the customize dialog is open.
    #[must_use]
    pub fn customizing(&self) -> bool {
        self.customizing
    }

    /// Pretends the last rebuild was on another day, for tests.
    #[cfg(test)]
    pub(crate) fn set_built_on(&mut self, date: Date) {
        self.built_on = Some(date);
    }

    /// How many times Home picked its works again, for tests.
    #[must_use]
    pub fn rebuilds(&self) -> usize {
        self.rebuilds
    }

    /// Whether the Spotlight's timer runs: Home on top in a focused
    /// window, the Spotlight shown and not under the pointer, motion
    /// allowed, and more than one slide.
    fn playing(&self, cx: &App) -> bool {
        self.visible
            && self.active
            && motion(cx)
            && spotlight_shown(cx)
            && !self.carousel.hovered
            && self.slides.len() > 1
    }

    /// Adds the time since the slide last resumed to its elapsed time.
    fn bank(&mut self, cx: &mut Context<Self>) {
        if let Some(since) = self.carousel.since.take() {
            let now = cx.background_executor().now();
            self.carousel.elapsed += now.saturating_duration_since(since);
        }
    }

    /// Starts the timer for what is left of the current slide's time, or
    /// stops it when the Spotlight should hold still.
    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.bank(cx);
        self.carousel.timer = None;
        self.carousel.runs += 1;
        if !self.playing(cx) {
            return;
        }
        let left = INTERVAL.saturating_sub(self.carousel.elapsed);
        self.carousel.since = Some(cx.background_executor().now());
        self.carousel.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            let _ = this.update(cx, Self::advance);
        }));
    }

    fn advance(&mut self, cx: &mut Context<Self>) {
        let n = self.slides.len();
        if n > 0 {
            self.go((self.carousel.index + 1) % n, cx);
        }
    }

    /// Shows slide `index`, from the start of its time.
    pub fn go(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.slides.len() {
            return;
        }
        if index != self.carousel.index {
            if motion(cx) {
                self.carousel.previous = Some(self.carousel.index);
                self.carousel.fades += 1;
                let fade = self.carousel.fades;
                self.carousel.fade_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(FADE).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.carousel.fades == fade {
                            this.carousel.previous = None;
                            cx.notify();
                        }
                    });
                }));
            } else {
                self.carousel.previous = None;
            }
            self.carousel.index = index;
        }
        self.carousel.since = None;
        self.carousel.elapsed = Duration::ZERO;
        self.schedule(cx);
        cx.notify();
    }

    /// The pointer entered or left the Spotlight.
    pub fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.carousel.hovered == hovered {
            return;
        }
        self.carousel.hovered = hovered;
        self.schedule(cx);
        cx.notify();
    }

    /// Home came on top or went behind another screen. A hidden Home gets
    /// no unhover event, so the pointer counts as gone.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            // Seen from the start: what it reads only once seen.
            if visible {
                self.ensure_trending(cx);
            }
            return;
        }
        self.visible = visible;
        if !visible {
            self.carousel.hovered = false;
        }
        // Out of date, or built on another day: build again.
        if visible && self.built_on != today() {
            self.rebuild(cx);
        }
        self.ensure_trending(cx);
        self.schedule(cx);
        self.schedule_tick(cx);
        cx.notify();
    }

    /// Starts or stops the timer after something `playing` reads changed.
    fn sync_playing(&mut self, cx: &mut Context<Self>) {
        let running = self.carousel.timer.is_some();
        if running != self.playing(cx) {
            if !motion(cx) {
                self.carousel.previous = None;
                self.carousel.since = None;
                self.carousel.elapsed = Duration::ZERO;
            }
            self.schedule(cx);
        }
    }

    /// The works "Trending now" can show, before the row's own cut.
    #[must_use]
    pub fn trending_cards(&self, cx: &App) -> Vec<MediaCard> {
        self.trending.read(cx).cards(cx)
    }

    /// Asks the shared list for "Trending now" if Home shows it. A hidden
    /// Home, or one with the section off, reads nothing; the list keeps
    /// what it read and its own retry rules.
    fn ensure_trending(&mut self, cx: &mut Context<Self>) {
        if self.visible && section_shown(HomeSection::Trending, cx) {
            self.trending.update(cx, Trending::want);
        }
    }

    /// "View all" of "Trending now": Discover, on its trending list.
    fn open_trending(cx: &mut Context<Self>) {
        cx.emit(OpenTrending);
        cx.emit(Navigate(Route::Discover));
    }

    fn set_customizing(&mut self, on: bool, cx: &mut Context<Self>) {
        self.customizing = on;
        cx.notify();
    }
}

/// "18:30", in the system's time zone.
fn clock(at: SystemTime) -> String {
    Timestamp::try_from(at).map_or_else(
        |_| String::new(),
        |t| t.to_zoned(TimeZone::system()).strftime("%H:%M").to_string(),
    )
}

fn chip_text(chip: Chip, tab: MediaKind, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    match chip {
        Chip::AirsToday { episode, at } => {
            args.set("episode", episode);
            args.set("time", clock(at));
            cx.t_args("spotlight-airs-today", &args)
        }
        Chip::Behind(n) => {
            args.set("count", n);
            cx.t_args("spotlight-behind", &args)
        }
        Chip::NewChapters(n) => {
            args.set("count", n);
            cx.t_args("spotlight-new-chapters", &args)
        }
        Chip::UpNext(n) => {
            args.set("number", n);
            if tab == MediaKind::Anime {
                cx.t_args("spotlight-next-episode", &args)
            } else {
                cx.t_args("spotlight-next-chapter", &args)
            }
        }
    }
}

pub(super) fn weekday(day: Weekday, cx: &App) -> SharedString {
    cx.t(match day {
        Weekday::Monday => "weekday-mon",
        Weekday::Tuesday => "weekday-tue",
        Weekday::Wednesday => "weekday-wed",
        Weekday::Thursday => "weekday-thu",
        Weekday::Friday => "weekday-fri",
        Weekday::Saturday => "weekday-sat",
        Weekday::Sunday => "weekday-sun",
    })
}

/// The ids and label of a section's row in the customize dialog.
fn section_ids(s: HomeSection) -> (&'static str, &'static str, &'static str, &'static str) {
    match s {
        HomeSection::Spotlight => (
            "home-section-spotlight",
            "home-toggle-spotlight",
            "home-up-spotlight",
            "home-down-spotlight",
        ),
        HomeSection::Airing => (
            "home-section-airing",
            "home-toggle-airing",
            "home-up-airing",
            "home-down-airing",
        ),
        HomeSection::AnimeInProgress => (
            "home-section-anime-progress",
            "home-toggle-anime-progress",
            "home-up-anime-progress",
            "home-down-anime-progress",
        ),
        HomeSection::MangaInProgress => (
            "home-section-manga-progress",
            "home-toggle-manga-progress",
            "home-up-manga-progress",
            "home-down-manga-progress",
        ),
        HomeSection::ThisWeek => (
            "home-section-this-week",
            "home-toggle-this-week",
            "home-up-this-week",
            "home-down-this-week",
        ),
        HomeSection::RecentlyAdded => (
            "home-section-recently-added",
            "home-toggle-recently-added",
            "home-up-recently-added",
            "home-down-recently-added",
        ),
        HomeSection::Trending => (
            "home-section-trending",
            "home-toggle-trending",
            "home-up-trending",
            "home-down-trending",
        ),
    }
}

/// The Spotlight's corner radius, as the prototype's `.spot`.
const SPOT_RADIUS: Pixels = px(20.0);

/// The Spotlight's height in a window `window_h` tall: 58% of it, from
/// 380 to 580 px, as the prototype's `clamp(380px, 58vh, 580px)`.
#[must_use]
pub fn spotlight_height(window_h: Pixels) -> Pixels {
    (window_h * 0.58).clamp(px(380.0), px(580.0))
}

/// A Spotlight narrower than this hides its cover thumbnails for dots:
/// the text column (560 px and its padding) and the row of thumbnails
/// would overlap.
const THUMBS_FROM: Pixels = px(1080.0);

/// A Spotlight narrower than this sets its title smaller and lays one
/// even shade over the art, as the text then takes most of the width.
const SPOT_NARROW: Pixels = px(700.0);

/// The shade colour over the Spotlight's art, at `alpha`.
fn shade(alpha: f32) -> gpui::Rgba {
    gpui::Rgba {
        r: 11.0 / 255.0,
        g: 12.0 / 255.0,
        b: 14.0 / 255.0,
        a: alpha,
    }
}

/// The width of [`spot_edge`]: twice the banner's inset, so its inner
/// edge falls on the banner's solid pixels.
const SPOT_EDGE: Pixels = px(2.0);

/// A ring of the window's background around the Spotlight's whole box,
/// over the banner and its shades. The banner sits a hairline inside the
/// box, so the ring's outer edge is over nothing and its solid part over
/// the banner's anti-aliased edge, which then never blends with a shade
/// on any side: where there is no shade (the top right), the ring is the
/// background the banner's edge would show anyway.
fn spot_edge(cx: &App) -> gpui::Div {
    div()
        .debug_selector(|| "spot-edge".into())
        .absolute()
        .inset_0()
        .rounded(SPOT_RADIUS)
        .border(SPOT_EDGE)
        .border_color(Theme::get(cx).colors.background)
}

/// Narrowest a day of "This week" gets: a 30 px cover beside two lines
/// of a title still holds about 15 characters a line.
const DAY_MIN: Pixels = px(160.0);
/// Space between days.
const DAY_GAP: Pixels = px(10.0);
/// Space between shelf cards, as the prototype's `.shelf`.
const SHELF_GAP: Pixels = px(16.0);
/// Room above a shelf for a card lifted under the pointer.
const LIFT_ROOM: Pixels = px(6.0);

/// How the days of "This week" are laid out across `width`: `(width of
/// a day, whether the row scrolls)`. Seven columns when seven days
/// of 160 px fit; else as many whole days as fit, and the row scrolls
/// to the rest, so no day is cut at rest.
#[must_use]
pub fn week_columns(width: Pixels) -> (Pixels, bool) {
    let grid = Grid::fit(width, DAY_MIN, DAY_GAP);
    if grid.cols >= 7 {
        (
            Grid::fit(width, (width - DAY_GAP * 6.0) / 7.0, DAY_GAP).card,
            false,
        )
    } else {
        (grid.card, true)
    }
}

/// A row that scrolls sideways only: the wheel still scrolls the page,
/// a touchpad or Shift+wheel the row. Its padding keeps room for the
/// focus ring (and `top` more above, for a lifted card) inside the row,
/// which clips, while negative margins keep the cards in line with the
/// section's title.
fn side_row(
    id: &'static str,
    scroll: &SmoothScrollHandle,
    top: Pixels,
    gap: Pixels,
) -> Stateful<Div> {
    let ring = super::FOCUS_RING;
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .gap(gap)
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(scroll.handle())
        .pt(top + ring)
        .px(ring)
        .pb(ring)
        .mt(-top - ring)
        .mx(-ring)
        .mb(-ring)
}

impl HomeView {
    /// A section's heading: the title and a link on the right, as the
    /// prototype's `.sh`.
    fn section_header(
        title: SharedString,
        link: Option<(&'static str, SharedString, HeaderLink)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap(theme.spacing.md)
            .child(super::section_title(title, cx))
            .when_some(link, |d, (id, label, target)| {
                d.child(
                    super::focusable(
                        div()
                            .id(id)
                            .debug_selector(move || id.to_owned())
                            .ml_auto()
                            .rounded(theme.radii.sm)
                            .text_size(theme.text.caption)
                            .text_color(c.accent)
                            .hover(move |s| s.text_color(c.accent_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _, _, cx| match target {
                                HeaderLink::Page(route) => cx.emit(Navigate(route)),
                                // The root shows Discover's trending list,
                                // nothing narrowing it.
                                HeaderLink::Trending => Self::open_trending(cx),
                                HeaderLink::InProgress(tab) => {
                                    cx.emit(OpenInProgress(tab));
                                    cx.emit(Navigate(Route::Library));
                                }
                            })),
                        &theme,
                    )
                    .child(label),
                )
            })
            .into_any_element()
    }

    /// A slide's banner. It sits a hairline inside the Spotlight's box,
    /// rounded that much less, under [`spot_edge`], which covers its
    /// anti-aliased edge all round: a shade laid over the same edge would
    /// blend with it and let its colour show along the rounded corners.
    fn banner(&self, slide: &Slide, cx: &mut Context<Self>) -> AnyElement {
        div()
            .debug_selector(|| "spot-art".into())
            .absolute()
            .inset(art_frame::HAIRLINE)
            .child(cover::item_banner(
                &slide.item,
                &self.images,
                art_frame::inner_radius(SPOT_RADIUS, art_frame::HAIRLINE),
                cx,
            ))
            .into_any_element()
    }

    /// The bar on the current thumbnail or dot that fills as the slide's
    /// time runs.
    fn progress_fill(&self, cx: &App) -> AnyElement {
        let c = Theme::get(cx).colors;
        let start = self.carousel.elapsed.as_secs_f32() / INTERVAL.as_secs_f32();
        let left = INTERVAL.saturating_sub(self.carousel.elapsed);
        let bar = div()
            .h_full()
            .rounded(px(2.0))
            .bg(c.accent)
            .w(relative(start.min(1.0)));
        if self.carousel.since.is_some() {
            bar.with_animation(
                ("spot-progress", self.carousel.runs),
                Animation::new(left),
                move |d, t| d.w(relative(start + (1.0 - start) * t)),
            )
            .into_any_element()
        } else {
            bar.into_any_element()
        }
    }

    /// A cover thumbnail of the row at the Spotlight's bottom right: a
    /// portrait cover, faded until it is the current one, which rises
    /// with an accent ring and its progress bar.
    fn thumbnail(&self, ix: usize, slide: &Slide, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let on = ix == self.carousel.index;
        let r = px(8.0);
        let art = cover::item_cover(&slide.item, &self.images, false, r, cx);
        let ring = vec![gpui::BoxShadow {
            color: c.accent.into(),
            offset: gpui::point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(2.0),
            inset: false,
        }];
        let bar = on.then(|| self.progress_fill(cx));
        super::focusable(
            div()
                .id(("spot-thumb", ix))
                .debug_selector(move || format!("spot-thumb-{ix}"))
                .relative()
                .flex_none()
                .w(px(64.0))
                .h(px(96.0))
                // The art fills it, placeholder and all: no fill under it
                // to fringe its corners.
                .rounded(r)
                .opacity(if on { 1.0 } else { 0.55 })
                .hover(|s| s.opacity(1.0))
                .when(on, |d| d.top(px(-6.0)).shadow(ring))
                .cursor_pointer()
                .tooltip(super::activity::tooltip(slide.item.title.clone().into()))
                .on_click(cx.listener(move |this, _, _, cx| this.go(ix, cx))),
            &theme,
        )
        .child(art)
        .when_some(bar, |d, bar| {
            d.child(
                div()
                    .absolute()
                    .left(px(4.0))
                    .right(px(4.0))
                    .bottom(px(4.0))
                    .h(px(3.0))
                    .rounded(px(2.0))
                    .bg(gpui::rgba(0xffff_ff40))
                    .child(bar),
            )
        })
        .into_any_element()
    }

    /// A dot standing in for a thumbnail in a narrow Spotlight; the
    /// current one is a short pill that fills as the slide's time runs.
    fn dot(&self, ix: usize, slide: &Slide, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let on = ix == self.carousel.index;
        let bar = on.then(|| self.progress_fill(cx));
        super::focusable(
            div()
                .id(("spot-thumb", ix))
                .debug_selector(move || format!("spot-thumb-{ix}"))
                // A 24 px target around a small mark.
                .h(px(24.0))
                .px(px(3.0))
                .flex()
                .items_center()
                .rounded(theme.radii.pill)
                .cursor_pointer()
                .tooltip(super::activity::tooltip(slide.item.title.clone().into()))
                .on_click(cx.listener(move |this, _, _, cx| this.go(ix, cx)))
                .child(
                    div()
                        .h(px(6.0))
                        .w(px(if on { 24.0 } else { 6.0 }))
                        .rounded(theme.radii.pill)
                        .bg(gpui::rgba(if on { 0xffff_ff40 } else { 0xffff_ff8c }))
                        .children(bar),
                ),
            &theme,
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The carousel's layout tree, top to bottom.
    fn spotlight(
        &self,
        width: Pixels,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let slide = self.slides.get(self.carousel.index)?.clone();
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let narrow = width < SPOT_NARROW;
        let current = self.banner(&slide, cx);
        let current = match self.carousel.previous {
            Some(_) => div()
                .absolute()
                .inset_0()
                .child(current)
                .with_animation(
                    ("spot-fade", self.carousel.fades),
                    Animation::new(FADE),
                    gpui::Styled::opacity,
                )
                .into_any_element(),
            None => current,
        };
        let previous = self
            .carousel
            .previous
            .and_then(|p| self.slides.get(p).cloned())
            .map(|p| self.banner(&p, cx));
        let slides = self.slides.clone();
        let thumbs = width >= THUMBS_FROM;
        let picker: Vec<_> = slides
            .iter()
            .enumerate()
            .map(|(ix, s)| {
                if thumbs {
                    self.thumbnail(ix, s, cx)
                } else {
                    self.dot(ix, s, cx)
                }
            })
            .collect();
        // Room the picker takes at the bottom right, kept clear of the text.
        #[allow(clippy::cast_precision_loss)] // A handful of slides.
        let n = slides.len() as f32;
        let picker_w = if slides.len() < 2 {
            px(0.0)
        } else if thumbs {
            px(64.0) * n + px(10.0) * (n - 1.0) + px(24.0)
        } else {
            px(12.0) * n + px(18.0) + px(24.0)
        };
        let item = slide.item.clone();
        let details = Route::Work(item.key);
        let play = home::play_target(&item);
        let body_w = (width - picker_w - px(16.0)).min(px(560.0 + 72.0));
        let shades: Vec<AnyElement> = if narrow {
            vec![
                div()
                    .absolute()
                    .inset_0()
                    .rounded(SPOT_RADIUS)
                    .bg(linear_gradient(
                        90.0,
                        linear_color_stop(shade(0.96), 0.0),
                        linear_color_stop(shade(0.6), 1.0),
                    ))
                    .into_any_element(),
            ]
        } else {
            // The prototype's two layers, a 90° fade to clear at 75% and a
            // bottom fade, as three two-stop gradients.
            vec![
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(relative(0.4))
                    .rounded_l(SPOT_RADIUS)
                    .bg(linear_gradient(
                        90.0,
                        linear_color_stop(shade(0.96), 0.0),
                        linear_color_stop(shade(0.75), 1.0),
                    ))
                    .into_any_element(),
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(0.4))
                    .w(relative(0.35))
                    .bg(linear_gradient(
                        90.0,
                        linear_color_stop(shade(0.75), 0.0),
                        linear_color_stop(shade(0.0), 1.0),
                    ))
                    .into_any_element(),
            ]
        };
        let bottom = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(relative(0.4))
            .rounded_b(SPOT_RADIUS)
            .bg(linear_gradient(
                0.0,
                linear_color_stop(shade(0.8), 0.0),
                linear_color_stop(shade(0.0), 1.0),
            ));
        let kind = item.tab;
        let primary = play.map(|route| {
            action_button(
                "spot-play",
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(icon(Icon::Play, 16.0, c.on_accent))
                    .child(cx.t(if kind == MediaKind::Manga {
                        "spotlight-continue-reading"
                    } else {
                        "spotlight-play"
                    })),
                ButtonKind::Primary,
                cx,
            )
            .debug_selector(|| "spot-play".into())
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
        });
        // On art, a button needs its own ground: the prototype's dark
        // glass under the outline, so it reads on any banner.
        let details = action_button(
            "spot-details",
            cx.t("spotlight-details"),
            ButtonKind::Secondary,
            cx,
        )
        .debug_selector(|| "spot-details".into())
        .bg(gpui::rgba(0x0d0e_1080))
        .border_color(gpui::rgba(0xffff_ff24))
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(details))));
        Some(
            div()
                .id("spotlight")
                .debug_selector(|| "spotlight".into())
                .relative()
                .w_full()
                .h(height)
                .flex_none()
                // The banner fills it, its placeholder too, so nothing is
                // drawn under its rounded corners to fringe them.
                .rounded(SPOT_RADIUS)
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.set_hovered(*hovered, cx);
                }))
                .children(previous)
                .child(current)
                .children(shades)
                .child(bottom)
                .child(spot_edge(cx))
                .child(
                    div()
                        .debug_selector(|| "spot-body".into())
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .w(body_w.max(px(0.0)))
                        .p(if narrow { px(24.0) } else { px(36.0) })
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.md)
                        .child(div().flex().child(kind_badge(item.tab, cx)))
                        .child(
                            div()
                                .debug_selector({
                                    let title = item.title.clone();
                                    move || format!("spot-title:{title}")
                                })
                                .font_family(theme.display_family.clone())
                                .text_size(if narrow { px(34.0) } else { theme.text.hero })
                                .font_weight(theme.weights.heavy)
                                .line_height(relative(theme.line.hero))
                                .line_clamp(2)
                                .text_ellipsis()
                                .child(item.title.clone()),
                        )
                        .child(
                            div()
                                .id("spot-chip")
                                .debug_selector(|| "spot-chip".into())
                                .text_size(theme.text.base)
                                .line_height(relative(theme.line.base))
                                .text_color(if slide.chip.is_news() {
                                    c.accent_hover
                                } else {
                                    gpui::rgb(0x00d8_dadc)
                                })
                                .truncate()
                                .child(chip_text(slide.chip, item.tab, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(theme.spacing.sm)
                                .children(primary)
                                .child(details),
                        ),
                )
                .when(slides.len() > 1, |d| {
                    d.child(
                        div()
                            .debug_selector(|| "spot-picker".into())
                            .absolute()
                            .right(px(24.0))
                            .bottom(px(24.0))
                            .flex()
                            .items_end()
                            .gap(if thumbs { px(10.0) } else { px(0.0) })
                            .children(picker),
                    )
                })
                .into_any_element(),
        )
    }

    /// A placeholder row of a day while the airing times load.
    fn week_skeleton(d: usize, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let bar = |w: f32| {
            div()
                .h(px(10.0))
                .w(relative(w))
                .rounded(px(3.0))
                .bg(c.border_strong)
        };
        div()
            .debug_selector(move || format!("week-skeleton-{d}"))
            .flex()
            .gap(px(8.0))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .w(px(30.0))
                    .h(px(45.0))
                    .rounded(px(4.0))
                    .bg(c.border_strong),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(bar(0.9))
                    .child(bar(0.55)),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The section's layout tree, top to bottom.
    fn this_week(&self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (day_w, scrolls) = week_columns(width);
        let loading = self.week_status == AiringStatus::Loading;
        let days = self.days.clone();
        let cards: Vec<_> = days
            .iter()
            .enumerate()
            .map(|(d, day)| {
                let today = d == 0;
                let label: SharedString = if today {
                    cx.t("home-today")
                } else {
                    weekday(day.date.weekday(), cx)
                };
                let rows: Vec<_> = day
                    .episodes
                    .iter()
                    .enumerate()
                    .map(|(n, ep)| {
                        let route = Route::Work(ep.item.key);
                        let mut args = FluentArgs::new();
                        args.set("episode", ep.episode);
                        args.set("time", clock(ep.at));
                        let art = cover::item_cover(&ep.item, &self.images, false, px(4.0), cx);
                        let hover = if today {
                            c.border_strong
                        } else {
                            c.surface_raised
                        };
                        super::focusable(
                            div()
                                .id(("week-episode", d * 100 + n))
                                .debug_selector(move || format!("week-episode-{d}-{n}"))
                                .flex()
                                .gap(px(8.0))
                                .items_center()
                                .p(px(4.0))
                                .mx(px(-4.0))
                                .rounded(px(6.0))
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(Navigate(route));
                                })),
                            &theme,
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(30.0))
                                .h(px(45.0))
                                .rounded(px(4.0))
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
                                        .font_weight(theme.weights.bold)
                                        .line_height(relative(1.25))
                                        .line_clamp(2)
                                        .text_ellipsis()
                                        .child(ep.item.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text.micro)
                                        .line_height(relative(theme.line.control))
                                        .text_color(c.text_muted)
                                        .truncate()
                                        .child(cx.t_args("home-week-episode", &args)),
                                ),
                        )
                        .into_any_element()
                    })
                    .collect();
                let empty = rows.is_empty();
                let head = if today { c.accent } else { c.text_muted };
                div()
                    .debug_selector(move || format!("week-day-{d}"))
                    .w(day_w)
                    .flex_none()
                    .min_h(px(150.0))
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .rounded(theme.radii.card)
                    .bg(if today { c.surface_raised } else { c.surface })
                    .when(today, |d| d.border_1().border_color(c.accent))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(theme.text.small)
                            .font_weight(theme.weights.bold)
                            .line_height(relative(theme.line.control))
                            .text_color(head)
                            .child(label)
                            .child(day.date.day().to_string()),
                    )
                    .children(rows)
                    .when(empty && loading, |el| el.child(Self::week_skeleton(d, cx)))
                    .when(empty && !loading, |el| {
                        el.child(
                            div()
                                .text_size(theme.text.small)
                                .text_color(c.text_muted)
                                .child(cx.t("home-week-nothing")),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let body = if self.week_status == AiringStatus::Failed {
            div()
                .debug_selector(|| "home-week-failed".into())
                .child(muted(cx.t("home-week-failed"), cx))
                .into_any_element()
        } else if scrolls {
            smooth_scroll(
                &self.week_scroll,
                side_row("home-week-row", &self.week_scroll, px(0.0), DAY_GAP).children(cards),
            )
            .into_any_element()
        } else {
            div()
                .debug_selector(|| "home-week-row".into())
                .flex()
                .gap(DAY_GAP)
                .children(cards)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(Self::section_header(
                cx.t("home-week"),
                Some((
                    "home-week-open",
                    cx.t("home-week-open"),
                    HeaderLink::Page(Route::Schedule),
                )),
                cx,
            ))
            .child(body)
            .into_any_element()
    }

    fn recently_added(
        &mut self,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.recent.is_empty() {
            return None;
        }
        let theme = Theme::get(cx).clone();
        // As many whole cards as fit; the rest are a scroll away.
        let card_w = Grid::fit(width, theme.layout.card_min, SHELF_GAP).card;
        // Focus that came to a card out of view (by Tab) brings it in.
        let focused = self.recent_focus.focused(window);
        if let Some(ix) = focused
            && focused != self.recent_shown
        {
            self.recent_scroll.handle().scroll_to_item(ix);
        }
        self.recent_shown = focused;
        let recent = self.recent.clone();
        let cards: Vec<_> = recent
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let route = home::open_target(item);
                let art = cover::item_cover(item, &self.images, true, theme.radii.md, cx);
                let focus = self.recent_focus.handle(ix, cx);
                cover::CoverCard::new(
                    ("recent", ix),
                    format!("recent-{ix}"),
                    card_w,
                    art,
                    item.title.clone().into(),
                )
                .focus(focus)
                .render(cx)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
                .into_any_element()
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(Self::section_header(
                    cx.t("home-recent"),
                    Some((
                        "home-recent-open",
                        cx.t("home-recent-open"),
                        HeaderLink::Page(Route::Library),
                    )),
                    cx,
                ))
                .child(smooth_scroll(
                    &self.recent_scroll,
                    side_row("home-recent-row", &self.recent_scroll, LIFT_ROOM, SHELF_GAP)
                        .children(cards),
                ))
                .into_any_element(),
        )
    }

    /// "Trending now": one row of the tracker's trending works, as many
    /// whole cards as fit. Hidden when there is no tracker, or the read
    /// failed or found nothing: Home says nothing about a list it cannot
    /// show.
    fn trending(&self, width: Pixels, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::get(cx).clone();
        let grid = Grid::covers(width, theme.layout.card_min, &theme);
        let cards: Vec<AnyElement> = match self.trending.read(cx).state(cx) {
            TrendingState::Loading => (0..grid.cols)
                .map(|ix| Self::trending_skeleton(ix, grid.card, cx))
                .collect(),
            TrendingState::Ready => {
                // Works already in the user's lists are left out; lists
                // kept from another account hide nothing.
                let services = self.services.read(cx);
                let mut shown: Vec<MediaCard> = self
                    .trending_cards(cx)
                    .into_iter()
                    .filter(|card| services.listed(discover::key_of(card)).is_none())
                    .collect();
                shown.truncate(grid.cols);
                shown
                    .iter()
                    .enumerate()
                    .map(|(ix, card)| self.trending_card(ix, card, grid.card, cx))
                    .collect()
            }
            TrendingState::Unavailable | TrendingState::Empty | TrendingState::Failed => {
                return None;
            }
        };
        if cards.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(Self::section_header(
                    cx.t("home-trending"),
                    Some((
                        "home-trending-open",
                        cx.t("home-trending-open"),
                        HeaderLink::Trending,
                    )),
                    cx,
                ))
                .child(
                    div()
                        .debug_selector(|| "home-trending-row".into())
                        .flex()
                        .gap(grid.gap)
                        .pt(LIFT_ROOM)
                        .mt(-LIFT_ROOM)
                        .children(cards),
                )
                .into_any_element(),
        )
    }

    fn trending_card(
        &self,
        ix: usize,
        card: &MediaCard,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = Theme::get(cx).radii.md;
        let (route, status) = discover::target(&self.index, card);
        let language = self.services.read(cx).title_language();
        let title = card
            .media
            .title
            .preferred_in(language)
            .unwrap_or("?")
            .to_owned();
        let url = discover::cover_of(&self.index, card);
        let source = url
            .as_ref()
            .map_or(cover::Art::Generated, cover::Art::Remote);
        let art = cover::art(&title, source, &self.images, true, radius, cx);
        let tab = match card.media.kind {
            tracker::MediaKind::Anime => MediaKind::Anime,
            tracker::MediaKind::Manga => MediaKind::Manga,
        };
        cover::CoverCard::new(
            ("trending", ix),
            format!("trending-{ix}"),
            width,
            art,
            title.into(),
        )
        .meta(trending_meta(card, cx))
        .status(status, tab)
        .render(cx)
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
        .into_any_element()
    }

    fn trending_skeleton(ix: usize, width: Pixels, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let bar = |w: f32| {
            div()
                .h(px(12.0))
                .w(relative(w))
                .rounded(theme.radii.sm)
                .bg(c.surface)
        };
        div()
            .debug_selector(move || format!("trending-skeleton-{ix}"))
            .w(width)
            .flex_none()
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .w(width)
                    .h(width * 1.5)
                    .rounded(theme.radii.md)
                    .bg(c.surface),
            )
            .child(bar(0.8))
            .child(bar(0.5))
            .into_any_element()
    }

    /// What Home shows with nothing in the folders or the lists.
    fn empty_state(cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        div()
            .debug_selector(|| "home-empty".into())
            .min_h(px(220.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme.spacing.sm)
            .rounded(SPOT_RADIUS)
            .bg(theme.colors.surface_low)
            .p(theme.spacing.xl)
            .child(super::section_title(cx.t("home-empty-title"), cx))
            .child(muted(cx.t("home-empty"), cx))
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The dialog's layout tree, top to bottom.
    fn customize_dialog(cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let layout = Prefs::settings(cx).home.layout();
        let last = layout.len().saturating_sub(1);
        let small = |id: &'static str,
                     label: SharedString,
                     enabled: bool,
                     by: isize,
                     s: HomeSection,
                     cx: &mut Context<Self>| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .px(theme.spacing.sm)
                .py(theme.spacing.xs)
                .rounded(theme.radii.sm)
                .text_size(theme.text.small)
                .when(enabled, |d| {
                    d.text_color(c.text_sub)
                        .hover(move |st| st.bg(c.surface_raised))
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            Prefs::update(cx, |st| st.home.shift(s, by));
                        }))
                })
                .when(!enabled, |d| d.text_color(c.border_strong))
                .child(label)
        };
        let rows: Vec<_> = layout
            .iter()
            .enumerate()
            .map(|(at, (section, shown))| {
                let (label, toggle, up, down) = section_ids(*section);
                let s = *section;
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .min_h(px(44.0))
                    .px(theme.spacing.md)
                    .rounded(theme.radii.md)
                    .bg(c.surface_raised)
                    .child(
                        div()
                            .flex_1()
                            .text_color(if *shown { c.text } else { c.text_muted })
                            .child(cx.t(label)),
                    )
                    .child(small(up, cx.t("home-move-up"), at > 0, -1, s, cx))
                    .child(small(down, cx.t("home-move-down"), at < last, 1, s, cx))
                    .child(super::chip(
                        toggle,
                        cx.t(if *shown {
                            "home-section-shown"
                        } else {
                            "home-section-hidden"
                        }),
                        *shown,
                        cx,
                        move |_, _, cx| Prefs::update(cx, |st| st.home.toggle(s)),
                    ))
                    .into_any_element()
            })
            .collect();
        div()
            .id("home-customize-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(c.backdrop)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.set_customizing(false, cx)),
            )
            .child(
                div()
                    .id("home-customize-dialog")
                    .w(px(420.0))
                    .max_w(relative(0.92))
                    .p(theme.spacing.xl)
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.md)
                    .rounded(theme.radii.xl)
                    .border_1()
                    .border_color(c.border_strong)
                    .bg(c.surface)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(theme.text.title)
                            .font_weight(FontWeight::BOLD)
                            .child(cx.t("home-customize")),
                    )
                    .children(rows)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .pt(theme.spacing.sm)
                            .child(primary_button(
                                "home-customize-done",
                                cx.t("home-customize-done"),
                                cx,
                                cx.listener(|this, _, _, cx| this.set_customizing(false, cx)),
                            )),
                    ),
            )
            .into_any_element()
    }
}

impl Render for HomeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        // Laid out in the width the screen really has: the window less the
        // sidebar and any docked reader.
        let view = cx.entity();
        div()
            .relative()
            .size_full()
            .child(
                layout::measured(move |size, window, cx| {
                    view.update(cx, |this, cx| this.page(size.width, window, cx))
                })
                .size_full(),
            )
            .when(self.customizing, |d| d.child(Self::customize_dialog(cx)))
    }
}

impl HomeView {
    fn page(&mut self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let cb = ContentBox::in_window(area, window, &theme);
        let width = cb.width;
        let spot_h = spotlight_height(window.viewport_size().height);
        let layout = Prefs::settings(cx).home.layout();
        let mut sections: Vec<AnyElement> = Vec::new();
        let empty = self.slides.is_empty()
            && self.recent.is_empty()
            && self.airing.is_empty()
            && self.anime.is_empty()
            && self.manga.is_empty();
        if empty {
            sections.push(Self::empty_state(cx));
        }
        let shown: Vec<HomeSection> = layout
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(s, _)| s)
            .collect();
        let mut at = 0;
        while let Some(&section) = shown.get(at) {
            at += 1;
            let element = match section {
                HomeSection::Spotlight => self.spotlight(width, spot_h, cx),
                HomeSection::Airing => self.airing(width, cx),
                HomeSection::AnimeInProgress | HomeSection::MangaInProgress => {
                    // The two side by side when they follow each other.
                    let other = if section == HomeSection::AnimeInProgress {
                        HomeSection::MangaInProgress
                    } else {
                        HomeSection::AnimeInProgress
                    };
                    if shown.get(at) == Some(&other) {
                        at += 1;
                        sections.extend(self.progress_pair(width, cx));
                        None
                    } else {
                        let tab = if section == HomeSection::AnimeInProgress {
                            MediaKind::Anime
                        } else {
                            MediaKind::Manga
                        };
                        self.progress_grid(tab, width, cx)
                    }
                }
                HomeSection::ThisWeek => Some(self.this_week(width, cx)),
                HomeSection::RecentlyAdded => self.recently_added(width, window, cx),
                HomeSection::Trending => self.trending(width, cx),
            };
            sections.extend(element);
        }
        let customize = super::focusable(
            div()
                .id("home-customize")
                .debug_selector(|| "home-customize".into())
                .h(px(40.0))
                .px(theme.spacing.md)
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .rounded(theme.radii.chip)
                .text_size(theme.text.caption)
                .text_color(c.text_muted)
                .hover(move |s| s.text_color(c.text).bg(c.surface))
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.set_customizing(true, cx))),
            &theme,
        )
        .child(icon(Icon::Settings, 16.0, c.text_muted))
        .child(cx.t("home-customize"));
        let column = div()
            .debug_selector(|| "home-column".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(theme.layout.section_gap)
            .children(sections)
            .child(div().pt(px(6.0)).flex().justify_center().child(customize));
        let content = div()
            .id("home")
            .size_full()
            .overflow_y_scroll()
            // Only up and down: a sideways swipe over a row of cards
            // scrolls the row, never the page.
            .restrict_scroll_to_axis()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            .pt(theme.layout.page_top)
            .pb(theme.layout.page_bottom)
            .child(page_row(cb, column));
        super::scrollbar::scrollbar(
            "home",
            self.scroll.handle(),
            smooth_scroll(&self.scroll, content),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};
    use tracker::{ListStatus, MediaKind as RKind, fake};

    use super::*;
    use crate::{
        desktop::portal::MotionPreference,
        services::{model::RemoteSnapshot, worker::Event},
        ui::library::tests::init,
    };

    fn remote(n: u64) -> RemoteSnapshot {
        RemoteSnapshot {
            entries: (1..=n)
                .map(|id| {
                    fake::entry(
                        RKind::Anime,
                        id,
                        &format!("Show {id}"),
                        ListStatus::Current,
                        1,
                    )
                })
                .collect(),
            ..RemoteSnapshot::default()
        }
    }

    fn home(cx: &mut TestAppContext, n: u64) -> (Entity<HomeView>, &mut VisualTestContext) {
        init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(n))), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services, images, window, cx));
        // The Spotlight plays only in a focused window.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (view, cx)
    }

    fn wait(cx: &mut VisualTestContext, d: Duration) {
        cx.executor().advance_clock(d);
        cx.run_until_parked();
    }

    fn index(view: &Entity<HomeView>, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |v, _| v.index())
    }

    #[gpui::test]
    fn the_spotlight_moves_on_every_seven_seconds_and_wraps(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 8);
        assert_eq!(view.read_with(cx, |v, _| v.slides().len()), 6);
        assert_eq!(index(&view, cx), 0);
        wait(cx, INTERVAL.saturating_sub(Duration::from_millis(10)));
        assert_eq!(index(&view, cx), 0, "not before its time");
        wait(cx, Duration::from_millis(10));
        assert_eq!(index(&view, cx), 1);
        assert!(
            view.read_with(cx, |v, _| v.fading()),
            "the slides cross-fade"
        );
        wait(cx, FADE);
        assert!(!view.read_with(cx, |v, _| v.fading()));
        for _ in 0..5 {
            wait(cx, INTERVAL);
        }
        assert_eq!(index(&view, cx), 0, "after the sixth it starts again");
    }

    #[gpui::test]
    fn the_spotlight_holds_still_under_the_pointer(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 6);
        wait(cx, Duration::from_secs(3));
        let spot = cx
            .debug_bounds("spotlight")
            .expect("the spotlight is drawn");
        cx.simulate_mouse_move(spot.center(), None, Modifiers::none());
        wait(cx, INTERVAL * 3);
        assert_eq!(index(&view, cx), 0, "paused while hovered");

        // Away again: the slide gets the rest of its time, not a new seven.
        let outside = spot.bottom_left() + gpui::point(px(5.0), px(40.0));
        cx.simulate_mouse_move(outside, None, Modifiers::none());
        wait(cx, Duration::from_secs(3));
        assert_eq!(index(&view, cx), 0);
        wait(cx, Duration::from_secs(1));
        assert_eq!(index(&view, cx), 1);
    }

    #[gpui::test]
    fn the_spotlights_edge_covers_its_banners_edge_all_round(cx: &mut TestAppContext) {
        let (_, cx) = home(cx, 2);
        let spot = cx.debug_bounds("spotlight").expect("the spotlight");
        let edge = cx.debug_bounds("spot-edge").expect("its edge");
        let art = cx.debug_bounds("spot-art").expect("its banner");
        assert_eq!(edge, spot, "the ring runs round the whole box");
        // The banner a hairline in on every side: its edge lies under the
        // ring's solid part, not under the ring's own edge.
        let h = art_frame::HAIRLINE;
        assert_eq!(art.origin, spot.origin + gpui::point(h, h));
        assert_eq!(art.size, spot.size - gpui::size(h * 2.0, h * 2.0));
        assert!(SPOT_EDGE > h, "the ring reaches past the banner's edge");
    }

    #[gpui::test]
    fn reduced_motion_stops_the_autoplay_and_the_fade(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 6);
        cx.update(|_, cx| Prefs::set_system_motion(MotionPreference::Reduced, cx));
        cx.run_until_parked();
        wait(cx, INTERVAL * 4);
        assert_eq!(index(&view, cx), 0, "no autoplay");

        let thumb = cx
            .debug_bounds("spot-thumb-3")
            .expect("thumbnails are drawn");
        cx.simulate_click(thumb.center(), Modifiers::none());
        assert_eq!(index(&view, cx), 3, "a thumbnail still picks its slide");
        assert!(!view.read_with(cx, |v, _| v.fading()), "with no fade");
        let away =
            cx.debug_bounds("spotlight").unwrap().bottom_left() + gpui::point(px(5.0), px(40.0));
        cx.simulate_mouse_move(away, None, Modifiers::none());

        cx.update(|_, cx| Prefs::set_system_motion(MotionPreference::NoPreference, cx));
        cx.run_until_parked();
        wait(cx, INTERVAL);
        assert_eq!(index(&view, cx), 4, "the autoplay comes back with motion");
    }

    #[gpui::test]
    fn spotlight_buttons_open_the_work(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 2);
        let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route), _| {
                seen.lock().unwrap().push(*route);
            })
            .detach();
        });
        assert!(
            cx.debug_bounds("spot-play").is_none(),
            "no player for anime yet"
        );
        let details = cx.debug_bounds("spot-details").expect("details is drawn");
        cx.simulate_click(details.center(), Modifiers::none());
        let key = view.read_with(cx, |v, _| v.slides()[0].item.key);
        assert_eq!(opened.lock().unwrap().as_slice(), [Route::Work(key)]);
    }

    #[gpui::test]
    fn customize_hides_and_reorders_sections_and_saves_them(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 2);
        assert!(cx.debug_bounds("spotlight").is_some());
        // Tall enough for the link at the bottom of the page.
        cx.simulate_resize(gpui::size(px(1600.0), px(2400.0)));
        cx.run_until_parked();
        let link = cx
            .debug_bounds("home-customize")
            .expect("the link is drawn");
        cx.simulate_click(link.center(), Modifiers::none());
        assert!(view.read_with(cx, |v, _| v.customizing()));

        let hide = cx.debug_bounds("home-toggle-spotlight").unwrap();
        cx.simulate_click(hide.center(), Modifiers::none());
        let down = cx.debug_bounds("home-down-spotlight").unwrap();
        cx.simulate_click(down.center(), Modifiers::none());
        let layout = cx.update(|_, cx| Prefs::settings(cx).home.layout());
        assert_eq!(
            layout,
            [
                (HomeSection::Airing, true),
                (HomeSection::Spotlight, false),
                (HomeSection::AnimeInProgress, true),
                (HomeSection::MangaInProgress, true),
                (HomeSection::ThisWeek, false),
                (HomeSection::RecentlyAdded, true),
                (HomeSection::Trending, true)
            ]
        );
        // This week, hidden at first, comes back; Anime in progress goes.
        for id in ["home-toggle-this-week", "home-toggle-anime-progress"] {
            let b = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
            cx.simulate_click(b.center(), Modifiers::none());
        }
        assert!(
            cx.debug_bounds("home-toggle-airing").is_some()
                && cx.debug_bounds("home-up-manga-progress").is_some(),
            "a row for each new section"
        );
        let done = cx.debug_bounds("home-customize-done").unwrap();
        cx.simulate_click(done.center(), Modifiers::none());
        assert!(!view.read_with(cx, |v, _| v.customizing()));
        assert!(cx.debug_bounds("spotlight").is_none(), "hidden");
        assert!(cx.debug_bounds("home-week-open").is_some());
        assert!(cx.debug_bounds("home-anime-ip").is_none());
        let saved = cx.update(|_, cx| Prefs::settings(cx).home.clone());
        assert_eq!(saved.shown, ["this_week"]);
        assert!(saved.hidden.contains(&"anime_in_progress".to_owned()));
    }

    #[gpui::test]
    fn an_unfocused_window_holds_the_spotlight(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 6);
        wait(cx, Duration::from_secs(2));
        cx.deactivate_window();
        wait(cx, INTERVAL * 3);
        assert_eq!(index(&view, cx), 0, "no autoplay while unfocused");
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        wait(cx, Duration::from_secs(5));
        assert_eq!(index(&view, cx), 1, "it resumes with the time it had left");
    }

    #[gpui::test]
    fn a_hidden_spotlight_does_not_play(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 6);
        cx.update(|_, cx| Prefs::update(cx, |s| s.home.toggle(HomeSection::Spotlight)));
        cx.run_until_parked();
        wait(cx, INTERVAL * 3);
        assert_eq!(index(&view, cx), 0);
    }

    #[gpui::test]
    fn leaving_home_banks_the_slide_time_and_forgets_the_pointer(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 6);
        wait(cx, Duration::from_secs(3));
        let spot = cx.debug_bounds("spotlight").unwrap();
        cx.simulate_mouse_move(spot.center(), None, Modifiers::none());
        view.update(cx, |v, cx| v.set_visible(false, cx));
        wait(cx, INTERVAL * 2);
        assert_eq!(index(&view, cx), 0, "hidden: still");
        view.update(cx, |v, cx| v.set_visible(true, cx));
        wait(cx, Duration::from_secs(4));
        assert_eq!(index(&view, cx), 1, "shown again: the rest of its time");
    }

    #[gpui::test]
    fn home_picks_its_works_again_when_an_episode_airs(cx: &mut TestAppContext) {
        use crate::services::{
            home::{Airing, FixedAiring},
            search::NoSearch,
        };
        init(cx);
        let soon = SystemTime::now() + Duration::from_secs(60);
        let airing = FixedAiring(vec![Airing {
            work: tracker::sync::WorkKey {
                kind: RKind::Anime,
                id: tracker::RemoteId(1),
            },
            episode: 2,
            at: soon,
        }]);
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(airing),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(2))), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services, images, window, cx));
        cx.run_until_parked();
        let before = view.read_with(cx, |v, _| v.rebuilds());
        wait(cx, Duration::from_secs(59));
        assert_eq!(
            view.read_with(cx, |v, _| v.rebuilds()),
            before,
            "not before"
        );
        wait(cx, Duration::from_secs(2));
        assert!(
            view.read_with(cx, |v, _| v.rebuilds()) > before,
            "a rebuild was due when the episode aired"
        );
    }

    #[gpui::test]
    fn a_day_change_while_asleep_is_caught_on_activation(cx: &mut TestAppContext) {
        let (view, cx) = home(cx, 2);
        cx.deactivate_window();
        view.update(cx, |v, _| v.set_built_on(jiff::civil::date(2000, 1, 1)));
        let before = view.read_with(cx, |v, _| v.rebuilds());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.rebuilds()), before + 1);
        // Same day: activation alone does not rebuild.
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.rebuilds()), before + 1);
    }

    #[gpui::test]
    fn tracker_airing_times_rebuild_home_once_and_come_from_the_cache(cx: &mut TestAppContext) {
        use crate::services::{
            airing::CatalogAiring, catalog::tests::catalog, fake_catalog, search::NoSearch,
        };
        init(cx);
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "Title 1", false);
        let soon = SystemTime::now() + Duration::from_secs(60);
        let at = soon
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        fake.put_airing(1, 2, at);
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(CatalogAiring(catalog(&fake, None))),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(2))), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services.clone(), images, window, cx));
        cx.run_until_parked();
        assert_eq!(fake.count("airing"), 1);
        let before = view.read_with(cx, |v, _| v.rebuilds());
        // The fetch ended: the services say so, and Home builds again.
        services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.rebuilds()), before + 1);
        services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        cx.run_until_parked();
        assert_eq!(
            fake.count("airing"),
            1,
            "rebuilds read the cache, not the network"
        );
    }

    #[gpui::test]
    fn the_spotlight_and_cards_show_the_list_art(cx: &mut TestAppContext) {
        use crate::ui::cover::testing::{Recorder, url, with_art};
        let recorder = Recorder::install(cx);
        init(cx);
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![with_art(fake::entry(
                RKind::Anime,
                1,
                "Show 1",
                ListStatus::Current,
                1,
            ))],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (_view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services, images, window, cx));
        cx.run_until_parked();
        assert!(
            recorder.asked(&url("list-banner/1.png")),
            "the spotlight's banner"
        );
        assert!(recorder.asked(&url("list-cover/1.png")), "the cards' cover");
    }

    #[gpui::test]
    fn the_recent_row_leaves_room_for_the_focus_ring(cx: &mut TestAppContext) {
        init(cx);
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                1,
                "Show 1",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services, images, window, cx));
        cx.run_until_parked();
        // Recently added needs files on disk; the spotlight's work stands in.
        view.update(cx, |v, cx| {
            v.recent = v.slides.iter().map(|s| s.item.clone()).collect();
            cx.notify();
        });
        cx.run_until_parked();
        let row = cx
            .debug_bounds("home-recent-row")
            .expect("the row is drawn");
        let card = cx.debug_bounds("recent-0").expect("a card is drawn");
        let ring = crate::ui::FOCUS_RING;
        assert!(row.left() <= card.left() - ring, "{row:?} {card:?}");
        assert!(row.bottom() >= card.bottom() + ring, "{row:?} {card:?}");
        assert!(row.top() <= card.top() - ring, "{row:?} {card:?}");
    }

    #[gpui::test]
    fn a_hidden_home_builds_again_only_when_shown(cx: &mut TestAppContext) {
        use crate::services::{
            airing::CatalogAiring, catalog::tests::catalog, fake_catalog, search::NoSearch,
        };
        init(cx);
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "Title 1", false);
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(CatalogAiring(catalog(&fake, None))),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(2))), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services.clone(), images, window, cx));
        cx.run_until_parked();
        let rebuilds = |cx: &mut gpui::VisualTestContext| view.read_with(cx, |v, _| v.rebuilds());
        view.update(cx, |v, cx| v.set_visible(false, cx));
        let before = rebuilds(cx);
        services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(3))), cx));
        cx.run_until_parked();
        assert_eq!(rebuilds(cx), before, "hidden: nothing built or read");
        view.update(cx, |v, cx| v.set_visible(true, cx));
        assert_eq!(rebuilds(cx), before + 1, "shown: built once");
        view.update(cx, |v, cx| v.set_visible(false, cx));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        assert_eq!(rebuilds(cx), before + 1, "nothing changed: not built");
    }

    /// Turns "This week" on: it starts hidden.
    fn show_week(cx: &mut VisualTestContext) {
        cx.update(|_, cx| Prefs::update(cx, |s| s.home.toggle(HomeSection::ThisWeek)));
        cx.run_until_parked();
    }

    fn sel(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    /// Home over `services` in a window `w` x `h`, drawn.
    fn sized(
        services: Entity<Services>,
        w: f32,
        h: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<HomeView>, &mut VisualTestContext) {
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services, images, window, cx));
        cx.simulate_resize(gpui::size(px(w), px(h)));
        // Seen, as the app says once nothing covers Home.
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        (view, cx)
    }

    fn with_remote(n: u64, cx: &mut TestAppContext) -> Entity<Services> {
        init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(n))), cx));
        services
    }

    #[test]
    fn home_asks_again_when_the_airing_cache_does() {
        assert_eq!(
            AIRING_RETRY,
            crate::services::airing::CacheTimes::default().retry_after
        );
    }

    #[gpui::test]
    fn a_failed_trending_read_is_tried_again_after_the_back_off(cx: &mut TestAppContext) {
        let (services, fake) = trending_fixture(&[(1, false)], false, cx);
        // The one read, anime and manga together, fails.
        fake.fail_next(tracker::Error::Transport("offline".into()));
        let (view, cx) = sized(services, 1600.0, 900.0, cx);
        assert_eq!(fake.count("browse"), 1);
        assert!(cx.debug_bounds("home-trending-open").is_none(), "hidden");
        let show_again = |cx: &mut VisualTestContext| {
            view.update(cx, |v, cx| v.set_visible(false, cx));
            view.update(cx, |v, cx| v.set_visible(true, cx));
            cx.run_until_parked();
        };
        show_again(cx);
        assert_eq!(fake.count("browse"), 1, "too soon");
        wait(cx, crate::services::trending::RETRY);
        show_again(cx);
        assert_eq!(fake.count("browse"), 2, "read again");
        assert!(cx.debug_bounds("trending-0").is_some());
    }

    #[test]
    fn the_spotlight_grows_with_the_window_within_its_bounds() {
        assert_eq!(spotlight_height(px(600.0)), px(380.0));
        assert!((spotlight_height(px(800.0)) - px(464.0)).abs() < px(0.01));
        assert_eq!(spotlight_height(px(1440.0)), px(580.0));
    }

    #[test]
    fn the_week_has_seven_columns_only_when_they_fit() {
        let (day, scrolls) = week_columns(px(1500.0));
        assert!(!scrolls);
        assert!((day * 7.0 + DAY_GAP * 6.0 - px(1500.0)).abs() < px(0.01));
        for w in [400.0, 595.0, 971.0, 1100.0] {
            let (day, scrolls) = week_columns(px(w));
            assert!(scrolls, "{w}");
            assert!(day >= DAY_MIN, "{w}: {day:?}");
            // Whole days only: n of them fill the width exactly.
            let n = ((px(w) + DAY_GAP) / (day + DAY_GAP)).round();
            assert!(
                (day * n + DAY_GAP * (n - 1.0) - px(w)).abs() < px(0.01),
                "{w}"
            );
        }
    }

    /// The page at 2560 x 1440: every section in the centred 1500 px box.
    #[gpui::test]
    fn on_a_wide_window_everything_sits_in_the_centred_box(cx: &mut TestAppContext) {
        let works: Vec<(u64, bool)> = (100..130).map(|id| (id, false)).collect();
        let (services, _) = trending_fixture(&works, false, cx);
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(6))), cx));
        let (view, cx) = sized(services, 2560.0, 1440.0, cx);
        show_week(cx);
        view.update(cx, |v, cx| {
            v.recent = v.slides.iter().map(|s| s.item.clone()).collect();
            cx.notify();
        });
        cx.run_until_parked();
        let column = cx.debug_bounds("home-column").expect("the column is drawn");
        assert!(
            (column.size.width - px(1500.0)).abs() < px(0.5),
            "{column:?}"
        );
        let (l, r) = (column.left(), px(2560.0) - column.right());
        assert!((l - r).abs() <= px(1.0), "symmetric margins: {l:?} {r:?}");
        for part in [
            "spotlight",
            "home-week-row",
            "home-recent-row",
            "home-trending-row",
            "home-customize",
        ] {
            let b = cx
                .debug_bounds(part)
                .unwrap_or_else(|| panic!("{part} is drawn"));
            assert!(
                b.left() >= column.left() - crate::ui::FOCUS_RING
                    && b.right() <= column.right() + crate::ui::FOCUS_RING,
                "{part}: {b:?} {column:?}"
            );
        }
        // The trending row fills the box from edge to edge, no further.
        let row = cx.debug_bounds("home-trending-row").unwrap();
        assert!((row.left() - column.left()).abs() < px(1.0), "{row:?}");
        assert!((row.right() - column.right()).abs() < px(1.0), "{row:?}");
        let spot = cx.debug_bounds("spotlight").unwrap();
        assert!((spot.size.height - px(580.0)).abs() < px(0.5), "{spot:?}");
        assert!((spot.size.width - px(1500.0)).abs() < px(0.5), "{spot:?}");
        // Seven days across, none scrolled away.
        let last = cx.debug_bounds("week-day-6").expect("seven days");
        assert!(last.right() <= column.right() + px(0.5), "{last:?}");
        // Covers in a row at the bottom right, clear of the text.
        let picker = cx.debug_bounds("spot-picker").expect("the thumbnails");
        let thumb = cx.debug_bounds("spot-thumb-1").unwrap();
        assert_eq!(thumb.size.width, px(64.0));
        assert_eq!(thumb.size.height, px(96.0));
        assert!((spot.right() - picker.right() - px(24.0)).abs() < px(0.5));
        let body = cx.debug_bounds("spot-body").unwrap();
        assert!(body.right() <= picker.left(), "{body:?} {picker:?}");
        // The customize link is centred under the sections.
        let link = cx.debug_bounds("home-customize").unwrap();
        assert!((link.center().x - column.center().x).abs() <= px(1.0));
    }

    /// The page at the minimum window: nothing runs past the right edge.
    #[gpui::test]
    fn at_the_minimum_window_nothing_overflows(cx: &mut TestAppContext) {
        let services = with_remote(6, cx);
        let (view, cx) = sized(services, 880.0, 600.0, cx);
        show_week(cx);
        view.update(cx, |v, cx| {
            v.recent = v.slides.iter().map(|s| s.item.clone()).collect();
            cx.notify();
        });
        cx.run_until_parked();
        let column = cx.debug_bounds("home-column").unwrap();
        assert!(column.right() <= px(880.0), "{column:?}");
        let (l, r) = (column.left(), px(880.0) - column.right());
        assert!((l - r).abs() <= px(1.0), "{l:?} {r:?}");
        for part in [
            "spotlight",
            "spot-body",
            "spot-picker",
            "home-week-row",
            "home-recent-row",
            "home-week-open",
        ] {
            let b = cx
                .debug_bounds(part)
                .unwrap_or_else(|| panic!("{part} is drawn"));
            assert!(
                b.right() <= column.right() + crate::ui::FOCUS_RING,
                "{part}: {b:?} {column:?}"
            );
        }
        let spot = cx.debug_bounds("spotlight").unwrap();
        assert!((spot.size.height - px(380.0)).abs() < px(0.5), "{spot:?}");
        // Dots stand in for the covers, still one per slide.
        let dot = cx.debug_bounds("spot-thumb-5").expect("a dot per slide");
        assert!(dot.size.width < px(64.0));
        // The days that show are whole; the rest are a scroll away.
        let row = cx.debug_bounds("home-week-row").unwrap();
        for d in 0..7 {
            let day = cx.debug_bounds(sel(format!("week-day-{d}"))).unwrap();
            assert!(
                day.right() <= row.right() + px(0.5) || day.left() >= row.right() - px(0.5),
                "day {d} is cut: {day:?} {row:?}"
            );
        }
        // So are the shelf's cards.
        for ix in 0..6 {
            let card = cx.debug_bounds(sel(format!("recent-{ix}"))).unwrap();
            assert!(
                card.right() <= row.right() + px(0.5) || card.left() >= row.right() - px(0.5),
                "card {ix} is cut: {card:?}"
            );
        }
    }

    /// A catalogue whose reads wait until the test runs them.
    fn held_catalog(
        fake: &Arc<crate::services::fake_catalog::CatalogFake>,
    ) -> (
        Arc<crate::services::catalog::Catalog>,
        Arc<std::sync::Mutex<Vec<crate::services::catalog::Job>>>,
    ) {
        let jobs: Arc<std::sync::Mutex<Vec<crate::services::catalog::Job>>> = Arc::default();
        let held = jobs.clone();
        let runner: crate::services::catalog::Runner =
            Arc::new(move |job| held.lock().unwrap().push(job));
        let catalog = Arc::new(crate::services::catalog::Catalog::new(
            fake.clone(),
            crate::services::session::SharedSession::default(),
            runner,
            Arc::new(|| {}),
        ));
        (catalog, jobs)
    }

    #[gpui::test]
    fn the_week_shows_a_skeleton_until_the_airing_times_answer(cx: &mut TestAppContext) {
        use crate::services::{airing::CatalogAiring, fake_catalog, search::NoSearch};
        init(cx);
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "Show 1", false);
        let soon = SystemTime::now() + Duration::from_secs(3600);
        let at = soon
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        fake.put_airing(1, 13, at);
        let (catalog, jobs) = held_catalog(&fake);
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(CatalogAiring(catalog)),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(1))), cx));
        let (view, cx) = sized(services.clone(), 1600.0, 900.0, cx);
        show_week(cx);
        assert_eq!(
            view.read_with(cx, |v, _| v.week_status),
            AiringStatus::Loading
        );
        assert!(cx.debug_bounds("week-skeleton-0").is_some(), "loading");
        assert!(
            cx.debug_bounds("week-episode-0-0").is_none()
                && cx.debug_bounds("week-episode-1-0").is_none()
        );
        // The read ends: the services say so and the week fills in.
        for job in std::mem::take(&mut *jobs.lock().unwrap()) {
            job();
        }
        services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.week_status),
            AiringStatus::Ready
        );
        assert!(cx.debug_bounds("week-skeleton-0").is_none());
        let drawn = (0..7).any(|d| {
            cx.debug_bounds(sel(format!("week-episode-{d}-0")))
                .is_some()
        });
        assert!(drawn, "the episode is on its day");
    }

    #[gpui::test]
    fn a_failed_airing_read_says_so_instead_of_nothing_airs(cx: &mut TestAppContext) {
        use crate::services::{
            airing::CatalogAiring, catalog::tests::catalog, fake_catalog, search::NoSearch,
        };
        init(cx);
        let fake = fake_catalog::shared();
        fake.fail_next(tracker::Error::Decode("bad".into()));
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(CatalogAiring(catalog(&fake, None))),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote(1))), cx));
        let (view, cx) = sized(services.clone(), 1600.0, 900.0, cx);
        show_week(cx);
        services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.week_status),
            AiringStatus::Failed
        );
        assert!(cx.debug_bounds("home-week-failed").is_some());
        assert!(cx.debug_bounds("week-day-0").is_none());
        // It is read again after the back-off, not at midnight.
        let before = view.read_with(cx, |v, _| v.rebuilds());
        wait(cx, AIRING_RETRY.saturating_sub(Duration::from_secs(1)));
        assert_eq!(
            view.read_with(cx, |v, _| v.rebuilds()),
            before,
            "not before"
        );
        wait(cx, Duration::from_secs(2));
        assert_eq!(view.read_with(cx, |v, _| v.rebuilds()), before + 1);
    }

    #[gpui::test]
    fn week_entries_show_the_work_cover(cx: &mut TestAppContext) {
        use crate::{
            services::home::{Airing, FixedAiring},
            services::search::NoSearch,
            ui::cover::testing::{Recorder, url, with_art},
        };
        let recorder = Recorder::install(cx);
        init(cx);
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(FixedAiring(vec![Airing {
                    work: tracker::sync::WorkKey {
                        kind: RKind::Anime,
                        id: tracker::RemoteId(1),
                    },
                    episode: 12,
                    at: SystemTime::now() + Duration::from_secs(60),
                }])),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        let snap = RemoteSnapshot {
            entries: vec![with_art(fake::entry(
                RKind::Anime,
                1,
                "The Apothecary Diaries",
                ListStatus::Current,
                11,
            ))],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        // Hide the Spotlight: the cover is then asked for by the week alone.
        cx.update(|cx| {
            Prefs::update(cx, |s| {
                s.home.toggle(HomeSection::Spotlight);
                s.home.toggle(HomeSection::Airing);
                s.home.toggle(HomeSection::ThisWeek);
            });
        });
        let (_view, cx) = sized(services, 1600.0, 900.0, cx);
        let ep = (0..7)
            .find_map(|d| cx.debug_bounds(sel(format!("week-episode-{d}-0"))))
            .expect("the episode is drawn");
        assert!(ep.size.height >= px(45.0), "room for the cover: {ep:?}");
        assert!(recorder.asked(&url("list-cover/1.png")));
    }

    fn trending_fixture(
        works: &[(u64, bool)],
        leak: bool,
        cx: &mut TestAppContext,
    ) -> (
        Entity<Services>,
        Arc<crate::services::fake_catalog::CatalogFake>,
    ) {
        use crate::services::{catalog::tests::catalog, fake_catalog};
        init(cx);
        let fake = fake_catalog::shared();
        for (id, adult) in works {
            fake.put_work(RKind::Anime, *id, &format!("Trend {id}"), *adult);
        }
        if leak {
            fake.leak_adult();
        }
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(catalog(&fake, None)));
        (services, fake)
    }

    #[gpui::test]
    fn trending_is_one_row_of_whole_cards_at_every_width(cx: &mut TestAppContext) {
        let works: Vec<(u64, bool)> = (100..130).map(|id| (id, false)).collect();
        for w in [880.0_f32, 1280.0, 1920.0, 2560.0] {
            let (services, _) = trending_fixture(&works, false, cx);
            let (_view, vcx) = sized(services, w, 900.0, cx);
            let theme = vcx.update(|_, cx| Theme::get(cx).clone());
            let cb = ContentBox::new(px(w), px(w), &theme);
            let grid = Grid::covers(cb.width, theme.layout.card_min, &theme);
            let column = vcx.debug_bounds("home-column").unwrap();
            let first = vcx.debug_bounds("trending-0").expect("a card");
            assert!(
                (first.left() - column.left()).abs() < px(1.0),
                "{w}: {first:?}"
            );
            let last = vcx
                .debug_bounds(sel(format!("trending-{}", grid.cols - 1)))
                .unwrap();
            // Each card's edges snap to whole pixels: up to half a pixel
            // a card short of the edge, never past it.
            #[allow(clippy::cast_precision_loss)]
            let slack = px(0.5) * grid.cols as f32;
            assert!(
                last.right() <= column.right() + px(0.5) && column.right() - last.right() <= slack,
                "{w}: {last:?}"
            );
            for ix in 0..grid.cols {
                let b = vcx
                    .debug_bounds(sel(format!("trending-{ix}")))
                    .unwrap_or_else(|| panic!("{w}: card {ix}"));
                assert!((b.top() - first.top()).abs() < px(0.5), "{w}: one row");
                assert!(b.right() <= column.right() + px(0.5), "{w}: {b:?}");
            }
            assert!(
                vcx.debug_bounds(sel(format!("trending-{}", grid.cols)))
                    .is_none(),
                "{w}: no card past the row"
            );
        }
    }

    #[gpui::test]
    fn trending_never_shows_adult_works_when_they_are_off(cx: &mut TestAppContext) {
        // The fake leaves adult works in, as a broken adapter would.
        let (services, _) = trending_fixture(&[(1, true), (2, false), (3, true)], true, cx);
        let (view, cx) = sized(services, 1600.0, 900.0, cx);
        let ids: Vec<u64> = view.read_with(cx, |v, cx| {
            v.trending_cards(cx).iter().map(|c| c.media.id.0).collect()
        });
        assert_eq!(ids, [2]);
        assert!(cx.debug_bounds("trending-0").is_some());
        assert!(cx.debug_bounds("trending-1").is_none());
    }

    #[gpui::test]
    fn trending_loads_with_skeletons_and_hides_when_the_read_fails(cx: &mut TestAppContext) {
        use crate::services::fake_catalog;
        init(cx);
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "Trend 1", false);
        let (catalog, jobs) = held_catalog(&fake);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(catalog));
        let (_view, cx) = sized(services, 1600.0, 900.0, cx);
        assert!(cx.debug_bounds("trending-skeleton-0").is_some(), "loading");
        fake.fail_next(tracker::Error::Transport("offline".into()));
        for job in std::mem::take(&mut *jobs.lock().unwrap()) {
            job();
        }
        cx.run_until_parked();
        assert!(cx.debug_bounds("trending-skeleton-0").is_none());
        assert!(cx.debug_bounds("home-trending-open").is_none(), "hidden");
    }

    #[gpui::test]
    fn a_hidden_home_does_not_read_trending(cx: &mut TestAppContext) {
        let (services, fake) = trending_fixture(&[(1, false)], false, cx);
        cx.update(|cx| Prefs::update(cx, |s| s.home.toggle(HomeSection::Trending)));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|window, cx| HomeView::new(services, images, window, cx));
        cx.run_until_parked();
        assert_eq!(fake.count("browse"), 0, "the section is off");
        view.update(cx, |v, cx| v.set_visible(false, cx));
        cx.update(|_, cx| Prefs::update(cx, |s| s.home.toggle(HomeSection::Trending)));
        cx.run_until_parked();
        assert_eq!(fake.count("browse"), 0, "on, but Home is hidden");
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert_eq!(
            fake.count("browse"),
            1,
            "shown and on: anime and manga in one read, once"
        );
        assert!(cx.debug_bounds("trending-0").is_some());
    }

    #[gpui::test]
    fn trending_mixes_anime_and_manga_and_says_which(cx: &mut TestAppContext) {
        // One list, in the tracker's order: the fake's is the order the
        // works were put in.
        let (services, fake) = trending_fixture(&[(1, false), (2, false)], false, cx);
        fake.put_work(RKind::Manga, 10, "Paper Trend", false);
        let (view, cx) = sized(services, 1600.0, 900.0, cx);
        let lines: Vec<(u64, String)> = view.read_with(cx, |v, cx| {
            v.trending_cards(cx)
                .iter()
                .map(|c| (c.media.id.0, trending_meta(c, cx).to_string()))
                .collect()
        });
        assert_eq!(
            lines,
            [
                (1, "Anime · 12 episodes".to_owned()),
                (2, "Anime · 12 episodes".to_owned()),
                (10, "Manga · 40 chapters".to_owned()),
            ]
        );
        assert!(cx.debug_bounds("trending-2").is_some(), "all three drawn");
    }

    #[gpui::test]
    fn a_seen_home_asks_again_when_the_back_off_is_up(cx: &mut TestAppContext) {
        let (services, fake) = trending_fixture(&[(1, false)], false, cx);
        fake.fail_next(tracker::Error::Transport("offline".into()));
        let (_view, cx) = sized(services, 1600.0, 900.0, cx);
        assert_eq!(fake.count("browse"), 1);
        // No event, no navigation: the wait alone.
        wait(cx, crate::services::trending::RETRY);
        assert_eq!(fake.count("browse"), 2);
        assert!(cx.debug_bounds("trending-0").is_some());
    }

    /// Home drawn as the app draws it: a cached view, which draws again
    /// only when Home itself notifies.
    struct CachedHome(Entity<HomeView>);

    impl Render for CachedHome {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let style = gpui::StyleRefinement::default().size_full();
            div().size_full().child(self.0.clone().cached(style))
        }
    }

    #[gpui::test]
    fn a_cached_home_draws_the_trending_row_when_it_lands(cx: &mut TestAppContext) {
        let (services, fake) = trending_fixture(&[(1, false)], false, cx);
        let jobs: Arc<std::sync::Mutex<Vec<crate::services::catalog::Job>>> = Arc::default();
        let queue = jobs.clone();
        let catalog = Arc::new(crate::services::catalog::Catalog::new(
            fake.clone(),
            crate::services::session::SharedSession::default(),
            Arc::new(move |job| queue.lock().unwrap().push(job)),
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(catalog));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) = cx.add_window_view(|window, cx| {
            let home = cx.new(|cx| HomeView::new(services, images, window, cx));
            CachedHome(home)
        });
        cx.simulate_resize(gpui::size(px(1600.0), px(900.0)));
        let home = root.read_with(cx, |r, _| r.0.clone());
        home.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("trending-skeleton-0").is_some(), "loading");
        for job in std::mem::take(&mut *jobs.lock().unwrap()) {
            job();
        }
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("trending-0").is_some(),
            "the cached view drew again"
        );
    }

    #[gpui::test]
    fn view_all_opens_discover_on_trending(cx: &mut TestAppContext) {
        let (services, _) = trending_fixture(&[(1, false)], false, cx);
        let (view, cx) = sized(services, 1600.0, 900.0, cx);
        let seen = Arc::new(std::sync::Mutex::new((Vec::new(), 0)));
        let (a, b) = (seen.clone(), seen.clone());
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route), _| {
                a.lock().unwrap().0.push(*route);
            })
            .detach();
            cx.subscribe(&view, move |_, _: &OpenTrending, _| {
                b.lock().unwrap().1 += 1;
            })
            .detach();
        });
        let link = cx.debug_bounds("home-trending-open").expect("the link");
        cx.simulate_click(link.center(), Modifiers::none());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.0, [Route::Discover]);
        assert_eq!(seen.1, 1);
    }

    /// "Show all" of each grid in progress asks for its own tab's list,
    /// then the Library: manga's never opens anime's.
    #[gpui::test]
    fn show_all_in_progress_asks_for_its_own_tab(cx: &mut TestAppContext) {
        let wall = SystemTime::now();
        let entries = vec![
            entry(RKind::Anime, 1, ListStatus::Current, 3),
            entry(RKind::Manga, 4, ListStatus::Current, 12),
        ];
        let (view, cx) = arranged(entries, Vec::new(), wall, 1600.0, cx);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (a, b) = (seen.clone(), seen.clone());
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, OpenInProgress(tab), _| {
                a.lock().unwrap().push(format!("{tab:?}"));
            })
            .detach();
            cx.subscribe(&view, move |_, Navigate(route), _| {
                b.lock().unwrap().push(format!("{route:?}"));
            })
            .detach();
        });
        for (link, tab) in [
            ("home-manga-progress-all", MediaKind::Manga),
            ("home-anime-progress-all", MediaKind::Anime),
        ] {
            let at = cx
                .debug_bounds(link)
                .unwrap_or_else(|| panic!("{link} is drawn"));
            cx.simulate_click(at.center(), Modifiers::none());
            let mut seen = seen.lock().unwrap();
            assert_eq!(
                *seen,
                [format!("{tab:?}"), format!("{:?}", Route::Library)],
                "{link}"
            );
            seen.clear();
        }
    }

    /// Signs `services` in as account 7 and gives them the lists of
    /// `owner`, holding works 1 to `n`.
    fn lists_of(owner: u64, n: u64, services: &Entity<Services>, cx: &mut TestAppContext) {
        use crate::services::{catalog::tests::session, session::SharedSession};
        let shared = SharedSession::default();
        shared.set(Some(session(None)));
        services.update(cx, |s, cx| {
            s.share_session(shared);
            let lists = RemoteSnapshot {
                owner: Some(tracker::UserId(owner)),
                ..remote(n)
            };
            s.apply(Event::Remote(Arc::new(lists)), cx);
        });
    }

    #[gpui::test]
    fn trending_leaves_out_works_in_the_lists(cx: &mut TestAppContext) {
        let (services, _) = trending_fixture(&[(1, false), (2, false)], false, cx);
        lists_of(7, 1, &services, cx);
        let (view, cx) = sized(services, 1600.0, 900.0, cx);
        assert_eq!(view.read_with(cx, |v, cx| v.trending_cards(cx).len()), 2);
        let drawn: Vec<bool> = (0..2)
            .map(|ix| cx.debug_bounds(sel(format!("trending-{ix}"))).is_some())
            .collect();
        assert_eq!(drawn, [true, false], "only the work not listed");
        assert!(cx.debug_bounds("trending-0-status").is_none());
    }

    #[gpui::test]
    fn another_accounts_kept_lists_hide_no_trending_work(cx: &mut TestAppContext) {
        let (services, _) = trending_fixture(&[(1, false), (2, false)], false, cx);
        lists_of(8, 1, &services, cx);
        let (_view, cx) = sized(services, 1600.0, 900.0, cx);
        assert!(cx.debug_bounds("trending-0").is_some());
        assert!(cx.debug_bounds("trending-1").is_some(), "both shown");
    }

    /// A weekly show whose episode today is watched keeps its card on
    /// its own air day: the next episode, a week on, is read too.
    #[gpui::test]
    fn a_weekly_show_stays_in_airing_on_its_air_day(cx: &mut TestAppContext) {
        let tz = TimeZone::system();
        let today = Timestamp::try_from(SystemTime::now())
            .unwrap()
            .to_zoned(tz.clone())
            .date();
        let wall = SystemTime::from(today.at(20, 0, 0, 0).to_zoned(tz).unwrap().timestamp());
        let aired = wall - Duration::from_hours(7);
        let entries = vec![entry(RKind::Anime, 1, ListStatus::Current, 5)];
        let airings = vec![
            on_air(1, 5, aired),
            on_air(1, 6, aired + Duration::from_hours(168)),
        ];
        let (view, cx) = arranged(entries, airings, wall, 1600.0, cx);
        let shown = view.read_with(cx, |v, _| {
            v.airing.iter().map(|c| c.episode).collect::<Vec<_>>()
        });
        assert_eq!(shown, [6]);
        assert!(cx.debug_bounds("airing-0").is_some());
    }

    fn entry(kind: RKind, id: u64, status: ListStatus, progress: u32) -> tracker::ListEntry {
        fake::entry(kind, id, &format!("Work {id}"), status, progress)
    }

    /// Home at `w` x 900 over `entries`, with `airings` as the timetable
    /// and the clock at `wall`.
    fn arranged(
        entries: Vec<tracker::ListEntry>,
        airings: Vec<crate::services::home::Airing>,
        wall: SystemTime,
        w: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<HomeView>, &mut VisualTestContext) {
        use crate::services::{home::FixedAiring, search::NoSearch};
        init(cx);
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(FixedAiring(airings)),
                search: Arc::new(NoSearch),
            });
        });
        let services = cx.new(|_| Services::detached());
        let snap = RemoteSnapshot {
            entries,
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        let (view, cx) = sized(services, w, 900.0, cx);
        view.update(cx, |v, cx| v.set_clock(wall, cx));
        cx.run_until_parked();
        (view, cx)
    }

    fn on_air(id: u64, episode: u32, at: SystemTime) -> crate::services::home::Airing {
        crate::services::home::Airing {
            work: tracker::sync::WorkKey {
                kind: RKind::Anime,
                id: tracker::RemoteId(id),
            },
            episode,
            at,
        }
    }

    /// Spotlight, Airing, the two grids side by side, no This week; a
    /// work airing and watched only in Airing, a paused one nowhere.
    #[gpui::test]
    fn home_is_arrangement_a_and_shows_each_work_once(cx: &mut TestAppContext) {
        let wall = SystemTime::now();
        let entries = vec![
            entry(RKind::Anime, 1, ListStatus::Current, 3),
            entry(RKind::Anime, 2, ListStatus::Current, 5),
            entry(RKind::Anime, 3, ListStatus::Paused, 1),
            entry(RKind::Manga, 4, ListStatus::Current, 12),
        ];
        let airings = vec![
            on_air(1, 4, wall + Duration::from_secs(3600)),
            on_air(3, 2, wall + Duration::from_mins(30)),
        ];
        let (view, cx) = arranged(entries, airings, wall, 1600.0, cx);
        let b = |cx: &mut VisualTestContext, id: &str| {
            cx.debug_bounds(sel(id.to_owned()))
                .unwrap_or_else(|| panic!("{id} is drawn"))
        };
        let spot = b(cx, "spotlight");
        let airing = b(cx, "home-airing-row");
        let anime = b(cx, "home-anime-ip");
        let manga = b(cx, "home-manga-ip");
        assert!(spot.bottom() <= airing.top(), "{spot:?} {airing:?}");
        assert!(airing.bottom() <= anime.top(), "{airing:?} {anime:?}");
        assert!((anime.top() - manga.top()).abs() < px(0.5), "side by side");
        assert!(anime.right() < manga.left());
        assert!(
            cx.debug_bounds("home-week-row").is_none(),
            "This week is off"
        );
        assert!(cx.debug_bounds("airing-0").is_some());
        assert!(
            cx.debug_bounds("airing-1").is_none(),
            "the paused show is out"
        );
        assert!(cx.debug_bounds("anime-ip-0").is_some());
        assert!(
            cx.debug_bounds("anime-ip-1").is_none(),
            "the airing show is not in Anime in progress"
        );
        assert!(cx.debug_bounds("manga-ip-0").is_some());
        let (airing_ids, anime_ids, slides) = view.read_with(cx, |v, _| {
            (
                v.airing
                    .iter()
                    .map(|c| c.item.title.clone())
                    .collect::<Vec<_>>(),
                v.anime
                    .iter()
                    .map(|c| c.item.title.clone())
                    .collect::<Vec<_>>(),
                v.slides
                    .iter()
                    .map(|s| s.item.title.clone())
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(airing_ids, ["Work 1"]);
        assert_eq!(anime_ids, ["Work 2"]);
        assert!(!slides.contains(&"Work 3".to_owned()), "{slides:?}");
        // A card opens its work.
        let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route), _| {
                seen.lock().unwrap().push(*route);
            })
            .detach();
        });
        cx.simulate_resize(gpui::size(px(1600.0), px(2400.0)));
        cx.run_until_parked();
        let card = b(cx, "anime-ip-0");
        cx.simulate_click(card.center(), Modifiers::none());
        let key = view.read_with(cx, |v, _| v.anime[0].item.key);
        assert_eq!(opened.lock().unwrap().as_slice(), [Route::Work(key)]);
    }

    fn many(kind: RKind, from: u64, n: u64) -> Vec<tracker::ListEntry> {
        (from..from + n)
            .map(|id| entry(kind, id, ListStatus::Current, 1))
            .collect()
    }

    #[gpui::test]
    fn the_grids_hold_two_rows_of_six_side_by_side_at_1600(cx: &mut TestAppContext) {
        let mut entries = many(RKind::Anime, 1, 20);
        entries.extend(many(RKind::Manga, 100, 20));
        let (_view, cx) = arranged(entries, Vec::new(), SystemTime::now(), 1600.0, cx);
        assert!(cx.debug_bounds("home-in-progress-pair").is_some());
        for name in ["anime-ip", "manga-ip"] {
            let at = |cx: &mut VisualTestContext, ix: usize| {
                cx.debug_bounds(sel(format!("{name}-{ix}")))
            };
            let first = at(cx, 0).unwrap();
            let sixth = at(cx, 5).unwrap();
            let seventh = at(cx, 6).unwrap();
            assert!(
                (first.top() - sixth.top()).abs() < px(0.5),
                "{name}: six in a row"
            );
            assert!(seventh.top() > first.bottom(), "{name}: a second row");
            assert!(
                at(cx, 11).is_some() && at(cx, 12).is_none(),
                "{name}: two rows"
            );
        }
        let anime = cx.debug_bounds("home-anime-ip").unwrap();
        let manga = cx.debug_bounds("home-manga-ip").unwrap();
        let column = cx.debug_bounds("home-column").unwrap();
        assert!(manga.right() <= column.right() + px(0.5), "{manga:?}");
        assert!(anime.right() < manga.left());
    }

    #[gpui::test]
    fn the_grids_stack_at_880(cx: &mut TestAppContext) {
        let mut entries = many(RKind::Anime, 1, 20);
        entries.extend(many(RKind::Manga, 100, 20));
        let (_view, cx) = arranged(entries, Vec::new(), SystemTime::now(), 880.0, cx);
        assert!(cx.debug_bounds("home-in-progress-pair").is_none());
        let anime = cx.debug_bounds("home-anime-ip").unwrap();
        let manga = cx.debug_bounds("home-manga-ip").unwrap();
        assert!(manga.top() >= anime.bottom(), "{anime:?} {manga:?}");
        let column = cx.debug_bounds("home-column").unwrap();
        assert!((anime.size.width - column.size.width).abs() < px(0.5));
        let first = cx.debug_bounds("manga-ip-0").unwrap();
        let sixth = cx.debug_bounds("manga-ip-5").unwrap();
        assert!(
            (first.top() - sixth.top()).abs() < px(0.5),
            "still six across"
        );
        assert!(sixth.right() <= column.right() + px(0.5));
    }

    #[gpui::test]
    fn the_countdown_says_how_long_in_hours_and_minutes(cx: &mut TestAppContext) {
        use crate::services::home::When;
        init(cx);
        let m = |n: u64| Duration::from_secs(60 * n);
        let text = |w: When, cx: &mut TestAppContext| {
            cx.update(|cx| sections::when_text(w, cx)).to_string()
        };
        assert_eq!(text(When::In(m(130)), cx), "in 2h 10m");
        assert_eq!(text(When::In(m(302)), cx), "in 5h 02m");
        assert_eq!(
            text(When::In(m(44) + Duration::from_secs(30)), cx),
            "in 45m"
        );
        assert_eq!(text(When::In(Duration::from_secs(5)), cx), "in 1m");
        assert_eq!(text(When::Ago(m(20)), cx), "Aired 20 min ago");
        assert_eq!(text(When::Ago(m(190)), cx), "Aired 3h ago");
        let sat = text(When::Day(Weekday::Saturday, SystemTime::now()), cx);
        assert!(sat.starts_with("Sat "), "{sat}");
        let tomorrow = text(When::Tomorrow(SystemTime::now()), cx);
        assert!(tomorrow.starts_with("Tomorrow "), "{tomorrow}");
    }

    /// The countdown changes once a minute, and Home draws only then:
    /// nothing redraws it in between.
    #[gpui::test]
    fn the_countdown_ticks_once_a_minute_and_idles_between(cx: &mut TestAppContext) {
        // Today's local noon: the real time would put Home's midnight
        // rebuild inside the minutes this test counts frames over.
        let tz = jiff::tz::TimeZone::system();
        let noon = jiff::Timestamp::now()
            .to_zoned(tz.clone())
            .date()
            .at(12, 0, 0, 0)
            .to_zoned(tz)
            .unwrap()
            .timestamp();
        let wall = SystemTime::from(noon);
        let at = wall + Duration::from_mins(130);
        let entries = vec![entry(RKind::Anime, 1, ListStatus::Current, 3)];
        let (view, cx) = arranged(entries, vec![on_air(1, 4, at)], wall, 1600.0, cx);
        assert!(cx.debug_bounds("airing-when-0:in 2h 10m").is_some());
        let frames = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.frames());
        let start = frames(cx);
        wait(cx, Duration::from_secs(30));
        assert_eq!(frames(cx), start, "nothing to draw between minutes");
        wait(cx, Duration::from_secs(31));
        assert_eq!(frames(cx), start + 1, "one frame for the new minute");
        assert!(cx.debug_bounds("airing-when-0:in 2h 09m").is_some());
        wait(cx, Duration::from_mins(5));
        assert_eq!(frames(cx), start + 6, "one a minute");
        assert!(cx.debug_bounds("airing-when-0:in 2h 04m").is_some());
        // Hidden, Home draws nothing.
        view.update(cx, |v, cx| v.set_visible(false, cx));
        cx.run_until_parked();
        let hidden = frames(cx);
        wait(cx, Duration::from_mins(5));
        assert_eq!(frames(cx), hidden);
    }

    #[test]
    fn the_explanatory_captions_are_gone() {
        for (code, ftl) in [
            ("en", include_str!("../../locales/en/main.ftl")),
            ("es", include_str!("../../locales/es/main.ftl")),
        ] {
            for id in ["home-week-sub", "home-recent-sub", "home-customize-hint"] {
                assert!(!ftl.contains(&format!("\n{id} =")), "{code}: {id}");
            }
        }
    }
}
