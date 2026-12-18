// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The scrollbar's geometry, and the bar drawn over a container of its
//! own at the smallest and the widest window.

#![allow(clippy::float_cmp)]

use gpui::{
    AppContext as _, Context, Modifiers, MouseButton, ParentElement as _, Render,
    StatefulInteractiveElement as _, TestAppContext, VisualTestContext, point, px, size,
};

use super::*;

fn at(y: f32, h: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(100.0), px(y)),
        size: size(px(30.0), px(h)),
    }
}

const CENTRE: Pixels = px(115.0);

#[test]
fn the_whole_content_maps_onto_the_track() {
    // Content 10 000 px tall at its top, a viewport 0..1000.
    let content = at(0.0, 10_000.0);
    let view = at(0.0, 1000.0);
    let g = geometry(content, view, CENTRE, false, TrackMarks::default()).expect("drawn");
    assert_eq!(g.track.top(), px(INSET));
    assert_eq!(g.track.bottom(), px(1000.0 - INSET));
    assert_eq!(g.fraction(px(0.0)), 0.0);
    assert_eq!(g.fraction(px(2000.0)), 1.0);
    // At the top the thumb is at the top of the track, as long as the
    // part in view: 1 000 of 10 000 px.
    assert_eq!(g.thumb.top(), g.track.top());
    assert!((g.thumb.size.height - g.track.size.height * 0.1).abs() < px(0.01));
    // Content far longer than its viewport keeps a thumb to hold.
    let long = geometry(at(0.0, 1.0e6), view, CENTRE, false, TrackMarks::default()).unwrap();
    assert_eq!(long.thumb.size.height, px(MIN_THUMB));
}

#[test]
fn the_thumb_reaches_the_end_of_the_track_at_the_end() {
    let content = at(-9000.0, 10_000.0);
    let view = at(0.0, 1000.0);
    let g = geometry(content, view, CENTRE, true, TrackMarks::default()).expect("drawn");
    assert_eq!(g.thumb.bottom(), g.track.bottom());
    assert_eq!(g.track.size.width, px(WIDE));
    assert_eq!(g.track.center().x, CENTRE);
}

#[test]
fn marks_sit_at_their_fraction_of_the_track() {
    let content = at(0.0, 10_000.0);
    let view = at(0.0, 1016.0);
    let marks = TrackMarks {
        filled: Some((0.1, 0.25)),
        tick: Some(0.5),
        span: Some((0.1, 0.9)),
    };
    let g = geometry(content, view, CENTRE, false, marks).expect("drawn");
    let len = g.track.size.height;
    let filled = g.filled.unwrap();
    assert_eq!(filled.top(), g.track.top() + len * 0.1);
    assert_eq!(filled.bottom(), g.track.top() + len * 0.25);
    assert_eq!(g.tick, Some(g.track.top() + len * 0.5));
    // The part's fractions, and none outside it.
    assert!((g.in_span(0.5).unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(g.in_span(0.05), None);
    assert_eq!(g.in_span(0.95), None);
    assert_eq!(g.in_span(0.9 + 1.0 / 1000.0), Some(1.0), "near its end");
}

#[test]
fn seeking_stops_at_the_ends() {
    let content = at(-5000.0, 10_000.0);
    let view = at(0.0, 1000.0);
    let offset = px(-5000.0);
    let max = px(9000.0);
    assert_eq!(seek_offset(content, view, offset, max, 0.0), px(0.0));
    assert_eq!(seek_offset(content, view, offset, max, 1.0), px(-9000.0));
    // In between, that point goes to the middle: the content's middle,
    // now at the viewport's top, comes down by half a viewport.
    assert_eq!(seek_offset(content, view, offset, max, 0.5), px(-4500.0));
}

#[test]
fn too_short_a_viewport_draws_nothing() {
    let content = at(0.0, 10_000.0);
    let view = at(0.0, MIN_THUMB + 2.0 * INSET - 1.0);
    assert_eq!(
        geometry(content, view, CENTRE, false, TrackMarks::default()),
        None
    );
}

/// A container `rows` rows of 40 px tall, filling the window, with its
/// bar.
struct Page {
    rows: usize,
    scroll: ScrollHandle,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let list = div()
            .id("page")
            .debug_selector(|| "page".into())
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .children((0..self.rows).map(|i| {
                div()
                    .id(("row", i))
                    .debug_selector(move || format!("row-{i}"))
                    .h(px(40.0))
                    .flex_none()
            }));
        div()
            .size_full()
            .child(scrollbar("page", &self.scroll, list))
    }
}

fn page(
    cx: &mut TestAppContext,
    rows: usize,
    (w, h): (f32, f32),
) -> (gpui::Entity<Page>, &mut VisualTestContext) {
    crate::ui::library::tests::init(cx);
    let (view, cx) = cx.add_window_view(|_, _| Page {
        rows,
        scroll: ScrollHandle::new(),
    });
    cx.simulate_resize(size(px(w), px(h)));
    redraw(cx);
    redraw(cx);
    (view, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
}

fn track(cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    cx.debug_bounds("page-scrollbar")
}

fn offset(view: &gpui::Entity<Page>, cx: &mut VisualTestContext) -> Pixels {
    view.read_with(cx, |p, _| p.scroll.offset().y)
}

/// The bar over 100 rows in a window `w` × `h`: at the viewport's right
/// edge, its height less the insets.
fn overflowing(cx: &mut TestAppContext, window: (f32, f32)) {
    let (_, cx) = page(cx, 100, window);
    let t = track(cx).expect("a bar over content that overflows");
    let view = cx.debug_bounds("page").unwrap();
    assert!(t.right() <= view.right() && t.left() >= view.right() - px(HIT_W));
    assert_eq!(t.top(), view.top() + px(INSET));
    assert_eq!(t.bottom(), view.bottom() - px(INSET));
    assert!(cx.debug_bounds("page-thumb").is_some());
}

/// No bar over ten rows, 400 px, short of a window `w` × `h`.
fn fitting(cx: &mut TestAppContext, window: (f32, f32)) {
    let (_, cx) = page(cx, 10, window);
    assert!(track(cx).is_none(), "{window:?}");
    assert!(cx.debug_bounds("page-thumb").is_none());
}

#[gpui::test]
fn overflow_draws_a_bar_on_the_widest_window(cx: &mut TestAppContext) {
    overflowing(cx, (2560.0, 1440.0));
}

#[gpui::test]
fn overflow_draws_a_bar_on_the_smallest_window(cx: &mut TestAppContext) {
    overflowing(cx, (880.0, 600.0));
}

#[gpui::test]
fn content_that_fits_the_widest_window_draws_no_bar(cx: &mut TestAppContext) {
    fitting(cx, (2560.0, 1440.0));
}

#[gpui::test]
fn content_that_fits_the_smallest_window_draws_no_bar(cx: &mut TestAppContext) {
    fitting(cx, (880.0, 600.0));
}

#[gpui::test]
fn a_bar_comes_and_goes_with_the_overflow(cx: &mut TestAppContext) {
    let (view, cx) = page(cx, 10, (880.0, 600.0));
    assert!(track(cx).is_none());
    view.update(cx, |p, cx| {
        p.rows = 100;
        cx.notify();
    });
    redraw(cx);
    assert!(track(cx).is_some());
    view.update(cx, |p, cx| {
        p.rows = 3;
        cx.notify();
    });
    redraw(cx);
    assert!(track(cx).is_none());
}

#[gpui::test]
fn a_click_on_the_track_brings_that_point_to_the_middle(cx: &mut TestAppContext) {
    // 100 rows of 40 px in 600: 4 000 px, scrolling 3 400.
    let (view, cx) = page(cx, 100, (880.0, 600.0));
    let t = track(cx).unwrap();
    cx.simulate_click(point(t.center().x, t.center().y), Modifiers::none());
    redraw(cx);
    // The content's middle, 2 000 px down, at the viewport's: 300 px.
    assert_eq!(offset(&view, cx), px(-1700.0));
    // The end of the track, the end of the content.
    cx.simulate_click(point(t.center().x, t.bottom() + px(4.0)), Modifiers::none());
    redraw(cx);
    assert_eq!(offset(&view, cx), px(-3400.0));
}

#[gpui::test]
fn a_press_on_the_thumb_holds_and_a_drag_follows_the_pointer(cx: &mut TestAppContext) {
    let (view, cx) = page(cx, 100, (880.0, 600.0));
    let thumb = cx.debug_bounds("page-thumb").unwrap();
    // Near the thumb's bottom: a press there does not move the content.
    let at = point(thumb.center().x, thumb.bottom() - px(2.0));
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    redraw(cx);
    assert_eq!(offset(&view, cx), px(0.0), "held where it is");
    let t = track(cx).unwrap();
    assert_eq!(t.size.width, px(WIDE), "wide while held");
    // 50 px down the track: 50 / 584 of 4 000 px.
    let to = point(at.x, at.y + px(50.0));
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    redraw(cx);
    let want = -4000.0 * 50.0 / t.size.height.as_f32();
    assert!(
        (offset(&view, cx).as_f32() - want).abs() < 0.5,
        "{:?} for {want}",
        offset(&view, cx)
    );
    // Back where it began, back where it was: nothing ran away.
    cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
    redraw(cx);
    assert!(offset(&view, cx).abs() < px(0.5));
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    redraw(cx);
    // Away from the strip it narrows again.
    cx.simulate_mouse_move(point(px(10.0), px(10.0)), None, Modifiers::none());
    redraw(cx);
    assert_eq!(track(cx).unwrap().size.width, px(IDLE_TRACK));
}

#[gpui::test]
fn the_wheel_over_the_bar_still_scrolls(cx: &mut TestAppContext) {
    let (view, cx) = page(cx, 100, (880.0, 600.0));
    let t = track(cx).unwrap();
    cx.simulate_mouse_move(t.center(), None, Modifiers::none());
    redraw(cx);
    assert_eq!(
        track(cx).unwrap().size.width,
        px(WIDE),
        "wide under the pointer"
    );
    cx.simulate_event(gpui::ScrollEvent {
        position: t.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
        ..Default::default()
    });
    redraw(cx);
    assert_eq!(offset(&view, cx), px(-120.0));
}

/// A view holding a menu's trigger near the window's top.
struct MenuHost {
    menu: gpui::AnyView,
}

impl Render for MenuHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .pt(px(20.0))
            .child(div().w(px(240.0)).child(self.menu.clone()))
    }
}

/// A [`Select`](crate::ui::select::Select) of `options` options, opened
/// in a window `w` × `h`.
fn select_open(
    cx: &mut TestAppContext,
    options: usize,
    (w, h): (f32, f32),
) -> &mut VisualTestContext {
    use crate::ui::select::Select;
    crate::ui::library::tests::init(cx);
    let names = (0..options)
        .map(|n| SharedString::from(format!("Option {n}")))
        .collect();
    let select = cx.new(|cx| Select::new("many", names, Some(0), "Pick".into(), cx));
    let menu: gpui::AnyView = select.clone().into();
    let (_, cx) = cx.add_window_view(move |_, _| MenuHost { menu });
    cx.simulate_resize(size(px(w), px(h)));
    redraw(cx);
    select.update(cx, Select::open);
    redraw(cx);
    redraw(cx);
    assert!(cx.debug_bounds("many-menu").is_some(), "the menu is open");
    cx
}

#[gpui::test]
fn a_menu_of_many_options_has_a_bar(cx: &mut TestAppContext) {
    let cx = select_open(cx, 40, (880.0, 600.0));
    let menu = cx.debug_bounds("many-menu").unwrap();
    let t = cx.debug_bounds("many-menu-scrollbar").expect("a bar");
    assert!(t.right() <= menu.right() && t.left() >= menu.right() - px(HIT_W));
    // Its end shows the last option.
    cx.simulate_click(point(t.center().x, t.bottom() + px(2.0)), Modifiers::none());
    redraw(cx);
    let last = cx.debug_bounds("many-option-39").expect("drawn");
    assert!(
        last.bottom() <= menu.bottom() + px(0.5),
        "{last:?} in {menu:?}"
    );
    assert!(
        cx.debug_bounds("many-menu").is_some(),
        "the press kept it open"
    );
}

#[gpui::test]
fn a_menu_of_many_options_has_a_bar_on_the_widest_window(cx: &mut TestAppContext) {
    let cx = select_open(cx, 40, (2560.0, 1440.0));
    assert!(cx.debug_bounds("many-menu-scrollbar").is_some());
}

#[gpui::test]
fn a_menu_that_fits_has_none(cx: &mut TestAppContext) {
    let cx = select_open(cx, 4, (880.0, 600.0));
    assert!(cx.debug_bounds("many-menu-scrollbar").is_none());
}

/// A [`MultiSelect`](crate::ui::multi_select::MultiSelect) of one group
/// of `options` options, opened.
fn multi_open(cx: &mut TestAppContext, options: usize) -> &mut VisualTestContext {
    use crate::ui::multi_select::{Group, Labels, MultiSelect};
    crate::ui::library::tests::init(cx);
    let group = Group {
        title: "Genres".into(),
        options: (0..options)
            .map(|n| SharedString::from(format!("Genre {n}")))
            .collect(),
        labels: Vec::new(),
        chosen: std::collections::HashSet::new(),
        excluded: std::collections::HashSet::new(),
    };
    let labels = Labels {
        placeholder: "Any".into(),
        filter: "Filter".into(),
        clear: "Clear".into(),
        no_match: "No match".into(),
        excluded: "not".into(),
        ..Labels::default()
    };
    let multi = cx.new(|cx| MultiSelect::new("genres", vec![group], labels, cx));
    let menu: gpui::AnyView = multi.clone().into();
    let (_, cx) = cx.add_window_view(move |_, _| MenuHost { menu });
    cx.simulate_resize(size(px(880.0), px(600.0)));
    redraw(cx);
    let trigger = cx.debug_bounds("genres").expect("the trigger");
    cx.simulate_click(trigger.center(), Modifiers::none());
    redraw(cx);
    redraw(cx);
    assert!(multi.read_with(cx, |m, _| m.is_open()));
    cx
}

#[gpui::test]
fn a_long_genre_menu_has_a_bar(cx: &mut TestAppContext) {
    let cx = multi_open(cx, 60);
    let rows = cx.debug_bounds("genres-rows-scrollbar").expect("a bar");
    let menu = cx.debug_bounds("genres-menu").unwrap();
    assert!(rows.right() <= menu.right(), "{rows:?} in {menu:?}");
}

#[gpui::test]
fn a_short_genre_menu_has_none(cx: &mut TestAppContext) {
    let cx = multi_open(cx, 3);
    assert!(cx.debug_bounds("genres-menu").is_some());
    assert!(cx.debug_bounds("genres-rows-scrollbar").is_none());
}
