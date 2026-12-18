// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The content box every screen sits in, and the cover grid inside it.
//!
//! The prototype's screens are `max-width: 1500px; margin: 0 auto;
//! padding: 26px clamp(16px, 3vw, 40px) 60px`. GPUI has no media queries
//! and no `auto-fill` grid, so the sizes are worked out here, from the
//! width the screen really gets. That width is measured where it is laid
//! out ([`measured`]), not taken from the window: the sidebar, the
//! library's list column and a docked reader all take their share first.

use gpui::{
    App, ContainerQuery, Div, FocusHandle, IntoElement, KeyDownEvent, ParentElement, Pixels,
    ScrollStrategy, Size, Styled, UniformListScrollHandle, Window, container_query, div, px,
};

use crate::theme::Theme;

/// The minimum window size. Below about 840 px the fixed sidebar (232)
/// and the library's list column (230) leave room for one cover beside
/// the lists, and Home's week under 90 px a day; 880 keeps two covers and
/// some slack. Below 600 px a work page's 280 px banner and its cover
/// leave no room for the chapters.
pub const MIN_WINDOW: (f32, f32) = (880.0, 600.0);

/// The least a screen beside the docked reader is left of the window: the
/// full sidebar, the widest page padding on both sides and one card of
/// the widest grid minimum (Discover's 160 px). A test checks it against
/// the theme. The reader's dock is held to leave [`main_min`], which is
/// this in a window wide enough for the full sidebar.
pub const MAIN_MIN: f32 = 232.0 + SCREEN_MIN;

/// [`MAIN_MIN`] less the sidebar: the padding and the one card.
const SCREEN_MIN: f32 = 2.0 * 40.0 + 160.0;

/// The least a screen beside the docked reader is left of a window
/// `window` wide: [`MAIN_MIN`], with the sidebar's icons alone in place
/// of the full sidebar in a window that narrow
/// ([`sidebar::width_at`](super::sidebar::width_at)).
#[must_use]
pub fn main_min(window: f32) -> f32 {
    if window < super::sidebar::NARROW_BELOW.as_f32() {
        super::sidebar::NARROW_SIDEBAR.as_f32() + SCREEN_MIN
    } else {
        MAIN_MIN
    }
}

/// The box a screen's content goes in: centred, at most
/// [`Layout::page_max`](crate::theme::Layout::page_max) wide, with side
/// padding that grows with the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContentBox {
    /// The width of the content, padding taken off.
    pub width: Pixels,
    /// The padding on each side, outside the content.
    pub pad: Pixels,
}

impl ContentBox {
    /// The box for an area `area` wide in a window `window` wide. The
    /// padding follows the window, as the prototype's `3vw` does, so it is
    /// the same on every screen whatever else shares the row.
    #[must_use]
    pub fn new(area: Pixels, window: Pixels, theme: &Theme) -> Self {
        let l = &theme.layout;
        let (lo, hi) = l.page_pad;
        let pad = (window * l.page_pad_share).clamp(lo, hi);
        let width = (area - pad * 2.0).clamp(px(0.0), l.page_max);
        Self { width, pad }
    }

    /// The box for an area `area` wide in the window being drawn.
    #[must_use]
    pub fn in_window(area: Pixels, window: &Window, theme: &Theme) -> Self {
        Self::new(area, window.viewport_size().width, theme)
    }
}

/// A full-width row that centres `child` in the page column: `child` gets
/// the content width, and the rest is padding. Use it for each band of a
/// screen (header, rows of a list) so a scrolling area can still span the
/// whole width.
pub fn page_row(cb: ContentBox, child: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex_none()
        .flex()
        .justify_center()
        .px(cb.pad)
        .child(div().w(cb.width).flex_none().child(child))
}

/// The page column for content that does not need its width in numbers:
/// full width, padded, `child` capped at the page width and centred.
pub fn page_column(window: &Window, theme: &Theme, child: impl IntoElement) -> Div {
    let viewport = window.viewport_size().width;
    let cb = ContentBox::new(viewport, viewport, theme);
    div()
        .w_full()
        .flex_none()
        .px(cb.pad)
        .flex()
        .justify_center()
        .child(
            div()
                .w_full()
                .max_w(theme.layout.page_max)
                .min_w_0()
                .child(child),
        )
}

/// Lays out `render` with the size its parent really gives it. It fills
/// the parent by default; size it with the [`Styled`] methods.
pub fn measured<E: IntoElement>(
    render: impl 'static + FnOnce(Size<Pixels>, &mut Window, &mut App) -> E,
) -> ContainerQuery {
    container_query(render)
}

/// A grid of equal cards across a width, as CSS
/// `repeat(auto-fill, minmax(min, 1fr))`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    /// Cards in a row.
    pub cols: usize,
    /// Width of one card.
    pub card: Pixels,
    /// Space between cards in a row.
    pub gap: Pixels,
}

impl Grid {
    /// As many cards of at least `min` as fit across `width` with `gap`
    /// between them, stretched to fill the row exactly. The row is never
    /// wider than `width`: when not even one card of `min` fits, there is
    /// one card, as wide as the room.
    #[must_use]
    pub fn fit(width: Pixels, min: Pixels, gap: Pixels) -> Self {
        let width = width.max(px(0.0));
        let cols = ((width + gap) / (min + gap)).floor().max(1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = cols as usize;
        let card = ((width - gap * (cols - 1.0)) / cols).max(px(0.0));
        Self { cols: n, card, gap }
    }

    /// The cover grid of the theme across `width`, with cards of at least
    /// `min`.
    #[must_use]
    pub fn covers(width: Pixels, min: Pixels, theme: &Theme) -> Self {
        Self::fit(width, min, theme.layout.grid_gap_x)
    }

    /// The height of a cover at the grid's card width: 2:3.
    #[must_use]
    pub fn cover_height(&self) -> Pixels {
        self.card * 1.5
    }

    /// Rows needed for `count` cards.
    #[must_use]
    pub fn rows(&self, count: usize) -> usize {
        count.div_ceil(self.cols)
    }

    /// The width of a full row.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // A handful of columns.
    pub fn row_width(&self) -> Pixels {
        let n = self.cols as f32;
        self.card * n + self.gap * (n - 1.0)
    }
}

/// Keyboard focus over a virtual grid of cards, `cols` to a row and one
/// row per item of a `uniform_list`. A list draws only the rows in view,
/// so a card's focus handle lives here, by the card's index, and not in
/// the element: the arrow keys can then move to a card that is not drawn
/// yet, and the list scrolls to show it.
#[derive(Default)]
pub struct CardFocus {
    /// By card index; made when a card is first drawn or reached.
    handles: Vec<Option<FocusHandle>>,
    /// The card that had focus when the grid was last drawn.
    shown: Option<usize>,
}

impl CardFocus {
    /// The focus handle of card `ix`, for the card to track.
    pub fn handle(&mut self, ix: usize, cx: &mut App) -> FocusHandle {
        if self.handles.len() <= ix {
            self.handles.resize(ix + 1, None);
        }
        self.handles[ix]
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    /// The card that has focus, if one does.
    #[must_use]
    pub fn focused(&self, window: &Window) -> Option<usize> {
        self.handles
            .iter()
            .position(|h| h.as_ref().is_some_and(|h| h.is_focused(window)))
    }

    /// The cards were put in a new order: `before` and `after` name the
    /// card at each index (a work's key), as they were and are now. Each
    /// handle moves with its card, so focus stays on the work and not on
    /// the place it had after a re-sort or a new filter, and the grid
    /// scrolls to it at the next frame. The handles of cards that left
    /// are dropped.
    pub fn remap<K: Eq + std::hash::Hash>(&mut self, before: &[K], after: &[K]) {
        let mut by_key: std::collections::HashMap<&K, FocusHandle> = before
            .iter()
            .zip(std::mem::take(&mut self.handles))
            .filter_map(|(k, h)| Some((k, h?)))
            .collect();
        self.handles = after.iter().map(|k| by_key.remove(k)).collect();
        while self.handles.last().is_some_and(Option::is_none) {
            self.handles.pop();
        }
        // The focused card may have moved out of view: the next frame
        // scrolls to it.
        self.shown = None;
    }

    /// Call where the grid is drawn, before the list: when focus came to a
    /// card since the last frame, by Tab or a click, scrolls it into view.
    pub fn follow(&mut self, cols: usize, scroll: &UniformListScrollHandle, window: &Window) {
        let now = self.focused(window);
        if let Some(ix) = now
            && now != self.shown
        {
            scroll.scroll_to_item(ix / cols.max(1), ScrollStrategy::Nearest);
        }
        self.shown = now;
    }

    /// Moves focus to the card the arrow, Home or End key of `event` points
    /// at, among `len` cards, and scrolls it into view. Returns whether the
    /// key was one of those and a card had focus.
    pub fn key_down(
        &mut self,
        event: &KeyDownEvent,
        cols: usize,
        len: usize,
        scroll: &UniformListScrollHandle,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(at) = self.focused(window) else {
            return false;
        };
        let k = &event.keystroke;
        if k.modifiers.modified() {
            return false;
        }
        let Some(to) = grid_step(at, &k.key, cols, len) else {
            return false;
        };
        let handle = self.handle(to, cx);
        scroll.scroll_to_item(to / cols.max(1), ScrollStrategy::Nearest);
        self.shown = Some(to);
        window.focus(&handle, cx);
        true
    }
}

/// The card a `key` moves to from card `at` in a grid of `len` cards,
/// `cols` to a row; `None` when the key does not move. A step past the
/// last row lands on the last card; one past the first row stays put.
#[must_use]
pub fn grid_step(at: usize, key: &str, cols: usize, len: usize) -> Option<usize> {
    let cols = cols.max(1);
    let last = len.checked_sub(1)?;
    let to = match key {
        "left" => at.checked_sub(1)?,
        "right" => (at + 1).min(last),
        "up" => at.checked_sub(cols)?,
        "down" if at / cols < last / cols => (at + cols).min(last),
        "down" => at,
        "home" => 0,
        "end" => last,
        _ => return None,
    };
    Some(to)
}

#[cfg(test)]
pub(crate) mod testing {
    use gpui::{AnyView, Context, IntoElement, ParentElement, Pixels, Render, Styled, Window, div};

    /// A screen between two fixed panels, as between the sidebar and the
    /// docked reader, for layout tests.
    pub(crate) struct Beside {
        pub(crate) left: Pixels,
        pub(crate) right: Pixels,
        pub(crate) screen: AnyView,
    }

    impl Render for Beside {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(div().flex_none().w(self.left).h_full())
                .child(div().flex_1().min_w_0().h_full().child(self.screen.clone()))
                .child(div().flex_none().w(self.right).h_full())
        }
    }

    /// The sidebar's and the dock's widths in a window `window` wide with
    /// the reader docked as wide as it can be dragged.
    pub(crate) fn docked(window: f32) -> (Pixels, Pixels) {
        let dock = crate::reader_view::clamp_dock(crate::reader_view::DOCK_MAX, window);
        let theme = crate::theme::Theme::shelf_dark("sans-serif".into());
        let sidebar = crate::ui::sidebar::width_at(gpui::px(window), &theme);
        (sidebar, gpui::px(dock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme::shelf_dark("sans-serif".into())
    }

    #[test]
    fn the_padding_follows_the_window_within_its_bounds() {
        let t = theme();
        assert_eq!(ContentBox::new(px(500.0), px(500.0), &t).pad, px(16.0));
        assert_eq!(ContentBox::new(px(900.0), px(1000.0), &t).pad, px(30.0));
        assert_eq!(ContentBox::new(px(2000.0), px(2560.0), &t).pad, px(40.0));
    }

    #[test]
    fn the_content_is_capped_and_the_rest_is_margin() {
        let t = theme();
        let wide = ContentBox::new(px(2328.0), px(2560.0), &t);
        assert_eq!(wide.width, px(1500.0));
        let narrow = ContentBox::new(px(648.0), px(880.0), &t);
        assert!((narrow.width - px(648.0 - 2.0 * 26.4)).abs() < px(0.01));
        assert_eq!(ContentBox::new(px(10.0), px(880.0), &t).width, px(0.0));
    }

    #[test]
    fn a_grid_fills_its_row_exactly() {
        for w in [300.0, 595.0, 1000.0, 1234.5, 1500.0] {
            let g = Grid::fit(px(w), px(150.0), px(18.0));
            assert!(g.card >= px(150.0), "{w}: {g:?}");
            assert!((g.row_width() - px(w)).abs() < px(0.01), "{w}: {g:?}");
            // One more column would not fit.
            #[allow(clippy::cast_precision_loss)]
            let more = px(150.0) * (g.cols as f32 + 1.0) + px(18.0) * g.cols as f32;
            assert!(more > px(w), "{w}: {g:?}");
        }
    }

    #[test]
    fn a_grid_has_one_column_at_least_and_never_overflows() {
        let g = Grid::fit(px(40.0), px(150.0), px(18.0));
        assert_eq!(g.cols, 1);
        assert_eq!(g.card, px(40.0), "the one card shrinks to the room");
        assert_eq!(Grid::fit(px(0.0), px(150.0), px(18.0)).card, px(0.0));
        for w in 0..400_u16 {
            let w = px(f32::from(w));
            assert!(Grid::fit(w, px(160.0), px(18.0)).row_width() <= w + px(0.01));
        }
        assert_eq!(g.rows(0), 0);
        assert_eq!(g.rows(1), 1);
    }

    #[test]
    fn the_arrows_step_through_the_grid() {
        // 10 cards, 4 to a row: 0..4, 4..8, 8..10.
        assert_eq!(grid_step(0, "right", 4, 10), Some(1));
        assert_eq!(
            grid_step(3, "right", 4, 10),
            Some(4),
            "wraps to the next row"
        );
        assert_eq!(grid_step(9, "right", 4, 10), Some(9));
        assert_eq!(grid_step(0, "left", 4, 10), None);
        assert_eq!(grid_step(4, "left", 4, 10), Some(3));
        assert_eq!(grid_step(1, "down", 4, 10), Some(5));
        assert_eq!(grid_step(6, "down", 4, 10), Some(9), "the short last row");
        assert_eq!(grid_step(9, "down", 4, 10), Some(9));
        assert_eq!(grid_step(5, "up", 4, 10), Some(1));
        assert_eq!(grid_step(2, "up", 4, 10), None);
        assert_eq!(grid_step(5, "home", 4, 10), Some(0));
        assert_eq!(grid_step(5, "end", 4, 10), Some(9));
        assert_eq!(grid_step(5, "a", 4, 10), None);
        assert_eq!(grid_step(0, "right", 4, 0), None);
    }

    #[test]
    fn the_room_beside_the_dock_holds_a_card() {
        let t = theme();
        let l = t.layout;
        assert_eq!(
            px(MAIN_MIN),
            l.sidebar + l.page_pad.1 * 2.0 + px(160.0),
            "keep MAIN_MIN in step with the theme"
        );
        // At the minimum window with the dock open as wide as it may be.
        let (w, _) = MIN_WINDOW;
        let dock = crate::reader_view::clamp_dock(crate::reader_view::DOCK_MAX, w);
        let area = px(w - dock) - l.sidebar;
        let cb = ContentBox::new(area, px(w), &t);
        assert!(cb.width >= px(160.0), "{cb:?}");
        let g = Grid::covers(cb.width, px(160.0), &t);
        assert!(g.card >= px(160.0) && g.row_width() <= cb.width + px(0.01));

        // Under the full sidebar's width the icons alone leave the room.
        for w in [400.0, 600.0, 819.0] {
            let dock = crate::reader_view::clamp_dock(crate::reader_view::DOCK_MAX, w);
            let area = px(w - dock) - crate::ui::sidebar::width_at(px(w), &t);
            let cb = ContentBox::new(area, px(w), &t);
            assert!(cb.width >= px(160.0) - px(0.01), "{w}: {cb:?}");
        }
        assert_eq!(main_min(820.0), MAIN_MIN);
    }

    #[test]
    fn the_minimum_window_holds_three_library_covers() {
        let t = theme();
        let (w, _) = MIN_WINDOW;
        let l = t.layout;
        let main = px(w) - l.sidebar;
        let cb = ContentBox::new(main, px(w), &t);
        let grid_w = cb.width - l.lists - t.spacing.xl;
        assert!(Grid::covers(grid_w, l.card_min, &t).cols >= 2);
        assert!(Grid::covers(cb.width, l.card_min, &t).cols >= 3);
    }
}
