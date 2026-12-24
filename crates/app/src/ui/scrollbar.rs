// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The vertical scrollbar every scroll container draws: a thin line at
//! the viewport's right edge that widens under the pointer, a thumb to
//! drag, and a track to click.
//!
//! Wrap the container (or anything holding it) in [`scrollbar`], with
//! the handle the container tracks:
//!
//! ```ignore
//! scrollbar("settings", self.scroll.handle(), smooth_scroll(&self.scroll, page))
//! ```
//!
//! The wrapper takes its child's layout and adds nothing to it: the bar
//! is drawn over the child, at the right edge of the viewport the handle
//! reports, once the child has placed its content in the frame. It is
//! drawn only while the content overflows the viewport, and the whole
//! content maps onto the track: its top is the content's top, its bottom
//! the content's bottom. A press on the track brings that point to the
//! viewport's middle; a press on the thumb holds it where it is, and a
//! drag then moves the thumb with the pointer: the thumb's range on the
//! track is the content's whole scroll, so its ends are the content's.
//! Nothing eases, so reduced motion asks nothing more of it.
//!
//! The strip the bar answers in, [`HIT_W`] wide at the viewport's right
//! edge, takes every press: a container whose content would reach that
//! edge keeps a right gutter of [`LANE`], always, so nothing it holds
//! lies under the bar and its layout never jumps as the bar comes and
//! goes. Pages keep it already: their side margin is at least as wide.
//!
//! The wheel still scrolls the container: the bar never takes it.
//!
//! One part of the content may be a list worth naming ([`Overlay`]): the
//! work pages' episodes. The track then marks, within that part, how far
//! a progress reaches and where a row of note sits, and a bubble beside
//! the pointer names what is under it while it is over that part.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Element, ElementId,
    GlobalElementId, HitboxBehavior, InspectorElementId, InteractiveElement as _, IntoElement,
    LayoutId, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    ScrollHandle, SharedString, Styled as _, Window, div, point, px, size,
};

use crate::theme::{Theme, with_alpha};

/// Space between the viewport's top and bottom and the track's ends.
pub const INSET: f32 = 8.0;

/// The shortest the thumb gets.
pub const MIN_THUMB: f32 = 28.0;

/// The track's width at rest, and the thumb's.
pub const IDLE_TRACK: f32 = 4.0;
const IDLE_THUMB: f32 = 6.0;

/// The track's and the thumb's width under the pointer or while dragged.
pub const WIDE: f32 = 10.0;

/// Space between the viewport's right edge and the track at its widest.
const EDGE: f32 = 3.0;

/// The width of the strip at the viewport's right edge that answers the
/// pointer: the track at its widest, and a little either side.
pub const HIT_W: f32 = WIDE + 2.0 * EDGE;

/// The lane a container keeps clear at its right edge for the bar, when
/// what it holds would otherwise reach the edge: the strip takes every
/// press there, and the bar is painted over it.
pub const LANE: Pixels = px(HIT_W);

/// How much of the muted text colour the track at rest is: enough to be
/// seen on the surfaces menus and dialogs use, short of the thumb.
const TRACK_ALPHA: f32 = 0.3;

/// The least overflow that draws a bar: less is rounding, not content.
const MIN_OVERFLOW: f32 = 1.0;

/// How near the ends of an [`Overlay`]'s part of the track, in pixels, the
/// pointer still names its first or last row.
const SLACK: f32 = 3.0;

/// The mark of a row of note: a short bar across the track.
const TICK_W: f32 = 18.0;
const TICK_H: f32 = 2.0;

/// Space between the bubble and the track.
const BUBBLE_GAP: f32 = 12.0;

/// What the track marks, as fractions of the [`Overlay`]'s part.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Marks {
    /// The track is filled from the part's top down to here: a progress.
    pub filled: Option<f32>,
    /// A tick here: a row of note, such as the next one.
    pub tick: Option<f32>,
}

/// Where a frame drew the scrollbar's parts, in window coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// The track: the viewport's height, less [`INSET`] at each end.
    pub track: Bounds<Pixels>,
    /// The thumb.
    pub thumb: Bounds<Pixels>,
    /// The filled part of the track.
    pub filled: Option<Bounds<Pixels>>,
    /// Where the tick is drawn, down the window.
    pub tick: Option<Pixels>,
    /// Where the [`Overlay`]'s part begins and ends, as fractions of the
    /// track; `None` without one.
    pub span: Option<(f32, f32)>,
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

    /// The point `fraction` of the way down the track, down the window.
    #[must_use]
    pub fn along(&self, fraction: f32) -> Pixels {
        self.track.top() + self.track.size.height * fraction.clamp(0.0, 1.0)
    }

    /// Where the track's `fraction` falls in the [`Overlay`]'s part, as a
    /// fraction of it: `None` outside it, or without one. Within
    /// a few pixels of its ends it is the end.
    #[must_use]
    pub fn in_span(&self, fraction: f32) -> Option<f32> {
        let (a, b) = self.span?;
        let len = self.track.size.height.as_f32();
        if b <= a || len <= 0.0 {
            return None;
        }
        let slack = SLACK / len;
        (fraction >= a - slack && fraction <= b + slack)
            .then(|| ((fraction - a) / (b - a)).clamp(0.0, 1.0))
    }
}

/// What the track marks, as fractions of the whole content.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackMarks {
    /// The track is filled from here to there.
    pub filled: Option<(f32, f32)>,
    /// A tick here.
    pub tick: Option<f32>,
    /// The [`Overlay`]'s part.
    pub span: Option<(f32, f32)>,
}

/// Where the scrollbar's parts go for content painted at `content` (its
/// top and height count), with the viewport at `view` and the track
/// centred on `centre`. `None` when the viewport is too short to hold a
/// thumb.
#[must_use]
pub fn geometry(
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    centre: Pixels,
    wide: bool,
    marks: TrackMarks,
) -> Option<Geometry> {
    let top = content.top().max(view.top());
    let bottom = content.bottom().min(view.bottom());
    let len = (bottom - top).as_f32() - 2.0 * INSET;
    let height = content.size.height.as_f32();
    if len < MIN_THUMB || height <= 0.0 {
        return None;
    }
    let t0 = top.as_f32() + INSET;
    let centre = centre.as_f32();
    let (track_w, thumb_w) = if wide {
        (WIDE, WIDE)
    } else {
        (IDLE_TRACK, IDLE_THUMB)
    };
    let column = |w: f32, y: f32, h: f32| Bounds {
        origin: point(px(centre - w / 2.0), px(y)),
        size: size(px(w), px(h.max(0.0))),
    };
    // The part of the content in view, as fractions of it.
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
            .filter(|(a, b)| b > a)
            .map(|(a, b)| column(track_w, along(a), along(b) - along(a))),
        tick: marks.tick.map(|f| px(along(f))),
        span: marks.span,
    })
}

/// The offset that brings the point `fraction` of the way down the
/// content painted at `content` to the middle of `view`, when it is
/// scrolled to `offset` and scrolls at most `max`. It stops where the
/// content's top meets the viewport's top, or its bottom the bottom.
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
    // How far the content moves down; up when negative.
    let mut by = middle - point;
    let to_bottom = (view.bottom() - content.bottom()).as_f32();
    let to_top = (view.top() - content.top()).as_f32();
    by = by.max(to_bottom).min(to_top);
    px((offset.as_f32() + by).clamp(-max.as_f32(), 0.0))
}

/// How a drag maps the pointer onto the content, fixed when the button
/// goes down: what the pointer moves along the track is read against the
/// track and the content as they were then, never as the frames of the
/// drag redraw them, so the content cannot run away from the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grab {
    /// The track and its parts, as drawn when the drag began.
    pub geometry: Geometry,
    /// Where the content was, the viewport, and the offset, then.
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    offset: Pixels,
    /// For a press on the thumb, where the pointer went down and the room
    /// the thumb has to move in: the thumb's own range, from the top of
    /// the track to its bottom, is the content's whole scroll. `None` for
    /// a press on the track, which brings the point under it to the middle.
    thumb: Option<(Pixels, f32)>,
}

impl Grab {
    /// How far the content scrolled when the drag began.
    fn scroll(&self) -> f32 {
        (self.content.size.height - self.view.size.height).as_f32()
    }

    /// The offset a thumb drag to `y` puts the content at, within the
    /// scroll it had when the drag began.
    fn thumb_offset(&self, y: Pixels) -> Option<f32> {
        let (from, room) = self.thumb?;
        let full = self.scroll();
        let by = (y - from).as_f32() / room * full;
        Some((self.offset.as_f32() - by).clamp(-full, 0.0))
    }

    /// The fraction of the content a pointer at `y` brings to the middle.
    #[must_use]
    pub fn fraction(&self, y: Pixels) -> f32 {
        match self.thumb_offset(y) {
            Some(offset) => {
                let middle = self.view.size.height.as_f32() / 2.0 - offset;
                (middle / self.content.size.height.as_f32()).clamp(0.0, 1.0)
            }
            None => self.geometry.fraction(y),
        }
    }

    /// The offset a pointer at `y` puts the content at, for content that
    /// scrolls at most `max` now.
    #[must_use]
    pub fn seek(&self, y: Pixels, max: Pixels) -> Pixels {
        match self.thumb_offset(y) {
            Some(offset) => px(offset.clamp(-max.as_f32(), 0.0)),
            None => seek_offset(
                self.content,
                self.view,
                self.offset,
                max,
                self.geometry.fraction(y),
            ),
        }
    }
}

/// What the scrollbar keeps between frames: the pointer over it and the
/// drag. A wrapper keeps its own unless the view hands it one to share
/// ([`Scrollbar::state`]).
#[derive(Debug, Default)]
pub struct ScrollbarState {
    /// Where the pointer is over the strip, down the window.
    hover: Option<Pixels>,
    /// The drag, while the thumb is held.
    grab: Option<Grab>,
    /// Where the last frame drew the parts.
    drawn: Option<Geometry>,
}

impl ScrollbarState {
    /// A new state to share between a view and its scrollbar.
    #[must_use]
    pub fn shared() -> Rc<RefCell<Self>> {
        Rc::default()
    }

    /// Where the pointer is along the track, as the fraction of the
    /// content it names: of the track as it was when a drag began, while
    /// one goes on. With an [`Overlay`], the fraction of its part, and
    /// `None` outside it.
    #[must_use]
    pub fn hovered(&self) -> Option<f32> {
        let y = self.hover?;
        let (geometry, f) = if let Some(g) = self.grab {
            (g.geometry, g.fraction(y))
        } else {
            let g = self.drawn?;
            (g, g.fraction(y))
        };
        if geometry.span.is_some() {
            geometry.in_span(f)
        } else {
            Some(f)
        }
    }

    /// Whether the pointer is over the strip, or a drag goes on.
    #[must_use]
    pub fn active(&self) -> bool {
        self.hover.is_some() || self.grab.is_some()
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

    /// Forgets the pointer and the drag, as when the content changes.
    pub fn reset(&mut self) {
        self.hover = None;
        self.grab = None;
    }

    /// Forgets everything, the parts drawn too: for a frame without a bar.
    pub fn clear(&mut self) {
        self.reset();
        self.drawn = None;
    }
}

/// What the bubble says for a point that far down the overlay's part.
pub type Bubble = Rc<dyn Fn(f32, &App) -> AnyElement>;

/// Where the overlay's part is painted in this frame, down the window,
/// and how tall it is; `None` when it was not drawn.
pub type Span = Rc<dyn Fn() -> Option<(Pixels, Pixels)>>;

/// One part of the content the bar knows about: a long list to mark on
/// the track and to name in a bubble.
#[derive(Clone)]
pub struct Overlay {
    /// Where the part is, read when the bar is placed: after the content.
    pub span: Span,
    /// What to mark within it.
    pub marks: Marks,
    /// What to say beside the pointer over it.
    pub bubble: Option<Bubble>,
}

/// A scrollbar for the container scrolled by `handle`, drawn over
/// `child`, which holds it. `name` tells bars apart: it keys the bar's
/// state, and in tests names its track `"{name}-scrollbar"`.
#[must_use]
pub fn scrollbar(
    name: impl Into<SharedString>,
    handle: &ScrollHandle,
    child: impl IntoElement,
) -> Scrollbar {
    Scrollbar {
        name: name.into(),
        handle: handle.clone(),
        child: child.into_any_element(),
        state: None,
        overlay: None,
    }
}

/// The element [`scrollbar`] makes. It takes its child's layout.
pub struct Scrollbar {
    name: SharedString,
    handle: ScrollHandle,
    child: AnyElement,
    state: Option<Rc<RefCell<ScrollbarState>>>,
    overlay: Option<Overlay>,
}

impl Scrollbar {
    /// Keeps the bar's state in `state`, shared with the view, instead of
    /// its own.
    #[must_use]
    pub fn state(mut self, state: &Rc<RefCell<ScrollbarState>>) -> Self {
        self.state = Some(Rc::clone(state));
        self
    }

    /// Marks a part of the content on the track and names it in a bubble.
    #[must_use]
    pub fn overlay(mut self, overlay: Option<Overlay>) -> Self {
        self.overlay = overlay;
        self
    }
}

/// What a frame drew, kept for painting it and for its listeners.
pub struct Drawn {
    hitbox: gpui::Hitbox,
    /// Whether a bubble follows the pointer along the strip.
    follows: bool,
    state: Rc<RefCell<ScrollbarState>>,
    geometry: Geometry,
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    offset: Pixels,
    parts: Vec<AnyElement>,
}

/// A bar of `colour` at `at`.
fn bar(at: Bounds<Pixels>, colour: gpui::Rgba, selector: SharedString) -> AnyElement {
    div()
        .debug_selector(move || selector.to_string())
        .w(at.size.width)
        .h(at.size.height)
        .rounded(px(WIDE / 2.0))
        .bg(colour)
        .into_any_element()
}

/// `f` of the way through the part `span`, as a fraction of the whole.
fn within(span: (f32, f32), f: f32) -> f32 {
    span.0 + (span.1 - span.0) * f.clamp(0.0, 1.0)
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = Option<Drawn>;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(self.name.clone()))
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
        (self.child.request_layout(window, cx), ())
    }

    #[allow(clippy::too_many_lines)]
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Drawn> {
        // The container places its content first: the handle then holds
        // this frame's viewport, overflow and offset.
        self.child.prepaint(window, cx);
        let state = match (&self.state, id) {
            (Some(s), _) => Rc::clone(s),
            (None, Some(id)) => {
                window.with_element_state(id, |s: Option<Rc<RefCell<ScrollbarState>>>, _| {
                    let s = s.unwrap_or_default();
                    (Rc::clone(&s), s)
                })
            }
            (None, None) => ScrollbarState::shared(),
        };
        let view = self.handle.bounds();
        let max = self.handle.max_offset().y;
        if max < px(MIN_OVERFLOW) || view.size.height <= px(0.0) {
            state.borrow_mut().clear();
            return None;
        }
        let offset = self.handle.offset().y;
        let content = Bounds {
            origin: point(view.left(), view.top() + offset),
            size: size(view.size.width, view.size.height + max),
        };
        let centre = view.right() - px(EDGE + WIDE / 2.0);
        let height = content.size.height.as_f32();
        let span = self
            .overlay
            .as_ref()
            .and_then(|o| (o.span)())
            .filter(|(_, h)| *h > px(0.0))
            .map(|(top, h)| {
                let a = ((top - content.top()).as_f32() / height).clamp(0.0, 1.0);
                let b = ((top + h - content.top()).as_f32() / height).clamp(0.0, 1.0);
                (a, b)
            });
        let marks = match (span, &self.overlay) {
            (Some(span), Some(o)) => TrackMarks {
                filled: o
                    .marks
                    .filled
                    .filter(|f| *f > 0.0)
                    .map(|f| (span.0, within(span, f))),
                tick: o.marks.tick.map(|f| within(span, f)),
                span: Some(span),
            },
            _ => TrackMarks::default(),
        };
        // The track's ends do not depend on its width.
        let Some(at) = geometry(content, view, centre, false, marks) else {
            state.borrow_mut().clear();
            return None;
        };
        let strip = Bounds {
            origin: point(view.right() - px(HIT_W), view.top()),
            size: size(px(HIT_W), view.size.height),
        };
        let (hover, grab) = {
            let mut s = state.borrow_mut();
            // A still pointer may no longer be over the strip: the window
            // was resized, or the container moved.
            if s.grab.is_none() && s.hover.is_some() {
                let mouse = window.mouse_position();
                s.hover = strip.contains(&mouse).then_some(mouse.y);
            }
            (s.hover, s.grab)
        };
        let dragging = grab.is_some();
        let wide = hover.is_some() || dragging;
        let g = if wide {
            geometry(content, view, centre, true, marks).unwrap_or(at)
        } else {
            at
        };
        state.borrow_mut().drawn = Some(g);
        let theme = Theme::get(cx);
        let c = theme.colors;
        let thumb = if dragging {
            c.accent
        } else if wide {
            c.text_sub
        } else {
            c.text_muted
        };
        let name = &self.name;
        let mut parts = vec![(
            g.track,
            bar(
                g.track,
                with_alpha(c.text_muted, TRACK_ALPHA),
                format!("{name}-scrollbar").into(),
            ),
        )];
        if let Some(f) = g.filled {
            parts.push((
                f,
                bar(f, with_alpha(c.success, 0.28), "scrollbar-filled".into()),
            ));
        }
        if let Some(y) = g.tick {
            let x = g.track.center().x;
            let at = Bounds {
                origin: point(x - px(TICK_W / 2.0), y - px(TICK_H / 2.0)),
                size: size(px(TICK_W), px(TICK_H)),
            };
            parts.push((at, bar(at, c.accent, "scrollbar-tick".into())));
        }
        parts.push((g.thumb, bar(g.thumb, thumb, format!("{name}-thumb").into())));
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
        let bubble = self.overlay.as_ref().and_then(|o| o.bubble.clone());
        let follows = bubble.is_some() && span.is_some();
        let named = state.borrow().hovered().filter(|_| span.is_some());
        if let (Some(y), Some(bubble), Some(f)) = (hover, bubble, named) {
            let mut el = bubble(f, cx);
            let s = el.layout_as_root(
                size(AvailableSpace::MinContent, AvailableSpace::MinContent),
                window,
                cx,
            );
            let x = g.track.left() - px(BUBBLE_GAP) - s.width;
            let top = (y - s.height / 2.0)
                .max(view.top())
                .min(view.bottom() - s.height);
            el.prepaint_at(point(x, top), window, cx);
            drawn.push(el);
        }
        let hitbox = window.insert_hitbox(strip, HitboxBehavior::BlockMouseExceptScroll);
        Some(Drawn {
            hitbox,
            follows,
            state,
            geometry: g,
            content,
            view,
            offset,
            parts: drawn,
        })
    }

    #[allow(clippy::too_many_lines)]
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
        self.child.paint(window, cx);
        let Some(d) = drawn else {
            return;
        };
        let view = window.current_view();
        window.set_cursor_style(CursorStyle::Arrow, &d.hitbox);
        let base = Grab {
            geometry: d.geometry,
            content: d.content,
            view: d.view,
            offset: d.offset,
            thumb: None,
        };
        let follows = d.follows;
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
            let (state, hitbox, seek) = (Rc::clone(&d.state), d.hitbox.clone(), Rc::clone(&seek));
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let y = e.position.y;
                let g = base.geometry;
                // On the thumb, the drag holds the content where it is and
                // moves it as the thumb moves through its own range.
                let room = (g.track.size.height - g.thumb.size.height).as_f32();
                let thumb = (g.thumb.top() <= y && y <= g.thumb.bottom() && room > 0.0)
                    .then_some((y, room));
                let grab = Grab { thumb, ..base };
                {
                    let mut s = state.borrow_mut();
                    s.grab = Some(grab);
                    s.hover = Some(y);
                }
                seek(&grab, y);
                cx.stop_propagation();
                cx.notify(view);
            });
        }
        {
            let (state, hitbox, seek) = (Rc::clone(&d.state), d.hitbox.clone(), Rc::clone(&seek));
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
                // The view draws again when the pointer comes or goes, or
                // the drag ends; along the strip, only for a bubble that
                // follows the pointer.
                let changed = before.1.is_some() || before.0.is_some() != s.hover.is_some();
                if changed || (follows && s.hover.is_some() && s.hover != before.0) {
                    cx.notify(view);
                }
            });
        }
        {
            let (state, hitbox) = (Rc::clone(&d.state), d.hitbox.clone());
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
                    return;
                }
                let mut s = state.borrow_mut();
                if s.grab.take().is_some() {
                    if !hitbox.is_hovered(window) {
                        s.hover = None;
                    }
                    cx.stop_propagation();
                    cx.notify(view);
                }
            });
        }
        {
            // The pointer left the window: nothing is under it any more.
            let state = Rc::clone(&d.state);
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
#[path = "scrollbar_tests.rs"]
mod tests;
