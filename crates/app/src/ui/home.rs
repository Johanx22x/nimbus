// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Home, as the approved prototype draws it: the Spotlight carousel, "This
//! week", "Recently added", and a quiet "Customize home" link at the
//! bottom. Both kinds mix here, anime first.
//!
//! The Spotlight moves on every [`INTERVAL`] and holds still while the
//! pointer is over it; the current thumbnail fills up as the slide's time
//! runs. Slides cross-fade over [`FADE`]. The system's reduce-motion
//! setting turns off both the autoplay and the fade.

use std::time::{Duration, Instant, SystemTime};

use fluent_bundle::FluentArgs;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, relative,
};
use jiff::{
    Timestamp,
    civil::{Date, Weekday},
    tz::TimeZone,
};

use super::{Navigate, cover, ghost_button, kind_badge, muted, primary_button};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route},
    prefs::Prefs,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services,
        home::{self, Chip, Day, LOOKBACK, Slide},
        library::{self, Item},
        upstream::Upstream,
    },
    settings::HomeSection,
    theme::Theme,
};

/// How long a Spotlight slide stays.
pub const INTERVAL: Duration = Duration::from_secs(7);

/// How long slides cross-fade.
pub const FADE: Duration = Duration::from_millis(300);

/// How many works "Recently added" shows.
const RECENT: usize = 8;

/// The Spotlight's height.
const SPOTLIGHT_H: f32 = 360.0;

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
    recent: Vec<Item>,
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
}

/// Today's local date.
fn today() -> Option<Date> {
    Timestamp::try_from(SystemTime::now())
        .ok()
        .map(|t| t.to_zoned(TimeZone::system()).date())
}

impl EventEmitter<Navigate> for HomeView {}

fn motion(cx: &App) -> bool {
    !cx.reduce_motion()
}

fn spotlight_shown(cx: &App) -> bool {
    Prefs::settings(cx)
        .home
        .layout()
        .contains(&(HomeSection::Spotlight, true))
}

impl HomeView {
    /// Home over `services`, drawing art through `images`.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            // New airing times come in as upstream changes.
            if matches!(*changed, Changed::Library | Changed::Upstream) {
                this.refresh_data(cx);
            }
            cx.notify();
        })
        .detach();
        cx.observe_global::<Prefs>(|this, cx| {
            this.sync_playing(cx);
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
            recent: Vec::new(),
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
        };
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
        let now = SystemTime::now();
        let tz = TimeZone::system();
        let airings = home::week_span(now, &tz).map_or_default(|(_, until)| {
            Upstream::get(cx).airing.airings(
                &home::airing_works(&items),
                now.checked_sub(LOOKBACK).unwrap_or(now),
                until,
            )
        });
        let old = self.slides.get(self.carousel.index).map(|s| s.item.key);
        self.slides = home::spotlight(&items, &airings, now, &tz);
        self.days = home::week(&items, &airings, now, &tz);
        self.recent = home::recently_added(&items, RECENT);
        // Days and chips change at midnight and as episodes air.
        self.refresh = home::next_refresh(&airings, now, &tz).map(|wait| {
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
        self.schedule(cx);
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
    }
}

fn section_title(text: SharedString, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .text_size(px(21.0))
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_color(theme.colors.text)
        .child(text)
}

impl HomeView {
    fn banner(&self, slide: &Slide, cx: &mut Context<Self>) -> AnyElement {
        let item = &slide.item;
        let radius = Theme::get(cx).radii.xl;
        div()
            .absolute()
            .inset_0()
            .child(cover::item_banner(item, &self.images, radius, cx))
            .into_any_element()
    }

    fn thumbnail(&self, ix: usize, slide: &Slide, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let on = ix == self.carousel.index;
        let art = cover::item_cover(&slide.item, &self.images, false, theme.radii.sm, cx);
        let start = self.carousel.elapsed.as_secs_f32() / INTERVAL.as_secs_f32();
        let left = INTERVAL.saturating_sub(self.carousel.elapsed);
        let bar = on.then(|| {
            let bar = div().h_full().bg(c.accent).w(relative(start.min(1.0)));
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
        });
        div()
            .id(("spot-thumb", ix))
            .debug_selector(move || format!("spot-thumb-{ix}"))
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .p(px(5.0))
            .rounded(theme.radii.md)
            .when(on, |d| d.bg(c.overlay))
            .hover(move |s| s.bg(c.overlay))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.go(ix, cx)))
            .child(
                div()
                    .relative()
                    .w(px(72.0))
                    .h(px(42.0))
                    .flex_none()
                    .rounded(theme.radii.sm)
                    .overflow_hidden()
                    .border_1()
                    .border_color(if on { c.accent } else { c.border_strong })
                    .child(art)
                    .when_some(bar, |d, bar| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(3.0))
                                .bg(gpui::rgba(0x0000_0073))
                                .child(bar),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(130.0))
                    .text_size(theme.text.small)
                    .font_weight(if on {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if on { c.text } else { c.text_sub })
                    .truncate()
                    .child(slide.item.title.clone()),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The carousel's layout tree, top to bottom.
    fn spotlight(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let slide = self.slides.get(self.carousel.index)?.clone();
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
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
        let thumbs: Vec<_> = self
            .slides
            .clone()
            .iter()
            .enumerate()
            .map(|(ix, s)| self.thumbnail(ix, s, cx))
            .collect();
        let item = slide.item.clone();
        let details = Route::Work(item.key);
        let play = home::play_target(&item);
        Some(
            div()
                .id("spotlight")
                .debug_selector(|| "spotlight".into())
                .relative()
                .h(px(SPOTLIGHT_H))
                .flex_none()
                .rounded(theme.radii.xl)
                .overflow_hidden()
                .bg(c.surface)
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.set_hovered(*hovered, cx);
                }))
                .children(previous)
                .child(current)
                .child(div().absolute().inset_0().bg(linear_gradient(
                    90.0,
                    linear_color_stop(gpui::rgba(0x1113_16f2), 0.0),
                    linear_color_stop(gpui::rgba(0x1113_1600), 1.0),
                )))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .p(px(34.0))
                                .flex()
                                .flex_col()
                                .justify_end()
                                .gap(theme.spacing.md)
                                .child(
                                    div()
                                        .flex()
                                        .gap(theme.spacing.sm)
                                        .items_center()
                                        .child(kind_badge(item.tab, cx))
                                        .child(
                                            div()
                                                .id("spot-chip")
                                                .debug_selector(|| "spot-chip".into())
                                                .px(theme.spacing.md)
                                                .py(px(4.0))
                                                .rounded(theme.radii.pill)
                                                .bg(c.overlay)
                                                .text_size(theme.text.small)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if slide.chip.is_news() {
                                                    c.accent_hover
                                                } else {
                                                    c.text_sub
                                                })
                                                .child(chip_text(slide.chip, item.tab, cx)),
                                        ),
                                )
                                .child({
                                    let title = item.title.clone();
                                    div()
                                        .debug_selector(move || format!("spot-title:{title}"))
                                        .max_w(px(560.0))
                                        .text_size(theme.text.display)
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .line_clamp(2)
                                        .child(item.title.clone())
                                })
                                .child(
                                    div()
                                        .flex()
                                        .gap(theme.spacing.sm)
                                        .when_some(play, |d, route| {
                                            d.child(primary_button(
                                                "spot-play",
                                                cx.t("spotlight-continue"),
                                                cx,
                                                cx.listener(move |_, _, _, cx| {
                                                    cx.emit(Navigate(route));
                                                }),
                                            ))
                                        })
                                        .child(ghost_button(
                                            "spot-details",
                                            cx.t("spotlight-details"),
                                            cx,
                                            cx.listener(move |_, _, _, cx| {
                                                cx.emit(Navigate(details));
                                            }),
                                        )),
                                ),
                        )
                        .when(self.slides.len() > 1, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .p(theme.spacing.lg)
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .gap(px(2.0))
                                    .children(thumbs),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn this_week(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let cards: Vec<_> = self
            .days
            .iter()
            .enumerate()
            .map(|(d, day)| {
                let label: SharedString = if d == 0 {
                    cx.t("home-today")
                } else {
                    format!("{} {}", weekday(day.date.weekday(), cx), day.date.day()).into()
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
                        div()
                            .id(("week-episode", d * 100 + n))
                            .debug_selector(move || format!("week-episode-{d}-{n}"))
                            .p(theme.spacing.sm)
                            .rounded(theme.radii.sm)
                            .bg(c.surface_raised)
                            .hover(move |s| s.bg(c.surface_raised))
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
                            .child(
                                div()
                                    .text_size(theme.text.small)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(ep.item.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(theme.text.small)
                                    .text_color(c.text_muted)
                                    .child(cx.t_args("home-week-episode", &args)),
                            )
                            .into_any_element()
                    })
                    .collect();
                let empty = rows.is_empty();
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(120.0))
                    .p(theme.spacing.md)
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.sm)
                    .rounded(theme.radii.lg)
                    .border_1()
                    .border_color(if d == 0 { c.accent } else { c.border })
                    .bg(c.surface)
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .font_weight(FontWeight::BOLD)
                            .text_color(if d == 0 { c.accent } else { c.text_sub })
                            .child(label),
                    )
                    .children(rows)
                    .when(empty, |d| d.child(muted(cx.t("home-week-nothing"), cx)))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(section_title(cx.t("home-week"), cx))
                    .child(
                        div()
                            .id("home-week-open")
                            .debug_selector(|| "home-week-open".into())
                            .text_size(theme.text.body)
                            .text_color(c.accent)
                            .hover(move |s| s.text_color(c.accent_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(Navigate(Route::Schedule));
                            }))
                            .child(cx.t("home-week-open")),
                    ),
            )
            .child(div().flex().gap(theme.spacing.md).children(cards))
            .into_any_element()
    }

    fn recently_added(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.recent.is_empty() {
            return None;
        }
        let theme = Theme::get(cx).clone();
        let width = theme.layout.card_min;
        let cards: Vec<_> = self
            .recent
            .clone()
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let route = home::open_target(item);
                let art = cover::item_cover(item, &self.images, true, theme.radii.md, cx);
                cover::CoverCard::new(
                    ("recent", ix),
                    format!("recent-{ix}"),
                    width,
                    art,
                    item.title.clone().into(),
                )
                .render(cx)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
                .into_any_element()
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.lg - px(6.0))
                .child(section_title(cx.t("home-recent"), cx))
                .child(
                    div()
                        .debug_selector(|| "home-recent-row".into())
                        .flex()
                        .gap(theme.layout.grid_gap_x)
                        // Room for a card lifted under the pointer, and
                        // for the focus ring around the cards, which
                        // stay in line with the title.
                        .pt(px(6.0))
                        .px(super::FOCUS_RING)
                        .pb(super::FOCUS_RING)
                        .mx(-super::FOCUS_RING)
                        .mb(-super::FOCUS_RING)
                        .overflow_hidden()
                        .children(cards),
                )
                .into_any_element(),
        )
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
                    .w(px(460.0))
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
                    .child(muted(cx.t("home-customize-hint"), cx))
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
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let layout = Prefs::settings(cx).home.layout();
        let mut sections: Vec<AnyElement> = Vec::new();
        for (section, shown) in layout {
            if !shown {
                continue;
            }
            let element = match section {
                HomeSection::Spotlight => self.spotlight(cx),
                HomeSection::ThisWeek => Some(self.this_week(cx)),
                HomeSection::RecentlyAdded => self.recently_added(cx),
            };
            sections.extend(element);
        }
        let empty = self.slides.is_empty() && self.recent.is_empty();
        let content = div()
            .id("home")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            .gap(px(36.0))
            .px(theme.spacing.xl + px(16.0))
            .pt(px(26.0))
            .pb(px(40.0))
            .when(empty, |d| d.child(muted(cx.t("home-empty"), cx)))
            .children(sections)
            .child(
                div().flex().justify_center().child(
                    div()
                        .id("home-customize")
                        .debug_selector(|| "home-customize".into())
                        .px(theme.spacing.md)
                        .py(theme.spacing.xs)
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .hover(move |s| s.text_color(c.text))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.set_customizing(true, cx)))
                        .child(cx.t("home-customize")),
                ),
            );
        div()
            .relative()
            .size_full()
            .child(smooth_scroll(&self.scroll, content))
            .when(self.customizing, |d| d.child(Self::customize_dialog(cx)))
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
                (HomeSection::ThisWeek, true),
                (HomeSection::Spotlight, false),
                (HomeSection::RecentlyAdded, true)
            ]
        );
        let done = cx.debug_bounds("home-customize-done").unwrap();
        cx.simulate_click(done.center(), Modifiers::none());
        assert!(!view.read_with(cx, |v, _| v.customizing()));
        assert!(cx.debug_bounds("spotlight").is_none(), "hidden");
        assert!(cx.debug_bounds("home-week-open").is_some());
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
}
