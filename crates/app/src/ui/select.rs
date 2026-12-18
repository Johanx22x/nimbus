// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A select: a 44 px trigger that shows the chosen option, and a menu of
//! the options that opens under it, as the prototype's filter selects and
//! `.menu`.
//!
//! The menu floats over the screen and snaps inside the window. It works
//! from the keyboard: Enter, Space or the arrows open it; the arrows,
//! Home and End move through it; Enter or Space picks; Escape closes it
//! without a change, as does a click outside it.

use gpui::{
    Bounds, Context, ElementId, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, anchored, canvas, deferred, div,
    prelude::FluentBuilder as _, px, relative,
};

use crate::theme::Theme;

/// What a select reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectEvent {
    /// The option at this index was picked; it may be the one already
    /// chosen.
    Picked(usize),
}

/// The select.
pub struct Select {
    id: SharedString,
    options: Vec<SharedString>,
    selected: Option<usize>,
    placeholder: SharedString,
    open: bool,
    highlighted: usize,
    trigger: Bounds<Pixels>,
    focus: FocusHandle,
}

impl EventEmitter<SelectEvent> for Select {}

impl Focusable for Select {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Select {
    /// A closed select over `options` with `selected` chosen, showing
    /// `placeholder` when nothing is. `id` names its elements, and its
    /// test selectors: `{id}`, `{id}-menu` and `{id}-option-{index}`.
    pub fn new(
        id: impl Into<SharedString>,
        options: Vec<SharedString>,
        selected: Option<usize>,
        placeholder: SharedString,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected = selected.filter(|ix| *ix < options.len());
        Self {
            id: id.into(),
            options,
            selected,
            placeholder,
            open: false,
            highlighted: selected.unwrap_or(0),
            trigger: Bounds::default(),
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// The chosen option.
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Whether the menu is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Chooses `selected` without reporting it.
    pub fn set_selected(&mut self, selected: Option<usize>, cx: &mut Context<Self>) {
        self.selected = selected.filter(|ix| *ix < self.options.len());
        cx.notify();
    }

    /// Replaces the options, keeping the choice if it is still one of them.
    pub fn set_options(&mut self, options: Vec<SharedString>, cx: &mut Context<Self>) {
        self.options = options;
        self.selected = self.selected.filter(|ix| *ix < self.options.len());
        self.highlighted = self.highlighted.min(self.options.len().saturating_sub(1));
        cx.notify();
    }

    /// Opens the menu on the chosen option.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        if self.options.is_empty() {
            return;
        }
        self.open = true;
        self.highlighted = self.selected.unwrap_or(0);
        cx.notify();
    }

    /// Closes the menu without a change.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    /// Picks the option at `ix` and closes the menu.
    pub fn pick(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.options.len() {
            return;
        }
        self.selected = Some(ix);
        self.highlighted = ix;
        self.open = false;
        cx.emit(SelectEvent::Picked(ix));
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.modified() {
            return;
        }
        let last = self.options.len().saturating_sub(1);
        match (self.open, k.key.as_str()) {
            (false, "enter" | "space" | "down" | "up") => self.open(cx),
            (true, "escape") => self.close(cx),
            (true, "enter" | "space") => self.pick(self.highlighted, cx),
            (true, "down") => self.highlight(self.highlighted.saturating_add(1).min(last), cx),
            (true, "up") => self.highlight(self.highlighted.saturating_sub(1), cx),
            (true, "home") => self.highlight(0, cx),
            (true, "end") => self.highlight(last, cx),
            // Tab leaves the select; the menu goes with it.
            (true, "tab") => {
                self.close(cx);
                return;
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn highlight(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.highlighted = ix;
        cx.notify();
    }

    fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let id = self.id.clone();
        let rows = self.options.iter().enumerate().map(|(ix, label)| {
            let on = self.selected == Some(ix);
            let lit = self.highlighted == ix;
            let selector = format!("{id}-option-{ix}");
            div()
                .id(("option", ix))
                .debug_selector(move || selector.clone())
                .h(theme.layout.menu_row)
                .px(px(10.0))
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .rounded(px(7.0))
                .text_size(theme.text.body)
                .line_height(relative(theme.line.control))
                .text_color(if on { c.text } else { c.text_sub })
                .when(lit, |d| d.bg(c.surface_raised))
                .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
                .cursor_pointer()
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.highlighted != ix {
                        this.highlight(ix, cx);
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick(ix, cx);
                    window.focus(&this.focus, cx);
                }))
                .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                .when(on, |d| {
                    d.child(div().flex_none().text_color(c.accent).child("✓"))
                })
        });
        let selector = format!("{}-menu", self.id);
        div()
            .id("menu")
            .debug_selector(move || selector.clone())
            .occlude()
            .mt(theme.spacing.xs)
            .min_w(self.trigger.size.width.max(px(160.0)))
            .max_h(px(320.0))
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(theme.spacing.xxs)
            .rounded(theme.radii.card)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface)
            .shadow(theme.shadows.popover.clone())
            // A press on the trigger is the trigger's: it closes the menu
            // itself, and closing here first would open it again.
            .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                if !this.trigger.contains(&e.position) {
                    this.close(cx);
                }
            }))
            .children(rows)
    }
}

impl Render for Select {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (label, chosen) = match self.selected.and_then(|ix| self.options.get(ix)) {
            Some(label) => (label.clone(), true),
            None => (self.placeholder.clone(), false),
        };
        let ring = super::focus_ring(&theme);
        let view = cx.entity();
        let selector = self.id.to_string();
        let open = self.open;
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                div()
                    .id(ElementId::Name(self.id.clone()))
                    .debug_selector(move || selector.clone())
                    .track_focus(&self.focus)
                    .key_context("Select")
                    .on_key_down(cx.listener(|this, e, _, cx| this.key_down(e, cx)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.open {
                                this.close(cx);
                            } else {
                                this.open(cx);
                            }
                        }),
                    )
                    .relative()
                    .h(theme.layout.control)
                    .px(theme.spacing.md)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .rounded(theme.radii.lg)
                    .border_1()
                    .border_color(if open { c.border_strong } else { c.border })
                    .bg(c.surface)
                    .text_size(theme.text.body)
                    .line_height(relative(theme.line.control))
                    .text_color(if chosen { c.text } else { c.text_muted })
                    .hover(move |s| s.border_color(c.border_strong))
                    .focus_visible(move |s| s.shadow(ring))
                    .cursor_pointer()
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(div().flex_none().text_color(c.text_muted).child(if open {
                        "▴"
                    } else {
                        "▾"
                    }))
                    .child(
                        // Records where the trigger is: the menu is at least
                        // as wide, and a press on it is not a press outside.
                        canvas(
                            move |bounds, _, cx| {
                                cx.defer(move |cx| {
                                    view.update(cx, |this, cx| {
                                        if this.trigger != bounds {
                                            this.trigger = bounds;
                                            cx.notify();
                                        }
                                    });
                                });
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .when(open, |d| {
                d.child(
                    deferred(
                        // Under the trigger, where it was last drawn.
                        anchored()
                            .position(self.trigger.bottom_left())
                            .snap_to_window_with_margin(px(8.0))
                            .child(self.menu(cx)),
                    )
                    .with_priority(1),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, point, size};

    use super::*;

    fn open_select(cx: &mut TestAppContext) -> (Entity<Select>, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        let options = ["Any", "TV", "Movie", "OVA"]
            .map(SharedString::from)
            .to_vec();
        let (select, cx) = cx
            .add_window_view(|_, cx| Select::new("format", options, Some(1), "Format".into(), cx));
        cx.simulate_resize(size(px(600.0), px(500.0)));
        cx.run_until_parked();
        (select, cx)
    }

    fn picks(
        select: &Entity<Select>,
        cx: &mut VisualTestContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<usize>>> {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(select, move |_, SelectEvent::Picked(ix), _| {
                sink.borrow_mut().push(*ix);
            })
            .detach();
        });
        seen
    }

    #[gpui::test]
    fn the_keyboard_opens_moves_and_picks(cx: &mut TestAppContext) {
        let (select, cx) = open_select(cx);
        let seen = picks(&select, cx);
        cx.update(|window, cx| window.focus(&select.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("down");
        assert!(select.read_with(cx, |s, _| s.is_open()));
        assert!(
            cx.debug_bounds("format-menu").is_some(),
            "the menu is drawn"
        );
        // Opens on the chosen option, moves, and stops at the ends.
        cx.simulate_keystrokes("down down down down");
        cx.simulate_keystrokes("enter");
        assert_eq!(*seen.borrow(), [3]);
        assert_eq!(
            select.read_with(cx, |s, _| (s.selected(), s.is_open())),
            (Some(3), false)
        );
        cx.simulate_keystrokes("space home enter");
        assert_eq!(*seen.borrow(), [3, 0]);
    }

    #[gpui::test]
    fn escape_and_a_click_outside_close_without_a_change(cx: &mut TestAppContext) {
        let (select, cx) = open_select(cx);
        let seen = picks(&select, cx);
        cx.update(|window, cx| window.focus(&select.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("enter down escape");
        assert!(!select.read_with(cx, |s, _| s.is_open()));

        let trigger = cx.debug_bounds("format").expect("the trigger is drawn");
        cx.simulate_click(trigger.center(), Modifiers::none());
        assert!(select.read_with(cx, |s, _| s.is_open()));
        cx.simulate_click(trigger.center(), Modifiers::none());
        assert!(
            !select.read_with(cx, |s, _| s.is_open()),
            "the trigger closes it too"
        );
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.simulate_click(point(px(590.0), px(490.0)), Modifiers::none());
        assert!(!select.read_with(cx, |s, _| s.is_open()));
        assert!(seen.borrow().is_empty());
        assert_eq!(select.read_with(cx, |s, _| s.selected()), Some(1));
    }

    #[gpui::test]
    fn a_click_on_an_option_picks_it(cx: &mut TestAppContext) {
        let (select, cx) = open_select(cx);
        let seen = picks(&select, cx);
        let trigger = cx.debug_bounds("format").expect("the trigger is drawn");
        cx.simulate_click(trigger.center(), Modifiers::none());
        let option = cx
            .debug_bounds("format-option-2")
            .expect("the option is drawn");
        let menu = cx.debug_bounds("format-menu").expect("the menu is drawn");
        assert!(
            menu.top() >= trigger.bottom() && (menu.left() - trigger.left()).abs() <= px(1.0),
            "the menu opens under the trigger: {menu:?} {trigger:?}"
        );
        cx.simulate_click(option.center(), Modifiers::none());
        assert_eq!(*seen.borrow(), [2]);
        assert_eq!(
            select.read_with(cx, |s, _| (s.selected(), s.is_open())),
            (Some(2), false)
        );
    }
}
