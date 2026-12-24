// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The mini player (M4, ADR 0037): video in the window, shrunk to a
//! floating box at the bottom right of the content column, so the user
//! can browse while it plays.
//!
//! - It starts from the Now playing bar's button, or when another page is
//!   asked for while the video fills the column. Clicking the video, or
//!   Expand, gives the column back to the video; Close stops playing.
//! - In the box the subsurface is stacked above GPUI's surface
//!   (`VideoSurface::place_stacked` with `Stack::Above`): the video
//!   covers the page where it sits, so there is no hole and the window
//!   stays opaque. GPUI cannot cut a hole through what a page painted, so
//!   below it the page would cover the video.
//! - The stacking goes out in the same batch as the box's geometry,
//!   through the sync hold, and the compositor applies both with GPUI's
//!   commit of the first frame without the full view's hole.
//! - GPUI draws the box's card: black under the video, a shadow, and the
//!   buttons in a strip under the video, never over it. The subsurface
//!   takes no input, so a click on the video reaches GPUI's card.
//! - Under [`STRIP_BELOW`] window pixels it is a strip as wide as the
//!   column, just above the bar.
//! - Above GPUI, the video would cover any overlay that reaches the box:
//!   a modal or the palette, the bar's menus, a tooltip. Each tells the
//!   box where it is as it is laid out ([`over_video`]); the box decides
//!   while it paints, after every overlay of the frame is laid out, and
//!   unmaps the video while one meets it. Its black card shows there and
//!   the overlay draws over it.

use std::rc::Rc;

use gpui::{
    App, Bounds, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, point,
    prelude::FluentBuilder as _, px,
};

use super::icons::{Icon, icon_button};
use crate::i18n::Translate as _;
use crate::theme::Theme;

/// The box's width, logical px, when the column has room for it.
pub const WIDTH: f32 = 360.0;
/// The narrowest the box gets before the column is too narrow for it.
pub const MIN_WIDTH: f32 = 240.0;
/// Under this window width, the box is a strip as wide as the column.
pub const STRIP_BELOW: f32 = 600.0;
/// The space between the box and the column's edge and the bar.
pub const MARGIN: f32 = 16.0;
/// The strip of buttons under the video, logical px.
pub const CONTROLS: f32 = 44.0;
/// The most of the window's height the box or the strip may take, so a
/// short window still shows the page.
pub const MAX_HEIGHT_SHARE: f32 = 0.4;
/// The box's buttons, a side.
const BUTTON: f32 = 32.0;

/// How the video shows while it plays in the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// In the whole content column.
    #[default]
    Full,
    /// In the box, over the bar.
    Mini,
}

/// The mini player's state: the mode, kept while a video plays in the
/// window. The root owns one.
#[derive(Debug, Default)]
pub struct MiniPlayer {
    mode: Mode,
}

impl MiniPlayer {
    /// The mode while a video plays in the window.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The bar's button: to the box, or back to the full view.
    pub fn toggle(&mut self) {
        self.mode = match self.mode {
            Mode::Full => Mode::Mini,
            Mode::Mini => Mode::Full,
        };
    }

    /// The box, or its Expand button, was clicked.
    pub fn expand(&mut self) {
        self.mode = Mode::Full;
    }

    /// Another page was asked for while the video plays in the window: the
    /// video goes to the box, so the page shows.
    pub fn navigated(&mut self) {
        self.mode = Mode::Mini;
    }

    /// No video plays in the window any more: the next one fills the
    /// column again.
    pub fn ended(&mut self) {
        self.mode = Mode::Full;
    }
}

/// The box's size and how it sits, logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// A strip as wide as the column, not a box in its corner.
    pub strip: bool,
    /// The box's width; for a strip, the column's.
    pub width: f32,
    /// The video's height; the buttons' strip, [`CONTROLS`], is under it.
    pub height: f32,
    /// The space between the box and the column's right edge and the bar.
    pub margin: f32,
}

/// Where the box goes in a content column `column` wide, in a window
/// `window_width` × `window_height`. The box keeps [`WIDTH`] at 16:9
/// while the column has room for it and its margins; narrower, it
/// shrinks to fit, down to [`MIN_WIDTH`]. It is never taller than
/// [`MAX_HEIGHT_SHARE`] of the window. Under [`STRIP_BELOW`], a strip.
#[must_use]
pub fn placement(column: f32, window_width: f32, window_height: f32) -> Placement {
    let column = column.max(0.0).floor();
    let tallest = (window_height * MAX_HEIGHT_SHARE).max(0.0);
    if window_width < STRIP_BELOW {
        return Placement {
            strip: true,
            width: column,
            height: (column * 9.0 / 16.0).min(tallest).floor(),
            margin: 0.0,
        };
    }
    let room = (column - 2.0 * MARGIN).max(0.0);
    let width = WIDTH
        .min(room)
        .min(tallest * 16.0 / 9.0)
        .max(MIN_WIDTH.min(room))
        .floor();
    Placement {
        strip: false,
        width,
        height: (width * 9.0 / 16.0).floor(),
        margin: MARGIN,
    }
}

/// What one of the box's buttons does.
pub type Action = Rc<dyn Fn(&mut Window, &mut App)>;

/// What the box's buttons do.
#[derive(Clone)]
pub struct Actions {
    /// The box or Expand: back to the full view.
    pub expand: Action,
    /// Close: stop playing.
    pub close: Action,
    /// Play or pause.
    pub toggle_pause: Action,
}

/// The box, to put in the content column's area above the bar, which
/// must be `relative`: floating at its bottom right, or for a strip along
/// its foot. The video is stacked above GPUI's surface over the box's top
/// part; the buttons are in a strip under it.
#[must_use]
pub fn card(
    at: Placement,
    surface: crate::in_window::Surface,
    paused: bool,
    actions: Actions,
    cx: &App,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let Actions {
        expand,
        close,
        toggle_pause,
    } = actions;
    let button = |id: &'static str, glyph, label: SharedString| {
        icon_button(id, glyph, label, BUTTON, cx).debug_selector(move || id.into())
    };
    let play = button(
        "mini-player-play",
        if paused { Icon::Play } else { Icon::Pause },
        if paused {
            cx.t("now-playing-play")
        } else {
            cx.t("now-playing-pause")
        },
    )
    .on_click(move |_, window, cx| toggle_pause(window, cx));
    let expand_click = expand.clone();
    let grow = button(
        "mini-player-expand",
        Icon::Maximize,
        cx.t("mini-player-expand"),
    )
    .on_click(move |_, window, cx| expand_click(window, cx));
    let stop = button("mini-player-close", Icon::Close, cx.t("mini-player-close"))
        .on_click(move |_, window, cx| close(window, cx));
    let controls = div()
        .debug_selector(|| "mini-player-controls".into())
        .h(px(CONTROLS))
        .flex_none()
        .px(theme.spacing.xs)
        .flex()
        .items_center()
        .justify_between()
        .child(play)
        .child(div().flex().gap(theme.spacing.xs).child(grow).child(stop));
    let video_box = div()
        .id("mini-player")
        .debug_selector(|| "mini-player".into())
        .flex_none()
        .w_full()
        .h(px(at.height))
        .cursor_pointer()
        .role(gpui::Role::Button)
        .aria_label(cx.t("mini-player-expand"))
        .on_click(move |_, window, cx| expand(window, cx))
        .child(mini_video(surface));
    div()
        .id("mini-player-card")
        .debug_selector(|| "mini-player-card".into())
        .absolute()
        .bottom(px(at.margin))
        .map(|d| {
            if at.strip {
                d.left_0().right_0()
            } else {
                d.right(px(at.margin))
                    .w(px(at.width))
                    .rounded_b(theme.radii.lg)
                    .shadow(theme.shadows.control.clone())
            }
        })
        .flex()
        .flex_col()
        .bg(theme.colors.surface_raised)
        // Clicks and the pointer stop here: the page under the box is
        // covered.
        .occlude()
        .child(video_box)
        .child(controls)
}

/// The overlays laid out this frame that the video in the box must not
/// cover, in window pixels.
#[derive(Default)]
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "read only by the video in the box, Linux only")
)]
struct Overlays(Vec<Bounds<Pixels>>, AskedAgain);

/// A frame was asked for because of [`Covered::ModalBefore`], and none
/// since without it.
#[derive(Default)]
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "read only by the video in the box, Linux only")
)]
struct AskedAgain(bool);

impl gpui::Global for Overlays {}

/// A new frame: no overlay yet. The root calls it as it renders, before
/// anything is laid out.
pub fn new_frame(cx: &mut App) {
    cx.default_global::<Overlays>().0.clear();
}

/// Says, as it is laid out, that its parent is an overlay the mini
/// player's video must not cover. The parent must be `relative`; this
/// fills it and draws nothing.
#[must_use]
pub fn over_video() -> impl IntoElement {
    canvas(
        |bounds, _, cx| cx.default_global::<Overlays>().0.push(bounds),
        |_, (), _, _| {},
    )
    .absolute()
    .inset_0()
}

/// As [`over_video`], for an overlay whose backdrop covers the window: a
/// modal, the palette.
#[must_use]
pub fn over_video_whole_window() -> impl IntoElement {
    canvas(
        |_, window, cx| {
            let whole = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
            cx.default_global::<Overlays>().0.push(whole);
        },
        |_, (), _, _| {},
    )
    .absolute()
}

/// Why the video in `rect` is not shown this frame, if it is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Covered {
    /// An overlay laid out this frame meets the box.
    Overlay,
    /// Only a modal drawn in the frame before this one: a modal in a
    /// cached page, whose layout this frame reused. Once it closes,
    /// another frame is needed to show the video again.
    ModalBefore,
}

/// Whether the video in `rect` would cover an overlay this frame.
#[must_use]
pub fn covered(rect: Bounds<Pixels>, window: &Window, cx: &App) -> Option<Covered> {
    let meets = |o: &Bounds<Pixels>| {
        let common = o.intersect(&rect);
        common.size.width > px(0.0) && common.size.height > px(0.0)
    };
    if cx
        .try_global::<Overlays>()
        .is_some_and(|o| o.0.iter().any(meets))
    {
        Some(Covered::Overlay)
    } else if super::modal_rendered(window, cx) {
        Some(Covered::ModalBefore)
    } else {
        None
    }
}

/// The video in the box, filling its parent: GPUI paints it black, and
/// the subsurface above GPUI's surface covers it. Each frame it is drawn
/// it places the subsurface there and tells the watchdog GPUI draws, as
/// the full view's area does. It does so while it paints, when every
/// overlay of the frame, deferred menus and the tooltip included, has
/// been laid out, and still before GPUI commits the frame. While an
/// overlay meets the box, the video is unmapped through the same path
/// (`place` at an empty rectangle).
#[cfg(target_os = "linux")]
fn mini_video(surface: video::VideoSurface) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            window.paint_quad(gpui::fill(bounds, gpui::black()));
            surface.painted();
            let scale = window.scale_factor();
            let why = covered(bounds, window, cx);
            match why {
                None => {
                    let fitted = video::fit(super::video_area::whole_pixels(bounds));
                    surface.place_stacked(fitted, video::Stack::Above, scale);
                }
                Some(_) => surface.place(video::Rect::default(), scale),
            }
            // A modal of the frame before only, which may be one no longer
            // drawn: one more frame tells, since nothing else may draw.
            // Once, so a modal in a cached page that stays open does not
            // keep GPUI drawing.
            let again = why == Some(Covered::ModalBefore);
            let asked = &mut cx.default_global::<Overlays>().1.0;
            if again && !*asked {
                window.request_animation_frame();
            }
            *asked = again;
        },
    )
    .size_full()
}

/// No video in the window here (`crate::in_window`).
#[cfg(not(target_os = "linux"))]
#[expect(
    clippy::needless_pass_by_value,
    reason = "the Linux one's signature; no value ever reaches it"
)]
fn mini_video(surface: crate::in_window::Surface) -> gpui::Div {
    match surface {}
}

// The box shows video in the window: Linux only (`crate::in_window`).
#[cfg(all(test, target_os = "linux"))]
mod tests;
