// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A single row of cards that scrolls sideways and never wraps: a
//! touchpad or Shift+wheel scrolls it (the wheel alone still scrolls the
//! page), and arrow buttons at its ends page through it while there is
//! more that way. The row is one stop for Tab, which enters at the card
//! focused last (the first one at first) and leaves the row with the
//! next press; the Left and Right keys move along it. A focused card is
//! scrolled into view with its focus ring.
//!
//! The row's state lives in [`CoverRow`], kept by the page across frames.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    AnyElement, App, Bounds, ElementId, EntityId, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled, Window, canvas, div, point, px,
};

use super::icons::{Icon, icon};
use crate::{
    i18n::Translate as _,
    scroll::{SmoothScrollHandle, smooth_scroll},
    theme::Theme,
};

/// The size of the arrow buttons.
const ARROW: Pixels = px(36.0);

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
        .child(check);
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
            .hover(move |s| s.bg(c.glass_hover).border_color(c.glass_border_hover))
            .tooltip(super::activity::tooltip(cx.t(label)))
            .on_click(move |_, _, cx| {
                let h = scroll.handle();
                let bounds: Bounds<Pixels> = h.bounds();
                let x = paged(h.offset().x, bounds.size.width, h.max_offset().x, dir);
                h.set_offset(point(x, h.offset().y));
                cx.notify(view);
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
}
