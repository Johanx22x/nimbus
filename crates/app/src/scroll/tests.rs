// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Acceptance test for issue #3: synthetic wheel events through a real GPUI
//! window and scroll container, with a synthetic clock.

use std::{cell::Cell, rc::Rc};

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement,
    Styled, TestAppContext, VisualTestContext, Window, div, px,
};

use super::*;

const ROWS: usize = 400;
const ROW: f32 = 50.0;
const FRAME: Duration = Duration::from_millis(4);

struct Harness {
    scroll: SmoothScrollHandle,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let list = div()
            .id("list")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .children((0..ROWS).map(|_| div().h(px(ROW)).flex_none()));
        div().size_full().child(smooth_scroll(&self.scroll, list))
    }
}

struct Rig {
    cx: VisualTestContext,
    clock: Rc<Cell<Instant>>,
    scroll: SmoothScrollHandle,
}

impl Rig {
    fn new(cx: &mut TestAppContext, motion: ScrollMotion) -> Self {
        let clock = Rc::new(Cell::new(Instant::now()));
        let now = Rc::clone(&clock);
        cx.update(|cx| {
            cx.set_global(ScrollClock::new(move || now.get()));
            cx.set_global(motion);
        });
        let scroll = SmoothScrollHandle::new();
        let handle = scroll.clone();
        let (_, vcx) = cx.add_window_view(move |_, _| Harness { scroll: handle });
        let mut rig = Self {
            cx: vcx.clone(),
            clock,
            scroll,
        };
        rig.draw();
        rig
    }

    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn offset(&self) -> f32 {
        self.scroll.handle().offset().y.as_f32()
    }

    fn line_height(&mut self) -> f32 {
        self.cx.update(|window, _| window.line_height().as_f32())
    }

    fn wheel(&mut self, delta: ScrollDelta) {
        self.cx.simulate_event(ScrollEvent {
            position: point(px(100.0), px(100.0)),
            delta,
            ..Default::default()
        });
    }

    fn tick(&mut self) {
        self.clock.set(self.clock.get() + FRAME);
        self.draw();
    }
}

fn notch() -> ScrollDelta {
    // One notch down: negative y, as GPUI reports it.
    ScrollDelta::Lines(point(0.0, -1.0))
}

#[gpui::test]
fn wheel_notches_ease_monotonically_and_settle_exactly_on_target(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, ScrollMotion::default());
    let line = rig.line_height();
    let start = rig.clock.get();

    // Three notches 32 ms apart, frames every 4 ms, until 400 ms.
    let notch_frames = [0, 8, 16];
    let mut samples = Vec::new();
    for frame in 0..100 {
        if notch_frames.contains(&frame) {
            rig.wheel(notch());
        }
        rig.tick();
        samples.push((rig.clock.get() - start, rig.offset()));
    }

    let target = -3.0 * line;
    assert_eq!(rig.scroll.target().y.as_f32(), target);
    for pair in samples.windows(2) {
        assert!(
            pair[1].1 <= pair[0].1,
            "not monotonic: {:?} then {:?}",
            pair[0],
            pair[1]
        );
    }
    let last_notch = FRAME * 16;
    let settled = samples
        .iter()
        .find(|(_, y)| *y == target)
        .map(|(t, _)| *t)
        .expect("never reached the target");
    assert!(
        settled <= last_notch + DEFAULT_SETTLE + FRAME,
        "settled after {settled:?}"
    );
    assert!(
        samples.iter().all(|(t, y)| *t < settled || *y == target),
        "left the target after reaching it"
    );
    // Eased, not applied at once: the first frame shows part of a notch.
    let first = samples[0].1;
    assert!(first < 0.0 && first > -line, "first frame at {first}");
}

#[gpui::test]
fn with_reduced_motion_a_notch_applies_at_once(cx: &mut TestAppContext) {
    let motion = ScrollMotion {
        wheel: false,
        ..ScrollMotion::default()
    };
    let mut rig = Rig::new(cx, motion);
    let line = rig.line_height();
    rig.wheel(notch());
    rig.draw();
    assert_eq!(rig.offset(), -line);
}

#[gpui::test]
fn touchpad_deltas_pass_through(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, ScrollMotion::default());
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-7.0))));
    rig.draw();
    assert_eq!(rig.offset(), -7.0, "touchpad input must not be delayed");

    // A notch after touchpad scrolling starts from where the touchpad left
    // the view, not from a stale target.
    let line = rig.line_height();
    rig.wheel(notch());
    for _ in 0..60 {
        rig.tick();
    }
    assert_eq!(rig.offset(), -7.0 - line);
}

#[gpui::test]
fn the_target_stops_at_the_top(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, ScrollMotion::default());
    rig.wheel(ScrollDelta::Lines(point(0.0, 3.0)));
    for _ in 0..60 {
        rig.tick();
    }
    assert_eq!(rig.offset(), 0.0);
}

/// A smoothed list whose first row is a smaller smoothed list.
struct Nested {
    outer: SmoothScrollHandle,
    inner: SmoothScrollHandle,
}

impl Render for Nested {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let inner = div()
            .id("inner")
            .h(px(300.0))
            .flex_none()
            .overflow_y_scroll()
            .track_scroll(self.inner.handle())
            .children((0..40).map(|_| div().h(px(ROW)).flex_none()));
        let outer = div()
            .id("outer")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.outer.handle())
            .child(smooth_scroll(&self.inner, inner))
            .children((0..ROWS).map(|_| div().h(px(ROW)).flex_none()));
        div().size_full().child(smooth_scroll(&self.outer, outer))
    }
}

#[gpui::test]
fn the_innermost_view_that_can_move_takes_the_notch(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, ScrollMotion::default());
    let outer = SmoothScrollHandle::new();
    let inner = SmoothScrollHandle::new();
    let (o, i) = (outer.clone(), inner.clone());
    let (_, vcx) = cx.add_window_view(move |_, _| Nested { outer: o, inner: i });
    rig.cx = vcx.clone();
    rig.draw();
    let line = rig.line_height();
    let y = |handle: &SmoothScrollHandle| handle.handle().offset().y.as_f32();

    // The pointer is over the inner list: it moves, eased; the outer stays.
    rig.wheel(notch());
    rig.tick();
    let first = y(&inner);
    assert!(first < 0.0 && first > -line, "inner first frame at {first}");
    for _ in 0..60 {
        rig.tick();
    }
    assert_eq!(y(&inner), -line);
    assert_eq!(y(&outer), 0.0);

    // At its bottom, the next notch goes to the outer list.
    let inner_max = inner.handle().max_offset().y.as_f32();
    rig.wheel(ScrollDelta::Lines(point(0.0, -10_000.0)));
    for _ in 0..60 {
        rig.tick();
    }
    assert_eq!(y(&inner), -inner_max);
    assert_eq!(y(&outer), 0.0, "the outer list moved with the inner one");
    rig.wheel(notch());
    for _ in 0..60 {
        rig.tick();
    }
    assert_eq!(y(&inner), -inner_max);
    assert_eq!(y(&outer), -line);
}

#[gpui::test]
fn shift_wheel_scrolls_a_vertical_view(cx: &mut TestAppContext) {
    // GPUI reports Shift+wheel as horizontal lines; a vertical-only
    // container moves down with it.
    let mut rig = Rig::new(cx, ScrollMotion::default());
    let line = rig.line_height();
    rig.wheel(ScrollDelta::Lines(point(-1.0, 0.0)));
    rig.tick();
    let first = rig.offset();
    assert!(first < 0.0 && first > -line, "first frame at {first}");
    for _ in 0..60 {
        rig.tick();
    }
    assert_eq!(rig.offset(), -line);
}
