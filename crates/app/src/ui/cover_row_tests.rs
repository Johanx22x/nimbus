// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The cover row under the mouse, on the work page's related works: its
//! arrows, a drag of the row, the glide after one and the bar under it.
//! Every title is fictional.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{Modifiers, MouseButton, Point, TestAppContext, point, px};

use super::*;
use crate::{
    nav::Route,
    scroll::ScrollClock,
    services::catalog::inline_runner,
    ui::tracked::TrackedHost as _,
    ui::work_details::tests::{Rig, fake, key, many_rig, rig_with},
};

/// Collects the routes the page asks for.
fn routes(rig: &mut Rig<'_>) -> Arc<Mutex<Vec<Route>>> {
    let routes: Arc<Mutex<Vec<Route>>> = Arc::default();
    let got = routes.clone();
    rig.cx.update(|_, cx| {
        cx.subscribe(
            &rig.view,
            move |_, crate::ui::Navigate(route): &crate::ui::Navigate, _| {
                got.lock().unwrap().push(*route);
            },
        )
        .detach();
    });
    routes
}

/// A scroll clock the test moves by hand, installed.
fn clock(rig: &mut Rig<'_>) -> Rc<Cell<Instant>> {
    let now = Rc::new(Cell::new(Instant::now()));
    let read = now.clone();
    rig.cx
        .update(|_, cx| cx.set_global(ScrollClock::new(move || read.get())));
    now
}

/// The middle of related card `ix`.
fn card_centre(rig: &mut Rig<'_>, ix: usize) -> Point<Pixels> {
    let id: &'static str = Box::leak(format!("work-related-{ix}").into_boxed_str());
    rig.bounds(id).expect("the card is drawn").center()
}

/// Moves the pointer to `at` with the left button held, and draws.
fn drag_to(rig: &mut Rig<'_>, at: Point<Pixels>) {
    rig.cx
        .simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
    rig.draw();
}

fn press(rig: &mut Rig<'_>, at: Point<Pixels>) {
    rig.cx
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    rig.draw();
}

fn release(rig: &mut Rig<'_>, at: Point<Pixels>) {
    rig.cx
        .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    rig.draw();
}

#[gpui::test]
fn a_click_on_an_arrow_over_a_card_pages_the_row_and_opens_nothing(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let arrow = rig.bounds("work-related-row-on").expect("the arrow on");
    let at = arrow.center();
    let under = (0..14).find(|&ix| {
        let id: &'static str = Box::leak(format!("work-related-{ix}").into_boxed_str());
        rig.bounds(id).is_some_and(|b| b.contains(&at))
    });
    assert!(under.is_some(), "the arrow sits over a card");
    let (view, max) = (
        row.scroll().bounds().size.width,
        row.scroll().max_offset().x,
    );
    rig.cx.simulate_click(at, Modifiers::none());
    rig.draw();
    assert!(routes.lock().unwrap().is_empty(), "no card opened");
    assert_eq!(row.scroll().offset().x, paged(px(0.0), view, max, 1.0));
    // And back, over a card too.
    rig.click("work-related-row-back");
    assert!(routes.lock().unwrap().is_empty(), "no card opened");
    assert_eq!(row.scroll().offset().x, px(0.0));
}

#[gpui::test]
fn a_press_on_an_arrow_never_drags_the_row(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let at = rig
        .bounds("work-related-row-on")
        .expect("the arrow")
        .center();
    press(&mut rig, at);
    drag_to(&mut rig, at - point(px(80.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, px(0.0), "the row stayed");
    release(&mut rig, at - point(px(80.0), px(0.0)));
}

#[gpui::test]
fn a_drag_moves_the_row_with_the_pointer_and_its_let_go_opens_nothing(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let now = clock(&mut rig);
    let from = card_centre(&mut rig, 2);
    assert!(!rig.has("work-related-row-back"));
    press(&mut rig, from);
    for (i, dx) in [3.0, 30.0, 70.0, 120.0].into_iter().enumerate() {
        now.set(now.get() + Duration::from_millis(16));
        drag_to(&mut rig, from - point(px(dx), px(0.0)));
        if i > 0 {
            // Past the slop, the row is where the pointer took it.
            assert_eq!(row.scroll().offset().x, px(-dx), "after {dx} px");
        }
    }
    assert!(
        rig.has("work-related-row-back"),
        "the arrow back comes while dragging"
    );
    // Held still before the let-go: no glide.
    now.set(now.get() + Duration::from_millis(200));
    release(&mut rig, from - point(px(120.0), px(0.0)));
    assert!(
        routes.lock().unwrap().is_empty(),
        "the let-go opened nothing"
    );
    assert!(!row.gliding());
    assert_eq!(row.scroll().offset().x, px(-120.0));
    // The next click opens a card again.
    let at = card_centre(&mut rig, 3);
    rig.cx.simulate_click(at, Modifiers::none());
    rig.draw();
    assert_eq!(
        routes.lock().unwrap().len(),
        1,
        "a click after a drag opens"
    );
}

#[gpui::test]
fn a_drag_stops_at_the_ends_of_the_row(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let from = card_centre(&mut rig, 1);
    press(&mut rig, from);
    drag_to(&mut rig, from + point(px(200.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, px(0.0), "nothing before the start");
    drag_to(&mut rig, from - point(px(20_000.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, -row.scroll().max_offset().x);
    assert!(
        !rig.has("work-related-row-on"),
        "the arrow on goes at the end"
    );
    release(&mut rig, from - point(px(20_000.0), px(0.0)));
}

#[gpui::test]
fn a_press_that_barely_moves_is_still_a_click(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let from = card_centre(&mut rig, 1);
    press(&mut rig, from);
    drag_to(&mut rig, from - point(px(3.0), px(0.0)));
    release(&mut rig, from - point(px(3.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, px(0.0), "the row did not move");
    assert_eq!(routes.lock().unwrap().len(), 1, "the card opened");
}

/// Flings the row: a quick drag let go while moving. Gives the offset
/// at the let-go and once the glide, if any, is over.
fn fling(rig: &mut Rig<'_>, row: &CoverRow) -> (Pixels, Pixels) {
    let now = clock(rig);
    let from = card_centre(rig, 3);
    press(rig, from);
    for dx in [20.0, 40.0, 60.0, 80.0] {
        now.set(now.get() + Duration::from_millis(16));
        drag_to(rig, from - point(px(dx), px(0.0)));
    }
    release(rig, from - point(px(80.0), px(0.0)));
    let let_go = row.scroll().offset().x;
    for _ in 0..200 {
        now.set(now.get() + Duration::from_millis(16));
        rig.cx.update(gpui::Window::simulate_next_frame);
        rig.draw();
    }
    (let_go, row.scroll().offset().x)
}

#[gpui::test]
fn a_fling_glides_on_after_the_let_go(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let (let_go, after) = fling(&mut rig, &row);
    assert_eq!(let_go, px(-80.0));
    // About 1250 px a second, gliding for about 400 px more.
    assert!(
        after < let_go - px(200.0),
        "{after:?} glided on from {let_go:?}"
    );
    assert!(!row.gliding(), "the glide ended");
}

#[gpui::test]
fn with_reduced_motion_a_fling_stops_at_the_let_go(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let (let_go, after) = fling(&mut rig, &row);
    assert_eq!(let_go, px(-80.0));
    assert_eq!(after, let_go, "no glide");
}

#[gpui::test]
fn a_press_that_catches_a_glide_opens_nothing(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let now = clock(&mut rig);
    let from = card_centre(&mut rig, 3);
    press(&mut rig, from);
    for dx in [20.0, 40.0, 60.0, 80.0] {
        now.set(now.get() + Duration::from_millis(16));
        drag_to(&mut rig, from - point(px(dx), px(0.0)));
    }
    release(&mut rig, from - point(px(80.0), px(0.0)));
    assert!(row.gliding());
    let at = card_centre(&mut rig, 4);
    rig.cx.simulate_click(at, Modifiers::none());
    rig.draw();
    assert!(!row.gliding(), "the press stopped it");
    assert!(routes.lock().unwrap().is_empty(), "and opened nothing");
}

#[gpui::test]
fn the_bar_shows_under_an_overflowing_row_while_the_pointer_is_over_it(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    assert_eq!(row.thumb(), None, "hidden with the pointer elsewhere");
    let strip = rig.bounds("work-related-row-strip").expect("the strip");
    let card = rig.bounds("work-related-0").expect("a card");
    rig.cx
        .simulate_mouse_move(strip.center(), None, Modifiers::none());
    rig.draw();
    let thumb = row.thumb().expect("shown under the pointer");
    assert!(
        thumb.top() >= card.bottom() - px(0.5),
        "{thumb:?} under {card:?}"
    );
    assert!(
        (thumb.left() - strip.left() - crate::ui::FOCUS_RING).abs() < px(1.0),
        "at the start: {thumb:?} {strip:?}"
    );
    assert!(
        thumb.size.width < strip.size.width / 2.0,
        "a part of the row in view"
    );
    rig.cx
        .simulate_mouse_move(point(px(5.0), px(5.0)), None, Modifiers::none());
    rig.draw();
    assert_eq!(row.thumb(), None, "hidden again");
}

#[gpui::test]
fn a_row_that_fits_has_no_bar(cx: &mut TestAppContext) {
    let fake = fake();
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        1600.0,
        3200.0,
        key(tracker::MediaKind::Anime, 1),
    );
    let row = rig
        .view
        .update(rig.cx, |v, _| v.tracked().related_row().clone());
    let at = card_centre(&mut rig, 0);
    rig.cx.simulate_mouse_move(at, None, Modifiers::none());
    rig.draw();
    assert_eq!(row.thumb(), None);
    // Nor does a drag move it, and the press stays a click.
    let routes = routes(&mut rig);
    press(&mut rig, at);
    drag_to(&mut rig, at - point(px(50.0), px(0.0)));
    release(&mut rig, at - point(px(50.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, px(0.0));
    assert_eq!(routes.lock().unwrap().len(), 1);
}

#[gpui::test]
fn the_bars_thumb_drags_the_row_and_its_track_pages_it(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let strip = rig.bounds("work-related-row-strip").expect("the strip");
    rig.cx
        .simulate_mouse_move(strip.center(), None, Modifiers::none());
    rig.draw();
    let thumb = row.thumb().expect("the bar");
    let at = thumb.center();
    rig.cx.simulate_mouse_move(at, None, Modifiers::none());
    rig.draw();
    let wide = row.thumb().expect("the bar");
    assert!(
        wide.size.height > thumb.size.height,
        "wider under the pointer"
    );
    press(&mut rig, at);
    drag_to(&mut rig, at + point(px(100.0), px(0.0)));
    let x = row.scroll().offset().x;
    assert!(x < px(0.0), "the row went on");
    let moved = row.thumb().expect("the bar while dragged").left() - wide.left();
    assert!(
        (moved - px(100.0)).abs() < px(1.0),
        "the thumb kept up: {moved:?}"
    );
    drag_to(&mut rig, at + point(px(10_000.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, -row.scroll().max_offset().x);
    release(&mut rig, at + point(px(10_000.0), px(0.0)));
    assert!(routes.lock().unwrap().is_empty());
    assert_eq!(row.thumb(), None, "let go away from the row");
    // A press on the track before the thumb pages back.
    rig.cx
        .simulate_mouse_move(strip.center(), None, Modifiers::none());
    rig.draw();
    let thumb = row.thumb().expect("the bar");
    let track = point(thumb.left() - px(20.0), thumb.center().y);
    let end = row.scroll().offset().x;
    rig.cx.simulate_mouse_move(track, None, Modifiers::none());
    rig.cx.simulate_click(track, Modifiers::none());
    rig.draw();
    let (view, max) = (
        row.scroll().bounds().size.width,
        row.scroll().max_offset().x,
    );
    assert_eq!(row.scroll().offset().x, paged(end, view, max, -1.0));
}

#[gpui::test]
fn after_a_drag_the_keys_still_walk_the_row_from_the_card_pressed(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    // A clock that stands still: the let-go has no speed to glide on.
    let _now = clock(&mut rig);
    let from = card_centre(&mut rig, 2);
    press(&mut rig, from);
    drag_to(&mut rig, from - point(px(60.0), px(0.0)));
    release(&mut rig, from - point(px(60.0), px(0.0)));
    assert_eq!(row.scroll().offset().x, px(-60.0), "the drag stays put");
    let focused = |rig: &mut Rig<'_>| {
        (0..14).find(|&ix| {
            let h = rig.cx.update(|_, cx| row.handle(ix, cx));
            rig.cx.update(|window, _| h.is_focused(window))
        })
    };
    assert_eq!(focused(&mut rig), Some(2));
    rig.cx.simulate_keystrokes("right");
    rig.draw();
    assert_eq!(focused(&mut rig), Some(3));
    // Still one stop for Tab: out of the row, and back at card 3.
    rig.cx.update(gpui::Window::focus_next);
    rig.draw();
    assert_eq!(focused(&mut rig), None);
    rig.cx.update(gpui::Window::focus_prev);
    rig.draw();
    assert_eq!(focused(&mut rig), Some(3));
}

#[gpui::test]
fn another_button_mid_drag_ends_it_and_the_left_let_go_opens_nothing(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let _now = clock(&mut rig);
    let from = card_centre(&mut rig, 2);
    let to = from - point(px(60.0), px(0.0));
    press(&mut rig, from);
    drag_to(&mut rig, to);
    assert_eq!(row.scroll().offset().x, px(-60.0));
    rig.cx
        .simulate_mouse_down(to, MouseButton::Right, Modifiers::none());
    rig.cx
        .simulate_mouse_up(to, MouseButton::Right, Modifiers::none());
    rig.draw();
    rig.cx.simulate_mouse_move(to, None, Modifiers::none());
    rig.draw();
    release(&mut rig, to);
    assert!(
        routes.lock().unwrap().is_empty(),
        "the left let-go opened nothing"
    );
    assert_eq!(
        row.scroll().offset().x,
        px(-60.0),
        "the row stays where the drag left it"
    );
}

#[gpui::test]
fn a_press_on_a_card_cut_off_at_the_edge_does_not_pull_it_in_while_dragging(
    cx: &mut TestAppContext,
) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let _now = clock(&mut rig);
    // The first card half out past the row's start.
    let card = rig.bounds("work-related-0").expect("the first card");
    let half = -card.size.width / 2.0;
    row.scroll().set_offset(point(half, px(0.0)));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    let strip = rig.bounds("work-related-row-strip").expect("the strip");
    let card = rig.bounds("work-related-0").expect("the first card");
    assert!(card.left() < strip.left(), "{card:?} starts out of view");
    let from = point(card.right() - px(10.0), card.top() + px(20.0));
    press(&mut rig, from);
    assert_eq!(
        row.scroll().offset().x,
        half,
        "the press did not pull it in"
    );
    drag_to(&mut rig, from - point(px(30.0), px(0.0)));
    assert_eq!(
        row.scroll().offset().x,
        half - px(30.0),
        "the row follows the pointer only"
    );
    release(&mut rig, from - point(px(30.0), px(0.0)));
    rig.draw();
    assert_eq!(
        row.scroll().offset().x,
        half - px(30.0),
        "nor after the let-go"
    );
}

#[gpui::test]
fn a_release_lost_outside_the_window_leaves_the_row_be(cx: &mut TestAppContext) {
    let (mut rig, row) = many_rig(cx, 1600.0, 3200.0);
    let routes = routes(&mut rig);
    let _now = clock(&mut rig);
    let from = card_centre(&mut rig, 2);
    press(&mut rig, from);
    drag_to(&mut rig, from - point(px(60.0), px(0.0)));
    // The button let go outside the window: no up event, and the pointer
    // comes back with no button held.
    rig.cx
        .simulate_mouse_move(from - point(px(200.0), px(0.0)), None, Modifiers::none());
    rig.draw();
    assert_eq!(row.scroll().offset().x, px(-60.0), "the row stayed put");
    rig.cx
        .simulate_mouse_move(from - point(px(400.0), px(0.0)), None, Modifiers::none());
    rig.draw();
    assert_eq!(
        row.scroll().offset().x,
        px(-60.0),
        "a plain move drags nothing"
    );
    let at = card_centre(&mut rig, 3);
    rig.cx.simulate_click(at, Modifiers::none());
    rig.draw();
    assert_eq!(
        routes.lock().unwrap().len(),
        1,
        "the next click opens a card"
    );
}
