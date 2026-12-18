// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page of a work that is not in the user's lists, such as a search
//! hit: read-only, from the tracker's catalogue. Banner, cover, title,
//! format, season, counts, release status, the other titles and the
//! synopsis (plain text, as the tracker crate leaves it, cut short until
//! "Read more"), with the same back button as the work page. The header
//! is the work page's ([`work_header`]); under it come the tabs, the
//! side panel and each tab's sections ([`work_details`](super::work_details)).
//!
//! The sections are read only after the work's page arrived and only
//! while the page is shown; each is kept per work in memory, under the
//! session it was read with, so coming back to a work or a tab draws at
//! once.
//!
//! There is no "Add to list" here yet: the list editor only changes the
//! lists of works that already have an entry, and adding one is a write
//! this page should not make without its own review step.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use tracker::{
    Error, MediaDetails, MediaKind as RemoteKind, ReleaseStatus, sync::WorkKey as RemoteKey,
};

use super::{
    Back, BadgeOn, Navigate, cover, kind_badge,
    layout::{self, ContentBox, page_row},
    muted, primary_button, status_badge,
    work_details::{self as details, Load, Main, Part, Sections, Tab},
    work_header::{self, Header},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services,
        catalog::{Catalog, ReadTag},
        convert, covers,
    },
    theme::Theme,
};

/// Why a page could not be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The content policy hides it.
    Hidden,
    /// The tracker has no such work.
    NotFound,
    /// The tracker could not be reached, or asked to wait.
    Offline,
    /// No tracker, or one without work pages.
    Unavailable,
    /// Anything else.
    Other,
}

impl Failure {
    pub(super) fn of(e: &Error) -> Self {
        match e {
            Error::AdultHidden => Self::Hidden,
            Error::NotFound => Self::NotFound,
            Error::Unsupported(_) => Self::Unavailable,
            e if e.is_transient() => Self::Offline,
            _ => Self::Other,
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Hidden => "remote-work-hidden",
            Self::NotFound => "remote-work-not-found",
            Self::Offline => "remote-work-offline",
            Self::Unavailable => "remote-work-unavailable",
            Self::Other => "remote-work-failed",
        }
    }
}

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageState {
    /// Nothing open.
    Idle,
    /// Waiting for the tracker.
    Loading,
    /// The work.
    Ready(Box<MediaDetails>),
    /// It could not be shown.
    Failed(Failure),
}

/// The page.
pub struct RemoteWorkView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    key: Option<RemoteKey>,
    back_label: SharedString,
    state: PageState,
    /// The session's tag when the page was read: a page read under one
    /// policy or account is not shown under another.
    loaded: Option<ReadTag>,
    load: Option<Task<()>>,
    scroll: SmoothScrollHandle,
    /// The tab under the header.
    tab: Tab,
    /// Whether spoiler tags are shown.
    spoilers: bool,
    /// Whether the whole synopsis is shown.
    synopsis_open: bool,
    /// Episode or chapter rows drawn.
    rows: usize,
    /// Whether the page is on screen: sections are read only then.
    visible: bool,
    /// The sections read so far, per work, under [`Self::sections_tag`].
    sections: HashMap<RemoteKey, Sections>,
    /// The works in [`Self::sections`], most recently opened last.
    recent: VecDeque<RemoteKey>,
    /// The session the kept sections were read under.
    sections_tag: Option<ReadTag>,
    /// The section reads under way, for the open work.
    reads: Vec<Task<()>>,
    /// Now, for tests; the clock otherwise.
    now: Option<u64>,
}

/// Most works whose sections are kept.
const KEPT_WORKS: usize = 16;

impl EventEmitter<Back> for RemoteWorkView {}
impl EventEmitter<Navigate> for RemoteWorkView {}

impl RemoteWorkView {
    /// A page with nothing open.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        // An image arrived: redrawn only while on screen; shown again, the
        // page redraws anyway.
        cx.observe(&images, |this, _, cx| {
            if this.visible {
                cx.notify();
            }
        })
        .detach();
        // A sign-in, sign-out or another account may change what the page
        // may show: read it again under the new session.
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Status && this.key.is_some() && this.stale(cx) {
                this.load(cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            services,
            images,
            key: None,
            back_label: SharedString::default(),
            state: PageState::Idle,
            loaded: None,
            load: None,
            scroll: SmoothScrollHandle::new(),
            tab: Tab::Overview,
            spoilers: false,
            synopsis_open: false,
            rows: details::ROWS_STEP,
            visible: true,
            sections: HashMap::new(),
            recent: VecDeque::new(),
            sections_tag: None,
            reads: Vec::new(),
            now: None,
        }
    }

    /// Tells the page whether it is on screen. Hidden, it stops its
    /// section reads; shown again, it reads what it still lacks.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            self.ensure_sections(cx);
            cx.notify();
        } else {
            self.stop_reads();
        }
    }

    /// Drops the section reads under way; they are asked for again next
    /// time.
    fn stop_reads(&mut self) {
        self.reads.clear();
        for s in self.sections.values_mut() {
            s.forget_pending();
        }
    }

    /// The tab shown.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The sections of the open work, as read so far.
    #[must_use]
    pub fn sections(&self) -> Option<&Sections> {
        self.sections.get(self.key.as_ref()?)
    }

    /// Shows `tab`, reading what it needs.
    pub fn pick_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.rows = details::ROWS_STEP;
            self.ensure_sections(cx);
            cx.notify();
        }
    }

    /// Shows or hides the spoiler tags.
    pub fn toggle_spoilers(&mut self, cx: &mut Context<Self>) {
        self.spoilers = !self.spoilers;
        cx.notify();
    }

    /// Shows the whole synopsis, or cuts it short again.
    pub fn toggle_synopsis(&mut self, cx: &mut Context<Self>) {
        self.synopsis_open = !self.synopsis_open;
        cx.notify();
    }

    /// Draws more episode or chapter rows.
    pub fn more_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = self.rows.saturating_add(details::ROWS_STEP);
        cx.notify();
    }

    /// Reads a failed section again.
    pub fn retry(&mut self, part: Part, cx: &mut Context<Self>) {
        let Some(s) = self.key.and_then(|k| self.sections.get_mut(&k)) else {
            return;
        };
        match part {
            Part::Facts => s.facts = Load::Idle,
            Part::Episodes => s.episodes = Load::Idle,
            Part::Characters => s.characters.state = Load::Idle,
            Part::Staff => s.staff.state = Load::Idle,
        }
        match part {
            // A later page that failed: read it again.
            Part::Characters if !s.characters.items.is_empty() => self.more(part, cx),
            Part::Staff if !s.staff.items.is_empty() => self.more(part, cx),
            _ => self.ensure_sections(cx),
        }
        cx.notify();
    }

    /// Reads the next page of the characters or the staff.
    pub fn more(&mut self, part: Part, cx: &mut Context<Self>) {
        let Some(key) = self.key else { return };
        let Some(s) = self.sections.get(&key) else {
            return;
        };
        let list_page = |next: Option<u32>, empty: bool, loading: bool| {
            (!loading).then(|| next.or(empty.then_some(1))).flatten()
        };
        let page = match part {
            Part::Characters => list_page(
                s.characters.next,
                s.characters.items.is_empty(),
                s.characters.state == Load::Loading,
            ),
            Part::Staff => list_page(
                s.staff.next,
                s.staff.items.is_empty(),
                s.staff.state == Load::Loading,
            ),
            Part::Facts | Part::Episodes => None,
        };
        if let Some(page) = page {
            self.read_credits(key, part, page, cx);
            cx.notify();
        }
    }

    /// Now, in seconds since the Unix epoch.
    fn now(&self) -> u64 {
        self.now.unwrap_or_else(details::unix_now)
    }

    /// Sets the clock the page reads, for tests.
    #[cfg(test)]
    pub(crate) fn set_now(&mut self, now: u64) {
        self.now = Some(now);
    }

    /// The work's page arrived under `tag`: keeps the sections read
    /// under it, forgets those of another session, and reads the rest.
    fn details_ready(&mut self, tag: ReadTag, cx: &mut Context<Self>) {
        if self.sections_tag != Some(tag) {
            self.sections.clear();
            self.recent.clear();
            self.reads.clear();
            self.sections_tag = Some(tag);
        }
        self.ensure_sections(cx);
    }

    /// Starts the reads the open work's page lacks for what it shows.
    fn ensure_sections(&mut self, cx: &mut Context<Self>) {
        let PageState::Ready(d) = &self.state else {
            return;
        };
        let Some(key) = self.key else { return };
        if !self.visible || self.sections_tag.is_none() {
            return;
        }
        let anime = d.card.media.kind == RemoteKind::Anime;
        if !self.sections.contains_key(&key) {
            if self.recent.len() >= KEPT_WORKS
                && let Some(old) = self.recent.pop_front()
            {
                self.sections.remove(&old);
            }
            self.sections.insert(key, Sections::default());
        }
        self.recent.retain(|k| *k != key);
        self.recent.push_back(key);
        let Some(s) = self.sections.get(&key) else {
            return;
        };
        let facts = s.facts == Load::Idle;
        let characters = s.characters.state == Load::Idle && s.characters.items.is_empty();
        let staff = s.staff.state == Load::Idle && s.staff.items.is_empty();
        let episodes = anime && self.tab == Tab::Episodes && s.episodes == Load::Idle;
        if facts {
            self.read_part(
                key,
                move |c: &Catalog| c.facts_tagged(key),
                |s| s.facts = Load::Loading,
                |s, r| s.facts = r.map_or_else(Load::Failed, |f| Load::Ready(Arc::new(f))),
                cx,
            );
        }
        if characters {
            self.read_credits(key, Part::Characters, 1, cx);
        }
        if staff {
            self.read_credits(key, Part::Staff, 1, cx);
        }
        if episodes {
            self.read_part(
                key,
                move |c: &Catalog| c.episodes_tagged(key),
                |s| s.episodes = Load::Loading,
                |s, r| s.episodes = r.map_or_else(Load::Failed, |e| Load::Ready(Arc::new(e))),
                cx,
            );
        }
    }

    fn read_credits(&mut self, key: RemoteKey, part: Part, page: u32, cx: &mut Context<Self>) {
        let at = tracker::PageRequest {
            page,
            per_page: details::CREDITS_PER_PAGE,
        };
        if part == Part::Staff {
            self.read_part(
                key,
                move |c: &Catalog| c.staff_tagged(key, at),
                |s| s.staff.state = Load::Loading,
                |s, r| fill(&mut s.staff, r),
                cx,
            );
        } else {
            self.read_part(
                key,
                move |c: &Catalog| c.characters_tagged(key, at),
                |s| s.characters.state = Load::Loading,
                |s, r| fill(&mut s.characters, r),
                cx,
            );
        }
    }

    /// Runs `read` on the catalogue's runner and hands its answer to
    /// `apply`, if it was read under the session the kept sections were.
    fn read_part<T: Send + 'static>(
        &mut self,
        key: RemoteKey,
        read: impl FnOnce(&Catalog) -> (Result<T, Error>, ReadTag) + Send + 'static,
        mark: impl FnOnce(&mut Sections),
        apply: impl FnOnce(&mut Sections, Result<T, Failure>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        let Some(s) = self.sections.get_mut(&key) else {
            return;
        };
        mark(s);
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(read(&reader));
        }));
        self.reads.push(cx.spawn(async move |this, cx| {
            let got = rx.recv().await;
            let _ = this.update(cx, |this, cx| {
                let result = match got {
                    Ok((r, tag)) if Some(tag) == this.sections_tag => r.map_err(|e| {
                        tracing::info!("cannot read a section of the work's page: {e}");
                        Failure::of(&e)
                    }),
                    // Read under another session: not this page's to show.
                    Ok(_) => Err(Failure::Other),
                    Err(_) => {
                        tracing::warn!("a work page section read did not finish");
                        Err(Failure::Other)
                    }
                };
                if let Some(s) = this.sections.get_mut(&key) {
                    apply(s, result);
                    cx.notify();
                }
            });
        }));
    }

    /// Whether the page was read under another session than the one now.
    fn stale(&self, cx: &gpui::App) -> bool {
        let now = self.services.read(cx).catalog().map(|c| c.tag());
        now != self.loaded
    }

    /// Opens `key`, reading it from the tracker unless it is already
    /// shown. `back_label` names where the back button returns.
    pub fn open(&mut self, key: RemoteKey, back_label: SharedString, cx: &mut Context<Self>) {
        self.back_label = back_label;
        let loaded = matches!(self.state, PageState::Ready(_) | PageState::Loading);
        if self.key != Some(key) {
            self.stop_reads();
            self.tab = Tab::Overview;
            self.spoilers = false;
            self.synopsis_open = false;
            self.rows = details::ROWS_STEP;
        }
        if self.key != Some(key) || !loaded || self.stale(cx) {
            self.key = Some(key);
            self.load(cx);
        } else {
            self.ensure_sections(cx);
        }
        cx.notify();
    }

    /// What the page shows, for tests.
    #[must_use]
    pub fn state(&self) -> &PageState {
        &self.state
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key else { return };
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            self.state = PageState::Failed(Failure::Unavailable);
            return;
        };
        self.state = PageState::Loading;
        // What it is read under now; the read says what it used.
        self.loaded = Some(catalog.tag());
        // A blocking read: on the catalogue's own runner, not GPUI's pool.
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.details_tagged(key));
        }));
        self.load = Some(cx.spawn(async move |this, cx| {
            let Ok((result, tag)) = rx.recv().await else {
                // The read never ran or never answered (a thread that
                // could not start, a panic): a failure, read again on the
                // next open, not a page loading for good.
                let _ = this.update(cx, |this, cx| {
                    if this.key == Some(key) {
                        tracing::warn!("a work page read did not finish");
                        this.state = PageState::Failed(Failure::Other);
                        cx.notify();
                    }
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.key != Some(key) {
                    return;
                }
                this.loaded = Some(tag);
                this.state = match result {
                    Ok(details) => PageState::Ready(Box::new(details)),
                    Err(e) => {
                        tracing::info!("cannot read the work's page: {e}");
                        PageState::Failed(Failure::of(&e))
                    }
                };
                if matches!(this.state, PageState::Ready(_)) {
                    this.details_ready(tag, cx);
                }
                cx.notify();
            });
        }));
    }

    fn back_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let on_click = cx.listener(|_, _, _, cx| cx.emit(Back));
        work_header::back_button(
            "work-back",
            work_header::short_label(&self.back_label),
            &self.back_label,
            cx,
            on_click,
        )
        .into_any_element()
    }

    /// The line under the title: format, counts, season (or year) and
    /// status.
    fn meta(d: &MediaDetails, cx: &gpui::App) -> SharedString {
        let m = &d.card.media;
        let mut parts: Vec<String> = Vec::new();
        if let Some(f) = d.card.format {
            parts.push(cx.t(details::format_label(f)).to_string());
        }
        let count = |id: &str, n: u32| {
            let mut args = FluentArgs::new();
            args.set("count", n);
            cx.t_args(id, &args).to_string()
        };
        match m.kind {
            RemoteKind::Anime => parts.extend(m.episodes.map(|n| count("meta-episodes", n))),
            RemoteKind::Manga => {
                parts.extend(m.volumes.map(|n| count("meta-volumes", n)));
                parts.extend(m.chapters.map(|n| count("meta-chapters", n)));
            }
        }
        match (d.card.season, d.card.season_year) {
            (Some(season), Some(year)) => parts.push(
                super::discover::season_label(tracker::SeasonYear { season, year }, cx).to_string(),
            ),
            _ => parts.extend(m.start_year.map(|y| y.to_string())),
        }
        if let Some(status) = d.card.status {
            parts.push(cx.t(release_label(status)).to_string());
        }
        parts.join(" · ").into()
    }

    /// The page's frame in `cb`: the banner with the back button, the
    /// cover beside `info`, then the body: `main`'s sections in a column,
    /// and `side`, when there is one, as a panel beside them (under them
    /// in a narrow page box). Every state of the page uses it, so nothing
    /// jumps when the work arrives.
    fn frame(
        &self,
        cb: ContentBox,
        top: Top,
        main: Vec<AnyElement>,
        side: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Top {
            banner,
            cover,
            info,
            tabs,
        } = top;
        let theme = Theme::get(cx).clone();
        let header = Header::at(cb.width, &theme);
        let back = self.back_button(cx);
        let body = body(cb.width, main, side, cx);
        let content = div()
            .id("remote-work")
            .debug_selector(|| "remote-work".into())
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            .pt(theme.layout.page_top)
            .pb(theme.layout.page_bottom)
            .child(page_row(cb, work_header::banner_band(banner, back, cx)))
            .child(page_row(cb, work_header::top(header, cover, info, cx)))
            .children(tabs.map(|tabs| page_row(cb, tabs)))
            .child(page_row(cb, body));
        div()
            .size_full()
            .child(smooth_scroll(&self.scroll, content))
            .into_any_element()
    }

    /// The header's details while the work loads or when it failed: grey
    /// bars where the title and its line go, then `message`, if any.
    fn placeholder_info(message: Option<AnyElement>, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let h = theme.text.display;
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::skeleton_bar(px(160.0), px(14.0), cx))
            .child(work_header::skeleton_bar(px(420.0), h, cx))
            .child(work_header::skeleton_bar(px(260.0), px(14.0), cx))
            .children(message)
            .into_any_element()
    }

    fn cover_placeholder(cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        div()
            .size_full()
            .rounded(theme.radii.md)
            .bg(theme.colors.surface)
            .into_any_element()
    }

    fn message(failure: Failure, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let retry = (failure == Failure::Offline).then(|| {
            primary_button(
                "remote-work-retry",
                cx.t("remote-work-retry"),
                cx,
                cx.listener(|this, _, _, cx| {
                    this.load(cx);
                    cx.notify();
                }),
            )
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(theme.spacing.lg)
            .child(
                div()
                    .debug_selector(move || format!("remote-work-{failure:?}"))
                    .child(muted(cx.t(failure.message()), cx)),
            )
            .children(retry)
            .into_any_element()
    }

    /// The header's details: kind, format, counts and season; the title
    /// and the other titles; the list status; and the synopsis.
    fn info(
        &self,
        d: &MediaDetails,
        title: String,
        header: Header,
        long: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let tab = convert::remote_tab(d.card.media.kind);
        let others = other_titles(&d.card.media.title, &title);
        let status = match &d.list_entry {
            Some(e) => {
                let total = match d.card.media.kind {
                    RemoteKind::Anime => d.card.media.episodes,
                    RemoteKind::Manga => d.card.media.chapters,
                };
                let mut args = FluentArgs::new();
                args.set("count", e.progress.count);
                let progress = match total {
                    Some(total) => {
                        args.set("total", total);
                        cx.t_args("remote-work-progress-of", &args)
                    }
                    None => cx.t_args("remote-work-progress", &args),
                };
                status_badge(e.status, tab, BadgeOn::Surface, cx)
                    .debug_selector(|| "remote-work-status".into())
                    .child(format!("· {progress}"))
                    .into_any_element()
            }
            None => div()
                .debug_selector(|| "remote-work-not-listed".into())
                .h(px(24.0))
                .px(theme.spacing.sm)
                .flex()
                .items_center()
                .rounded(theme.radii.pill)
                .border_1()
                .border_color(c.border_strong)
                .text_size(theme.text.small)
                .font_weight(theme.weights.bold)
                .text_color(c.text_sub)
                .child(cx.t("remote-work-not-in-lists"))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::kind_line(
                kind_badge(tab, cx),
                Self::meta(d, cx),
                cx,
            ))
            .child(
                work_header::title(title.into(), header.title, cx)
                    .debug_selector(|| "remote-work-title".into()),
            )
            .when(!others.is_empty(), |el| {
                el.child(
                    div()
                        .debug_selector(|| "remote-work-other-titles".into())
                        .text_size(theme.text.caption)
                        .text_color(c.text_muted)
                        .child(others),
                )
            })
            .child(div().flex().child(status))
            .children(self.synopsis(d, long, cx))
            .into_any_element()
    }

    /// The synopsis, when the tracker has one: three lines until "Read
    /// more".
    /// `long` says whether it runs past those lines at the page's width.
    fn synopsis(&self, d: &MediaDetails, long: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::get(cx).clone();
        let text = d.synopsis.clone()?;
        let open = self.synopsis_open;
        let toggle = long.then(|| {
            let c = theme.colors;
            let label = cx.t(if open {
                "remote-work-read-less"
            } else {
                "remote-work-read-more"
            });
            let el = div()
                .id("remote-work-read-more")
                .debug_selector(|| "remote-work-read-more".into())
                .flex_none()
                .text_size(theme.text.caption)
                .font_weight(theme.weights.semibold)
                .text_color(c.accent_hover)
                .cursor_pointer()
                .hover(move |s| s.text_color(c.text))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_synopsis(cx)));
            super::focusable(el, &theme).child(label)
        });
        Some(
            div()
                .debug_selector(|| "remote-work-synopsis".into())
                .mt(px(6.0))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(4.0))
                .child(
                    div()
                        .debug_selector(|| "remote-work-synopsis-text".into())
                        .w_full()
                        .max_w(px(SYNOPSIS_MAX))
                        .text_size(theme.text.body)
                        .line_height(gpui::relative(theme.line.base))
                        .text_color(theme.colors.text_sub)
                        .when(long && !open, |d| {
                            d.line_clamp(SYNOPSIS_LINES).text_ellipsis()
                        })
                        .child(text),
                )
                .children(toggle)
                .into_any_element(),
        )
    }

    /// The page for `d` in `cb`.
    fn ready(
        &self,
        cb: ContentBox,
        d: &MediaDetails,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let header = Header::at(cb.width, &theme);
        let title = d.card.media.title.preferred().unwrap_or("?").to_owned();
        let cover_url = covers::best(&d.card.cover);
        let banner = banner_art(&title, d, &self.images, cx);
        let cover_art = cover::art(
            &title,
            source(cover_url.as_ref()),
            &self.images,
            true,
            theme.radii.md,
            cx,
        );
        let long = d.synopsis.as_deref().is_some_and(|text| {
            synopsis_lines(text, synopsis_width(cb.width, header), window, &theme) > SYNOPSIS_LINES
        });
        let info = self.info(d, title, header, long, cx);
        let tabs = details::tabs(self.tab, d.card.media.kind, cx);
        let none = Sections::default();
        let sections = self
            .key
            .and_then(|k| self.sections.get(&k))
            .unwrap_or(&none);
        let m = Main {
            details: d,
            sections,
            width: details::main_width(cb.width, &theme),
            now: self.now(),
            rows: self.rows,
            images: &self.images,
        };
        let main: Vec<AnyElement> = match self.tab {
            Tab::Overview => details::overview(&m, cx),
            Tab::Episodes => vec![details::episodes_tab(&m, cx)],
            tab @ (Tab::Characters | Tab::Staff) => vec![details::credits_tab(&m, tab, cx)],
        };
        let side = details::side_panel(d, sections, self.spoilers, cx);
        self.frame(
            cb,
            Top {
                banner,
                cover: cover_art,
                info,
                tabs: Some(tabs),
            },
            main,
            Some(side),
            cx,
        )
    }
    /// The page laid out in `area`, the width the screen really has.
    fn page(&self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        match &self.state {
            PageState::Ready(d) => self.ready(cb, d, window, cx),
            PageState::Failed(f) => {
                let message = Self::message(*f, cx);
                let info = Self::placeholder_info(Some(message), cx);
                let cover = Self::cover_placeholder(cx);
                self.frame(
                    cb,
                    Top {
                        banner: div().into_any_element(),
                        cover,
                        info,
                        tabs: None,
                    },
                    Vec::new(),
                    None,
                    cx,
                )
            }
            PageState::Idle | PageState::Loading => {
                let loading = div()
                    .debug_selector(|| "remote-work-loading".into())
                    .child(muted(cx.t("remote-work-loading"), cx))
                    .into_any_element();
                let info = Self::placeholder_info(Some(loading), cx);
                let cover = Self::cover_placeholder(cx);
                self.frame(
                    cb,
                    Top {
                        banner: div().into_any_element(),
                        cover,
                        info,
                        tabs: None,
                    },
                    Vec::new(),
                    None,
                    cx,
                )
            }
        }
    }
}

/// What the header shows: the banner's art, the cover and the details.
struct Top {
    banner: AnyElement,
    cover: AnyElement,
    info: AnyElement,
    /// The tabs row, once the work is shown.
    tabs: Option<AnyElement>,
}

/// The side panel's width, when the page has one beside its sections.
pub(super) const SIDE_PANEL: f32 = 260.0;

/// The narrowest page box that keeps the side panel beside the sections.
pub(super) const SIDE_BESIDE_FROM: f32 = 900.0;

/// Widest a synopsis runs (`max-width: 760px`).
const SYNOPSIS_MAX: f32 = 760.0;

/// Lines of the synopsis shown until "Read more".
const SYNOPSIS_LINES: usize = 3;

/// How wide the synopsis runs in a page box `width` wide: the details'
/// column, at most [`SYNOPSIS_MAX`].
fn synopsis_width(width: Pixels, header: Header) -> Pixels {
    let column = if header.stacked {
        width
    } else {
        (width - header.cover - px(work_header::COVER_GAP)).min(px(work_header::INFO_MAX))
    };
    column.min(px(SYNOPSIS_MAX)).max(px(0.0))
}

/// The lines `text` takes wrapped at `width` in the synopsis' type.
fn synopsis_lines(text: &str, width: Pixels, window: &Window, theme: &Theme) -> usize {
    let run = gpui::TextRun {
        len: text.len(),
        font: gpui::font(theme.font_family.clone()),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_text(
            SharedString::from(text.to_owned()),
            theme.text.body,
            &[run],
            Some(width),
            None,
        )
        .map_or(usize::MAX, |lines| {
            lines.iter().map(|l| l.wrap_boundaries().len() + 1).sum()
        })
}

/// The titles that are not `shown`, native first: "凧の季節 · Tako no
/// Kisetsu".
fn other_titles(t: &tracker::Title, shown: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for s in [
        t.native.as_deref(),
        t.romaji.as_deref(),
        t.english.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if s != shown && !out.contains(&s) {
            out.push(s);
        }
    }
    out.join(" · ")
}

/// Adds a page of credits to `list`, or notes why it failed.
fn fill<T>(list: &mut details::Paged<T>, r: Result<tracker::Credits<T>, Failure>) {
    match r {
        Ok(c) => {
            list.items.extend(c.page.items);
            list.total = c.total.or(list.total);
            list.next = c.page.has_next.then(|| c.page.page.saturating_add(1));
            list.state = Load::Ready(());
        }
        Err(f) => list.state = Load::Failed(f),
    }
}

/// The page's body in a page box `width` wide: `main`'s sections in a
/// column, and `side`, when there is one, as a panel on their left, as
/// the prototype's facts panel; below [`SIDE_BESIDE_FROM`] it goes under
/// them, so the sections come first.
fn body(width: Pixels, main: Vec<AnyElement>, side: Option<AnyElement>, cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    let beside = width >= px(SIDE_BESIDE_FROM);
    let gap = theme.layout.section_gap;
    let main = div()
        .debug_selector(|| "remote-work-main".into())
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(gap)
        .children(main);
    let side = side.map(|side| {
        div()
            .debug_selector(|| "remote-work-side".into())
            .flex_none()
            .when(beside, |d| d.w(px(SIDE_PANEL)))
            .child(side)
    });
    let row = div()
        .debug_selector(|| "remote-work-body".into())
        .mt(gap)
        .flex()
        .gap(gap);
    if beside {
        row.children(side).child(main)
    } else {
        row.flex_col().child(main).children(side)
    }
}

/// The banner of a work's page, filling its parent: the tracker's banner,
/// else its cover as a blurred backdrop when there is no banner or it
/// does not load, else generated art. See [`cover::banner_wash`].
pub(super) fn banner_art<V: 'static>(
    title: &str,
    d: &MediaDetails,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> gpui::AnyElement {
    let cover_url = covers::best(&d.card.cover);
    let covers: Vec<cover::Art<'_>> = cover_url.iter().map(cover::Art::Remote).collect();
    // The page draws its own cover beside the banner: the wash alone.
    // Rounded as the band it fills.
    let radius = work_header::banner_radius(Theme::get(cx));
    cover::banner_wash(title, d.banner.as_ref(), &covers, images, radius, cx).art
}

fn source(url: Option<&tracker::ImageUrl>) -> cover::Art<'_> {
    url.map_or(cover::Art::Generated, cover::Art::Remote)
}

/// The label of a release status.
pub(super) fn release_label(status: ReleaseStatus) -> &'static str {
    match status {
        ReleaseStatus::Finished => "release-finished",
        ReleaseStatus::Releasing => "release-releasing",
        ReleaseStatus::NotYetReleased => "release-upcoming",
        ReleaseStatus::Cancelled => "release-cancelled",
        ReleaseStatus::Hiatus => "release-hiatus",
    }
}

impl Render for RemoteWorkView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Laid out in the width the screen really has: the window less the
        // sidebar and any docked reader.
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.page(size.width, window, cx))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{AppContext as _, TestAppContext};
    use tracker::MediaKind;

    use super::*;
    use crate::services::{
        catalog::{
            Catalog, Job, Runner, inline_runner,
            tests::{catalog, session},
        },
        fake_catalog::{self, CatalogFake},
        session::SharedSession,
        sync::SyncStatus,
        worker::Event,
    };

    fn page(fake: &Arc<CatalogFake>, cx: &mut TestAppContext) -> Entity<RemoteWorkView> {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let c = catalog(fake, Some(session(None)));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        cx.new(|cx| RemoteWorkView::new(services, images, cx))
    }

    /// A page over a catalogue whose session the test changes, running
    /// reads on `runner`.
    fn page_in(
        fake: &Arc<CatalogFake>,
        shared: &SharedSession,
        runner: Runner,
        cx: &mut TestAppContext,
    ) -> (Entity<RemoteWorkView>, Entity<Services>) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let c = Arc::new(Catalog::new(
            fake.clone(),
            shared.clone(),
            runner,
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        (cx.new(|cx| RemoteWorkView::new(s, images, cx)), services)
    }

    #[gpui::test]
    fn a_page_read_under_one_session_is_read_again_under_another(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 9, "Night Garden", true);
        let shared = SharedSession::default();
        shared.set(Some(session(Some(true))));
        let (view, services) = page_in(&fake, &shared, inline_runner(), cx);
        assert!(matches!(open(&view, key, cx), PageState::Ready(_)));
        // Signed out: the status change makes the page read again.
        shared.set(None);
        services.update(cx, |s, cx| {
            s.apply(Event::Status(SyncStatus::default()), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Failed(Failure::Hidden)
        );
        assert_eq!(fake.count("details"), 2);
        // Signed in again: opening it reads it again.
        shared.set(Some(session(Some(true))));
        assert!(matches!(open(&view, key, cx), PageState::Ready(_)));
        assert_eq!(fake.count("details"), 3);
        // Opening it again under the same session does not ask again...
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(fake.count("details"), 3);
        // ...but under another one it does, even before a status change.
        shared.set(None);
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Hidden));
        assert_eq!(fake.count("details"), 4);
    }

    #[gpui::test]
    fn the_page_reads_on_the_catalogue_runner(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let jobs: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
        let q = jobs.clone();
        let runner: Runner = Arc::new(move |job| q.lock().unwrap().push(job));
        let (view, _) = page_in(&fake, &SharedSession::default(), runner, cx);
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        cx.run_until_parked();
        assert_eq!(fake.count("details"), 0, "not on GPUI's pool");
        let queued = std::mem::take(&mut *jobs.lock().unwrap());
        assert_eq!(queued.len(), 1);
        for job in queued {
            job();
        }
        cx.run_until_parked();
        assert!(matches!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Ready(_)
        ));
    }

    #[gpui::test]
    fn a_read_the_runner_drops_ends_as_a_failure(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let runner: Runner = Arc::new(drop);
        let (view, _) = page_in(&fake, &SharedSession::default(), runner, cx);
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Other));
    }

    fn open(view: &Entity<RemoteWorkView>, key: RemoteKey, cx: &mut TestAppContext) -> PageState {
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Loading
        );
        cx.run_until_parked();
        view.read_with(cx, |v, _| v.state().clone())
    }

    #[gpui::test]
    fn the_page_shows_what_the_tracker_says(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Manga, 8, "Ember Library", false);
        let view = page(&fake, cx);
        let PageState::Ready(d) = open(&view, key, cx) else {
            panic!("not shown");
        };
        assert_eq!(d.card.media.title.preferred(), Some("Ember Library"));
        assert_eq!(d.synopsis.as_deref(), Some("The story of Ember Library."));
        let meta = cx.update(|cx| RemoteWorkView::meta(&d, cx));
        assert_eq!(meta, "40 chapters · 2031 · Releasing");
        // Opening it again does not ask again.
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(fake.count("details"), 1);
    }

    #[gpui::test]
    fn an_adult_work_is_hidden_with_a_neutral_message(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 9, "Night Garden", true);
        let view = page(&fake, cx);
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Hidden));
        let text = cx.update(|cx| cx.t(Failure::Hidden.message()).to_string());
        assert!(!text.to_lowercase().contains("adult"), "{text}");
    }

    #[gpui::test]
    fn errors_say_what_happened_and_offline_can_be_retried(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let view = page(&fake, cx);
        let missing = RemoteKey {
            kind: MediaKind::Anime,
            id: tracker::RemoteId(404),
        };
        assert_eq!(
            open(&view, missing, cx),
            PageState::Failed(Failure::NotFound)
        );
        fake.fail_next(Error::Transport("offline".into()));
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Offline));
        // Opening the same work again tries again.
        assert!(matches!(open(&view, key, cx), PageState::Ready(_)));
    }

    #[gpui::test]
    fn without_a_tracker_the_page_says_so(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let view = cx.new(|cx| RemoteWorkView::new(services, images, cx));
        let key = RemoteKey {
            kind: MediaKind::Anime,
            id: tracker::RemoteId(1),
        };
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Failed(Failure::Unavailable)
        );
    }

    #[gpui::test]
    fn the_wheel_scrolls_the_page_smoothly(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Manga, 8, "Ember Library", false);
        let services = cx.new(|_| Services::detached());
        let c = catalog(&fake, Some(session(None)));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| RemoteWorkView::new(services, images, cx));
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        cx.run_until_parked();
        // A synopsis longer than the window.
        view.update(cx, |v, cx| {
            let PageState::Ready(d) = &mut v.state else {
                panic!("not shown");
            };
            d.synopsis = Some("A long synopsis. ".repeat(600));
            v.synopsis_open = true;
            cx.notify();
        });
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        crate::scroll::testing::assert_wheel_is_eased(
            cx,
            &scroll,
            gpui::point(px(400.0), px(300.0)),
        );
    }

    /// Fails the banner, and serves a cover for anything else.
    struct NoBanner(std::sync::Mutex<Vec<tracker::ImageUrl>>);

    impl crate::services::covers::CoverFetch for NoBanner {
        fn fetch(&self, url: &tracker::ImageUrl) -> Result<Vec<u8>, String> {
            self.0.lock().unwrap().push(url.clone());
            if url.path().contains("banner") {
                Err("the image server answered 404".into())
            } else {
                Ok(crate::images::decode::tests::png(60, 90))
            }
        }
    }

    struct Probe;

    #[gpui::test]
    fn a_banner_that_fails_to_download_gives_way_to_the_cover(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 3, "Kite Season", false);
        let view = page(&fake, cx);
        let PageState::Ready(mut d) = open(&view, key, cx) else {
            panic!("not shown");
        };
        let banner = tracker::ImageUrl::parse(
            &format!("https://{}/banner/3.png", fake_catalog::IMAGE_HOST),
            &[fake_catalog::IMAGE_HOST],
        )
        .unwrap();
        d.banner = Some(banner.clone());
        let fetch = Arc::new(NoBanner(std::sync::Mutex::default()));
        let global: Arc<dyn crate::services::covers::CoverFetch> = fetch.clone();
        cx.update(|cx| cx.set_global(crate::services::covers::Covers::with(global)));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let probe = cx.new(|_| Probe);
        // Only the banner is drawn: the banner fails, then the cover loads.
        for _ in 0..3 {
            probe.update(cx, |_, cx| {
                banner_art("Kite Season", &d, &images, cx);
            });
            cx.run_until_parked();
        }
        let asked = fetch.0.lock().unwrap().clone();
        assert_eq!(asked[0], banner, "the banner first");
        assert!(
            asked
                .iter()
                .any(|u| Some(u) == covers::best(&d.card.cover).as_ref()),
            "{asked:?}"
        );
        assert!(
            images.read_with(cx, |c, _| c.used_bytes()) > 0,
            "the cover is drawn"
        );
    }

    /// A page over a fake catalogue beside a sidebar, in a window `w` ×
    /// `h`, its work open (or loading, without `run`). Returns the
    /// screen's edges.
    fn framed(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
        run: bool,
    ) -> (
        Entity<RemoteWorkView>,
        gpui::Pixels,
        gpui::Pixels,
        &mut gpui::VisualTestContext,
    ) {
        use crate::ui::layout::testing::Beside;
        crate::ui::library::tests::init(cx);
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Manga, 8, "Ember Library", false);
        let services = cx.new(|_| Services::detached());
        let runner: Runner = if run {
            inline_runner()
        } else {
            // Held, never run: the page stays loading.
            let held: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
            Arc::new(move |job| held.lock().unwrap().push(job))
        };
        let c = Arc::new(Catalog::new(
            fake.clone(),
            SharedSession::default(),
            runner,
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let view = cx.new(|cx| RemoteWorkView::new(services, images, cx));
        let theme = Theme::shelf_dark("sans-serif".into());
        let left = crate::ui::sidebar::width_at(px(w), &theme);
        let screen = view.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Beside {
            left,
            right: px(0.0),
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(w), px(h)));
        view.update(cx, |v, cx| v.open(key, "Discover".into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (view, left, px(w), cx)
    }

    fn inside(
        cx: &mut gpui::VisualTestContext,
        outer: gpui::Bounds<Pixels>,
        selectors: &[&'static str],
    ) {
        for &selector in selectors {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"));
            assert!(
                b.left() >= outer.left() - px(0.5) && b.right() <= outer.right() + px(0.5),
                "{selector}: {b:?} outside {outer:?}"
            );
        }
    }

    #[gpui::test]
    fn on_a_wide_window_the_page_is_centred_in_the_content_box(cx: &mut TestAppContext) {
        let (view, left, right, cx) = framed(cx, 2560.0, 1440.0, true);
        // A synopsis long enough to run past its cap.
        view.update(cx, |v, cx| {
            if let PageState::Ready(d) = &mut v.state {
                d.synopsis = Some("A long synopsis. ".repeat(80));
            }
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let banner = cx.debug_bounds("work-banner").expect("the banner");
        assert!(
            (banner.size.width - px(1500.0)).abs() < px(1.0),
            "{banner:?}"
        );
        let margins = (banner.left() - left, right - banner.right());
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
        inside(
            cx,
            banner,
            &[
                "work-top",
                "work-info",
                "remote-work-body",
                "remote-work-synopsis",
            ],
        );
        let text = cx.debug_bounds("remote-work-synopsis-text").expect("drawn");
        assert!(
            (text.size.width - px(SYNOPSIS_MAX)).abs() <= px(0.5),
            "{text:?}"
        );
    }

    /// Sets the shown work's synopsis and draws the page again.
    fn set_synopsis(view: &Entity<RemoteWorkView>, text: &str, cx: &mut gpui::VisualTestContext) {
        view.update(cx, |v, cx| {
            if let PageState::Ready(d) = &mut v.state {
                d.synopsis = Some(text.to_owned());
            }
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// The longest run of words that wraps to `lines` lines at `width`.
    fn words_for(lines: usize, width: Pixels, cx: &mut gpui::VisualTestContext) -> String {
        cx.update(|window, cx| {
            let theme = Theme::get(cx).clone();
            let mut n = 1;
            while synopsis_lines(&"kite ".repeat(n + 1), width, window, &theme) <= lines {
                n += 1;
            }
            "kite ".repeat(n)
        })
    }

    #[gpui::test]
    fn read_more_shows_only_when_the_synopsis_runs_past_three_lines(cx: &mut TestAppContext) {
        let (view, _, _, cx) = framed(cx, 2560.0, 1440.0, true);
        assert!(
            cx.debug_bounds("remote-work-read-more").is_none(),
            "one line"
        );
        // Three full lines at 760 px: no more to read, however many
        // characters that is.
        let three = words_for(3, px(SYNOPSIS_MAX), cx);
        assert!(three.chars().count() > 240, "longer than a fixed count");
        set_synopsis(&view, &three, cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_none());
        let text = cx.debug_bounds("remote-work-synopsis-text").expect("drawn");
        assert!((text.size.width - px(SYNOPSIS_MAX)).abs() <= px(0.5));
        // A word more runs to a fourth line.
        set_synopsis(&view, &format!("{three}kite"), cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_some());
    }

    #[gpui::test]
    fn a_narrow_page_cuts_short_what_fits_a_wide_one(cx: &mut TestAppContext) {
        let (view, _, _, cx) = framed(cx, 880.0, 600.0, true);
        let three = words_for(3, px(SYNOPSIS_MAX), cx);
        set_synopsis(&view, &three, cx);
        let text = cx.debug_bounds("remote-work-synopsis-text").expect("drawn");
        assert!(text.size.width < px(SYNOPSIS_MAX), "{text:?}");
        assert!(cx.debug_bounds("remote-work-read-more").is_some());
        // Measured at the width it is really drawn.
        let fits = words_for(3, text.size.width, cx);
        set_synopsis(&view, &fits, cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_none());
        set_synopsis(&view, &format!("{fits}kite"), cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_some());
    }

    #[gpui::test]
    fn at_the_minimum_window_nothing_runs_past_the_screen(cx: &mut TestAppContext) {
        let (_, left, right, cx) = framed(cx, 880.0, 600.0, true);
        let banner = cx.debug_bounds("work-banner").expect("the banner");
        assert!(
            banner.left() >= left && banner.right() <= right,
            "{banner:?}"
        );
        inside(
            cx,
            banner,
            &[
                "work-top",
                "work-cover",
                "work-info",
                "remote-work-title",
                "remote-work-body",
                "work-back",
            ],
        );
    }

    #[gpui::test]
    fn while_loading_the_frame_is_already_in_place(cx: &mut TestAppContext) {
        let (_, _, _, cx) = framed(cx, 1280.0, 800.0, false);
        assert!(cx.debug_bounds("remote-work-loading").is_some());
        let back = cx.debug_bounds("work-back").expect("the way back");
        let banner = cx.debug_bounds("work-banner").expect("the banner's place");
        assert!(banner.contains(&back.origin), "{back:?} {banner:?}");
    }

    /// The body alone, `width` wide, with a section and a side panel.
    struct BodyProbe(Pixels);

    impl Render for BodyProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let section = div().h(px(400.0)).child("A section").into_any_element();
            let side = div().h(px(200.0)).child("Facts").into_any_element();
            div()
                .w(self.0)
                .child(body(self.0, vec![section], Some(side), cx))
        }
    }

    fn body_at(
        width: f32,
        cx: &mut TestAppContext,
    ) -> (gpui::Bounds<Pixels>, gpui::Bounds<Pixels>) {
        crate::ui::library::tests::init(cx);
        let (_, cx) = cx.add_window_view(move |_, _| BodyProbe(px(width)));
        cx.simulate_resize(gpui::size(px(width + 100.0), px(1200.0)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (
            cx.debug_bounds("remote-work-main").expect("the sections"),
            cx.debug_bounds("remote-work-side").expect("the side panel"),
        )
    }

    #[gpui::test]
    fn the_side_panel_sits_left_of_the_sections_in_a_wide_box(cx: &mut TestAppContext) {
        let (main, side) = body_at(1200.0, cx);
        assert_eq!(side.size.width, px(SIDE_PANEL));
        assert!(side.right() <= main.left(), "{side:?} {main:?}");
        assert_eq!(side.top(), main.top());
    }

    #[gpui::test]
    fn below_900_px_the_side_panel_goes_under_the_sections(cx: &mut TestAppContext) {
        let (main, side) = body_at(800.0, cx);
        assert!(side.top() >= main.bottom(), "{side:?} {main:?}");
        assert!(side.right() <= px(800.0) + px(0.5));
    }
}
