// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A select: a 44 px trigger that shows the chosen option, and a menu of
//! the options that opens under it, as the prototype's filter selects and
//! `.menu`.
//!
//! The menu floats over the screen, under the trigger or above it when
//! there is no room below, and closes when the trigger moves, as when the
//! screen under it scrolls. It works
//! from the keyboard: Enter, Space or the arrows open it; the arrows,
//! Home and End move through it; Enter or Space picks; Escape closes it
//! without a change, as does a click outside it.

use gpui::{
    Anchor, Bounds, Context, ElementId, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, anchored, canvas,
    deferred, div, point, prelude::FluentBuilder as _, px, relative,
};

use crate::theme::Theme;

/// The tallest the menu gets before it scrolls.
const MENU_MAX: Pixels = px(320.0);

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
    /// The menu's scroll, to keep the highlighted option in view.
    scroll: ScrollHandle,
    /// Drawn inline, as the prototype's Sort control: no box, 13 px.
    compact: bool,
    /// A coloured dot before each option, by index, and before the
    /// chosen one in the trigger: for options told apart by colour too,
    /// as list statuses.
    dots: Vec<gpui::Rgba>,
    /// The trigger's height, when not the control height.
    height: Option<Pixels>,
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
            scroll: ScrollHandle::new(),
            compact: false,
            dots: Vec::new(),
            height: None,
        }
    }

    /// Puts a dot of `dots[i]` before option `i`, in the menu and in the
    /// trigger when it is chosen. The label stays: colour is never alone.
    #[must_use]
    pub fn with_dots(mut self, dots: Vec<gpui::Rgba>) -> Self {
        self.dots = dots;
        self
    }

    /// Draws the trigger `height` tall instead of the control height.
    #[must_use]
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = Some(height);
        self
    }

    /// Replaces the dots, as [`Select::with_dots`].
    pub fn set_dots(&mut self, dots: Vec<gpui::Rgba>, cx: &mut Context<Self>) {
        self.dots = dots;
        cx.notify();
    }

    /// Draws the trigger inline: the value and its chevron in 13 px
    /// semibold, with no box, for a control inside a line of text.
    #[must_use]
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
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

    /// The options, for tests.
    #[cfg(test)]
    pub(crate) fn options(&self) -> &[SharedString] {
        &self.options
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
        self.scroll.scroll_to_item(self.highlighted);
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
            (true, "down") => self.step_to(self.highlighted.saturating_add(1).min(last), cx),
            (true, "up") => self.step_to(self.highlighted.saturating_sub(1), cx),
            (true, "home") => self.step_to(0, cx),
            (true, "end") => self.step_to(last, cx),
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

    /// Highlights `ix` from the keyboard, scrolling it into view.
    fn step_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.scroll.scroll_to_item(ix);
        self.highlight(ix, cx);
    }

    /// Notes the trigger drawn at `bounds`. An open menu closes when the
    /// trigger moves, as the screen under it scrolls: left in place it
    /// would float over whatever came there instead.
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
                .when_some(self.dots.get(ix).copied(), |d, dot| d.child(dot_of(dot)))
                .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                .when(on, |d| {
                    d.child(div().flex_none().text_color(c.accent).child("✓"))
                })
        });
        let selector = format!("{}-menu", self.id);
        let menu = div()
            .id("menu")
            .debug_selector(move || selector.clone())
            .occlude()
            .min_w(self.trigger.size.width.max(px(160.0)))
            .max_h(MENU_MAX)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(6.0))
            .pr(super::scrollbar::LANE)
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
            .children(rows);
        super::scrollbar::scrollbar(format!("{}-menu", self.id), &self.scroll, menu)
    }
}

/// The 9 px dot of an option.
fn dot_of(color: gpui::Rgba) -> gpui::Div {
    div().flex_none().size(px(9.0)).rounded_full().bg(color)
}

impl Render for Select {
    #[allow(clippy::too_many_lines)] // The trigger in two looks, and its menu.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let dot = self.selected.and_then(|ix| self.dots.get(ix).copied());
        let height = self.height.unwrap_or(theme.layout.control);
        let (label, chosen) = match self.selected.and_then(|ix| self.options.get(ix)) {
            Some(label) => (label.clone(), true),
            None => (self.placeholder.clone(), false),
        };
        let ring = super::focus_ring(&theme);
        let view = cx.entity();
        let selector = self.id.to_string();
        let open = self.open;
        let compact = self.compact;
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
                    .flex()
                    .items_center()
                    .line_height(relative(theme.line.control))
                    .text_color(if chosen { c.text } else { c.text_muted })
                    .when(!compact, |d| {
                        d.h(height)
                            .px(theme.spacing.md)
                            .gap(theme.spacing.sm)
                            .rounded(theme.radii.lg)
                            .border_1()
                            .border_color(if open { c.border_strong } else { c.border })
                            .bg(c.surface)
                            .text_size(theme.text.body)
                            .hover(move |s| s.border_color(c.border_strong))
                    })
                    .when(compact, |d| {
                        d.h(theme.layout.chip)
                            .px(theme.spacing.sm)
                            .gap(theme.spacing.xs)
                            .rounded(theme.radii.chip)
                            .text_size(theme.text.caption)
                            .font_weight(theme.weights.semibold)
                            .text_color(c.text)
                            .hover(move |s| s.bg(c.surface_raised))
                    })
                    .focus_visible(move |s| s.shadow(ring))
                    .cursor_pointer()
                    .when_some(dot, |d, dot| d.child(dot_of(dot)))
                    .child(
                        div()
                            .when(!compact, Styled::flex_1)
                            .min_w_0()
                            .truncate()
                            .child(label),
                    )
                    .child(super::icons::icon(
                        if open {
                            super::icons::Icon::ChevronUp
                        } else {
                            super::icons::Icon::ChevronDown
                        },
                        if compact { 14.0 } else { 16.0 },
                        c.text_muted,
                    ))
                    .child(
                        // Records where the trigger is: the menu is at least
                        // as wide, and a press on it is not a press outside.
                        canvas(
                            move |bounds, _, cx| {
                                cx.defer(move |cx| {
                                    view.update(cx, |this, cx| this.place(bounds, cx));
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
                        // Under the trigger, where it was last drawn, or
                        // above it when the window has no room below.
                        anchored()
                            .attach(self.trigger, Anchor::BottomLeft)
                            .offset(point(px(0.0), theme.spacing.xs))
                            .child(self.menu(cx)),
                    )
                    .with_priority(1),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, point, size,
    };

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

    /// A select `top` down a window.
    struct Host {
        select: Entity<Select>,
        top: Pixels,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .pt(self.top)
                .child(div().w(px(240.0)).child(self.select.clone()))
        }
    }

    fn hosted(
        options: usize,
        top: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<Host>, Entity<Select>, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        let options = (0..options)
            .map(|n| SharedString::from(format!("Option {n}")))
            .collect();
        let (host, cx) = cx.add_window_view(move |_, cx| Host {
            select: cx.new(|cx| Select::new("many", options, Some(0), "Pick".into(), cx)),
            top: px(top),
        });
        cx.simulate_resize(size(px(600.0), px(500.0)));
        cx.run_until_parked();
        let select = host.read_with(cx, |h, _| h.select.clone());
        cx.update(|window, cx| window.focus(&select.read(cx).focus_handle(cx), cx));
        (host, select, cx)
    }

    #[gpui::test]
    fn the_highlighted_option_stays_in_view(cx: &mut TestAppContext) {
        let (_, _, cx) = hosted(30, 20.0, cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let menu = cx.debug_bounds("many-menu").expect("the menu is drawn");
        let shown = |cx: &mut VisualTestContext, s: &'static str| {
            cx.debug_bounds(s)
                .is_some_and(|b| b.top() >= menu.top() && b.bottom() <= menu.bottom() + px(0.5))
        };
        assert!(
            !shown(cx, "many-option-29"),
            "the last option starts below the fold"
        );
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        assert!(shown(cx, "many-option-29"), "end scrolls to it");
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert!(shown(cx, "many-option-0"));
    }

    #[gpui::test]
    fn the_menu_opens_upward_with_no_room_below(cx: &mut TestAppContext) {
        let (_, _, cx) = hosted(6, 420.0, cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let trigger = cx.debug_bounds("many").expect("the trigger is drawn");
        let menu = cx.debug_bounds("many-menu").expect("the menu is drawn");
        assert!(menu.bottom() <= trigger.top(), "{menu:?} above {trigger:?}");
    }

    #[gpui::test]
    fn the_menu_closes_when_its_trigger_moves(cx: &mut TestAppContext) {
        let (host, select, cx) = hosted(6, 20.0, cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(select.read_with(cx, |s, _| s.is_open()));
        // A redraw in place keeps it open.
        host.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(select.read_with(cx, |s, _| s.is_open()));
        host.update(cx, |h, cx| {
            h.top = px(120.0);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!select.read_with(cx, |s, _| s.is_open()));
    }
}
