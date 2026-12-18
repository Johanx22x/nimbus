// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The reader's geometry and paging rules, free of GPUI state so they can
//! be tested on their own: which pages a mode shows together, how a page
//! fits its stage, where the mini reader snaps and how wide the dock is.

use std::ops::Range;

/// How pages are laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// One page at a time.
    #[default]
    Single,
    /// Two pages side by side, with the cover alone first. Right to left
    /// unless the book says otherwise.
    Spread,
    /// Every page in one vertical strip, scrolled rather than turned.
    Webtoon,
}

/// How a page is scaled to its stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// As wide as the stage; taller pages scroll.
    Width,
    /// As tall as the stage.
    #[default]
    Height,
    /// One image pixel per logical pixel.
    Original,
}

/// Where the reader is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presentation {
    /// The whole screen area the host gives it.
    #[default]
    Full,
    /// A resizable side panel beside the rest of the app.
    Docked,
    /// A small floating card in a corner of the window.
    Mini,
}

/// The pages shown together when `page` is the current one, in reading
/// order. Spreads pair pages after the cover: `[0]`, `[1, 2]`, `[3, 4]`…
#[must_use]
pub fn view_at(mode: Mode, page: usize, count: usize) -> Range<usize> {
    let page = page.min(count.saturating_sub(1));
    match mode {
        Mode::Single | Mode::Webtoon => page..(page + 1).min(count),
        Mode::Spread if page == 0 => 0..1.min(count),
        Mode::Spread => {
            let start = page - (page - 1) % 2;
            start..(start + 2).min(count)
        }
    }
}

/// The first page of the next view, if there is one.
#[must_use]
pub fn next_view(mode: Mode, page: usize, count: usize) -> Option<usize> {
    let view = view_at(mode, page, count);
    (view.end < count).then_some(view.end)
}

/// The first page of the previous view, if there is one.
#[must_use]
pub fn previous_view(mode: Mode, page: usize, count: usize) -> Option<usize> {
    let view = view_at(mode, page, count);
    (view.start > 0).then(|| view_at(mode, view.start - 1, count).start)
}

/// A width and height in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Extent {
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl Extent {
    /// An extent of `w` by `h`.
    #[must_use]
    pub const fn new(w: f32, h: f32) -> Self {
        Self { w, h }
    }
}

/// The proportions assumed for a page that has not loaded yet: ISO paper,
/// close to most manga pages.
pub const UNKNOWN_PAGE: Extent = Extent::new(1000.0, 1414.0);

/// The size page `image` is drawn at on a stage that shows `columns` pages
/// side by side.
#[must_use]
pub fn page_box(fit: Fit, stage: Extent, columns: usize, image: Extent) -> Extent {
    #[allow(clippy::cast_precision_loss)]
    let column = stage.w / columns.max(1) as f32;
    let image = if image.w > 0.0 && image.h > 0.0 {
        image
    } else {
        UNKNOWN_PAGE
    };
    match fit {
        Fit::Width => Extent::new(column, column * image.h / image.w),
        Fit::Height => Extent::new(stage.h * image.w / image.h, stage.h),
        Fit::Original => image,
    }
}

/// The largest size `image` fits in `stage` without cropping: the docked
/// and mini readers show the whole page.
#[must_use]
pub fn contain(stage: Extent, image: Extent) -> Extent {
    let width = page_box(Fit::Width, stage, 1, image);
    if width.h <= stage.h {
        width
    } else {
        page_box(Fit::Height, stage, 1, image)
    }
}

/// A corner of the window, where the mini reader rests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    /// Top left.
    TopLeft,
    /// Top right.
    TopRight,
    /// Bottom left.
    BottomLeft,
    /// Bottom right, where it starts.
    #[default]
    BottomRight,
}

/// Space between the mini reader and the window edges.
pub const CORNER_MARGIN: f32 = 16.0;

/// The corner nearest to a card whose top-left is at `(x, y)`.
#[must_use]
pub fn nearest_corner(x: f32, y: f32, card: Extent, area: Extent) -> Corner {
    let left = x + card.w / 2.0 < area.w / 2.0;
    let top = y + card.h / 2.0 < area.h / 2.0;
    match (top, left) {
        (true, true) => Corner::TopLeft,
        (true, false) => Corner::TopRight,
        (false, true) => Corner::BottomLeft,
        (false, false) => Corner::BottomRight,
    }
}

/// Where a card's top-left goes when it rests in `corner`.
#[must_use]
pub fn corner_origin(corner: Corner, card: Extent, area: Extent) -> (f32, f32) {
    let left = CORNER_MARGIN;
    let right = (area.w - card.w - CORNER_MARGIN).max(left);
    let top = CORNER_MARGIN;
    let bottom = (area.h - card.h - CORNER_MARGIN).max(top);
    match corner {
        Corner::TopLeft => (left, top),
        Corner::TopRight => (right, top),
        Corner::BottomLeft => (left, bottom),
        Corner::BottomRight => (right, bottom),
    }
}

/// The narrowest the docked reader gets.
pub const DOCK_MIN: f32 = 360.0;
/// The widest the docked reader gets.
pub const DOCK_MAX: f32 = 520.0;
/// The docked reader's width before it is resized.
pub const DOCK_DEFAULT: f32 = 420.0;

/// A dock width kept within [`DOCK_MIN`] and [`DOCK_MAX`].
#[must_use]
pub fn clamp_dock(width: f32) -> f32 {
    width.clamp(DOCK_MIN, DOCK_MAX)
}

/// Touchpad travel that turns one page, in logical pixels.
pub const WHEEL_TURN_PX: f32 = 120.0;

/// Turns wheel input into page turns in the paged modes: one turn per
/// wheel notch, or per [`WHEEL_TURN_PX`] of touchpad travel.
#[derive(Clone, Copy, Debug, Default)]
pub struct WheelTurns {
    travel: f32,
}

impl WheelTurns {
    /// Adds one event. `delta` is the vertical scroll in GPUI's sign:
    /// negative moves down the book. Returns `Some(true)` to turn forward,
    /// `Some(false)` to turn back.
    pub fn push(&mut self, delta: f32, notch: bool) -> Option<bool> {
        if delta == 0.0 {
            return None;
        }
        if notch {
            self.travel = 0.0;
            return Some(delta < 0.0);
        }
        if self.travel.signum() != delta.signum() {
            self.travel = 0.0;
        }
        self.travel += delta;
        if self.travel.abs() >= WHEEL_TURN_PX {
            let forward = self.travel < 0.0;
            self.travel = 0.0;
            Some(forward)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn spreads_keep_the_cover_alone() {
        let views: Vec<_> = [0, 1, 2, 3, 4, 5, 6]
            .iter()
            .map(|p| view_at(Mode::Spread, *p, 6))
            .collect();
        assert_eq!(views, [0..1, 1..3, 1..3, 3..5, 3..5, 5..6, 5..6]);
        assert_eq!(view_at(Mode::Single, 4, 6), 4..5);
        assert_eq!(view_at(Mode::Webtoon, 9, 6), 5..6);
    }

    #[test]
    fn views_step_by_what_they_show() {
        assert_eq!(next_view(Mode::Spread, 0, 6), Some(1));
        assert_eq!(next_view(Mode::Spread, 2, 6), Some(3));
        assert_eq!(next_view(Mode::Spread, 5, 6), None);
        assert_eq!(previous_view(Mode::Spread, 4, 6), Some(1));
        assert_eq!(previous_view(Mode::Spread, 1, 6), Some(0));
        assert_eq!(previous_view(Mode::Spread, 0, 6), None);
        assert_eq!(next_view(Mode::Single, 4, 6), Some(5));
        assert_eq!(previous_view(Mode::Single, 4, 6), Some(3));
    }

    #[test]
    fn pages_fit_their_stage() {
        let stage = Extent::new(1000.0, 800.0);
        let page = Extent::new(500.0, 1000.0);
        assert_eq!(
            page_box(Fit::Width, stage, 1, page),
            Extent::new(1000.0, 2000.0)
        );
        assert_eq!(
            page_box(Fit::Width, stage, 2, page),
            Extent::new(500.0, 1000.0)
        );
        assert_eq!(
            page_box(Fit::Height, stage, 2, page),
            Extent::new(400.0, 800.0)
        );
        assert_eq!(page_box(Fit::Original, stage, 1, page), page);
        assert_eq!(contain(stage, page), Extent::new(400.0, 800.0));
        assert_eq!(
            contain(stage, Extent::new(2000.0, 1000.0)),
            Extent::new(1000.0, 500.0)
        );
        // A page with no size yet gets paper proportions.
        let unknown = page_box(Fit::Height, stage, 1, Extent::default());
        assert!((unknown.w - 800.0 * 1000.0 / 1414.0).abs() < 0.01);
    }

    #[test]
    fn a_card_snaps_to_the_nearest_corner() {
        let card = Extent::new(200.0, 300.0);
        let area = Extent::new(1000.0, 800.0);
        assert_eq!(nearest_corner(10.0, 10.0, card, area), Corner::TopLeft);
        assert_eq!(nearest_corner(700.0, 20.0, card, area), Corner::TopRight);
        assert_eq!(nearest_corner(50.0, 450.0, card, area), Corner::BottomLeft);
        assert_eq!(
            nearest_corner(500.0, 400.0, card, area),
            Corner::BottomRight
        );
        assert_eq!(
            corner_origin(Corner::BottomRight, card, area),
            (784.0, 484.0)
        );
        assert_eq!(corner_origin(Corner::TopLeft, card, area), (16.0, 16.0));
        // A window smaller than the card keeps it at the top left.
        let tiny = Extent::new(100.0, 100.0);
        assert_eq!(corner_origin(Corner::BottomRight, card, tiny), (16.0, 16.0));
    }

    #[test]
    fn the_dock_stays_within_its_range() {
        assert_eq!(clamp_dock(100.0), DOCK_MIN);
        assert_eq!(clamp_dock(900.0), DOCK_MAX);
        assert_eq!(clamp_dock(400.0), 400.0);
    }

    #[test]
    fn the_wheel_turns_once_per_notch_or_per_stretch_of_travel() {
        let mut turns = WheelTurns::default();
        assert_eq!(turns.push(-3.0, true), Some(true));
        assert_eq!(turns.push(3.0, true), Some(false));
        assert_eq!(turns.push(-60.0, false), None);
        assert_eq!(turns.push(-60.0, false), Some(true));
        // Changing direction starts the travel over.
        assert_eq!(turns.push(-100.0, false), None);
        assert_eq!(turns.push(100.0, false), None);
        assert_eq!(turns.push(30.0, false), Some(false));
        assert_eq!(turns.push(0.0, true), None);
    }
}
