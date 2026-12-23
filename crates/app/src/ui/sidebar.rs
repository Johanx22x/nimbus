// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sidebar: brand, search, the screens and the activity indicator.
//!
//! The user folds it to a 68 px rail of icons with the button beside the
//! brand or Ctrl B ([`ToggleSidebar`]), and the choice is kept in the
//! settings. Under [`NARROW_BELOW`] it is the rail whatever the choice.
//!
//! It is its own view so that hovering an entry redraws only the
//! sidebar; the root caches the screen beside it.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt as _, App, Context, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Transformation, Window, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px, size,
};

use super::{
    Navigate,
    activity::{self, ActivityIndicator},
    focusable,
    icons::{Icon, icon},
};
use crate::{
    i18n::Translate,
    nav::Route,
    prefs::Prefs,
    theme::{self, Theme},
};

gpui::actions!(
    sidebar,
    [
        /// Fold the sidebar to its rail of icons, or open it again.
        ToggleSidebar,
    ]
);

/// Below this window width the sidebar keeps only its icons, as the
/// prototype's does under 820 px. The window's minimum is wider today, so
/// only the user's choice folds it; the rule stays for smaller minimums.
pub const NARROW_BELOW: Pixels = px(820.0);
/// The sidebar's width when it keeps only its icons.
pub const NARROW_SIDEBAR: Pixels = px(68.0);
const NAV_ENTRY: Pixels = px(44.0);
const NAV_GAP: Pixels = px(2.0);
/// An entry, the search button and the toggle in the rail.
const RAIL_ITEM: Pixels = px(44.0);
/// The prototype's icon hover.
const HOVER_GROW: Duration = Duration::from_millis(240);

/// The sidebar's screens: id, label, icon and route. The account lives in
/// Settings, so it has no entry of its own, and so do the feeds.
const NAV: [(&str, &str, Icon, Route); 6] = [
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
        "nav-downloads",
        "nav-downloads",
        Icon::Download,
        Route::Downloads,
    ),
    (
        "nav-settings",
        "nav-settings",
        Icon::Settings,
        Route::Settings,
    ),
];

/// Whether the window is too narrow for the full sidebar, whatever the
/// user chose.
#[must_use]
pub fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < NARROW_BELOW
}

/// The full sidebar's width in a window `window` wide: the theme's, or
/// the icons alone under [`NARROW_BELOW`]. The widest the sidebar can be
/// there, for room that must hold whatever the user chose.
#[must_use]
pub fn width_at(window: Pixels, theme: &Theme) -> Pixels {
    if window < NARROW_BELOW {
        NARROW_SIDEBAR
    } else {
        theme.layout.sidebar
    }
}

/// The hovered icon's scale at `t` of its growth.
fn grow(t: f32) -> f32 {
    1.0 + 0.12 * t
}

/// How long the sidebar waits after a fold before it saves the choice:
/// past the slide, so the write and the redraw of what follows the
/// settings stay out of its frames, and quick folds save once.
pub const SAVE_AFTER: Duration = Duration::from_millis(500);

/// The last fold or unfold: the width it slides from, and how many there
/// were, which keys the animation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Slide {
    from: Pixels,
    moves: usize,
    /// When it started, on the executor's clock the animation runs on.
    at: std::time::Instant,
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
    /// Downloads on their way, as the root last said: the Downloads
    /// entry's badge.
    active_downloads: usize,
    activity: Entity<ActivityIndicator>,
    pill: Pill,
    /// The entry under the pointer.
    nav_hover: Option<Route>,
    /// Folded to the rail, as the user chose.
    collapsed: bool,
    /// The last fold or unfold, `None` before the first.
    slide: Option<Slide>,
    /// The fold button's focus. Its own handle, so focus stays on it when
    /// it moves from beside the brand to under the logo.
    toggle_focus: FocusHandle,
    /// The pointer is over the fold button: its icon brightens.
    toggle_hovered: bool,
    /// Saves the choice once the folding stops ([`SAVE_AFTER`]); `None`
    /// once saved.
    save: Option<gpui::Task<()>>,
    /// Notifies once the slide is over, for what sits beside the edge
    /// ([`Self::shown_width`]).
    settle: Option<gpui::Task<()>>,
    /// The width GPUI last drew, mid-slide included: a fold during a
    /// slide starts from it. The animation times itself on the executor's
    /// clock, so this is read from what it drew, not worked out again.
    drawn: Rc<Cell<Pixels>>,
    /// How many times the sidebar was drawn, for tests.
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl EventEmitter<Navigate> for Sidebar {}
impl EventEmitter<OpenPalette> for Sidebar {}

impl Sidebar {
    /// A sidebar around `activity`, on Home, folded as the settings say.
    #[must_use]
    pub fn new(activity: Entity<ActivityIndicator>, cx: &mut Context<Self>) -> Self {
        // A fold saved late must not be lost: on quit, or when the window
        // closes and drops the sidebar, it is saved at once.
        cx.on_app_quit(|this, cx| {
            this.save_now(cx);
            async {}
        })
        .detach();
        cx.on_release(Self::save_now).detach();
        Self {
            route: Route::Home,
            active_downloads: 0,
            activity,
            pill: Pill::default(),
            nav_hover: None,
            collapsed: Prefs::settings(cx).sidebar.collapsed,
            slide: None,
            settle: None,
            toggle_focus: cx.focus_handle().tab_stop(true).tab_index(0),
            toggle_hovered: false,
            save: None,
            drawn: Rc::new(Cell::new(px(0.0))),
            #[cfg(test)]
            renders: 0,
        }
    }

    /// The screen now on top. The root calls it as it draws, so the
    /// sidebar, drawn after it, follows in the same frame.
    pub fn set_route(&mut self, route: Route) {
        self.route = route;
    }

    /// How many downloads are on their way, for the Downloads entry's
    /// badge. The root calls it as it draws, as [`Self::set_route`].
    pub fn set_active_downloads(&mut self, count: usize) {
        self.active_downloads = count;
    }

    /// The Downloads entry's badge, as drawn.
    #[must_use]
    pub fn active_downloads(&self) -> usize {
        self.active_downloads
    }

    /// Whether the user folded the sidebar.
    #[must_use]
    pub fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    /// Whether the sidebar is the rail of icons in `window`: folded, or
    /// in a window too narrow for more.
    #[must_use]
    pub fn is_rail(&self, window: &Window) -> bool {
        self.collapsed || is_narrow(window)
    }

    /// The sidebar's width in `window` once it has settled.
    #[must_use]
    pub fn width(&self, window: &Window, theme: &Theme) -> Pixels {
        if self.is_rail(window) {
            NARROW_SIDEBAR
        } else {
            theme.layout.sidebar
        }
    }

    /// The widest the sidebar is on screen now: mid-slide, the edge GPUI
    /// last drew or the width it slides to, whichever is wider, so what
    /// sits beside it never goes under it while it folds or opens; else
    /// [`Self::width`].
    #[must_use]
    pub fn shown_width(&self, window: &Window, cx: &App) -> Pixels {
        let theme = Theme::get(cx);
        let settled = self.width(window, theme);
        match self.slide {
            Some(s)
                if cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(s.at)
                    < theme.motion.fast =>
            {
                settled.max(self.drawn.get())
            }
            _ => settled,
        }
    }

    /// Folds the sidebar to its rail or opens it again, and remembers the
    /// choice. A window too narrow for the full sidebar keeps the rail, so
    /// there it does nothing.
    pub fn toggle(&mut self, window: &Window, cx: &mut Context<Self>) {
        if is_narrow(window) {
            return;
        }
        let from = if self.slide.is_some() {
            // Where the edge is now, mid-slide or settled.
            self.drawn.get()
        } else {
            self.width(window, Theme::get(cx))
        };
        self.collapsed = !self.collapsed;
        self.slide = Some(Slide {
            from,
            moves: self.slide.map_or(0, |s| s.moves) + 1,
            at: cx.background_executor().now(),
        });
        // The button moves away from under the pointer.
        self.toggle_hovered = false;
        let fast = Theme::get(cx).motion.fast;
        self.settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(fast).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
        // Saving changes the settings global, and what observes it (Home)
        // redraws: wait until the folding stops, then save once.
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| this.save_now(cx));
        }));
        cx.notify();
    }

    /// Saves a fold that waits to be saved.
    fn save_now(&mut self, cx: &mut App) {
        if self.save.take().is_some() {
            let collapsed = self.collapsed;
            Prefs::record(cx, |s| s.sidebar.collapsed = collapsed);
        }
    }

    /// The whole sidebar. Its width slides on its own track, under
    /// content drawn at the width it ends at: folding shows the rail at
    /// once while the edge closes in, unfolding uncovers the full sidebar
    /// as the edge opens. Nothing wraps on the way; the edge clips.
    fn draw(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let rail = self.is_rail(window);
        let forced = is_narrow(window);
        self.activity.update(cx, |a, _| a.set_narrow(rail));
        let width = self.width(window, &theme);
        let pill = self.pill_element(cx);
        let entries: Vec<_> = NAV
            .iter()
            .map(|&(id, label, icon, route)| {
                self.nav_entry(id, cx.t(label), icon, route, rail, cx)
                    .into_any_element()
            })
            .collect();
        // The right border comes on top of the track.
        let border = px(1.0);
        let track = div().h_full().w(width - border);
        // With reduced motion GPUI draws where it ends.
        let track = match self.slide {
            Some(Slide { from, moves, .. }) => {
                let drawn = Rc::clone(&self.drawn);
                track
                    .with_animation(
                        ("sidebar-slide", moves),
                        Animation::new(theme.motion.fast).with_easing(theme::ease_out),
                        move |d, t| {
                            let w = from + (width - from) * t;
                            drawn.set(w);
                            d.w(w - border)
                        },
                    )
                    .into_any_element()
            }
            None => track.into_any_element(),
        };
        let content = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(width - border)
            .flex()
            .flex_col()
            .when(rail, Styled::items_center)
            .px(if rail { px(10.0) } else { px(14.0) })
            .pt(px(22.0))
            .pb(px(14.0))
            .child(self.brand(rail, cx))
            .when(rail && !forced, |d| d.child(self.toggle_button(true, cx)))
            .child(Self::search_button(rail, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(NAV_GAP)
                    .map(|d| if rail { d.w(RAIL_ITEM) } else { d.w_full() })
                    .child(pill)
                    .children(entries),
            )
            .child(div().flex_1().min_h(theme.spacing.md))
            .child(self.activity.clone());
        div()
            .id("sidebar")
            .debug_selector(|| "sidebar".into())
            .relative()
            .flex_none()
            .h_full()
            .flex()
            .overflow_hidden()
            .border_r_1()
            .border_color(c.border)
            .bg(c.sidebar)
            .child(track)
            .child(content)
            .into_any_element()
    }

    /// The logo and the name; in the full sidebar the fold button sits
    /// at the right.
    fn brand(&self, rail: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let c = Theme::get(cx).colors;
        div()
            .h(px(40.0))
            .mb(px(18.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .when(!rail, |d| d.w_full().pl(px(12.0)).pr(px(6.0)))
            .text_size(px(20.0))
            .font_weight(FontWeight::EXTRA_BOLD)
            .child(
                div()
                    .size(px(26.0))
                    .flex_none()
                    .rounded(px(8.0))
                    .bg(linear_gradient(
                        135.0,
                        linear_color_stop(c.accent_hover, 0.0),
                        linear_color_stop(gpui::rgb(0x00e0_862b), 1.0),
                    )),
            )
            .when(!rail, |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(domain::product::NAME),
                )
                .child(self.toggle_button(false, cx))
            })
            .into_any_element()
    }

    /// The fold button: a quiet icon, grey until hovered. Beside the brand
    /// it folds the sidebar; in the rail, under the logo, it opens it.
    fn toggle_button(&self, rail: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let (glyph, label) = if rail {
            (Icon::SidebarExpand, cx.t("sidebar-expand"))
        } else {
            (Icon::SidebarCollapse, cx.t("sidebar-collapse"))
        };
        let keys = cx.t("sidebar-toggle-keys");
        let ring = super::focus_ring(theme);
        div()
            .id("sidebar-toggle")
            .debug_selector(|| "sidebar-toggle".into())
            .track_focus(&self.toggle_focus)
            .focus_visible(move |s| s.shadow(ring))
            .map(|d| {
                if rail {
                    d.w(RAIL_ITEM)
                        .h(px(36.0))
                        .mb(px(10.0))
                        .rounded(theme.radii.md)
                } else {
                    d.size(px(32.0)).rounded(px(8.0))
                }
            })
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .hover(move |s| s.bg(c.surface_raised))
            .cursor_pointer()
            // Without a role GPUI exposes no node, so no name either.
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(!rail)
            .aria_keyshortcuts(keys.clone())
            .tooltip(activity::tooltip(format!("{label} · {keys}").into()))
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if this.toggle_hovered != *over {
                    this.toggle_hovered = *over;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx)))
            .child(icon(
                glyph,
                18.0,
                if self.toggle_hovered {
                    c.text
                } else {
                    c.text_muted
                },
            ))
            .into_any_element()
    }

    /// "Search", with its shortcut: opens the palette.
    fn search_button(rail: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let name = cx.t("nav-search");
        let keys = cx.t("nav-search-keys");
        let button = div()
            .id("nav-search")
            .debug_selector(|| "nav-search".into())
            .h(px(40.0))
            .mb(px(14.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .rounded(theme.radii.md)
            .border_1()
            .border_color(c.border)
            .bg(c.surface)
            .text_size(px(13.0))
            .text_color(c.text_muted)
            .hover(move |s| s.border_color(c.border_strong).text_color(c.text_sub))
            .cursor_pointer()
            .role(gpui::Role::Button)
            .aria_label(name.clone())
            .aria_keyshortcuts(keys.clone())
            .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenPalette)))
            .child(icon(Icon::Search, 15.0, c.text_muted))
            .map(|d| {
                if rail {
                    d.w(RAIL_ITEM)
                        .justify_center()
                        .tooltip(activity::tooltip(format!("{name} · {keys}").into()))
                } else {
                    d.w_full()
                        .px(theme.spacing.md)
                        .child(div().flex_1().whitespace_nowrap().child(name))
                        .child(
                            div()
                                .px(px(5.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(c.border_strong)
                                .text_size(px(11.0))
                                .whitespace_nowrap()
                                .child(keys),
                        )
                }
            });
        focusable(button, &theme).into_any_element()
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
        let theme = Theme::get(cx);
        div()
            .debug_selector(|| "nav-pill".into())
            .absolute()
            .left_0()
            .right_0()
            .h(NAV_ENTRY)
            .rounded(theme.radii.md)
            .bg(theme.colors.surface_raised)
            .top(top(to))
            .with_animation(
                ("nav-pill", moves),
                Animation::new(theme.motion.fast).with_easing(theme::ease_out),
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
        rail: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let on = NAV[self.nav_index()].3 == route;
        let hovered = self.nav_hover == Some(route);
        let badge = (route == Route::Downloads && self.active_downloads > 0 && !rail).then(|| {
            div()
                .debug_selector(|| "nav-downloads-badge".into())
                .min_w(px(20.0))
                .h(px(20.0))
                .px(px(6.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(10.0))
                .bg(c.surface_raised)
                .text_color(c.text_sub)
                .text_size(px(11.5))
                .font_weight(FontWeight::BOLD)
                .child(SharedString::from(self.active_downloads.to_string()))
        });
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
                    Animation::new(HOVER_GROW).with_easing(theme::spring),
                    |s, t| s.with_transformation(Transformation::scale(size(grow(t), grow(t)))),
                )
                .into_any_element()
        } else {
            glyph.into_any_element()
        };
        let entry = div()
            .id(id)
            .debug_selector(|| id.to_owned())
            .h(NAV_ENTRY)
            .flex()
            .items_center()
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
            // A link to a screen; the one on screen is the selected one.
            .role(gpui::Role::Link)
            .aria_label(label.clone())
            .aria_selected(on)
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
            .child(glyph)
            .map(|d| {
                if rail {
                    d.justify_center().tooltip(activity::tooltip(label))
                } else {
                    d.px(theme.spacing.md)
                        .child(div().flex_1().whitespace_nowrap().child(label))
                        .children(badge)
                }
            });
        focusable(entry, theme)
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

#[cfg(test)]
mod tests;
