// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! "Find volumes" on a manga's page (flow F3): the user's feeds searched
//! for the work, and what came back grouped by what it covers, with what
//! the library already has. The panel opens centred over the page, as
//! the app's dialogs do.
//!
//! The query is the work's main title, editable, with its other titles
//! one pick away; every title, synonyms included, scores the results
//! (ADR 0021). Each feed says how it went: searching, how many items, or
//! why it failed, in the app's words. Weak matches wait behind a toggle
//! that gives their count; dropped ones never show. Picking a release
//! hands it on ([`FindEvent::Pick`]); choosing its files comes next
//! ([`super::file_selection`]).
//!
//! Every feed call runs off the UI thread ([`crate::feeds::find::run`]);
//! the panel is redrawn only when something arrives. Closing it, leaving
//! the page or searching again stops the search: the feeds still waiting
//! for their turn send nothing, so their places go to the next search,
//! and what the others still find is not used.
//!
//! The groups are a virtual list: only the rows in view are drawn, so a
//! search of thousands of releases scrolls as one of ten. Each control
//! of the list keeps its focus handle here, by what it acts on, so Tab
//! walks every group, its releases and their buttons in order, the list
//! scrolling to each.

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::SystemTime,
};

use domain::{ids::WorkId, tracker::TrackerKey};
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled, Task, UniformListScrollHandle, Window,
    div, prelude::FluentBuilder as _, px, uniform_list,
};
use parser::{
    manga::{Kind, NumberRange},
    matching::{Coverage, Holdings, Ownership, Unit},
    release::Language,
};
use storage::Store;
use tracker::secret::Unavailable;

use super::{
    ButtonKind, FocusNext, FocusPrevious, action_button,
    activity::tooltip,
    button,
    entry::dialog::dialog_width,
    feeds::{key_problem, search_problem, tag},
    icons::{Icon, icon, icon_button},
    input::{FieldEvent, TextField},
    scrollbar,
    select::{Select, SelectEvent},
    state_panel,
};
use crate::{
    feeds::{
        FeedMedia, KeyError,
        find::{self, FeedFailure, FeedRow, FeedState, Found, Group, Picked, Results},
        service::{FeedsService, OpenError},
    },
    i18n::Translate as _,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::match_titles::MatchTitles,
    theme::Theme,
};

/// The widest the panel gets.
pub const PANEL_MAX: f32 = 760.0;

/// Longest query, in characters.
pub const MAX_QUERY: usize = 256;

/// A row of the list, its gap below included, when the buttons sit
/// beside the text: what it covers, the release's name and its facts.
pub const ROW_WIDE: f32 = 104.0;

/// A row when the panel is too narrow for that: the buttons go under
/// the text.
pub const ROW_NARROW: f32 = 148.0;

/// Below this width of the list, the buttons go under the text.
const NARROW_BELOW: f32 = 460.0;

/// Room between two rows.
const ROW_GAP: f32 = 8.0;

/// How far a release of an open group sits in from its group.
const ITEM_INSET: f32 = 16.0;

/// Room on each side of the panel's content.
const SIDE: f32 = 22.0;

/// The tallest the feeds above the list get, about five of them: more
/// scroll, and the list keeps its room.
pub const FEEDS_MAX: f32 = 128.0;

/// What a work page asks for when "Find volumes" is pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFindVolumes {
    /// The work's title, as the page shows it.
    pub title: String,
    /// Its titles to match releases against.
    pub titles: MatchTitles,
    /// The work in the library, for what is on disk already; `None` for
    /// a work only on the tracker.
    pub local: Option<WorkId>,
    /// The work's entry on the tracker: what the local works linked to it
    /// have is on disk too.
    pub remote: Option<tracker::sync::WorkKey>,
    /// The control that asked, to take focus back when the panel closes.
    pub from: Option<FocusHandle>,
}

/// What the panel tells its host.
#[derive(Debug, Clone, PartialEq)]
pub enum FindEvent {
    /// Close it.
    Close,
    /// Open Settings → Feeds: there is no feed to search.
    AddFeed,
    /// The user picked this release: its files are chosen next.
    Pick(Box<Picked>),
}

/// A row of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The group at this index: what it covers and its best release.
    Group(usize),
    /// A release of an open group.
    Item {
        /// The group's index.
        group: usize,
        /// The release's place in the group.
        item: usize,
    },
}

/// A control of the list that takes focus, named by what it acts on, so
/// that focus stays with it when the groups change order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Control {
    /// The button that opens or folds the group covering this.
    Expand(Coverage),
    /// The button that picks the best release of the group covering this.
    PickGroup(Coverage),
    /// The button that picks this release of the results.
    PickItem(usize),
}

/// A search under way. Dropping it stops what it would still report.
struct Running {
    cancel: sources::Cancel,
    /// What it searches for.
    query: String,
    _search: Task<()>,
    _apply: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The panel.
pub struct FindVolumes {
    request: OpenFindVolumes,
    service: FeedsService,
    query: Entity<TextField>,
    /// The work's other titles, to search for instead; `None` with one.
    titles: Option<Entity<Select>>,
    results: Results,
    have: Holdings,
    with_weak: bool,
    expanded: HashSet<Coverage>,
    /// The groups as drawn; worked out again only when something changed.
    groups: Option<Rc<Vec<Group>>>,
    /// The list's rows, from the groups and the open ones.
    rows: Option<Rc<Vec<Row>>>,
    running: Option<Running>,
    holdings_task: Option<Task<()>>,
    /// The feeds above the list, scrolled when there are many.
    feeds_scroll: SmoothScrollHandle,
    list: UniformListScrollHandle,
    smooth: SmoothScrollHandle,
    /// The focus handles of the list's controls, made when one is first
    /// drawn or reached.
    focus: HashMap<Control, FocusHandle>,
    /// The control that had focus when the list was last drawn, and its
    /// row then.
    shown: Option<(Control, usize)>,
    /// Whether the buttons sit under the text, as last drawn.
    narrow: bool,
    trap: FocusHandle,
    /// Frames drawn, for tests.
    frames: usize,
    /// Searches started, for tests.
    #[cfg(test)]
    started: usize,
}

impl EventEmitter<FindEvent> for FindVolumes {}

impl FindVolumes {
    /// The panel for `request`, searching at once. `store` gives what the
    /// library has of the work, its links stored under `tracker`.
    pub fn new(
        request: OpenFindVolumes,
        service: FeedsService,
        store: Option<Store>,
        tracker: Option<TrackerKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let main = request
            .titles
            .main()
            .map_or_else(|| request.title.clone(), str::to_owned);
        let query = cx.new(|cx| {
            let mut f = TextField::new(cx.t("find-query-placeholder"), MAX_QUERY, cx);
            f.insert(&main, cx);
            f
        });
        cx.subscribe(&query, |this, _, event, cx| match event {
            FieldEvent::Submit => this.search(cx),
            // The field keeps Escape to itself: it closes the panel too.
            FieldEvent::Cancel => this.close(cx),
            FieldEvent::Changed => {}
        })
        .detach();
        let options: Vec<SharedString> = request
            .titles
            .iter()
            .map(|t| SharedString::from(t.to_owned()))
            .collect();
        let titles = (options.len() > 1).then(|| {
            let select = cx.new(|cx| {
                Select::new("find-titles", options, Some(0), cx.t("find-titles"), cx).compact()
            });
            cx.subscribe(&select, |this, _, SelectEvent::Picked(ix), cx| {
                let picked = this.request.titles.iter().nth(*ix).map(str::to_owned);
                if let Some(title) = picked {
                    this.query.update(cx, |f, cx| {
                        f.clear(cx);
                        f.insert(&title, cx);
                    });
                    this.search(cx);
                }
            })
            .detach();
            select
        });
        let trap = cx.focus_handle();
        super::hold_focus(&trap, cx);
        let focus = gpui::Focusable::focus_handle(query.read(cx), cx);
        window.focus(&focus, cx);
        let list = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(list.0.borrow().base_handle.clone());
        let mut this = Self {
            request,
            service,
            query,
            titles,
            results: Results::default(),
            have: Holdings::default(),
            with_weak: false,
            expanded: HashSet::new(),
            groups: None,
            rows: None,
            running: None,
            holdings_task: None,
            feeds_scroll: SmoothScrollHandle::new(),
            list,
            smooth,
            focus: HashMap::new(),
            shown: None,
            narrow: false,
            trap,
            frames: 0,
            #[cfg(test)]
            started: 0,
        };
        this.load_holdings(store, tracker, cx);
        this.search(cx);
        this
    }

    /// Reads what the library has of the work, off the UI thread: of its
    /// local work, and of the local works linked to its tracker entry.
    fn load_holdings(
        &mut self,
        store: Option<Store>,
        tracker: Option<TrackerKey>,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = store else {
            return;
        };
        let local = self.request.local;
        let linked = tracker.zip(
            self.request
                .remote
                .map(|key| crate::services::convert::to_domain_remote(key.id)),
        );
        if local.is_none() && linked.is_none() {
            return;
        }
        let read = cx.background_spawn(async move {
            find::holdings_of(&store, local, linked.as_ref().map(|(t, r)| (t, r)))
        });
        self.holdings_task = Some(cx.spawn(async move |this, cx| {
            let have = read.await;
            let _ = this.update(cx, |this, cx| {
                match have {
                    Ok(have) => this.have = have,
                    Err(e) => tracing::warn!("cannot read what the library has: {e}"),
                }
                this.regroup();
                cx.notify();
            });
        }));
    }

    /// Searches the feeds for the query as typed, dropping a search
    /// still under way; the same query still under way goes on.
    pub fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).text().trim().to_owned();
        if query.is_empty() {
            return;
        }
        if self.results.running() && self.running.as_ref().is_some_and(|r| r.query == query) {
            return;
        }
        self.running = None;
        self.results = Results::default();
        self.expanded.clear();
        self.focus.clear();
        self.shown = None;
        self.regroup();
        self.list.scroll_to_item(0, ScrollStrategy::Top);
        let asked = query.clone();
        #[cfg(test)]
        {
            self.started += 1;
        }
        let cancel = sources::Cancel::default();
        let (tx, rx) = async_channel::unbounded();
        let service = self.service.clone();
        let titles = self.request.titles.clone();
        let stop = cancel.clone();
        let search = cx.background_spawn(async move {
            let work = find::work(&titles);
            find::run(&service, FeedMedia::Manga, &query, &work, &stop, |update| {
                let _ = tx.send_blocking(update);
            });
        });
        let apply = cx.spawn(async move |this, cx| {
            while let Ok(update) = rx.recv().await {
                let applied = this.update(cx, |this, cx| {
                    this.results.apply(update);
                    this.regroup();
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        self.running = Some(Running {
            cancel,
            query: asked,
            _search: search,
            _apply: apply,
        });
        cx.notify();
    }

    /// Stops the search under way, as leaving the page does.
    pub fn stop(&mut self) {
        self.running = None;
    }

    /// What the panel was opened for.
    #[must_use]
    pub fn request(&self) -> &OpenFindVolumes {
        &self.request
    }

    /// What the library has of the work, as read so far.
    #[must_use]
    pub fn holdings(&self) -> &Holdings {
        &self.have
    }

    /// The query field's focus, for when the panel is shown again.
    #[must_use]
    pub fn query_focus(&self, cx: &App) -> FocusHandle {
        gpui::Focusable::focus_handle(self.query.read(cx), cx)
    }

    /// The search as it stands, for tests.
    #[must_use]
    pub fn results(&self) -> &Results {
        &self.results
    }

    /// The query field, for tests.
    #[must_use]
    pub fn query_field(&self) -> &Entity<TextField> {
        &self.query
    }

    /// Frames drawn, for tests.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Shows or hides the weak matches.
    pub fn set_weak(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.with_weak != on {
            self.with_weak = on;
            self.regroup();
            cx.notify();
        }
    }

    /// Opens or folds the group covering `coverage`.
    pub fn toggle(&mut self, coverage: Coverage, cx: &mut Context<Self>) {
        if !self.expanded.remove(&coverage) {
            self.expanded.insert(coverage);
        }
        self.rows = None;
        cx.notify();
    }

    /// Picks the release at `index` of the results.
    pub fn pick(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(found) = self.results.found.get(index) {
            cx.emit(FindEvent::Pick(Box::new(Picked::of(found))));
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.running = None;
        cx.emit(FindEvent::Close);
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
            self.close(cx);
            cx.stop_propagation();
        }
    }

    /// Forgets the groups and rows, to work them out again.
    fn regroup(&mut self) {
        self.groups = None;
        self.rows = None;
    }

    /// The groups as drawn.
    pub fn groups(&mut self) -> Rc<Vec<Group>> {
        if let Some(g) = &self.groups {
            return Rc::clone(g);
        }
        let g = Rc::new(self.results.groups(self.with_weak, &self.have));
        self.groups = Some(Rc::clone(&g));
        g
    }

    /// The list's rows: each group, then the releases of an open one.
    fn rows(&mut self) -> Rc<Vec<Row>> {
        if let Some(r) = &self.rows {
            return Rc::clone(r);
        }
        let groups = self.groups();
        let mut rows = Vec::with_capacity(groups.len());
        for (gi, g) in groups.iter().enumerate() {
            rows.push(Row::Group(gi));
            if g.items.len() > 1 && self.expanded.contains(&g.coverage) {
                rows.extend((0..g.items.len()).map(|item| Row::Item { group: gi, item }));
            }
        }
        let rows = Rc::new(rows);
        self.rows = Some(Rc::clone(&rows));
        rows
    }

    /// Every control of the list in Tab order, with its row.
    fn controls(&mut self) -> Vec<(Control, usize)> {
        let groups = self.groups();
        let rows = self.rows();
        let mut out = Vec::with_capacity(rows.len() * 2);
        for (ix, row) in rows.iter().enumerate() {
            match *row {
                Row::Group(gi) => {
                    let g = &groups[gi];
                    if g.items.len() > 1 {
                        out.push((Control::Expand(g.coverage), ix));
                    }
                    out.push((Control::PickGroup(g.coverage), ix));
                }
                Row::Item { group, item } => {
                    out.push((Control::PickItem(groups[group].items[item]), ix));
                }
            }
        }
        out
    }

    /// The focus handle of `control`, for its button to track.
    fn handle(&mut self, control: Control, cx: &mut App) -> FocusHandle {
        self.focus
            .entry(control)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    /// The control of the list that has focus, if one does.
    fn focused(&self, window: &Window) -> Option<Control> {
        self.focus
            .iter()
            .find(|(_, h)| h.is_focused(window))
            .map(|(c, _)| *c)
    }

    /// Tab or Shift+Tab on a control of the list: on to the next or the
    /// previous control, drawn or not, scrolling it into view. Past the
    /// list's ends, focus moves on as everywhere else.
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.controls();
        let at = self
            .focused(window)
            .and_then(|f| order.iter().position(|(c, _)| *c == f));
        let next = at.and_then(|i| {
            if forward {
                order.get(i + 1)
            } else {
                i.checked_sub(1).and_then(|j| order.get(j))
            }
        });
        let Some(&(control, row)) = next else {
            cx.propagate();
            return;
        };
        let handle = self.handle(control, cx);
        self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        self.shown = Some((control, row));
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Where the list is drawn: when focus came to a control since the
    /// last frame (by a click, or by Tab from outside), or its row moved
    /// (the groups changed order), scrolls its row into view.
    fn follow(&mut self, window: &Window) {
        let now = self
            .focused(window)
            .and_then(|control| self.controls().into_iter().find(|(c, _)| *c == control));
        if let Some((_, row)) = now
            && now != self.shown
        {
            self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.shown = now;
    }

    fn header(cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .items_start()
            .gap(theme.spacing.md)
            // The work's title is in the query field already: no line
            // under the heading repeats it.
            .child(
                div()
                    .debug_selector(|| "find-title".into())
                    .flex_1()
                    .min_w_0()
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .child(cx.t("find-title")),
            )
            .child(
                icon_button("find-close", Icon::Close, cx.t("find-close"), 34.0, cx)
                    .debug_selector(|| "find-close".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
    }

    fn query_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .debug_selector(|| "find-query".into())
                    .flex_1()
                    .min_w(px(200.0))
                    .child(self.query.clone()),
            )
            .children(self.titles.clone())
            .child(
                action_button("find-search", cx.t("find-search"), ButtonKind::Primary, cx)
                    .debug_selector(|| "find-search".into())
                    .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
            )
    }

    /// Each feed and how it went.
    fn feed_rows(&self, cx: &App) -> Vec<AnyElement> {
        feed_lines(self.results.feeds.as_deref(), cx)
    }

    /// The weak matches toggle, with their count, when there are any.
    fn weak_toggle(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let weak = self.results.weak();
        if weak == 0 {
            return None;
        }
        let mut a = FluentArgs::new();
        a.set("count", weak);
        let on = self.with_weak;
        Some(
            super::chip_with(
                "find-weak",
                "find-weak".to_owned(),
                cx.t_args("find-show-weak", &a),
                on,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_weak(!on, cx)))
            .into_any_element(),
        )
    }

    /// The row at `ix` of the list, as tall as every other.
    fn row(&mut self, ix: usize, now: SystemTime, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.groups();
        let rows = self.rows();
        let theme = Theme::get(cx).clone();
        let row_h = px(if self.narrow { ROW_NARROW } else { ROW_WIDE });
        // Every row spans the list, whatever its text: the buttons line up
        // on the right edge.
        let shell = div()
            .debug_selector(move || format!("find-row-{ix}"))
            .w_full()
            .h(row_h)
            .pb(px(ROW_GAP))
            .flex()
            .flex_col();
        let (Some(&row), Some(_)) = (rows.get(ix), groups.first()) else {
            return shell.into_any_element();
        };
        let c = theme.colors;
        let card = match row {
            Row::Group(gi) => self.group(gi, &groups[gi], now, cx),
            Row::Item { group, item } => self.item(group, item, groups[group].items[item], now, cx),
        };
        let item = matches!(row, Row::Item { .. });
        shell
            .when(item, |d| d.pl(px(ITEM_INSET)))
            .child(
                card.flex_1()
                    .min_h_0()
                    .px(theme.spacing.md)
                    .py(theme.spacing.sm)
                    .rounded(theme.radii.lg)
                    .overflow_hidden()
                    // A border on both, so their contents line up.
                    .border_1()
                    .when(!item, |d| {
                        d.bg(c.surface_raised).border_color(c.surface_raised)
                    })
                    .when(item, |d| d.border_color(c.border)),
            )
            .into_any_element()
    }

    /// A row's text beside its buttons, or above them when narrow.
    fn layout(&self, text: gpui::Div, buttons: gpui::Div) -> gpui::Div {
        let text = text.flex_1().min_w_0().flex().flex_col().gap(px(4.0));
        if self.narrow {
            div()
                .w_full()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(8.0))
                .child(text.w_full())
                .child(div().w_full().flex().justify_end().child(buttons))
        } else {
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(text)
                .child(buttons)
        }
    }

    fn group(
        &mut self,
        gi: usize,
        group: &Group,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let best = group.best();
        let open = self.expanded.contains(&group.coverage);
        let coverage = group.coverage;
        let found = &self.results.found[best];
        let head = group_head(gi, group, &found.name.languages, cx);
        let name = release_line(
            ("find-release", gi),
            format!("find-release-{gi}"),
            found,
            cx,
        );
        let facts = facts(found, now, cx);
        let me = cx.entity().downgrade();
        let more = group.items.len() > 1;
        let expand = more.then(|| {
            let focus = self.handle(Control::Expand(coverage), cx);
            let mut a = FluentArgs::new();
            a.set("count", group.items.len());
            super::chip_with(
                ("find-expand", gi),
                format!("find-expand-{gi}"),
                cx.t_args("find-releases", &a),
                open,
                cx,
            )
            .track_focus(&focus)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(coverage, cx)))
        });
        let pick_focus = self.handle(Control::PickGroup(coverage), cx);
        let buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.sm)
            .children(expand)
            .child(
                div()
                    .debug_selector(move || format!("find-pick-{gi}"))
                    .child(
                        button(
                            ("find-pick", gi),
                            cx.t("find-pick"),
                            false,
                            cx,
                            move |_, _, cx| {
                                let _ = me.update(cx, |this, cx| this.pick(best, cx));
                            },
                        )
                        .track_focus(&pick_focus),
                    ),
            );
        let text = div().child(head).child(name).child(facts);
        self.layout(text, buttons)
            .debug_selector(move || format!("find-group-{gi}"))
    }

    /// One release of an open group: its title as the feed gave it, its
    /// facts and its pick.
    fn item(
        &mut self,
        gi: usize,
        ii: usize,
        index: usize,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let me = cx.entity().downgrade();
        let focus = self.handle(Control::PickItem(index), cx);
        let found = &self.results.found[index];
        let name = release_line(
            SharedString::from(format!("find-item-release-{gi}-{ii}")),
            format!("find-item-release-{gi}-{ii}"),
            found,
            cx,
        );
        let head = div()
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .min_w_0()
            .children(language_chips(
                &found.name.languages,
                &format!("find-item-lang-{gi}-{ii}"),
                cx,
            ))
            .child(name.flex_1().min_w_0());
        let text = div().child(head).child(facts(found, now, cx));
        let buttons = div()
            .debug_selector(move || format!("find-pick-{gi}-{ii}"))
            .flex()
            .flex_none()
            .child(
                button(
                    SharedString::from(format!("find-pick-{gi}-{ii}")),
                    cx.t("find-pick"),
                    false,
                    cx,
                    move |_, _, cx| {
                        let _ = me.update(cx, |this, cx| this.pick(index, cx));
                    },
                )
                .track_focus(&focus),
            );
        self.layout(text, buttons)
            .debug_selector(move || format!("find-item-{gi}-{ii}"))
    }

    /// Above the list: the feeds and the weak matches toggle, or the line
    /// that says why there is nothing to list.
    fn status(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        if let Some(rows) = &self.results.feeds
            && rows.is_empty()
        {
            let none = self.results.total == 0;
            let panel = state_panel(
                "find-no-feeds",
                Some(Icon::Feeds),
                cx.t(if none {
                    "find-no-feeds"
                } else {
                    "find-feeds-off"
                }),
                None,
                cx,
            )
            .child(
                div().pt(theme.spacing.sm).child(
                    action_button(
                        "find-add-feed",
                        cx.t(if none { "feeds-add" } else { "find-open-feeds" }),
                        ButtonKind::Primary,
                        cx,
                    )
                    .debug_selector(|| "find-add-feed".into())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::AddFeed))),
                ),
            );
            return vec![panel.into_any_element()];
        }
        let feeds = smooth_scroll(
            &self.feeds_scroll,
            div()
                .id("find-feeds")
                .debug_selector(|| "find-feeds".into())
                .max_h(px(FEEDS_MAX))
                .overflow_y_scroll()
                .track_scroll(self.feeds_scroll.handle())
                .flex()
                .flex_col()
                .gap(theme.spacing.xs)
                .children(self.feed_rows(cx)),
        );
        let mut out: Vec<AnyElement> = vec![
            scrollbar::scrollbar("find-feeds", self.feeds_scroll.handle(), feeds)
                .into_any_element(),
        ];
        out.extend(self.weak_toggle(cx));
        if self.groups().is_empty() && !self.results.running() {
            out.push(
                div()
                    .debug_selector(|| "find-nothing".into())
                    .py(theme.spacing.lg)
                    .text_center()
                    .text_size(theme.text.body)
                    .text_color(c.text_muted)
                    .child(cx.t("find-nothing"))
                    .into_any_element(),
            );
        }
        out
    }
}

/// Each feed of a search and how it went: searching, how many items it
/// returned, or why it failed; "Searching…" until they are listed.
pub(super) fn feed_lines(feeds: Option<&[FeedRow]>, cx: &App) -> Vec<AnyElement> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let Some(rows) = feeds else {
        return vec![
            div()
                .debug_selector(|| "find-listing".into())
                .text_size(theme.text.small)
                .text_color(c.text_muted)
                .child(cx.t("find-searching"))
                .into_any_element(),
        ];
    };
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let line = div()
                .debug_selector(move || format!("find-feed-{i}"))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme.spacing.sm)
                .text_size(theme.text.small)
                .child(
                    div()
                        .font_weight(theme.weights.semibold)
                        .text_color(c.text)
                        .child(SharedString::from(row.name.clone())),
                );
            match &row.state {
                FeedState::Searching => line
                    .child(tag(cx.t("find-searching"), c.text_muted, cx))
                    .into_any_element(),
                FeedState::Done(n) => {
                    let mut a = FluentArgs::new();
                    a.set("count", *n);
                    line.child(tag(cx.t_args("find-feed-found", &a), c.text_sub, cx))
                        .into_any_element()
                }
                FeedState::Failed(why) => line
                    .debug_selector(move || format!("find-feed-error-{i}"))
                    .text_color(c.error)
                    .child(icon(Icon::Alert, 14.0, c.error))
                    .child(failure_text(why, cx))
                    .into_any_element(),
            }
        })
        .collect()
}

/// A group's first line: what it covers, what the library has of it, its
/// kind when it is not a regular release, and the languages its best
/// release says it is in.
fn group_head(gi: usize, group: &Group, languages: &[Language], cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let mut head = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme.spacing.sm)
        .child(
            div()
                .debug_selector(move || format!("find-group-title-{gi}"))
                .text_size(theme.text.body)
                .font_weight(theme.weights.bold)
                .text_color(c.text)
                .child(coverage_text(&group.coverage, group.comparison.unit, cx)),
        );
    if let Some((text, color)) = ownership_badge(group, cx) {
        head = head.child(
            div()
                .debug_selector(move || format!("find-owned-{gi}"))
                .child(tag(text, color, cx)),
        );
    }
    let head = match group.coverage.kind {
        Kind::Regular => head,
        Kind::Extra => head.child(tag(cx.t("find-kind-extra"), c.text_sub, cx)),
        Kind::Special => head.child(tag(cx.t("find-kind-special"), c.text_sub, cx)),
    };
    head.children(language_chips(languages, &format!("find-lang-{gi}"), cx))
}

/// The release's name as the feed gave it, on one line: cut with an
/// ellipsis when it does not fit, whole in its tooltip.
fn release_line(
    id: impl Into<gpui::ElementId>,
    selector: String,
    found: &Found,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let theme = Theme::get(cx);
    let text = release_text(found);
    div()
        .id(id)
        .debug_selector(move || selector)
        .text_size(theme.text.caption)
        .text_color(theme.colors.text_sub)
        .truncate()
        .tooltip(tooltip(text.clone()))
        .child(text)
}

/// A release's name made safe for one line.
#[must_use]
pub fn release_text(found: &Found) -> SharedString {
    domain::text::single_line(&found.release.item.title).into()
}

/// A chip for each language a release says it is in; none when it says
/// none. The first carries `selector`.
fn language_chips(languages: &[Language], selector: &str, cx: &App) -> Vec<gpui::Div> {
    let c = Theme::get(cx).colors;
    languages
        .iter()
        .enumerate()
        .map(|(i, &language)| {
            let chip = tag(language_text(language, cx), c.text_sub, cx);
            if i == 0 {
                let selector = selector.to_owned();
                chip.debug_selector(move || selector)
            } else {
                chip
            }
        })
        .collect()
}

/// A language's chip text: "EN", "JP", "Raw".
#[must_use]
pub fn language_text(language: Language, cx: &App) -> SharedString {
    cx.t(match language {
        Language::English => "find-lang-english",
        Language::Japanese => "find-lang-japanese",
        Language::Raw => "find-lang-raw",
        Language::Spanish => "find-lang-spanish",
        Language::French => "find-lang-french",
        Language::German => "find-lang-german",
        Language::Italian => "find-lang-italian",
        Language::Portuguese => "find-lang-portuguese",
        Language::Chinese => "find-lang-chinese",
        Language::Korean => "find-lang-korean",
    })
}

/// How long ago a release was published, in the largest whole unit:
/// "today", "3 days ago", "8 months ago", "10 years ago". A date ahead of
/// `now` (a feed's clock) reads as today.
#[must_use]
pub fn age(at: SystemTime, now: SystemTime, cx: &App) -> SharedString {
    let days = now.duration_since(at).unwrap_or_default().as_secs() / 86_400;
    let n = |d: u64| {
        let mut a = FluentArgs::new();
        a.set("count", usize::try_from(d).unwrap_or(usize::MAX));
        a
    };
    match days {
        0 => cx.t("find-age-today"),
        1..30 => cx.t_args("find-age-days", &n(days)),
        30..365 => cx.t_args("find-age-months", &n((days / 30).min(11))),
        _ => cx.t_args("find-age-years", &n(days / 365)),
    }
}

/// The facts of a release: size, seeders and leechers when the feed
/// gives them, and how long ago it was published.
fn facts(found: &Found, now: SystemTime, cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    let item = &found.release.item;
    let mut parts: Vec<String> = Vec::new();
    if let Some(size) = item.size {
        parts.push(find::size_text(size));
    }
    let count = |key: &str, n: u32| {
        let mut a = FluentArgs::new();
        a.set("count", n);
        cx.t_args(key, &a).to_string()
    };
    if let Some(s) = item.seeders {
        parts.push(count("find-seeders", s));
    }
    if let Some(l) = item.leechers {
        parts.push(count("find-leechers", l));
    }
    if let Some(at) = item.published {
        parts.push(age(SystemTime::from(at), now, cx).to_string());
    }
    div()
        .text_size(theme.text.small)
        .text_color(theme.colors.text_muted)
        .truncate()
        .child(parts.join(" · "))
}

/// What a group covers, in words: "Volumes 1–3", "Chapter 12".
#[must_use]
pub fn coverage_text(coverage: &Coverage, unit: Option<Unit>, cx: &App) -> SharedString {
    let range = |r: NumberRange, one: &str, many: &str| {
        let mut a = FluentArgs::new();
        if r.is_range() {
            a.set("from", r.start.to_string());
            a.set("to", r.end.to_string());
            cx.t_args(many, &a).to_string()
        } else {
            a.set("number", r.start.to_string());
            cx.t_args(one, &a).to_string()
        }
    };
    let mut parts = Vec::new();
    if let Some(r) = coverage.volumes {
        parts.push(range(r, "find-volume", "find-volumes"));
    }
    if let Some(r) = coverage.chapters {
        parts.push(range(r, "find-chapter", "find-chapters"));
    }
    if parts.is_empty()
        && let Some(r) = coverage.unmarked
    {
        parts.push(if unit == Some(Unit::Chapters) {
            range(r, "find-chapter", "find-chapters")
        } else {
            range(r, "find-volume", "find-volumes")
        });
    }
    if parts.is_empty() {
        return cx.t("find-no-number");
    }
    parts.join(" · ").into()
}

/// The badge of what the library has of a group: new, partly new or on
/// disk; none when the release names no number.
fn ownership_badge(group: &Group, cx: &App) -> Option<(SharedString, gpui::Rgba)> {
    let c = Theme::get(cx).colors;
    let comparison = &group.comparison;
    Some(match comparison.ownership {
        Ownership::New => (cx.t("find-new"), c.success),
        Ownership::PartlyNew => {
            let mut a = FluentArgs::new();
            a.set("owned", comparison.owned.len());
            a.set("total", comparison.total);
            (cx.t_args("find-partly-new", &a), c.accent)
        }
        Ownership::Owned => (cx.t("find-owned"), c.text_muted),
        Ownership::Unknown => return None,
    })
}

/// Why a feed gave nothing, in the app's words.
pub(crate) fn failure_text(why: &FeedFailure, cx: &App) -> SharedString {
    match why {
        FeedFailure::Open(OpenError::Key(KeyError::Unavailable(Unavailable::Locked))) => {
            cx.t("find-key-locked")
        }
        FeedFailure::Open(OpenError::Key(k)) => cx.t(key_problem(k)),
        FeedFailure::Open(OpenError::Search(s)) | FeedFailure::Search(s) => {
            search_problem(s).text(cx)
        }
    }
}

impl Render for FindVolumes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let viewport = window.viewport_size();
        let pad = theme.layout.page_pad.0;
        let width = dialog_width(viewport.width, pad, PANEL_MAX);
        let tall = (viewport.height - pad * 2.0).max(px(240.0));
        self.narrow = width - px(SIDE * 2.0) < px(NARROW_BELOW);
        let status = self.status(cx);
        self.follow(window);
        let count = self.rows().len();
        let now = SystemTime::now();
        let list = uniform_list(
            "find-rows",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.row(ix, now, cx)).collect()
            }),
        )
        .track_scroll(&self.list)
        .size_full();
        // As tall as its rows, and less when the window is short: the
        // panel never stretches past what it holds.
        let row_h = if self.narrow { ROW_NARROW } else { ROW_WIDE };
        #[expect(clippy::cast_precision_loss, reason = "a height in pixels")]
        let full = px(row_h * count as f32);
        let body = div()
            .id("find-body")
            .debug_selector(|| "find-body".into())
            .flex_shrink_1()
            .min_h_0()
            .h(full)
            .px(px(SIDE))
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &FocusNext, window, cx| this.step(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &FocusPrevious, window, cx| this.step(false, window, cx)),
            )
            .child(scrollbar::scrollbar(
                "find-rows",
                self.smooth.handle(),
                smooth_scroll(&self.smooth, list),
            ));
        super::focus_trap(div().id("find-volumes"), &self.trap)
            .debug_selector(|| "find-volumes".into())
            .key_context("FindVolumes")
            .on_key_down(cx.listener(Self::key_down))
            .w(width)
            .max_h(tall)
            .flex()
            .flex_col()
            .gap(px(18.0))
            .py(px(SIDE))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .occlude()
            .child(Self::header(cx))
            .child(self.query_row(cx))
            .child(
                div()
                    .flex_none()
                    .px(px(SIDE))
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.md)
                    .children(status),
            )
            .when(count > 0, |d| d.child(body))
    }
}
