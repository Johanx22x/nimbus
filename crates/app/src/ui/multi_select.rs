// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A select that picks several options, in groups, with a filter: the
//! prototype's "Genres and tags" control. The trigger looks like a
//! [`Select`](super::select::Select)'s and names the first choice and how
//! many more ("Drama, +2"). Its menu has a filter field on top, one
//! heading per group and a check row per option, and a Clear row while
//! anything is chosen. The rows are virtualised: a tracker has hundreds of
//! tags.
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
    list: UniformListScrollHandle,
    _filter_events: Subscription,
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
            list: UniformListScrollHandle::new(),
            _filter_events: filter_events,
        };
        this.refilter(cx);
        this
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

    /// What the trigger shows: the first choice and how many more.
    #[must_use]
    pub fn label(&self) -> Option<SharedString> {
        let mut chosen = self.groups.iter().flat_map(|g| {
            g.options
                .iter()
                .filter(|o| g.chosen.contains(*o))
                .chain(g.chosen.iter().filter(|c| !g.options.contains(c)))
                .map(|name| g.shown_name(name))
        });
        let first = chosen.next()?;
        let more = chosen.count();
        Some(if more == 0 {
            first
        } else {
            format!("{first}, +{more}").into()
        })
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
        window.focus(&self.filter.focus_handle(cx), cx);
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
        let chosen = &mut self.groups[g].chosen;
        if !chosen.remove(&name) {
            chosen.insert(name.clone());
        }
        cx.emit(MultiSelectEvent::Toggled { group: g, name });
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        for g in &mut self.groups {
            g.chosen.clear();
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
        if k.modifiers.modified() || self.open {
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
            "tab" => {
                self.close(cx);
                return;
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
                let on = self.groups[g].chosen.contains(&name);
                let lit = self.highlighted == Some(ix);
                let selector = format!("{}-option-{g}-{o}", self.id);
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
                    .text_color(if on { c.text } else { c.text_sub })
                    .when(lit, |d| d.bg(c.surface_raised))
                    .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.highlighted != Some(ix) {
                            this.highlighted = Some(ix);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(ix, cx)))
                    .child(check_box(on, &theme))
                    .child(div().flex_1().min_w_0().truncate().child(shown))
                    .into_any_element()
            }
        }
    }

    fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let any_chosen = self.groups.iter().any(|g| !g.chosen.is_empty());
        #[allow(clippy::cast_precision_loss)] // A few thousand rows at most.
        let list_h = (ROW * self.rows.len() as f32).min(LIST_MAX);
        let id = self.id.clone();
        let filter_selector = format!("{id}-filter");
        let clear_selector = format!("{id}-clear");
        let menu_selector = format!("{id}-menu");
        let rows = uniform_list(
            "multi-select-rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.row(ix, cx)).collect()
            }),
        )
        .track_scroll(&self.list)
        .h(list_h);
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
            .child(
                div()
                    .debug_selector(move || filter_selector.clone())
                    .child(self.filter.clone()),
            )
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

/// The check box of an option row.
fn check_box(on: bool, theme: &Theme) -> impl IntoElement {
    let c = theme.colors;
    div()
        .size(px(16.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(if on { c.accent } else { c.border_strong })
        .when(on, |d| {
            d.bg(c.accent).child(icon(Icon::Check, 12.0, c.on_accent))
        })
}

impl Render for MultiSelect {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            Some("Drama, +1".into())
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
            Some("Comedy, +1".into()),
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
