// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's slider: one thumb, or two for a range, on a track of whole
//! steps `0..=max`.
//!
//! - A press on a thumb grabs it where it was pressed, without moving
//!   it; a press on the track moves the nearer thumb there. Either way
//!   the thumb then follows the pointer while the button is held, even
//!   outside the slider, and the release commits the value once.
//! - Escape while dragging puts the thumb back where it was.
//! - The two thumbs of a range never cross: a thumb pushed onto the
//!   other stops at it.
//! - The thumbs' centres run a thumb's radius in from each end, so a
//!   thumb is always wholly on the track. A thumb grows while hovered
//!   or held.
//! - With `keyboard`, each thumb is a tab stop: the arrows step,
//!   Page Up and Page Down take bigger steps, Home and End go to the
//!   ends.
//!
//! The host keeps a [`SliderState`] across frames and is told every
//! move as [`Phase::Live`], the release as [`Phase::Commit`] and Escape
//! as [`Phase::Cancel`].

use std::{cell::RefCell, rc::Rc};

use gpui::{
    App, Bounds, CursorStyle, Div, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, canvas, div,
    prelude::FluentBuilder as _, px, relative,
};

use crate::theme::{Theme, with_alpha};

/// A thumb, across.
pub const THUMB: f32 = 16.0;
/// A thumb hovered or held, across.
const THUMB_HOT: f32 = 20.0;
/// The slider's height: the hot thumb's.
pub const HEIGHT: f32 = 22.0;
/// How far outside a thumb a press still grabs it.
const GRAB_SLOP: f32 = 2.0;

/// What a change of the slider is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The thumb moved while held: show it, do not keep it yet.
    Live,
    /// The value to keep: the release of a drag, or a key.
    Commit,
    /// Escape during a drag: the value from before the press.
    Cancel,
}

/// What the slider tells its host: the thumb, its value and the phase.
pub type OnSlide = Rc<dyn Fn(usize, u32, Phase, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug)]
struct Drag {
    knob: usize,
    before: u32,
    /// The pointer's distance from the thumb's centre at the press.
    grab: Pixels,
    at: u32,
}

#[derive(Default)]
struct Inner {
    /// Where the track lay in the last frame.
    bounds: Bounds<Pixels>,
    drag: Option<Drag>,
    hover: Option<usize>,
    /// Escape's catch while a drag lasts.
    escape: Option<Subscription>,
    focus: Vec<FocusHandle>,
}

/// What a slider keeps between frames: where it was drawn and the drag
/// in progress. One per slider, kept by its host.
#[derive(Clone, Default)]
pub struct SliderState(Rc<RefCell<Inner>>);

impl SliderState {
    /// A slider at rest.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The thumb being dragged and its value now, while a drag lasts.
    #[must_use]
    pub fn dragging(&self) -> Option<(usize, u32)> {
        self.0.borrow().drag.map(|d| (d.knob, d.at))
    }

    /// `values` as the thumbs show them: the dragged one where it is.
    #[must_use]
    pub fn shown(&self, values: &[u32]) -> Vec<u32> {
        let mut out = values.to_vec();
        if let Some((k, at)) = self.dragging()
            && let Some(v) = out.get_mut(k)
        {
            *v = at;
        }
        out
    }

    /// Focuses thumb `knob`, as Tab would.
    #[cfg(test)]
    pub fn focus_for_test(&self, knob: usize, window: &mut Window, cx: &mut App) {
        let focus = self.focus(knob, cx);
        window.focus(&focus, cx);
    }

    /// The focus handle of thumb `knob`, made on first use.
    fn focus(&self, knob: usize, cx: &mut App) -> FocusHandle {
        let mut inner = self.0.borrow_mut();
        while inner.focus.len() <= knob {
            inner.focus.push(cx.focus_handle().tab_stop(true));
        }
        inner.focus[knob].clone()
    }
}

/// A slider to draw.
pub struct Slider {
    /// Its id; the track is `{id}-track`, the thumbs `{id}-{name}`.
    pub id: SharedString,
    /// The thumbs' names in their selectors: `["thumb"]`, `["lo", "hi"]`.
    pub names: &'static [&'static str],
    /// The last step.
    pub max: u32,
    /// One value, or the two ends of a range, in steps.
    pub values: Vec<u32>,
    /// What Page Up and Page Down move.
    pub big_step: u32,
    /// Whether it takes input.
    pub enabled: bool,
    /// Whether the fill is lit: a value is set.
    pub on: bool,
    /// Whether the thumbs are tab stops with keys of their own.
    pub keyboard: bool,
    /// What a screen reader calls a thumb that is a tab stop.
    pub label: Option<SharedString>,
    /// Its state between frames.
    pub state: SliderState,
    /// Told of every change.
    pub on_slide: OnSlide,
}

/// The x of step `value` in a track `track`.
fn x_of(track: Bounds<Pixels>, max: u32, value: u32) -> Pixels {
    let radius = px(THUMB / 2.0);
    let width = (track.size.width - radius * 2.0).max(px(0.0));
    #[allow(clippy::cast_precision_loss)] // Steps in the thousands at most.
    let part = value.min(max) as f32 / max.max(1) as f32;
    track.left() + radius + width * part
}

/// The step nearest `pointer` in a track `track`.
fn step_at(track: Bounds<Pixels>, max: u32, pointer: Pixels) -> u32 {
    let radius = px(THUMB / 2.0);
    let width = (track.size.width - radius * 2.0).max(px(1.0));
    let part = ((pointer - track.left() - radius) / width).clamp(0.0, 1.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )] // In range: the fraction is clamped.
    let step = (part * max as f32).round() as u32;
    step
}

/// `value` for thumb `knob` of `values`: on the track and on its side
/// of the other thumb.
fn held(values: &[u32], max: u32, knob: usize, value: u32) -> u32 {
    let value = value.min(max);
    match (values.len(), knob) {
        (2, 0) => value.min(values[1]),
        (2, _) => value.max(values[0]),
        _ => value,
    }
}

/// The thumb a press at `pointer` takes: the nearer one, and whether
/// the press is on it. Two thumbs on one spot part towards the side
/// pressed, and away from an end they cannot pass.
fn nearest(track: Bounds<Pixels>, max: u32, values: &[u32], pointer: Pixels) -> (usize, bool) {
    let dist = |i: usize| (x_of(track, max, values[i]) - pointer).abs();
    let knob = if values.len() == 2 {
        if values[0] == values[1] {
            let centre = x_of(track, max, values[0]);
            let low = values[0] == max || (values[0] != 0 && pointer < centre);
            usize::from(!low)
        } else {
            usize::from(dist(0) > dist(1))
        }
    } else {
        0
    };
    (knob, dist(knob) <= px(THUMB / 2.0 + GRAB_SLOP))
}

impl Slider {
    /// The slider, as wide as its container.
    #[allow(clippy::too_many_lines)] // The press, the capture, the keys and the parts.
    pub fn render(self, cx: &mut App) -> gpui::Stateful<Div> {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let Self {
            id,
            names,
            max,
            values,
            big_step,
            enabled,
            on,
            keyboard,
            label,
            state,
            on_slide,
        } = self;
        let shown = state.shown(&values);
        let (drag, hover) = {
            let inner = state.0.borrow();
            (inner.drag, inner.hover)
        };
        #[allow(clippy::cast_precision_loss)] // Steps in the thousands at most.
        let frac = |v: u32| v.min(max) as f32 / max.max(1) as f32;
        let (from, to) = match shown.as_slice() {
            [a, b] => (frac(*a), frac(*b)),
            [a] => (0.0, frac(*a)),
            _ => (0.0, 0.0),
        };
        let fill = if on { c.accent } else { c.border_strong };
        let thumbs: Vec<gpui::AnyElement> = shown
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let hot = enabled && (drag.map(|d| d.knob) == Some(i) || hover == Some(i));
                let size = if hot { THUMB_HOT } else { THUMB };
                let name = names.get(i).copied().unwrap_or("thumb");
                let selector = format!("{id}-{name}");
                let thumb = div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .top(px((HEIGHT - size) / 2.0))
                    .left(relative(frac(*v)))
                    .ml(px(-size / 2.0))
                    .size(px(size))
                    .rounded_full()
                    .bg(c.text)
                    .border_2()
                    .border_color(if on {
                        with_alpha(c.accent, 0.6)
                    } else {
                        c.border_strong
                    })
                    .when(enabled, |d| {
                        d.cursor(if drag.is_some() {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                    });
                if !(keyboard && enabled) {
                    return thumb.into_any_element();
                }
                let focus = state.focus(i, cx);
                let (values, on_slide) = (values.clone(), on_slide.clone());
                let ring = crate::ui::focus_ring(&theme);
                thumb
                    .track_focus(&focus)
                    .role(gpui::Role::Slider)
                    .when_some(label.clone(), StatefulInteractiveElement::aria_label)
                    .aria_numeric_value(f64::from(*v))
                    .aria_min_numeric_value(0.0)
                    .aria_max_numeric_value(f64::from(max))
                    .aria_numeric_value_step(1.0)
                    .focus_visible(move |s| s.shadow(ring))
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        if e.keystroke.modifiers.modified() {
                            return;
                        }
                        let now = values[i];
                        let to = match e.keystroke.key.as_str() {
                            "left" | "down" => now.saturating_sub(1),
                            "right" | "up" => now + 1,
                            "pagedown" => now.saturating_sub(big_step),
                            "pageup" => now + big_step,
                            "home" => 0,
                            "end" => max,
                            _ => return,
                        };
                        let to = held(&values, max, i, to);
                        if to != now {
                            on_slide(i, to, Phase::Commit, window, cx);
                        }
                        cx.stop_propagation();
                    })
                    .into_any_element()
            })
            .collect();
        let record = state.clone();
        let capture = state.clone();
        let capture_values = values.clone();
        let capture_slide = on_slide.clone();
        let parts = div()
            .absolute()
            .inset_0()
            .child(
                canvas(
                    move |b, _, _| record.0.borrow_mut().bounds = b,
                    move |_, (), window, _| {
                        if capture.dragging().is_none() {
                            return;
                        }
                        // The pointer is followed wherever it goes until
                        // the button is let go.
                        let (st, vals, slide) = (
                            capture.clone(),
                            capture_values.clone(),
                            capture_slide.clone(),
                        );
                        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Bubble {
                                return;
                            }
                            let moved = {
                                let mut inner = st.0.borrow_mut();
                                let b = inner.bounds;
                                let Some(d) = inner.drag.as_mut() else {
                                    return;
                                };
                                let to = held(
                                    &vals,
                                    max,
                                    d.knob,
                                    step_at(b, max, e.position.x - d.grab),
                                );
                                (to != d.at).then(|| {
                                    d.at = to;
                                    (d.knob, to)
                                })
                            };
                            if let Some((k, to)) = moved {
                                slide(k, to, Phase::Live, window, cx);
                            }
                            window.refresh();
                        });
                        let (st, slide) = (capture.clone(), capture_slide.clone());
                        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Bubble || e.button != MouseButton::Left
                            {
                                return;
                            }
                            let done = {
                                let mut inner = st.0.borrow_mut();
                                inner.escape = None;
                                inner.drag.take()
                            };
                            if let Some(d) = done
                                && d.at != d.before
                            {
                                slide(d.knob, d.at, Phase::Commit, window, cx);
                            }
                            window.refresh();
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .debug_selector({
                        let id = id.clone();
                        move || format!("{id}-track")
                    })
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px((HEIGHT - 4.0) / 2.0))
                    .h(px(4.0))
                    .rounded(px(2.0))
                    .bg(c.border_strong),
            )
            // A single value's fill starts at the track's very start.
            .when(values.len() == 1 && to > 0.0, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px((HEIGHT - 4.0) / 2.0))
                        .w(px(THUMB / 2.0 + 2.0))
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(fill),
                )
            })
            .child(
                // The rail the thumbs' centres run along.
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(THUMB / 2.0))
                    .right(px(THUMB / 2.0))
                    .child(
                        div()
                            .absolute()
                            .top(px((HEIGHT - 4.0) / 2.0))
                            .h(px(4.0))
                            .left(relative(from))
                            .w(relative((to - from).max(0.0)))
                            .rounded(px(2.0))
                            .bg(fill),
                    )
                    .children(thumbs),
            );
        let press_state = state.clone();
        let hover_state = state.clone();
        let leave_state = state;
        let press_values = values.clone();
        div()
            .id(gpui::ElementId::Name(id.clone()))
            .debug_selector(move || id.to_string())
            .relative()
            .w_full()
            .h(px(HEIGHT))
            .flex_none()
            .when(!enabled, |d| {
                d.opacity(crate::ui::entry::controls::DISABLED)
            })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
                        let b = press_state.0.borrow().bounds;
                        if b.size.width <= px(0.0) || press_values.is_empty() {
                            return;
                        }
                        let (knob, on_thumb) = nearest(b, max, &press_values, e.position.x);
                        let before = press_values[knob];
                        let (grab, at) = if on_thumb {
                            (e.position.x - x_of(b, max, before), before)
                        } else {
                            let to = held(&press_values, max, knob, step_at(b, max, e.position.x));
                            (px(0.0), to)
                        };
                        let st = press_state.clone();
                        let slide = on_slide.clone();
                        let escape = cx.intercept_keystrokes(move |k, window, cx| {
                            if k.keystroke.key != "escape" {
                                return;
                            }
                            let undone = {
                                let mut inner = st.0.borrow_mut();
                                inner.drag.take()
                            };
                            if let Some(d) = undone {
                                slide(d.knob, d.before, Phase::Cancel, window, cx);
                                cx.stop_propagation();
                                window.refresh();
                            }
                        });
                        {
                            let mut inner = press_state.0.borrow_mut();
                            inner.drag = Some(Drag {
                                knob,
                                before,
                                grab,
                                at,
                            });
                            inner.escape = Some(escape);
                        }
                        if at != before {
                            on_slide(knob, at, Phase::Live, window, cx);
                        }
                        cx.stop_propagation();
                        window.refresh();
                    })
                    .on_mouse_move(move |e: &MouseMoveEvent, window, _| {
                        let mut inner = hover_state.0.borrow_mut();
                        if inner.drag.is_some() {
                            return;
                        }
                        let b = inner.bounds;
                        let hot = (!values.is_empty())
                            .then(|| nearest(b, max, &values, e.position.x))
                            .and_then(|(k, on)| on.then_some(k));
                        if inner.hover != hot {
                            inner.hover = hot;
                            window.refresh();
                        }
                    })
                    .on_hover(move |hovered: &bool, window, _| {
                        if !*hovered {
                            let mut inner = leave_state.0.borrow_mut();
                            if inner.hover.take().is_some() {
                                window.refresh();
                            }
                        }
                    })
            })
            .child(parts)
    }
}

#[cfg(test)]
mod tests;
