// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A single row of cards that scrolls sideways and never wraps: a
//! touchpad or Shift+wheel scrolls it (the wheel alone still scrolls the
//! page), and arrow buttons at its ends page through it while there is
//! more that way. The row is one stop for Tab, which enters at the card
//! focused last (the first one at first) and leaves the row with the
//! next press; the Left and Right keys move along it. A focused card is
//! scrolled into view with its focus ring.
//!
//! The row also follows the mouse: pressed and dragged sideways it moves
//! with the pointer, and glides on a little when let go (not when the
//! system asks for reduced motion). A press that barely moves is still a
//! click on the card under it; one that dragged opens nothing. Under the
//! row, a slim bar shows where it stands while the pointer is over a row
//! that runs past its width; its thumb drags and its track pages.
//!
//! The row's state lives in [`CoverRow`], kept by the page across frames.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, ElementId, EntityId, FocusHandle, Hitbox,
    HitboxBehavior, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled, Window, canvas, div, fill, point, px, size,
};

use super::icons::{Icon, icon};
use crate::{
    i18n::Translate as _,
    scroll::{ScrollClock, SmoothScrollHandle, smooth_scroll},
    theme::Theme,
};

/// The size of the arrow buttons.
const ARROW: Pixels = px(36.0);

/// How far a press moves sideways before it drags the row instead of
/// clicking the card under it.
pub const DRAG_SLOP: Pixels = px(4.0);

/// The lane under the row that holds its bar.
pub const LANE: Pixels = px(10.0);

/// The bar's thickness at rest, and under the pointer or dragged.
const BAR: Pixels = px(4.0);
const BAR_WIDE: Pixels = px(6.0);

/// The shortest the bar's thumb gets.
const MIN_THUMB: Pixels = px(28.0);

/// How long a glide takes to lose most of its speed, in seconds: it
/// slows as `e^(-t / GLIDE_DECAY)`.
const GLIDE_DECAY: f32 = 0.325;

/// The slowest let-go, in pixels a second, that still glides; and the
/// speed a glide stops at.
const GLIDE_MIN: f32 = 60.0;
const GLIDE_STOP: f32 = 15.0;

/// How far back the pointer's speed is read at a let-go; a pointer that
/// stood still longer than [`STILL`] before it let go does not glide.
const SPEED_WINDOW: Duration = Duration::from_millis(100);
const STILL: Duration = Duration::from_millis(60);

/// What a row keeps between frames: where it is scrolled to, a focus
/// handle per card, which card had focus at the last frame and which one
/// Tab enters at.
#[derive(Clone, Default)]
pub struct CoverRow {
    scroll: SmoothScrollHandle,
    focus: Rc<RefCell<Vec<FocusHandle>>>,
    shown: Rc<Cell<Option<usize>>>,
    /// The card Tab enters the row at: the one focused last.
    current: Rc<Cell<usize>>,
    /// The handles of the cards before a [`CoverRow::reset`]: if one of
    /// them still holds focus, the next frame takes it away.
    stale: Rc<RefCell<Vec<FocusHandle>>>,
    /// The arrows drawn at the last frame: back, on.
    drawn: Rc<Cell<(bool, bool)>>,
    /// What the mouse is doing with the row.
    grip: Rc<RefCell<Grip>>,
}

/// What the mouse is doing with a row: a press that may turn into a
/// drag, a glide after one, a grab of the bar's thumb.
#[derive(Default)]
struct Grip {
    press: Option<Press>,
    /// The last let-go ended a drag: its click reaches no card.
    swallow: bool,
    glide: Option<Glide>,
    bar: Option<BarGrab>,
    /// Whether the pointer was over the row, and over its bar's lane,
    /// when it was last drawn.
    hovered: (bool, bool),
    /// The bar's thumb as last drawn; `None` while the bar is hidden.
    thumb: Option<Bounds<Pixels>>,
}

/// A press on the row.
struct Press {
    /// Where the pointer went down, across the window.
    pointer: Pixels,
    /// The row's scroll offset then.
    offset: Pixels,
    /// Moved past [`DRAG_SLOP`]: the row follows the pointer.
    dragging: bool,
    /// The press stopped a glide: it opens nothing either.
    caught: bool,
    /// Where the pointer was lately, for the speed at the let-go.
    samples: Vec<(Instant, Pixels)>,
}

/// The row gliding on after a drag.
#[derive(Clone, Copy)]
struct Glide {
    start: Instant,
    from: Pixels,
    /// Pixels a second at the let-go, the way the offset moves.
    speed: f32,
    /// The offset the glide set last: anything else means something
    /// else moved the row, and the glide gives way.
    written: Pixels,
}

/// A grab of the bar's thumb.
#[derive(Clone, Copy)]
struct BarGrab {
    pointer: Pixels,
    offset: Pixels,
    /// How far the thumb travels along the track.
    travel: Pixels,
}

impl CoverRow {
    /// A row at its start.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Back to the start, for another work's cards: scrolled to the
    /// start, new focus handles, and the old cards' focus let go.
    pub fn reset(&self) {
        self.scroll.handle().set_offset(point(px(0.0), px(0.0)));
        self.shown.set(None);
        self.current.set(0);
        *self.grip.borrow_mut() = Grip::default();
        let old = std::mem::take(&mut *self.focus.borrow_mut());
        self.stale.borrow_mut().extend(old);
    }

    /// The focus handle of card `ix`, for the card to track. Only the
    /// card Tab enters at is a tab stop.
    pub fn handle(&self, ix: usize, cx: &mut App) -> FocusHandle {
        let mut handles = self.focus.borrow_mut();
        while handles.len() <= ix {
            handles.push(cx.focus_handle());
        }
        handles[ix].clone().tab_stop(ix == self.current.get())
    }

    /// Makes card `ix` the one Tab enters the row at.
    fn enter_at(&self, ix: usize) {
        let handles = self.focus.borrow();
        if let Some(old) = handles.get(self.current.get()) {
            let _ = old.clone().tab_stop(false);
        }
        if let Some(new) = handles.get(ix) {
            let _ = new.clone().tab_stop(true);
        }
        self.current.set(ix);
    }

    /// Which arrows the row needs where it stands: back unless at its
    /// start, on unless at its end. Read from where a scroll ends, so an
    /// arrow goes as soon as the scroll heading to its end starts.
    fn ends(&self) -> (bool, bool) {
        self.ends_at(self.scroll.target().x)
    }

    /// [`CoverRow::ends`] at the scroll offset `x`.
    fn ends_at(&self, x: Pixels) -> (bool, bool) {
        let max = self.scroll.handle().max_offset().x;
        (x < px(-0.5), x > -max + px(0.5))
    }

    /// Scrolls card `ix` into view with its focus ring, `ring` wide,
    /// around it, as little as it takes; within the row's scroll.
    fn reveal(&self, ix: usize, ring: Pixels) {
        let h = self.scroll.handle();
        let Some(card) = h.bounds_for_item(ix) else {
            // Not laid out yet: the container's own scroll will do.
            h.scroll_to_item(ix);
            return;
        };
        let view = h.bounds();
        let x = reveal_x(
            h.offset().x,
            (card.left(), card.right()),
            (view.left(), view.right()),
            ring,
        );
        let max = h.max_offset().x.max(px(0.0));
        h.set_offset(point(x.clamp(-max, px(0.0)), h.offset().y));
    }

    /// At the start of a frame: lets go of focus a card of the cards
    /// before a reset still holds, and brings a card that took focus
    /// since the last frame, by Tab, a key or a click, into view.
    fn follow(&self, ring: Pixels, window: &mut Window, cx: &mut App) {
        let stale = std::mem::take(&mut *self.stale.borrow_mut());
        if stale.iter().any(|h| h.is_focused(window)) {
            window.blur(cx);
        }
        if self.grip.borrow().press.is_some() {
            // A press focused the card under it: bring it in once the
            // press turns out a click, not while it may still drag.
            return;
        }
        let now = self
            .focus
            .borrow()
            .iter()
            .position(|h| h.is_focused(window));
        if let Some(ix) = now
            && now != self.shown.get()
        {
            self.reveal(ix, ring);
            self.enter_at(ix);
        }
        self.shown.set(now);
    }

    /// The scroll handle, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn scroll(&self) -> &gpui::ScrollHandle {
        self.scroll.handle()
    }

    /// The bar's thumb as last drawn, `None` while the bar is hidden; for
    /// tests.
    #[cfg(test)]
    #[must_use]
    pub fn thumb(&self) -> Option<Bounds<Pixels>> {
        self.grip.borrow().thumb
    }

    /// Whether the row is gliding after a drag; for tests.
    #[cfg(test)]
    #[must_use]
    pub fn gliding(&self) -> bool {
        self.grip.borrow().glide.is_some()
    }

    /// Moves a glide on to now, at the start of a frame: the offset it
    /// reaches is the one the strip is laid out at. A glide gives way to
    /// anything else that moved the row, and ends at an end of the row or
    /// once it has all but stopped.
    fn glide(&self, cx: &App) {
        let mut grip = self.grip.borrow_mut();
        let Some(g) = grip.glide else {
            return;
        };
        let h = self.scroll.handle();
        if (h.offset().x - g.written).abs() > px(0.01) {
            grip.glide = None;
            return;
        }
        let t = ScrollClock::now(cx)
            .saturating_duration_since(g.start)
            .as_secs_f32();
        let (x, done) = glided(g.from, g.speed, t, h.max_offset().x);
        h.set_offset(point(x, h.offset().y));
        grip.glide = (!done).then_some(Glide { written: x, ..g });
    }
}

/// Where a drag that started at `offset` with the pointer at `from` puts
/// the row with the pointer at `at`: moved as far as the pointer, within
/// the row (`max`, 0 or more, the most it scrolls).
#[must_use]
pub fn dragged(offset: Pixels, from: Pixels, at: Pixels, max: Pixels) -> Pixels {
    (offset + (at - from)).clamp(-max.max(px(0.0)), px(0.0))
}

/// The pointer's speed in pixels a second at a let-go at `now`, from
/// where it was lately (`samples`, oldest first): over its last 100 ms,
/// and none if it stood still for 60 ms before the let-go.
#[must_use]
pub fn let_go_speed(samples: &[(Instant, Pixels)], now: Instant) -> f32 {
    let Some(&(last_t, last_x)) = samples.last() else {
        return 0.0;
    };
    if now.saturating_duration_since(last_t) > STILL {
        return 0.0;
    }
    let Some(&(first_t, first_x)) = samples
        .iter()
        .find(|(t, _)| last_t.saturating_duration_since(*t) <= SPEED_WINDOW)
    else {
        return 0.0;
    };
    let dt = last_t.saturating_duration_since(first_t).as_secs_f32();
    if dt <= 0.0 {
        return 0.0;
    }
    (last_x - first_x).as_f32() / dt
}

/// Where a glide from `from` at `speed` (pixels a second) stands after
/// `t` seconds, within a row that scrolls `max` at most, and whether it
/// has ended there: all but stopped, or at an end.
#[must_use]
pub fn glided(from: Pixels, speed: f32, t: f32, max: Pixels) -> (Pixels, bool) {
    let fade = (-t / GLIDE_DECAY).exp();
    let x = from + px(speed * GLIDE_DECAY * (1.0 - fade));
    let low = -max.max(px(0.0));
    let at = x.clamp(low, px(0.0));
    let stopped = speed.abs() * fade < GLIDE_STOP;
    (at, stopped || at != x)
}

/// The bar's thumb along `track`, for a row `view` wide that scrolls
/// `max` at most, scrolled to `x`; `thickness` tall, centred in the
/// track. The thumb is as much of the track as the view is of the row.
#[must_use]
pub fn thumb_bounds(
    track: Bounds<Pixels>,
    view: Pixels,
    max: Pixels,
    x: Pixels,
    thickness: Pixels,
) -> Bounds<Pixels> {
    let len = track.size.width;
    let whole = view + max.max(px(0.0));
    let w = if whole > px(0.0) {
        (len * (view / whole)).max(MIN_THUMB).min(len)
    } else {
        len
    };
    let travel = len - w;
    let along = if max > px(0.0) {
        (-x / max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Bounds {
        origin: point(
            track.left() + travel * along,
            track.center().y - thickness / 2.0,
        ),
        size: size(w, thickness),
    }
}

/// Where a grab of the thumb puts the row with the pointer at `at`.
fn bar_seek(grab: BarGrab, at: Pixels, max: Pixels) -> Pixels {
    let max = max.max(px(0.0));
    if grab.travel <= px(0.0) {
        return grab.offset;
    }
    (grab.offset - (at - grab.pointer) * (max / grab.travel)).clamp(-max, px(0.0))
}

/// Whether `n` cards `card` wide with `gap` between them run past
/// `width`.
#[must_use]
#[allow(clippy::cast_precision_loss)] // A handful of cards.
pub fn overflows(n: usize, card: Pixels, gap: Pixels, width: Pixels) -> bool {
    let n = n as f32;
    n > 0.0 && card * n + gap * (n - 1.0) > width + px(0.5)
}

/// The scroll offset from `x` that brings a card at `card` (left, right,
/// unscrolled) into the view at `view` (left, right), `ring` clear of
/// its edges, moving as little as it takes.
#[must_use]
pub fn reveal_x(
    x: Pixels,
    (left, right): (Pixels, Pixels),
    (view_left, view_right): (Pixels, Pixels),
    ring: Pixels,
) -> Pixels {
    if left + x - ring < view_left {
        view_left + ring - left
    } else if right + x + ring > view_right {
        view_right - ring - right
    } else {
        x
    }
}

/// Where a click on an arrow takes the row: a page of `view` further in
/// `dir` (-1 back, 1 on), from `x` (the scroll offset, 0 or less) and no
/// further than `max` (the most it scrolls, 0 or more).
#[must_use]
pub fn paged(x: Pixels, view: Pixels, max: Pixels, dir: f32) -> Pixels {
    // Keep a card's sliver of the last page in view, so the eye can
    // follow where the row went.
    let step = (view * 0.8).max(px(1.0));
    (x - step * dir).clamp(-max.max(px(0.0)), px(0.0))
}

/// The row `id` (its strip that scrolls is `{id}-strip`), `width` wide,
/// of `cards`, each `card` wide and holding its focus handle from `row`
/// ([`CoverRow::handle`]), `gap` apart, in the view `view` (redrawn when
/// an arrow is clicked).
///
/// The strip reaches a focus ring past the row on both ends and pads its
/// content by as much, so at rest the cards line up with the row and a
/// card scrolled to either end keeps its whole ring in view.
pub fn cover_row(
    id: impl Into<SharedString>,
    row: &CoverRow,
    cards: Vec<AnyElement>,
    (card, gap, width): (Pixels, Pixels, Pixels),
    view: EntityId,
    cx: &App,
) -> AnyElement {
    let id: SharedString = id.into();
    let n = cards.len();
    let more = overflows(n, card, gap, width);
    let ring = super::FOCUS_RING;
    if more {
        row.glide(cx);
    } else {
        *row.grip.borrow_mut() = Grip::default();
    }
    let (back, on) = if more { row.ends() } else { (false, false) };
    row.drawn.set((back, on));
    // Room for a card lifted under the pointer and for the focus ring,
    // inside the row that clips, laid back over by negative margins.
    let lift = px(6.0);
    let (follow, check) = watchers(row, ring, more);
    let keys = row.clone();
    let strip = div()
        .id(ElementId::Name(id.clone()))
        .debug_selector({
            let id = id.clone();
            move || format!("{id}-strip")
        })
        .flex()
        .gap(gap)
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(row.scroll.handle())
        .pt(lift + ring)
        .px(ring)
        .pb(ring)
        .mt(-lift - ring)
        .mx(-ring)
        .mb(-ring)
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let step = match event.keystroke.key.as_str() {
                "left" => -1,
                "right" => 1,
                _ => return,
            };
            if event.keystroke.modifiers.modified() {
                return;
            }
            let to = {
                let handles = keys.focus.borrow();
                let Some(at) = handles.iter().position(|h| h.is_focused(window)) else {
                    return;
                };
                at.saturating_add_signed(step).min(n.saturating_sub(1))
            };
            let handle = keys.focus.borrow().get(to).cloned();
            if let Some(h) = handle {
                keys.enter_at(to);
                window.focus(&h, cx);
                keys.reveal(to, ring);
                keys.shown.set(Some(to));
                cx.stop_propagation();
            }
        })
        .children(cards);
    let mut out = div()
        .debug_selector({
            let id = id.clone();
            move || id.to_string()
        })
        .relative()
        .w(width)
        .max_w_full()
        .child(follow)
        .child(smooth_scroll(&row.scroll, strip))
        // The bar's lane, kept whether or not the row overflows, so rows
        // stand the same way apart either way.
        .child(div().h(LANE))
        .child(check)
        .child(grip(row, more, view, cx));
    let place = Arrow {
        id: &id,
        row,
        card,
        view,
    };
    if back {
        out = out.child(place.button(Side::Back, cx));
    }
    if on {
        out = out.child(place.button(Side::On, cx));
    }
    out.into_any_element()
}

/// The row's two watchers, drawn before and after its strip: the first
/// lets go of stale focus and brings a newly focused card into view; the
/// second, once the strip is laid out at the scroll it stands at now,
/// draws the row again when that wants other arrows than this frame drew
/// (a scroll by a key, a touchpad or an arrow, a scroll easing to its
/// end, a new width).
fn watchers(row: &CoverRow, ring: Pixels, more: bool) -> (impl IntoElement, impl IntoElement) {
    let follow = {
        let row = row.clone();
        canvas(
            move |_, window, cx| row.follow(ring, window, cx),
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    };
    let check = {
        let row = row.clone();
        canvas(
            move |_, window, _| {
                // Where the strip stands now, not where an easing heads:
                // a scroll the strip itself applied in its layout (to a
                // card not laid out before) is not in the easing yet.
                let at = row.scroll.handle().offset().x;
                let wanted = if more {
                    row.ends_at(at)
                } else {
                    (false, false)
                };
                if wanted != row.drawn.get() {
                    window.request_animation_frame();
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    };
    (follow, check)
}

/// The row's mouse handling and its bar: laid over the whole row and
/// drawn after its cards, so in the capture phase it sees a press after
/// the card under it does, and in the bubble phase a let-go before it
/// does, in time to keep a drag's let-go from clicking the card. Its
/// press area is the strip's; the arrows, drawn after it, block it.
fn grip(row: &CoverRow, more: bool, view: EntityId, cx: &App) -> impl IntoElement {
    let c = Theme::get(cx).colors;
    let colours = Colours {
        track: c.surface_raised.into(),
        thumb: c.text_muted.into(),
        hover: c.text_sub.into(),
        grabbed: c.accent.into(),
    };
    let paint_row = row.clone();
    let row = row.clone();
    canvas(
        move |bounds, window, _| {
            if !more {
                return None;
            }
            if row.grip.borrow().glide.is_some() {
                window.request_animation_frame();
            }
            let lane = Bounds {
                origin: point(bounds.left(), bounds.bottom() - LANE),
                size: size(bounds.size.width, LANE),
            };
            let strip = row.scroll.handle().bounds();
            Some(Areas {
                cards: window.insert_hitbox(strip, HitboxBehavior::Normal),
                bar: window.insert_hitbox(lane, HitboxBehavior::Normal),
                lane,
            })
        },
        move |bounds, areas, window, _| {
            let Some(areas) = areas else {
                return;
            };
            paint_bar(&paint_row, bounds, &areas, colours, window);
            listen(&paint_row, bounds, &areas, view, window);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The colours of a row's bar.
#[derive(Clone, Copy)]
struct Colours {
    track: gpui::Hsla,
    thumb: gpui::Hsla,
    /// The thumb under the pointer.
    hover: gpui::Hsla,
    /// The thumb while it is dragged.
    grabbed: gpui::Hsla,
}

/// Where a row takes the mouse: its cards, and its bar's lane under them.
struct Areas {
    cards: Hitbox,
    bar: Hitbox,
    lane: Bounds<Pixels>,
}

/// Draws the bar in `areas.lane` while the pointer is over the row
/// (`bounds`) or something drags it, and sets the cursor for a drag.
fn paint_bar(
    row: &CoverRow,
    bounds: Bounds<Pixels>,
    areas: &Areas,
    colours: Colours,
    window: &mut Window,
) {
    let h = row.scroll.handle();
    let mouse = window.mouse_position();
    let mut g = row.grip.borrow_mut();
    let over = (bounds.contains(&mouse), areas.lane.contains(&mouse));
    g.hovered = over;
    let dragging = g.press.as_ref().is_some_and(|p| p.dragging);
    let grabbed = g.bar.is_some();
    g.thumb = None;
    if over.0 || dragging || grabbed {
        let thick = if grabbed || over.1 { BAR_WIDE } else { BAR };
        let thumb = thumb_bounds(
            areas.lane,
            h.bounds().size.width,
            h.max_offset().x,
            h.offset().x,
            thick,
        );
        let track = Bounds {
            origin: point(areas.lane.left(), thumb.top()),
            size: size(areas.lane.size.width, thick),
        };
        let colour = if grabbed {
            colours.grabbed
        } else if over.1 {
            colours.hover
        } else {
            colours.thumb
        };
        window.paint_quad(fill(track, colours.track).corner_radii(thick / 2.0));
        window.paint_quad(fill(thumb, colour).corner_radii(thick / 2.0));
        window.set_cursor_style(CursorStyle::PointingHand, &areas.bar);
        g.thumb = Some(thumb);
    }
    if dragging {
        window.set_window_cursor_style(CursorStyle::ClosedHand);
    }
}

/// The row's mouse listeners for this frame: a press on the cards that
/// may drag the row, a press on the bar that grabs its thumb or pages,
/// and the let-go that ends either.
fn listen(
    row: &CoverRow,
    bounds: Bounds<Pixels>,
    areas: &Areas,
    view: EntityId,
    window: &mut Window,
) {
    on_press(row, areas, view, window);
    on_move(row, bounds, areas.lane, view, window);
    on_let_go(row, view, window);
}

/// A press on the cards starts what may become a drag, and catches a
/// glide; one on the bar grabs its thumb or pages the row.
fn on_press(row: &CoverRow, areas: &Areas, view: EntityId, window: &mut Window) {
    let lane = areas.lane;
    window.on_mouse_event({
        let (row, cards, bar) = (row.clone(), areas.cards.clone(), areas.bar.clone());
        move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
                return;
            }
            let mut g = row.grip.borrow_mut();
            g.swallow = false;
            let h = row.scroll.handle();
            let (x, max, width) = (h.offset().x, h.max_offset().x, h.bounds().size.width);
            if bar.is_hovered(window) {
                g.glide = None;
                let thumb = thumb_bounds(lane, width, max, x, LANE);
                if (thumb.left()..=thumb.right()).contains(&e.position.x) {
                    g.bar = Some(BarGrab {
                        pointer: e.position.x,
                        offset: x,
                        travel: lane.size.width - thumb.size.width,
                    });
                } else {
                    let dir = if e.position.x < thumb.left() {
                        -1.0
                    } else {
                        1.0
                    };
                    h.set_offset(point(paged(x, width, max, dir), h.offset().y));
                }
                cx.notify(view);
            } else if cards.is_hovered(window) {
                let caught = g.glide.take().is_some();
                g.press = Some(Press {
                    pointer: e.position.x,
                    offset: x,
                    dragging: false,
                    caught,
                    samples: vec![(ScrollClock::now(cx), e.position.x)],
                });
            }
        }
    });
}

/// A move drags the row or the bar's thumb while the button is held, and
/// draws the row again when the pointer comes over it or leaves it.
fn on_move(
    row: &CoverRow,
    bounds: Bounds<Pixels>,
    lane: Bounds<Pixels>,
    view: EntityId,
    window: &mut Window,
) {
    window.on_mouse_event({
        let row = row.clone();
        move |e: &MouseMoveEvent, phase, _, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let held = e.pressed_button == Some(MouseButton::Left);
            let mut g = row.grip.borrow_mut();
            let h = row.scroll.handle();
            if let Some(grab) = g.bar {
                if held {
                    let x = bar_seek(grab, e.position.x, h.max_offset().x);
                    h.set_offset(point(x, h.offset().y));
                } else {
                    // Let go outside the window.
                    g.bar = None;
                }
                cx.notify(view);
                return;
            }
            if !held && let Some(p) = g.press.take() {
                // A release lost outside the window, or another button
                // pressed mid-drag (the platform then reports only that
                // one): the press is over. If it dragged, the left
                // let-go still to come must not click the card.
                g.swallow = p.dragging || p.caught;
                if p.dragging {
                    cx.notify(view);
                }
            }
            if let Some(p) = g.press.as_mut() {
                if !p.dragging && (e.position.x - p.pointer).abs() > DRAG_SLOP {
                    p.dragging = true;
                }
                if p.dragging {
                    let now = ScrollClock::now(cx);
                    p.samples.push((now, e.position.x));
                    p.samples
                        .retain(|(t, _)| now.saturating_duration_since(*t) <= SPEED_WINDOW);
                    let x = dragged(p.offset, p.pointer, e.position.x, h.max_offset().x);
                    h.set_offset(point(x, h.offset().y));
                    cx.notify(view);
                    return;
                }
            }
            let over = (bounds.contains(&e.position), lane.contains(&e.position));
            if over != g.hovered {
                cx.notify(view);
            }
        }
    });
}

/// The let-go ends a drag, gliding on from it, and keeps its click from
/// reaching the card under it.
fn on_let_go(row: &CoverRow, view: EntityId, window: &mut Window) {
    window.on_mouse_event({
        let row = row.clone();
        move |e: &MouseUpEvent, phase, window, cx| {
            let left = e.button == MouseButton::Left;
            let mut g = row.grip.borrow_mut();
            if phase == DispatchPhase::Bubble {
                // GPUI fires a card's click on the release of any button
                // after a left press on it, so another button let go
                // mid-drag would open the card too.
                let mid_drag = g.press.as_ref().is_some_and(|p| p.dragging || p.caught);
                if std::mem::take(&mut g.swallow) || (!left && mid_drag) {
                    cx.stop_propagation();
                }
                return;
            }
            if !left {
                return;
            }
            if g.bar.take().is_some() {
                cx.notify(view);
            }
            let Some(p) = g.press.take() else {
                return;
            };
            g.swallow = p.dragging || p.caught;
            if !g.swallow {
                return;
            }
            if p.dragging && !cx.reduce_motion() {
                let now = ScrollClock::now(cx);
                let speed = let_go_speed(&p.samples, now);
                if speed.abs() >= GLIDE_MIN {
                    let x = row.scroll.handle().offset().x;
                    g.glide = Some(Glide {
                        start: now,
                        from: x,
                        speed,
                        written: x,
                    });
                }
            }
            drop(g);
            // The card the press focused stays where the drag left it.
            let focused = row.focus.borrow().iter().position(|f| f.is_focused(window));
            if let Some(ix) = focused {
                row.enter_at(ix);
            }
            row.shown.set(focused);
            cx.notify(view);
        }
    });
}

/// Which end of a row an arrow is at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Back,
    On,
}

/// What an arrow needs of its row.
struct Arrow<'a> {
    id: &'a str,
    row: &'a CoverRow,
    card: Pixels,
    view: EntityId,
}

impl Arrow<'_> {
    /// The arrow at the `side` end of the row: pages the row that way.
    /// Not a tab stop: the keys move along the row themselves.
    fn button(&self, side: Side, cx: &App) -> gpui::Stateful<gpui::Div> {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let (dir, name, label, chevron) = match side {
            Side::Back => (-1.0, "back", "cover-row-back", Icon::ChevronLeft),
            Side::On => (1.0, "on", "cover-row-on", Icon::ChevronRight),
        };
        let scroll = self.row.scroll.clone();
        let view = self.view;
        let selector = format!("{}-{name}", self.id);
        let el = div()
            .id(ElementId::Name(selector.clone().into()))
            .debug_selector(move || selector.clone())
            .absolute()
            // Level with the middle of the covers (2:3, so 0.75 of the
            // card's width down).
            .top(self.card * 0.75 - ARROW / 2.0)
            .size(ARROW)
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(c.glass_border)
            .bg(c.glass)
            .shadow(theme.shadows.control.clone())
            .cursor_pointer()
            // Over a card: a press here is the arrow's alone, never the
            // card's under it nor a drag of the row; the wheel still
            // reaches the row and the page.
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .hover(move |s| s.bg(c.glass_hover).border_color(c.glass_border_hover))
            .tooltip(super::activity::tooltip(cx.t(label)))
            .on_click(move |_, _, cx| {
                let h = scroll.handle();
                let bounds: Bounds<Pixels> = h.bounds();
                let x = paged(h.offset().x, bounds.size.width, h.max_offset().x, dir);
                h.set_offset(point(x, h.offset().y));
                cx.notify(view);
                cx.stop_propagation();
            })
            .child(icon(chevron, 18.0, c.text));
        // Inside the row's ends, over the first and last card in view.
        match side {
            Side::Back => el.left(theme.spacing.sm),
            Side::On => el.right(theme.spacing.sm),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_overflows_only_past_its_width() {
        let (card, gap) = (px(150.0), px(14.0));
        // 4 × 150 + 3 × 14 = 642.
        assert!(!overflows(4, card, gap, px(642.0)));
        assert!(overflows(4, card, gap, px(641.0)));
        assert!(!overflows(0, card, gap, px(0.0)));
    }

    #[test]
    fn a_card_is_revealed_with_its_ring_moving_as_little_as_it_takes() {
        let (view, ring) = ((px(0.0), px(500.0)), px(2.0));
        // In view with its ring: stays.
        assert_eq!(reveal_x(px(0.0), (px(2.0), px(152.0)), view, ring), px(0.0));
        // Past the right end: its ring ends at the view's edge.
        assert_eq!(
            reveal_x(px(0.0), (px(400.0), px(550.0)), view, ring),
            px(-52.0)
        );
        // Past the left end, scrolled: its ring starts at the view's edge.
        assert_eq!(
            reveal_x(px(-300.0), (px(200.0), px(350.0)), view, ring),
            px(-198.0)
        );
    }

    #[test]
    fn an_arrow_pages_within_the_row() {
        let (view, max) = (px(500.0), px(900.0));
        // On: 80 % of the view, then to the end and no further.
        assert_eq!(paged(px(0.0), view, max, 1.0), px(-400.0));
        assert_eq!(paged(px(-800.0), view, max, 1.0), px(-900.0));
        // Back: to the start and no further.
        assert_eq!(paged(px(-300.0), view, max, -1.0), px(0.0));
        assert_eq!(paged(px(0.0), view, max, -1.0), px(0.0));
    }

    #[test]
    fn a_drag_follows_the_pointer_within_the_row() {
        let max = px(900.0);
        assert_eq!(dragged(px(-100.0), px(500.0), px(440.0), max), px(-160.0));
        assert_eq!(dragged(px(-100.0), px(500.0), px(700.0), max), px(0.0));
        assert_eq!(dragged(px(-100.0), px(500.0), px(-900.0), max), px(-900.0));
        assert_eq!(dragged(px(0.0), px(500.0), px(400.0), px(0.0)), px(0.0));
    }

    #[test]
    fn the_let_go_speed_is_read_from_the_last_moves() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let samples = [
            (at(0), px(500.0)),
            (at(200), px(500.0)),
            (at(250), px(450.0)),
            (at(300), px(400.0)),
        ];
        // From 200 ms on: 100 px in 100 ms.
        assert!((let_go_speed(&samples, at(310)) - -1000.0).abs() < 0.5);
        // Held still before the let-go.
        assert!(let_go_speed(&samples, at(400)).abs() < f32::EPSILON);
        assert!(let_go_speed(&[], at(0)).abs() < f32::EPSILON);
        assert!(let_go_speed(&samples[..1], at(0)).abs() < f32::EPSILON);
    }

    #[test]
    fn a_glide_slows_to_a_stop_or_ends_at_an_end() {
        let max = px(5000.0);
        let (x, done) = glided(px(-100.0), -1000.0, 0.0, max);
        assert_eq!((x, done), (px(-100.0), false));
        let (x, done) = glided(px(-100.0), -1000.0, 0.1, max);
        assert!(x < px(-100.0) && !done);
        // It runs about `speed × GLIDE_DECAY` in all.
        let (x, done) = glided(px(-100.0), -1000.0, 3.0, max);
        assert!(done && (x - px(-425.0)).abs() < px(2.0), "{x:?}");
        // Into an end: stops there.
        let (x, done) = glided(px(-10.0), 2000.0, 0.2, max);
        assert_eq!((x, done), (px(0.0), true));
    }

    #[test]
    fn the_thumb_is_as_much_of_the_track_as_the_view_is_of_the_row() {
        let track = Bounds {
            origin: point(px(100.0), px(50.0)),
            size: size(px(400.0), px(10.0)),
        };
        // A view of 400 over 1600: a quarter, at the start...
        let t = thumb_bounds(track, px(400.0), px(1200.0), px(0.0), px(4.0));
        assert_eq!(t.size.width, px(100.0));
        assert_eq!(t.left(), px(100.0));
        assert_eq!(t.top(), px(53.0));
        // ...and at the end.
        let t = thumb_bounds(track, px(400.0), px(1200.0), px(-1200.0), px(4.0));
        assert_eq!(t.right(), px(500.0));
        // Never shorter than its least.
        let t = thumb_bounds(track, px(10.0), px(100_000.0), px(0.0), px(4.0));
        assert_eq!(t.size.width, MIN_THUMB);
        // A grab moves the row as far as the thumb's travel maps.
        let grab = BarGrab {
            pointer: px(150.0),
            offset: px(0.0),
            travel: px(300.0),
        };
        assert_eq!(bar_seek(grab, px(225.0), px(1200.0)), px(-300.0));
        assert_eq!(bar_seek(grab, px(0.0), px(1200.0)), px(0.0));
    }
}

#[cfg(test)]
#[path = "cover_row_tests.rs"]
mod page_tests;
