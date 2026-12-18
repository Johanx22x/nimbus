// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A scrollbar for one long list inside a scrolling page: a thin line
//! that widens under the pointer, a thumb to drag, a track to click, and
//! a bubble naming what is under the pointer.
//!
//! It fills a column beside the list, as tall as the list, and draws
//! only the part of that column inside the page's viewport: the track
//! stays in view while the page scrolls, without a scroll container of
//! its own. The whole list maps onto that visible track, so its top is
//! the list's first row and its bottom the last. Its place is worked out
//! when it is painted, from the page's offset in that frame, so it keeps
//! up with eased scrolling that moves the page without drawing the view
//! again.
//!
//! The wheel still scrolls the page: the scrollbar never takes it. Marks
//! on the track, as fractions of the list, show how far a progress
//! reaches and where a row of note sits.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Element, ElementId,
    EntityId, GlobalElementId, HitboxBehavior, InspectorElementId, InteractiveElement as _,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, ScrollHandle, Style, Styled as _, Window, div, point, px, relative, size,
};

use crate::theme::{Theme, with_alpha};

/// Space between the column's ends (or the viewport's) and the track.
pub const INSET: f32 = 8.0;

/// The shortest the thumb gets.
pub const MIN_THUMB: f32 = 28.0;

/// The track's width at rest, and the thumb's.
pub const IDLE_TRACK: f32 = 4.0;
const IDLE_THUMB: f32 = 6.0;

/// The track's and the thumb's width under the pointer or while dragged.
pub const WIDE: f32 = 10.0;

/// The mark of a row of note: a short bar across the track.
const TICK_W: f32 = 18.0;
const TICK_H: f32 = 2.0;

/// Space between the bubble and the column's right edge.
const BUBBLE_RIGHT: f32 = 28.0;

/// What the scrollbar marks on its track, as fractions of the list.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Marks {
    /// The track is filled from the top down to here: a progress.
    pub filled: Option<f32>,
    /// A tick here: a row of note, such as the next one.
    pub tick: Option<f32>,
}

/// Where a frame drew the scrollbar's parts, in window coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// The track: the visible part of the column, less [`INSET`] at
    /// each end.
    pub track: Bounds<Pixels>,
    /// The thumb.
    pub thumb: Bounds<Pixels>,
    /// The filled part of the track.
    pub filled: Option<Bounds<Pixels>>,
    /// Where the tick is drawn, down the window.
    pub tick: Option<Pixels>,
}

impl Geometry {
    /// Where a pointer at `y` falls along the track, from 0 at its top to
    /// 1 at its bottom; beyond the ends it is the end.
    #[must_use]
    pub fn fraction(&self, y: Pixels) -> f32 {
        let len = self.track.size.height.as_f32();
        if len <= 0.0 {
            return 0.0;
        }
        ((y - self.track.top()).as_f32() / len).clamp(0.0, 1.0)
    }
}

/// Where the scrollbar's parts go for a list painted at `content`, with
/// the page's viewport at `view`. `None` when too little of the list is
/// in view to draw a track.
#[must_use]
pub fn geometry(
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    wide: bool,
    marks: Marks,
) -> Option<Geometry> {
    let top = content.top().max(view.top());
    let bottom = content.bottom().min(view.bottom());
    let len = (bottom - top).as_f32() - 2.0 * INSET;
    let height = content.size.height.as_f32();
    if len < MIN_THUMB || height <= 0.0 {
        return None;
    }
    let t0 = top.as_f32() + INSET;
    let centre = content.left().as_f32() + content.size.width.as_f32() / 2.0;
    let (track_w, thumb_w) = if wide {
        (WIDE, WIDE)
    } else {
        (IDLE_TRACK, IDLE_THUMB)
    };
    let column = |w: f32, y: f32, h: f32| Bounds {
        origin: point(px(centre - w / 2.0), px(y)),
        size: size(px(w), px(h)),
    };
    // The part of the list in view, as fractions of it.
    let seen_from = (top - content.top()).as_f32() / height;
    let seen = ((bottom - top).as_f32() / height).min(1.0);
    let thumb_h = (len * seen).max(MIN_THUMB).min(len);
    let room = len - thumb_h;
    let thumb_y = if seen < 1.0 {
        t0 + room * (seen_from / (1.0 - seen)).clamp(0.0, 1.0)
    } else {
        t0
    };
    let along = |f: f32| t0 + len * f.clamp(0.0, 1.0);
    Some(Geometry {
        track: column(track_w, t0, len),
        thumb: column(thumb_w, thumb_y, thumb_h),
        filled: marks
            .filled
            .filter(|f| *f > 0.0)
            .map(|f| column(track_w, t0, along(f) - t0)),
        tick: marks.tick.map(|f| px(along(f))),
    })
}

/// The page offset that brings the point `fraction` of the way down the
/// list painted at `content` to the middle of `view`, when the page is
/// scrolled to `offset` and scrolls at most `max`. It stops where the
/// list's top meets the viewport's top, or its bottom the bottom: the
/// track's ends are the list's ends.
#[must_use]
pub fn seek_offset(
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    offset: Pixels,
    max: Pixels,
    fraction: f32,
) -> Pixels {
    let point = content.top().as_f32() + content.size.height.as_f32() * fraction;
    let middle = view.top().as_f32() + view.size.height.as_f32() / 2.0;
    // How far the page moves the list down; up when negative.
    let mut by = middle - point;
    let to_bottom = (view.bottom() - content.bottom()).as_f32();
    let to_top = (view.top() - content.top()).as_f32();
    by = by.max(to_bottom).min(to_top);
    px((offset.as_f32() + by).clamp(-max.as_f32(), 0.0))
}

/// How a drag maps the pointer onto the list, fixed when the button goes
/// down: the track changes as the page scrolls under the drag (it is the
/// part of the list in view), and a mapping read from it frame by frame
/// would run away from the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grab {
    /// The track and its parts, as drawn when the drag began.
    pub geometry: Geometry,
    /// Where the list was, the viewport, and the page's offset, then.
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    offset: Pixels,
}

impl Grab {
    /// The page offset that brings the point under a pointer at `y` to the
    /// viewport's middle, for a page that scrolls at most `max`.
    #[must_use]
    pub fn seek(&self, y: Pixels, max: Pixels) -> Pixels {
        seek_offset(
            self.content,
            self.view,
            self.offset,
            max,
            self.geometry.fraction(y),
        )
    }
}

/// What the scrollbar keeps between frames: the pointer over it and the
/// drag. Shared with the view that draws it, which keeps it.
#[derive(Debug, Default)]
pub struct ScrollbarState {
    /// Where the pointer is over the track, down the window.
    hover: Option<Pixels>,
    /// The drag, while the thumb is held.
    grab: Option<Grab>,
    /// Where the last frame drew the parts.
    drawn: Option<Geometry>,
}

impl ScrollbarState {
    /// A new state to share between the view and its scrollbar.
    #[must_use]
    pub fn shared() -> Rc<RefCell<Self>> {
        Rc::default()
    }

    /// Where the pointer is over the track, as a fraction of it: of the
    /// track as it was when a drag began, while one goes on.
    #[must_use]
    pub fn hovered(&self) -> Option<f32> {
        let geometry = self.grab.map_or(self.drawn, |g| Some(g.geometry))?;
        Some(geometry.fraction(self.hover?))
    }

    /// Whether the thumb is held.
    #[must_use]
    pub fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// The drag going on, if any.
    #[must_use]
    pub fn grab(&self) -> Option<Grab> {
        self.grab
    }

    /// Where the last frame drew the parts; `None` when it drew none.
    #[must_use]
    pub fn drawn(&self) -> Option<Geometry> {
        self.drawn
    }

    /// Forgets the pointer and the drag, as when the list changes.
    pub fn reset(&mut self) {
        self.hover = None;
        self.grab = None;
    }

    /// Forgets everything, the parts drawn too: for a list drawn without
    /// its scrollbar.
    pub fn clear(&mut self) {
        self.reset();
        self.drawn = None;
    }
}

/// What the bubble says for a point that far down the list.
pub type Bubble = Rc<dyn Fn(f32, &App) -> AnyElement>;

/// A scrollbar over the page scrolled by `handle`, for the list beside
/// it. `view` is the view that draws it, redrawn when it changes.
#[must_use]
pub fn scrollbar(
    handle: &ScrollHandle,
    state: &Rc<RefCell<ScrollbarState>>,
    view: EntityId,
) -> Scrollbar {
    Scrollbar {
        handle: handle.clone(),
        state: Rc::clone(state),
        view,
        marks: Marks::default(),
        bubble: None,
    }
}

/// The element [`scrollbar`] makes. It fills its parent: give it a
/// column as tall as the list.
pub struct Scrollbar {
    handle: ScrollHandle,
    state: Rc<RefCell<ScrollbarState>>,
    view: EntityId,
    marks: Marks,
    bubble: Option<Bubble>,
}

impl Scrollbar {
    /// Marks the track.
    #[must_use]
    pub fn marks(mut self, marks: Marks) -> Self {
        self.marks = marks;
        self
    }

    /// Shows a bubble beside the pointer while it is over the track.
    #[must_use]
    pub fn bubble(mut self, bubble: Bubble) -> Self {
        self.bubble = Some(bubble);
        self
    }
}

/// What a frame drew, kept for painting it and for its listeners.
pub struct Drawn {
    hitbox: gpui::Hitbox,
    geometry: Geometry,
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    offset: Pixels,
    parts: Vec<AnyElement>,
}

/// A bar of `colour` at `at`.
fn bar(at: Bounds<Pixels>, colour: gpui::Rgba, selector: &'static str) -> AnyElement {
    div()
        .debug_selector(move || selector.into())
        .w(at.size.width)
        .h(at.size.height)
        .rounded(px(WIDE / 2.0))
        .bg(colour)
        .into_any_element()
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = Option<Drawn>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Drawn> {
        let view = self.handle.bounds();
        // The track's ends do not depend on its width: where it is now
        // tells whether a still pointer is still over it, after a wheel
        // scroll moved the column under it.
        let Some(at) = geometry(bounds, view, false, self.marks) else {
            self.state.borrow_mut().clear();
            return None;
        };
        let visible = Bounds {
            origin: point(bounds.left(), at.track.top() - px(INSET)),
            size: size(bounds.size.width, at.track.size.height + px(2.0 * INSET)),
        };
        let (hover, grab) = {
            let mut state = self.state.borrow_mut();
            if state.grab.is_none() && state.hover.is_some() {
                let mouse = window.mouse_position();
                state.hover = visible.contains(&mouse).then_some(mouse.y);
            }
            (state.hover, state.grab)
        };
        let dragging = grab.is_some();
        let wide = hover.is_some() || dragging;
        let g = if wide {
            geometry(bounds, view, true, self.marks).unwrap_or(at)
        } else {
            at
        };
        self.state.borrow_mut().drawn = Some(g);
        let theme = Theme::get(cx);
        let c = theme.colors;
        let thumb = if dragging {
            c.accent
        } else if wide {
            c.text_sub
        } else {
            c.text_muted
        };
        let mut parts = vec![(g.track, bar(g.track, c.surface_raised, "scrollbar-track"))];
        if let Some(f) = g.filled {
            parts.push((f, bar(f, with_alpha(c.success, 0.28), "scrollbar-filled")));
        }
        if let Some(y) = g.tick {
            let centre = g.track.center().x;
            let at = Bounds {
                origin: point(centre - px(TICK_W / 2.0), y - px(TICK_H / 2.0)),
                size: size(px(TICK_W), px(TICK_H)),
            };
            parts.push((at, bar(at, c.accent, "scrollbar-tick")));
        }
        parts.push((g.thumb, bar(g.thumb, thumb, "scrollbar-thumb")));
        let mut drawn: Vec<AnyElement> = Vec::with_capacity(parts.len() + 1);
        for (at, mut part) in parts {
            part.prepaint_as_root(
                at.origin,
                size(
                    AvailableSpace::Definite(at.size.width),
                    AvailableSpace::Definite(at.size.height),
                ),
                window,
                cx,
            );
            drawn.push(part);
        }
        if let (Some(y), Some(bubble)) = (hover, &self.bubble) {
            let along = grab.map_or(g, |grab| grab.geometry);
            let mut el = bubble(along.fraction(y), cx);
            let s = el.layout_as_root(
                size(AvailableSpace::MinContent, AvailableSpace::MinContent),
                window,
                cx,
            );
            let x = bounds.right() - px(BUBBLE_RIGHT) - s.width;
            let top = (y - s.height / 2.0)
                .max(view.top())
                .min(view.bottom() - s.height);
            el.prepaint_at(point(x, top), window, cx);
            drawn.push(el);
        }
        let hitbox = window.insert_hitbox(visible, HitboxBehavior::Normal);
        Some(Drawn {
            hitbox,
            geometry: g,
            content: bounds,
            view,
            offset: self.handle.offset().y,
            parts: drawn,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        drawn: &mut Option<Drawn>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(d) = drawn else {
            return;
        };
        window.set_cursor_style(CursorStyle::PointingHand, &d.hitbox);
        let grab = Grab {
            geometry: d.geometry,
            content: d.content,
            view: d.view,
            offset: d.offset,
        };
        let seek = {
            let handle = self.handle.clone();
            move |grab: &Grab, y: Pixels| {
                let to = grab.seek(y, handle.max_offset().y);
                let now = handle.offset();
                handle.set_offset(point(now.x, to));
            }
        };
        let seek = Rc::new(seek);
        {
            let (state, hitbox, seek, view) = (
                Rc::clone(&self.state),
                d.hitbox.clone(),
                Rc::clone(&seek),
                self.view,
            );
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                {
                    let mut s = state.borrow_mut();
                    s.grab = Some(grab);
                    s.hover = Some(e.position.y);
                }
                seek(&grab, e.position.y);
                cx.stop_propagation();
                cx.notify(view);
            });
        }
        {
            let (state, hitbox, seek, view) = (
                Rc::clone(&self.state),
                d.hitbox.clone(),
                Rc::clone(&seek),
                self.view,
            );
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let mut s = state.borrow_mut();
                let before = (s.hover, s.grab);
                if let Some(held) = s.grab
                    && e.pressed_button == Some(MouseButton::Left)
                {
                    s.hover = Some(e.position.y);
                    drop(s);
                    seek(&held, e.position.y);
                    cx.notify(view);
                    return;
                }
                s.grab = None;
                s.hover = hitbox.is_hovered(window).then_some(e.position.y);
                if (s.hover, s.grab) != before {
                    cx.notify(view);
                }
            });
        }
        {
            let (state, hitbox, view) = (Rc::clone(&self.state), d.hitbox.clone(), self.view);
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
                    return;
                }
                let mut s = state.borrow_mut();
                if s.grab.take().is_some() {
                    if !hitbox.is_hovered(window) {
                        s.hover = None;
                    }
                    cx.notify(view);
                }
            });
        }
        {
            // The pointer left the window: nothing is under it any more.
            let (state, view) = (Rc::clone(&self.state), self.view);
            window.on_mouse_event(move |_: &MouseExitEvent, _, _, cx| {
                let mut s = state.borrow_mut();
                if s.hover.is_some() && s.grab.is_none() {
                    s.hover = None;
                    cx.notify(view);
                }
            });
        }
        for part in &mut d.parts {
            part.paint(window, cx);
        }
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    fn at(y: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(100.0), px(y)),
            size: size(px(30.0), px(h)),
        }
    }

    #[test]
    fn the_whole_list_maps_onto_the_visible_track() {
        // A list 10 000 px tall from y = 200, a viewport 0..1000.
        let content = at(200.0, 10_000.0);
        let view = at(0.0, 1000.0);
        let g = geometry(content, view, false, Marks::default()).expect("drawn");
        assert_eq!(g.track.top(), px(208.0), "the list's top is in view");
        assert_eq!(g.track.bottom(), px(992.0));
        assert_eq!(g.fraction(px(0.0)), 0.0);
        assert_eq!(g.fraction(px(2000.0)), 1.0);
        // At the top of the list the thumb is at the top of the track,
        // as long as the part in view: 800 of 10 000 px.
        assert_eq!(g.thumb.top(), g.track.top());
        assert!((g.thumb.size.height - g.track.size.height * 0.08).abs() < px(0.01));
        // A list far longer than its viewport keeps a thumb to hold.
        let long = geometry(at(200.0, 1.0e6), view, false, Marks::default()).unwrap();
        assert_eq!(long.thumb.size.height, px(MIN_THUMB));
    }

    #[test]
    fn the_thumb_reaches_the_end_of_the_track_at_the_end_of_the_list() {
        // Scrolled to the list's very end.
        let content = at(-9000.0, 10_000.0);
        let view = at(0.0, 1000.0);
        let g = geometry(content, view, true, Marks::default()).expect("drawn");
        assert_eq!(g.thumb.bottom(), g.track.bottom());
        assert_eq!(g.track.size.width, px(WIDE));
    }

    #[test]
    fn marks_sit_at_their_fraction_of_the_track() {
        let content = at(0.0, 10_000.0);
        let view = at(0.0, 1008.0);
        let marks = Marks {
            filled: Some(0.25),
            tick: Some(0.5),
        };
        let g = geometry(content, view, false, marks).expect("drawn");
        let len = g.track.size.height;
        assert_eq!(g.filled.unwrap().bottom(), g.track.top() + len * 0.25);
        assert_eq!(g.tick, Some(g.track.top() + len * 0.5));
    }

    #[test]
    fn seeking_stops_at_the_lists_ends() {
        let content = at(-5000.0, 10_000.0);
        let view = at(0.0, 1000.0);
        let offset = px(-5200.0);
        let max = px(20_000.0);
        // The top: the list's top meets the viewport's.
        let top = seek_offset(content, view, offset, max, 0.0);
        assert_eq!(top, offset + px(5000.0));
        // The bottom: the list's bottom meets the viewport's.
        let bottom = seek_offset(content, view, offset, max, 1.0);
        assert_eq!(bottom, offset - px(4000.0));
        // In between, that point goes to the middle: the list's middle,
        // now at the viewport's top, comes down by half a viewport.
        let mid = seek_offset(content, view, offset, max, 0.5);
        assert_eq!(mid, offset + px(500.0));
    }

    #[test]
    fn too_little_in_view_draws_nothing() {
        let content = at(990.0, 10_000.0);
        let view = at(0.0, 1000.0);
        assert_eq!(geometry(content, view, false, Marks::default()), None);
    }
}
