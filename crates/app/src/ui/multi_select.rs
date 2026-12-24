// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A select that picks several options, in groups, with a filter: the
//! prototype's "Genres and tags" control, and without the filter its
//! Format and Status checklists. The trigger looks like a
//! [`Select`](super::select::Select)'s and names the choices ("Drama,
//! not Ecchi"). Its menu has a filter field on top, one heading per group
//! and a check row per option, and a Clear row while anything is chosen.
//! The rows are virtualised: a tracker has hundreds of tags.
//!
//! A cycling select ([`MultiSelect::cycling`]) takes each option through
//! three states, one per press: picked in (the accent, a tick), picked
//! out (red, a dash, struck through) and back to none. A legend above
//! the rows names the two colours.
//!
//! The menu stays open while options are toggled. From the keyboard:
//! Enter, Space or Down on the trigger open it with the filter focused;
//! Up and Down move through the options, Enter toggles the highlighted
//! one, and Escape closes the menu, as does a click outside it.
//!
//! It holds no state of its own beyond what it shows: each toggle is
//! reported, and the owner hands the new choice back with
//! [`MultiSelect::set_groups`].

use std::collections::HashSet;

use gpui::{
    Anchor, AppContext as _, Bounds, Context, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Subscription,
    UniformListScrollHandle, Window, anchored, canvas, deferred, div, point,
    prelude::FluentBuilder as _, px, relative, uniform_list,
};

use super::{
    icons::{Icon, icon},
    input::{FieldEvent, TextField},
};
use crate::theme::Theme;

/// One row of the menu.
const ROW: Pixels = px(34.0);

/// The tallest the list of rows gets before it scrolls.
const LIST_MAX: Pixels = px(300.0);

/// The narrowest the menu gets.
const MENU_MIN: Pixels = px(280.0);

/// Longest filter text, in characters.
const FILTER_MAX: usize = 64;

/// A group of options under a heading.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    /// The heading.
    pub title: SharedString,
    /// The options, in the order shown: the names handed back.
    pub options: Vec<SharedString>,
    /// What each option shows, by index, when that differs from its
    /// name; an option past the end shows its name.
    pub labels: Vec<SharedString>,
    /// The options chosen.
    pub chosen: HashSet<SharedString>,
    /// The options picked out, in a cycling select.
    pub excluded: HashSet<SharedString>,
}

impl Group {
    /// What option `ix` shows.
    fn shown(&self, ix: usize) -> SharedString {
        self.labels
            .get(ix)
            .or_else(|| self.options.get(ix))
            .cloned()
            .unwrap_or_default()
    }

    /// What the chosen `name` shows.
    fn shown_name(&self, name: &SharedString) -> SharedString {
        self.options
            .iter()
            .position(|o| o == name)
            .map_or_else(|| name.clone(), |ix| self.shown(ix))
    }
}

/// The words the select shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Labels {
    /// On the trigger, when nothing is chosen.
    pub placeholder: SharedString,
    /// In the empty filter field.
    pub filter: SharedString,
    /// The row that clears every choice.
    pub clear: SharedString,
    /// In place of the rows when the filter matches nothing.
    pub no_match: SharedString,
    /// Before an option picked out, on the trigger: "not".
    pub excluded: SharedString,
    /// The legend of a cycling select: the word for in, then for out.
    pub legend: Option<[SharedString; 2]>,
}

/// What the select reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MultiSelectEvent {
    /// The option `name` of group `group` was picked or unpicked.
    Toggled {
        /// The group's index.
        group: usize,
        /// The option.
        name: SharedString,
    },
    /// Every choice was cleared.
    Cleared,
}

/// A row of the menu as filtered.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Heading(usize),
    Option(usize, usize),
}

/// The select.
#[allow(clippy::struct_excessive_bools)] // Separate switches of the control.
pub struct MultiSelect {
    id: SharedString,
    groups: Vec<Group>,
    labels: Labels,
    open: bool,
    /// Index into [`Self::rows`] of the highlighted option.
    highlighted: Option<usize>,
    rows: Vec<Row>,
    trigger: Bounds<Pixels>,
    /// The open menu follows the trigger instead of closing when it
    /// moves: see [`MultiSelect::follow_moves`].
    follow: bool,
    focus: FocusHandle,
    filter: Entity<TextField>,
    /// Whether the menu has the filter field.
    filterable: bool,
    /// Whether a press cycles in, out and none.
    cycle: bool,
    list: UniformListScrollHandle,
    _filter_events: Subscription,
    /// Closes the menu when focus leaves the trigger and the filter: see
    /// [`super::close_on_focus_out`].
    focus_out: Vec<Subscription>,
}

impl EventEmitter<MultiSelectEvent> for MultiSelect {}

impl Focusable for MultiSelect {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MultiSelect {
    /// A closed select over `groups`, worded with `labels`. `id` names
    /// its elements and test selectors: `{id}`, `{id}-menu`,
    /// `{id}-filter`, `{id}-clear` and `{id}-option-{group}-{index}`.
    pub fn new(
        id: impl Into<SharedString>,
        groups: Vec<Group>,
        labels: Labels,
        cx: &mut Context<Self>,
    ) -> Self {
        let hint = labels.filter.clone();
        let filter = cx.new(|cx| TextField::new(hint, FILTER_MAX, cx).search());
        let filter_events = cx.subscribe(&filter, |this, _, e: &FieldEvent, cx| match e {
            FieldEvent::Changed => {
                this.refilter(cx);
                this.highlighted = this.first_option();
                this.list.scroll_to_item(0, gpui::ScrollStrategy::Top);
                cx.notify();
            }
            FieldEvent::Submit => {
                if let Some(ix) = this.highlighted {
                    this.toggle_row(ix, cx);
                }
            }
            FieldEvent::Cancel => this.close(cx),
        });
        let mut this = Self {
            id: id.into(),
            groups,
            labels,
            open: false,
            highlighted: None,
            rows: Vec::new(),
            trigger: Bounds::default(),
            follow: false,
            focus: cx.focus_handle().tab_stop(true),
            filter,
            filterable: true,
            cycle: false,
            list: UniformListScrollHandle::new(),
            _filter_events: filter_events,
            focus_out: Vec::new(),
        };
        this.refilter(cx);
        this
    }

    /// Each press takes an option in, out, then back to none.
    #[must_use]
    pub fn cycling(mut self) -> Self {
        self.cycle = true;
        self
    }

    /// A short checklist: no filter field, and the keyboard stays on the
    /// trigger.
    #[must_use]
    pub fn without_filter(mut self) -> Self {
        self.filterable = false;
        self
    }

    /// Whether the menu is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The owner is about to move the trigger itself (a choice changed
    /// what the screen shows, and it went back to the top): an open menu
    /// moves with the trigger instead of closing, until a frame finds the
    /// trigger where it was.
    pub fn follow_moves(&mut self) {
        self.follow = self.open;
    }

    /// The groups and their choices.
    #[must_use]
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// Replaces the groups and their choices, keeping the menu as it is.
    pub fn set_groups(&mut self, groups: Vec<Group>, cx: &mut Context<Self>) {
        if self.groups == groups {
            return;
        }
        self.groups = groups;
        self.refilter(cx);
        let rows = self.rows.len();
        self.highlighted = self
            .highlighted
            .filter(|ix| *ix < rows && matches!(self.rows[*ix], Row::Option(..)))
            .or_else(|| self.first_option());
        cx.notify();
    }

    /// What the trigger shows: the choices in, then those out, each by
    /// its label, in the order shown.
    #[must_use]
    pub fn label(&self) -> Option<SharedString> {
        let ordered = |g: &Group, set: &HashSet<SharedString>| -> Vec<SharedString> {
            g.options
                .iter()
                .filter(|o| set.contains(*o))
                .chain(set.iter().filter(|c| !g.options.contains(c)))
                .map(|name| g.shown_name(name))
                .collect()
        };
        let mut parts: Vec<String> = Vec::new();
        for g in &self.groups {
            parts.extend(ordered(g, &g.chosen).iter().map(ToString::to_string));
        }
        for g in &self.groups {
            parts.extend(
                ordered(g, &g.excluded)
                    .iter()
                    .map(|n| format!("{} {n}", self.labels.excluded)),
            );
        }
        (!parts.is_empty()).then(|| parts.join(", ").into())
    }

    /// Opens the menu, with the filter focused.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.groups.iter().all(|g| g.options.is_empty()) {
            return;
        }
        self.open = true;
        self.follow = false;
        self.highlighted = self.first_option();
        self.list.scroll_to_item(0, gpui::ScrollStrategy::Top);
        if self.filterable {
            window.focus(&self.filter.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Closes the menu.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    fn refilter(&mut self, cx: &Context<Self>) {
        let needle = self.filter.read(cx).text().trim().to_lowercase();
        self.rows.clear();
        for (g, group) in self.groups.iter().enumerate() {
            let hits: Vec<usize> = group
                .options
                .iter()
                .enumerate()
                .map(|(ix, _)| ix)
                .filter(|ix| needle.is_empty() || group.shown(*ix).to_lowercase().contains(&needle))
                .collect();
            if hits.is_empty() {
                continue;
            }
            self.rows.push(Row::Heading(g));
            self.rows
                .extend(hits.into_iter().map(|ix| Row::Option(g, ix)));
        }
    }

    fn first_option(&self) -> Option<usize> {
        self.rows.iter().position(|r| matches!(r, Row::Option(..)))
    }

    fn toggle_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(Row::Option(g, o)) = self.rows.get(ix) else {
            return;
        };
        let (g, name) = (*g, self.groups[*g].options[*o].clone());
        self.highlighted = Some(ix);
        // Shown at once; the owner hands the choice back as it keeps it.
        let group = &mut self.groups[g];
        if self.cycle {
            if group.chosen.remove(&name) {
                group.excluded.insert(name.clone());
            } else if !group.excluded.remove(&name) {
                group.chosen.insert(name.clone());
            }
        } else if !group.chosen.remove(&name) {
            group.chosen.insert(name.clone());
        }
        cx.emit(MultiSelectEvent::Toggled { group: g, name });
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        for g in &mut self.groups {
            g.chosen.clear();
            g.excluded.clear();
        }
        cx.emit(MultiSelectEvent::Cleared);
        cx.notify();
    }

    /// Moves the highlight `down` or up to the next option.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let options: Vec<usize> = (0..self.rows.len())
            .filter(|ix| matches!(self.rows[*ix], Row::Option(..)))
            .collect();
        let Some(last) = options.len().checked_sub(1) else {
            return;
        };
        let at = self
            .highlighted
            .and_then(|h| options.iter().position(|ix| *ix == h));
        let to = match (at, down) {
            (None, _) => 0,
            (Some(a), true) => (a + 1).min(last),
            (Some(a), false) => a.saturating_sub(1),
        };
        self.highlighted = Some(options[to]);
        self.list
            .scroll_to_item(options[to], gpui::ScrollStrategy::Nearest);
        cx.notify();
    }

    fn trigger_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.modified() {
            return;
        }
        if self.open {
            // Without a filter field the keys stay here.
            if !self.filterable {
                if matches!(k.key.as_str(), "enter" | "space") {
                    if let Some(ix) = self.highlighted {
                        self.toggle_row(ix, cx);
                    }
                    cx.stop_propagation();
                } else {
                    self.menu_key(e, window, cx);
                }
            }
            return;
        }
        if matches!(k.key.as_str(), "enter" | "space" | "down") {
            self.open(window, cx);
            cx.stop_propagation();
        }
    }

    fn menu_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.modified() {
            return;
        }
        match k.key.as_str() {
            "down" => self.step(true, cx),
            "up" => self.step(false, cx),
            "escape" => {
                self.close(cx);
                window.focus(&self.focus, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Notes where the trigger is drawn; an open menu closes when the
    /// trigger moves, as the screen under it scrolls, unless it follows
    /// a move of the owner's.
    fn place(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.trigger == bounds {
            // Settled: the owner's move is over.
            self.follow = false;
            return;
        }
        let placed = self.trigger != Bounds::default();
        self.trigger = bounds;
        if self.open && placed && !self.follow {
            self.open = false;
        }
        cx.notify();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        match self.rows[ix] {
            Row::Heading(g) => div()
                .h(ROW)
                .px(px(10.0))
                .pt(theme.spacing.sm)
                .flex()
                .items_center()
                .text_size(theme.text.small)
                .font_weight(theme.weights.strong)
                .text_color(c.text_muted)
                .child(self.groups[g].title.clone())
                .into_any_element(),
            Row::Option(g, o) => {
                let name = self.groups[g].options[o].clone();
                let shown = self.groups[g].shown(o);
                let state = if self.groups[g].chosen.contains(&name) {
                    Mark::In
                } else if self.groups[g].excluded.contains(&name) {
                    Mark::Out
                } else {
                    Mark::None
                };
                let lit = self.highlighted == Some(ix);
                let selector = format!("{}-option-{g}-{o}", self.id);
                let (fg, tint) = match state {
                    Mark::In if self.cycle => (c.accent_hover, Some(c.accent)),
                    Mark::In => (c.text, None),
                    Mark::Out => (c.error, Some(c.error)),
                    Mark::None => (c.text_sub, None),
                };
                div()
                    .id(("option", ix))
                    .debug_selector(move || selector.clone())
                    .h(ROW)
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .rounded(px(7.0))
                    .text_size(theme.text.body)
                    .line_height(relative(theme.line.control))
                    .text_color(fg)
                    .when_some(tint, |d, t| d.bg(gpui::Rgba { a: 0.08, ..t }))
                    .when(lit, |d| d.bg(c.border_strong))
                    .hover(move |s| s.bg(c.border_strong))
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.highlighted != Some(ix) {
                            this.highlighted = Some(ix);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(ix, cx)))
                    .child(check_box(state, &theme))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(state == Mark::Out, gpui::Styled::line_through)
                            .child(shown),
                    )
                    .into_any_element()
            }
        }
    }

    fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let any_chosen = self
            .groups
            .iter()
            .any(|g| !g.chosen.is_empty() || !g.excluded.is_empty());
        #[allow(clippy::cast_precision_loss)] // A few thousand rows at most.
        let list_h = (ROW * self.rows.len() as f32).min(LIST_MAX);
        let id = self.id.clone();
        let filter_selector = format!("{id}-filter");
        let clear_selector = format!("{id}-clear");
        let menu_selector = format!("{id}-menu");
        let legend_selector = format!("{id}-legend");
        let rows = uniform_list(
            "multi-select-rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.row(ix, cx)).collect()
            }),
        )
        .track_scroll(&self.list)
        .h(list_h);
        let rows = with_bar(&id, &self.list, rows);
        div()
            .id("menu")
            .debug_selector(move || menu_selector.clone())
            .occlude()
            .w(self.trigger.size.width.max(MENU_MIN))
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(theme.spacing.xs)
            .rounded(theme.radii.card)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface)
            .shadow(theme.shadows.popover.clone())
            .on_key_down(cx.listener(Self::menu_key))
            .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                if !this.trigger.contains(&e.position) {
                    this.close(cx);
                }
            }))
            .when(self.filterable, |d| {
                d.child(
                    div()
                        .debug_selector(move || filter_selector.clone())
                        .child(self.filter.clone()),
                )
            })
            .when_some(self.labels.legend.clone().filter(|_| self.cycle), |d, l| {
                d.child(legend(&l, legend_selector, &theme))
            })
            .child(rows)
            .when(self.rows.is_empty(), |d| {
                d.child(
                    div()
                        .h(ROW)
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .text_size(theme.text.caption)
                        .text_color(c.text_muted)
                        .child(self.labels.no_match.clone()),
                )
            })
            .when(any_chosen, |d| {
                d.child(
                    div()
                        .id("clear")
                        .debug_selector(move || clear_selector.clone())
                        .h(ROW)
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .gap(theme.spacing.sm)
                        .rounded(px(7.0))
                        .border_t_1()
                        .border_color(c.border)
                        .text_size(theme.text.caption)
                        .font_weight(theme.weights.semibold)
                        .text_color(c.text_sub)
                        .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.clear(cx)))
                        .child(icon(Icon::Close, 14.0, c.text_muted))
                        .child(self.labels.clear.clone()),
                )
            })
    }
}

/// How an option row is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    None,
    In,
    Out,
}

/// The check box of an option row: a tick in the accent for an option
/// in, a dash in red for one out.
fn check_box(mark: Mark, theme: &Theme) -> impl IntoElement {
    let c = theme.colors;
    let fill = match mark {
        Mark::In => Some((c.accent, Icon::Check)),
        Mark::Out => Some((c.error, Icon::Minus)),
        Mark::None => None,
    };
    div()
        .size(px(16.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(fill.map_or(c.border_strong, |(f, _)| f))
        .when_some(fill, |d, (f, i)| d.bg(f).child(icon(i, 12.0, c.on_accent)))
}

/// The legend of a cycling select: a swatch for in, one for out.
fn legend(words: &[SharedString; 2], selector: String, theme: &Theme) -> impl IntoElement {
    let c = theme.colors;
    let swatch = |color: gpui::Rgba| div().size(px(12.0)).flex_none().rounded(px(3.0)).bg(color);
    let item = |sw: gpui::Rgba, text: SharedString| {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(swatch(sw))
            .child(text)
    };
    div()
        .debug_selector(move || selector)
        .px(px(10.0))
        .flex()
        .flex_wrap()
        .gap(theme.spacing.md)
        .text_size(theme.text.small)
        .line_height(relative(theme.line.card))
        .text_color(c.text_muted)
        .child(item(c.accent, words[0].clone()))
        .child(item(c.error, words[1].clone()))
}

impl Render for MultiSelect {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_out.is_empty() {
            let handles = [self.focus.clone(), self.filter.focus_handle(cx)];
            self.focus_out = super::close_on_focus_out(&handles, window, cx, Self::close);
        }
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (label, chosen) = match self.label() {
            Some(l) => (l, true),
            None => (self.labels.placeholder.clone(), false),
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
                    .key_context("MultiSelect")
                    .on_key_down(cx.listener(Self::trigger_key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.open {
                                this.close(cx);
                            } else {
                                this.open(window, cx);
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
                    .child(icon(
                        if open {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        16.0,
                        c.text_muted,
                    ))
                    .child(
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
                            .child(self.menu(cx)),
                    )
                    .with_priority(1),
                )
            })
    }
}

/// The rows of the menu `id` scrolled by `list`, with their scrollbar and
/// the lane it keeps clear.
fn with_bar(
    id: &str,
    list: &UniformListScrollHandle,
    rows: gpui::UniformList,
) -> super::scrollbar::Scrollbar {
    let handle = list.0.borrow().base_handle.clone();
    super::scrollbar::scrollbar(
        format!("{id}-rows"),
        &handle,
        rows.pr(super::scrollbar::LANE),
    )
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};

    use super::*;

    fn group(title: &str, options: &[&str], chosen: &[&str]) -> Group {
        Group {
            title: title.to_owned().into(),
            options: options.iter().map(|o| (*o).to_owned().into()).collect(),
            labels: Vec::new(),
            chosen: chosen.iter().map(|o| (*o).to_owned().into()).collect(),
            excluded: HashSet::new(),
        }
    }

    fn picker(
        cx: &mut TestAppContext,
    ) -> (
        Entity<MultiSelect>,
        std::rc::Rc<std::cell::RefCell<Vec<MultiSelectEvent>>>,
        &mut VisualTestContext,
    ) {
        crate::ui::library::tests::init(cx);
        let groups = vec![
            group("Genres", &["Comedy", "Drama", "Mystery"], &[]),
            group("Tags", &["Time Skip", "Found Family"], &[]),
        ];
        let (select, cx) = cx.add_window_view(|_, cx| {
            let labels = Labels {
                placeholder: "Any".into(),
                filter: "Filter".into(),
                clear: "Clear".into(),
                no_match: "No match".into(),
                excluded: "not".into(),
                ..Labels::default()
            };
            MultiSelect::new("genres", groups, labels, cx)
        });
        cx.simulate_resize(size(px(600.0), px(600.0)));
        cx.run_until_parked();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&select, move |_, e: &MultiSelectEvent, _| {
                sink.borrow_mut().push(e.clone());
            })
            .detach();
        });
        (select, seen, cx)
    }

    #[gpui::test]
    fn tab_closes_the_menu_from_the_filter_and_from_the_trigger(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
        for filterable in [true, false] {
            let groups = vec![group("Genres", &["Comedy", "Drama"], &[])];
            let (host, cx) = cx.add_window_view(move |_, cx| crate::ui::testing::Rooted {
                focus: cx.focus_handle(),
                control: cx
                    .new(|cx| {
                        let labels = Labels {
                            placeholder: "Any".into(),
                            ..Labels::default()
                        };
                        let s = MultiSelect::new("genres", groups, labels, cx);
                        if filterable { s } else { s.without_filter() }
                    })
                    .into(),
            });
            cx.simulate_resize(size(px(600.0), px(500.0)));
            // Focus moves are reported only in an active window.
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            let select = host.read_with(cx, |h, _| {
                h.control.clone().downcast::<MultiSelect>().unwrap()
            });
            cx.update(|window, cx| window.focus(&select.read(cx).focus_handle(cx), cx));
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(select.read_with(cx, |s, _| s.is_open()), "{filterable}");
            cx.simulate_keystrokes("tab");
            // Focus moves are reported when the window draws.
            cx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
            cx.run_until_parked();
            assert!(
                !select.read_with(cx, |s, _| s.is_open()),
                "{filterable}: Tab closes it"
            );
        }
    }

    #[gpui::test]
    fn a_cycling_menu_names_its_two_colours_on_one_line(cx: &mut TestAppContext) {
        let (select, _, cx) = picker(cx);
        select.update(cx, |s, cx| {
            s.cycle = true;
            s.labels.legend = Some(["Include".into(), "Exclude".into()]);
            cx.notify();
        });
        let trigger = cx.debug_bounds("genres").expect("the trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        let legend = cx.debug_bounds("genres-legend").expect("the legend");
        let line = cx.update(|_, cx| {
            let t = Theme::get(cx);
            t.text.small * t.line.card
        });
        assert!(
            legend.size.height <= line + px(0.5),
            "{legend:?} over {line:?}"
        );
        let drama = cx.debug_bounds("genres-option-0-1").expect("Drama");
        assert!(legend.bottom() <= drama.top(), "above the rows");
    }

    #[gpui::test]
    fn clicks_toggle_and_the_menu_stays_open(cx: &mut TestAppContext) {
        let (select, seen, cx) = picker(cx);
        let trigger = cx.debug_bounds("genres").expect("the trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        assert!(select.read_with(cx, |s, _| s.is_open()));
        let menu = cx.debug_bounds("genres-menu").expect("the menu");
        assert!(menu.top() >= trigger.bottom(), "{menu:?} {trigger:?}");
        let drama = cx.debug_bounds("genres-option-0-1").expect("Drama");
        cx.simulate_click(drama.center(), Modifiers::none());
        let skip = cx.debug_bounds("genres-option-1-0").expect("Time Skip");
        cx.simulate_click(skip.center(), Modifiers::none());
        assert!(select.read_with(cx, |s, _| s.is_open()), "still open");
        assert_eq!(
            *seen.borrow(),
            [
                MultiSelectEvent::Toggled {
                    group: 0,
                    name: "Drama".into()
                },
                MultiSelectEvent::Toggled {
                    group: 1,
                    name: "Time Skip".into()
                },
            ]
        );
        assert_eq!(
            select.read_with(cx, |s, _| s.label()),
            Some("Drama, Time Skip".into())
        );
        let clear = cx.debug_bounds("genres-clear").expect("the clear row");
        cx.simulate_click(clear.center(), Modifiers::none());
        assert_eq!(seen.borrow().last(), Some(&MultiSelectEvent::Cleared));
        assert_eq!(select.read_with(cx, |s, _| s.label()), None);
        cx.simulate_click(point(px(590.0), px(590.0)), Modifiers::none());
        assert!(!select.read_with(cx, |s, _| s.is_open()));
    }

    #[gpui::test]
    fn the_filter_narrows_and_the_keyboard_toggles(cx: &mut TestAppContext) {
        let (select, seen, cx) = picker(cx);
        cx.update(|window, cx| window.focus(&select.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("enter");
        assert!(select.read_with(cx, |s, _| s.is_open()));
        cx.simulate_input("fa");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("genres-option-0-1").is_none(),
            "Drama is filtered out"
        );
        assert!(
            cx.debug_bounds("genres-option-1-1").is_some(),
            "Found Family stays"
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *seen.borrow(),
            [MultiSelectEvent::Toggled {
                group: 1,
                name: "Found Family".into()
            }]
        );
        cx.simulate_keystrokes("escape");
        assert!(!select.read_with(cx, |s, _| s.is_open()));
    }

    #[gpui::test]
    fn the_owner_hands_the_choice_back(cx: &mut TestAppContext) {
        let (select, _, cx) = picker(cx);
        select.update(cx, |s, cx| {
            s.set_groups(
                vec![
                    group("Genres", &["Comedy", "Drama"], &["Drama", "Comedy"]),
                    group("Tags", &[], &[]),
                ],
                cx,
            );
        });
        assert_eq!(
            select.read_with(cx, |s, _| s.label()),
            Some("Comedy, Drama".into()),
            "in the order shown"
        );
    }

    #[gpui::test]
    fn an_option_shows_its_label_and_hands_back_its_name(cx: &mut TestAppContext) {
        let (select, seen, cx) = picker(cx);
        let mut tags = group("Tags", &["Odd\u{200b}Name"], &[]);
        tags.labels = vec!["OddName".into()];
        select.update(cx, |s, cx| s.set_groups(vec![tags], cx));
        cx.update(|window, cx| window.focus(&select.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("enter");
        cx.simulate_input("oddn");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("genres-option-0-0").is_some(),
            "found by its label"
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *seen.borrow(),
            [MultiSelectEvent::Toggled {
                group: 0,
                name: "Odd\u{200b}Name".into()
            }]
        );
        assert_eq!(
            select.read_with(cx, |s, _| s.label()),
            Some("OddName".into())
        );
    }
}
