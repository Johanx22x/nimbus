// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The score control, in the account's format: [`ScoreEditor`] is the
//! control itself, as the dialog shows it; [`ScoreMenu`] is the header's
//! box that opens it in a popover.
//!
//! From the keyboard: the stepped formats (100 points, ten with
//! decimals) take a typed number, the arrows step by one step and Page
//! Up/Down by ten points; the one-click formats take their digit keys
//! (1–9 and 0 for 10, 1–5 stars, 1–3 faces) and the arrows move along
//! the row. Escape closes the popover.

use std::rc::Rc;

use gpui::{
    Anchor, App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Render, SharedString, Styled, Window, anchored, canvas, deferred, div, point,
    prelude::FluentBuilder as _, px, relative,
};

use super::{
    controls::{self, DISABLED},
    model::{self, FormatScore, ScoreFormat},
};
use crate::{
    i18n::Translate as _,
    theme::Theme,
    ui::{
        icons::{Icon, icon},
        input::{FieldEvent, TextField},
    },
};

/// The score was set, or cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScoreSet(pub Option<FormatScore>);

/// What a key does to `score` in `format`: the new score, or `None`
/// when the key is not the control's.
#[must_use]
pub fn key_score(
    format: ScoreFormat,
    score: Option<FormatScore>,
    key: &str,
) -> Option<Option<FormatScore>> {
    let page = match format {
        ScoreFormat::Point100 => 10,
        _ => 2,
    };
    let stepped = model::stepped(format);
    match key {
        "left" | "down" => Some(model::step_score(format, score, -1)),
        "right" | "up" => Some(model::step_score(format, score, 1)),
        "pageup" if stepped => Some(model::step_score(format, score, page)),
        "pagedown" if stepped => Some(model::step_score(format, score, -page)),
        "backspace" | "delete" if !stepped => Some(None),
        _ => model::key_score(format, key).map(Some),
    }
}

/// The score control.
pub struct ScoreEditor {
    id: SharedString,
    format: ScoreFormat,
    score: Option<FormatScore>,
    enabled: bool,
    /// The typed value, for the stepped formats.
    field: Entity<TextField>,
    /// Set while the field is rewritten from the score, so the rewrite
    /// is not read back as typing.
    syncing: bool,
    /// The number box's and the step buttons' height.
    box_h: Pixels,
    slider: crate::ui::slider::SliderState,
    focus: FocusHandle,
}

impl EventEmitter<ScoreSet> for ScoreEditor {}

impl Focusable for ScoreEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ScoreEditor {
    /// A control `id` for `score` in `format`.
    pub fn new(
        id: impl Into<SharedString>,
        format: ScoreFormat,
        score: Option<FormatScore>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::sized(id, format, score, px(FIELD_H), cx)
    }

    /// The control with its number box and step buttons `height` tall.
    pub fn sized(
        id: impl Into<SharedString>,
        format: ScoreFormat,
        score: Option<FormatScore>,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextField::new("–".into(), 5, cx)
                .bare(height - px(2.0), px(14.0))
                .centered()
        });
        cx.subscribe(&field, |this, field, event, cx| {
            if this.syncing || *event != FieldEvent::Changed {
                return;
            }
            let typed = field.read(cx).text().to_owned();
            if let Some(score) = model::parse_score(this.format, &typed)
                && score != this.score
            {
                this.score = score;
                cx.emit(ScoreSet(score));
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            id: id.into(),
            format,
            score,
            enabled: true,
            field,
            syncing: false,
            box_h: height,
            slider: crate::ui::slider::SliderState::new(),
            focus: cx.focus_handle(),
        };
        this.sync_field(cx);
        this
    }

    /// The score shown.
    #[must_use]
    pub fn score(&self) -> Option<FormatScore> {
        self.score
    }

    /// The format shown.
    #[must_use]
    pub fn format(&self) -> ScoreFormat {
        self.format
    }

    /// The typed value's field, for tests.
    #[cfg(test)]
    pub(crate) fn field(&self) -> &Entity<TextField> {
        &self.field
    }

    /// Shows `score` in `format`, without reporting it.
    pub fn show(
        &mut self,
        format: ScoreFormat,
        score: Option<FormatScore>,
        cx: &mut Context<Self>,
    ) {
        if self.format == format && self.score == score {
            return;
        }
        // The same score typed another way ("8,5" for "8.5") stays as
        // typed.
        let typed = model::parse_score(self.format, self.field.read(cx).text());
        let same_format = self.format == format;
        self.format = format;
        self.score = score;
        if !same_format || typed != Some(score) {
            self.sync_field(cx);
        }
        cx.notify();
    }

    /// Whether it can be used.
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.enabled = enabled;
        cx.notify();
    }

    /// Sets the score as the user does, and reports it.
    pub fn set(&mut self, score: Option<FormatScore>, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        let score = score.and_then(|s| s.in_format(self.format));
        let changed = score != self.score;
        self.score = score;
        self.sync_field(cx);
        if changed {
            cx.emit(ScoreSet(score));
        }
        cx.notify();
    }

    fn sync_field(&mut self, cx: &mut Context<Self>) {
        let text = model::field_text(self.format, self.score);
        if self.field.read(cx).text() == text {
            return;
        }
        self.syncing = true;
        self.field.update(cx, |f, cx| {
            f.clear(cx);
            f.insert(&text, cx);
        });
        self.syncing = false;
    }

    /// Handles a key pressed on the control. Returns whether it was the
    /// control's.
    pub fn key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.enabled {
            return false;
        }
        match key_score(self.format, self.score, key) {
            Some(score) => {
                self.set(score, cx);
                true
            }
            None => false,
        }
    }

    fn key_down(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) {
        if e.keystroke.modifiers.modified() {
            return;
        }
        // Typing in the field is the field's, digits included.
        let key = e.keystroke.key.as_str();
        let typing =
            model::stepped(self.format) && !matches!(key, "up" | "down" | "pageup" | "pagedown");
        if typing {
            return;
        }
        if self.key(key, cx) {
            cx.stop_propagation();
        }
    }

    fn stepped(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let id = self.id.clone();
        let enabled = self.enabled;
        let this = cx.entity().downgrade();
        let step = |by: i32| {
            let this = this.clone();
            Rc::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |t, cx| {
                    let s = model::step_score(t.format, t.score, by);
                    t.set(s, cx);
                });
            }) as controls::OnClick
        };
        let stepper = controls::Stepper {
            id: format!("{id}-step").into(),
            value: SharedString::default(),
            of: model::out_of(self.format).map(SharedString::from),
            can_less: self.score.is_some(),
            can_more: self
                .score
                .is_none_or(|s| s.tenths() < self.format.max_tenths()),
            enabled,
            less: step(-1),
            more: step(1),
        };
        let focused = self.field.focus_handle(cx).is_focused(window);
        // One frame: the field draws no box of its own, and focus shows
        // on this one.
        let shown = model::field_text(self.format, self.score);
        let field_id = format!("{id}-field");
        let value = div()
            .debug_selector(move || field_id.clone())
            .h(self.box_h)
            .w(px(FIELD_W))
            .px(theme.spacing.sm)
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .border_1()
            .border_color(if focused { c.accent } else { c.border_strong })
            .bg(c.background)
            .font_weight(theme.weights.bold)
            .font_features(gpui::FontFeatures(std::sync::Arc::new(vec![(
                "tnum".into(),
                1,
            )])))
            .map(|d| {
                if enabled {
                    d.child(self.field.clone())
                } else {
                    d.opacity(DISABLED)
                        .text_color(if shown.is_empty() {
                            c.text_muted
                        } else {
                            c.text
                        })
                        .child(if shown.is_empty() {
                            "–".to_owned()
                        } else {
                            shown
                        })
                }
            });
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(stepper.boxed(value, self.box_h, cx))
            .child(self.slider_el(&id, enabled, cx))
    }
}

impl ScoreEditor {
    /// The slider along the whole scale, a step per stepper step. It
    /// shows each step while dragged and keeps the value at the release.
    fn slider_el(
        &self,
        id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let format = self.format;
        let step = format.step_tenths().max(1);
        let pos = self
            .score
            .and_then(|s| s.in_format(format))
            .map_or(0, |s| u32::from(s.tenths() / step));
        let this = cx.entity().downgrade();
        crate::ui::slider::Slider {
            id: format!("{id}-slider").into(),
            names: &["thumb"],
            max: u32::from(format.max_tenths() / step),
            values: vec![pos],
            big_step: 10,
            enabled,
            on: self.score.is_some(),
            keyboard: false,
            label: None,
            state: self.slider.clone(),
            on_slide: Rc::new(move |_, at, _, _, cx| {
                let tenths = u16::try_from(at).unwrap_or(0).saturating_mul(step);
                let score = FormatScore::new(format, tenths);
                let _ = this.update(cx, |t, cx| t.set(score, cx));
            }),
        }
        .render(cx)
    }
}

impl Render for ScoreEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let id = self.id.clone();
        let this = cx.entity().downgrade();
        let pick = {
            let this = this.clone();
            Rc::new(
                move |s: Option<FormatScore>, _: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |t, cx| t.set(s, cx));
                },
            ) as controls::OnScore
        };
        let control = if model::stepped(self.format) {
            self.stepped(window, cx)
        } else {
            controls::score_buttons(&id, self.format, self.score, self.enabled, cx, &pick)
        };
        // Shown while there is a score to take away.
        let clear = self.score.is_some().then(|| {
            controls::no_score(
                gpui::ElementId::Name(format!("{id}-clear").into()),
                self.enabled,
                cx,
                move |_, window, cx| {
                    let _ = this.update(cx, |t, cx| {
                        t.set(None, cx);
                        // Clear goes with the score: focus stays on the
                        // control rather than falling out of it.
                        if model::stepped(t.format) {
                            let field = t.field.focus_handle(cx);
                            window.focus(&field, cx);
                        } else {
                            window.focus(&t.focus, cx);
                        }
                    });
                },
            )
        });
        let stepped = model::stepped(self.format);
        let selector = format!(
            "{id}:{}",
            self.score.map_or_else(String::new, |s| s.to_string())
        );
        div()
            .id(gpui::ElementId::Name(id.clone()))
            .debug_selector(move || selector.clone())
            .track_focus(&self.focus)
            .key_context("ScoreEditor")
            .on_key_down(cx.listener(|this, e, _, cx| this.key_down(e, cx)))
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .map(|d| {
                if stepped {
                    // The field's row, Clear at its end, then the slider.
                    d.child(
                        div().relative().child(control).children(
                            clear.map(|c| div().absolute().top(px(1.0)).right_0().child(c)),
                        ),
                    )
                } else {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(theme.spacing.sm)
                            .child(control)
                            .children(clear),
                    )
                }
            })
    }
}

/// The popover's number box: tall as its step buttons. In the dialog
/// the box is as tall as the dialog's other number boxes.
const FIELD_H: f32 = 34.0;
/// The number box's width: wide enough for "10.0" and "100", and the
/// width of the dialog's other number boxes.
const FIELD_W: f32 = 72.0;

/// The header's score box: the score in the account's format, opening
/// the control in a popover under it.
pub struct ScoreMenu {
    editor: Entity<ScoreEditor>,
    /// The score last reported or shown: what the entry holds. The
    /// popover's changes wait for a mouse-up, Enter or its closing, so a
    /// drag or a held key is one edit, and a field being retyped sends
    /// nothing until it is done.
    committed: Option<FormatScore>,
    open: bool,
    enabled: bool,
    trigger: Bounds<Pixels>,
    focus: FocusHandle,
}

impl EventEmitter<ScoreSet> for ScoreMenu {}

impl Focusable for ScoreMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ScoreMenu {
    /// A closed box for `score` in `format`.
    pub fn new(format: ScoreFormat, score: Option<FormatScore>, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| ScoreEditor::new("entry-score-pop", format, score, cx));
        cx.subscribe(&editor, |_, _, _: &ScoreSet, cx| cx.notify())
            .detach();
        Self {
            editor,
            committed: score,
            open: false,
            enabled: true,
            trigger: Bounds::default(),
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// The control in the popover.
    #[must_use]
    pub fn editor(&self) -> &Entity<ScoreEditor> {
        &self.editor
    }

    /// Whether the popover is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Shows `score` in `format`, without reporting it. A change being
    /// made in the open popover is kept.
    pub fn show(
        &mut self,
        format: ScoreFormat,
        score: Option<FormatScore>,
        cx: &mut Context<Self>,
    ) {
        let editing = self.open && self.editor.read(cx).score() != self.committed;
        let same = self.editor.read(cx).format() == format;
        if editing && same {
            return;
        }
        self.committed = score;
        self.editor.update(cx, |e, cx| e.show(format, score, cx));
        cx.notify();
    }

    /// Reports the popover's score, when it differs from the entry's.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        let score = self.editor.read(cx).score();
        if score != self.committed {
            self.committed = score;
            cx.emit(ScoreSet(score));
        }
    }

    /// Whether it can be used; off, it closes and leaves the tab order.
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.enabled = enabled;
        if !enabled {
            self.open = false;
        }
        self.editor.update(cx, |e, cx| e.set_enabled(enabled, cx));
        cx.notify();
    }

    /// Opens or closes the popover.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.close(cx);
        } else {
            self.open = self.enabled;
            cx.notify();
        }
    }

    /// Closes the popover, reporting its score.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            self.commit(cx);
            cx.notify();
        }
    }

    fn key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.modifiers.modified() || !self.enabled {
            return;
        }
        let key = e.keystroke.key.as_str();
        match (self.open, key) {
            (false, "enter" | "space" | "down") => self.toggle(cx),
            (true, "escape") => {
                self.close(cx);
                window.focus(&self.focus, cx);
            }
            (true, "tab") => {
                self.close(cx);
                return;
            }
            (true, "enter") => self.close(cx),
            (true, _) => {
                // The popover's keys, while focus is still on the box.
                let used = self.editor.update(cx, |ed, cx| {
                    let typed = model::stepped(ed.format()) && key.len() == 1;
                    !typed && ed.key(key, cx)
                });
                if !used {
                    return;
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Follows the trigger. The popover closes when the trigger moves,
    /// as the page under it did, but not when it only grows or shrinks:
    /// the score it shows changes width as the popover edits it, and
    /// closing then ended every drag at its first step.
    fn place(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.trigger == bounds {
            return;
        }
        let placed = self.trigger != Bounds::default();
        let moved = self.trigger.origin != bounds.origin;
        self.trigger = bounds;
        if self.open && placed && moved {
            self.close(cx);
        }
        cx.notify();
    }

    fn popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .id("entry-score-popover")
            .debug_selector(|| "entry-score-popover".into())
            .occlude()
            .w(px(320.0))
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .rounded(theme.radii.xl)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface)
            .shadow(theme.shadows.popover.clone())
            .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                if !this.trigger.contains(&e.position) {
                    this.close(cx);
                }
            }))
            // A click or a drag ends with the button's release, wherever.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.commit(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.commit(cx)),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(
                        div()
                            .font_weight(theme.weights.bold)
                            .child(cx.t("entry-score")),
                    ),
            )
            .child(self.editor.clone())
    }
}

/// What the header's box shows for `score` in `format`: the value and
/// its scale, the face's name, or "No score".
pub fn score_text(
    format: ScoreFormat,
    score: Option<FormatScore>,
    cx: &App,
) -> (SharedString, Option<&'static str>) {
    let shown = score.and_then(|s| s.in_format(format));
    match shown {
        None => (cx.t("entry-no-score"), None),
        Some(s) => match s.smiley() {
            Some(face) => (cx.t(model::face_label(face)), None),
            None => (
                model::score_text(format, Some(s))
                    .unwrap_or_default()
                    .into(),
                model::out_of(format),
            ),
        },
    }
}

impl Render for ScoreMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let ed = self.editor.read(cx);
        let (format, score) = (ed.format(), ed.score());
        let (text, out_of) = score_text(format, score, cx);
        let ring = crate::ui::focus_ring(&theme);
        let view = cx.entity();
        let enabled = self.enabled;
        let star = model::starred(format) && score.is_some();
        let selector = format!("entry-score:{text}");
        let trigger = controls::field_box("entry-score", self.open, cx)
            .debug_selector(move || selector.clone())
            .min_w(px(118.0))
            .when(enabled, |d| {
                d.track_focus(&self.focus)
                    .key_context("ScoreMenu")
                    .on_key_down(cx.listener(Self::key_down))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle(cx)),
                    )
                    .cursor_pointer()
                    .hover(move |s| s.border_color(c.text_muted))
                    .focus_visible(move |s| s.shadow(ring))
            })
            .when(!enabled, |d| d.opacity(DISABLED))
            .when(star, |d| d.child(icon(Icon::Star, 14.0, c.accent)))
            .child(div().flex_1().min_w_0().truncate().child(text))
            .when_some(out_of, |d, o| {
                d.child(
                    div()
                        .font_weight(theme.weights.medium)
                        .text_color(c.text_muted)
                        .child(o),
                )
            })
            .child(icon(
                if self.open {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                },
                14.0,
                c.text_muted,
            ))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        cx.defer(move |cx| view.update(cx, |this, cx| this.place(bounds, cx)));
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        div()
            .flex()
            .flex_col()
            .line_height(relative(theme.line.control))
            .child(trigger.relative())
            .when(self.open, |d| {
                d.child(
                    deferred(
                        anchored()
                            .attach(self.trigger, Anchor::BottomLeft)
                            .offset(point(px(0.0), theme.spacing.sm))
                            .child(self.popover(cx)),
                    )
                    .with_priority(1),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    use super::*;

    fn s(format: ScoreFormat, tenths: u16) -> Option<FormatScore> {
        FormatScore::new(format, tenths)
    }

    #[test]
    fn keys_follow_each_format() {
        let h = ScoreFormat::Point100;
        assert_eq!(key_score(h, s(h, 850), "up"), Some(s(h, 860)));
        assert_eq!(key_score(h, s(h, 850), "pagedown"), Some(s(h, 750)));
        assert_eq!(key_score(h, s(h, 850), "7"), None, "typed, not a key");
        let d = ScoreFormat::Point10Decimal;
        assert_eq!(key_score(d, s(d, 85), "left"), Some(s(d, 80)));
        assert_eq!(key_score(d, s(d, 85), "pageup"), Some(s(d, 95)));
        let t = ScoreFormat::Point10;
        assert_eq!(key_score(t, None, "0"), Some(s(t, 100)));
        assert_eq!(key_score(t, s(t, 30), "right"), Some(s(t, 40)));
        assert_eq!(key_score(t, s(t, 30), "backspace"), Some(None));
        let f = ScoreFormat::Point3;
        assert_eq!(key_score(f, None, "2"), Some(s(f, 20)));
        assert_eq!(key_score(ScoreFormat::Point5, None, "x"), None);
    }

    fn editor(
        format: ScoreFormat,
        score: Option<FormatScore>,
        cx: &mut TestAppContext,
    ) -> (Entity<ScoreEditor>, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        cx.add_window_view(move |_, cx| ScoreEditor::new("score", format, score, cx))
    }

    fn sets(
        e: &Entity<ScoreEditor>,
        cx: &mut VisualTestContext,
    ) -> Rc<std::cell::RefCell<Vec<Option<FormatScore>>>> {
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(e, move |_, ScoreSet(p), _| sink.borrow_mut().push(*p))
                .detach();
        });
        seen
    }

    #[gpui::test]
    fn a_click_on_a_star_sets_it_and_no_score_clears_it(cx: &mut TestAppContext) {
        let st = ScoreFormat::Point5;
        let (e, cx) = editor(st, s(st, 40), cx);
        let seen = sets(&e, cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("score-3:true").is_some());
        assert!(cx.debug_bounds("score-4:false").is_some());
        let star = cx.debug_bounds("score-1:true").unwrap();
        cx.simulate_click(star.center(), gpui::Modifiers::none());
        assert_eq!(e.read_with(cx, |e, _| e.score()), s(st, 20));
        e.update(cx, |e, cx| e.set(None, cx));
        assert_eq!(*seen.borrow(), [s(st, 20), None]);
    }

    #[gpui::test]
    fn a_score_from_another_format_shows_in_the_accounts(cx: &mut TestAppContext) {
        let st = ScoreFormat::Point5;
        let (e, cx) = editor(st, None, cx);
        e.update(cx, |e, cx| e.set(s(ScoreFormat::Point100, 850), cx));
        assert_eq!(e.read_with(cx, |e, _| e.score()), s(st, 40));
    }

    #[gpui::test]
    fn typing_a_decimal_score_sets_it_rounded(cx: &mut TestAppContext) {
        let d = ScoreFormat::Point10Decimal;
        let (e, cx) = editor(d, s(d, 85), cx);
        let seen = sets(&e, cx);
        cx.run_until_parked();
        let field = e.read_with(cx, |e, _| e.field().clone());
        assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "8.5");
        cx.update(|w, cx| w.focus(&field.focus_handle(cx), cx));
        field.update(cx, TextField::clear);
        cx.simulate_input("7,3");
        assert_eq!(e.read_with(cx, |e, _| e.score()), s(d, 73));
        // The arrows step from the field too, and rewrite it.
        cx.simulate_keystrokes("up");
        assert_eq!(e.read_with(cx, |e, _| e.score()), s(d, 78));
        assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "7.8");
        assert_eq!(seen.borrow().last(), Some(&s(d, 78)));
        // Clearing the field clears the score.
        field.update(cx, TextField::clear);
        assert_eq!(e.read_with(cx, |e, _| e.score()), None);
    }

    #[gpui::test]
    fn a_disabled_control_takes_nothing(cx: &mut TestAppContext) {
        let t = ScoreFormat::Point10;
        let (e, cx) = editor(t, s(t, 50), cx);
        let seen = sets(&e, cx);
        e.update(cx, |e, cx| {
            e.set_enabled(false, cx);
            assert!(!e.key("9", cx));
            e.set(s(t, 90), cx);
        });
        assert_eq!(e.read_with(cx, |e, _| e.score()), s(t, 50));
        assert!(seen.borrow().is_empty());
    }

    #[gpui::test]
    fn the_menu_opens_from_the_keyboard_and_picks_with_digits(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let t = ScoreFormat::Point10;
        let (menu, cx) = cx.add_window_view(|_, cx| ScoreMenu::new(t, None, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("entry-score:No score").is_some());
        cx.update(|w, cx| w.focus(&menu.focus_handle(cx), cx));
        cx.simulate_keystrokes("enter");
        assert!(menu.read_with(cx, |m, _| m.is_open()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("entry-score-popover").is_some());
        cx.simulate_keystrokes("7");
        assert_eq!(
            menu.read_with(cx, |m, cx| m.editor().read(cx).score()),
            s(t, 70)
        );
        cx.simulate_keystrokes("escape");
        assert!(!menu.read_with(cx, |m, _| m.is_open()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("entry-score:7").is_some());
        // Disabled: neither the click nor the keys open it.
        menu.update(cx, |m, cx| m.set_enabled(false, cx));
        cx.simulate_keystrokes("enter");
        assert!(!menu.read_with(cx, |m, _| m.is_open()));
    }

    fn menu_sets(
        menu: &Entity<ScoreMenu>,
        cx: &mut VisualTestContext,
    ) -> Rc<std::cell::RefCell<Vec<Option<FormatScore>>>> {
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(menu, move |_, ScoreSet(p), _| sink.borrow_mut().push(*p))
                .detach();
        });
        seen
    }

    #[gpui::test]
    fn one_drag_along_the_slider_is_one_edit(cx: &mut TestAppContext) {
        let h = ScoreFormat::Point100;
        let (menu, cx) = popover(h, s(h, 500), cx);
        let seen = menu_sets(&menu, cx);
        let track = at(cx, "entry-score-pop-slider");
        let y = track.center().y;
        // The thumb's centre runs a half thumb in from each end.
        let x = |f: f32| track.left() + px(8.0) + (track.size.width - px(16.0)) * f;
        let field = menu.read_with(cx, |m, cx| m.editor().read(cx).field().clone());
        let redraw = |cx: &mut VisualTestContext| {
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update(|w, cx| {
                    let _ = w.draw(cx);
                });
            }
        };
        // A press on the thumb grabs it: nothing moves.
        cx.simulate_mouse_down(gpui::point(x(0.5), y), MouseButton::Left, Modifiers::none());
        redraw(cx);
        assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "50");
        // The trigger's score changes width as it goes: the popover stays
        // open, and the field shows every step.
        for (f, shown) in [(0.55, "55"), (0.6, "60"), (0.7, "70")] {
            cx.simulate_mouse_move(
                gpui::point(x(f), y),
                Some(MouseButton::Left),
                Modifiers::none(),
            );
            redraw(cx);
            assert!(
                menu.read_with(cx, |m, _| m.is_open()),
                "open while dragging"
            );
            assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), shown);
        }
        assert!(seen.borrow().is_empty(), "nothing while dragging");
        cx.simulate_mouse_up(gpui::point(x(0.7), y), MouseButton::Left, Modifiers::none());
        redraw(cx);
        assert_eq!(*seen.borrow(), [s(h, 700)], "one edit, the last value");
        // Closing sends nothing more.
        menu.update(cx, ScoreMenu::close);
        assert_eq!(seen.borrow().len(), 1);
    }

    #[gpui::test]
    fn the_popover_stays_open_as_its_trigger_grows(cx: &mut TestAppContext) {
        let d = ScoreFormat::Point10Decimal;
        let (menu, cx) = popover(d, None, cx);
        let before = at(cx, "entry-score:No score");
        let track = at(cx, "entry-score-pop-slider");
        let y = track.center().y;
        cx.simulate_mouse_down(
            gpui::point(track.right() - px(2.0), y),
            MouseButton::Left,
            Modifiers::none(),
        );
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|w, cx| {
                let _ = w.draw(cx);
            });
        }
        let after = at(cx, "entry-score:10.0");
        assert_ne!(before.size, after.size, "the trigger changed width");
        assert!(menu.read_with(cx, |m, _| m.is_open()), "still open");
    }

    #[gpui::test]
    fn escape_during_a_drag_keeps_the_score_and_the_popover(cx: &mut TestAppContext) {
        let h = ScoreFormat::Point100;
        let (menu, cx) = popover(h, s(h, 300), cx);
        let seen = menu_sets(&menu, cx);
        cx.update(|w, cx| w.focus(&menu.focus_handle(cx), cx));
        let track = at(cx, "entry-score-pop-slider");
        let y = track.center().y;
        let x = |f: f32| track.left() + px(8.0) + (track.size.width - px(16.0)) * f;
        cx.simulate_mouse_down(gpui::point(x(0.3), y), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            gpui::point(x(0.8), y),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(gpui::point(x(0.8), y), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            menu.read_with(cx, |m, _| m.is_open()),
            "Escape went to the drag"
        );
        assert_eq!(
            menu.read_with(cx, |m, cx| m.editor().read(cx).score()),
            s(h, 300)
        );
        menu.update(cx, ScoreMenu::close);
        assert!(seen.borrow().is_empty(), "nothing sent");
    }

    #[gpui::test]
    fn held_keys_and_retyping_wait_for_enter(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let d = ScoreFormat::Point10Decimal;
        let (menu, cx) = cx.add_window_view(move |_, cx| ScoreMenu::new(d, s(d, 85), cx));
        let seen = menu_sets(&menu, cx);
        cx.update(|w, cx| w.focus(&menu.focus_handle(cx), cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("up up up");
        let field = menu.read_with(cx, |m, cx| m.editor().read(cx).field().clone());
        // Retyping empties the field on the way: no edit for that.
        field.update(cx, TextField::clear);
        cx.update(|w, cx| w.focus(&field.focus_handle(cx), cx));
        cx.simulate_input("6");
        assert!(seen.borrow().is_empty(), "{:?}", seen.borrow());
        // The new score shows wherever the entry is refreshed meanwhile.
        menu.update(cx, |m, cx| m.show(d, s(d, 85), cx));
        assert_eq!(
            menu.read_with(cx, |m, cx| m.editor().read(cx).score()),
            s(d, 60)
        );
        menu.update(cx, ScoreMenu::close);
        assert_eq!(*seen.borrow(), [s(d, 60)]);
    }

    struct Row(Entity<ScoreMenu>);

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().flex().items_start().child(self.0.clone())
        }
    }

    fn popover(
        format: ScoreFormat,
        score: Option<FormatScore>,
        cx: &mut TestAppContext,
    ) -> (Entity<ScoreMenu>, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        let menu = gpui::AppContext::new(cx, |cx| ScoreMenu::new(format, score, cx));
        let inner = menu.clone();
        // In a row, as the header holds it: the trigger is as wide as
        // its score.
        let (_, cx) = cx.add_window_view(move |_, _| Row(inner));
        cx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        menu.update(cx, ScoreMenu::toggle);
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|w, cx| {
                let _ = w.draw(cx);
            });
        }
        (menu, cx)
    }

    fn at(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
        let s: &'static str = Box::leak(selector.to_owned().into_boxed_str());
        cx.debug_bounds(s)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    fn inside(inner: Bounds<Pixels>, outer: Bounds<Pixels>, what: &str) {
        let e = px(0.5);
        assert!(
            inner.left() >= outer.left() - e
                && inner.right() <= outer.right() + e
                && inner.top() >= outer.top() - e
                && inner.bottom() <= outer.bottom() + e,
            "{what}: {inner:?} outside {outer:?}"
        );
    }

    #[gpui::test]
    fn the_typed_formats_draw_one_field_frame_and_alike_steppers(cx: &mut TestAppContext) {
        for format in [ScoreFormat::Point100, ScoreFormat::Point10Decimal] {
            let (menu, cx) = popover(format, None, cx);
            let pop = at(cx, "entry-score-popover");
            let frame = at(cx, "entry-score-pop-field");
            let (minus, plus) = (
                at(cx, "entry-score-pop-step-minus"),
                at(cx, "entry-score-pop-step-plus"),
            );
            assert_eq!(minus.size, plus.size, "{format:?}: the steppers alike");
            assert_eq!(
                minus.size.height, frame.size.height,
                "{format:?}: one height"
            );
            assert!(frame.left() > minus.right() && plus.left() > frame.right());
            // The field draws its text inside the one frame, with no box of
            // its own: its line is the frame's height less the border.
            let field = menu.read_with(cx, |m, cx| m.editor().read(cx).field().clone());
            let text = field
                .read_with(cx, |f, _| f.drawn_bounds())
                .expect("the field is drawn");
            assert!(
                field.read_with(cx, |f, _| f.is_bare()),
                "{format:?}: the field draws no box of its own"
            );
            inside(text, frame, "the text");
            let centre = |b: Bounds<Pixels>| b.center();
            let (t, f) = (centre(text), centre(frame));
            assert!(
                (t.x - f.x).abs() <= px(1.0) && (t.y - f.y).abs() <= px(1.0),
                "{format:?}: the text centred in the frame: {text:?} in {frame:?}"
            );
            for part in [frame, minus, plus, at(cx, "entry-score-pop-slider")] {
                inside(part, pop, "the popover");
            }
            assert!(cx.debug_bounds("score-clear").is_none(), "nothing to clear");
        }
    }

    #[gpui::test]
    fn the_thumb_stays_on_the_track_at_both_ends(cx: &mut TestAppContext) {
        let h = ScoreFormat::Point100;
        let (menu, cx) = popover(h, None, cx);
        for score in [None, s(h, 10), s(h, 1000)] {
            let editor = menu.read_with(cx, |m, _| m.editor().clone());
            editor.update(cx, |e, cx| e.show(h, score, cx));
            cx.run_until_parked();
            cx.update(|w, cx| {
                let _ = w.draw(cx);
            });
            let track = at(cx, "entry-score-pop-slider-track");
            let thumb = at(cx, "entry-score-pop-slider-thumb");
            assert!(
                thumb.left() >= track.left() - px(0.5) && thumb.right() <= track.right() + px(0.5),
                "{score:?}: {thumb:?} off {track:?}"
            );
        }
        let max = at(cx, "entry-score-pop-slider-thumb");
        let track = at(cx, "entry-score-pop-slider-track");
        assert!((max.right() - track.right()).abs() <= px(0.5), "at the end");
    }

    #[gpui::test]
    fn clear_shows_with_a_score_and_sits_clear_of_the_row(cx: &mut TestAppContext) {
        for format in ScoreFormat::ALL {
            let top = FormatScore::new(format, format.max_tenths());
            let (_, cx) = popover(format, top, cx);
            let pop = at(cx, "entry-score-popover");
            let clear = at(cx, "score-clear");
            inside(clear, pop, "Clear");
            if model::stepped(format) {
                let plus = at(cx, "entry-score-pop-step-plus");
                assert!(clear.left() > plus.right(), "{format:?}: beside the row");
                let slider = at(cx, "entry-score-pop-slider");
                assert!(
                    clear.bottom() <= slider.top(),
                    "{format:?}: above the slider"
                );
            }
        }
    }
}
