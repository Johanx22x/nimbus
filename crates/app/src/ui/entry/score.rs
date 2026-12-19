// SPDX-FileCopyrightText: 2026 The Teno contributors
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
    model::ScoreFormat,
};
use crate::{
    i18n::Translate as _,
    theme::Theme,
    ui::{
        icons::{Icon, icon},
        input::{FieldEvent, TextField},
    },
};

/// The score was set: points 1–100, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScoreSet(pub Option<u8>);

/// What a key does to a score of `format` now `points`: the new score,
/// or `None` when the key is not the control's.
#[must_use]
pub fn key_score(format: ScoreFormat, points: Option<u8>, key: &str) -> Option<Option<u8>> {
    match key {
        "left" | "down" => Some(format.stepped_by(points, -1)),
        "right" | "up" => Some(format.stepped_by(points, 1)),
        "pageup" if format == ScoreFormat::Point100 => Some(format.stepped_by(points, 10)),
        "pagedown" if format == ScoreFormat::Point100 => Some(format.stepped_by(points, -10)),
        "pageup" | "pagedown" if format == ScoreFormat::Point10Decimal => {
            Some(format.stepped_by(points, if key == "pageup" { 2 } else { -2 }))
        }
        "backspace" | "delete" if !format.stepped() => Some(None),
        _ => format.key_points(key).map(Some),
    }
}

/// The score control.
pub struct ScoreEditor {
    id: SharedString,
    format: ScoreFormat,
    points: Option<u8>,
    enabled: bool,
    /// The typed value, for the stepped formats.
    field: Entity<TextField>,
    /// Set while the field is rewritten from the score, so the rewrite
    /// is not read back as typing.
    syncing: bool,
    focus: FocusHandle,
}

impl EventEmitter<ScoreSet> for ScoreEditor {}

impl Focusable for ScoreEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ScoreEditor {
    /// A control `id` for `points` in `format`.
    pub fn new(
        id: impl Into<SharedString>,
        format: ScoreFormat,
        points: Option<u8>,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| TextField::new("–".into(), 5, cx));
        cx.subscribe(&field, |this, field, event, cx| {
            if this.syncing || *event != FieldEvent::Changed {
                return;
            }
            let typed = field.read(cx).text().to_owned();
            if let Some(points) = this.format.parse(&typed)
                && points != this.points
            {
                this.points = points;
                cx.emit(ScoreSet(points));
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            id: id.into(),
            format,
            points,
            enabled: true,
            field,
            syncing: false,
            focus: cx.focus_handle(),
        };
        this.sync_field(cx);
        this
    }

    /// The score shown.
    #[must_use]
    pub fn points(&self) -> Option<u8> {
        self.points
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

    /// Shows `points` in `format`, without reporting it.
    pub fn show(&mut self, format: ScoreFormat, points: Option<u8>, cx: &mut Context<Self>) {
        if self.format == format && self.points == points {
            return;
        }
        // The same score typed another way ("8,5" for "8.5") stays as
        // typed.
        let typed = self.format.parse(self.field.read(cx).text());
        self.format = format;
        self.points = points;
        if typed != Some(points) {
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
    pub fn set(&mut self, points: Option<u8>, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        let points = points.filter(|p| *p > 0).map(|p| p.min(100));
        let changed = points != self.points;
        self.points = points;
        self.sync_field(cx);
        if changed {
            cx.emit(ScoreSet(points));
        }
        cx.notify();
    }

    fn sync_field(&mut self, cx: &mut Context<Self>) {
        let text = self.format.field_text(self.points);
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
        match key_score(self.format, self.points, key) {
            Some(points) => {
                self.set(points, cx);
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
        let typing = self.format.stepped() && !matches!(key, "up" | "down" | "pageup" | "pagedown");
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
        let set = {
            let this = this.clone();
            Rc::new(move |p: Option<u8>, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |t, cx| t.set(p, cx));
            }) as controls::OnScore
        };
        let step = |by: i32| {
            let this = this.clone();
            Rc::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |t, cx| {
                    let p = t.format.stepped_by(t.points, by);
                    t.set(p, cx);
                });
            }) as controls::OnClick
        };
        let stepper = controls::Stepper {
            id: format!("{id}-step").into(),
            value: SharedString::default(),
            of: self.format.out_of().map(SharedString::from),
            can_less: self.points.is_some(),
            can_more: self.points != Some(100),
            enabled,
            less: step(-1),
            more: step(1),
        };
        let focused = self.field.focus_handle(cx).is_focused(window);
        let value = div()
            .h(px(36.0))
            .px(theme.spacing.sm)
            .flex()
            .items_center()
            .rounded(px(8.0))
            .border_1()
            .border_color(if focused { c.accent } else { c.border_strong })
            .bg(c.background)
            .font_weight(theme.weights.bold)
            .map(|d| {
                if enabled {
                    d.child(self.field.clone())
                } else {
                    d.opacity(DISABLED)
                        .child(self.format.field_text(self.points))
                }
            });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(stepper.boxed(value, cx))
            .child(controls::slider(
                &format!("{id}-slider"),
                self.format,
                self.points,
                enabled,
                cx,
                &set,
            ))
    }
}

impl Render for ScoreEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let id = self.id.clone();
        let this = cx.entity().downgrade();
        let pick = {
            let this = this.clone();
            Rc::new(move |p: Option<u8>, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |t, cx| t.set(p, cx));
            }) as controls::OnScore
        };
        let control = if self.format.stepped() {
            self.stepped(window, cx)
        } else {
            controls::score_buttons(&id, self.format, self.points, self.enabled, cx, &pick)
        };
        let clear = controls::no_score(
            gpui::ElementId::Name(format!("{id}-clear").into()),
            self.enabled && self.points.is_some(),
            cx,
            move |_, _, cx| {
                let _ = this.update(cx, |t, cx| t.set(None, cx));
            },
        );
        let selector = format!("{id}:{:?}", self.points);
        div()
            .id(gpui::ElementId::Name(id.clone()))
            .debug_selector(move || selector.clone())
            .track_focus(&self.focus)
            .key_context("ScoreEditor")
            .on_key_down(cx.listener(|this, e, _, cx| this.key_down(e, cx)))
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(control)
                    .child(clear),
            )
    }
}

/// The header's score box: the score in the account's format, opening
/// the control in a popover under it.
pub struct ScoreMenu {
    editor: Entity<ScoreEditor>,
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
    /// A closed box for `points` in `format`.
    pub fn new(format: ScoreFormat, points: Option<u8>, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| ScoreEditor::new("entry-score-pop", format, points, cx));
        cx.subscribe(&editor, |_, _, set: &ScoreSet, cx| {
            cx.emit(*set);
            cx.notify();
        })
        .detach();
        Self {
            editor,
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

    /// Shows `points` in `format`, without reporting it.
    pub fn show(&mut self, format: ScoreFormat, points: Option<u8>, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.show(format, points, cx));
        cx.notify();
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
        self.open = self.enabled && !self.open;
        cx.notify();
    }

    /// Closes the popover.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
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
                    let typed = ed.format().stepped() && key.len() == 1;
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

    fn place(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.trigger == bounds {
            return;
        }
        let placed = self.trigger != Bounds::default();
        self.trigger = bounds;
        if self.open && placed {
            self.open = false;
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

/// What the header's box shows for `points` in `format`: the star, the
/// value and its scale, or "No score".
pub fn score_text(
    format: ScoreFormat,
    points: Option<u8>,
    cx: &App,
) -> (SharedString, Option<&'static str>) {
    match (format, points.filter(|p| *p > 0)) {
        (_, None) => (cx.t("entry-no-score"), None),
        (ScoreFormat::Point3, Some(p)) => (cx.t(super::model::Face::of(p).label()), None),
        (f, p) => (f.text(p).unwrap_or_default().into(), f.out_of()),
    }
}

impl Render for ScoreMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let ed = self.editor.read(cx);
        let (format, points) = (ed.format(), ed.points());
        let (text, out_of) = score_text(format, points, cx);
        let ring = crate::ui::focus_ring(&theme);
        let view = cx.entity();
        let enabled = self.enabled;
        let star = format.starred() && points.is_some();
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
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    #[test]
    fn keys_follow_each_format() {
        let h = ScoreFormat::Point100;
        assert_eq!(key_score(h, Some(85), "up"), Some(Some(86)));
        assert_eq!(key_score(h, Some(85), "pagedown"), Some(Some(75)));
        assert_eq!(key_score(h, Some(85), "7"), None, "typed, not a key");
        let d = ScoreFormat::Point10Decimal;
        assert_eq!(key_score(d, Some(85), "left"), Some(Some(80)));
        assert_eq!(key_score(d, Some(85), "pageup"), Some(Some(95)));
        let t = ScoreFormat::Point10;
        assert_eq!(key_score(t, None, "0"), Some(Some(100)));
        assert_eq!(key_score(t, Some(30), "right"), Some(Some(40)));
        assert_eq!(key_score(t, Some(30), "backspace"), Some(None));
        assert_eq!(key_score(ScoreFormat::Point3, None, "2"), Some(Some(50)));
        assert_eq!(key_score(ScoreFormat::Point5, None, "x"), None);
    }

    fn editor(
        format: ScoreFormat,
        points: Option<u8>,
        cx: &mut TestAppContext,
    ) -> (Entity<ScoreEditor>, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        cx.add_window_view(move |_, cx| ScoreEditor::new("score", format, points, cx))
    }

    fn sets(
        e: &Entity<ScoreEditor>,
        cx: &mut VisualTestContext,
    ) -> Rc<std::cell::RefCell<Vec<Option<u8>>>> {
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
        let (e, cx) = editor(ScoreFormat::Point5, Some(85), cx);
        let seen = sets(&e, cx);
        cx.run_until_parked();
        // Four stars are lit for 85.
        assert!(cx.debug_bounds("score-3:true").is_some());
        assert!(cx.debug_bounds("score-4:false").is_some());
        let star = cx.debug_bounds("score-1:true").unwrap();
        cx.simulate_click(star.center(), gpui::Modifiers::none());
        assert_eq!(e.read_with(cx, |e, _| e.points()), Some(40));
        let clear = cx.debug_bounds("score-clear").map(|b| b.center());
        assert!(clear.is_none(), "the clear link has no selector of its own");
        e.update(cx, |e, cx| e.set(None, cx));
        assert_eq!(*seen.borrow(), [Some(40), None]);
    }

    #[gpui::test]
    fn typing_a_decimal_score_sets_it_rounded(cx: &mut TestAppContext) {
        let (e, cx) = editor(ScoreFormat::Point10Decimal, Some(85), cx);
        let seen = sets(&e, cx);
        cx.run_until_parked();
        let field = e.read_with(cx, |e, _| e.field().clone());
        assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "8.5");
        cx.update(|w, cx| w.focus(&field.focus_handle(cx), cx));
        field.update(cx, TextField::clear);
        cx.simulate_input("7,3");
        assert_eq!(e.read_with(cx, |e, _| e.points()), Some(75));
        // The arrows step from the field too, and rewrite it.
        cx.simulate_keystrokes("up");
        assert_eq!(e.read_with(cx, |e, _| e.points()), Some(80));
        assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "8.0");
        assert_eq!(seen.borrow().last(), Some(&Some(80)));
        // Clearing the field clears the score.
        field.update(cx, TextField::clear);
        assert_eq!(e.read_with(cx, |e, _| e.points()), None);
    }

    #[gpui::test]
    fn a_disabled_control_takes_nothing(cx: &mut TestAppContext) {
        let (e, cx) = editor(ScoreFormat::Point10, Some(50), cx);
        let seen = sets(&e, cx);
        e.update(cx, |e, cx| {
            e.set_enabled(false, cx);
            assert!(!e.key("9", cx));
            e.set(Some(90), cx);
        });
        assert_eq!(e.read_with(cx, |e, _| e.points()), Some(50));
        assert!(seen.borrow().is_empty());
    }

    #[gpui::test]
    fn the_menu_opens_from_the_keyboard_and_picks_with_digits(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let (menu, cx) = cx.add_window_view(|_, cx| ScoreMenu::new(ScoreFormat::Point10, None, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("entry-score:No score").is_some());
        cx.update(|w, cx| w.focus(&menu.focus_handle(cx), cx));
        cx.simulate_keystrokes("enter");
        assert!(menu.read_with(cx, |m, _| m.is_open()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("entry-score-popover").is_some());
        cx.simulate_keystrokes("7");
        assert_eq!(
            menu.read_with(cx, |m, cx| m.editor().read(cx).points()),
            Some(70)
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
}
