// SPDX-FileCopyrightText: 2026 The Teno contributors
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
//! hands it on ([`FindEvent::Pick`]); choosing its files comes next.
//!
//! Every feed call runs off the UI thread ([`crate::feeds::find::run`]);
//! the panel is redrawn only when something arrives. Closing it, or
//! leaving the page, drops the search: what it still finds is not used.

#[cfg(test)]
mod tests;

use std::{
    collections::HashSet,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use domain::ids::WorkId;
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Task, Window, div, prelude::FluentBuilder as _, px,
};
use parser::{
    manga::{Kind, NumberRange},
    matching::{Coverage, Holdings, Ownership, Unit},
};
use storage::Store;
use tracker::secret::Unavailable;

use super::{
    ButtonKind, action_button, button,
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
        KeyError,
        find::{self, FeedFailure, FeedState, Found, Group, Picked, Results},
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

/// A search under way. Dropping it stops what it would still report.
struct Running {
    cancel: Arc<AtomicBool>,
    _search: Task<()>,
    _apply: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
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
    running: Option<Running>,
    holdings_task: Option<Task<()>>,
    scroll: SmoothScrollHandle,
    trap: FocusHandle,
    /// Frames drawn, for tests.
    frames: usize,
}

impl EventEmitter<FindEvent> for FindVolumes {}

impl FindVolumes {
    /// The panel for `request`, searching at once. `store` gives what the
    /// library has of the work.
    pub fn new(
        request: OpenFindVolumes,
        service: FeedsService,
        store: Option<Store>,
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
        cx.subscribe(&query, |this, _, event, cx| {
            if *event == FieldEvent::Submit {
                this.search(cx);
            }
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
            running: None,
            holdings_task: None,
            scroll: SmoothScrollHandle::new(),
            trap,
            frames: 0,
        };
        this.load_holdings(store, cx);
        this.search(cx);
        this
    }

    /// Reads what the library has of the work, off the UI thread.
    fn load_holdings(&mut self, store: Option<Store>, cx: &mut Context<Self>) {
        let (Some(store), Some(work)) = (store, self.request.local) else {
            return;
        };
        let read = cx.background_spawn(async move { find::holdings(&store, work) });
        self.holdings_task = Some(cx.spawn(async move |this, cx| {
            let have = read.await;
            let _ = this.update(cx, |this, cx| {
                match have {
                    Ok(have) => this.have = have,
                    Err(e) => tracing::warn!("cannot read what the library has: {e}"),
                }
                this.groups = None;
                cx.notify();
            });
        }));
    }

    /// Searches the feeds for the query as typed, dropping a search
    /// still under way.
    pub fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).text().trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.running = None;
        self.results = Results::default();
        self.expanded.clear();
        self.groups = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = async_channel::unbounded();
        let service = self.service.clone();
        let titles = self.request.titles.clone();
        let stop = cancel.clone();
        let search = cx.background_spawn(async move {
            let work = find::work(&titles);
            find::run(&service, &query, &work, &stop, |update| {
                let _ = tx.send_blocking(update);
            });
        });
        let apply = cx.spawn(async move |this, cx| {
            while let Ok(update) = rx.recv().await {
                let applied = this.update(cx, |this, cx| {
                    this.results.apply(update);
                    this.groups = None;
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        self.running = Some(Running {
            cancel,
            _search: search,
            _apply: apply,
        });
        cx.notify();
    }

    /// Stops the search under way, as leaving the page does.
    pub fn stop(&mut self) {
        self.running = None;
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
            self.groups = None;
            cx.notify();
        }
    }

    /// Opens or folds the group covering `coverage`.
    pub fn toggle(&mut self, coverage: Coverage, cx: &mut Context<Self>) {
        if !self.expanded.remove(&coverage) {
            self.expanded.insert(coverage);
        }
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

    /// The groups as drawn.
    pub fn groups(&mut self) -> Rc<Vec<Group>> {
        if let Some(g) = &self.groups {
            return Rc::clone(g);
        }
        let g = Rc::new(self.results.groups(self.with_weak, &self.have));
        self.groups = Some(Rc::clone(&g));
        g
    }

    fn header(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .flex_none()
            .px(px(22.0))
            .flex()
            .items_start()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .debug_selector(|| "find-title".into())
                            .text_size(theme.text.title)
                            .font_weight(theme.weights.bold)
                            .child(cx.t("find-title")),
                    )
                    .child(
                        div()
                            .text_size(theme.text.caption)
                            .text_color(c.text_muted)
                            .truncate()
                            .child(SharedString::from(self.request.title.clone())),
                    ),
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
            .px(px(22.0))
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
        let theme = Theme::get(cx);
        let c = theme.colors;
        let Some(rows) = &self.results.feeds else {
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

    fn group(
        &self,
        gi: usize,
        group: &Group,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let best = group.best();
        let open = self.expanded.contains(&group.coverage);
        let coverage = group.coverage;
        let head = group_head(gi, group, cx);
        let found = &self.results.found[best];
        let me = cx.entity().downgrade();
        let more = group.items.len() > 1;
        let summary = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(head)
                    .child(facts(found, now, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .when(more, |d| {
                        let mut a = FluentArgs::new();
                        a.set("count", group.items.len());
                        d.child(
                            super::chip_with(
                                ("find-expand", gi),
                                format!("find-expand-{gi}"),
                                cx.t_args("find-releases", &a),
                                open,
                                cx,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(coverage, cx))),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(move || format!("find-pick-{gi}"))
                            .child(button(
                                ("find-pick", gi),
                                cx.t("find-pick"),
                                false,
                                cx,
                                move |_, _, cx| {
                                    let _ = me.update(cx, |this, cx| this.pick(best, cx));
                                },
                            )),
                    ),
            );
        let items = open.then(|| {
            group
                .items
                .iter()
                .enumerate()
                .map(|(ii, &index)| self.item(gi, ii, index, now, cx))
                .collect::<Vec<_>>()
        });
        div()
            .debug_selector(move || format!("find-group-{gi}"))
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .p(theme.spacing.md)
            .rounded(theme.radii.lg)
            .bg(c.surface_raised)
            .child(summary)
            .when_some(items, |d, items| {
                d.child(
                    div()
                        .debug_selector(move || format!("find-items-{gi}"))
                        .flex()
                        .flex_col()
                        .border_t_1()
                        .border_color(c.border)
                        .children(items),
                )
            })
            .into_any_element()
    }

    /// One release of an open group: its title as the feed gave it, its
    /// facts and its pick.
    fn item(
        &self,
        gi: usize,
        ii: usize,
        index: usize,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let found = &self.results.found[index];
        let me = cx.entity().downgrade();
        div()
            .debug_selector(move || format!("find-item-{gi}-{ii}"))
            .pt(theme.spacing.sm)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(theme.text.caption)
                            .text_color(c.text)
                            .truncate()
                            .child(SharedString::from(found.release.item.title.clone())),
                    )
                    .child(facts(found, now, cx)),
            )
            .child(button(
                ("find-pick-item", gi * 10_000 + ii),
                cx.t("find-pick"),
                false,
                cx,
                move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.pick(index, cx));
                },
            ))
            .into_any_element()
    }

    /// Under the feeds: the groups, or the line that says why there are
    /// none.
    fn body(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
        let mut out: Vec<AnyElement> = vec![
            div()
                .debug_selector(|| "find-feeds".into())
                .flex()
                .flex_col()
                .gap(theme.spacing.xs)
                .children(self.feed_rows(cx))
                .into_any_element(),
        ];
        out.extend(self.weak_toggle(cx));
        let groups = self.groups();
        if groups.is_empty() {
            if !self.results.running() {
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
            return out;
        }
        let now = SystemTime::now();
        out.extend(
            groups
                .iter()
                .enumerate()
                .map(|(gi, g)| self.group(gi, g, now, cx)),
        );
        out
    }
}

/// A group's first line: what it covers, what the library has of it, and
/// its kind when it is not a regular release.
fn group_head(gi: usize, group: &Group, cx: &App) -> gpui::Div {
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
    match group.coverage.kind {
        Kind::Regular => head,
        Kind::Extra => head.child(tag(cx.t("find-kind-extra"), c.text_sub, cx)),
        Kind::Special => head.child(tag(cx.t("find-kind-special"), c.text_sub, cx)),
    }
}

/// The facts of a release: size, seeders and peers when the feed gives
/// them, age and feed.
fn facts(found: &Found, now: SystemTime, cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    let item = &found.release.item;
    let mut parts: Vec<String> = Vec::new();
    if let Some(size) = item.size {
        parts.push(find::size_text(size));
    }
    match (item.seeders, item.leechers) {
        (Some(s), Some(l)) => parts.push(format!("↑ {s}  ↓ {l}")),
        (Some(s), None) => parts.push(format!("↑ {s}")),
        (None, Some(l)) => parts.push(format!("↓ {l}")),
        (None, None) => {}
    }
    if let Some(at) = item.published {
        parts.push(super::activity::ago(SystemTime::from(at), now, cx).to_string());
    }
    div()
        .text_size(theme.text.small)
        .text_color(theme.colors.text_muted)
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
fn failure_text(why: &FeedFailure, cx: &App) -> SharedString {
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
        let body = self.body(cx);
        let scroller = smooth_scroll(
            &self.scroll,
            div()
                .id("find-body")
                .debug_selector(|| "find-body".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(self.scroll.handle())
                .px(px(22.0))
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .children(body),
        );
        super::focus_trap(div().id("find-volumes"), &self.trap)
            .debug_selector(|| "find-volumes".into())
            .key_context("FindVolumes")
            .on_key_down(cx.listener(Self::key_down))
            .w(width)
            .max_h(tall)
            .flex()
            .flex_col()
            .gap(px(18.0))
            .py(px(22.0))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .occlude()
            .child(self.header(cx))
            .child(self.query_row(cx))
            .child(scrollbar::scrollbar(
                "find-body",
                self.scroll.handle(),
                scroller,
            ))
    }
}
