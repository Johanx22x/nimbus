// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Smooth wheel scrolling for every scrollable view (issue #3).
//!
//! GPUI 0.3.0 moves the content by a whole notch in one frame. Wrap any
//! scroll container in [`smooth_scroll`] to ease wheel notches instead:
//!
//! ```ignore
//! let scroll = SmoothScrollHandle::new();
//! smooth_scroll(&scroll, div().id("list").overflow_y_scroll().track_scroll(scroll.handle()))
//! ```
//!
//! The container applies a notch at once, as GPUI does; the wrapper then
//! puts the offset back and eases towards it, driving the container's
//! [`ScrollHandle`] frame by frame. With nested wrappers, the innermost one
//! that can still move in that direction takes the notch, and the outer
//! ones undo their containers' moves. (A plain container nested inside a
//! wrapper still moves together with it, as in GPUI itself.)
//! Touchpad and touch input pass through untouched, and so do
//! wheel notches when the system asks for reduced motion.

pub mod easing;

use std::{
    cell::RefCell,
    panic::Location,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, Global, GlobalElementId,
    HitboxBehavior, InspectorElementId, IntoElement, LayoutId, Pixels, Point, ScrollDelta,
    ScrollEvent, ScrollHandle, ScrollSource, Window, point, px,
};

use easing::{AxisEase, DEFAULT_SETTLE};

/// What gets smoothed, as an app-wide GPUI global. There is no in-app
/// setting: the system's reduce-motion preference turns wheel easing off
/// (`crate::desktop::portal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollMotion {
    /// Ease mouse-wheel notches (`ScrollDelta::Lines`). Touchpad deltas are
    /// never eased: they arrive once per frame already, and easing them
    /// adds latency.
    pub wheel: bool,
    /// How long a motion lasts after the last notch.
    pub settle: Duration,
}

impl Default for ScrollMotion {
    fn default() -> Self {
        Self {
            wheel: true,
            settle: DEFAULT_SETTLE,
        }
    }
}

impl Global for ScrollMotion {}

impl ScrollMotion {
    /// Wheel easing on, unless the system asks for reduced motion.
    #[must_use]
    pub fn for_system(preference: crate::desktop::portal::MotionPreference) -> Self {
        Self {
            wheel: preference == crate::desktop::portal::MotionPreference::NoPreference,
            ..Self::default()
        }
    }

    /// Whether this event should be eased rather than applied at once.
    #[must_use]
    pub fn smooths(&self, event: &ScrollEvent) -> bool {
        if event.source == ScrollSource::Touch {
            // GPUI already animates touch pans and their momentum.
            return false;
        }
        self.wheel && !event.delta.precise()
    }
}

/// The time source for scroll animations. Real time in the app; tests
/// install a synthetic clock so they can step through a motion.
#[derive(Clone)]
pub struct ScrollClock(Rc<dyn Fn() -> Instant>);

impl ScrollClock {
    /// A clock that reads `now` from the given function.
    pub fn new(now: impl Fn() -> Instant + 'static) -> Self {
        Self(Rc::new(now))
    }

    /// The time now: the installed clock's, real time without one.
    pub(crate) fn now(cx: &App) -> Instant {
        cx.try_global::<Self>()
            .map_or_else(Instant::now, |clock| (clock.0)())
    }
}

impl Global for ScrollClock {}

/// Whether a wrapper has taken the wheel event being dispatched. Reset in
/// the capture phase, set by the innermost wrapper that can move.
struct WheelClaim(bool);

impl Global for WheelClaim {}

/// A [`ScrollHandle`] plus the easing state that drives it. Clone it into
/// the view that owns the scroll container; clones share their state.
#[derive(Clone, Default)]
pub struct SmoothScrollHandle {
    handle: ScrollHandle,
    state: Rc<RefCell<EaseState>>,
}

#[derive(Default)]
struct EaseState {
    axes: Option<[AxisEase; 2]>,
    /// The offset when the current wheel event reached this wrapper, before
    /// its container applied it.
    before: Option<Point<Pixels>>,
    /// The offset this wrapper wrote last. Anything else found on the handle
    /// was set by someone else, and the motion yields to it.
    written: Option<Point<Pixels>>,
    /// Run once at the start of the next prepaint, before the container
    /// places its content: see [`SmoothScrollHandle::before_prepaint`].
    hooks: Vec<PrepaintHook>,
}

/// A step [`SmoothScrollHandle::before_prepaint`] runs.
type PrepaintHook = Box<dyn FnOnce(&ScrollHandle, &mut Window, &mut App)>;

impl SmoothScrollHandle {
    /// A handle with its own new [`ScrollHandle`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Wraps an existing handle, for example the `base_handle` of a
    /// `UniformListScrollHandle`.
    #[must_use]
    pub fn from_handle(handle: ScrollHandle) -> Self {
        Self {
            handle,
            state: Rc::default(),
        }
    }

    /// The handle to pass to the container's `track_scroll`.
    #[must_use]
    pub fn handle(&self) -> &ScrollHandle {
        &self.handle
    }

    /// Runs `hook` once, at the start of the wrapper's next prepaint: the
    /// whole frame is laid out by then, so it can read where things are
    /// with [`Window::layout_bounds`], and an offset it sets is the one the
    /// container places its content at in that same frame.
    pub fn before_prepaint(
        &self,
        hook: impl FnOnce(&ScrollHandle, &mut Window, &mut App) + 'static,
    ) {
        self.state.borrow_mut().hooks.push(Box::new(hook));
    }

    /// Where the current motion ends; the current offset when at rest.
    #[must_use]
    pub fn target(&self) -> Point<Pixels> {
        let state = self.state.borrow();
        state.axes.as_ref().map_or_else(
            || self.handle.offset(),
            |[x, y]| point(px(x.target()), px(y.target())),
        )
    }
}

/// Wraps a scroll container so that wheel input on it is eased.
pub fn smooth_scroll(handle: &SmoothScrollHandle, child: impl IntoElement) -> SmoothScroll {
    SmoothScroll {
        handle: handle.clone(),
        child: child.into_any_element(),
    }
}

/// The element returned by [`smooth_scroll`]. It takes its child's layout.
pub struct SmoothScroll {
    handle: SmoothScrollHandle,
    child: AnyElement,
}

impl Element for SmoothScroll {
    type RequestLayoutState = ();
    type PrepaintState = gpui::Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Hitbox {
        // Set the offset before the child lays out its content with it.
        let now = ScrollClock::now(cx);
        let handle = &self.handle.handle;
        let hooks = std::mem::take(&mut self.handle.state.borrow_mut().hooks);
        for hook in hooks {
            hook(handle, window, cx);
        }
        let mut state = self.handle.state.borrow_mut();
        let current = handle.offset();
        if state.written != Some(current) {
            // Moved by something else (layout clamping, a touchpad, code):
            // follow it instead of fighting it.
            if let Some([x, y]) = state.axes.as_mut() {
                x.jump_to(current.x.as_f32());
                y.jump_to(current.y.as_f32());
            }
        }
        if let Some([x, y]) = state.axes.as_ref() {
            let shown = point(px(x.sample(now)), px(y.sample(now)));
            if !(x.is_settled(now) && y.is_settled(now)) {
                window.request_animation_frame();
            }
            handle.set_offset(shown);
            state.written = Some(shown);
        }
        drop(state);

        self.child.prepaint(window, cx);
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        hitbox: &mut gpui::Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let motion = cx.try_global::<ScrollMotion>().copied().unwrap_or_default();
        let hitbox = hitbox.clone();
        let smooth = self.handle.clone();
        let view = window.current_view();
        let line_height = window.line_height();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if !hitbox.should_handle_scroll(window) || !motion.smooths(event) {
                return;
            }
            match phase {
                // Capture runs outermost first, before any container moves:
                // note where this one stands and open the claim for the
                // event.
                DispatchPhase::Capture => {
                    smooth.state.borrow_mut().before = Some(smooth.handle.offset());
                    cx.set_global(WheelClaim(false));
                }
                // Bubble runs innermost first, each wrapper after its own
                // container applied the notch at once. The innermost one
                // that can still move takes it and eases it instead; the
                // ones around it undo what their containers did.
                DispatchPhase::Bubble => {
                    let Some(before) = smooth.state.borrow_mut().before.take() else {
                        return;
                    };
                    // What the container did with the notch, which is not
                    // always the raw delta: a vertical-only container turns
                    // Shift+wheel (horizontal lines) into a vertical move.
                    let applied = smooth.handle.offset() - before;
                    if applied == Point::default() {
                        // The container does not scroll this way.
                        return;
                    }
                    // GPUI does not clamp here, so this undoes the whole move.
                    smooth.handle.set_offset(before);
                    if cx.try_global::<WheelClaim>().is_some_and(|claim| claim.0) {
                        return;
                    }
                    let now = ScrollClock::now(cx);
                    let applied = ScrollDelta::Pixels(applied);
                    if push(&smooth, applied, line_height, motion.settle, now) {
                        cx.set_global(WheelClaim(true));
                        cx.notify(view);
                    }
                }
            }
        });
        self.child.paint(window, cx);
    }
}

/// Adds one event to the motion. Returns false when the view is already at
/// the bound in that direction, so an outer view can take the event.
fn push(
    smooth: &SmoothScrollHandle,
    delta: ScrollDelta,
    line_height: Pixels,
    settle: Duration,
    now: Instant,
) -> bool {
    let handle = &smooth.handle;
    let delta = delta.pixel_delta(line_height);
    let max = handle.max_offset();
    let current = handle.offset();
    let mut state = smooth.state.borrow_mut();
    let [x, y] = state.axes.get_or_insert_with(|| {
        [
            AxisEase::at(current.x.as_f32(), settle),
            AxisEase::at(current.y.as_f32(), settle),
        ]
    });
    // Offsets run from 0 (top) down to -max (bottom).
    let moved_x = x.push(delta.x.as_f32(), now, -max.x.as_f32(), 0.0);
    let moved_y = y.push(delta.y.as_f32(), now, -max.y.as_f32(), 0.0);
    if state.written.is_none() {
        state.written = Some(current);
    }
    moved_x || moved_y
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests;

/// A check for views that their scroll container is wrapped in
/// [`smooth_scroll`].
#[cfg(test)]
pub(crate) mod testing {
    use gpui::{Pixels, Point, ScrollDelta, ScrollEvent, VisualTestContext, point};

    use super::{ScrollClock, ScrollMotion, SmoothScrollHandle};

    /// Sends one wheel notch down at `at`, with the scroll clock stopped,
    /// and checks that it is eased: the target moves a notch, the offset
    /// shown does not move yet. A plain scroll container moves the whole
    /// notch at once, so this fails without the wrapper.
    pub(crate) fn assert_wheel_is_eased(
        cx: &mut VisualTestContext,
        scroll: &SmoothScrollHandle,
        at: Point<Pixels>,
    ) {
        let stopped = std::time::Instant::now();
        cx.update(|_, cx| {
            cx.set_global(ScrollMotion::default());
            cx.set_global(ScrollClock::new(move || stopped));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let before = scroll.handle().offset().y;
        assert!(
            scroll.handle().max_offset().y > Pixels::ZERO,
            "the view must have something to scroll"
        );
        cx.simulate_event(ScrollEvent {
            position: at,
            delta: ScrollDelta::Lines(point(0.0, -1.0)),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            scroll.target().y < before,
            "the notch did not reach the view's smooth scroll"
        );
        assert_eq!(
            scroll.handle().offset().y,
            before,
            "the notch was applied at once, not eased"
        );
    }
}
