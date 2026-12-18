// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sidebar: brand, search, the screens and the activity indicator.
//! Under [`NARROW_BELOW`] it is 68 px of icons.
//!
//! It is its own view so that hovering an entry redraws only the
//! sidebar; the root caches the screen beside it.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled,
    Transformation, Window, div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _,
    px, size,
};

use super::{
    Navigate,
    activity::{self, ActivityIndicator},
    icons::{Icon, icon},
};
use crate::{i18n::Translate, nav::Route, theme::Theme};

/// Below this window width the sidebar keeps only its icons, as the
/// prototype's does under 820 px.
pub const NARROW_BELOW: Pixels = px(820.0);
/// The sidebar's width when it keeps only its icons.
pub const NARROW_SIDEBAR: Pixels = px(68.0);
const NAV_ENTRY: Pixels = px(44.0);
const NAV_GAP: Pixels = px(2.0);
/// The prototype's `--t`.
const NAV_SLIDE: Duration = Duration::from_millis(180);
/// The prototype's icon hover.
const HOVER_GROW: Duration = Duration::from_millis(240);

/// The sidebar's screens: id, label, icon and route. The account lives in
/// Settings, so it has no entry of its own; Feeds and Downloads come with
/// their milestone.
const NAV: [(&str, &str, Icon, Route); 5] = [
    ("nav-home", "nav-home", Icon::Home, Route::Home),
    ("nav-library", "nav-library", Icon::Library, Route::Library),
    (
        "nav-discover",
        "nav-discover",
        Icon::Discover,
        Route::Discover,
    ),
    (
        "nav-schedule",
        "nav-schedule",
        Icon::Schedule,
        Route::Schedule,
    ),
    (
        "nav-settings",
        "nav-settings",
        Icon::Settings,
        Route::Settings,
    ),
];

/// Whether the window is narrow enough for the icon-only sidebar.
#[must_use]
pub fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < NARROW_BELOW
}

/// The sidebar's width in this window, for screens that lay out what is
/// left of it.
#[must_use]
pub fn sidebar_width(window: &Window, theme: &Theme) -> Pixels {
    width_at(window.viewport_size().width, theme)
}

/// The sidebar's width in a window `window` wide: the theme's, or the
/// icons alone under [`NARROW_BELOW`].
#[must_use]
pub fn width_at(window: Pixels, theme: &Theme) -> Pixels {
    if window < NARROW_BELOW {
        NARROW_SIDEBAR
    } else {
        theme.layout.sidebar
    }
}

/// A CSS `cubic-bezier(x1, y1, x2, y2)` at `t`, solved for x by Newton's
/// method with a bisection fallback.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let at = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    let slope = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * a + 6.0 * u * s * (b - a) + 3.0 * s * s * (1.0 - b)
    };
    let mut s = t;
    for _ in 0..8 {
        let dx = at(x1, x2, s) - t;
        let d = slope(x1, x2, s);
        if dx.abs() < 1e-5 || d.abs() < 1e-6 {
            break;
        }
        s = (s - dx / d).clamp(0.0, 1.0);
    }
    if (at(x1, x2, s) - t).abs() > 1e-3 {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..30 {
            s = f32::midpoint(lo, hi);
            if at(x1, x2, s) < t {
                lo = s;
            } else {
                hi = s;
            }
        }
    }
    at(y1, y2, s)
}

/// The prototype's `--t` easing: `cubic-bezier(.2, .7, .2, 1)`.
fn ease_t(t: f32) -> f32 {
    cubic_bezier(0.2, 0.7, 0.2, 1.0, t)
}

/// The prototype's `--spring`, `cubic-bezier(.22, 1.25, .36, 1)`: a
/// small overshoot.
fn ease_out_back(t: f32) -> f32 {
    cubic_bezier(0.22, 1.25, 0.36, 1.0, t)
}

/// The hovered icon's scale at `t` of its growth.
fn grow(t: f32) -> f32 {
    1.0 + 0.12 * t
}

/// The highlight pill: the entry it slides from, the one it ends on, and
/// how many moves there were, which keys its animation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Pill {
    from: usize,
    to: usize,
    moves: usize,
}

/// Asks the root to open the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenPalette;

/// The sidebar view.
pub struct Sidebar {
    /// The screen on top, as the root last said.
    route: Route,
    activity: Entity<ActivityIndicator>,
    pill: Pill,
    /// The entry under the pointer.
    nav_hover: Option<Route>,
    /// How many times the sidebar was drawn, for tests.
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl EventEmitter<Navigate> for Sidebar {}
impl EventEmitter<OpenPalette> for Sidebar {}

impl Sidebar {
    /// A sidebar around `activity`, on Home.
    #[must_use]
    pub fn new(activity: Entity<ActivityIndicator>) -> Self {
        Self {
            route: Route::Home,
            activity,
            pill: Pill::default(),
            nav_hover: None,
            #[cfg(test)]
            renders: 0,
        }
    }

    /// The screen now on top. The root calls it as it draws, so the
    /// sidebar, drawn after it, follows in the same frame.
    pub fn set_route(&mut self, route: Route) {
        self.route = route;
    }

    /// The whole sidebar.
    fn draw(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let narrow = is_narrow(window);
        self.activity.update(cx, |a, _| a.set_narrow(narrow));
        let pill = self.pill_element(cx);
        let entries: Vec<_> = NAV
            .iter()
            .map(|&(id, label, icon, route)| {
                self.nav_entry(id, cx.t(label), icon, route, narrow, cx)
                    .into_any_element()
            })
            .collect();
        div()
            .id("sidebar")
            .debug_selector(|| "sidebar".into())
            .w(sidebar_width(window, &theme))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .px(if narrow { px(10.0) } else { px(14.0) })
            .pt(if narrow { px(18.0) } else { px(22.0) })
            .pb(px(14.0))
            .border_r_1()
            .border_color(c.border)
            .bg(c.sidebar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .when(narrow, Styled::justify_center)
                    .gap(px(10.0))
                    .when(!narrow, |d| d.px(theme.spacing.md))
                    .pt(theme.spacing.xs)
                    .pb(px(22.0))
                    .text_size(px(20.0))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .child(div().size(px(26.0)).rounded(px(8.0)).bg(linear_gradient(
                        135.0,
                        linear_color_stop(c.accent_hover, 0.0),
                        linear_color_stop(gpui::rgb(0x00e0_862b), 1.0),
                    )))
                    .when(!narrow, |d| d.child(domain::product::NAME)),
            )
            .child(Self::search_button(narrow, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(NAV_GAP)
                    .child(pill)
                    .children(entries),
            )
            .child(div().flex_1().min_h(theme.spacing.md))
            .child(self.activity.clone())
            .into_any_element()
    }

    /// "Search", with its shortcut: opens the palette.
    fn search_button(narrow: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .id("nav-search")
            .debug_selector(|| "nav-search".into())
            .h(px(40.0))
            .mb(px(14.0))
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .when(narrow, Styled::justify_center)
            .gap(px(10.0))
            .rounded(theme.radii.md)
            .border_1()
            .border_color(c.border)
            .bg(c.surface)
            .text_size(px(13.0))
            .text_color(c.text_muted)
            .hover(move |s| s.border_color(c.border_strong).text_color(c.text_sub))
            .cursor_pointer()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenPalette)))
            .child(icon(Icon::Search, 15.0, c.text_muted))
            .when(narrow, |d| {
                d.tooltip(activity::tooltip(
                    format!("{} · {}", cx.t("nav-search"), cx.t("nav-search-keys")).into(),
                ))
            })
            .when(!narrow, |d| {
                d.child(div().flex_1().child(cx.t("nav-search"))).child(
                    div()
                        .px(px(5.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(c.border_strong)
                        .text_size(px(11.0))
                        .child(cx.t("nav-search-keys")),
                )
            })
            .into_any_element()
    }

    /// Where the highlight pill sits: the entry of the current screen.
    /// A work and the reader belong to the library, the sign-in to the
    /// settings, where the account lives.
    fn nav_index(&self) -> usize {
        let route = match self.route {
            Route::Work(_) | Route::Reader(_) => Route::Library,
            Route::Login => Route::Settings,
            r => r,
        };
        NAV.iter().position(|e| e.3 == route).unwrap_or(0)
    }

    /// The pill behind the current entry. It slides from the last one
    /// with the prototype's 180 ms easing; with reduced motion GPUI draws
    /// it where it ends.
    fn pill_element(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let to = self.nav_index();
        if to != self.pill.to {
            self.pill = Pill {
                from: self.pill.to,
                to,
                moves: self.pill.moves + 1,
            };
        }
        let Pill { from, to, moves } = self.pill;
        let step = NAV_ENTRY + NAV_GAP;
        let top = move |i: usize| {
            #[allow(clippy::cast_precision_loss)] // A handful of entries.
            let i = i as f32;
            step * i
        };
        div()
            .debug_selector(|| "nav-pill".into())
            .absolute()
            .left_0()
            .right_0()
            .h(NAV_ENTRY)
            .rounded(Theme::get(cx).radii.md)
            .bg(Theme::get(cx).colors.surface_raised)
            .top(top(to))
            .with_animation(
                ("nav-pill", moves),
                Animation::new(NAV_SLIDE).with_easing(ease_t),
                move |d, t| d.top(top(from) + (top(to) - top(from)) * t),
            )
            .into_any_element()
    }

    fn nav_entry(
        &self,
        id: &'static str,
        label: SharedString,
        glyph: Icon,
        route: Route,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let on = NAV[self.nav_index()].3 == route;
        let hovered = self.nav_hover == Some(route);
        let glyph = icon(
            glyph,
            18.0,
            if on {
                c.accent
            } else if hovered {
                c.text
            } else {
                c.text_muted
            },
        );
        // The icon grows a little under the pointer, on a spring as in
        // the prototype; GPUI skips it with reduced motion.
        let glyph = if hovered {
            glyph
                .with_animation(
                    (id, 1_usize),
                    Animation::new(HOVER_GROW).with_easing(ease_out_back),
                    |s, t| s.with_transformation(Transformation::scale(size(grow(t), grow(t)))),
                )
                .into_any_element()
        } else {
            glyph.into_any_element()
        };
        div()
            .id(id)
            .debug_selector(|| id.to_owned())
            .h(NAV_ENTRY)
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .when(narrow, Styled::justify_center)
            .gap(theme.spacing.md)
            .rounded(theme.radii.md)
            .text_size(theme.text.body)
            .when(on, |d| {
                d.text_color(c.text).font_weight(FontWeight::SEMIBOLD)
            })
            .when(!on, move |d| {
                d.text_color(c.text_muted)
                    .hover(move |s| s.text_color(c.text))
            })
            .cursor_pointer()
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                let next = if *over {
                    Some(route)
                } else if this.nav_hover == Some(route) {
                    None
                } else {
                    this.nav_hover
                };
                if next != this.nav_hover {
                    this.nav_hover = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
            .when(narrow, |d| d.tooltip(activity::tooltip(label.clone())))
            .child(glyph)
            .when(!narrow, |d| d.child(label))
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        self.draw(window, cx)
    }
}
