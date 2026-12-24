// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests of the Year control on its own.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, div, point, px, size,
};

use super::*;

/// The control `top` down a window, under the app's window root and its
/// Tab handling, with a control after it.
struct Host {
    picker: Entity<YearPicker>,
    top: Pixels,
    focus: gpui::FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        crate::ui::window_root(div().track_focus(&self.focus), &theme)
            .size_full()
            .pt(self.top)
            .pl(px(20.0))
            .flex()
            .gap(px(8.0))
            .items_start()
            .child(div().w(px(160.0)).child(self.picker.clone()))
            .child(crate::ui::chip(
                "after",
                "After".into(),
                false,
                cx,
                |_, _, _| {},
            ))
    }
}

fn labels() -> YearLabels {
    YearLabels {
        any: "Any".into(),
        this_year: "This year".into(),
        upcoming: "Upcoming".into(),
    }
}

fn hosted(
    chosen: YearPick,
    top: f32,
    size_: (f32, f32),
    cx: &mut TestAppContext,
) -> (Entity<YearPicker>, &mut VisualTestContext) {
    let (_, picker, cx) = hosted_in(chosen, top, size_, cx);
    (picker, cx)
}

fn hosted_in(
    chosen: YearPick,
    top: f32,
    (w, h): (f32, f32),
    cx: &mut TestAppContext,
) -> (Entity<Host>, Entity<YearPicker>, &mut VisualTestContext) {
    crate::ui::library::tests::init(cx);
    cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
    let (host, cx) = cx.add_window_view(move |_, cx| Host {
        focus: cx.focus_handle(),
        picker: cx.new(|cx| {
            let mut p = YearPicker::new("year", labels(), |d, _| format!("{d}s").into(), cx);
            p.set_years((1940..=2027).rev().collect(), 2026, cx);
            p.set_chosen(chosen, cx);
            p
        }),
        top: px(top),
    });
    cx.simulate_resize(size(px(w), px(h)));
    // Focus moves are reported only in an active window, as the app's.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let picker = host.read_with(cx, |h, _| h.picker.clone());
    cx.update(|window, cx| window.focus(&picker.read(cx).focus_handle(cx), cx));
    (host, picker, cx)
}

fn picks(picker: &Entity<YearPicker>, cx: &mut VisualTestContext) -> Rc<RefCell<Vec<YearPick>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_, cx| {
        cx.subscribe(picker, move |_, YearEvent::Picked(p), _| {
            sink.borrow_mut().push(*p);
        })
        .detach();
    });
    seen
}

/// Whether `selector` is drawn wholly inside the list's viewport.
fn in_view(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    let list = cx.debug_bounds("year-list").expect("the list is drawn");
    cx.debug_bounds(selector)
        .is_some_and(|b| b.top() >= list.top() - px(0.5) && b.bottom() <= list.bottom() + px(0.5))
}

fn open(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    // The scroll to the chosen year lands on the frame after the first.
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn it_opens_with_the_chosen_year_in_view(cx: &mut TestAppContext) {
    for year in [2026, 1985, 1940] {
        let (_, cx) = hosted(YearPick::Year(year), 20.0, (600.0, 600.0), cx);
        open(cx);
        // Selectors are static; a test may leak a few.
        let row = format!("year-year-{year}").leak();
        assert!(in_view(cx, row), "{year} is in view");
        let menu = cx.debug_bounds("year-menu").expect("the menu");
        assert!(menu.bottom() <= px(600.0), "inside the window: {menu:?}");
        cx.simulate_keystrokes("escape");
    }
}

#[gpui::test]
fn the_quick_picks_report_their_choice(cx: &mut TestAppContext) {
    let (picker, cx) = hosted(YearPick::Any, 20.0, (600.0, 600.0), cx);
    let seen = picks(&picker, cx);
    let click = |cx: &mut VisualTestContext, s: &'static str| {
        let b = cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
        cx.simulate_click(b.center(), Modifiers::none());
        cx.run_until_parked();
    };
    for (pill, label) in [
        ("year-this-year", "2026"),
        ("year-upcoming", "Upcoming"),
        ("year-any", "Any"),
    ] {
        click(cx, "year");
        click(cx, pill);
        assert_eq!(picker.read_with(cx, |p, _| p.label()), label);
    }
    assert_eq!(
        *seen.borrow(),
        [YearPick::Year(2026), YearPick::Upcoming, YearPick::Any]
    );
    // A year from the list.
    click(cx, "year");
    click(cx, "year-year-2027");
    assert_eq!(seen.borrow().last(), Some(&YearPick::Year(2027)));
    assert!(!picker.read_with(cx, |p, _| p.is_open()));
}

#[gpui::test]
fn this_year_is_marked_by_a_dot_and_no_words(cx: &mut TestAppContext) {
    let (_, cx) = hosted(YearPick::Upcoming, 20.0, (600.0, 600.0), cx);
    open(cx);
    let dot = cx.debug_bounds("year-now").expect("the dot");
    let row = cx.debug_bounds("year-year-2026").expect("this year's row");
    assert!(row.contains(&dot.center()), "{dot:?} in {row:?}");
    // Nothing but the rule between the quick picks and the years.
    let pill = cx.debug_bounds("year-upcoming").expect("the pill");
    let list = cx.debug_bounds("year-list").expect("the list");
    assert!(list.top() < pill.bottom() + px(20.0), "no note between");
}

#[gpui::test]
fn the_keyboard_moves_through_the_years_and_the_quick_picks(cx: &mut TestAppContext) {
    let (picker, cx) = hosted(YearPick::Year(2026), 20.0, (600.0, 600.0), cx);
    let seen = picks(&picker, cx);
    open(cx);
    // On 2026: down to 2025, picked.
    cx.simulate_keystrokes("down enter");
    assert_eq!(*seen.borrow(), [YearPick::Year(2025)]);
    // Up past the newest year reaches the quick picks.
    open(cx);
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert!(in_view(cx, "year-year-2027"));
    cx.simulate_keystrokes("up right right enter");
    assert_eq!(seen.borrow().last(), Some(&YearPick::Upcoming));
    // From Upcoming the cursor opens on it; left goes to This year.
    open(cx);
    cx.simulate_keystrokes("left space");
    assert_eq!(seen.borrow().last(), Some(&YearPick::Year(2026)));
    // End goes to the oldest year, in view.
    open(cx);
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert!(in_view(cx, "year-year-1940"));
    cx.simulate_keystrokes("enter");
    assert_eq!(seen.borrow().last(), Some(&YearPick::Year(1940)));
    // Escape closes without a pick.
    open(cx);
    cx.simulate_keystrokes("down escape");
    assert!(!picker.read_with(cx, |p, _| p.is_open()));
    assert_eq!(seen.borrow().len(), 4);
    assert_eq!(
        picker.read_with(cx, |p, _| p.chosen()),
        YearPick::Year(1940)
    );
}

#[gpui::test]
fn typing_digits_goes_to_a_year(cx: &mut TestAppContext) {
    let (picker, cx) = hosted(YearPick::Any, 20.0, (600.0, 600.0), cx);
    let seen = picks(&picker, cx);
    open(cx);
    // "19" is the newest year of the 1900s, "198" of the 1980s.
    cx.simulate_keystrokes("1 9");
    cx.run_until_parked();
    assert!(in_view(cx, "year-year-1999"));
    cx.simulate_keystrokes("8 5 enter");
    assert_eq!(*seen.borrow(), [YearPick::Year(1985)]);
    // A pause starts over: "2" alone is 2027, not 1982.
    open(cx);
    cx.simulate_keystrokes("1 9 8");
    cx.executor().advance_clock(TYPE_RESET);
    cx.run_until_parked();
    cx.simulate_keystrokes("2 enter");
    assert_eq!(seen.borrow().last(), Some(&YearPick::Year(2027)));
    // A digit that continues nothing starts over from itself: "2027"
    // then "1" is 1999, the newest year starting with 1.
    open(cx);
    cx.simulate_keystrokes("2 0 2 7 1 enter");
    assert_eq!(seen.borrow().last(), Some(&YearPick::Year(1999)));
}

#[gpui::test]
fn a_click_outside_closes_without_a_change(cx: &mut TestAppContext) {
    let (picker, cx) = hosted(YearPick::Year(2001), 20.0, (600.0, 600.0), cx);
    let seen = picks(&picker, cx);
    open(cx);
    cx.simulate_click(point(px(590.0), px(590.0)), Modifiers::none());
    cx.run_until_parked();
    assert!(!picker.read_with(cx, |p, _| p.is_open()));
    assert!(seen.borrow().is_empty());
}

#[gpui::test]
fn a_narrow_window_keeps_the_menu_inside_it(cx: &mut TestAppContext) {
    // 880 by 600, the trigger part way down: the menu fits below or above.
    for top in [120.0, 420.0] {
        let (_, cx) = hosted(YearPick::Year(1990), top, (880.0, 600.0), cx);
        open(cx);
        let menu = cx.debug_bounds("year-menu").expect("the menu");
        assert!(
            menu.top() >= px(0.0) && menu.bottom() <= px(600.0),
            "{top}: {menu:?}"
        );
        assert!(in_view(cx, "year-year-1990"), "{top}");
        // Wide enough for the three quick picks side by side.
        let any = cx.debug_bounds("year-any").unwrap();
        let upcoming = cx.debug_bounds("year-upcoming").unwrap();
        assert!((any.top() - upcoming.top()).abs() < px(0.5));
        assert!(upcoming.right() <= menu.right(), "{upcoming:?} {menu:?}");
        cx.simulate_keystrokes("escape");
    }
}

#[gpui::test]
fn tab_closes_the_menu_and_moves_on(cx: &mut TestAppContext) {
    let (picker, cx) = hosted(YearPick::Year(2001), 20.0, (600.0, 600.0), cx);
    let seen = picks(&picker, cx);
    open(cx);
    assert!(picker.read_with(cx, |p, _| p.is_open()));
    cx.simulate_keystrokes("tab");
    // Focus moves are reported when the window draws, as the app's does
    // at once.
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    cx.run_until_parked();
    assert!(!picker.read_with(cx, |p, _| p.is_open()), "Tab closes it");
    assert!(cx.debug_bounds("year-menu").is_none());
    let focused = cx.update(|window, cx| picker.read(cx).focus_handle(cx).is_focused(window));
    assert!(!focused, "and focus moved on");
    assert!(seen.borrow().is_empty(), "without a pick");
}

#[gpui::test]
fn the_menu_keeps_to_its_height_and_the_window_edge(cx: &mut TestAppContext) {
    // A tall window: the menu stops at its tallest.
    let (_, cx) = hosted(YearPick::Year(1990), 20.0, (600.0, 900.0), cx);
    open(cx);
    let menu = cx.debug_bounds("year-menu").expect("the menu");
    assert!(menu.size.height <= MENU_MAX + px(0.5), "{menu:?}");
    assert!(
        menu.size.height >= MENU_MAX - px(1.0),
        "it uses the room: {menu:?}"
    );
    assert!(
        cx.debug_bounds("year-list-scrollbar").is_some(),
        "a scrollbar"
    );
    // A short window, the trigger mid-way: the roomier side, kept EDGE
    // from the window's edge, and the year still in view.
    let (_, cx) = hosted(YearPick::Year(1990), 200.0, (880.0, 460.0), cx);
    open(cx);
    let menu = cx.debug_bounds("year-menu").expect("the menu");
    let trigger = cx.debug_bounds("year").expect("the trigger");
    assert!(menu.top() >= trigger.bottom(), "below, the roomier side");
    assert!(menu.bottom() <= px(460.0) - EDGE + px(0.5), "{menu:?}");
    assert!(
        menu.bottom() >= px(460.0) - EDGE - px(2.0),
        "and it fills the room: {menu:?}"
    );
    assert!(in_view(cx, "year-year-1990"));
}

#[gpui::test]
fn the_menu_closes_when_its_trigger_moves(cx: &mut TestAppContext) {
    let (host, picker, cx) = hosted_in(YearPick::Year(2010), 20.0, (600.0, 600.0), cx);
    open(cx);
    // A redraw in place keeps it open.
    host.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(picker.read_with(cx, |p, _| p.is_open()));
    host.update(cx, |h, cx| {
        h.top = px(120.0);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(!picker.read_with(cx, |p, _| p.is_open()));
}

#[test]
fn each_decade_opens_with_its_label() {
    let rows = rows_of(&[2027, 2026, 2020, 2019, 2010, 2009]);
    assert_eq!(
        rows,
        [
            Row::Decade(2020),
            Row::Year(0),
            Row::Year(1),
            Row::Year(2),
            Row::Decade(2010),
            Row::Year(3),
            Row::Year(4),
            Row::Decade(2000),
            Row::Year(5),
        ]
    );
}
