// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The small controls of the entry editor, drawn from the theme alone:
//! the header's 40 px boxes, the −/+ steppers, the favourite heart, the
//! score buttons of each format, switches, list checkboxes and the
//! section headings of the dialog.
//!
//! Every control here takes `enabled`: off, it is drawn at half strength
//! with no hover, no click and no tab stop, and the caller says why next
//! to it.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, ClickEvent, Div, ElementId, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder as _, px,
    relative,
};

use super::model::{self, FormatScore, ScoreButton, ScoreFormat, ScoreLabel, Smiley, face_label};
use crate::{
    i18n::Translate as _,
    theme::{Theme, with_alpha},
    ui::{
        focusable,
        icons::{Icon, icon},
    },
};

/// The height of the header's controls, as the design's (`height:40px`).
pub const CONTROL_H: f32 = 40.0;

/// The opacity of a control that cannot be used.
pub const DISABLED: f32 = 0.5;

/// A click handler.
pub type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// What a score control calls with the score picked.
pub type OnScore = Rc<dyn Fn(Option<FormatScore>, &mut Window, &mut App)>;

/// Makes `el` a control: a tab stop that clicks with `on_click`, when
/// `enabled`; else dimmed and inert.
pub fn control(
    el: Stateful<Div>,
    enabled: bool,
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    if enabled {
        focusable(el.cursor_pointer().on_click(on_click), theme)
    } else {
        el.opacity(DISABLED)
    }
}

/// A 40 px box of the header, `open` while its menu or popover is.
pub fn field_box(id: impl Into<ElementId>, open: bool, cx: &App) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .id(id.into())
        .h(px(CONTROL_H))
        .flex_none()
        .px(theme.spacing.md)
        .flex()
        .items_center()
        .gap(theme.spacing.sm)
        .rounded(theme.radii.lg)
        .border_1()
        .border_color(if open { c.accent } else { c.border_strong })
        .bg(if open {
            with_alpha(c.accent, 0.10)
        } else {
            c.surface
        })
        .text_size(theme.text.body)
        .line_height(relative(theme.line.control))
        .font_weight(theme.weights.semibold)
        .text_color(c.text)
        .whitespace_nowrap()
}

/// A small square button of a stepper: − on the raised surface, + in
/// the accent, as the design's.
fn step_button(
    id: impl Into<ElementId>,
    plus: bool,
    size: f32,
    enabled: bool,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    // Both alike: a quiet outlined square; a step that cannot be taken
    // is dimmed by `control`.
    let el = div()
        .id(id.into())
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(c.border_strong)
        .bg(c.surface)
        .when(enabled, |d| {
            d.hover(move |s| s.bg(c.surface_raised).border_color(c.text_muted))
                .tooltip(crate::ui::activity::tooltip(label))
        })
        .child(icon(
            if plus { Icon::Plus } else { Icon::Minus },
            15.0,
            c.text,
        ));
    control(el, enabled, theme, on_click)
}

/// What a stepper shows and does.
pub struct Stepper {
    /// Its id; the buttons are `{id}-minus` and `{id}-plus`.
    pub id: SharedString,
    /// The value as shown: "Ep 7", "12".
    pub value: SharedString,
    /// What follows it, muted: " / 24", or nothing.
    pub of: Option<SharedString>,
    /// Whether − may be pressed (the value is above its least).
    pub can_less: bool,
    /// Whether + may be pressed (the value is below its most).
    pub can_more: bool,
    /// Whether it can be used at all.
    pub enabled: bool,
    /// One less.
    pub less: OnClick,
    /// One more.
    pub more: OnClick,
}

impl Stepper {
    fn buttons(&self, size: f32, cx: &App) -> (Stateful<Div>, Stateful<Div>) {
        let less = self.less.clone();
        let more = self.more.clone();
        let minus = step_button(
            SharedString::from(format!("{}-minus", self.id)),
            false,
            size,
            self.enabled && self.can_less,
            cx.t("entry-one-less"),
            cx,
            move |e, w, cx| less(e, w, cx),
        );
        let plus = step_button(
            SharedString::from(format!("{}-plus", self.id)),
            true,
            size,
            self.enabled && self.can_more,
            cx.t("entry-one-more"),
            cx,
            move |e, w, cx| more(e, w, cx),
        );
        let (a, b) = (format!("{}-minus", self.id), format!("{}-plus", self.id));
        (
            minus.debug_selector(move || a.clone()),
            plus.debug_selector(move || b.clone()),
        )
    }

    /// The header's stepper: one 40 px box, − and + inside it either side
    /// of the value.
    pub fn inline(&self, width: Option<Pixels>, cx: &App) -> Stateful<Div> {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let (minus, plus) = self.buttons(28.0, cx);
        let id = self.id.to_string();
        div()
            .id(ElementId::Name(self.id.clone()))
            .debug_selector(move || id.clone())
            .h(px(CONTROL_H))
            .when_some(width, gpui::Styled::w)
            .flex_none()
            .px(px(6.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface)
            .text_size(theme.text.body)
            .line_height(relative(theme.line.control))
            .whitespace_nowrap()
            .child(minus)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_center()
                    .font_weight(theme.weights.bold)
                    .text_color(c.text)
                    .child(self.value.clone())
                    .when_some(self.of.clone(), |d, of| {
                        d.child(
                            div()
                                .font_weight(theme.weights.medium)
                                .text_color(c.text_muted)
                                .child(of),
                        )
                    }),
            )
            .child(plus)
    }

    /// The dialog's stepper: 34 px buttons either side of `value`, the
    /// field the number is typed in, then "of N".
    pub fn boxed(&self, value: impl IntoElement, cx: &App) -> Div {
        let theme = Theme::get(cx);
        let (minus, plus) = self.buttons(34.0, cx);
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(minus)
            .child(div().flex_none().child(value))
            .child(plus)
            .when_some(self.of.clone(), |d, of| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme.text.caption)
                        .text_color(theme.colors.text_muted)
                        .child(of),
                )
            })
    }
}

/// The favourite heart: a 40 px square, tinted while on.
pub fn heart(
    id: impl Into<ElementId>,
    on: bool,
    enabled: bool,
    why_not: Option<SharedString>,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let tint = c.error;
    let label = cx.t(if on {
        "entry-favourite-on"
    } else {
        "entry-favourite-off"
    });
    let el = div()
        .id(id.into())
        .debug_selector(move || format!("entry-heart:{on}"))
        .size(px(CONTROL_H))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.radii.lg)
        .border_1()
        .border_color(if on {
            with_alpha(tint, 0.45)
        } else {
            c.border_strong
        })
        .bg(if on {
            with_alpha(tint, 0.10)
        } else {
            c.surface
        })
        .when(enabled, |d| {
            d.hover(move |s| s.border_color(with_alpha(tint, 0.6)))
                .tooltip(crate::ui::activity::tooltip(label))
        })
        .when_some(why_not.filter(|_| !enabled), |d, why| {
            d.tooltip(crate::ui::activity::tooltip(why))
        })
        .child(icon(Icon::Heart, 18.0, if on { tint } else { c.text_sub }));
    control(el, enabled, theme, on_click)
}

/// A section heading of the dialog: 12 px, bold, upper case, muted.
pub fn section_title(text: &str, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.small)
        .font_weight(theme.weights.bold)
        .text_color(theme.colors.text_muted)
        .child(SharedString::from(text.to_uppercase()))
}

/// A field's label in the dialog: 12.5 px semibold.
pub fn field_label(text: SharedString, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.small)
        .font_weight(theme.weights.semibold)
        .text_color(theme.colors.text_sub)
        .child(text)
}

/// A switch row: the label, then the track.
pub fn switch_row(
    id: impl Into<ElementId>,
    label: SharedString,
    on: bool,
    enabled: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let id = id.into();
    let selector = format!("{id}:{on}");
    let track = div()
        .w(px(44.0))
        .h(px(26.0))
        .flex_none()
        .p(px(3.0))
        .flex()
        .when(on, gpui::Styled::justify_end)
        .rounded(px(13.0))
        .bg(if on { c.accent } else { c.border_strong })
        .child(div().size(px(20.0)).rounded_full().bg(c.text));
    let el = div()
        .id(id)
        .debug_selector(move || selector.clone())
        .min_h(px(40.0))
        .px(px(6.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .gap(theme.spacing.md)
        .rounded(theme.radii.chip)
        .when(enabled, |d| d.hover(move |s| s.bg(c.surface_raised)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme.text.body)
                .text_color(c.text)
                .child(label),
        )
        .child(track);
    control(el, enabled, theme, on_click)
}

/// The box of a checkbox: 16 px, filled with a tick while on.
pub fn check_box(on: bool, cx: &App) -> Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .size(px(16.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .when(on, |d| {
            d.bg(c.accent).child(icon(Icon::Check, 12.0, c.on_accent))
        })
        .when(!on, |d| d.border_1().border_color(c.unread_ring))
}

/// What one score button draws: a number, a star or a named face.
fn score_label(label: &ScoreLabel, on: bool, cx: &App) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let ink = if on { c.accent_hover } else { c.text_sub };
    match label {
        ScoreLabel::Number(n) => div()
            .child(SharedString::from(n.clone()))
            .into_any_element(),
        ScoreLabel::Star(lit) => {
            icon(Icon::Star, 20.0, if *lit { c.accent } else { ink }).into_any_element()
        }
        ScoreLabel::Face(face) => div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon(
                match face {
                    Smiley::Disliked => Icon::Frown,
                    Smiley::Neutral => Icon::Meh,
                    Smiley::Liked => Icon::Smile,
                },
                18.0,
                ink,
            ))
            .child(cx.t(face_label(*face)))
            .into_any_element(),
    }
}

/// The accessible name of a score button, for its tooltip and tests.
fn score_name(b: &ScoreButton, cx: &App) -> SharedString {
    match &b.label {
        ScoreLabel::Number(n) => n.clone().into(),
        ScoreLabel::Star(_) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("count", u32::from(b.score.tenths() / 10));
            cx.t_args("entry-score-stars", &args)
        }
        ScoreLabel::Face(f) => cx.t(face_label(*f)),
    }
}

/// The row of buttons of a one-click format, each picking its score
/// with `on_pick`. Ids are `{id}-{index}`.
pub fn score_buttons(
    id: &str,
    format: ScoreFormat,
    score: Option<FormatScore>,
    enabled: bool,
    cx: &App,
    on_pick: &OnScore,
) -> Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let buttons = model::buttons(format, score);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(buttons.into_iter().enumerate().map(|(ix, b)| {
            let pick = on_pick.clone();
            let value = b.score;
            let name = score_name(&b, cx);
            let selector = format!("{id}-{ix}:{}", b.on);
            let min_w = match b.label {
                ScoreLabel::Face(_) => 104.0,
                ScoreLabel::Star(_) => 42.0,
                ScoreLabel::Number(_) => 38.0,
            };
            let el = div()
                .id(SharedString::from(format!("{id}-{ix}")))
                .debug_selector(move || selector.clone())
                .h(px(38.0))
                .min_w(px(min_w))
                .px(px(9.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(9.0))
                .border_1()
                .border_color(if b.on { c.accent } else { c.border_strong })
                .when(b.on, |d| d.bg(with_alpha(c.accent, 0.14)))
                .text_size(theme.text.body)
                .font_weight(theme.weights.strong)
                .text_color(if b.on { c.accent_hover } else { c.text_sub })
                .when(enabled, |d| {
                    d.hover(move |s| s.border_color(c.accent))
                        .tooltip(crate::ui::activity::tooltip(name))
                })
                .child(score_label(&b.label, b.on, cx));
            control(el, enabled, theme, move |_, w, cx| pick(Some(value), w, cx))
        }))
}

/// A track to drag a score along its whole scale: `score` fills it, and
/// a press or a drag on it sets the score with `on_set`, on the
/// format's steps.
pub fn slider(
    id: &str,
    format: ScoreFormat,
    score: Option<FormatScore>,
    enabled: bool,
    cx: &App,
    on_set: &OnScore,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let fraction = model::fraction(format, score);
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let at = {
        let bounds = bounds.clone();
        move |x: Pixels| {
            let b = bounds.get();
            if b.size.width <= px(0.0) {
                return None;
            }
            Some(model::at_fraction(format, (x - b.left()) / b.size.width))
        }
    };
    let record = bounds.clone();
    let down = {
        let (at, set) = (at.clone(), on_set.clone());
        move |e: &MouseDownEvent, w: &mut Window, cx: &mut App| {
            if let Some(p) = at(e.position.x) {
                set(p, w, cx);
            }
        }
    };
    let drag = {
        let set = on_set.clone();
        move |e: &MouseMoveEvent, w: &mut Window, cx: &mut App| {
            if e.pressed_button == Some(MouseButton::Left)
                && let Some(p) = at(e.position.x)
            {
                set(p, w, cx);
            }
        }
    };
    let id = SharedString::from(id.to_owned());
    let (track_id, thumb_id) = (format!("{id}-track"), format!("{id}-thumb"));
    let rail = slider_rail(fraction, record, thumb_id, cx);
    div()
        .id(ElementId::Name(id.clone()))
        .debug_selector(move || id.to_string())
        .relative()
        .w(px(200.0))
        .max_w_full()
        .h(px(22.0))
        .flex_none()
        .when(!enabled, |d| d.opacity(DISABLED))
        .when(enabled, |d| {
            d.cursor_pointer()
                .on_mouse_down(MouseButton::Left, down)
                .on_mouse_move(drag)
        })
        .child(
            div()
                .debug_selector(move || track_id.clone())
                .absolute()
                .left_0()
                .right_0()
                .top(px(9.0))
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(c.border_strong),
        )
        // The fill from the track's very start: its first half-thumb,
        // then the rail's part.
        .when(fraction > 0.0, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(9.0))
                    .w(px(THUMB / 2.0 + 2.0))
                    .h(px(4.0))
                    .rounded(px(2.0))
                    .bg(c.accent),
            )
        })
        .child(rail)
}

/// The slider's rail: the thumb's centre runs along it, a thumb's radius
/// in from each end of the track, so the thumb stays wholly on the track
/// at both ends. It holds the fill and the thumb, and records where it
/// lies for the pointer.
fn slider_rail(fraction: f32, record: Rc<Cell<Bounds<Pixels>>>, thumb_id: String, cx: &App) -> Div {
    let c = Theme::get(cx).colors;
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(THUMB / 2.0))
        .right(px(THUMB / 2.0))
        .child(
            canvas(move |b, _, _| record.set(b), |_, (), _, _| {})
                .absolute()
                .inset_0(),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .top(px(9.0))
                .h(px(4.0))
                .w(relative(fraction))
                .rounded(px(2.0))
                .bg(c.accent),
        )
        .child(
            div()
                .debug_selector(move || thumb_id.clone())
                .absolute()
                .top(px(3.0))
                .left(relative(fraction))
                .ml(px(-THUMB / 2.0))
                .size(px(THUMB))
                .rounded_full()
                .bg(c.text)
                .border_2()
                .border_color(with_alpha(c.accent, 0.35)),
        )
}

/// The slider's thumb, across.
const THUMB: f32 = 16.0;

/// "Clear": the small button that takes the score away, shown while
/// there is one.
pub fn no_score(
    id: impl Into<ElementId>,
    enabled: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let el = div()
        .id(id.into())
        .debug_selector(|| "score-clear".into())
        .h(px(32.0))
        .px(px(12.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(c.border_strong)
        .text_size(theme.text.caption)
        .font_weight(theme.weights.semibold)
        .text_color(c.text_sub)
        .when(enabled, |d| {
            d.hover(move |s| s.bg(c.surface_raised).text_color(c.text))
        })
        .child(icon(Icon::Close, 13.0, c.text_sub))
        .child(cx.t("entry-score-clear"));
    control(el, enabled, theme, on_click)
}
