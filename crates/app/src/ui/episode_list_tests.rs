// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Episodes tab's list on the tracker's work page: its tiers, its
//! scrollbar and its tools, drawn as the root draws the page. Every
//! title and number is fictional.

use gpui::{Bounds, Modifiers, MouseButton, TestAppContext, point, px};

use super::*;
use crate::ui::work_details::tests::{Rig, runner_at};

/// Where the scrollbar's parts were drawn last.
fn geometry(rig: &mut Rig<'_>) -> scrollbar::Geometry {
    rig.view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().drawn())
        .expect("the scrollbar is drawn")
}

/// The page's viewport.
fn page(rig: &mut Rig<'_>) -> Bounds<Pixels> {
    rig.bounds("remote-work").expect("the page")
}

/// Where episode `n`'s row is, if it is drawn.
fn row_bounds(rig: &mut Rig<'_>, n: u32) -> Option<Bounds<Pixels>> {
    let id: &'static str = Box::leak(format!("work-row-{n}").into_boxed_str());
    rig.bounds(id)
}

/// Whether episode `n`'s row is drawn whole inside the viewport.
fn in_view(rig: &mut Rig<'_>, n: u32) -> bool {
    let view = page(rig);
    row_bounds(rig, n)
        .is_some_and(|b| b.top() >= view.top() - px(0.5) && b.bottom() <= view.bottom() + px(0.5))
}

/// The episode whose row holds the viewport's line `y`.
fn row_under(rig: &mut Rig<'_>, y: Pixels) -> Option<u32> {
    let (from, to) = rig.view.read_with(rig.cx, |v, _| v.nav().drawn());
    let items = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    items[from..to]
        .iter()
        .filter_map(|i| i.row()?.number)
        .find(|n| row_bounds(rig, *n).is_some_and(|b| b.top() <= y && y < b.bottom()))
}

fn offset(rig: &mut Rig<'_>) -> Pixels {
    rig.view
        .read_with(rig.cx, |v, _| v.scroll_handle().offset().y)
}

fn set_offset(rig: &mut Rig<'_>, y: f32) {
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll_handle());
    scroll.set_offset(point(px(0.0), px(y)));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    rig.draw();
}

/// The list's tier, and which of its parts are drawn.
fn drawn(rig: &mut Rig<'_>) -> (Option<Tier>, [bool; 4]) {
    let tier = rig.view.read_with(rig.cx, |v, _| v.nav().tier());
    let parts = ["work-scrollbar", "work-jump", "work-range", "work-next"].map(|p| rig.has(p));
    (tier, parts)
}

/// Checks the list and its tools sit inside the centred content box.
fn centred(rig: &mut Rig<'_>) {
    let banner = rig.bounds("work-banner").expect("the banner");
    let margins = (banner.left() - rig.left, rig.right - banner.right());
    assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
    for part in [
        "work-list",
        "work-episode-tools",
        "work-jump",
        "work-range",
        "work-next",
    ] {
        if let Some(b) = rig.bounds(part) {
            assert!(
                b.left() >= banner.left() - px(0.5) && b.right() <= banner.right() + px(0.5),
                "{part}: {b:?} outside {banner:?}"
            );
        }
    }
    let list = rig.bounds("work-list").expect("the list");
    assert!(list.size.width <= px(LIST_MAX) + px(0.5), "{list:?}");
}

#[gpui::test]
fn a_season_on_a_wide_window_is_the_rows_alone(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 6, 12, (2560.0, 1440.0));
    assert_eq!(drawn(&mut rig), (Some(Tier::Plain), [false; 4]));
    assert!(!rig.has("work-episode-tools"));
    assert!(
        rig.has("work-row-state-7"),
        "the next one is marked in its row"
    );
    centred(&mut rig);
}

#[gpui::test]
fn a_season_on_the_smallest_window_is_the_rows_alone(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 6, 12, (880.0, 600.0));
    assert_eq!(drawn(&mut rig), (Some(Tier::Plain), [false; 4]));
    centred(&mut rig);
}

#[gpui::test]
fn sixty_episodes_get_the_scrollbar_and_the_next_button(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 30, 60, (2560.0, 1440.0));
    assert_eq!(
        drawn(&mut rig),
        (Some(Tier::Bar), [true, false, false, true])
    );
    centred(&mut rig);
}

#[gpui::test]
fn sixty_episodes_on_the_smallest_window_get_the_same(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 30, 60, (880.0, 600.0));
    assert_eq!(
        drawn(&mut rig),
        (Some(Tier::Bar), [true, false, false, true])
    );
    centred(&mut rig);
}

#[gpui::test]
fn a_long_runner_gets_every_tool(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (2560.0, 1440.0));
    assert_eq!(drawn(&mut rig), (Some(Tier::Full), [true; 4]));
    centred(&mut rig);
}

#[gpui::test]
fn a_long_runner_on_the_smallest_window_gets_every_tool(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (880.0, 600.0));
    assert_eq!(drawn(&mut rig), (Some(Tier::Full), [true; 4]));
    centred(&mut rig);
}

#[test]
fn the_tiers_go_by_the_rows_and_the_viewport() {
    assert_eq!(tier(24, 24, 600.0), Tier::Plain);
    // Thirty rows fit a tall viewport whole, not a short one.
    assert_eq!(tier(30, 30, 1400.0), Tier::Plain);
    assert_eq!(tier(30, 30, 600.0), Tier::Bar);
    assert_eq!(tier(100, 100, 600.0), Tier::Bar);
    assert_eq!(tier(101, 101, 600.0), Tier::Full);
}

#[gpui::test]
fn dragging_lands_on_the_first_and_the_last_episode_at_the_ends(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let g = geometry(&mut rig);
    let x = g.track.center().x;
    let top = g.track.top() - px(4.0);
    rig.cx
        .simulate_mouse_down(point(x, top), MouseButton::Left, Modifiers::none());
    rig.draw();
    rig.draw();
    assert!(
        rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().dragging())
    );
    assert!(rig.has("scrollbar-bubble"));
    let items = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    let f = rig
        .view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().hovered())
        .expect("hovered");
    assert_eq!(row_at(&items, f).and_then(|r| r.number), Some(1));
    assert!(in_view(&mut rig, 1), "episode 1 at the top");
    let bottom = geometry(&mut rig).track.bottom() + px(4.0);
    rig.cx
        .simulate_mouse_move(point(x, bottom), MouseButton::Left, Modifiers::none());
    rig.draw();
    rig.draw();
    let f = rig
        .view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().hovered())
        .expect("hovered");
    assert_eq!(row_at(&items, f).and_then(|r| r.number), Some(1131));
    assert!(in_view(&mut rig, 1131), "episode 1131 at the bottom");
    rig.cx
        .simulate_mouse_up(point(x, bottom), MouseButton::Left, Modifiers::none());
    rig.draw();
    assert!(
        !rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().dragging())
    );
}

#[gpui::test]
fn a_click_on_the_track_goes_there(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 100, 1131, (1600.0, 900.0));
    let g = geometry(&mut rig);
    let middle = g.track.top() + g.track.size.height / 2.0;
    rig.cx
        .simulate_click(point(g.track.center().x, middle), Modifiers::none());
    rig.draw();
    rig.draw();
    // Half way down 1 131 rows: episode 566, in the viewport's middle.
    let view = page(&mut rig);
    let centre = view.top() + view.size.height / 2.0;
    assert_eq!(row_under(&mut rig, centre), Some(566));
}

#[gpui::test]
fn the_bubble_names_the_episode_under_the_pointer(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let before = offset(&mut rig);
    let g = geometry(&mut rig);
    let y = g.track.top() + g.track.size.height * 0.25;
    rig.cx
        .simulate_mouse_move(point(g.track.center().x, y), None, Modifiers::none());
    rig.draw();
    assert!(rig.has("scrollbar-bubble") && rig.has("scrollbar-bubble-name"));
    let bubble = rig.bounds("scrollbar-bubble").unwrap();
    assert!(
        bubble.top() <= y && y <= bubble.bottom(),
        "beside the pointer"
    );
    assert!(bubble.right() < g.track.left(), "left of the track");
    let items = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    let f = rig
        .view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().hovered())
        .unwrap();
    // A quarter of 1 131: the 283rd episode.
    assert_eq!(row_at(&items, f).and_then(|r| r.number), Some(283));
    assert_eq!(offset(&mut rig), before, "hovering does not scroll");
    // The track widens under the pointer.
    assert_eq!(geometry(&mut rig).track.size.width, px(scrollbar::WIDE));
    // Away from it, the bubble goes.
    rig.cx
        .simulate_mouse_move(point(px(10.0), y), None, Modifiers::none());
    rig.draw();
    assert!(!rig.has("scrollbar-bubble"));
    assert_eq!(
        geometry(&mut rig).track.size.width,
        px(scrollbar::IDLE_TRACK)
    );
}

#[gpui::test]
fn the_track_fills_to_the_last_watched_and_ticks_the_next(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 500, 1131, (1600.0, 900.0));
    let g = geometry(&mut rig);
    let len = g.track.size.height;
    let at = g.track.top() + len * (500.0 / 1131.0);
    let filled = g.filled.expect("filled");
    assert!(
        (filled.bottom() - at).abs() < px(0.5),
        "{filled:?} to {at:?}"
    );
    assert_eq!(filled.top(), g.track.top());
    // The next one, episode 501, starts where the watched end.
    let tick = g.tick.expect("ticked");
    assert!((tick - at).abs() < px(0.5), "{tick:?} at {at:?}");
}

/// Types `text` in the jump field and presses Enter.
fn jump(rig: &mut Rig<'_>, text: &str) {
    set_offset(rig, 0.0);
    let field = rig.view.read_with(rig.cx, |v, _| v.nav().field().clone());
    rig.cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(field.read(cx), cx);
        window.focus(&focus, cx);
        field.update(cx, crate::ui::input::TextField::clear);
    });
    rig.draw();
    rig.cx.simulate_input(text);
    rig.cx.simulate_keystrokes("enter");
    rig.draw();
    rig.draw();
}

#[gpui::test]
fn the_jump_field_goes_to_the_number_typed(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (1600.0, 900.0));
    jump(&mut rig, "500");
    assert!(in_view(&mut rig, 500));
    let view = page(&mut rig);
    let third = view.top() + view.size.height / 3.0;
    let row = row_bounds(&mut rig, 500).unwrap();
    assert!((row.top() - third).abs() <= px(1.0), "{row:?} at {third:?}");
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.nav().flash()),
        Some(499)
    );
}

#[gpui::test]
fn a_number_past_the_end_goes_to_the_last_episode(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (1600.0, 900.0));
    jump(&mut rig, "5000");
    assert!(in_view(&mut rig, 1131));
    let shown = rig
        .view
        .read_with(rig.cx, |v, cx| v.nav().field().read(cx).text().to_owned());
    assert_eq!(shown, "1131", "the field shows where it went");
    jump(&mut rig, "0");
    assert!(in_view(&mut rig, 1), "and before the start, to the first");
}

#[gpui::test]
fn what_is_not_a_number_does_not_move_the_list(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (1600.0, 900.0));
    jump(&mut rig, "abc");
    assert_eq!(offset(&mut rig), px(0.0));
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.nav().flash()), None);
}

#[gpui::test]
fn the_range_menu_goes_to_the_start_of_a_run(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (1600.0, 900.0));
    set_offset(&mut rig, 0.0);
    let labels = rig.view.read_with(rig.cx, |v, _| {
        ranges(&v.nav().items())
            .into_iter()
            .map(|(_, l)| l.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(labels.len(), 12);
    assert_eq!(labels[0], "1\u{2013}100");
    assert_eq!(labels[11], "1101\u{2013}1131");
    rig.click("work-range");
    rig.click("work-range-option-3");
    rig.draw();
    let view = page(&mut rig);
    let row = row_bounds(&mut rig, 301).expect("episode 301 is drawn");
    assert!(
        (row.top() - view.top()).abs() <= px(1.0),
        "{row:?} at the top"
    );
    let chosen = rig
        .view
        .read_with(rig.cx, |v, cx| v.nav().range().read(cx).selected());
    assert_eq!(chosen, Some(3), "the menu shows the run in view");
}

#[gpui::test]
fn the_next_button_goes_to_the_next_episode(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (1600.0, 900.0));
    set_offset(&mut rig, 0.0);
    assert!(!in_view(&mut rig, 1124));
    rig.click("work-next");
    rig.draw();
    assert!(in_view(&mut rig, 1124));
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.nav().flash()),
        Some(1123)
    );
}

#[gpui::test]
fn the_list_moves_with_page_keys_and_its_ends(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let focus = rig.view.read_with(rig.cx, |v, _| v.nav().focus().clone());
    rig.cx.update(|window, cx| window.focus(&focus, cx));
    let before = offset(&mut rig);
    rig.cx.simulate_keystrokes("pagedown");
    rig.draw();
    let page_h = page(&mut rig).size.height;
    assert_eq!(offset(&mut rig), before - (page_h - px(ROW_H)));
    rig.cx.simulate_keystrokes("pageup");
    rig.draw();
    assert_eq!(offset(&mut rig), before);
    rig.cx.simulate_keystrokes("end");
    rig.draw();
    rig.draw();
    assert!(in_view(&mut rig, 1131));
    rig.cx.simulate_keystrokes("home");
    rig.draw();
    rig.draw();
    assert!(in_view(&mut rig, 1));
}

#[gpui::test]
fn the_lists_strings_are_in_every_language(cx: &mut TestAppContext) {
    use crate::i18n::{I18n, Translate as _};
    crate::ui::library::tests::init(cx);
    let keys = [
        "work-list-title",
        "work-list-aired",
        "work-list-released",
        "work-jump-episode",
        "work-jump-chapter",
        "work-jump-go",
        "work-range",
        "work-next-row",
        "work-bubble-episode",
        "work-bubble-chapter",
    ];
    let words = |lang: &str, cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.set_global(I18n::new(lang));
            keys.map(|k| cx.t(k).to_string())
        })
    };
    let (en, es) = (words("en", cx), words("es", cx));
    for (k, (a, b)) in keys.iter().zip(en.iter().zip(&es)) {
        assert!(!a.is_empty() && a != k, "{k} in English");
        assert!(!b.is_empty() && b != k, "{k} in Spanish");
    }
    assert_ne!(en[3], es[3], "translated, not copied");
}
