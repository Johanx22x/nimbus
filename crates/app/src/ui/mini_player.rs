// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The mini player (M4, ADR 0037): video in the window, shrunk to a box
//! at the bottom right of the content column, so the user can browse
//! while it plays.
//!
//! - It starts from the Now playing bar's button, or when another page is
//!   asked for while the video fills the column. Clicking the box, or its
//!   Expand button, gives the column back to the video; Close stops
//!   playing.
//! - The box is the same video area as the full view
//!   (`super::video_area`), only smaller: the subsurface is placed at the
//!   box through `VideoSurface::place`, so a change of size goes through
//!   the sync hold, and GPUI cuts the one hole there.
//! - The box sits in a band of its own between the page and the bar,
//!   never over the page. GPUI cannot cut a hole through what a page has
//!   painted, so a page under the box would cover the video. ADR 0037
//!   says why the band and not a box over the page.
//! - Under [`STRIP_BELOW`] window pixels it is a strip as wide as the
//!   column.

use std::rc::Rc;

use gpui::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use super::icons::{Icon, icon_button};
use super::video_area::{Hole, video_area};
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
    /// The box's height.
    pub height: f32,
    /// The space around the box inside its band.
    pub margin: f32,
}

impl Placement {
    /// The height of the band the box sits in, between the page and the
    /// bar.
    #[must_use]
    pub fn band_height(&self) -> f32 {
        self.height + 2.0 * self.margin
    }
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

/// The band with the box in it, as wide as its parent and
/// [`Placement::band_height`] tall. Its buttons show while the pointer
/// is over the box.
#[must_use]
pub fn band(
    at: Placement,
    surface: video::VideoSurface,
    hole: Hole,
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
        icon_button(id, glyph, label, BUTTON, cx)
            .debug_selector(move || id.into())
            .bg(theme.colors.overlay_strong)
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
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        toggle_pause(window, cx);
    });
    let expand_click = expand.clone();
    let grow = button(
        "mini-player-expand",
        Icon::Maximize,
        cx.t("mini-player-expand"),
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        expand_click(window, cx);
    });
    let stop = button("mini-player-close", Icon::Close, cx.t("mini-player-close")).on_click(
        move |_, window, cx| {
            cx.stop_propagation();
            close(window, cx);
        },
    );
    let controls = div()
        .absolute()
        .inset_0()
        .p(theme.spacing.xs)
        .flex()
        .flex_col()
        .justify_between()
        // Shown while the pointer is over the box.
        .opacity(0.0)
        .group_hover("mini-player", |s| s.opacity(1.0))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(theme.spacing.xs)
                .child(grow)
                .child(stop),
        )
        .child(div().flex().justify_start().child(play));
    let video_box = div()
        .id("mini-player")
        .debug_selector(|| "mini-player".into())
        .group("mini-player")
        .relative()
        .flex_none()
        .h(px(at.height))
        .map(|d| {
            if at.strip {
                d.w_full()
            } else {
                d.w(px(at.width))
            }
        })
        // No background: the area paints its black around the hole, and
        // anything painted under the hole would cover the video.
        .cursor_pointer()
        .role(gpui::Role::Button)
        .aria_label(cx.t("mini-player-expand"))
        .on_click(move |_, window, cx| expand(window, cx))
        .child(video_area(surface, hole))
        .child(controls);
    div()
        .debug_selector(|| "mini-player-band".into())
        .flex_none()
        .w_full()
        .h(px(at.band_height()))
        .p(px(at.margin))
        .flex()
        .justify_end()
        .items_end()
        .child(video_box)
}

/// A live surface for the root's tests, standing in for the main
/// window's (`InWindowGlobal`), which needs a GPU.
#[cfg(test)]
pub(crate) struct TestSurface(pub video::VideoSurface);

#[cfg(test)]
impl gpui::Global for TestSurface {}

#[cfg(test)]
mod tests;
