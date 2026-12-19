// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Discover's Year control: a 44 px trigger like a select's, and a menu
//! with a row of three quick picks on top (Any, This year, Upcoming) and
//! the years under it, newest first, in a list that scrolls.
//!
//! The list marks the year chosen with the accent and a tick, and this
//! year with a quiet note; a light label opens each decade, so a long
//! list reads at a glance. The menu opens with the year chosen in view,
//! as tall as the window lets it, under the trigger or above it, and as
//! wide as its labels. It closes when the trigger moves, as a select's.
//!
//! From the keyboard: Enter, Space or the arrows open it; Up and Down
//! move through the years and, past the newest, up to the quick picks,
//! where Left and Right move; Home and End go to the newest and the
//! oldest year; typing digits goes to the newest year they begin
//! ("19" is 1999, "198" 1989), until a pause starts over; Enter or Space
//! picks; Escape closes without a change, as does a click outside.

use std::time::Duration;

use gpui::{
    Anchor, App, Bounds, Context, ElementId, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Task, Window,
    anchored, canvas, deferred, div, point, prelude::FluentBuilder as _, px, relative,
};

use crate::{
    services::discover::YearPick,
    theme::{Theme, with_alpha},
};

/// The tallest the menu gets, quick picks included.
const MENU_MAX: Pixels = px(440.0);

/// The shortest the list of years gets, however little room there is.
const LIST_MIN: Pixels = px(96.0);

/// What the menu takes above the list: its padding and the quick picks
/// with their rule, and the note under them when it shows.
const HEAD_H: Pixels = px(58.0);
const NOTE_H: Pixels = px(24.0);

/// Space kept between the menu and the window's edge.
const EDGE: Pixels = px(12.0);

/// A year's row and a decade's label.
const ROW_H: Pixels = px(34.0);
const DECADE_H: Pixels = px(26.0);

/// The narrowest the menu gets.
const MENU_MIN_W: Pixels = px(220.0);

/// How long a pause in typing digits starts the year over.
pub const TYPE_RESET: Duration = Duration::from_millis(1000);

/// Rows of the chosen year's above it when the menu opens, so it is not
/// pressed against the top.
const OPEN_CONTEXT: usize = 3;

/// The quick picks, in their order.
const QUICK: usize = 3;

/// What the control reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YearEvent {
    /// This was picked; it may be the one already chosen.
    Picked(YearPick),
}

/// The words of the control.
#[derive(Clone)]
pub struct YearLabels {
    /// The first quick pick, and the trigger with no year.
    pub any: SharedString,
    /// The second quick pick.
    pub this_year: SharedString,
    /// The third quick pick, and the trigger when it is chosen.
    pub upcoming: SharedString,
    /// What Upcoming means, under the quick picks while it is chosen.
    pub upcoming_note: SharedString,
    /// The quiet note on this year's row.
    pub now: SharedString,
}

/// Names a decade by its first year.
type DecadeLabel = Box<dyn Fn(u16, &App) -> SharedString>;

/// Where the keyboard is in the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cursor {
    /// A quick pick, 0 to 2.
    Quick(usize),
    /// A year, by its place in the list.
    Year(usize),
}

/// A row of the list: a decade's label, or a year by its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Decade(u16),
    Year(usize),
}

/// The Year control.
pub struct YearPicker {
    id: SharedString,
    labels: YearLabels,
    decade: DecadeLabel,
    /// The years offered, newest first.
    years: Vec<u16>,
    /// This year.
    current: u16,
    /// The list's rows, decade labels among the years.
    rows: Vec<Row>,
    chosen: YearPick,
    open: bool,
    cursor: Cursor,
    trigger: Bounds<Pixels>,
    focus: FocusHandle,
    /// The list's scroll, to keep the cursor in view.
    scroll: ScrollHandle,
    /// The digits typed so far, and the pause that clears them.
    typed: String,
    typing: Option<Task<()>>,
}

impl EventEmitter<YearEvent> for YearPicker {}

impl Focusable for YearPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl YearPicker {
    /// A closed control with nothing chosen and no years yet. `id` names
    /// its elements and its test selectors: `{id}`, `{id}-menu`,
    /// `{id}-list`, `{id}-any`, `{id}-this-year`, `{id}-upcoming`,
    /// `{id}-year-{year}` and `{id}-decade-{decade}`. `decade` names a
    /// decade by its first year: "2020s".
    pub fn new(
        id: impl Into<SharedString>,
        labels: YearLabels,
        decade: impl Fn(u16, &App) -> SharedString + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id: id.into(),
            labels,
            decade: Box::new(decade),
            years: Vec::new(),
            current: 0,
            rows: Vec::new(),
            chosen: YearPick::Any,
            open: false,
            cursor: Cursor::Quick(0),
            trigger: Bounds::default(),
            focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
            typed: String::new(),
            typing: None,
        }
    }

    /// Offers `years`, newest first, with `current` as this year.
    pub fn set_years(&mut self, years: Vec<u16>, current: u16, cx: &mut Context<Self>) {
        if self.years == years && self.current == current {
            return;
        }
        self.rows = rows_of(&years);
        self.years = years;
        self.current = current;
        if let Cursor::Year(ix) = self.cursor {
            self.cursor = Cursor::Year(ix.min(self.years.len().saturating_sub(1)));
        }
        cx.notify();
    }

    /// Chooses `pick` without reporting it.
    pub fn set_chosen(&mut self, pick: YearPick, cx: &mut Context<Self>) {
        if self.chosen != pick {
            self.chosen = pick;
            cx.notify();
        }
    }

    /// The choice shown.
    #[must_use]
    pub fn chosen(&self) -> YearPick {
        self.chosen
    }

    /// What the trigger shows: the year, Any or Upcoming.
    #[must_use]
    pub fn label(&self) -> SharedString {
        match self.chosen {
            YearPick::Any => self.labels.any.clone(),
            YearPick::Upcoming => self.labels.upcoming.clone(),
            YearPick::Year(y) => y.to_string().into(),
        }
    }

    /// Whether the menu is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The quick pick at `ix`.
    fn quick(&self, ix: usize) -> YearPick {
        match ix {
            0 => YearPick::Any,
            1 => YearPick::Year(self.current),
            _ => YearPick::Upcoming,
        }
    }

    /// The quick pick the choice is, if it is one.
    fn quick_of(&self, pick: YearPick) -> Option<usize> {
        (0..QUICK).find(|ix| self.quick(*ix) == pick)
    }

    /// Where the year at `ix` of the list is among the list's rows.
    fn row_of(&self, ix: usize) -> usize {
        self.rows
            .iter()
            .position(|r| *r == Row::Year(ix))
            .unwrap_or(0)
    }

    /// Opens the menu on the choice, with the year chosen in view.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        self.open = true;
        self.typed.clear();
        let year = match self.chosen {
            YearPick::Year(y) => self.years.iter().position(|o| *o == y),
            _ => None,
        };
        if let Some(ix) = year {
            self.cursor = Cursor::Year(ix);
            let row = self.row_of(ix).saturating_sub(OPEN_CONTEXT);
            self.scroll.scroll_to_top_of_item(row);
        } else {
            self.cursor = Cursor::Quick(self.quick_of(self.chosen).unwrap_or(0));
            self.scroll.scroll_to_top_of_item(0);
        }
        cx.notify();
    }

    /// Closes the menu without a change.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            self.typed.clear();
            self.typing = None;
            cx.notify();
        }
    }

    /// Picks `pick` and closes the menu.
    pub fn pick(&mut self, pick: YearPick, cx: &mut Context<Self>) {
        self.chosen = pick;
        self.close(cx);
        cx.emit(YearEvent::Picked(pick));
        cx.notify();
    }

    fn pick_cursor(&mut self, cx: &mut Context<Self>) {
        let pick = match self.cursor {
            Cursor::Quick(ix) => Some(self.quick(ix)),
            Cursor::Year(ix) => self.years.get(ix).copied().map(YearPick::Year),
        };
        if let Some(pick) = pick {
            self.pick(pick, cx);
        }
    }

    /// Moves the cursor from the keyboard, keeping it in view.
    fn move_to(&mut self, cursor: Cursor, cx: &mut Context<Self>) {
        if let Cursor::Year(ix) = cursor {
            // The newest year shows its decade's label with it.
            let row = if ix == 0 { 0 } else { self.row_of(ix) };
            self.scroll.scroll_to_item(row);
        }
        self.cursor = cursor;
        cx.notify();
    }

    /// Goes to the newest year that begins with the digits typed so far
    /// and `digit`, or that begins with `digit` alone when none does.
    fn type_digit(&mut self, digit: char, cx: &mut Context<Self>) {
        self.typed.push(digit);
        let find = |typed: &str| {
            self.years
                .iter()
                .position(|y| y.to_string().starts_with(typed))
        };
        let found = find(&self.typed).or_else(|| {
            self.typed = digit.to_string();
            find(&self.typed)
        });
        if let Some(ix) = found {
            self.move_to(Cursor::Year(ix), cx);
        }
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPE_RESET).await;
            let _ = this.update(cx, |this, _| this.typed.clear());
        }));
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.modified() {
            return;
        }
        let last = self.years.len().saturating_sub(1);
        let key = k.key.as_str();
        match (self.open, self.cursor, key) {
            (false, _, "enter" | "space" | "down" | "up") => self.open(cx),
            (true, _, "escape") => self.close(cx),
            (true, _, "enter" | "space") => self.pick_cursor(cx),
            (true, Cursor::Year(ix), "down") => self.move_to(Cursor::Year((ix + 1).min(last)), cx),
            (true, Cursor::Year(0), "up") => {
                let quick = self.quick_of(self.chosen).unwrap_or(0);
                self.move_to(Cursor::Quick(quick), cx);
            }
            (true, Cursor::Year(ix), "up") => self.move_to(Cursor::Year(ix - 1), cx),
            (true, Cursor::Quick(_), "down") if !self.years.is_empty() => {
                self.move_to(Cursor::Year(0), cx);
            }
            (true, Cursor::Quick(ix), "left") => {
                self.move_to(Cursor::Quick(ix.saturating_sub(1)), cx);
            }
            (true, Cursor::Quick(ix), "right") => {
                self.move_to(Cursor::Quick((ix + 1).min(QUICK - 1)), cx);
            }
            (true, _, "home") if !self.years.is_empty() => self.move_to(Cursor::Year(0), cx),
            (true, _, "end") if !self.years.is_empty() => self.move_to(Cursor::Year(last), cx),
            // Tab leaves the control; the menu goes with it.
            (true, _, "tab") => {
                self.close(cx);
                return;
            }
            (true, _, digit) if digit.len() == 1 && digit.chars().all(|c| c.is_ascii_digit()) => {
                if let Some(d) = digit.chars().next() {
                    self.type_digit(d, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Notes the trigger drawn at `bounds`. An open menu closes when the
    /// trigger moves, as the screen under it scrolls.
    fn place(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.trigger == bounds {
            return;
        }
        let placed = self.trigger != Bounds::default();
        self.trigger = bounds;
        if self.open && placed {
            self.close(cx);
        }
        cx.notify();
    }

    /// The tallest the list can be: the room on the roomier side of the
    /// trigger, less what is above the list.
    fn list_max(&self, window: &Window) -> Pixels {
        let viewport = window.viewport_size().height;
        let below = viewport - self.trigger.bottom();
        let above = self.trigger.top();
        let room = (below.max(above) - EDGE - px(6.0)).min(MENU_MAX);
        let head = HEAD_H
            + if self.chosen == YearPick::Upcoming {
                NOTE_H
            } else {
                px(0.0)
            };
        (room - head).max(LIST_MIN)
    }

    fn quick_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let id = self.id.clone();
        let names = [
            ("any", self.labels.any.clone()),
            ("this-year", self.labels.this_year.clone()),
            ("upcoming", self.labels.upcoming.clone()),
        ];
        let pills = names.into_iter().enumerate().map(|(ix, (name, label))| {
            let on = self.chosen == self.quick(ix);
            let lit = self.cursor == Cursor::Quick(ix);
            let selector = format!("{id}-{name}");
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .flex_1()
                .h(px(32.0))
                .px(px(11.0))
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .rounded(px(8.0))
                .border_1()
                .text_size(theme.text.caption)
                .line_height(relative(theme.line.control))
                .when(on, |d| {
                    d.border_color(c.accent)
                        .bg(with_alpha(c.accent, if lit { 0.2 } else { 0.14 }))
                        .text_color(c.accent_hover)
                        .font_weight(theme.weights.semibold)
                })
                .when(!on, |d| {
                    d.border_color(c.border_strong)
                        .text_color(if lit { c.text } else { c.text_sub })
                        .font_weight(theme.weights.medium)
                        .when(lit, |d| d.bg(c.surface_raised))
                        .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
                })
                .cursor_pointer()
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.cursor != Cursor::Quick(ix) {
                        this.cursor = Cursor::Quick(ix);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick(this.quick(ix), cx);
                    window.focus(&this.focus, cx);
                }))
                .child(label)
        });
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(4.0))
            .pt(px(2.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(c.border)
            .child(div().flex().gap(px(6.0)).children(pills))
            .when(self.chosen == YearPick::Upcoming, |d| {
                d.child(
                    div()
                        .px(px(2.0))
                        .text_size(theme.text.small)
                        .line_height(relative(1.3))
                        .text_color(c.text_muted)
                        .child(self.labels.upcoming_note.clone()),
                )
            })
    }

    fn list(&self, max_h: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let id = self.id.clone();
        let rows: Vec<_> = self
            .rows
            .iter()
            .map(|row| match *row {
                Row::Decade(d) => {
                    let selector = format!("{id}-decade-{d}");
                    div()
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .flex_none()
                        .h(DECADE_H)
                        .px(px(10.0))
                        .pt(px(6.0))
                        .flex()
                        .items_center()
                        .text_size(theme.text.small)
                        .font_weight(theme.weights.bold)
                        .text_color(c.text_muted)
                        .child((self.decade)(d, cx))
                        .into_any_element()
                }
                Row::Year(ix) => self.year_row(ix, &theme, cx).into_any_element(),
            })
            .collect();
        let selector = format!("{id}-list");
        div()
            .id("years")
            .debug_selector(move || selector.clone())
            .flex()
            .flex_col()
            .gap(px(2.0))
            .pt(px(2.0))
            .max_h(max_h)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
    }

    fn year_row(&self, ix: usize, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme.colors;
        let year = self.years[ix];
        let on = self.chosen == YearPick::Year(year);
        let lit = self.cursor == Cursor::Year(ix);
        let now = year == self.current;
        let ahead = year > self.current;
        let selector = format!("{}-year-{year}", self.id);
        div()
            .id(("year", ix))
            .debug_selector(move || selector.clone())
            .flex_none()
            .h(ROW_H)
            .px(px(10.0))
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .rounded(px(8.0))
            .text_size(theme.text.body)
            .line_height(relative(theme.line.control))
            .when(on, |d| {
                d.bg(with_alpha(c.accent, if lit { 0.16 } else { 0.1 }))
                    .text_color(c.accent_hover)
                    .font_weight(theme.weights.semibold)
            })
            .when(!on, |d| {
                d.text_color(if ahead { c.text_muted } else { c.text })
                    .when(lit, |d| d.bg(c.surface_raised))
                    .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
            })
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.cursor != Cursor::Year(ix) {
                    this.cursor = Cursor::Year(ix);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pick(YearPick::Year(year), cx);
                window.focus(&this.focus, cx);
            }))
            .child(div().flex_1().min_w_0().child(year.to_string()))
            .when(now, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(theme.text.micro)
                        .font_weight(theme.weights.medium)
                        .text_color(c.text_muted)
                        .child(self.labels.now.clone()),
                )
            })
            .child(
                // Kept when off, so the years line up.
                div().flex_none().w(px(14.0)).when(on, |d| {
                    d.child(super::icons::icon(
                        super::icons::Icon::Check,
                        14.0,
                        c.accent,
                    ))
                }),
            )
    }

    fn menu(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let selector = format!("{}-menu", self.id);
        let list_max = self.list_max(window);
        div()
            .id("menu")
            .debug_selector(move || selector.clone())
            .occlude()
            .min_w(self.trigger.size.width.max(MENU_MIN_W))
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .rounded(px(14.0))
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
            .child(self.quick_row(cx))
            .child(self.list(list_max, cx))
    }
}

/// The rows of `years`, newest first: each decade opens with its label.
fn rows_of(years: &[u16]) -> Vec<Row> {
    let mut rows = Vec::with_capacity(years.len() + years.len() / 10 + 1);
    let mut decade = None;
    for (ix, y) in years.iter().enumerate() {
        let d = y - y % 10;
        if decade != Some(d) {
            decade = Some(d);
            rows.push(Row::Decade(d));
        }
        rows.push(Row::Year(ix));
    }
    rows
}

impl Render for YearPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let chosen = self.chosen != YearPick::Any;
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
                    .key_context("YearPicker")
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
                    .child(div().flex_1().min_w_0().truncate().child(self.label()))
                    .child(super::icons::icon(
                        if open {
                            super::icons::Icon::ChevronUp
                        } else {
                            super::icons::Icon::ChevronDown
                        },
                        16.0,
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
                        anchored()
                            .attach(self.trigger, Anchor::BottomLeft)
                            .offset(point(px(0.0), theme.spacing.xs))
                            .child(self.menu(window, cx)),
                    )
                    .with_priority(1),
                )
            })
    }
}

#[cfg(test)]
#[path = "year_picker_tests.rs"]
mod tests;
