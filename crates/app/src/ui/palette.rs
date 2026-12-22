// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command palette, opened with Ctrl+K from any screen or with the
//! sidebar's search button: a text field over grouped results. "Your
//! library" ranks local works and tracker entries as you type; "From the
//! tracker" asks the [`SearchSource`](crate::services::search::SearchSource)
//! once the typing pauses for [`DEBOUNCE`]; "Go to" lists the screens.
//! A tracker hit outside the library opens the work's read-only page.
//!
//! ↑ and ↓ move between the results that open, Enter opens, Esc or a
//! click outside closes. Focus stays inside while it is open, and the
//! root view puts it back where it was when it closes, or on the new
//! screen when a result opened one.

use std::{sync::Arc, time::Duration};

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, actions, div,
    prelude::FluentBuilder as _, px, relative,
};

use super::{
    BadgeOn, cover,
    icons::{Icon, icon},
    input::FieldEvent,
    input::TextField,
    kind_badge,
    library::progress_line,
    status_badge,
};
use crate::{
    i18n::Translate,
    images::{ImageCache, ImageState},
    nav::{MediaKind, Route, WorkKey},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services, convert,
        library::{self, Item},
        search::{self, LibraryIndex, RemoteHit},
        upstream::Upstream,
    },
    theme::Theme,
};
use tracker::sync::WorkKey as RemoteKey;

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

/// One result, by index into what the palette holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// A work in the library or the user's lists: an index into the
    /// library index.
    Library(usize),
    /// A work the tracker found that is not in the library: an index into
    /// the tracker hits. Opens the work's page from the tracker.
    Tracker(usize),
    /// A screen, with its label.
    Go(Route, &'static str),
}

/// What a row stands for, kept across updates of the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowId {
    Work(WorkKey),
    Remote(RemoteKey),
    Go(Route),
}

/// The screens "Go to" lists, with their labels.
const COMMANDS: [(Route, &str); 7] = [
    (Route::Home, "nav-home"),
    (Route::Library, "nav-library"),
    (Route::Discover, "nav-discover"),
    (Route::Schedule, "nav-schedule"),
    (Route::Downloads, "nav-downloads"),
    (Route::Settings, "nav-settings"),
    (Route::Login, "nav-account"),
];

/// The palette.
pub struct Palette {
    field: Entity<TextField>,
    focus: FocusHandle,
    images: Entity<ImageCache>,
    /// Tracked by the palette's box: Tab stays inside it.
    trap: FocusHandle,
    /// The library, indexed once and again only when it changes.
    index: LibraryIndex,
    library: Vec<usize>,
    tracker: Vec<RemoteHit>,
    commands: Vec<Row>,
    selected: usize,
    searching: bool,
    search: Option<Task<()>>,
    /// Counts queries, so an answer for an older one is dropped.
    generation: u64,
    closed: bool,
    /// The results list.
    scroll: SmoothScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Focusable for Palette {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

fn index_of(services: &Services) -> LibraryIndex {
    LibraryIndex::new(
        MediaKind::ALL
            .into_iter()
            .flat_map(|tab| library::items(services.local(), services.remote(), tab))
            .collect(),
    )
}

impl Palette {
    /// A palette over `services`, with the field focused.
    pub fn new(
        services: &Entity<Services>,
        images: Entity<ImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        let field = cx.new(|cx| {
            TextField::new(cx.t("palette-placeholder"), MAX_QUERY, cx).bare(px(56.0), px(17.0))
        });
        let focus = Focusable::focus_handle(field.read(cx), cx);
        window.focus(&focus, cx);
        let changes = cx.subscribe(&field, |this, _, event, cx| match event {
            FieldEvent::Changed => this.query_changed(cx),
            FieldEvent::Submit => this.open_selected(cx),
            FieldEvent::Cancel => cx.emit(PaletteEvent::Dismiss),
        });
        let library = cx.subscribe(services, |this, services, changed, cx| {
            if *changed == Changed::Library {
                // What is highlighted, read before the new index makes the
                // old row indices point at other works.
                let keep = this.selected_id();
                this.index = index_of(services.read(cx));
                // The account's title language may have changed with them.
                let language = services.read(cx).title_language();
                for hit in &mut this.tracker {
                    hit.retitle(language);
                }
                this.rank_local(keep, cx);
            }
        });
        // The focus trap: whatever takes focus while the palette is open,
        // it comes back to the field.
        let trap = cx.on_focus_out(&focus, window, |this, _, window, cx| {
            if !this.closed {
                window.focus(&this.focus, cx);
            }
        });
        let modal = cx.focus_handle();
        super::hold_focus(&modal, cx);
        let mut this = Self {
            field,
            focus,
            images,
            trap: modal,
            index: index_of(services.read(cx)),
            library: Vec::new(),
            tracker: Vec::new(),
            commands: Vec::new(),
            selected: 0,
            searching: false,
            search: None,
            generation: 0,
            closed: false,
            scroll: SmoothScrollHandle::new(),
            _subscriptions: vec![changes, library, trap],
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
            .map(|ix| Row::Library(*ix))
            .chain((0..self.tracker.len()).map(Row::Tracker))
            .chain(self.commands.iter().copied())
            .collect()
    }

    /// The item behind a [`Row::Library`].
    #[must_use]
    pub fn item(&self, ix: usize) -> Option<&Item> {
        self.index.items().get(ix)
    }

    /// The hit behind a [`Row::Tracker`].
    #[must_use]
    pub fn hit(&self, ix: usize) -> Option<&RemoteHit> {
        self.tracker.get(ix)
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

    /// The screen a row opens, if it opens one.
    fn route(&self, row: Row) -> Option<Route> {
        match row {
            Row::Library(ix) => self.item(ix).map(|i| Route::Work(i.key)),
            Row::Tracker(ix) => self.hit(ix).map(|h| Route::Work(WorkKey::Remote(h.key))),
            Row::Go(route, _) => Some(route),
        }
    }

    fn row_id(&self, row: Row) -> Option<RowId> {
        match row {
            Row::Library(ix) => self.item(ix).map(|i| RowId::Work(i.key)),
            Row::Tracker(ix) => self.hit(ix).map(|h| RowId::Remote(h.key)),
            Row::Go(route, _) => Some(RowId::Go(route)),
        }
    }

    /// Ranks the library and the commands for the current query: at once,
    /// with no I/O. The highlight stays on the same result if it is still
    /// there, else on the first one that opens.
    fn refresh_local(&mut self, cx: &mut Context<Self>) {
        let keep = self.selected_id();
        self.rank_local(keep, cx);
    }

    fn selected_id(&self) -> Option<RowId> {
        self.rows().get(self.selected).and_then(|r| self.row_id(*r))
    }

    fn rank_local(&mut self, keep: Option<RowId>, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let items = self.index.items();
        self.library = if query.trim().is_empty() {
            // Nothing typed: the most recent works.
            let mut recent: Vec<usize> = (0..items.len())
                .filter(|ix| items[*ix].activity.is_some())
                .collect();
            recent.sort_by_key(|ix| std::cmp::Reverse(items[*ix].activity));
            recent.truncate(PER_GROUP);
            recent
        } else {
            let mut ranked = self.index.rank(&query);
            ranked.truncate(PER_GROUP);
            ranked
        };
        self.tracker
            .retain(|hit| !items.iter().any(|i| i.remote == Some(hit.key)));
        self.commands = COMMANDS
            .iter()
            .filter(|(_, label)| query.trim().is_empty() || search::matches(&query, &cx.t(label)))
            .map(|(route, label)| Row::Go(*route, label))
            .collect();
        let rows = self.rows();
        self.selected = keep
            .and_then(|id| rows.iter().position(|r| self.row_id(*r) == Some(id)))
            .filter(|ix| self.route(rows[*ix]).is_some())
            .or_else(|| rows.iter().position(|r| self.route(*r).is_some()))
            .unwrap_or(0);
        // Only a new highlight is scrolled to: a refresh that keeps it
        // leaves the results where the user scrolled them. A new query
        // (`keep` is `None`) starts on its best match.
        if keep.is_none() || self.selected_id() != keep {
            self.reveal(false);
        }
        cx.notify();
    }

    /// The groups in display order: heading, first row, number of rows.
    fn groups(&self) -> [(&'static str, usize, usize); 3] {
        [
            ("palette-library", 0, self.library.len()),
            ("palette-tracker", self.library.len(), self.tracker.len()),
            (
                "palette-goto",
                self.library.len() + self.tracker.len(),
                self.commands.len(),
            ),
        ]
    }

    /// Scrolls the results so the highlighted row shows; with `heading`,
    /// the heading of its group too when it is the group's first row.
    fn reveal(&self, heading: bool) {
        let ix = self.selected;
        // Each group shown puts its heading before its rows.
        let mut child = ix;
        let mut first = false;
        for (_, start, len) in self.groups() {
            if len > 0 && start <= ix {
                child += 1;
                first = start == ix;
            }
        }
        let child = if heading && first { child - 1 } else { child };
        self.scroll.handle().scroll_to_item(child);
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.tracker.clear();
        // A new query starts on its best match, not on what the last one
        // had highlighted.
        self.rank_local(None, cx);
        let query = self.query(cx);
        if query.trim().is_empty() {
            self.search = None;
            self.searching = false;
            return;
        }
        self.searching = true;
        let source = Upstream::get(cx).search;
        let generation = self.generation;
        // Replacing the task drops the previous one: only the last
        // keystroke's search runs.
        self.search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            // On the source's own runner: a tracker search may wait for
            // seconds, and must not hold one of GPUI's shared threads.
            let (tx, rx) = async_channel::bounded(1);
            let searcher = Arc::clone(&source);
            source.run(Box::new(move || {
                let _ = tx.send_blocking(searcher.search_tagged(&query));
            }));
            let Ok((hits, tag)) = rx.recv().await else {
                // The search never ran or never answered: no tracker
                // hits, and no longer searching.
                tracing::warn!("a tracker search did not finish");
                let _ = this.update(cx, |this, cx| this.apply_hits(generation, Vec::new(), cx));
                return;
            };
            // Read for another session than the one now: a sign-out or
            // another account came in between. Not shown.
            let hits = if tag == source.tag() {
                hits
            } else {
                tracing::info!("dropped tracker hits read for another session");
                Vec::new()
            };
            let _ = this.update(cx, |this, cx| this.apply_hits(generation, hits, cx));
        }));
    }

    /// Takes the tracker's answer to query number `generation`; an answer
    /// to an older query than the one typed now is dropped.
    pub(crate) fn apply_hits(
        &mut self,
        generation: u64,
        hits: Vec<RemoteHit>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let keep = self.selected_id();
        self.tracker = hits.into_iter().take(PER_GROUP).collect();
        self.searching = false;
        self.rank_local(keep, cx);
    }

    /// The number of the query typed now.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Moves the highlight by `by` openable rows, stopping at the ends.
    pub fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        let rows = self.rows();
        let openable: Vec<usize> = (0..rows.len())
            .filter(|ix| self.route(rows[*ix]).is_some())
            .collect();
        let Some(at) = openable.iter().position(|ix| *ix == self.selected) else {
            if let Some(first) = openable.first() {
                self.selected = *first;
                cx.notify();
            }
            return;
        };
        let to = at
            .saturating_add_signed(by)
            .min(openable.len().saturating_sub(1));
        self.selected = openable[to];
        // Going up onto a group's first row shows its heading as well.
        self.reveal(by < 0);
        cx.notify();
    }

    fn open(&self, ix: usize, cx: &mut Context<Self>) {
        if let Some(route) = self.rows().get(ix).and_then(|r| self.route(*r)) {
            cx.emit(PaletteEvent::Open(route));
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        self.open(self.selected, cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" => self.move_selection(-1, cx),
            "down" => self.move_selection(1, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn heading(text: SharedString, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .px(theme.spacing.md)
            .pt(theme.spacing.sm)
            .pb(theme.spacing.xs)
            .text_size(theme.text.small)
            .text_color(theme.colors.text_muted)
            .child(text)
    }

    #[allow(clippy::too_many_lines)] // The three kinds of row.
    fn row(&self, ix: usize, row: Row, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let openable = self.route(row).is_some();
        // With nothing that opens, nothing shows as highlighted.
        let on = ix == self.selected && openable;
        let thumb = |art: gpui::AnyElement| {
            div()
                .flex_none()
                .w(px(30.0))
                .h(px(45.0))
                .child(art)
                .into_any_element()
        };
        let (lead, title, detail, trail): (
            gpui::AnyElement,
            SharedString,
            Option<SharedString>,
            Option<gpui::AnyElement>,
        ) = match row {
            Row::Library(i) => match self.item(i) {
                Some(item) => {
                    let art = cover::first_of(
                        &item.title,
                        &cover::cover_sources(item),
                        &self.images,
                        false,
                        px(4.0),
                        cx,
                    );
                    (
                        thumb(art),
                        item.title.clone().into(),
                        Some(progress_line(item, cx)),
                        Some(
                            status_badge(item.status, item.tab, BadgeOn::Surface, cx)
                                .into_any_element(),
                        ),
                    )
                }
                None => return div().into_any_element(),
            },
            Row::Tracker(h) => match self.hit(h) {
                Some(hit) => {
                    let tab = convert::remote_tab(hit.key.kind);
                    let note = match hit.year {
                        Some(year) => format!("{year} · {}", cx.t("palette-not-in-lists")),
                        None => cx.t("palette-not-in-lists").to_string(),
                    };
                    // The tracker's cover, as the cards draw it: the same
                    // cached copy, generated art while there is none.
                    let sources = cover::sources(None, hit.cover.as_ref());
                    let shown = hit.cover.as_ref().is_some_and(|url| {
                        matches!(
                            cover::remote_state(url, &self.images, cx),
                            Some(ImageState::Ready(_))
                        )
                    });
                    let art =
                        cover::first_of(&hit.title, &sources, &self.images, false, px(4.0), cx);
                    let art = div()
                        .size_full()
                        .when(shown, |d| {
                            d.debug_selector(move || format!("palette-cover-{ix}"))
                        })
                        .child(art)
                        .into_any_element();
                    (
                        thumb(art),
                        hit.title.clone().into(),
                        Some(note.into()),
                        Some(kind_badge(tab, cx).into_any_element()),
                    )
                }
                None => return div().into_any_element(),
            },
            Row::Go(route, label) => (
                div()
                    .flex_none()
                    .w(px(30.0))
                    .h(px(30.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.0))
                    .bg(c.surface_raised)
                    .child(icon(route_icon(route), 16.0, c.text_sub))
                    .into_any_element(),
                cx.t(label),
                None,
                None,
            ),
        };
        div()
            .id(("palette-row", ix))
            .debug_selector(move || format!("palette-row-{ix}"))
            .min_h(px(40.0))
            .px(theme.spacing.md)
            .py(theme.spacing.sm)
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .rounded(theme.radii.md)
            .when(on, |d| d.bg(c.surface_raised))
            .when(openable, |d| {
                d.hover(move |s| s.bg(c.surface_raised))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.open(ix, cx)))
            })
            .child(lead)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.text.body)
                            .line_height(relative(theme.line.card))
                            .text_color(if on { c.text } else { c.text_sub })
                            .when(on, |d| d.font_weight(theme.weights.semibold))
                            .child(title),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .truncate()
                                .text_size(theme.text.small)
                                .line_height(relative(theme.line.card))
                                .text_color(c.text_muted)
                                .child(detail),
                        )
                    }),
            )
            .children(trail)
            .into_any_element()
    }
}

/// The icon of a screen "Go to" opens.
fn route_icon(route: Route) -> Icon {
    match route {
        Route::Home => Icon::Home,
        Route::Library | Route::Work(_) | Route::Reader(_) => Icon::Library,
        Route::Discover => Icon::Discover,
        Route::Schedule => Icon::Schedule,
        Route::Downloads => Icon::Download,
        Route::Settings => Icon::Settings,
        Route::Login => Icon::SignIn,
    }
}

/// The widest the palette gets, as the prototype's `min(640px, 92vw)`.
pub const PALETTE_MAX: gpui::Pixels = px(640.0);

/// How far down the window the palette opens: 12% of its height.
#[must_use]
pub fn palette_top(window: &Window) -> gpui::Pixels {
    window.viewport_size().height * 0.12
}

impl Render for Palette {
    #[allow(clippy::too_many_lines)] // The field, the results with their states, the keys.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let rows = self.rows();
        let groups = self.groups();
        let mut list: Vec<gpui::AnyElement> = Vec::new();
        for (heading, start, len) in groups {
            if len == 0 {
                continue;
            }
            list.push(Self::heading(cx.t(heading), cx).into_any_element());
            for (ix, row) in rows.iter().enumerate().skip(start).take(len) {
                list.push(self.row(ix, *row, cx));
            }
        }
        if self.searching && self.tracker.is_empty() {
            list.push(Self::heading(cx.t("palette-searching"), cx).into_any_element());
            // Rows to come, shaped as tracker rows.
            for n in 0..3_u8 {
                list.push(
                    div()
                        .debug_selector(move || format!("palette-searching-{n}"))
                        .px(theme.spacing.md)
                        .py(theme.spacing.sm)
                        .flex()
                        .items_center()
                        .gap(theme.spacing.md)
                        .child(
                            div()
                                .w(px(30.0))
                                .h(px(45.0))
                                .rounded(px(4.0))
                                .bg(c.surface_raised),
                        )
                        .child(
                            div()
                                .h(px(12.0))
                                .w(relative(0.5 - 0.1 * f32::from(n)))
                                .rounded(theme.radii.sm)
                                .bg(c.surface_raised),
                        )
                        .into_any_element(),
                );
            }
        }
        if rows.is_empty() && !self.searching {
            list.push(
                div()
                    .debug_selector(|| "palette-nothing".into())
                    .p(theme.spacing.xl)
                    .text_center()
                    .text_size(theme.text.body)
                    .text_color(c.text_muted)
                    .child(cx.t("palette-nothing"))
                    .into_any_element(),
            );
        }
        let height = window.viewport_size().height;
        let kbd = |key: &'static str| {
            div()
                .px(px(5.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(c.border_strong)
                .text_size(theme.text.micro)
                .line_height(relative(theme.line.base))
                .child(key)
        };
        super::focus_trap(div().id("palette"), &self.trap)
            .debug_selector(|| "palette".into())
            .key_context("palette")
            .capture_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w_full()
            .max_w(PALETTE_MAX)
            .max_h((height - palette_top(window) - px(24.0)).max(px(160.0)))
            .flex()
            .flex_col()
            .rounded(theme.radii.dialog)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .h(px(58.0))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .border_b_1()
                    .border_color(c.border)
                    .child(icon(Icon::Search, 18.0, c.text_muted))
                    .child(div().flex_1().min_w_0().child(self.field.clone())),
            )
            .child(super::scrollbar::scrollbar(
                "palette-results",
                self.scroll.handle(),
                smooth_scroll(
                    &self.scroll,
                    div()
                        .id("palette-results")
                        .debug_selector(|| "palette-results".into())
                        .flex_1()
                        .min_h_0()
                        .max_h(height * 0.5)
                        .overflow_y_scroll()
                        .track_scroll(self.scroll.handle())
                        .p(px(6.0))
                        .pr(super::scrollbar::LANE)
                        .children(list),
                ),
            ))
            .child(
                div()
                    .flex_none()
                    .px(theme.spacing.lg)
                    .py(theme.spacing.sm)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .border_t_1()
                    .border_color(c.border)
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(kbd("↑ ↓"))
                    .child(cx.t("palette-key-move"))
                    .child(kbd("Enter"))
                    .child(cx.t("palette-key-open"))
                    .child(kbd("Esc"))
                    .child(cx.t("palette-key-close")),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext};
    use tracker::{ListStatus, MediaKind as RKind, fake};

    use super::*;
    use crate::services::{model::RemoteSnapshot, worker::Event};

    /// A palette over eight works: with nothing typed, six recent works
    /// and six screens, more than its results area holds.
    fn open(
        cx: &mut TestAppContext,
    ) -> (Entity<Palette>, Entity<Services>, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(works(1..=8))), cx);
        });
        let s = services.clone();
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (palette, cx) = cx.add_window_view(|window, cx| Palette::new(&s, images, window, cx));
        cx.run_until_parked();
        (palette, services, cx)
    }

    /// A snapshot with works numbered `ids`.
    fn works(ids: std::ops::RangeInclusive<u64>) -> RemoteSnapshot {
        let entries = ids
            .map(|n| {
                fake::entry(
                    RKind::Anime,
                    n,
                    &format!("Work {n}"),
                    ListStatus::Current,
                    1,
                )
            })
            .collect();
        RemoteSnapshot {
            entries,
            ..RemoteSnapshot::default()
        }
    }

    fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    fn shows(cx: &mut VisualTestContext, selector: &'static str) -> bool {
        let area = bounds(cx, "palette-results");
        let row = bounds(cx, selector);
        row.top() >= area.top() && row.bottom() <= area.bottom()
    }

    #[gpui::test]
    fn tab_never_leaves_the_palette(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
        let services = cx.new(|_| Services::detached());
        let (host, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            let images = cx.new(|_| ImageCache::new(1024 * 1024));
            let modal = cx.new(|cx| Palette::new(&services, images, window, cx));
            crate::ui::testing::Host {
                focus,
                modal: modal.into(),
            }
        });
        cx.run_until_parked();
        let palette = host.read_with(cx, |h, _| h.modal.clone().downcast::<Palette>().unwrap());
        let trap = palette.read_with(cx, |p, _| p.trap.clone());
        for keys in ["tab", "tab", "shift-tab", "shift-tab", "shift-tab"] {
            cx.simulate_keystrokes(keys);
            assert!(
                cx.update(
                    |window, cx| trap.contains_focused(window, cx) && !trap.is_focused(window)
                ),
                "{keys} left the palette, or landed on its box and not a control"
            );
        }
    }

    #[gpui::test]
    fn arrow_keys_scroll_the_highlighted_row_into_view(cx: &mut TestAppContext) {
        let (palette, _, cx) = open(cx);
        let last = palette.read_with(cx, |p, _| p.rows().len() - 1);
        assert_eq!(last, 12);
        assert!(!shows(cx, "palette-row-12"), "the last row starts hidden");
        for _ in 0..last {
            cx.simulate_keystrokes("down");
        }
        assert_eq!(palette.read_with(cx, |p, _| p.selected()), last);
        assert!(shows(cx, "palette-row-12"), "down reaches the last row");
        assert!(!shows(cx, "palette-row-0"));
        for _ in 0..last {
            cx.simulate_keystrokes("up");
        }
        assert_eq!(palette.read_with(cx, |p, _| p.selected()), 0);
        assert!(shows(cx, "palette-row-0"), "up comes back to the first row");
        let area = bounds(cx, "palette-results");
        let first = bounds(cx, "palette-row-0");
        assert!(
            first.top() - area.top() > px(20.0),
            "and its heading shows above it"
        );
    }

    #[gpui::test]
    fn a_refresh_keeps_the_results_where_the_wheel_left_them(cx: &mut TestAppContext) {
        let (palette, _, cx) = open(cx);
        let scroll = palette.read_with(cx, |p, _| p.scroll.clone());
        let at = bounds(cx, "palette-results").center();
        crate::scroll::testing::assert_wheel_is_eased(cx, &scroll, at);
        // More notches, then let the motion finish: the clock jumps past it.
        for _ in 0..10 {
            cx.simulate_event(gpui::ScrollEvent {
                position: at,
                delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -1.0)),
                ..Default::default()
            });
        }
        let later = std::time::Instant::now() + Duration::from_secs(5);
        cx.update(|_, cx| cx.set_global(crate::scroll::ScrollClock::new(move || later)));
        bounds(cx, "palette-results");
        let scrolled = scroll.handle().offset().y;
        assert!(
            !shows(cx, "palette-row-0"),
            "the wheel moved the first row out"
        );
        // The library changes; the highlight stays on the same work.
        palette.update(cx, Palette::refresh_local);
        bounds(cx, "palette-results");
        bounds(cx, "palette-results");
        assert_eq!(scroll.handle().offset().y, scrolled);
    }

    #[gpui::test]
    fn a_refresh_that_drops_the_highlight_shows_the_new_one(cx: &mut TestAppContext) {
        let (palette, services, cx) = open(cx);
        let at = bounds(cx, "palette-results").center();
        for _ in 0..12 {
            cx.simulate_event(gpui::ScrollEvent {
                position: at,
                delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -1.0)),
                ..Default::default()
            });
        }
        let later = std::time::Instant::now() + Duration::from_secs(5);
        cx.update(|_, cx| cx.set_global(crate::scroll::ScrollClock::new(move || later)));
        assert_eq!(palette.read_with(cx, |p, _| p.selected()), 0);
        assert!(!shows(cx, "palette-row-0"), "the highlight is scrolled off");
        // The highlighted work leaves the library: the highlight moves to
        // the next one, and the results scroll to it.
        let gone = palette.read_with(cx, |p, _| match p.rows()[0] {
            Row::Library(ix) => p.item(ix).map(|i| i.title.clone()),
            _ => None,
        });
        assert_eq!(gone.as_deref(), Some("Work 1"));
        services.update(cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(works(2..=8))), cx);
        });
        assert_eq!(palette.read_with(cx, |p, _| p.selected()), 0);
        bounds(cx, "palette-results");
        assert!(shows(cx, "palette-row-0"), "the new highlight is shown");
    }

    #[gpui::test]
    fn the_wheel_scrolls_the_results_smoothly(cx: &mut TestAppContext) {
        let (palette, _, cx) = open(cx);
        let scroll = palette.read_with(cx, |p, _| p.scroll.clone());
        let at = bounds(cx, "palette-results").center();
        crate::scroll::testing::assert_wheel_is_eased(cx, &scroll, at);
    }

    /// Tracker hits for each query, with covers named after it: two per
    /// query, `cover/<query>/<n>.png`. Notes the queries it is asked.
    #[derive(Default)]
    struct Covered(std::sync::Mutex<Vec<String>>);

    impl search::SearchSource for Covered {
        fn search(&self, query: &str) -> Vec<RemoteHit> {
            self.0.lock().unwrap().push(query.to_owned());
            (1..=2_u64)
                .map(|n| {
                    let mut media = fake::entry(
                        RKind::Manga,
                        900 + n,
                        &format!("{query} {n}"),
                        ListStatus::Current,
                        0,
                    )
                    .media;
                    media.synonyms.clear();
                    RemoteHit {
                        cover: Some(crate::ui::cover::testing::url(&format!(
                            "cover/{query}/{n}.png"
                        ))),
                        ..RemoteHit::from_media(&media)
                    }
                })
                .collect()
        }
    }

    /// Serves a small image for every address, and notes what it is
    /// asked for.
    #[derive(Default)]
    struct Serving(std::sync::Mutex<Vec<String>>);

    impl crate::services::covers::CoverFetch for Serving {
        fn fetch(&self, url: &tracker::ImageUrl) -> Result<Vec<u8>, String> {
            self.0.lock().unwrap().push(url.as_str().to_owned());
            Ok(crate::images::decode::tests::png(8, 12))
        }
    }

    impl Serving {
        fn install(cx: &mut VisualTestContext) -> Arc<Self> {
            let s = Arc::new(Self::default());
            let fetch: Arc<dyn crate::services::covers::CoverFetch> = s.clone();
            cx.update(|_, cx| cx.set_global(crate::services::covers::Covers::with(fetch)));
            s
        }

        fn asked(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    /// A palette whose tracker search is [`Covered`].
    fn with_tracker(
        cx: &mut TestAppContext,
    ) -> (Entity<Palette>, Arc<Covered>, &mut VisualTestContext) {
        let source = Arc::new(Covered::default());
        let search: Arc<dyn search::SearchSource> = source.clone();
        cx.update(|cx| {
            cx.set_global(Upstream {
                airing: Arc::new(crate::services::home::NoAiring),
                search,
            });
        });
        let (palette, _, cx) = open(cx);
        (palette, source, cx)
    }

    /// Asserts the tracker rows come first: nothing in the library or
    /// among the screens matches the queries of these tests.
    fn hits_first(palette: &Entity<Palette>, cx: &mut VisualTestContext) {
        palette.read_with(cx, |p, _| {
            assert_eq!(p.rows()[..2], [Row::Tracker(0), Row::Tracker(1)]);
        });
    }

    fn draws(cx: &mut VisualTestContext, selector: &'static str) -> bool {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.debug_bounds(selector).is_some()
    }

    #[gpui::test]
    fn tracker_results_show_their_covers(cx: &mut TestAppContext) {
        let (palette, _, cx) = with_tracker(cx);
        let images = Serving::install(cx);
        cx.simulate_input("kite");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        hits_first(&palette, cx);
        // The first draw asks for the covers; the next shows them.
        draws(cx, "palette");
        assert!(draws(cx, "palette-cover-0"), "the image is drawn");
        assert!(draws(cx, "palette-cover-1"));
        let mut asked = images.asked();
        asked.sort();
        assert_eq!(
            asked,
            [
                "https://img.example.test/cover/kite/1.png",
                "https://img.example.test/cover/kite/2.png"
            ]
        );
    }

    #[gpui::test]
    fn a_cover_that_arrives_redraws_the_palette(cx: &mut TestAppContext) {
        let (palette, _, cx) = with_tracker(cx);
        let images = Serving::install(cx);
        cx.simulate_input("kite");
        cx.executor().advance_clock(DEBOUNCE);
        // No draw is forced here: the window draws again only when the
        // palette says it changed. The frame that showed the hits asked
        // for their covers; the one after shows them only if the palette
        // redraws when they come in.
        cx.run_until_parked();
        hits_first(&palette, cx);
        assert_eq!(images.asked().len(), 2, "the hits' frame asked for them");
        assert!(
            cx.debug_bounds("palette-cover-0").is_some(),
            "the last frame drawn shows the cover"
        );
    }

    #[gpui::test]
    fn typing_on_asks_no_covers_for_the_queries_left_behind(cx: &mut TestAppContext) {
        let (_, source, cx) = with_tracker(cx);
        let images = Serving::install(cx);
        for ch in ["k", "i", "t", "e"] {
            cx.simulate_input(ch);
            cx.executor().advance_clock(DEBOUNCE / 3);
            draws(cx, "palette");
        }
        cx.executor().advance_clock(DEBOUNCE);
        draws(cx, "palette");
        draws(cx, "palette");
        assert_eq!(
            *source.0.lock().unwrap(),
            ["kite"],
            "one search, when typing paused"
        );
        let asked = images.asked();
        assert_eq!(asked.len(), 2);
        assert!(
            asked.iter().all(|u| u.contains("/cover/kite/")),
            "only the settled query's covers: {asked:?}"
        );
    }
}
