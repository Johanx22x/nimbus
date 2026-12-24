// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
    /// The whole view inside the stage: as large as fits both ways.
    #[default]
    Page,
    /// As wide as the stage; taller pages scroll.
    Width,
    /// As tall as the stage; wider views pan.
    Height,
    /// One image pixel per logical pixel.
    Original,
}

impl Fit {
    /// Every fit, in the order menus list them.
    pub const ALL: [Self; 4] = [Self::Page, Self::Width, Self::Height, Self::Original];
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
/// order. Spreads pair pages after the cover: `[0]`, `[1, 2]`, `[3, 4]`…,
/// except that a page `wide` says is a double page stands alone, and the
/// pairing after it moves on by one.
#[must_use]
pub fn view_at(
    mode: Mode,
    page: usize,
    count: usize,
    wide: &dyn Fn(usize) -> bool,
) -> Range<usize> {
    if count == 0 {
        return 0..0;
    }
    let page = page.min(count - 1);
    match mode {
        Mode::Single | Mode::Webtoon => page..page + 1,
        Mode::Spread => {
            if page == 0 {
                return 0..1;
            }
            let mut start = 1;
            loop {
                let alone = wide(start) || start + 1 >= count || wide(start + 1);
                let end = if alone { start + 1 } else { start + 2 };
                if page < end {
                    return start..end;
                }
                start = end;
            }
        }
    }
}

/// The first page of the next view, if there is one.
#[must_use]
pub fn next_view(
    mode: Mode,
    page: usize,
    count: usize,
    wide: &dyn Fn(usize) -> bool,
) -> Option<usize> {
    let view = view_at(mode, page, count, wide);
    (view.end < count).then_some(view.end)
}

/// The first page of the previous view, if there is one.
#[must_use]
pub fn previous_view(
    mode: Mode,
    page: usize,
    count: usize,
    wide: &dyn Fn(usize) -> bool,
) -> Option<usize> {
    let view = view_at(mode, page, count, wide);
    (view.start > 0).then(|| view_at(mode, view.start - 1, count, wide).start)
}

/// At most this many segments in the scrub bar; longer books share them.
pub const SCRUB_SEGMENTS: usize = 120;

/// The pages each scrub-bar segment stands for, in order.
#[must_use]
pub fn scrub_segments(count: usize) -> Vec<Range<usize>> {
    let segments = count.min(SCRUB_SEGMENTS);
    (0..segments)
        .map(|s| s * count / segments..(s + 1) * count / segments)
        .collect()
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
        Fit::Page => contain(Extent::new(column, stage.h), image),
        Fit::Width => Extent::new(column, column * image.h / image.w),
        Fit::Height => Extent::new(stage.h * image.w / image.h, stage.h),
        Fit::Original => image,
    }
}

/// The boxes the pages of one view are drawn in, side by side: every page
/// as tall as the others, so that a spread reads as one picture, and
/// together as large as `fit` asks. [`Fit::Original`] draws each page at
/// its own size.
#[must_use]
pub fn spread_boxes(fit: Fit, stage: Extent, images: &[Extent]) -> Vec<Extent> {
    let images: Vec<Extent> = images
        .iter()
        .map(|i| {
            if i.w > 0.0 && i.h > 0.0 {
                *i
            } else {
                UNKNOWN_PAGE
            }
        })
        .collect();
    // The view's width for each pixel of its height.
    let aspect: f32 = images.iter().map(|i| i.w / i.h).sum();
    if aspect <= 0.0 {
        return images;
    }
    let height = match fit {
        Fit::Original => return images,
        Fit::Height => stage.h,
        Fit::Width => stage.w / aspect,
        Fit::Page => stage.h.min(stage.w / aspect),
    };
    images
        .iter()
        .map(|i| Extent::new(height * i.w / i.h, height))
        .collect()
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
pub const CORNER_MARGIN: f32 = 20.0;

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

/// Height of the mini card's footer.
pub const MINI_FOOTER: f32 = 52.0;

/// The mini card's page area is this many times as tall as it is wide.
pub const MINI_ASPECT: f32 = 1.5;

/// The narrowest the mini card gets.
pub const MINI_MIN: f32 = 200.0;

/// The widest the mini card gets, room allowing.
pub const MINI_MAX: f32 = 720.0;

/// A size the mini card's menu offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiniSize {
    /// The card's first size.
    Small,
    /// Between the two.
    Medium,
    /// Large enough to read a page.
    Large,
}

impl MiniSize {
    /// Every size, smallest first.
    pub const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Large];

    /// The card's width at this size.
    #[must_use]
    pub const fn width(self) -> f32 {
        match self {
            Self::Small => 230.0,
            Self::Medium => 320.0,
            Self::Large => 440.0,
        }
    }
}

/// The mini card `width` wide: its page area keeps [`MINI_ASPECT`], with
/// the footer under it.
#[must_use]
pub const fn mini_card(width: f32) -> Extent {
    Extent::new(width, width * MINI_ASPECT + MINI_FOOTER)
}

/// A mini card width kept within [`MINI_MIN`] and [`MINI_MAX`], and small
/// enough for the card to fit `area` inside its margins; an area too
/// small for [`MINI_MIN`] gets what fits.
#[must_use]
pub fn clamp_mini(width: f32, area: Extent) -> f32 {
    let wide = area.w - 2.0 * CORNER_MARGIN;
    let tall = (area.h - 2.0 * CORNER_MARGIN - MINI_FOOTER) / MINI_ASPECT;
    let max = MINI_MAX.min(wide).min(tall).max(0.0);
    width.clamp(MINI_MIN.min(max), max)
}

/// The narrowest the docked reader gets.
pub const DOCK_MIN: f32 = 320.0;
/// The widest the docked reader gets, as a share of the window.
pub const DOCK_MAX_SHARE: f32 = 0.75;
/// The docked reader's width before it is resized, and after its handle
/// is double-clicked.
pub const DOCK_DEFAULT: f32 = 420.0;
/// How far an arrow key on the dock's handle resizes it.
pub const DOCK_STEP: f32 = 16.0;

/// The narrowest the rest of the app (the sidebar and the screen) gets
/// beside the dock in a window wide enough for the full sidebar: room for
/// one cover card, see [`crate::ui::layout::MAIN_MIN`].
pub const MAIN_MIN: f32 = crate::ui::layout::MAIN_MIN;

/// The widest the docked reader gets in a `window` that wide: at most
/// [`DOCK_MAX_SHARE`] of it, and narrow enough to leave the app the room
/// it needs beside it ([`crate::ui::layout::main_min`]).
#[must_use]
pub fn dock_max(window: f32) -> f32 {
    let room = (window - crate::ui::layout::main_min(window)).max(0.0);
    (window * DOCK_MAX_SHARE).min(room)
}

/// A dock width kept within [`DOCK_MIN`] and [`dock_max`] in a `window`
/// that wide; a window too narrow for [`DOCK_MIN`] gets what room it has.
#[must_use]
pub fn clamp_dock(width: f32, window: f32) -> f32 {
    let max = dock_max(window);
    width.clamp(DOCK_MIN.min(max), max)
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

    const NARROW: &dyn Fn(usize) -> bool = &|_| false;

    #[test]
    fn spreads_keep_the_cover_alone() {
        let views: Vec<_> = [0, 1, 2, 3, 4, 5, 6]
            .iter()
            .map(|p| view_at(Mode::Spread, *p, 6, NARROW))
            .collect();
        assert_eq!(views, [0..1, 1..3, 1..3, 3..5, 3..5, 5..6, 5..6]);
        assert_eq!(view_at(Mode::Single, 4, 6, NARROW), 4..5);
        assert_eq!(view_at(Mode::Webtoon, 9, 6, NARROW), 5..6);
    }

    #[test]
    fn a_wide_page_stands_alone_in_a_spread() {
        let wide = |p: usize| p == 3;
        let views: Vec<_> = (0..7).map(|p| view_at(Mode::Spread, p, 7, &wide)).collect();
        assert_eq!(views, [0..1, 1..3, 1..3, 3..4, 4..6, 4..6, 6..7]);
        // A wide page right after a single one leaves that one alone too.
        let wide = |p: usize| p == 2;
        assert_eq!(view_at(Mode::Spread, 1, 5, &wide), 1..2);
        assert_eq!(view_at(Mode::Spread, 3, 5, &wide), 3..5);
    }

    #[test]
    fn empty_books_have_empty_views() {
        for mode in [Mode::Single, Mode::Spread, Mode::Webtoon] {
            assert_eq!(view_at(mode, 3, 0, NARROW), 0..0);
            assert_eq!(next_view(mode, 0, 0, NARROW), None);
            assert_eq!(previous_view(mode, 0, 0, NARROW), None);
        }
    }

    #[test]
    fn views_step_by_what_they_show() {
        assert_eq!(next_view(Mode::Spread, 0, 6, NARROW), Some(1));
        assert_eq!(next_view(Mode::Spread, 2, 6, NARROW), Some(3));
        assert_eq!(next_view(Mode::Spread, 5, 6, NARROW), None);
        assert_eq!(previous_view(Mode::Spread, 4, 6, NARROW), Some(1));
        assert_eq!(previous_view(Mode::Spread, 1, 6, NARROW), Some(0));
        assert_eq!(previous_view(Mode::Spread, 0, 6, NARROW), None);
        assert_eq!(next_view(Mode::Single, 4, 6, NARROW), Some(5));
        assert_eq!(previous_view(Mode::Single, 4, 6, NARROW), Some(3));
    }

    #[test]
    fn long_books_share_scrub_segments() {
        assert_eq!(scrub_segments(3), [0..1, 1..2, 2..3]);
        let long = scrub_segments(10_000);
        assert_eq!(long.len(), SCRUB_SEGMENTS);
        assert_eq!(long.first().map(|r| r.start), Some(0));
        assert_eq!(long.last().map(|r| r.end), Some(10_000));
        assert!(long.windows(2).all(|w| w[0].end == w[1].start));
        assert_eq!(scrub_segments(0).len(), 0);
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
        assert_eq!(
            page_box(Fit::Page, stage, 1, page),
            Extent::new(400.0, 800.0)
        );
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
    fn a_spread_fits_the_stage_at_one_height() {
        let stage = Extent::new(1000.0, 800.0);
        // A narrow page and a wider one.
        let pages = [Extent::new(500.0, 1000.0), Extent::new(800.0, 1000.0)];
        for fit in [Fit::Page, Fit::Width, Fit::Height] {
            let boxes = spread_boxes(fit, stage, &pages);
            assert!((boxes[0].h - boxes[1].h).abs() < 0.01, "{fit:?}: {boxes:?}");
        }
        let page = spread_boxes(Fit::Page, stage, &pages);
        let width: f32 = page.iter().map(|b| b.w).sum();
        assert!(width <= stage.w + 0.01 && page[0].h <= stage.h + 0.01);
        // Wide pages: the width binds, not the height.
        assert!((width - stage.w).abs() < 0.01, "{page:?}");
        // On a wide stage the height binds.
        let wide = spread_boxes(Fit::Page, Extent::new(3000.0, 800.0), &pages);
        assert!((wide[0].h - 800.0).abs() < 0.01);
        let width = spread_boxes(Fit::Width, stage, &pages);
        assert!((width.iter().map(|b| b.w).sum::<f32>() - 1000.0).abs() < 0.01);
        assert_eq!(spread_boxes(Fit::Original, stage, &pages), pages);
        // Pages with no size yet get paper proportions.
        let unknown = spread_boxes(Fit::Page, stage, &[Extent::default()]);
        assert!((unknown[0].h - 800.0).abs() < 0.01);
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
            (780.0, 480.0)
        );
        assert_eq!(corner_origin(Corner::TopLeft, card, area), (20.0, 20.0));
        // A window smaller than the card keeps it at the top left.
        let tiny = Extent::new(100.0, 100.0);
        assert_eq!(corner_origin(Corner::BottomRight, card, tiny), (20.0, 20.0));
    }

    #[test]
    fn the_mini_card_keeps_its_page_shape_and_fits_its_area() {
        let card = mini_card(MiniSize::Small.width());
        assert_eq!(card, Extent::new(230.0, 230.0 * 1.5 + MINI_FOOTER));
        let area = Extent::new(1920.0, 1080.0);
        assert_eq!(clamp_mini(100.0, area), MINI_MIN);
        assert_eq!(clamp_mini(320.0, area), 320.0);
        // A tall card stops at the area's height.
        let tall = clamp_mini(5000.0, area);
        assert!((mini_card(tall).h - (1080.0 - 2.0 * CORNER_MARGIN)).abs() < 0.01);
        assert!(tall < MINI_MAX);
        // A wide, short area: still inside it.
        let small = Extent::new(300.0, 2000.0);
        assert_eq!(clamp_mini(5000.0, small), 300.0 - 2.0 * CORNER_MARGIN);
        assert_eq!(clamp_mini(5000.0, Extent::default()), 0.0);
        let sizes = MiniSize::ALL.map(MiniSize::width);
        assert!(sizes.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn the_dock_stays_within_its_range_and_the_window() {
        assert_eq!(clamp_dock(100.0, 1920.0), DOCK_MIN);
        assert_eq!(clamp_dock(400.0, 1920.0), 400.0);
        // Wide windows: three quarters of the window at most.
        assert_eq!(clamp_dock(5000.0, 2560.0), 1920.0);
        assert_eq!(clamp_dock(5000.0, 1920.0), 1440.0);
        // Then the room the app needs beside it binds.
        assert_eq!(clamp_dock(5000.0, 1280.0), 1280.0 - MAIN_MIN);
        assert_eq!(clamp_dock(f32::INFINITY, f32::INFINITY), f32::INFINITY);
        // A narrow window keeps room for the app beside the dock.
        assert_eq!(clamp_dock(600.0, 900.0), 900.0 - MAIN_MIN);
        // Under 820 px the sidebar keeps its icons alone, 164 px less.
        let narrow = crate::ui::layout::main_min(800.0);
        assert_eq!(narrow, MAIN_MIN - 164.0);
        assert_eq!(clamp_dock(700.0, 800.0), 800.0 - narrow);
        assert_eq!(clamp_dock(400.0, 600.0), 600.0 - narrow);
        assert_eq!(clamp_dock(400.0, 100.0), 0.0);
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
