// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Episodes tab's list on the tracker's work page: its tiers, the
//! page's scrollbar as the list marks it, and its tools, drawn as the
//! root draws the page. Every title and number is fictional.

use gpui::{Bounds, Modifiers, MouseButton, TestAppContext, point, px};

use super::*;
use crate::ui::work_details::tests::{Rig, runner_at};

/// Where the page's scrollbar's parts were drawn last.
fn geometry(rig: &mut Rig<'_>) -> scrollbar::Geometry {
    rig.view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().drawn())
        .expect("the scrollbar is drawn")
}

/// Where the point `f` of the way down the list is on the page's track.
fn on_track(g: &scrollbar::Geometry, f: f32) -> Pixels {
    let (a, b) = g.span.expect("the list is marked on the track");
    g.along(a + (b - a) * f)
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

/// The list's tier, and which of its parts are drawn: the list marked on
/// the page's scrollbar, the jump field, the menu and the next button.
fn drawn(rig: &mut Rig<'_>) -> (Option<Tier>, [bool; 4]) {
    let tier = rig.view.read_with(rig.cx, |v, _| v.nav().tier());
    let marked = rig.view.read_with(rig.cx, |v, _| {
        v.nav()
            .bar()
            .borrow()
            .drawn()
            .is_some_and(|g| g.span.is_some())
    });
    let [jump, range, next] = ["work-jump", "work-range", "work-next"].map(|p| rig.has(p));
    (tier, [marked, jump, range, next])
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
    // Where the list begins on the page's track.
    let top = on_track(&g, 0.0);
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
    let middle = on_track(&g, 0.5);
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
    let y = on_track(&g, 0.25);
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
    let at = on_track(&g, 500.0 / 1131.0);
    let filled = g.filled.expect("filled");
    assert!(
        (filled.bottom() - at).abs() < px(0.5),
        "{filled:?} to {at:?}"
    );
    // From where the list begins, below the header's part of the track.
    assert!((filled.top() - on_track(&g, 0.0)).abs() < px(0.5));
    assert!(filled.top() > g.track.top());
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

#[gpui::test]
fn the_first_frame_of_the_tab_already_shows_the_next_episode(cx: &mut TestAppContext) {
    use crate::{
        services::catalog::inline_runner,
        ui::work_details::{
            Tab,
            tests::{NOW, fake, key, page as work_page, rig_with},
        },
    };
    let fake = fake();
    let mut p = work_page(tracker::MediaKind::Anime);
    p.episodes = (1..=1131)
        .map(|n| tracker::EpisodeInfo {
            number: n,
            title: None,
            airing_at: Some(NOW - 86_400 * u64::from(1231 - n)),
        })
        .collect();
    fake.put_page(1, p);
    fake.edit_work(1, |d| {
        d.card.media.episodes = None;
        d.card.next_airing = None;
        if let Some(e) = d.list_entry.as_mut() {
            e.progress.count = 1080;
        }
    });
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        1600.0,
        900.0,
        key(tracker::MediaKind::Anime, 1),
    );
    rig.view
        .update(rig.cx, |v, cx| v.pick_tab(Tab::Episodes, cx));
    rig.draw();
    let frames = rig.view.read_with(rig.cx, |v, _| v.nav().frames());
    let &(top, from, to) = frames.first().expect("the list was drawn");
    // Episode 1081 is the 1081st row: drawn, and inside the viewport, in
    // that very frame.
    assert!((from..to).contains(&1080), "drew {from}..{to}");
    let view = page(&mut rig);
    let y = px(top + 1080.0 * ROW_H);
    assert!(
        y >= view.top() && y + px(ROW_H) <= view.bottom(),
        "{y:?} in {view:?}"
    );
    assert!(frames.len() <= 2, "settled at once: {frames:?}");
}

/// A row numbered `n`, shown as `shown`.
fn numbered(n: Option<u32>, shown: &str) -> Item {
    Item::Row(Row {
        number: n,
        shown: shown.to_owned().into(),
        title: SharedString::default(),
        date: None,
        state: State::Open,
        note: None,
        chapter: None,
        watch: Watch::default(),
    })
}

fn hovered_row(rig: &mut Rig<'_>) -> Option<u32> {
    let items = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    let f = rig
        .view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().hovered())?;
    row_at(&items, f).and_then(|r| r.number)
}

/// The episode under the viewport's middle.
fn centred_row(rig: &mut Rig<'_>) -> Option<u32> {
    let view = page(rig);
    row_under(rig, view.top() + view.size.height / 2.0)
}

#[gpui::test]
fn a_drag_begun_with_the_lists_top_on_screen_stays_under_the_pointer(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    set_offset(&mut rig, 0.0);
    let g = geometry(&mut rig);
    let view = page(&mut rig);
    let list = rig.bounds("work-list").expect("the list");
    assert!(
        list.top() > view.top() + px(100.0) && list.top() < view.bottom(),
        "the list's top is on screen: {list:?}"
    );
    let x = g.track.center().x;
    let y = on_track(&g, 0.3);
    rig.cx
        .simulate_mouse_down(point(x, y), MouseButton::Left, Modifiers::none());
    rig.draw();
    let pressed = hovered_row(&mut rig).expect("named");
    assert_eq!(
        centred_row(&mut rig),
        Some(pressed),
        "brought to the middle"
    );
    // The page scrolled, so the thumb is not where it was: the drag still
    // goes by the track and the page as they were when it began.
    assert_ne!(geometry(&mut rig).thumb, g.thumb);
    let grab = rig
        .view
        .read_with(rig.cx, |v, _| v.nav().bar().borrow().grab())
        .expect("held");
    assert_eq!(grab.geometry.thumb, g.thumb);
    // Not moving does not move it.
    for _ in 0..2 {
        rig.cx
            .simulate_mouse_move(point(x, y), MouseButton::Left, Modifiers::none());
        rig.draw();
        assert_eq!(hovered_row(&mut rig), Some(pressed));
        assert_eq!(centred_row(&mut rig), Some(pressed));
    }
    // Moving by 20 px moves by 20 px of the track it began on.
    let to = y + px(20.0);
    rig.cx
        .simulate_mouse_move(point(x, to), MouseButton::Left, Modifiers::none());
    rig.draw();
    let items = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    let along = g.in_span(g.fraction(to)).expect("over the list");
    let want = row_at(&items, along).and_then(|r| r.number);
    assert!(want > Some(pressed));
    assert_eq!(hovered_row(&mut rig), want, "the bubble names it");
    assert_eq!(centred_row(&mut rig), want, "and the list shows it");
    rig.cx
        .simulate_mouse_up(point(x, to), MouseButton::Left, Modifiers::none());
    rig.draw();
    assert!(
        rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().grab())
            .is_none()
    );
}

#[gpui::test]
fn a_move_without_the_button_ends_a_drag(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let g = geometry(&mut rig);
    let at = g.track.center();
    rig.cx
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    rig.draw();
    assert!(
        rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().dragging())
    );
    // The button came up outside the window.
    rig.cx.simulate_mouse_move(at, None, Modifiers::none());
    rig.draw();
    assert!(
        !rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().dragging())
    );
}

#[gpui::test]
fn scrolling_the_page_does_not_build_the_rows_again(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let builds = rig.view.read_with(rig.cx, |v, _| v.nav().builds());
    let items = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    let before = rig.view.read_with(rig.cx, |v, _| v.nav().drawn());
    set_offset(&mut rig, -3000.0);
    set_offset(&mut rig, -9000.0);
    assert_ne!(rig.view.read_with(rig.cx, |v, _| v.nav().drawn()), before);
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.nav().builds()), builds);
    let now = rig.view.read_with(rig.cx, |v, _| v.nav().items());
    assert!(Rc::ptr_eq(&items, &now), "the same rows");
    // A change of language does build them again.
    rig.cx
        .update(|_, cx| cx.set_global(crate::i18n::I18n::new("es")));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.nav().builds()),
        builds + 1
    );
}

#[gpui::test]
fn a_change_of_rows_puts_out_the_lit_one(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1123, 1131, (1600.0, 900.0));
    jump(&mut rig, "500");
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.nav().flash()),
        Some(499)
    );
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.nav().flash()),
        Some(499),
        "kept while the same"
    );
    rig.cx
        .update(|_, cx| cx.set_global(crate::i18n::I18n::new("es")));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.nav().flash()), None);
}

#[gpui::test]
fn the_pointer_leaving_the_window_lets_go_of_the_track(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let at = geometry(&mut rig).track.center();
    rig.cx.simulate_mouse_move(at, None, Modifiers::none());
    rig.draw();
    assert!(rig.has("scrollbar-bubble"));
    rig.cx.simulate_event(gpui::MouseExitEvent {
        position: at,
        pressed_button: None,
        modifiers: Modifiers::none(),
    });
    rig.draw();
    assert!(!rig.has("scrollbar-bubble"));
    assert_eq!(
        rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().hovered()),
        None
    );
}

#[gpui::test]
fn the_bubble_names_rows_only_over_the_lists_part_of_the_track(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    set_offset(&mut rig, 0.0);
    let g = geometry(&mut rig);
    let x = g.track.center().x;
    // Over the header's part of the track: the bar widens, names nothing.
    let header = point(x, g.track.top() + px(1.0));
    assert!(header.y < on_track(&g, 0.0) - px(4.0), "{g:?}");
    rig.cx.simulate_mouse_move(header, None, Modifiers::none());
    rig.draw();
    assert!(!rig.has("scrollbar-bubble"));
    assert_eq!(hovered_row(&mut rig), None);
    assert_eq!(geometry(&mut rig).track.size.width, px(scrollbar::WIDE));
    // Over the list's part, the row there.
    let over = point(x, on_track(&g, 0.6));
    rig.cx.simulate_mouse_move(over, None, Modifiers::none());
    rig.draw();
    assert!(rig.has("scrollbar-bubble"));
    let named = hovered_row(&mut rig).expect("named");
    // A scroll under the still pointer moves the thumb, not the track:
    // it names the same row.
    set_offset(&mut rig, -20_000.0);
    assert!(rig.has("scrollbar-bubble"));
    assert_eq!(hovered_row(&mut rig), Some(named));
    assert_eq!(geometry(&mut rig).track.size.width, px(scrollbar::WIDE));
}

#[gpui::test]
fn a_list_that_comes_to_fit_forgets_its_scrollbar(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 10, 30, (880.0, 600.0));
    assert_eq!(drawn(&mut rig).0, Some(Tier::Bar));
    let at = geometry(&mut rig).track.center();
    rig.cx.simulate_mouse_move(at, None, Modifiers::none());
    rig.draw();
    assert!(
        rig.view
            .read_with(rig.cx, |v, _| v.nav().bar().borrow().hovered())
            .is_some()
    );
    rig.cx.simulate_resize(gpui::size(px(2560.0), px(1440.0)));
    rig.draw();
    rig.draw();
    assert_eq!(drawn(&mut rig), (Some(Tier::Plain), [false; 4]));
    // The page may still scroll, but its bar marks no list and names no
    // row, and the pointer, now far from it, is not over it.
    let bar = rig.view.read_with(rig.cx, |v, _| {
        let b = v.nav().bar().borrow();
        let unmarked = b
            .drawn()
            .is_none_or(|g| g.span.is_none() && g.tick.is_none() && g.filled.is_none());
        (b.hovered(), unmarked, b.dragging())
    });
    assert_eq!(bar, (None, true, false));
    assert!(!rig.has("scrollbar-bubble"));
}

#[gpui::test]
fn home_shows_the_lists_column_heads(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 565, 1131, (1600.0, 900.0));
    let focus = rig.view.read_with(rig.cx, |v, _| v.nav().focus().clone());
    rig.cx.update(|window, cx| window.focus(&focus, cx));
    rig.cx.simulate_keystrokes("home");
    rig.draw();
    rig.draw();
    let view = page(&mut rig);
    let first = row_bounds(&mut rig, 1).expect("episode 1");
    assert!(
        (first.top() - view.top() - px(HEAD_H)).abs() <= px(1.0),
        "{first:?}"
    );
    let list = rig.bounds("work-list").expect("the list");
    assert!(
        (list.top() - view.top()).abs() <= px(1.0),
        "the heads at the top: {list:?}"
    );
}

#[test]
fn the_bubble_names_the_row_beside_a_heading() {
    let items = vec![
        Item::Heading("Volume 1".into()),
        numbered(Some(1), "1"),
        Item::Heading("Volume 2".into()),
        numbered(Some(2), "2"),
        Item::Heading("Without a volume".into()),
    ];
    // On a heading: the row after it.
    assert_eq!(row_at(&items, 0.0).and_then(|r| r.number), Some(1));
    assert_eq!(row_at(&items, 0.45).and_then(|r| r.number), Some(2));
    // On the last heading, nothing after it: the row before.
    assert_eq!(row_at(&items, 0.99).and_then(|r| r.number), Some(2));
    assert!(row_at(&[], 0.5).is_none());
}

#[test]
fn a_jump_lands_on_the_row_there_is() {
    let items = vec![
        numbered(Some(1), "1"),
        numbered(Some(2), "2"),
        numbered(None, "2.5"),
        numbered(Some(4), "4"),
        numbered(Some(5), "5"),
    ];
    let to = |t: &str| jump_target(&items, t).map(|(ix, s)| (ix, s.to_string()));
    // 3 is missing: the next one, and the field says so.
    assert_eq!(to("3"), Some((3, "4".into())));
    // The recap between 2 and 4 is reached by what it shows.
    assert_eq!(to("2.5"), Some((2, "2.5".into())));
    assert_eq!(to(" 5 "), Some((4, "5".into())));
    assert_eq!(to("99"), Some((4, "5".into())));
    assert_eq!(to("0"), Some((0, "1".into())));
    assert_eq!(to("7.5"), None);
    assert_eq!(to(""), None);
    assert_eq!(to("-1"), None);
}

#[test]
fn runs_without_numbers_are_named_by_their_place() {
    let mut items: Vec<Item> = (1..=100)
        .map(|n| numbered(Some(n), &n.to_string()))
        .collect();
    items.extend((0..30).map(|_| numbered(None, "")));
    let labels: Vec<String> = ranges(&items)
        .into_iter()
        .map(|(_, l)| l.to_string())
        .collect();
    assert_eq!(labels, ["1\u{2013}100", "101\u{2013}130"]);
}

#[test]
#[allow(clippy::float_cmp)]
fn the_reveal_never_scrolls_above_the_page() {
    let view = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: gpui::size(px(800.0), px(900.0)),
    };
    // A row high on the page is left where it is.
    assert_eq!(reveal_offset(view, 100.0), 0.0);
    // One far down is brought to a third of the way down.
    assert_eq!(reveal_offset(view, 5300.0), 300.0 - 5300.0);
}

/// A thumb drag past either end of the track, on a page of 2 000 rows at
/// a window `w` × `h`, reaches the page's very end and its very top;
/// with `last`, the last row then shows.
fn thumb_drags_to_the_ends(cx: &mut TestAppContext, window: (f32, f32), last: bool) {
    let mut rig = runner_at(cx, 0, 2000, window);
    let g = geometry(&mut rig);
    assert!((g.thumb.size.height - px(scrollbar::MIN_THUMB)).abs() < px(0.5));
    let max = rig
        .view
        .read_with(rig.cx, |v, _| v.scroll_handle().max_offset().y);
    let at = g.thumb.center();
    rig.cx
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    rig.draw();
    let down = point(at.x, g.track.bottom() + px(40.0));
    rig.cx
        .simulate_mouse_move(down, MouseButton::Left, Modifiers::none());
    rig.draw();
    rig.draw();
    assert_eq!(offset(&mut rig), -max, "the page's very end");
    if last {
        assert!(in_view(&mut rig, 2000), "episode 2000 shows");
    }
    let up = point(at.x, g.track.top() - px(40.0));
    rig.cx
        .simulate_mouse_move(up, MouseButton::Left, Modifiers::none());
    rig.draw();
    rig.draw();
    assert_eq!(offset(&mut rig), px(0.0), "the page's very top");
    rig.cx
        .simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    rig.draw();
}

#[gpui::test]
fn a_thumb_drag_reaches_the_ends_of_2000_rows(cx: &mut TestAppContext) {
    thumb_drags_to_the_ends(cx, (1600.0, 900.0), true);
}

#[gpui::test]
fn a_thumb_drag_reaches_the_ends_of_2000_rows_at_the_smallest_window(cx: &mut TestAppContext) {
    // The side panel goes below the list here: the page's end is past
    // the last row.
    thumb_drags_to_the_ends(cx, (880.0, 600.0), false);
}
