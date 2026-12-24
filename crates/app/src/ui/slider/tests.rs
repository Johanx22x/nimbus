// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{cell::RefCell, rc::Rc};

use gpui::{
    Context, Entity, FocusHandle, Modifiers, Point, Render, TestAppContext, VisualTestContext,
    point,
};

use super::*;

type Seen = Rc<RefCell<Vec<(usize, u32, Phase)>>>;

struct Host {
    state: SliderState,
    values: Vec<u32>,
    seen: Seen,
    focus: FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let seen = self.seen.clone();
        let names: &'static [&'static str] = if self.values.len() == 2 {
            &["lo", "hi"]
        } else {
            &["thumb"]
        };
        let slider = Slider {
            id: "s".into(),
            names,
            max: 100,
            values: self.values.clone(),
            big_step: 10,
            enabled: true,
            on: true,
            keyboard: true,
            label: None,
            state: self.state.clone(),
            on_slide: Rc::new(move |k, v, phase, _, cx| {
                seen.borrow_mut().push((k, v, phase));
                let _ = this.update(cx, |h, cx| {
                    if phase == Phase::Commit {
                        h.values[k] = v;
                    }
                    cx.notify();
                });
            }),
        }
        .render(cx);
        crate::ui::with_focus_keys(div())
            .track_focus(&self.focus)
            .size_full()
            .p(px(20.0))
            .child(div().w(px(216.0)).child(slider))
    }
}

fn host(values: Vec<u32>, cx: &mut TestAppContext) -> (Entity<Host>, Seen, &mut VisualTestContext) {
    crate::ui::library::tests::init(cx);
    cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
    let seen: Seen = Rc::default();
    let sink = seen.clone();
    let (h, cx) = cx.add_window_view(move |window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Host {
            state: SliderState::new(),
            values,
            seen: sink,
            focus,
        }
    });
    draw(cx);
    (h, seen, cx)
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
    }
}

fn at(cx: &mut VisualTestContext, s: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(s).unwrap_or_else(|| panic!("{s} is drawn"))
}

/// The x of step `v` on the drawn slider.
fn x(cx: &mut VisualTestContext, v: u32) -> Pixels {
    let b = at(cx, "s");
    x_of(b, 100, v)
}

fn down(cx: &mut VisualTestContext, p: Point<Pixels>) {
    cx.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    draw(cx);
}

fn drag(cx: &mut VisualTestContext, p: Point<Pixels>) {
    cx.simulate_mouse_move(p, Some(MouseButton::Left), Modifiers::none());
    draw(cx);
}

fn up(cx: &mut VisualTestContext, p: Point<Pixels>) {
    cx.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    draw(cx);
}

#[gpui::test]
fn a_press_on_the_thumb_grabs_it_without_moving_it(cx: &mut TestAppContext) {
    let (h, seen, cx) = host(vec![50], cx);
    let y = at(cx, "s").center().y;
    // Off its centre, still on it.
    let p = point(x(cx, 50) + px(5.0), y);
    down(cx, p);
    up(cx, p);
    assert_eq!(*seen.borrow(), [], "no change, no commit");
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [50]);
}

#[gpui::test]
fn a_drag_follows_the_pointer_and_commits_once(cx: &mut TestAppContext) {
    let (h, seen, cx) = host(vec![50], cx);
    let y = at(cx, "s").center().y;
    let grab = px(4.0);
    let at_x = x(cx, 50) + grab;
    down(cx, point(at_x, y));
    for v in [55, 60, 70] {
        let at_x = x(cx, v) + grab;
        drag(cx, point(at_x, y));
        let thumb = at(cx, "s-thumb");
        let want = x(cx, v);
        assert!(
            (thumb.center().x - want).abs() <= px(1.0),
            "the thumb follows to {v}, keeping the grab"
        );
    }
    // Far outside the slider: still tracked, held at the end.
    drag(cx, point(px(900.0), px(400.0)));
    assert_eq!(
        *seen.borrow(),
        [
            (0, 55, Phase::Live),
            (0, 60, Phase::Live),
            (0, 70, Phase::Live),
            (0, 100, Phase::Live)
        ]
    );
    assert_eq!(
        h.read_with(cx, |h, _| h.values.clone()),
        [50],
        "not kept yet"
    );
    up(cx, point(px(900.0), px(400.0)));
    assert_eq!(seen.borrow().last(), Some(&(0, 100, Phase::Commit)));
    assert_eq!(seen.borrow().len(), 5, "one commit");
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [100]);
    // The thumb is wholly on the track at the end.
    let (thumb, track) = (at(cx, "s-thumb"), at(cx, "s-track"));
    assert!(
        thumb.right() <= track.right() + px(0.5),
        "{thumb:?} {track:?}"
    );
}

#[gpui::test]
fn a_press_on_the_track_moves_there_and_keeps_dragging(cx: &mut TestAppContext) {
    let (_, seen, cx) = host(vec![10], cx);
    let y = at(cx, "s").center().y;
    let at_x = x(cx, 80);
    down(cx, point(at_x, y));
    assert_eq!(*seen.borrow(), [(0, 80, Phase::Live)]);
    let at_x = x(cx, 90);
    drag(cx, point(at_x, y));
    let at_x = x(cx, 90);
    up(cx, point(at_x, y));
    assert_eq!(
        *seen.borrow(),
        [
            (0, 80, Phase::Live),
            (0, 90, Phase::Live),
            (0, 90, Phase::Commit)
        ]
    );
}

#[gpui::test]
fn escape_during_a_drag_puts_the_thumb_back(cx: &mut TestAppContext) {
    let (h, seen, cx) = host(vec![30], cx);
    let y = at(cx, "s").center().y;
    let at_x = x(cx, 30);
    down(cx, point(at_x, y));
    let at_x = x(cx, 60);
    drag(cx, point(at_x, y));
    cx.simulate_keystrokes("escape");
    draw(cx);
    let at_x = x(cx, 60);
    up(cx, point(at_x, y));
    assert_eq!(
        *seen.borrow(),
        [(0, 60, Phase::Live), (0, 30, Phase::Cancel)],
        "nothing kept"
    );
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [30]);
    let thumb = at(cx, "s-thumb");
    let want = x(cx, 30);
    assert!((thumb.center().x - want).abs() <= px(1.0), "back");
}

#[gpui::test]
fn a_ranges_thumbs_never_cross_and_the_track_moves_the_nearer(cx: &mut TestAppContext) {
    let (h, seen, cx) = host(vec![20, 60], cx);
    let y = at(cx, "s").center().y;
    // The low thumb pushed past the high one stops at it.
    let at_x = x(cx, 20);
    down(cx, point(at_x, y));
    let at_x = x(cx, 90);
    drag(cx, point(at_x, y));
    let at_x = x(cx, 90);
    up(cx, point(at_x, y));
    assert_eq!(seen.borrow().last(), Some(&(0, 60, Phase::Commit)));
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [60, 60]);
    // On one spot, a press to the right takes the high thumb.
    let at_x = x(cx, 60) + px(3.0);
    down(cx, point(at_x, y));
    let at_x = x(cx, 75) + px(3.0);
    drag(cx, point(at_x, y));
    let at_x = x(cx, 75) + px(3.0);
    up(cx, point(at_x, y));
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [60, 75]);
    // The track moves the nearer thumb.
    seen.borrow_mut().clear();
    let at_x = x(cx, 95);
    down(cx, point(at_x, y));
    let at_x = x(cx, 95);
    up(cx, point(at_x, y));
    assert_eq!(
        *seen.borrow(),
        [(1, 95, Phase::Live), (1, 95, Phase::Commit)]
    );
}

#[gpui::test]
fn each_thumb_of_a_range_takes_keys(cx: &mut TestAppContext) {
    let (h, _, cx) = host(vec![20, 60], cx);
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes("tab");
    draw(cx);
    cx.simulate_keystrokes("right pageup");
    draw(cx);
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [31, 60]);
    cx.simulate_keystrokes("end");
    draw(cx);
    assert_eq!(
        h.read_with(cx, |h, _| h.values.clone()),
        [60, 60],
        "stops at the other"
    );
    cx.simulate_keystrokes("tab end");
    draw(cx);
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [60, 100]);
    cx.simulate_keystrokes("home");
    draw(cx);
    assert_eq!(h.read_with(cx, |h, _| h.values.clone()), [60, 60]);
}

#[gpui::test]
fn the_thumbs_stay_on_the_track_at_both_ends(cx: &mut TestAppContext) {
    let (_, _, cx) = host(vec![0, 100], cx);
    let track = at(cx, "s-track");
    for s in ["s-lo", "s-hi"] {
        let t = at(cx, s);
        assert!(
            t.left() >= track.left() - px(0.5) && t.right() <= track.right() + px(0.5),
            "{s}: {t:?} off {track:?}"
        );
    }
}
