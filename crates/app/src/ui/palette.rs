// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command palette, opened with Ctrl+K from any screen or with the
//! sidebar's search button: a text field over grouped results. "Your
//! library" ranks local works and tracker entries as you type; "From the
//! tracker" asks the [`SearchSource`](crate::services::search::SearchSource)
//! once the typing pauses for [`DEBOUNCE`]; "Go to" lists the screens.
//!
//! ↑ and ↓ move, Enter opens, Esc or a click outside closes. Focus stays
//! inside while it is open, and the root view puts it back where it was
//! when it closes.

use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window, actions, div,
    prelude::FluentBuilder as _, px,
};

use super::{input::FieldEvent, input::TextField, kind_badge, library::progress_line};
use crate::{
    i18n::Translate,
    nav::{MediaKind, Route, WorkKey},
    services::{
        Services, convert,
        library::{self, Item},
        search::{self, RemoteHit},
        upstream::Upstream,
    },
    theme::Theme,
};

actions!(
    palette,
    [
        /// Open the command palette, or close it if it is open.
        TogglePalette,
    ]
);

/// How long the typing must pause before the tracker is asked.
pub const DEBOUNCE: Duration = Duration::from_millis(250);

/// Most results per group.
const PER_GROUP: usize = 6;

/// Longest query, in characters.
const MAX_QUERY: usize = 120;

/// What the palette asks its host for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteEvent {
    /// Close and show this screen.
    Open(Route),
    /// Close without going anywhere.
    Dismiss,
}

/// One result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// A work in the library or the user's lists.
    Library(Box<Item>),
    /// A work the tracker found that is not in the library.
    Tracker(RemoteHit),
    /// A screen.
    Go(Route, &'static str),
}

impl Row {
    fn route(&self) -> Route {
        match self {
            Self::Library(item) => Route::Work(item.key),
            Self::Tracker(hit) => Route::Work(WorkKey::Remote(hit.key)),
            Self::Go(route, _) => *route,
        }
    }
}

/// The screens "Go to" lists, with their labels.
const COMMANDS: [(Route, &str); 5] = [
    (Route::Home, "nav-home"),
    (Route::Library, "nav-library"),
    (Route::Schedule, "nav-schedule"),
    (Route::Settings, "nav-settings"),
    (Route::Login, "nav-account"),
];

/// The palette.
pub struct Palette {
    services: Entity<Services>,
    field: Entity<TextField>,
    focus: FocusHandle,
    library: Vec<Item>,
    tracker: Vec<RemoteHit>,
    commands: Vec<Row>,
    selected: usize,
    searching: bool,
    search: Option<Task<()>>,
    closed: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Focusable for Palette {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Palette {
    /// A palette over `services`, with the field focused.
    pub fn new(services: Entity<Services>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| TextField::new(cx.t("palette-placeholder"), MAX_QUERY, cx));
        let focus = Focusable::focus_handle(field.read(cx), cx);
        window.focus(&focus, cx);
        let changes = cx.subscribe(&field, |this, _, event, cx| match event {
            FieldEvent::Changed => this.query_changed(cx),
            FieldEvent::Submit => this.open_selected(cx),
            FieldEvent::Cancel => cx.emit(PaletteEvent::Dismiss),
        });
        // The focus trap: whatever takes focus while the palette is open,
        // it comes back to the field.
        let trap = cx.on_focus_out(&focus, window, |this, _, window, cx| {
            if !this.closed {
                window.focus(&this.focus, cx);
            }
        });
        let mut this = Self {
            services,
            field,
            focus,
            library: Vec::new(),
            tracker: Vec::new(),
            commands: Vec::new(),
            selected: 0,
            searching: false,
            search: None,
            closed: false,
            _subscriptions: vec![changes, trap],
        };
        this.refresh_local(cx);
        this
    }

    /// Lets focus go, for the host that is closing the palette.
    pub fn release(&mut self) {
        self.closed = true;
        self.search = None;
    }

    /// What was typed.
    #[must_use]
    pub fn query(&self, cx: &gpui::App) -> String {
        self.field.read(cx).text().to_owned()
    }

    /// Every result, in display order.
    #[must_use]
    pub fn rows(&self) -> Vec<Row> {
        self.library
            .iter()
            .cloned()
            .map(|i| Row::Library(Box::new(i)))
            .chain(self.tracker.iter().cloned().map(Row::Tracker))
            .chain(self.commands.iter().cloned())
            .collect()
    }

    /// The highlighted result.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Whether a tracker search is pending.
    #[must_use]
    pub fn searching(&self) -> bool {
        self.searching
    }

    fn all_items(&self, cx: &gpui::App) -> Vec<Item> {
        let s = self.services.read(cx);
        MediaKind::ALL
            .into_iter()
            .flat_map(|tab| library::items(s.local(), s.remote(), tab))
            .collect()
    }

    /// Ranks the library and the commands for the current query: at once,
    /// with no I/O.
    fn refresh_local(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let items = self.all_items(cx);
        self.library = if query.trim().is_empty() {
            // Nothing typed: the most recent works.
            let mut recent: Vec<&Item> = items.iter().filter(|i| i.activity.is_some()).collect();
            recent.sort_by_key(|i| std::cmp::Reverse(i.activity));
            recent.into_iter().take(PER_GROUP).cloned().collect()
        } else {
            search::rank(&items, &query)
                .into_iter()
                .take(PER_GROUP)
                .cloned()
                .collect()
        };
        self.tracker
            .retain(|hit| !items.iter().any(|i| i.remote == Some(hit.key)));
        self.commands = COMMANDS
            .iter()
            .filter(|(_, label)| query.trim().is_empty() || search::matches(&query, &cx.t(label)))
            .map(|(route, label)| Row::Go(*route, label))
            .collect();
        let n = self.rows().len();
        self.selected = self.selected.min(n.saturating_sub(1));
        cx.notify();
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        self.selected = 0;
        self.tracker.clear();
        self.refresh_local(cx);
        let query = self.query(cx);
        if query.trim().is_empty() {
            self.search = None;
            self.searching = false;
            return;
        }
        self.searching = true;
        let source = Upstream::get(cx).search;
        // Replacing the task drops the previous one: only the last
        // keystroke's search runs.
        self.search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let asked = query.clone();
            let hits = cx
                .background_spawn(async move { source.search(&asked) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.query(cx) == query {
                    this.tracker = hits.into_iter().take(PER_GROUP).collect();
                    this.searching = false;
                    this.refresh_local(cx);
                }
            });
        }));
    }

    /// Moves the highlight by `by` rows, stopping at the ends.
    pub fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.rows().len();
        if n == 0 {
            return;
        }
        self.selected = self.selected.saturating_add_signed(by).min(n - 1);
        cx.notify();
    }

    fn open(&self, ix: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows().get(ix) {
            cx.emit(PaletteEvent::Open(row.route()));
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        self.open(self.selected, cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" => self.move_selection(-1, cx),
            "down" => self.move_selection(1, cx),
            // Tab has nowhere to go but the field.
            "tab" => window.focus(&self.focus, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn heading(text: SharedString, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .px(theme.spacing.md)
            .pt(theme.spacing.md)
            .pb(theme.spacing.xs)
            .text_size(theme.text.small)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.colors.text_muted)
            .child(text)
    }

    fn row(&self, ix: usize, row: &Row, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let on = ix == self.selected;
        let (title, detail, tab): (SharedString, SharedString, Option<MediaKind>) = match row {
            Row::Library(item) => (
                item.title.clone().into(),
                progress_line(item, cx),
                Some(item.tab),
            ),
            Row::Tracker(hit) => (
                hit.title.clone().into(),
                hit.year.map_or_default(|y| y.to_string()).into(),
                Some(convert::remote_tab(hit.key.kind)),
            ),
            Row::Go(_, label) => (cx.t(label), SharedString::default(), None),
        };
        div()
            .id(("palette-row", ix))
            .debug_selector(move || format!("palette-row-{ix}"))
            .min_h(px(40.0))
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .rounded(theme.radii.md)
            .when(on, |d| d.bg(c.surface_raised))
            .hover(move |s| s.bg(c.surface_raised))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open(ix, cx)))
            .when_some(tab, |d, tab| d.child(kind_badge(tab, cx)))
            .when(tab.is_none(), |d| {
                d.child(div().text_color(c.accent).child("→"))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if on { c.text } else { c.text_sub })
                    .when(on, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(title),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(detail),
            )
            .into_any_element()
    }
}

impl Render for Palette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let rows = self.rows();
        let groups = [
            ("palette-library", 0, self.library.len()),
            ("palette-tracker", self.library.len(), self.tracker.len()),
            (
                "palette-goto",
                self.library.len() + self.tracker.len(),
                self.commands.len(),
            ),
        ];
        let mut list: Vec<gpui::AnyElement> = Vec::new();
        for (heading, start, len) in groups {
            if len == 0 {
                continue;
            }
            list.push(Self::heading(cx.t(heading), cx).into_any_element());
            for (ix, row) in rows.iter().enumerate().skip(start).take(len) {
                list.push(self.row(ix, row, cx));
            }
        }
        if self.searching && self.tracker.is_empty() {
            list.push(
                div()
                    .px(theme.spacing.md)
                    .py(theme.spacing.sm)
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(cx.t("palette-searching"))
                    .into_any_element(),
            );
        }
        if rows.is_empty() && !self.searching {
            list.push(
                div()
                    .p(theme.spacing.md)
                    .text_color(c.text_muted)
                    .child(cx.t("palette-nothing"))
                    .into_any_element(),
            );
        }
        div()
            .id("palette")
            .debug_selector(|| "palette".into())
            .key_context("palette")
            .capture_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(px(620.0))
            .max_h(px(520.0))
            .flex()
            .flex_col()
            .rounded(theme.radii.xl)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface)
            .shadow_lg()
            .overflow_hidden()
            .child(div().p(theme.spacing.md).child(self.field.clone()))
            .child(
                div()
                    .id("palette-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(theme.spacing.sm)
                    .pb(theme.spacing.sm)
                    .children(list),
            )
            .child(
                div()
                    .px(theme.spacing.lg)
                    .py(theme.spacing.sm)
                    .border_t_1()
                    .border_color(c.border)
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(cx.t("palette-keys")),
            )
    }
}
