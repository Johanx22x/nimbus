// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Discover screen, as the approved prototype draws it: the media
//! switch (anime first), the tracker's ready-made lists, genre chips, and
//! a cover grid that loads more as it scrolls. A work in the user's
//! library carries an "In your list" marker and opens where Home opens
//! it; any other opens its read-only tracker page.
//!
//! The lists and their pages live in [`Discover`]
//! (`crate::services::discover`). Reads run on the catalogue's runner
//! through the [`Catalog`](crate::services::catalog::Catalog), one at a
//! time and only for the list shown: a switch waits out [`DEBOUNCE`] and
//! drops the read for the list left behind. Late answers are dropped,
//! and nothing is read while the screen is hidden. Every frame checks
//! that the read tag and the season still hold, and a timer wakes the
//! screen when the season ends. The grid is virtualised by rows.
//!
//! The tracker narrows a list by one genre at a time, so the genre chips
//! pick one genre, or all.

use std::{
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, Context, ElementId, Entity, EventEmitter, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};
use tracker::{
    AdultContent, Genre, MediaCard, MediaFormat, MediaKind as RemoteKind, Season, SeasonYear,
    sync::WorkKey as RemoteKey,
};

use super::{
    Navigate, chip, chip_with,
    cover::{self, CoverCard},
    ghost_button, headline,
    layout::{self, ContentBox, Grid, page_column, page_row},
    media_switch, muted,
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::MediaKind,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services,
        catalog::ReadTag,
        discover::{
            self, Discover, Failure, Feed, FeedKey, FeedState, MAX_ITEMS, Mode, Request, seasons_at,
        },
        library::Item,
    },
    theme::Theme,
};

/// Skeleton cards shown while the first page loads.
const SKELETONS: usize = 12;

/// The narrowest a Discover card gets, as the prototype's grid.
const CARD_MIN: Pixels = px(160.0);

/// Room above a row of cards for a card lifted under the pointer.
const LIFT_ROOM: Pixels = px(6.0);

/// How long a switch of tab, list or genre waits before reading, so
/// that clicking through the chips reads only the one that stays.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// The first wait before reading the genres again after a failure; it
/// doubles each time, up to [`GENRE_RETRY_MAX`].
pub const GENRE_RETRY: Duration = Duration::from_secs(5);

/// The longest wait before reading the genres again.
pub const GENRE_RETRY_MAX: Duration = Duration::from_secs(300);

/// The genre list, read once.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Genres {
    Unread,
    Loading,
    Ready(Vec<Genre>),
    /// Read again after a back-off.
    Failed,
}

/// The Discover screen.
pub struct DiscoverView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    lists: Discover,
    tab: MediaKind,
    /// The list each tab shows.
    modes: HashMap<MediaKind, Mode>,
    genre: Option<String>,
    genres: Genres,
    /// Genre reads failed in a row.
    genre_failures: u32,
    /// The screen is on top.
    visible: bool,
    /// The library's works by tracker key.
    index: HashMap<RemoteKey, Item>,
    /// The library changed while the screen was hidden: index it again
    /// when it shows.
    index_stale: bool,
    /// The one read under way: always for the list shown.
    read: Option<(FeedKey, Task<()>)>,
    genre_read: Option<Task<()>>,
    /// Waits out [`DEBOUNCE`] after a switch.
    debounce: Option<Task<()>>,
    /// Fires when the season ends, while the screen shows.
    season_timer: Option<Task<()>>,
    grid: UniformListScrollHandle,
    /// The cards' focus, for the arrow keys.
    focus: layout::CardFocus,
    smooth: SmoothScrollHandle,
    now: Rc<dyn Fn() -> SystemTime>,
}

impl EventEmitter<Navigate> for DiscoverView {}

/// The label of a season: "Winter 2027".
pub fn season_label(s: SeasonYear, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("year", s.year.to_string());
    cx.t_args(
        match s.season {
            Season::Winter => "season-winter",
            Season::Spring => "season-spring",
            Season::Summer => "season-summer",
            Season::Fall => "season-fall",
        },
        &args,
    )
}

fn format_label(f: MediaFormat) -> &'static str {
    match f {
        MediaFormat::Tv => "format-tv",
        MediaFormat::TvShort => "format-tv-short",
        MediaFormat::Movie => "format-movie",
        MediaFormat::Special => "format-special",
        MediaFormat::Ova => "format-ova",
        MediaFormat::Ona => "format-ona",
        MediaFormat::Music => "format-music",
        MediaFormat::Manga => "format-manga",
        MediaFormat::Novel => "format-novel",
        MediaFormat::OneShot => "format-one-shot",
    }
}

/// The line under a card's title: "TV · Winter 2027", "Manga · 2031".
pub fn card_meta(card: &MediaCard, cx: &App) -> SharedString {
    let mut parts: Vec<SharedString> = Vec::new();
    parts.extend(card.format.map(|f| cx.t(format_label(f))));
    let season = match (card.media.kind, card.season, card.season_year) {
        (RemoteKind::Anime, Some(season), Some(year)) => {
            Some(season_label(SeasonYear { season, year }, cx))
        }
        _ => None,
    };
    parts.extend(season.or_else(|| card.media.start_year.map(|y| y.to_string().into())));
    parts.join(" · ").into()
}

fn title_of(card: &MediaCard, language: tracker::TitleLanguage) -> String {
    card.media
        .title
        .preferred_in(language)
        .unwrap_or("?")
        .to_owned()
}

impl DiscoverView {
    /// The screen over `services`, drawing covers through `images`. It
    /// reads nothing until [`DiscoverView::set_visible`] shows it.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Library {
                this.refresh_index(cx);
            }
            // A session that opened or closed may change the policy.
            if this.sync_policy(cx) {
                this.ensure(cx);
            }
            cx.notify();
        })
        .detach();
        let grid = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(grid.0.borrow().base_handle.clone());
        let now: Rc<dyn Fn() -> SystemTime> = Rc::new(SystemTime::now);
        let tag = Self::tag_of(&services, cx);
        let mut this = Self {
            lists: Discover::new(tag, seasons_at(now())),
            services,
            images,
            tab: MediaKind::default(),
            modes: HashMap::new(),
            genre: None,
            genres: Genres::Unread,
            genre_failures: 0,
            visible: false,
            index: HashMap::new(),
            index_stale: false,
            read: None,
            genre_read: None,
            debounce: None,
            season_timer: None,
            grid,
            focus: layout::CardFocus::default(),
            smooth,
            now,
        };
        this.reindex(cx);
        this
    }

    /// Uses `now` as the clock, for tests.
    #[cfg(test)]
    pub(crate) fn set_clock(
        &mut self,
        now: impl Fn() -> SystemTime + 'static,
        cx: &mut Context<Self>,
    ) {
        self.now = Rc::new(now);
        self.sync_policy(cx);
    }

    /// The tag a read made now would carry; anonymous without a tracker.
    fn tag_of(services: &Entity<Services>, cx: &App) -> ReadTag {
        services
            .read(cx)
            .catalog()
            .map_or_else(ReadTag::anonymous, |c| c.tag())
    }

    /// Indexes the library now if the screen shows; a hidden screen only
    /// marks the index out of date, as Home does.
    fn refresh_index(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.reindex(cx);
        } else {
            self.index_stale = true;
        }
    }

    fn reindex(&mut self, cx: &mut Context<Self>) {
        self.index_stale = false;
        let s = self.services.read(cx);
        self.index = discover::library_index(s.local(), s.remote());
    }

    /// Drops every list, and the read under way, if the read tag or the
    /// season changed; a genre that is no longer offered is unpicked.
    /// Returns whether anything was dropped: the caller reads again.
    fn sync_policy(&mut self, cx: &mut Context<Self>) -> bool {
        let tag = Self::tag_of(&self.services, cx);
        if !self.lists.reset_if_changed(tag, seasons_at((self.now)())) {
            return false;
        }
        self.read = None;
        self.keep_genre(cx);
        self.arm_season_timer(cx);
        cx.notify();
        true
    }

    /// Unpicks the genre if it is not among the chips any more.
    fn keep_genre(&mut self, cx: &App) {
        let offered = match &self.genres {
            Genres::Ready(_) => self.genre_chips(cx),
            // Not known yet: nothing to check against.
            _ => return,
        };
        if self
            .genre
            .as_ref()
            .is_some_and(|g| !offered.iter().any(|o| o == g))
        {
            self.genre = None;
        }
    }

    /// While the screen shows, wakes it when the season ends, so the
    /// seasonal lists move on with it.
    fn arm_season_timer(&mut self, cx: &mut Context<Self>) {
        self.season_timer = None;
        if !self.visible {
            return;
        }
        let now = (self.now)();
        let Some(end) = discover::season_ends_at(now) else {
            return;
        };
        let wait = end.duration_since(now).unwrap_or_default();
        self.season_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.season_timer = None;
                if this.sync_policy(cx) {
                    this.ensure(cx);
                } else {
                    // Woken early (the clock moved): wait again.
                    this.arm_season_timer(cx);
                }
            });
        }));
    }

    /// Whether the screen is seen, so it may read.
    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The tab shown.
    #[must_use]
    pub fn tab(&self) -> MediaKind {
        self.tab
    }

    /// The list the tab shows.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.modes.get(&self.tab).copied().unwrap_or_default()
    }

    /// The genre picked, if any.
    #[must_use]
    pub fn genre(&self) -> Option<&str> {
        self.genre.as_deref()
    }

    /// Which list is shown.
    #[must_use]
    pub fn key(&self) -> FeedKey {
        FeedKey {
            tab: self.tab,
            mode: self.mode(),
            genre: self.genre.clone(),
        }
    }

    /// The list shown, once it was opened.
    #[must_use]
    pub fn feed(&self) -> Option<&Feed> {
        self.lists.feed(&self.key())
    }

    /// The works the grid shows, shared with the list: no copy.
    #[must_use]
    pub fn cards(&self) -> Arc<Vec<MediaCard>> {
        self.feed().map_or_else(Arc::default, Feed::shared)
    }

    /// The genre chips offered, under the current policy.
    #[must_use]
    pub fn genre_chips(&self, cx: &App) -> Vec<String> {
        match &self.genres {
            Genres::Ready(all) => {
                discover::shown_genres(all, Self::tag_of(&self.services, cx).adult)
            }
            _ => Vec::new(),
        }
    }

    /// Discover came on top or went behind another screen. It reads only
    /// while it shows; a read under way when it hides is dropped.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            if self.index_stale {
                self.reindex(cx);
            }
            self.sync_policy(cx);
            self.arm_season_timer(cx);
            self.ensure(cx);
        } else {
            self.drop_read();
            self.debounce = None;
            self.season_timer = None;
        }
        cx.notify();
    }

    /// Shows the `tab` tab, on the list it showed last.
    pub fn set_tab(&mut self, tab: MediaKind, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.shown_changed(cx);
        }
    }

    /// Shows the `mode` list of the current tab.
    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if Mode::for_tab(self.tab).contains(&mode) && self.mode() != mode {
            self.modes.insert(self.tab, mode);
            self.shown_changed(cx);
        }
    }

    /// Narrows the lists to `genre`, or to none.
    pub fn set_genre(&mut self, genre: Option<String>, cx: &mut Context<Self>) {
        if self.genre != genre {
            self.genre = genre;
            self.shown_changed(cx);
        }
    }

    /// Drops the read under way, if any: its list reads afresh when it
    /// shows again.
    fn drop_read(&mut self) {
        if let Some((key, _task)) = self.read.take() {
            self.lists.abandon(&key);
        }
    }

    /// A list shown from memory shows at once; reading waits out
    /// [`DEBOUNCE`], and a read for the list left behind is dropped.
    fn shown_changed(&mut self, cx: &mut Context<Self>) {
        self.grid.scroll_to_item(0, gpui::ScrollStrategy::Top);
        if self.read.as_ref().is_some_and(|(k, _)| *k != self.key()) {
            self.drop_read();
        }
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.debounce = None;
                this.ensure(cx);
            });
        }));
        cx.notify();
    }

    /// Reads what the screen needs and does not have yet.
    fn ensure(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.services.read(cx).catalog().is_none() {
            return;
        }
        if self.read.is_none()
            && let Some(r) = self.lists.open(&self.key())
        {
            self.run(r, cx);
        }
        if self.genres == Genres::Unread {
            self.read_genres(cx);
        }
    }

    /// Reads the next page of the list shown, if it has one.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.read.is_some() {
            return;
        }
        if let Some(r) = self.lists.more(&self.key()) {
            self.run(r, cx);
            cx.notify();
        }
    }

    /// Reads again what failed in the list shown.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.read.is_some() {
            return;
        }
        if let Some(r) = self.lists.retry(&self.key()) {
            self.run(r, cx);
            cx.notify();
        }
    }

    /// Whether a read is under way, for tests.
    #[cfg(test)]
    pub(crate) fn reading(&self) -> bool {
        self.read.is_some()
    }

    fn run(&mut self, r: Request, cx: &mut Context<Self>) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        let Request {
            key,
            generation,
            kind,
            list,
            filters,
            page,
        } = r;
        // A blocking read: on the catalogue's own runner, not GPUI's pool.
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.browse(kind, list, &filters, page));
        }));
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            // No answer: the runner dropped the job, or the read panicked.
            let answer = rx.recv().await.ok();
            let _ = this.update(cx, |this, cx| {
                if this.read.as_ref().is_some_and(|(k, _)| *k == key) {
                    this.read = None;
                }
                let Some(answer) = answer else {
                    tracing::warn!("a Discover read ended without an answer");
                    if this.lists.lost(&key, generation) {
                        cx.notify();
                    }
                    return;
                };
                if this.lists.finish(&key, generation, answer) {
                    // A page that kept nothing reads the next one.
                    this.ensure(cx);
                    cx.notify();
                }
            });
        });
        self.read = Some((task_key, task));
    }

    fn read_genres(&mut self, cx: &mut Context<Self>) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        self.genres = Genres::Loading;
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.genres());
        }));
        self.genre_read = Some(cx.spawn(async move |this, cx| {
            // No answer: the runner dropped the job, or the read panicked.
            let answer = match rx.recv().await {
                Ok(answer) => answer.map_err(|e| e.to_string()),
                Err(_) => Err("the read ended without an answer".to_owned()),
            };
            let wait = this
                .update(cx, |this, cx| {
                    cx.notify();
                    match answer {
                        Ok(all) => {
                            this.genres = Genres::Ready(all);
                            this.genre_failures = 0;
                            if this.genre.is_some() {
                                let before = this.key();
                                this.keep_genre(cx);
                                if this.key() != before {
                                    this.shown_changed(cx);
                                }
                            }
                            None
                        }
                        Err(e) => {
                            tracing::info!("cannot read the genres: {e}");
                            this.genres = Genres::Failed;
                            let wait = GENRE_RETRY
                                .saturating_mul(1 << this.genre_failures.min(6))
                                .min(GENRE_RETRY_MAX);
                            this.genre_failures += 1;
                            Some(wait)
                        }
                    }
                })
                .ok()
                .flatten();
            if let Some(wait) = wait {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.genres = Genres::Unread;
                    this.ensure(cx);
                });
            }
        }));
    }

    /// The line under the lists: what the list is, with its season.
    fn subtitle(&self, cx: &App) -> SharedString {
        let seasons = self.lists.seasons();
        let with_season = |id: &str, s: Option<SeasonYear>| match s {
            Some(s) => {
                let mut args = FluentArgs::new();
                args.set("season", season_label(s, cx).to_string());
                cx.t_args(id, &args)
            }
            None => SharedString::default(),
        };
        match self.mode() {
            Mode::Trending => cx.t("discover-sub-trending"),
            Mode::Popular => with_season("discover-sub-popular", seasons.map(|s| s.current)),
            Mode::Upcoming if self.tab == MediaKind::Anime => {
                with_season("discover-sub-upcoming-season", seasons.map(|s| s.next))
            }
            Mode::Upcoming => cx.t("discover-sub-upcoming"),
            Mode::Top => cx.t("discover-sub-top"),
        }
    }

    fn mode_chips(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        Mode::for_tab(self.tab)
            .iter()
            .map(|&mode| {
                let (id, label) = match mode {
                    Mode::Trending => ("discover-mode-trending", "discover-mode-trending"),
                    Mode::Popular => ("discover-mode-popular", "discover-mode-popular"),
                    Mode::Upcoming if self.tab == MediaKind::Anime => {
                        ("discover-mode-upcoming", "discover-mode-upcoming-season")
                    }
                    Mode::Upcoming => ("discover-mode-upcoming", "discover-mode-upcoming"),
                    Mode::Top => ("discover-mode-top", "discover-mode-top"),
                };
                chip(
                    id,
                    cx.t(label),
                    self.mode() == mode,
                    cx,
                    cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)),
                )
                .into_any_element()
            })
            .collect()
    }

    fn genre_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let genres = self.genre_chips(cx);
        if genres.is_empty() {
            return None;
        }
        let mut chips =
            vec![self.genre_chip("genre-all".into(), cx.t("discover-genre-all"), None, cx)];
        chips.extend(
            genres.into_iter().enumerate().map(|(ix, g)| {
                self.genre_chip(format!("genre-{ix}"), g.clone().into(), Some(g), cx)
            }),
        );
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap(Theme::get(cx).spacing.sm)
                .children(chips)
                .into_any_element(),
        )
    }

    /// A chip that picks `genre`.
    fn genre_chip(
        &self,
        id: String,
        label: SharedString,
        genre: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.genre == genre;
        chip_with(ElementId::Name(id.clone().into()), id, label, on, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.set_genre(genre.clone(), cx)))
            .into_any_element()
    }

    fn card(
        &self,
        ix: usize,
        card: &MediaCard,
        width: Pixels,
        focus: gpui::FocusHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = Theme::get(cx).radii.md;
        let (route, status) = discover::target(&self.index, card);
        let title = title_of(card, self.services.read(cx).title_language());
        let url = discover::cover_of(&self.index, card);
        let source = url
            .as_ref()
            .map_or(cover::Art::Generated, cover::Art::Remote);
        let art = cover::art(&title, source, &self.images, true, radius, cx);
        let ranked = !matches!(self.mode(), Mode::Upcoming);
        let rank = ranked.then(|| SharedString::from(format!("#{}", ix + 1)));
        let score = card
            .average_score
            .map(|s| SharedString::from(format!("{s}%")));
        cover::CoverCard::new(
            ("discover-card", ix),
            format!("discover-card-{ix}"),
            width,
            art,
            title.into(),
        )
        .meta(card_meta(card, cx))
        .rank(rank)
        .score(score)
        .status(status, self.tab)
        .focus(focus)
        .render(cx)
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
        .into_any_element()
    }

    fn skeleton(ix: usize, width: Pixels, cover_h: Pixels, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let bar = |w: f32| {
            div()
                .h(px(12.0))
                .w(gpui::relative(w))
                .rounded(theme.radii.sm)
                .bg(c.surface)
        };
        div()
            .debug_selector(move || format!("discover-skeleton-{ix}"))
            .w(width)
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .w(width)
                    .h(cover_h)
                    .rounded(theme.radii.md)
                    .bg(c.surface),
            )
            .child(bar(0.8))
            .child(bar(0.5))
            .into_any_element()
    }

    /// A message in place of the grid, with a retry when it may help.
    fn message(
        id: &'static str,
        text: SharedString,
        hint: Option<SharedString>,
        retry: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        div()
            .debug_selector(move || id.to_owned())
            .pt(theme.spacing.lg)
            .flex()
            .flex_col()
            .items_start()
            .gap(theme.spacing.md)
            .child(muted(text, cx))
            .when_some(hint, |d, h| {
                d.child(
                    div()
                        .debug_selector(|| "discover-hidden".into())
                        .child(muted(h, cx)),
                )
            })
            .when(retry, |d| {
                d.child(ghost_button(
                    "discover-retry",
                    cx.t("discover-retry"),
                    cx,
                    cx.listener(|this, _, _, cx| this.retry(cx)),
                ))
            })
            .into_any_element()
    }

    /// The row after the last cards: loading, retry, load more, or the cap.
    fn footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let feed = self.feed()?;
        let theme = Theme::get(cx).clone();
        let row = div()
            .debug_selector(|| "discover-footer".into())
            .h(px(64.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(theme.spacing.md);
        if feed.loading() {
            return Some(
                row.child(muted(cx.t("discover-loading-more"), cx))
                    .into_any_element(),
            );
        }
        if let Some(f) = feed.failure() {
            let text = cx.t(failure_text(f));
            return Some(
                row.child(muted(text, cx))
                    .when(f.retryable(), |d| {
                        d.child(ghost_button(
                            "discover-retry",
                            cx.t("discover-retry"),
                            cx,
                            cx.listener(|this, _, _, cx| this.retry(cx)),
                        ))
                    })
                    .into_any_element(),
            );
        }
        if feed.has_more() {
            return Some(
                row.child(ghost_button(
                    "discover-load-more",
                    cx.t("discover-load-more"),
                    cx,
                    cx.listener(|this, _, _, cx| this.load_more(cx)),
                ))
                .into_any_element(),
            );
        }
        if feed.items().len() >= MAX_ITEMS {
            let mut args = FluentArgs::new();
            args.set("count", MAX_ITEMS);
            return Some(
                row.child(muted(cx.t_args("discover-cap", &args), cx))
                    .into_any_element(),
            );
        }
        None
    }

    /// The grid and its states, laid out in the width the screen really
    /// has: the window less the sidebar and any docked reader.
    fn body(cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.body_at(size.width, window, cx))
        })
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The grid and its states, top to bottom.
    fn body_at(&mut self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        let grid = Grid::covers(cb.width, CARD_MIN, &theme);
        let card_w = grid.card;
        let cover_h = grid.cover_height();
        // Each row keeps the gap above its cards, so a card lifted under
        // the pointer has room and the first row is not cut.
        let row_h = CoverCard::height(card_w, true, &theme) + theme.layout.grid_gap_y;
        let row_top = LIFT_ROOM;
        if self.services.read(cx).catalog().is_none() {
            return page_row(
                cb,
                Self::message(
                    "discover-unavailable",
                    cx.t("discover-unavailable"),
                    None,
                    false,
                    cx,
                ),
            )
            .into_any_element();
        }
        let state = self.feed().map_or(FeedState::Loading, Feed::state);
        let hidden = self.feed().is_some_and(|f| f.hidden() > 0);
        match state {
            FeedState::Loading => {
                // Laid out as the grid will be, row by row, with whole
                // rows of placeholders.
                let rows: Vec<_> = (0..grid.rows(SKELETONS))
                    .map(|row| {
                        let cards = (row * grid.cols..(row + 1) * grid.cols)
                            .map(|ix| Self::skeleton(ix, card_w, cover_h, cx));
                        div()
                            .h(row_h)
                            .pt(row_top)
                            .flex()
                            .gap(grid.gap)
                            .children(cards)
                    })
                    .collect();
                return page_row(
                    cb,
                    div()
                        .debug_selector(|| "discover-loading".into())
                        .flex()
                        .flex_col()
                        .children(rows),
                )
                .into_any_element();
            }
            FeedState::Empty => {
                // Works were read, and all of them were left out.
                let hint = hidden.then(|| cx.t("discover-hidden"));
                let message =
                    Self::message("discover-empty", cx.t("discover-empty"), hint, false, cx);
                return page_row(cb, message).into_any_element();
            }
            FeedState::Failed(f) => {
                let message = Self::message(
                    failure_text(f),
                    cx.t(failure_text(f)),
                    None,
                    f.retryable(),
                    cx,
                );
                return page_row(cb, message).into_any_element();
            }
            FeedState::Ready => {}
        }
        let cards = self.cards();
        let card_rows = grid.rows(cards.len());
        let rows = card_rows + 1;
        let (cols, len) = (grid.cols, cards.len());
        self.focus.follow(cols, &self.grid, window);
        let list = uniform_list(
            "discover-grid",
            rows,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                // The last row coming into view reads the next page, once
                // this frame is drawn.
                let wants_more = this
                    .feed()
                    .is_some_and(|f| f.has_more() && !f.loading() && f.failure().is_none());
                if range.end > card_rows && wants_more {
                    cx.defer_in(window, |this, _, cx| this.load_more(cx));
                }
                range
                    .map(|row| {
                        if row >= card_rows {
                            return page_row(cb, div().children(this.footer(cx)))
                                .h(row_h)
                                .into_any_element();
                        }
                        let adult = Self::tag_of(&this.services, cx).adult;
                        let items: Vec<_> = row_cards(&cards, row, grid.cols, adult)
                            .map(|(ix, card)| {
                                let focus = this.focus.handle(ix, cx);
                                this.card(ix, card, card_w, focus, cx)
                            })
                            .collect();
                        page_row(cb, div().pt(row_top).flex().gap(grid.gap).children(items))
                            .h(row_h)
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.grid)
        .size_full();
        div()
            .size_full()
            .on_key_down(
                cx.listener(move |this, e: &gpui::KeyDownEvent, window, cx| {
                    if this.focus.key_down(e, cols, len, &this.grid, window, cx) {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .child(smooth_scroll(&self.smooth, list))
            .into_any_element()
    }
}

/// The cards of grid row `row`, `cols` to a row, with their index;
/// any card `adult` does not allow is skipped. The lists are already held
/// to the policy: this guards the drawing itself, should the grid ever
/// draw from something older.
fn row_cards(
    cards: &[MediaCard],
    row: usize,
    cols: usize,
    adult: AdultContent,
) -> impl Iterator<Item = (usize, &MediaCard)> {
    cards
        .iter()
        .enumerate()
        .skip(row * cols)
        .take(cols)
        .filter(move |(_, c)| discover::allowed(c, adult))
}

/// The text of a failure; also the id of its message.
fn failure_text(f: Failure) -> &'static str {
    match f {
        Failure::Offline => "discover-offline",
        Failure::Unavailable => "discover-unavailable",
        Failure::Other => "discover-failed",
    }
}

impl Render for DiscoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A cheap check each frame: a sign-out or a new season that has
        // not reached the screen by an event yet drops what was read
        // before anything of it is drawn.
        if self.sync_policy(cx) {
            cx.defer_in(window, |this, _, cx| this.ensure(cx));
        }
        let theme = Theme::get(cx).clone();
        let tab_pick = cx.entity().downgrade();
        let modes = self.mode_chips(cx);
        let genres = self.genre_row(cx);
        let subtitle = self.subtitle(cx);
        let body = Self::body(cx);
        let header = div()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(headline(cx.t("discover-title"), cx))
                    .child(media_switch(self.tab, cx, move |tab, cx| {
                        let _ = tab_pick.update(cx, |this, cx| this.set_tab(tab, cx));
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.sm)
                    .children(modes),
            )
            .children(genres)
            .child(muted(subtitle, cx));
        div()
            .id("discover")
            .size_full()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg - LIFT_ROOM)
            .pt(theme.layout.page_top)
            .child(page_column(window, &theme, header))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        time::UNIX_EPOCH,
    };

    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use tracker::{AdultContent, DiscoverList, Error, ListStatus, RemoteId, fake};

    use super::*;
    use crate::{
        nav::{Route, WorkKey},
        services::{
            catalog::{Catalog, inline_runner, tests::session},
            discover::MAX_PAGES,
            fake_catalog::{self, CatalogFake},
            home,
            model::RemoteSnapshot,
            session::{Session, SharedSession},
            sync::SyncStatus,
            worker::Event,
        },
    };

    // 2026-12-18T12:00:00Z: Winter 2027 by the tracker's calendar.
    const DEC_2026: u64 = 1_797_595_200;

    struct Fixture {
        fake: Arc<CatalogFake>,
        shared: SharedSession,
        services: Entity<Services>,
        images: Entity<ImageCache>,
    }

    fn fixture(session: Option<Session>, cx: &mut TestAppContext) -> Fixture {
        fixture_on(session, inline_runner(), cx)
    }

    fn fixture_on(
        session: Option<Session>,
        runner: crate::services::catalog::Runner,
        cx: &mut TestAppContext,
    ) -> Fixture {
        crate::ui::library::tests::init(cx);
        let fake = fake_catalog::shared();
        let shared = SharedSession::default();
        shared.set(session);
        let catalog = Arc::new(Catalog::new(
            fake.clone(),
            shared.clone(),
            runner,
            Arc::new(|| {}),
        ));
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(catalog));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        Fixture {
            fake,
            shared,
            services,
            images,
        }
    }

    fn build_at(f: &Fixture, now: Rc<Cell<u64>>, cx: &mut Context<DiscoverView>) -> DiscoverView {
        let mut v = DiscoverView::new(f.services.clone(), f.images.clone(), cx);
        v.set_clock(move || UNIX_EPOCH + Duration::from_secs(now.get()), cx);
        v
    }

    fn build(f: &Fixture, cx: &mut Context<DiscoverView>) -> DiscoverView {
        build_at(f, Rc::new(Cell::new(DEC_2026)), cx)
    }

    /// The view without a window: nothing draws, so only the calls made
    /// here read.
    fn headless(f: &Fixture, cx: &mut TestAppContext) -> Entity<DiscoverView> {
        cx.new(|cx| build(f, cx))
    }

    fn windowed<'a>(
        f: &Fixture,
        cx: &'a mut TestAppContext,
    ) -> (Entity<DiscoverView>, &'a mut VisualTestContext) {
        cx.add_window_view(|_, cx| build(f, cx))
    }

    fn show(view: &Entity<DiscoverView>, cx: &mut TestAppContext) {
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
    }

    /// Waits out the switch debounce.
    fn settle(cx: &mut TestAppContext) {
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
    }

    fn ids(view: &Entity<DiscoverView>, cx: &mut TestAppContext) -> Vec<u64> {
        view.read_with(cx, |v, _| v.cards().iter().map(|c| c.media.id.0).collect())
    }

    fn status_changed(f: &Fixture, cx: &mut TestAppContext) {
        f.services.update(cx, |s, cx| {
            s.apply(Event::Status(SyncStatus::default()), cx);
        });
        cx.run_until_parked();
    }

    fn anime(f: &Fixture, ids: std::ops::RangeInclusive<u64>) {
        for id in ids {
            f.fake
                .put_work(RemoteKind::Anime, id, &format!("Show {id}"), false);
        }
    }

    #[gpui::test]
    fn nothing_is_read_while_the_screen_is_hidden(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        let view = headless(&f, cx);
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!((v.tab(), v.mode()), (MediaKind::Anime, Mode::Trending));
        });
        assert_eq!(f.fake.count("browse"), 0, "built hidden");
        status_changed(&f, cx);
        assert_eq!(f.fake.count("browse") + f.fake.count("genres"), 0);

        show(&view, cx);
        assert_eq!(f.fake.count("browse"), 1);
        assert_eq!(f.fake.count("genres"), 1);
        assert_eq!(ids(&view, cx), [1, 2, 3]);

        view.update(cx, |v, cx| {
            v.set_visible(false, cx);
            v.set_mode(Mode::Top, cx);
            v.set_tab(MediaKind::Manga, cx);
            v.load_more(cx);
            v.retry(cx);
        });
        settle(cx);
        assert_eq!(f.fake.count("browse"), 1, "hidden: no reads");
        show(&view, cx);
        assert_eq!(f.fake.count("browse"), 2, "the list shown is read");
    }

    #[gpui::test]
    fn tabs_and_lists_switch_and_come_back_from_memory(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        f.fake
            .put_work(RemoteKind::Manga, 10, "Ember Library", false);
        let view = headless(&f, cx);
        show(&view, cx);
        assert_eq!(ids(&view, cx), [1, 2]);

        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle(cx);
        assert_eq!(ids(&view, cx), [10]);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            (last.kind, last.list),
            (RemoteKind::Manga, DiscoverList::Trending)
        );

        // Back on anime: shown at once, from memory.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        assert_eq!(ids(&view, cx), [1, 2]);
        settle(cx);
        assert_eq!(f.fake.count("browse"), 2);

        view.update(cx, |v, cx| v.set_mode(Mode::Popular, cx));
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            last.list,
            DiscoverList::PopularInSeason(SeasonYear {
                season: Season::Winter,
                year: 2027
            })
        );
        view.update(cx, |v, cx| v.set_mode(Mode::Upcoming, cx));
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.list, DiscoverList::Upcoming);
        assert_eq!(
            (last.filters.season, last.filters.year),
            (Some(Season::Spring), Some(2027))
        );
        view.read_with(cx, |v, cx| {
            assert_eq!(v.subtitle(cx), "Coming in Spring 2027, most awaited first");
        });
        view.update(cx, |v, cx| v.set_mode(Mode::Popular, cx));
        view.read_with(cx, |v, cx| {
            assert_eq!(v.subtitle(cx), "Most popular in Winter 2027");
        });

        // Each tab keeps its own list; manga has no seasonal one.
        view.update(cx, |v, cx| {
            v.set_tab(MediaKind::Manga, cx);
            v.set_mode(Mode::Popular, cx);
        });
        view.read_with(cx, |v, _| assert_eq!(v.mode(), Mode::Trending));
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        view.read_with(cx, |v, _| assert_eq!(v.mode(), Mode::Popular));
        settle(cx);
        assert_eq!(f.fake.count("browse"), 4, "nothing read twice");
    }

    #[gpui::test]
    fn the_grid_shares_the_cards_instead_of_copying_them(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        let view = headless(&f, cx);
        show(&view, cx);
        view.read_with(cx, |v, _| {
            assert!(Arc::ptr_eq(&v.cards(), &v.cards()));
            assert!(!v.reading(), "a finished read is let go");
        });
    }

    #[gpui::test]
    fn clicking_through_the_chips_reads_only_the_last(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let names: Vec<String> = (0..30).map(|n| format!("Genre {n}")).collect();
        let genres: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), false)).collect();
        f.fake.set_genres(&genres);
        let view = headless(&f, cx);
        show(&view, cx);
        let before = f.fake.count("browse");
        for name in &names {
            view.update(cx, |v, cx| v.set_genre(Some(name.clone()), cx));
            cx.executor().advance_clock(DEBOUNCE / 10);
            cx.run_until_parked();
        }
        settle(cx);
        let reads = f.fake.count("browse") - before;
        assert!((1..=2).contains(&reads), "{reads} reads");
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genre.as_deref(), Some("Genre 29"));
    }

    #[gpui::test]
    fn a_read_left_behind_is_dropped_and_coming_back_reads_afresh(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        f.fake
            .put_work(RemoteKind::Manga, 10, "Ember Library", false);
        let view = headless(&f, cx);
        // The anime read is under way (its answer not taken yet) when the
        // tab changes.
        view.update(cx, |v, cx| {
            v.set_visible(true, cx);
            v.set_tab(MediaKind::Manga, cx);
        });
        settle(cx);
        assert_eq!(ids(&view, cx), [10]);
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        view.read_with(cx, |v, _| {
            let feed = v.feed().expect("opened before");
            assert_eq!(feed.state(), FeedState::Loading, "the answer was dropped");
            assert!(!feed.loading(), "nothing waits for it");
        });
        settle(cx);
        assert_eq!(ids(&view, cx), [1, 2]);
        let kinds: Vec<_> = f.fake.browses().iter().map(|q| q.kind).collect();
        assert_eq!(
            kinds,
            [RemoteKind::Anime, RemoteKind::Manga, RemoteKind::Anime]
        );
    }

    #[gpui::test]
    fn a_read_whose_job_never_runs_fails_and_can_be_retried(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dropping = Arc::new(AtomicBool::new(true));
        let gate = dropping.clone();
        let runner: crate::services::catalog::Runner = Arc::new(move |job| {
            if !gate.load(Ordering::SeqCst) {
                job();
            }
        });
        let f = fixture_on(None, runner, cx);
        anime(&f, 1..=2);
        f.fake.set_genres(&[("Drama", false)]);
        let view = headless(&f, cx);
        show(&view, cx);
        view.read_with(cx, |v, _| {
            assert_eq!(v.feed().unwrap().state(), FeedState::Failed(Failure::Other));
            assert!(!v.reading());
            assert_eq!(v.genres, Genres::Failed);
        });
        dropping.store(false, Ordering::SeqCst);
        view.update(cx, DiscoverView::retry);
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), [1, 2]);
        cx.executor().advance_clock(GENRE_RETRY);
        cx.run_until_parked();
        view.read_with(cx, |v, cx| assert_eq!(v.genre_chips(cx), ["Drama"]));
    }

    #[test]
    fn the_grid_never_draws_a_card_the_policy_does_not_allow() {
        use tracker::Tracker as _;
        let fake = CatalogFake::new();
        for (id, adult) in [(1, false), (2, true), (3, false), (4, false)] {
            fake.put_work(RemoteKind::Anime, id, "Work", adult);
        }
        let cards = fake
            .browse(
                None,
                &tracker::BrowseQuery {
                    kind: RemoteKind::Anime,
                    list: DiscoverList::Trending,
                    filters: tracker::DiscoverFilters::default(),
                    adult: AdultContent::Include,
                    page: tracker::PageRequest::first(5),
                },
            )
            .unwrap()
            .items;
        let row = |row, adult| -> Vec<usize> {
            row_cards(&cards, row, 2, adult).map(|(ix, _)| ix).collect()
        };
        assert_eq!(row(0, AdultContent::Exclude), [0]);
        assert_eq!(row(0, AdultContent::Include), [0, 1]);
        assert_eq!(row(1, AdultContent::Exclude), [2, 3]);
    }

    #[gpui::test]
    fn pages_load_until_the_tracker_has_no_more(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=120);
        let view = headless(&f, cx);
        show(&view, cx);
        assert_eq!(ids(&view, cx).len(), 50);
        view.read_with(cx, |v, _| assert!(v.feed().unwrap().has_more()));
        view.update(cx, DiscoverView::load_more);
        cx.run_until_parked();
        assert_eq!(ids(&view, cx).len(), 100);
        view.update(cx, DiscoverView::load_more);
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), (1..=120).collect::<Vec<_>>());
        view.read_with(cx, |v, _| assert!(!v.feed().unwrap().has_more()));
        view.update(cx, DiscoverView::load_more);
        cx.run_until_parked();
        let pages: Vec<u32> = f.fake.browses().iter().map(|q| q.page.page).collect();
        assert_eq!(pages, [1, 2, 3]);
    }

    #[gpui::test]
    fn a_first_page_that_keeps_nothing_reads_the_next(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        for id in 1..=50 {
            f.fake.put_work(RemoteKind::Anime, id, "Night Garden", true);
        }
        f.fake.put_work(RemoteKind::Anime, 51, "Kite Season", false);
        f.fake.leak_adult();
        let view = headless(&f, cx);
        show(&view, cx);
        assert_eq!(ids(&view, cx), [51]);
        let pages: Vec<u32> = f.fake.browses().iter().map(|q| q.page.page).collect();
        assert_eq!(pages, [1, 2]);
    }

    #[gpui::test]
    fn a_list_that_keeps_nothing_ends_empty_with_the_hint(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        f.fake.put_work(RemoteKind::Anime, 1, "Night Garden", true);
        f.fake.leak_adult();
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.feed().unwrap().state(), FeedState::Empty);
        });
        assert!(cx.debug_bounds("discover-empty").is_some());
        assert!(cx.debug_bounds("discover-hidden").is_some());
        assert!(cx.debug_bounds("discover-skeleton-0").is_none());
        assert!(f.fake.browses().len() <= MAX_PAGES as usize);
    }

    #[gpui::test]
    fn scrolling_to_the_end_of_the_grid_reads_the_next_page(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=60);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert_eq!(f.fake.count("browse"), 1);
        view.update(cx, |v, _| {
            v.grid
                .scroll_to_item(usize::MAX / 2, gpui::ScrollStrategy::Top);
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(f.fake.count("browse"), 2);
        assert_eq!(ids(&view, cx).len(), 60);
    }

    #[gpui::test]
    fn a_card_without_a_cover_shows_its_list_cover(cx: &mut TestAppContext) {
        use crate::ui::cover::testing::{Recorder, url, with_art};
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        f.fake
            .edit_card(1, |c| c.cover = tracker::CoverImages::default());
        let listed = |id| {
            with_art(fake::entry(
                RemoteKind::Anime,
                id,
                &format!("Show {id}"),
                ListStatus::Current,
                1,
            ))
        };
        let remote = RemoteSnapshot {
            entries: vec![listed(1), listed(2)],
            ..RemoteSnapshot::default()
        };
        f.services
            .update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let recorder = Recorder::install(cx);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert!(recorder.asked(&url("list-cover/1.png")), "no card cover");
        assert!(recorder.asked(&url("cover/2.png")), "the card's own first");
        assert!(!recorder.asked(&url("list-cover/2.png")));
    }

    #[gpui::test]
    fn library_works_are_marked_and_every_card_opens_its_page(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RemoteKind::Anime,
                1,
                "Show 1",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        f.services
            .update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let (view, cx) = windowed(&f, cx);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let sink = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route): &Navigate, _| {
                sink.borrow_mut().push(*route);
            })
            .detach();
        });
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-card-0-status").is_some());
        assert!(cx.debug_bounds("discover-card-1-status").is_none());

        for selector in ["discover-card-0", "discover-card-1"] {
            let card = cx.debug_bounds(selector).expect("the card is drawn");
            cx.simulate_click(card.center(), gpui::Modifiers::none());
        }
        let item = view.read_with(cx, |v, _| {
            v.index[&RemoteKey {
                kind: RemoteKind::Anime,
                id: RemoteId(1),
            }]
                .clone()
        });
        let other = RemoteKey {
            kind: RemoteKind::Anime,
            id: RemoteId(2),
        };
        assert_eq!(
            *opened.borrow(),
            [
                home::open_target(&item),
                Route::Work(WorkKey::Remote(other))
            ]
        );
    }

    /// Discover beside a fixed panel, as with a docked reader.
    struct Docked {
        discover: Entity<DiscoverView>,
    }

    impl Render for Docked {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.discover.clone()),
                )
                .child(div().w(px(500.0)).h_full())
        }
    }

    #[gpui::test]
    fn the_grid_fits_and_centres_in_the_width_it_gets(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=30);
        let (docked, cx) = cx.add_window_view(|_, cx| Docked {
            discover: cx.new(|cx| build(&f, cx)),
        });
        cx.simulate_resize(gpui::size(px(1400.0), px(900.0)));
        let view = docked.read_with(cx, |d, _| d.discover.clone());
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let area = px(900.0);
        let cb = ContentBox::new(area, px(1400.0), &theme);
        let grid = Grid::covers(cb.width, CARD_MIN, &theme);
        let first = cx.debug_bounds("discover-card-0").expect("drawn");
        let last = cx
            .debug_bounds(Box::leak(
                format!("discover-card-{}", grid.cols - 1).into_boxed_str(),
            ))
            .expect("drawn");
        // The row starts after the padding and ends before the panel.
        assert!((first.left() - cb.pad).abs() < px(0.5), "{first:?} {cb:?}");
        assert!(
            (last.right() - (area - cb.pad)).abs() < px(0.5),
            "{last:?} {cb:?}"
        );
        assert!((first.size.width - grid.card).abs() < px(0.5));
        assert!(
            cx.debug_bounds(Box::leak(
                format!("discover-card-{}", grid.cols).into_boxed_str()
            ))
            .is_none_or(|b| b.top() > first.top()),
            "the next card starts the next row"
        );
    }

    #[gpui::test]
    fn beside_the_dock_at_the_minimum_window_a_card_still_fits(cx: &mut TestAppContext) {
        use crate::ui::layout::testing::{Beside, docked};
        let f = fixture(None, cx);
        anime(&f, 1..=4);
        let (left, right) = docked(880.0);
        let discover = cx.new(|cx| build(&f, cx));
        let screen = discover.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Beside {
            left,
            right,
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(880.0), px(700.0)));
        discover.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let area = (left, px(880.0) - right);
        let card = cx.debug_bounds("discover-card-0").expect("a card is drawn");
        assert!(
            card.left() >= area.0 && card.right() <= area.1,
            "{card:?} {area:?}"
        );
        assert!(card.size.width >= CARD_MIN, "{card:?}");
    }

    #[gpui::test]
    fn the_library_is_indexed_again_only_when_the_screen_shows(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=1);
        let view = headless(&f, cx);
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RemoteKind::Anime,
                1,
                "Show 1",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        f.services
            .update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        view.read_with(cx, |v, _| {
            assert!(v.index.is_empty(), "hidden: left out of date");
        });
        show(&view, cx);
        view.read_with(cx, |v, _| {
            let card = &v.cards()[0];
            assert!(
                discover::target(&v.index, card).1.is_some(),
                "marked once shown"
            );
        });
        // While it shows, a change is indexed at once.
        f.services.update(cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(RemoteSnapshot::default())), cx);
        });
        view.read_with(cx, |v, _| assert!(v.index.is_empty()));
    }

    #[gpui::test]
    fn loading_shows_skeletons_and_empty_says_so(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        // Drawn before the read's answer is taken.
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let first = cx.debug_bounds("discover-skeleton-0").expect("skeletons");
        // Whole rows, laid out as the grid: never a card pushed alone to
        // a row of its own.
        let skeleton = |ix: usize, cx: &mut VisualTestContext| {
            let selector: &'static str = format!("discover-skeleton-{ix}").leak();
            cx.debug_bounds(selector)
        };
        let drawn: Vec<_> = (0..64).map_while(|ix| skeleton(ix, cx)).collect();
        let cols = drawn.iter().filter(|b| b.top() == first.top()).count();
        assert!(
            cols > 1 && drawn.len() % cols == 0,
            "{cols} {}",
            drawn.len()
        );
        let box_ = cx
            .debug_bounds("discover-loading")
            .expect("the loading box");
        assert!(drawn.iter().all(|b| b.right() <= box_.right() + px(0.5)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-skeleton-0").is_none());
        assert!(cx.debug_bounds("discover-empty").is_some());
        assert!(
            cx.debug_bounds("discover-hidden").is_none(),
            "nothing left out"
        );
        view.read_with(cx, |v, _| {
            assert_eq!(v.feed().unwrap().state(), FeedState::Empty);
        });
    }

    #[gpui::test]
    fn offline_and_errors_offer_a_retry(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=1);
        f.fake.fail_next(Error::Transport("offline".into()));
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-offline").is_some());
        let retry = cx
            .debug_bounds("discover-retry")
            .expect("the retry button is drawn");
        cx.simulate_click(retry.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), [1]);

        f.fake.fail_next(Error::Decode("bad".into()));
        view.update(cx, |v, cx| v.set_mode(Mode::Top, cx));
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-failed").is_some());
        assert!(cx.debug_bounds("discover-retry").is_some());
    }

    #[gpui::test]
    fn without_a_tracker_discover_says_so(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| DiscoverView::new(services, images, cx));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-unavailable").is_some());
        assert!(cx.debug_bounds("discover-retry").is_none());
    }

    #[gpui::test]
    fn adult_works_stay_out_by_default(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=1);
        f.fake.put_work(RemoteKind::Anime, 2, "Night Garden", true);
        // Even from an adapter that ignores the policy.
        f.fake.leak_adult();
        f.fake.set_genres(&[("Drama", false), ("Adult only", true)]);
        let view = headless(&f, cx);
        show(&view, cx);
        assert_eq!(ids(&view, cx), [1]);
        assert!(
            f.fake
                .browses()
                .iter()
                .all(|q| q.adult == AdultContent::Exclude)
        );
        view.read_with(cx, |v, cx| {
            assert_eq!(v.genre_chips(cx), ["Drama"]);
            assert_eq!(v.feed().unwrap().hidden(), 1);
        });
    }

    #[gpui::test]
    fn a_sign_out_drops_what_was_read_at_the_next_frame(cx: &mut TestAppContext) {
        let f = fixture(Some(session(Some(true))), cx);
        anime(&f, 1..=1);
        f.fake.put_work(RemoteKind::Anime, 2, "Night Garden", true);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), [1, 2], "the account allows them");
        assert!(cx.debug_bounds("discover-card-1").is_some());

        // No event says so: the next frame notices.
        f.shared.set(None);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.lists.tag(), ReadTag::anonymous());
        });
        assert_eq!(ids(&view, cx), [1]);
        assert!(cx.debug_bounds("discover-card-1").is_none());
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.adult, AdultContent::Exclude, "read again");
    }

    #[gpui::test]
    fn a_genre_no_longer_offered_is_unpicked(cx: &mut TestAppContext) {
        let f = fixture(Some(session(Some(true))), cx);
        anime(&f, 1..=1);
        f.fake.set_genres(&[("Drama", false), ("Adult only", true)]);
        let view = headless(&f, cx);
        show(&view, cx);
        view.update(cx, |v, cx| v.set_genre(Some("Adult only".into()), cx));
        settle(cx);
        f.shared.set(None);
        status_changed(&f, cx);
        view.read_with(cx, |v, _| assert_eq!(v.genre(), None));
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genre, None);
    }

    #[gpui::test]
    fn failed_genres_are_read_again_after_a_back_off(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=1);
        f.fake.set_genres(&[("Drama", false)]);
        f.fake.fail_genres(1);
        let view = headless(&f, cx);
        show(&view, cx);
        assert_eq!(f.fake.count("genres"), 1);
        for mode in [Mode::Top, Mode::Popular, Mode::Trending] {
            view.update(cx, |v, cx| v.set_mode(mode, cx));
            settle(cx);
        }
        assert_eq!(f.fake.count("genres"), 1, "not on every switch");
        cx.executor().advance_clock(GENRE_RETRY);
        cx.run_until_parked();
        assert_eq!(f.fake.count("genres"), 2);
        view.read_with(cx, |v, cx| assert_eq!(v.genre_chips(cx), ["Drama"]));
    }

    #[gpui::test]
    fn the_seasonal_list_moves_on_when_the_season_ends(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=1);
        // 2027-02-28T23:59:00Z, a minute before Spring 2027.
        let now = Rc::new(Cell::new(1_803_859_140));
        let clock = now.clone();
        let view = cx.new(|cx| build_at(&f, clock, cx));
        view.update(cx, |v, cx| v.set_mode(Mode::Popular, cx));
        show(&view, cx);
        let season = |f: &Fixture| match f.fake.browses().pop().unwrap().list {
            DiscoverList::PopularInSeason(s) => s,
            other => panic!("{other:?}"),
        };
        assert_eq!(season(&f).season, Season::Winter);
        now.set(1_803_859_200);
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(
            season(&f),
            SeasonYear {
                season: Season::Spring,
                year: 2027
            }
        );
    }

    #[gpui::test]
    fn a_genre_narrows_the_list(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        f.fake.edit_card(2, |c| c.genres = vec!["Mystery".into()]);
        f.fake.set_genres(&[("Drama", false), ("Mystery", false)]);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let chip = cx
            .debug_bounds("genre-1")
            .expect("the genre chips are drawn");
        cx.simulate_click(chip.center(), gpui::Modifiers::none());
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert_eq!(v.genre(), Some("Mystery")));
        assert_eq!(ids(&view, cx), [2]);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genre.as_deref(), Some("Mystery"));
        let all = cx.debug_bounds("genre-all").unwrap();
        cx.simulate_click(all.center(), gpui::Modifiers::none());
        assert_eq!(ids(&view, cx), [1, 2], "from memory");
    }

    #[gpui::test]
    fn cards_say_their_format_and_season(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        f.fake.put_work(RemoteKind::Anime, 1, "Kite Season", false);
        f.fake
            .put_work(RemoteKind::Manga, 2, "Ember Library", false);
        f.fake.edit_card(1, |c| {
            c.format = Some(MediaFormat::Tv);
            c.season = Some(Season::Winter);
            c.season_year = Some(2027);
        });
        f.fake.edit_card(2, |c| c.format = Some(MediaFormat::Manga));
        let view = headless(&f, cx);
        show(&view, cx);
        let anime = view.read_with(cx, |v, _| v.cards()[0].clone());
        cx.update(|cx| {
            assert_eq!(card_meta(&anime, cx), "TV · Winter 2027");
        });
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle(cx);
        let manga = view.read_with(cx, |v, _| v.cards()[0].clone());
        cx.update(|cx| assert_eq!(card_meta(&manga, cx), "Manga · 2031"));
    }
}
