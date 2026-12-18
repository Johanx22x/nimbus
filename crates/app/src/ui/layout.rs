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
    App, ContainerQuery, Div, IntoElement, ParentElement, Pixels, Size, Styled, Window,
    container_query, div, px,
};

use crate::theme::Theme;

/// The minimum window size. Below about 840 px the fixed sidebar (232)
/// and the library's list column (230) leave room for one cover beside
/// the lists, and Home's week under 90 px a day; 880 keeps two covers and
/// some slack. Below 600 px a work page's 280 px banner and its cover
/// leave no room for the chapters.
pub const MIN_WINDOW: (f32, f32) = (880.0, 600.0);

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
    /// between them, at least one, stretched to fill the row exactly.
    #[must_use]
    pub fn fit(width: Pixels, min: Pixels, gap: Pixels) -> Self {
        let width = width.max(min);
        let cols = ((width + gap) / (min + gap)).floor().max(1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = cols as usize;
        let card = (width - gap * (cols - 1.0)) / cols;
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
    fn a_grid_has_one_column_at_least() {
        let g = Grid::fit(px(40.0), px(150.0), px(18.0));
        assert_eq!(g.cols, 1);
        assert_eq!(g.card, px(150.0));
        assert_eq!(g.rows(0), 0);
        assert_eq!(g.rows(1), 1);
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
