// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Discover screen, as the approved prototype draws it: the title and
//! the media switch; a bar of labelled filters (search, genres and tags,
//! year, season, format, release status) that wraps on narrow windows; a
//! caption that says what is shown, with the sort on its right; and a
//! cover grid that loads more as it scrolls. A work in the user's library
//! carries its list status and opens where Home opens it; any other opens
//! its read-only tracker page.
//!
//! The lists and their pages live in [`Discover`]
//! (`crate::services::discover`). Reads run on the catalogue's runner
//! through the [`Catalog`](crate::services::catalog::Catalog), one at a
//! time and only for the list shown: a change of filter waits out
//! [`DEBOUNCE`] (typing, [`SEARCH_DEBOUNCE`]) and drops the read for the
//! list left behind. Late answers are dropped, and nothing is read while
//! the screen is hidden. Every frame checks that the read tag and the
//! season still hold, and a timer wakes the screen when the season ends.
//!
//! The grid is virtualised by rows. The header scrolls away with it, as
//! the prototype's page does: it is drawn over the list's top padding,
//! which scrolls with the rows, so the whole height goes to covers once
//! the reader scrolls.
//!
//! Adding a work to a list from its card writes to the tracker, so this
//! screen has no such control: it goes through the reviewed list dialog.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use fluent_bundle::FluentArgs;
use gpui::{
    AnimationExt as _, AnyElement, App, AppContext as _, Bounds, Context, Entity, EventEmitter,
    InteractiveElement, IntoElement, ParentElement, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, UniformListDecoration, UniformListScrollHandle,
    WeakEntity, Window, div, prelude::FluentBuilder as _, px, relative, uniform_list,
};
use tracker::{
    AdultContent, DiscoverSort, Genre, MediaCard, MediaFormat, MediaKind as RemoteKind,
    ReleaseStatus, Season, SeasonYear, Tag, TitleLanguage, TitleOrder, sync::WorkKey as RemoteKey,
};

use super::{
    ButtonKind, Navigate, action_button,
    cover::{self, CoverCard},
    headline,
    icons::{Icon, icon},
    input::{FieldEvent, TextField},
    layout::{self, ContentBox, Grid, page_row},
    media_switch,
    multi_select::{self, MultiSelect, MultiSelectEvent},
    muted,
    select::{Select, SelectEvent},
    year_picker::{YearEvent, YearLabels, YearPicker},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::MediaKind,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services,
        catalog::ReadTag,
        convert, covers,
        discover::{
            self, Discover, Failure, Feed, FeedKey, FeedState, Filters, MAX_ITEMS,
            MAX_SEARCH_CHARS, Request, STATUSES, StudioPick, StudioRequest, StudioWorks, YearPick,
            seasons_at,
        },
        library::Item,
        sync::ListAdd,
        trending::{Trending, TrendingState},
    },
    theme::Theme,
};

#[path = "discover_filters.rs"]
pub mod filters;

/// Rows of skeleton cards shown while the first page loads.
const SKELETON_ROWS: usize = 3;

/// The narrowest a Discover card gets, as the prototype's grid.
const CARD_MIN: Pixels = px(160.0);

/// Room above a row of cards for a card lifted under the pointer.
const LIFT_ROOM: Pixels = px(6.0);

/// The space between filters, both ways.
const FILTER_GAP: Pixels = px(12.0);

/// A filter's label line.
const LABEL_H: Pixels = px(18.0);

/// Between a filter's label and its control.
const LABEL_GAP: Pixels = px(6.0);

/// The title row: the headline and the media switch.
const TITLE_H: Pixels = px(44.0);

/// Between the title row and the filters.
const TITLE_GAP: Pixels = px(22.0);

/// Above the caption row, and its height.
const CAPTION_TOP: Pixels = px(20.0);

/// Below the caption row, before the cards' lift room.
const CAPTION_BOTTOM: Pixels = px(18.0);

/// The row under the last cards: loading more, retry or the cap.
const FOOTER_H: Pixels = px(80.0);

/// How long the skeletons take to pulse once.
const PULSE: Duration = Duration::from_millis(1300);

/// How long a change of filter waits before reading, so that clicking
/// through the options reads only the one that stays.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// How long typing in the search field waits before reading.
pub const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// The first wait before reading the genres or tags again after a
/// failure; it doubles each time, up to [`VOCABULARY_RETRY_MAX`].
pub const VOCABULARY_RETRY: Duration = Duration::from_secs(5);

/// The longest wait before reading the genres or tags again.
pub const VOCABULARY_RETRY_MAX: Duration = Duration::from_secs(300);

/// This year for a clock the seasons do not cover.
const EPOCH_YEAR: u16 = 1970;

/// The earliest year offered.
const FIRST_YEAR: u16 = 1940;

/// The order a list opened from a work page is sorted by: the works best
/// known for that season, genre or tag first, rather than what happens
/// to be active this week.
pub const LINKED_SORT: DiscoverSort = DiscoverSort::Popularity;

/// One filter a work page links to, from its facts or tags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoverLink {
    /// The season and year the work aired in (anime).
    Season(SeasonYear),
    /// A genre, by the name the tracker sends.
    Genre(String),
    /// A tag, by the name the tracker sends.
    Tag(String),
    /// A studio or another company behind the work: its works.
    Studio(StudioPick),
}

/// The order a studio's works open in: the newest first, as a studio's
/// page lists them.
pub const STUDIO_SORT: DiscoverSort = DiscoverSort::Newest;

/// Asks the root to show Discover on the `tab` tab narrowed by `link`
/// alone: what a season, genre or tag of a work page opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenDiscover {
    /// The work's medium.
    pub tab: MediaKind,
    /// The filter.
    pub link: DiscoverLink,
}

/// A list of names from the tracker, read once.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Vocab<T> {
    Unread,
    Loading,
    Ready(Vec<T>),
    /// Read again after a back-off.
    Failed,
}

impl<T> Vocab<T> {
    fn ready(&self) -> Option<&[T]> {
        match self {
            Self::Ready(all) => Some(all),
            _ => None,
        }
    }
}

/// Which list of names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Genres,
    Tags,
}

/// A list of names as read.
enum Names {
    Genres(Vec<Genre>),
    Tags(Vec<Tag>),
}

/// The sort keys offered, in the Sort control's order.
const SORTS: [DiscoverSort; 5] = [
    DiscoverSort::Trending,
    DiscoverSort::Popularity,
    DiscoverSort::Score,
    DiscoverSort::Newest,
    // Sent in the account's title order: see `DiscoverView::set_title_order`.
    DiscoverSort::Title(TitleOrder::Romaji),
];

/// The seasons, in the Season control's order.
const SEASON_NAMES: [Season; 4] = [Season::Winter, Season::Spring, Season::Summer, Season::Fall];

/// The formats a tab offers.
fn formats(tab: MediaKind) -> &'static [MediaFormat] {
    match tab {
        MediaKind::Anime => &[
            MediaFormat::Tv,
            MediaFormat::TvShort,
            MediaFormat::Movie,
            MediaFormat::Special,
            MediaFormat::Ova,
            MediaFormat::Ona,
            MediaFormat::Music,
        ],
        MediaKind::Manga => &[MediaFormat::Manga, MediaFormat::Novel, MediaFormat::OneShot],
    }
}

/// The controls of the filter bar.
struct Controls {
    search: Entity<TextField>,
    names: Entity<MultiSelect>,
    year: Entity<YearPicker>,
    season: Entity<Select>,
    format: Entity<MultiSelect>,
    status: Entity<MultiSelect>,
    sort: Entity<Select>,
}

/// The Discover screen.
#[allow(clippy::struct_excessive_bools)] // Separate states of the screen.
pub struct DiscoverView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    lists: Discover,
    tab: MediaKind,
    /// What each tab is narrowed by. The search is the same in both.
    filters: HashMap<MediaKind, Filters>,
    genres: Vocab<Genre>,
    tags: Vocab<Tag>,
    /// Reads of each list of names that failed in a row.
    vocab_failures: HashMap<&'static str, u32>,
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
    tag_read: Option<Task<()>>,
    /// Waits out [`DEBOUNCE`] after a change.
    debounce: Option<Task<()>>,
    /// Waits out [`SEARCH_DEBOUNCE`] after typing.
    search_debounce: Option<Task<()>>,
    /// Fires when the season ends, while the screen shows.
    season_timer: Option<Task<()>>,
    controls: Controls,
    /// The years the Year control offers, newest first.
    years: Vec<u16>,
    grid: UniformListScrollHandle,
    /// The cards' focus, for the arrow keys.
    focus: layout::CardFocus,
    smooth: SmoothScrollHandle,
    now: Rc<dyn Fn() -> SystemTime>,
    /// The trending list Home reads too: each tab's trending view starts
    /// from it when it can (see [`Discover::seed`]).
    trending: Option<Entity<Trending>>,
    /// The advanced panel is open; kept for the app session.
    panel_open: bool,
    /// The chips collapsed into one are shown, until a filter changes.
    chips_open: bool,
    /// The read of a studio's works under way.
    studio_read: Option<(StudioRequest, Task<()>)>,
    /// Collects a studio's works again once the tracker's wait is over.
    studio_resume: Option<Task<()>>,
    /// The focus of the controls that show their tooltip under them
    /// while focused from the keyboard, by name.
    hint_focus: HashMap<SharedString, gpui::FocusHandle>,
    /// Each slider's drag, between frames.
    sliders: std::cell::RefCell<HashMap<filters::Slider, crate::ui::slider::SliderState>>,
}

impl EventEmitter<Navigate> for DiscoverView {}

/// The title an A to Z order follows when the cards are titled in
/// `language`: the one they show first, so the list reads in order. That
/// holds signed out too, where the cards follow the default language.
#[must_use]
pub fn title_order(language: TitleLanguage) -> TitleOrder {
    match language {
        TitleLanguage::English => TitleOrder::English,
        TitleLanguage::Native => TitleOrder::Native,
        TitleLanguage::Romaji => TitleOrder::Romaji,
    }
}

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

/// The name of a season alone: "Winter".
fn season_name(s: Season) -> &'static str {
    match s {
        Season::Winter => "season-name-winter",
        Season::Spring => "season-name-spring",
        Season::Summer => "season-name-summer",
        Season::Fall => "season-name-fall",
    }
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

/// The Status control's name of a release status, for `tab`: an anime
/// that is releasing is airing, a manga publishing.
fn status_label(s: ReleaseStatus, tab: MediaKind) -> &'static str {
    match (s, tab) {
        (ReleaseStatus::Releasing, MediaKind::Anime) => "release-airing",
        (ReleaseStatus::Releasing, MediaKind::Manga) => "release-publishing",
        (ReleaseStatus::Finished, _) => "release-finished",
        (ReleaseStatus::NotYetReleased, _) => "release-upcoming",
        (ReleaseStatus::Cancelled, _) => "release-cancelled",
        (ReleaseStatus::Hiatus, _) => "release-hiatus",
    }
}

/// A release status inside a card's meta line, for `tab`: "publishing".
fn status_meta(s: ReleaseStatus, tab: MediaKind) -> &'static str {
    match (s, tab) {
        (ReleaseStatus::Releasing, MediaKind::Anime) => "discover-meta-airing",
        (ReleaseStatus::Releasing, MediaKind::Manga) => "discover-meta-publishing",
        (ReleaseStatus::Finished, _) => "discover-meta-finished",
        (ReleaseStatus::NotYetReleased, _) => "discover-meta-upcoming",
        (ReleaseStatus::Cancelled, _) => "discover-meta-cancelled",
        (ReleaseStatus::Hiatus, _) => "discover-meta-hiatus",
    }
}

fn sort_label(s: DiscoverSort) -> &'static str {
    match s {
        DiscoverSort::Trending => "discover-sort-trending",
        DiscoverSort::Popularity => "discover-sort-popularity",
        DiscoverSort::Score => "discover-sort-score",
        DiscoverSort::Newest => "discover-sort-newest",
        DiscoverSort::Title(_) => "discover-sort-title",
        DiscoverSort::Relevance => "discover-sort-relevance",
    }
}

/// Whether the order ranks the works, so a card's place is its rank.
fn ranks(s: DiscoverSort) -> bool {
    matches!(
        s,
        DiscoverSort::Trending | DiscoverSort::Popularity | DiscoverSort::Score
    )
}

/// The line under a card's title, as the prototype's: "TV · 12
/// episodes", "Manga · publishing". Without those, the season or the
/// year it started.
pub fn card_meta(card: &MediaCard, cx: &App) -> SharedString {
    let mut parts: Vec<SharedString> = Vec::new();
    parts.extend(card.format.map(|f| cx.t(format_label(f))));
    let count = |id: &str, n: Option<u32>| {
        n.filter(|n| *n > 0).map(|n| {
            let mut args = FluentArgs::new();
            args.set("count", n);
            cx.t_args(id, &args)
        })
    };
    let detail = match card.media.kind {
        RemoteKind::Anime => count("meta-episodes", card.media.episodes).or_else(|| {
            match (card.season, card.season_year) {
                (Some(season), Some(year)) => Some(season_label(SeasonYear { season, year }, cx)),
                _ => None,
            }
        }),
        RemoteKind::Manga => card
            .status
            .map(|s| cx.t(status_meta(s, MediaKind::Manga)))
            .or_else(|| count("meta-chapters", card.media.chapters)),
    };
    parts.extend(detail.or_else(|| card.media.start_year.map(|y| y.to_string().into())));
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
    /// The height of the header laid out as `plan`: every part of it has
    /// a fixed height, so the grid below can be laid out without
    /// measuring it.
    fn header_height(plan: &filters::HeaderPlan, theme: &Theme) -> Pixels {
        theme.layout.page_top
            + TITLE_H
            + TITLE_GAP
            + Self::filters_height(plan, theme)
            + CAPTION_TOP
            + theme.layout.chip
            + CAPTION_BOTTOM
            - LIFT_ROOM
    }
}

/// What the row after the last cards says.
#[derive(Clone, Copy, Debug)]
enum Foot {
    /// The next page is being read: a row of placeholders.
    Loading,
    /// The next page failed.
    Failed(Failure),
    /// The list stopped at [`MAX_ITEMS`].
    Cap,
}

/// Draws the header over the list's top padding, so it scrolls with the
/// cards.
struct Overlay {
    view: WeakEntity<DiscoverView>,
    cb: ContentBox,
    header: Pixels,
}

impl UniformListDecoration for Overlay {
    fn compute(
        &self,
        _visible: Range<usize>,
        _bounds: Bounds<Pixels>,
        _scroll: Point<Pixels>,
        _item_height: Pixels,
        _count: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let (cb, header) = (self.cb, self.header);
        self.view
            .update(cx, |this, cx| {
                let head = this.header(cb, window, cx);
                div()
                    .size_full()
                    .relative()
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top(-header)
                            .h(header)
                            .child(head),
                    )
                    .into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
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
            // A session that opened or closed may change the policy, and
            // new lists may come with another title language.
            this.follow_title_language(cx);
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
        let seasons = seasons_at(now());
        let controls = Self::controls(cx);
        let mut this = Self {
            lists: Discover::new(tag, seasons),
            services,
            images,
            tab: MediaKind::default(),
            filters: HashMap::new(),
            genres: Vocab::Unread,
            tags: Vocab::Unread,
            vocab_failures: HashMap::new(),
            visible: false,
            index: HashMap::new(),
            index_stale: false,
            read: None,
            genre_read: None,
            tag_read: None,
            debounce: None,
            search_debounce: None,
            season_timer: None,
            controls,
            years: Vec::new(),
            grid,
            focus: layout::CardFocus::default(),
            smooth,
            now,
            trending: None,
            panel_open: false,
            chips_open: false,
            studio_read: None,
            studio_resume: None,
            hint_focus: HashMap::new(),
            sliders: std::cell::RefCell::default(),
        };
        this.reindex(cx);
        this.follow_title_language(cx);
        this.sync_controls(cx);
        this
    }

    /// The filter bar's controls, each reporting to the screen.
    #[allow(clippy::too_many_lines)] // One control after the other, and their events.
    fn controls(cx: &mut Context<Self>) -> Controls {
        let any = cx.t("discover-any");
        let select = |id: &'static str, cx: &mut Context<Self>| {
            let any = any.clone();
            cx.new(|cx| Select::new(id, vec![any.clone()], Some(0), any, cx))
        };
        let year_labels = YearLabels {
            any: any.clone(),
            this_year: cx.t("discover-year-this"),
            upcoming: cx.t("discover-year-upcoming"),
        };
        let year = cx.new(|cx| {
            YearPicker::new(
                "discover-year",
                year_labels,
                |decade, cx| {
                    let mut args = FluentArgs::new();
                    args.set("decade", decade.to_string());
                    cx.t_args("discover-year-decade", &args)
                },
                cx,
            )
        });
        cx.subscribe(&year, |this, _, YearEvent::Picked(pick), cx| {
            this.pick_year(*pick, cx);
        })
        .detach();
        let season = select("discover-season", cx);
        let sort = cx.new(|cx| {
            Select::new(
                "discover-sort",
                Vec::new(),
                None,
                SharedString::default(),
                cx,
            )
            .compact()
        });
        let labels = multi_select::Labels {
            placeholder: any.clone(),
            filter: cx.t("discover-names-filter"),
            clear: cx.t("discover-names-clear"),
            no_match: cx.t("discover-names-none"),
            excluded: cx.t("discover-names-not"),
            legend: Some([
                cx.t("discover-names-legend-in"),
                cx.t("discover-names-legend-out"),
            ]),
        };
        let names =
            cx.new(|cx| MultiSelect::new("discover-names", Vec::new(), labels, cx).cycling());
        let list_labels = multi_select::Labels {
            placeholder: any.clone(),
            clear: cx.t("discover-names-clear"),
            ..multi_select::Labels::default()
        };
        let checklist = |id: &'static str, cx: &mut Context<Self>| {
            let labels = list_labels.clone();
            cx.new(|cx| MultiSelect::new(id, Vec::new(), labels, cx).without_filter())
        };
        let format = checklist("discover-format", cx);
        let status = checklist("discover-status", cx);
        let hint = cx.t("discover-search-hint");
        let search = cx.new(|cx| TextField::new(hint, MAX_SEARCH_CHARS, cx).search());
        for (select, pick) in [
            (
                &season,
                Self::pick_season as fn(&mut Self, usize, &mut Context<Self>),
            ),
            (&sort, Self::pick_sort),
        ] {
            cx.subscribe(select, move |this, _, SelectEvent::Picked(ix), cx| {
                pick(this, *ix, cx);
            })
            .detach();
        }
        cx.subscribe(&names, |this, _, e: &MultiSelectEvent, cx| {
            this.update_filters(
                |f| match e {
                    MultiSelectEvent::Toggled { group: 0, name } => f.cycle_genre(name),
                    MultiSelectEvent::Toggled { name, .. } => f.cycle_tag(name),
                    MultiSelectEvent::Cleared => f.clear_names(),
                },
                cx,
            );
        })
        .detach();
        cx.subscribe(&format, |this, _, e: &MultiSelectEvent, cx| {
            let tab = this.tab;
            this.update_filters(
                |f| match e {
                    MultiSelectEvent::Toggled { name, .. } => {
                        if let Some(x) = formats(tab)
                            .iter()
                            .find(|x| format_label(**x) == name.as_ref())
                        {
                            f.toggle_format(*x);
                        }
                    }
                    MultiSelectEvent::Cleared => f.formats.clear(),
                },
                cx,
            );
        })
        .detach();
        cx.subscribe(&status, |this, _, e: &MultiSelectEvent, cx| {
            let tab = this.tab;
            this.update_filters(
                |f| match e {
                    MultiSelectEvent::Toggled { name, .. } => {
                        if let Some(x) = STATUSES
                            .iter()
                            .find(|x| status_label(**x, tab) == name.as_ref())
                        {
                            f.toggle_status(*x);
                        }
                    }
                    MultiSelectEvent::Cleared => f.statuses.clear(),
                },
                cx,
            );
        })
        .detach();
        cx.subscribe(&search, |this, field, e: &FieldEvent, cx| match e {
            FieldEvent::Changed => {
                this.search_debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SEARCH_DEBOUNCE).await;
                    let _ = this.update(cx, |this, cx| {
                        this.search_debounce = None;
                        this.apply_search(cx);
                    });
                }));
            }
            FieldEvent::Submit => {
                this.search_debounce = None;
                this.apply_search(cx);
            }
            FieldEvent::Cancel => {
                field.update(cx, TextField::clear);
                this.search_debounce = None;
                this.apply_search(cx);
            }
        })
        .detach();
        Controls {
            search,
            names,
            year,
            season,
            format,
            status,
            sort,
        }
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
        self.sync_controls(cx);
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
    /// season changed. Genres and tags no longer offered stay picked, as
    /// chips not applied. Returns whether anything was dropped: the
    /// caller reads again.
    fn sync_policy(&mut self, cx: &mut Context<Self>) -> bool {
        let tag = Self::tag_of(&self.services, cx);
        if !self.lists.reset_if_changed(tag, seasons_at((self.now)())) {
            return false;
        }
        self.read = None;
        self.arm_season_timer(cx);
        self.sync_controls(cx);
        cx.notify();
        true
    }

    /// While the screen shows, wakes it when the season ends, so a season
    /// picked without a year moves on with it.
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

    /// What the tab shown is narrowed by.
    #[must_use]
    pub fn filters(&self) -> Filters {
        self.filters.get(&self.tab).cloned().unwrap_or_default()
    }

    /// Which list is shown: the filters as they are sent, which leaves
    /// out a genre or tag not vouched for yet (see [`Discover::key`]).
    #[must_use]
    pub fn key(&self) -> FeedKey {
        self.lists.key(self.tab, &self.filters())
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

    /// The genre names offered, under the current policy.
    #[must_use]
    pub fn genre_names(&self, cx: &App) -> Vec<String> {
        self.genres.ready().map_or_else(Vec::new, |all| {
            discover::shown_genres(all, Self::tag_of(&self.services, cx).adult)
        })
    }

    /// The tag names offered, under the current policy.
    #[must_use]
    pub fn tag_names(&self, cx: &App) -> Vec<String> {
        self.tags.ready().map_or_else(Vec::new, |all| {
            discover::shown_tags(all, Self::tag_of(&self.services, cx).adult)
                .into_iter()
                .map(|t| t.name)
                .collect()
        })
    }

    /// Starts each tab's trending view, nothing narrowing it, from
    /// `trending`, the list Home shows, instead of reading it again when
    /// that list holds enough of the tab's works (see [`Discover::seed`]).
    /// While it is being read the view waits for it.
    pub fn share_trending(&mut self, trending: Entity<Trending>, cx: &mut Context<Self>) {
        cx.observe(&trending, |this, _, cx| {
            let key = this.key();
            if this.visible
                && Discover::shares_trending(&key)
                && this.feed().is_none_or(|f| f.items().is_empty())
            {
                this.ensure(cx);
                cx.notify();
            }
        })
        .detach();
        self.trending = Some(trending);
        if self.visible {
            self.ensure(cx);
        }
    }

    /// Starts the list `key` from the shared trending list if it can.
    /// Returns whether the screen took it or waits for it, so it reads
    /// nothing itself.
    fn start_from_trending(&mut self, key: &FeedKey, cx: &mut Context<Self>) -> bool {
        let Some(trending) = self.trending.clone() else {
            return false;
        };
        if !Discover::shares_trending(key)
            || self.lists.feed(key).is_some_and(|f| !f.items().is_empty())
        {
            return false;
        }
        trending.update(cx, Trending::want);
        let shared = trending.read(cx);
        match shared.state(cx) {
            TrendingState::Loading => true,
            TrendingState::Ready => {
                let now = cx.background_executor().now();
                // An old list, or one with too few of the tab's works:
                // the tab reads its own.
                shared.shared(now).is_some_and(|s| {
                    let none = HashSet::new();
                    let hidden = s.hidden.get(&convert::tab_kind(key.tab)).unwrap_or(&none);
                    self.lists.seed(key, s.cards, hidden, s.tag)
                })
            }
            TrendingState::Unavailable | TrendingState::Empty | TrendingState::Failed => false,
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

    /// Shows the `tab` tab, with the filters it had.
    pub fn set_tab(&mut self, tab: MediaKind, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.sync_controls(cx);
            self.shown_changed(cx);
        }
    }

    /// Changes what the tab shown is narrowed by. Safe before the genres
    /// and tags are read: a name not vouched for yet is kept as picked
    /// but not sent, and the list it makes is read once it is.
    pub fn update_filters(&mut self, edit: impl FnOnce(&mut Filters), cx: &mut Context<Self>) {
        let (picked, key) = (self.filters(), self.key());
        edit(self.filters.entry(self.tab).or_default());
        self.changed(&picked, &key, cx);
    }

    /// After the filters moved from `picked` (sent as `key`): the controls
    /// show the pick, and a list that changed reads.
    fn changed(&mut self, picked: &Filters, key: &FeedKey, cx: &mut Context<Self>) {
        if self.filters() == *picked {
            return;
        }
        self.chips_open = false;
        self.sync_controls(cx);
        if self.key() == *key {
            cx.notify();
        } else {
            self.shown_changed(cx);
        }
    }

    /// Sorts the tab shown by `sort`.
    pub fn set_sort(&mut self, sort: DiscoverSort, cx: &mut Context<Self>) {
        self.update_filters(|f| f.sort = sort, cx);
    }

    /// Searches every tab for `text`, at once: what the search field does
    /// after [`SEARCH_DEBOUNCE`].
    pub fn set_search(&mut self, text: &str, cx: &mut Context<Self>) {
        let (picked, key) = (self.filters(), self.key());
        for tab in MediaKind::ALL {
            self.filters.entry(tab).or_default().set_search(text);
        }
        self.changed(&picked, &key, cx);
    }

    /// Shows the trending list of the tab shown, with nothing narrowing
    /// it on any tab: no search, no filter. What a "view all" of
    /// trending works opens.
    pub fn show_trending(&mut self, cx: &mut Context<Self>) {
        let (picked, key) = (self.filters(), self.key());
        self.controls.search.update(cx, TextField::clear);
        self.search_debounce = None;
        for tab in MediaKind::ALL {
            self.filters.insert(tab, Filters::default());
        }
        self.changed(&picked, &key, cx);
    }

    /// Shows the `tab` tab narrowed by `link` and nothing else, sorted by
    /// [`LINKED_SORT`]: no search on any tab, and the other tab's filters
    /// kept. What a season, genre or tag of a work page opens.
    pub fn show_filtered(&mut self, tab: MediaKind, link: &DiscoverLink, cx: &mut Context<Self>) {
        let (picked, key) = (self.filters(), self.key());
        self.controls.search.update(cx, TextField::clear);
        self.search_debounce = None;
        for t in MediaKind::ALL {
            self.filters.entry(t).or_default().set_search("");
        }
        let mut f = Filters {
            sort: LINKED_SORT,
            ..Filters::default()
        };
        match link {
            DiscoverLink::Season(s) => {
                f.season = (tab == MediaKind::Anime).then_some(s.season);
                f.year = Some(s.year);
            }
            DiscoverLink::Genre(name) => f.toggle_genre(name),
            DiscoverLink::Tag(name) => f.toggle_tag(name),
            DiscoverLink::Studio(studio) => {
                f.sort = STUDIO_SORT;
                f.studio = Some(studio.clone());
            }
        }
        self.filters.insert(tab, f);
        if self.tab == tab {
            self.changed(&picked, &key, cx);
        } else {
            self.set_tab(tab, cx);
        }
    }

    /// Sorts A to Z by the title the cards show first ([`title_order`]):
    /// the account's language, or the default one.
    fn follow_title_language(&mut self, cx: &mut Context<Self>) {
        let language = self.services.read(cx).title_language();
        self.set_title_order(title_order(language), cx);
    }

    /// Which title an A to Z order follows: the one the cards show, as
    /// the account picked it.
    pub fn set_title_order(&mut self, title: TitleOrder, cx: &mut Context<Self>) {
        let key = self.key();
        self.lists.set_title_order(title);
        if self.key() != key {
            self.shown_changed(cx);
        }
    }

    /// Drops every filter of the tab shown, the search and the studio
    /// included: what Clear all does. The order stays, unless it was the
    /// best match of the search.
    pub fn clear_filters(&mut self, cx: &mut Context<Self>) {
        let (picked, key) = (self.filters(), self.key());
        self.controls.search.update(cx, TextField::clear);
        self.search_debounce = None;
        for tab in MediaKind::ALL {
            self.filters.entry(tab).or_default().set_search("");
        }
        let sort = match self.filters().sort {
            DiscoverSort::Relevance => Filters::default().sort,
            sort => sort,
        };
        self.filters.insert(
            self.tab,
            Filters {
                sort,
                ..Filters::default()
            },
        );
        self.changed(&picked, &key, cx);
    }

    fn apply_search(&mut self, cx: &mut Context<Self>) {
        let text = self.controls.search.read(cx).text().to_owned();
        self.set_search(&text, cx);
    }

    /// Picks from the Year control: see [`discover::apply_year_pick`].
    fn pick_year(&mut self, pick: YearPick, cx: &mut Context<Self>) {
        let (tab, seasons) = (self.tab, self.lists.seasons());
        self.update_filters(|f| discover::apply_year_pick(tab, f, seasons, pick), cx);
    }

    /// Picks the season; with no year picked, the year it is sent with
    /// ([`discover::sent_year`]) is filled in, so the Year control shows
    /// it and it can be changed. Picked while the Year control shows
    /// Upcoming, it leaves Upcoming ([`discover::leave_upcoming`]).
    fn pick_season(&mut self, ix: usize, cx: &mut Context<Self>) {
        let season = ix.checked_sub(1).and_then(|i| SEASON_NAMES.get(i).copied());
        let (tab, seasons) = (self.tab, self.lists.seasons());
        self.update_filters(
            |f| {
                if season.is_some() {
                    discover::leave_upcoming(tab, f, seasons);
                }
                f.season = season;
                f.year = discover::sent_year(tab, f, seasons);
            },
            cx,
        );
    }

    fn pick_sort(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(sort) = self.sorts().get(ix).copied() {
            self.set_sort(sort, cx);
        }
    }

    /// The orders offered: a search adds the best match first.
    fn sorts(&self) -> Vec<DiscoverSort> {
        let mut out = Vec::with_capacity(SORTS.len() + 1);
        if self.filters().search.is_some() {
            out.push(DiscoverSort::Relevance);
        }
        out.extend(SORTS);
        out
    }

    /// This year, by the screen's clock: the current season's year. A
    /// clock the seasons do not cover, before 1970 or past year 65535,
    /// counts as 1970, so the list of years stays short.
    pub(super) fn this_year(&self) -> u16 {
        self.lists.seasons().map_or(EPOCH_YEAR, |s| s.current.year)
    }

    /// Sets the controls to show the filters of the tab shown.
    fn sync_controls(&mut self, cx: &mut Context<Self>) {
        let f = self.filters();
        let tab = self.tab;
        let any = cx.t("discover-any");
        let sent = discover::sent_year(tab, &f, self.lists.seasons());
        // A year picked outside the usual range (a work page's season far
        // ahead or long ago) is offered too, so the control shows it.
        let current = self.this_year();
        let newest = current.saturating_add(1).max(sent.unwrap_or(0));
        let first = FIRST_YEAR.min(sent.unwrap_or(FIRST_YEAR));
        self.years = (first..=newest).rev().collect();
        let with_any = |mut labels: Vec<SharedString>| {
            labels.insert(0, any.clone());
            labels
        };
        let year_pick = discover::year_pick(tab, &f, self.lists.seasons());
        let season_labels = with_any(SEASON_NAMES.iter().map(|s| cx.t(season_name(*s))).collect());
        let season_ix = f
            .season
            .and_then(|s| SEASON_NAMES.iter().position(|o| *o == s))
            .map_or(0, |i| i + 1);
        let sorts = self.sorts();
        let sort_labels = sorts.iter().map(|s| cx.t(sort_label(*s))).collect();
        let sort_ix = sorts
            .iter()
            .position(|s| std::mem::discriminant(s) == std::mem::discriminant(&f.sort));
        let c = &self.controls;
        let years = self.years.clone();
        c.year.update(cx, |p, cx| {
            p.set_years(years, current, cx);
            p.set_chosen(year_pick, cx);
        });
        c.season.update(cx, |s, cx| {
            s.set_options(season_labels, cx);
            s.set_selected(Some(season_ix), cx);
        });
        c.sort.update(cx, |s, cx| {
            s.set_options(sort_labels, cx);
            s.set_selected(sort_ix, cx);
        });
        let groups = self.name_groups(&f, cx);
        c.names.update(cx, |s, cx| s.set_groups(groups, cx));
        // The checklists hand back the label key of the option pressed.
        let check = |keys: Vec<&'static str>, chosen: Vec<&'static str>, cx: &App| {
            vec![multi_select::Group {
                title: SharedString::default(),
                labels: keys.iter().map(|k| cx.t(k)).collect(),
                options: keys.into_iter().map(SharedString::from).collect(),
                chosen: chosen.into_iter().map(SharedString::from).collect(),
                excluded: HashSet::new(),
            }]
        };
        let format = check(
            formats(tab).iter().map(|x| format_label(*x)).collect(),
            f.formats.iter().map(|x| format_label(*x)).collect(),
            cx,
        );
        let status = check(
            STATUSES.iter().map(|x| status_label(*x, tab)).collect(),
            f.statuses.iter().map(|x| status_label(*x, tab)).collect(),
            cx,
        );
        c.format.update(cx, |s, cx| s.set_groups(format, cx));
        c.status.update(cx, |s, cx| s.set_groups(status, cx));
    }

    /// The groups of the Genres and tags control.
    fn name_groups(&self, f: &Filters, cx: &App) -> Vec<multi_select::Group> {
        let chosen = |names: &[String]| names.iter().cloned().map(SharedString::from).collect();
        // A genre or tag is handed back by its name as the tracker sent
        // it, and shows its cleaned label.
        let adult = Self::tag_of(&self.services, cx).adult;
        let genres: Vec<&Genre> = self.genres.ready().map_or_else(Vec::new, |all| {
            all.iter()
                .filter(|g| adult == AdultContent::Include || !g.adult_only)
                .collect()
        });
        let tags = self
            .tags
            .ready()
            .map_or_else(Vec::new, |all| discover::shown_tags(all, adult));
        vec![
            multi_select::Group {
                title: cx.t("discover-names-genres"),
                labels: genres.iter().map(|g| g.label.clone().into()).collect(),
                options: genres.iter().map(|g| g.name.clone().into()).collect(),
                chosen: chosen(&f.genres),
                excluded: chosen(&f.genres_out),
            },
            multi_select::Group {
                title: cx.t("discover-names-tags"),
                labels: tags.iter().map(|t| t.label.clone().into()).collect(),
                options: tags.into_iter().map(|t| t.name.into()).collect(),
                chosen: chosen(&f.tags),
                excluded: chosen(&f.tags_out),
            },
        ]
    }

    /// Drops the read under way, if any: its list reads afresh when it
    /// shows again. A studio's works go on being collected: they depend
    /// on the studio alone, not on the list shown.
    fn drop_read(&mut self) {
        if let Some((key, _task)) = self.read.take() {
            self.lists.abandon(&key);
        }
    }

    /// A list shown from memory shows at once; reading waits out
    /// [`DEBOUNCE`], and a read for the list left behind is dropped.
    fn shown_changed(&mut self, cx: &mut Context<Self>) {
        // The header goes back to the top with the grid: a Genres and tags
        // menu left open moves with it.
        for menu in [
            &self.controls.names,
            &self.controls.format,
            &self.controls.status,
        ] {
            menu.update(cx, |m, _| m.follow_moves());
        }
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
        let key = self.key();
        // A studio whose works the last run collected starts with them,
        // with no page read; a fresh copy only, so a week on they are
        // collected again.
        if let Some(studio) = &key.filters.studio
            && self.lists.studio(studio.id).is_none()
            && let Some(kept) = self
                .services
                .read(cx)
                .catalog()
                .and_then(|c| c.peek_studio_works(studio.id))
                .filter(|k| k.fresh)
        {
            self.lists.seed_studio(studio.id, kept.value);
        }
        // A genre or tag picked before its list came is not vouched for:
        // sent, it could be one the account does not allow; left out, the
        // list would look narrowed and not be. The list waits for it.
        if !self.waits_for_names()
            && self.read.is_none()
            && !self.start_from_trending(&key, cx)
            && let Some(r) = self.lists.open(&key)
        {
            self.run(r, cx);
        }
        if let Some(studio) = &key.filters.studio
            && self.studio_read.is_none()
            && let Some(r) = self.lists.studio_request(studio.id)
        {
            self.run_studio(r, cx);
        }
        // A studio's list read to the end of its works goes on with the
        // ones that came since.
        if self.read.is_none() && self.feed().is_some_and(Feed::goes_on) {
            self.load_more(cx);
        }
        if self.genres == Vocab::Unread {
            self.read_vocab(Which::Genres, cx);
        }
        if self.tags == Vocab::Unread {
            self.read_vocab(Which::Tags, cx);
        }
    }

    /// Whether the list shown waits for the genres or tags to vouch for
    /// a name picked: not once they failed to come, when the name shows
    /// as not applied.
    pub(crate) fn waits_for_names(&self) -> bool {
        self.genres != Vocab::Failed
            && self.tags != Vocab::Failed
            && self.lists.waits_for_names(&self.filters())
    }

    /// Whether the genres or the tags could not be read.
    pub(crate) fn names_failed(&self) -> bool {
        self.genres == Vocab::Failed || self.tags == Vocab::Failed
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

    /// Reads a page of a studio's works; the answer reads the next, and
    /// the list once enough are in.
    fn run_studio(&mut self, r: StudioRequest, cx: &mut Context<Self>) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        catalog.run(Box::new(move || {
            let _ = tx.send_blocking(reader.studio_media(r.studio, r.page).0);
        }));
        let task = cx.spawn(async move |this, cx| {
            let answer = rx.recv().await.unwrap_or_else(|_| {
                Err(tracker::Error::Transport(
                    "the read ended without an answer".into(),
                ))
            });
            let _ = this.update(cx, |this, cx| {
                if this.studio_read.as_ref().is_some_and(|(q, _)| *q == r) {
                    this.studio_read = None;
                }
                if this.lists.finish_studio(r.studio, r.generation, answer) {
                    // Collected to the end: kept for the next run.
                    if let Some(works) = this.lists.studio(r.studio)
                        && works.complete()
                        && let Some(catalog) = this.services.read(cx).catalog().cloned()
                    {
                        let ids = works.ids().to_vec();
                        let writer = Arc::clone(&catalog);
                        catalog.run(Box::new(move || writer.keep_studio_works(r.studio, &ids)));
                    }
                    this.arm_studio_resume(r.studio, cx);
                    this.ensure(cx);
                    cx.notify();
                }
            });
        });
        self.studio_read = Some((r, task));
    }

    /// After the tracker asked to wait, collects `studio`'s works again
    /// once the wait is over.
    fn arm_studio_resume(&mut self, studio: tracker::StudioId, cx: &mut Context<Self>) {
        let Some(wait) = self.lists.studio(studio).and_then(StudioWorks::resume_in) else {
            return;
        };
        self.studio_resume = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.studio_resume = None;
                if this.lists.resume_studio(studio) {
                    this.ensure(cx);
                    cx.notify();
                }
            });
        }));
    }

    /// Collects the shown studio's works again after a failure, from the
    /// page that failed: the caption's Retry.
    pub fn retry_studio(&mut self, cx: &mut Context<Self>) {
        let Some(studio) = self.filters().studio.map(|s| s.id) else {
            return;
        };
        self.studio_resume = None;
        if self.lists.resume_studio(studio) {
            self.ensure(cx);
            cx.notify();
        }
    }

    /// Whether the shown studio's works stopped coming on a failure that
    /// waits for a retry.
    pub(crate) fn studio_failed(&self) -> bool {
        self.filters().studio.is_some_and(|s| {
            self.lists
                .studio(s.id)
                .is_some_and(|w| w.failure().is_some() && w.resume_in().is_none())
        })
    }

    /// Reads the genres or the tags, once; a failure reads again after a
    /// back-off.
    fn read_vocab(&mut self, which: Which, cx: &mut Context<Self>) {
        let Some(catalog) = self.services.read(cx).catalog().cloned() else {
            return;
        };
        let (tx, rx) = async_channel::bounded(1);
        let reader = Arc::clone(&catalog);
        match which {
            Which::Genres => {
                self.genres = Vocab::Loading;
                catalog.run(Box::new(move || {
                    let _ = tx.send_blocking(reader.genres().map(Names::Genres));
                }));
            }
            Which::Tags => {
                self.tags = Vocab::Loading;
                catalog.run(Box::new(move || {
                    let _ = tx.send_blocking(reader.tags().map(Names::Tags));
                }));
            }
        }
        let task = cx.spawn(async move |this, cx| {
            // No answer: the runner dropped the job, or the read panicked.
            let answer = match rx.recv().await {
                Ok(answer) => answer.map_err(|e| e.to_string()),
                Err(_) => Err("the read ended without an answer".to_owned()),
            };
            let wait = this
                .update(cx, |this, cx| this.vocab_read(which, answer, cx))
                .ok()
                .flatten();
            if let Some(wait) = wait {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    match which {
                        Which::Genres => this.genres = Vocab::Unread,
                        Which::Tags => this.tags = Vocab::Unread,
                    }
                    this.ensure(cx);
                });
            }
        });
        match which {
            Which::Genres => self.genre_read = Some(task),
            Which::Tags => self.tag_read = Some(task),
        }
    }

    /// Takes a list of names read; returns how long to wait before reading
    /// it again after a failure.
    fn vocab_read(
        &mut self,
        which: Which,
        answer: Result<Names, String>,
        cx: &mut Context<Self>,
    ) -> Option<Duration> {
        cx.notify();
        let name = match which {
            Which::Genres => "genres",
            Which::Tags => "tags",
        };
        match answer {
            Ok(names) => {
                let before = self.key();
                self.vocab_failures.remove(name);
                match names {
                    Names::Genres(genres) => {
                        self.lists.set_vocabulary(Some(&genres), None);
                        self.genres = Vocab::Ready(genres);
                    }
                    Names::Tags(tags) => {
                        self.lists.set_vocabulary(None, Some(&tags));
                        self.tags = Vocab::Ready(tags);
                    }
                }
                // A name not sent until now makes the list shown another.
                self.sync_controls(cx);
                if self.key() != before {
                    self.shown_changed(cx);
                }
                None
            }
            Err(e) => {
                tracing::info!("cannot read the {name}: {e}");
                match which {
                    Which::Genres => self.genres = Vocab::Failed,
                    Which::Tags => self.tags = Vocab::Failed,
                }
                // A list that waited for the names is read without them.
                self.ensure(cx);
                let failures = self.vocab_failures.entry(name).or_default();
                let wait = VOCABULARY_RETRY
                    .saturating_mul(1 << (*failures).min(6))
                    .min(VOCABULARY_RETRY_MAX);
                *failures += 1;
                Some(wait)
            }
        }
    }

    /// What the Year, Season and genres-and-tags controls draw, and the
    /// caption, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn drawn_filters(&self, cx: &App) -> [String; 4] {
        let pick = |s: &Entity<Select>| {
            let s = s.read(cx);
            s.selected()
                .and_then(|ix| s.options().get(ix))
                .map_or_else(String::new, ToString::to_string)
        };
        let c = &self.controls;
        let names = c.names.read(cx).label().map(|l| l.to_string());
        [
            c.year.read(cx).label().to_string(),
            pick(&c.season),
            names.unwrap_or_default(),
            self.caption(cx).to_string(),
        ]
    }

    /// The caption: what the list is, by its order and its filters.
    #[allow(clippy::too_many_lines)] // One part per filter, in the bar's order.
    fn caption(&self, cx: &App) -> SharedString {
        // What is sent, not what was picked: a name not vouched for yet
        // narrows nothing, so it is not said either.
        let f = self.key().filters;
        let mut parts: Vec<SharedString> = Vec::new();
        let arg = |id: &str, value: String| {
            let mut args = FluentArgs::new();
            args.set("value", value);
            cx.t_args(id, &args)
        };
        if let Some(studio) = &f.studio {
            let mut args = FluentArgs::new();
            args.set("name", studio.name.clone());
            parts.push(cx.t_args("discover-caption-studio", &args));
        }
        parts.push(match (&f.search, f.sort) {
            (Some(text), DiscoverSort::Relevance) => {
                let mut args = FluentArgs::new();
                args.set("text", text.clone());
                cx.t_args("discover-caption-relevance", &args)
            }
            (_, DiscoverSort::Relevance | DiscoverSort::Trending) => {
                cx.t("discover-caption-trending")
            }
            (_, DiscoverSort::Popularity) => cx.t("discover-caption-popularity"),
            (_, DiscoverSort::Score) => cx.t("discover-caption-score"),
            (_, DiscoverSort::Newest) => cx.t("discover-caption-newest"),
            (_, DiscoverSort::Title(_)) => cx.t("discover-caption-title"),
        });
        if let Some(text) = f
            .search
            .as_ref()
            .filter(|_| f.sort != DiscoverSort::Relevance)
        {
            let mut args = FluentArgs::new();
            args.set("text", text.clone());
            parts.push(cx.t_args("discover-caption-search", &args));
        }
        // Said by their labels; the names are what is sent.
        let genres = self.genres.ready().unwrap_or_default();
        let tags = self.tags.ready().unwrap_or_default();
        let names: Vec<&str> = f
            .genres
            .iter()
            .map(|n| {
                genres
                    .iter()
                    .find(|g| g.name == *n)
                    .map_or(n.as_str(), |g| &g.label)
            })
            .chain(f.tags.iter().map(|n| {
                tags.iter()
                    .find(|t| t.name == *n)
                    .map_or(n.as_str(), |t| &t.label)
            }))
            .collect();
        let out: Vec<String> = f
            .genres_out
            .iter()
            .map(|n| {
                genres
                    .iter()
                    .find(|g| g.name == *n)
                    .map_or(n.as_str(), |g| &g.label)
            })
            .chain(f.tags_out.iter().map(|n| {
                tags.iter()
                    .find(|t| t.name == *n)
                    .map_or(n.as_str(), |t| &t.label)
            }))
            .map(|n| {
                let mut args = FluentArgs::new();
                args.set("name", n.to_owned());
                cx.t_args("discover-caption-not", &args).to_string()
            })
            .collect();
        let mut names: Vec<String> = names.into_iter().map(str::to_owned).collect();
        names.extend(out);
        if !names.is_empty() {
            parts.push(names.join(", ").into());
        }
        let anime = self.tab == MediaKind::Anime;
        let year = discover::sent_year(self.tab, &f, self.lists.seasons());
        match (f.season.filter(|_| anime), year) {
            (Some(season), Some(year)) => parts.push(season_label(SeasonYear { season, year }, cx)),
            (None, Some(year)) => parts.push(year.to_string().into()),
            (_, None) => {}
        }
        let join = |v: Vec<SharedString>| -> Option<SharedString> {
            (!v.is_empty()).then(|| {
                v.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
                    .into()
            })
        };
        parts.extend(join(
            f.formats.iter().map(|x| cx.t(format_label(*x))).collect(),
        ));
        parts.extend(join(
            f.statuses
                .iter()
                .map(|s| cx.t(status_label(*s, self.tab)))
                .collect(),
        ));
        let a = &f.advanced;
        if let Some(c) = a.country {
            parts.push(arg(
                "discover-caption-country",
                cx.t(filters::country_label(c)).to_string(),
            ));
        }
        if let Some(sources) = join(
            a.sources
                .iter()
                .map(|s| cx.t(super::work_details::source_label(*s)))
                .collect(),
        ) {
            parts.push(arg("discover-caption-adapted", sources.to_string()));
        }
        parts.extend(self.range_parts(&f, cx));
        let presence = if self.lists.tag().viewer.is_some() {
            a.presence
        } else {
            discover::Presence::Any
        };
        match presence {
            discover::Presence::Any => {}
            discover::Presence::Hide => parts.push(cx.t("discover-caption-hide-listed")),
            discover::Presence::Only => parts.push(cx.t("discover-caption-only-listed")),
        }
        if self.studio_failed() {
            parts.push(cx.t("discover-caption-studio-failed"));
        } else if let Some(studio) = &f.studio
            && self.lists.studio(studio.id).is_none_or(|w| !w.complete())
        {
            parts.push(cx.t("discover-caption-studio-loading"));
        }
        if parts.len() == 1 {
            parts.push(cx.t("discover-caption-source"));
        }
        parts.join(" · ").into()
    }

    /// One labelled filter.
    fn labelled(label: SharedString, control: AnyElement, theme: &Theme) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(LABEL_GAP)
            .min_w_0()
            .child(
                div()
                    .h(LABEL_H)
                    .text_size(theme.text.caption)
                    .line_height(relative(theme.line.card))
                    .font_weight(theme.weights.semibold)
                    .text_color(theme.colors.text_sub)
                    .truncate()
                    .child(label),
            )
            .child(div().h(theme.layout.control).child(control))
            .into_any_element()
    }

    /// The header: title and media switch, the filters, and the caption
    /// with the sort, inside the content box.
    fn header(&mut self, cb: ContentBox, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let tab_pick = cx.entity().downgrade();
        let plan = self.header_plan(cb.width, window, cx);
        let height = Self::header_height(&plan, &theme);
        let filters = self.filter_area(&plan, cb.width, window, cx);
        let caption = self.caption(cx);
        let head = div()
            .debug_selector(|| "discover-header".into())
            .h(height)
            .pt(theme.layout.page_top)
            .flex()
            .flex_col()
            .child(
                div()
                    .h(TITLE_H)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(headline(cx.t("discover-title"), cx))
                    .child(media_switch(self.tab, cx, move |tab, cx| {
                        let _ = tab_pick.update(cx, |this, cx| this.set_tab(tab, cx));
                    })),
            )
            .child(div().h(TITLE_GAP))
            .child(filters)
            .child(
                div()
                    .mt(CAPTION_TOP)
                    .h(theme.layout.chip)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(
                        div()
                            .debug_selector(|| "discover-caption".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.text.caption)
                            .line_height(relative(theme.line.card))
                            .text_color(theme.colors.text_muted)
                            .child(caption),
                    )
                    .when(self.studio_failed(), |row| {
                        row.child(Self::studio_retry(cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(theme.spacing.xxs)
                            .text_size(theme.text.caption)
                            .text_color(theme.colors.text_muted)
                            .child(cx.t("discover-sort"))
                            .child(self.controls.sort.clone()),
                    ),
            );
        page_row(cb, head).into_any_element()
    }

    fn card(
        &self,
        rank: Option<SharedString>,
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
        let score = card
            .average_score
            .map(|s| SharedString::from(format!("{s}%")));
        let quick = self.quick_add(ix, card, status.is_some(), cx);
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
        .quick(quick)
        .focus(focus)
        .render(cx)
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
        .into_any_element()
    }

    /// The card's quick action, as the prototype's: "Add to list" puts a
    /// work not in the lists in Planning, through the outbox
    /// ([`Services::add_to_list`]); a listed one says it is in the lists.
    /// Nothing when the work cannot be added now: its page says why.
    fn quick_add(
        &self,
        ix: usize,
        card: &MediaCard,
        listed: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let base = div()
            .h(px(36.0))
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.radii.md)
            .bg(c.overlay_strong)
            .text_color(c.text)
            .text_size(theme.text.caption)
            .font_weight(theme.weights.strong);
        if listed {
            return Some(
                base.debug_selector(move || format!("discover-card-{ix}-in-lists"))
                    .child(cx.t("discover-in-lists"))
                    .into_any_element(),
            );
        }
        let owner = self.services.read(cx).can_add(&card.media).ok()?;
        let add = ListAdd {
            media: card.media.clone(),
            status: tracker::ListStatus::Planning,
            cover: covers::best(&card.cover),
            banner: None,
            owner,
        };
        let services = self.services.clone();
        Some(
            base.id(("discover-card-add", ix))
                .debug_selector(move || format!("discover-card-{ix}-add"))
                .cursor_pointer()
                .hover(move |s| s.bg(c.overlay))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    services.update(cx, |s, cx| s.add_to_list(&add, cx));
                })
                .child(cx.t("discover-add-to-list"))
                .into_any_element(),
        )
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
            .flex_none()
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

    /// A state in place of the grid, as the prototype's panels: an icon,
    /// a title, a line under it and the actions that may help.
    fn panel(
        id: &'static str,
        glyph: Icon,
        title: SharedString,
        hint: Option<SharedString>,
        actions: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        div()
            .debug_selector(move || id.to_owned())
            .w_full()
            .max_w(px(560.0))
            .mx_auto()
            .mt(theme.spacing.lg)
            .p(px(40.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(theme.spacing.md)
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .child(icon(glyph, 28.0, c.text_muted))
            .child(
                div()
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .line_height(relative(theme.line.card))
                    .text_color(c.text)
                    .text_center()
                    .child(title),
            )
            .when_some(hint, |d, h| {
                d.child(
                    div()
                        .debug_selector(|| "discover-hint".into())
                        .text_size(theme.text.caption)
                        .line_height(relative(theme.line.base))
                        .text_color(c.text_muted)
                        .text_center()
                        .child(h),
                )
            })
            .when(!actions.is_empty(), |d| {
                d.child(
                    div()
                        .mt(theme.spacing.sm)
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(theme.spacing.sm)
                        .children(actions),
                )
            })
            .into_any_element()
    }

    fn retry_button(cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let label = div()
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .child(icon(Icon::Refresh, 16.0, theme.colors.text))
            .child(cx.t("discover-retry"));
        action_button("discover-retry", label, ButtonKind::Secondary, cx)
            .debug_selector(|| "discover-retry".into())
            .on_click(cx.listener(|this, _, _, cx| this.retry(cx)))
            .into_any_element()
    }

    fn clear_button(cx: &mut Context<Self>) -> AnyElement {
        action_button(
            "discover-clear-filters",
            cx.t("discover-clear-filters"),
            ButtonKind::Ghost,
            cx,
        )
        .debug_selector(|| "discover-clear-filters".into())
        .on_click(cx.listener(|this, _, _, cx| this.clear_filters(cx)))
        .into_any_element()
    }

    /// The panel for a list that failed.
    fn failure_panel(f: Failure, narrowed: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut actions = Vec::new();
        if f.retryable() {
            actions.push(Self::retry_button(cx));
        }
        if narrowed && f == Failure::Other {
            actions.push(Self::clear_button(cx));
        }
        let (glyph, hint) = match f {
            Failure::Offline => (Icon::Offline, Some(cx.t("discover-offline-hint"))),
            Failure::Unavailable => (Icon::Discover, None),
            Failure::Other => (Icon::Alert, None),
        };
        Self::panel(
            failure_text(f),
            glyph,
            cx.t(failure_text(f)),
            hint,
            actions,
            cx,
        )
    }

    /// What the row after the last cards says, if there is one.
    fn foot(&self) -> Option<Foot> {
        let feed = self.feed()?;
        if feed.loading() {
            return Some(Foot::Loading);
        }
        if let Some(f) = feed.failure() {
            return Some(Foot::Failed(f));
        }
        (!feed.has_more() && feed.items().len() >= MAX_ITEMS).then_some(Foot::Cap)
    }

    /// The row after the last cards, `row_h` tall like every grid row: a
    /// row of placeholders while the next page loads, else what stopped
    /// the list. `first` numbers the placeholders after the cards.
    fn footer(
        foot: Foot,
        grid: Grid,
        row_h: Pixels,
        first: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = div().debug_selector(|| "discover-footer".into());
        if let Foot::Loading = foot {
            let cover_h = grid.cover_height();
            let cards =
                (first..first + grid.cols).map(|ix| Self::skeleton(ix, grid.card, cover_h, cx));
            return pulsing(
                row.child(grid_row(grid, row_h, cards)),
                "discover-more-pulse",
                cx,
            );
        }
        let theme = Theme::get(cx).clone();
        let row = row
            .h(FOOTER_H)
            .flex()
            .items_center()
            .justify_center()
            .gap(theme.spacing.md);
        if let Foot::Failed(f) = foot {
            return row
                .child(muted(cx.t(failure_text(f)), cx))
                .when(f.retryable(), |d| d.child(Self::retry_button(cx)))
                .into_any_element();
        }
        let mut args = FluentArgs::new();
        args.set("count", MAX_ITEMS);
        row.child(muted(cx.t_args("discover-cap", &args), cx))
            .into_any_element()
    }

    /// The screen, laid out in the width it really has: the window less
    /// the sidebar and any docked reader.
    fn body(cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.body_at(size.width, window, cx))
        })
        .size_full()
        .into_any_element()
    }

    /// The header with a state under it, in place of the grid: neither
    /// scrolls.
    fn with_state(
        &mut self,
        cb: ContentBox,
        state: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.header(cb, window, cx);
        div()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header)
            .child(page_row(cb, state))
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
        if self.services.read(cx).catalog().is_none() {
            let panel = Self::failure_panel(Failure::Unavailable, false, cx);
            return self.with_state(cb, panel, window, cx);
        }
        let state = self.feed().map_or(FeedState::Loading, Feed::state);
        let hidden = self.feed().is_some_and(|f| f.hidden() > 0);
        let narrowed = self.filters().narrowed();
        match state {
            FeedState::Loading => {
                // Laid out as the grid will be, row by row, with whole
                // rows of placeholders that pulse.
                let rows: Vec<_> = (0..SKELETON_ROWS)
                    .map(|row| {
                        let cards = (row * grid.cols..(row + 1) * grid.cols)
                            .map(|ix| Self::skeleton(ix, card_w, cover_h, cx));
                        grid_row(grid, row_h, cards)
                    })
                    .collect();
                let skeletons = div()
                    .debug_selector(|| "discover-loading".into())
                    .flex()
                    .flex_col()
                    .children(rows);
                let skeletons = pulsing(skeletons, "discover-pulse", cx);
                return self.with_state(cb, skeletons, window, cx);
            }
            FeedState::Empty => {
                // Works were read, and all of them were left out, or there
                // were none.
                let hint = hidden.then(|| cx.t("discover-hidden"));
                let (id, title) = if narrowed {
                    ("discover-empty", cx.t("discover-empty-filtered"))
                } else {
                    ("discover-empty", cx.t("discover-empty"))
                };
                let actions = if narrowed {
                    vec![Self::clear_button(cx)]
                } else {
                    Vec::new()
                };
                let panel = Self::panel(id, Icon::Search, title, hint, actions, cx);
                return self.with_state(cb, panel, window, cx);
            }
            FeedState::Failed(f) => {
                let panel = Self::failure_panel(f, narrowed, cx);
                return self.with_state(cb, panel, window, cx);
            }
            FeedState::Ready => {}
        }
        let cards = self.cards();
        // Only the cards the policy allows are laid out and walked by the
        // arrow keys. The lists are already held to the policy: this guards
        // the drawing itself, should the grid ever draw from something
        // older.
        let adult = Self::tag_of(&self.services, cx).adult;
        let shown: Rc<Vec<usize>> = Rc::new(allowed_indices(&cards, adult));
        if shown.is_empty() {
            // Nothing the policy allows: as an empty list, never an empty
            // grid, which would draw no header either.
            let hint = Some(cx.t("discover-hidden"));
            let panel = Self::panel(
                "discover-empty",
                Icon::Search,
                cx.t("discover-empty"),
                hint,
                Vec::new(),
                cx,
            );
            return self.with_state(cb, panel, window, cx);
        }
        let card_rows = grid.rows(shown.len());
        let (cols, len) = (grid.cols, shown.len());
        let header_h = Self::header_height(&self.header_plan(cb.width, window, cx), &theme);
        let ranked = ranks(self.key().filters.sort);
        self.focus.follow(cols, &self.grid, window);
        let overlay = Overlay {
            view: cx.entity().downgrade(),
            cb,
            header: header_h,
        };
        // The footer is one more row, there only when it says something,
        // not bottom padding: the list draws only the rows that start
        // above its bottom padding, so a padded list would leave its last
        // rows out while they scroll in.
        let foot = self.foot();
        let list = uniform_list(
            "discover-grid",
            card_rows + usize::from(foot.is_some()),
            cx.processor(move |this, range: Range<usize>, window, cx| {
                // The last row coming into view reads the next page, once
                // this frame is drawn.
                let wants_more = this
                    .feed()
                    .is_some_and(|f| f.has_more() && !f.loading() && f.failure().is_none());
                if range.end >= card_rows && wants_more {
                    cx.defer_in(window, |this, _, cx| this.load_more(cx));
                }
                range
                    .map(|row| {
                        if let Some(foot) = foot.filter(|_| row == card_rows) {
                            let footer = Self::footer(foot, grid, row_h, len, cx);
                            return page_row(cb, footer).h(row_h).into_any_element();
                        }
                        let items: Vec<_> = row_places(row, cols, len)
                            .map(|place| {
                                let ix = shown[place];
                                let focus = this.focus.handle(place, cx);
                                let rank =
                                    ranked.then(|| SharedString::from(format!("#{}", place + 1)));
                                this.card(rank, ix, &cards[ix], card_w, focus, cx)
                            })
                            .collect();
                        page_row(cb, grid_row(grid, row_h, items))
                            .h(row_h)
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .with_decoration(overlay)
        .track_scroll(&self.grid)
        .pt(header_h)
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
            .child(super::scrollbar::scrollbar(
                "discover-grid",
                self.smooth.handle(),
                smooth_scroll(&self.smooth, list),
            ))
            .into_any_element()
    }
}

/// `el`, pulsing unless motion is reduced.
fn pulsing(el: gpui::Div, id: &'static str, cx: &App) -> AnyElement {
    if cx.reduce_motion() {
        return el.into_any_element();
    }
    el.with_animation(id, gpui::Animation::new(PULSE).repeat(), |d, t| {
        d.opacity(0.55 + 0.45 * (t * std::f32::consts::PI).sin())
    })
    .into_any_element()
}

/// One row of the grid: each card at its column's exact place, so a
/// rounded card width never adds up along the row and the columns line up
/// from row to row.
fn grid_row(grid: Grid, row_h: Pixels, cards: impl IntoIterator<Item = AnyElement>) -> gpui::Div {
    #[allow(clippy::cast_precision_loss)] // A handful of columns.
    let cells = cards.into_iter().enumerate().map(move |(col, card)| {
        div()
            .absolute()
            .top(LIFT_ROOM)
            .left((grid.card + grid.gap) * col as f32)
            .child(card)
    });
    div().relative().w_full().h(row_h).children(cells)
}

/// The places of grid row `row`, `cols` to a row, among `len` cards.
fn row_places(row: usize, cols: usize, len: usize) -> Range<usize> {
    let start = (row * cols).min(len);
    start..(start + cols).min(len)
}

/// The indices of the cards `adult` allows, in order: the grid lays out
/// and the arrow keys walk only these.
fn allowed_indices(cards: &[MediaCard], adult: AdultContent) -> Vec<usize> {
    cards
        .iter()
        .enumerate()
        .filter(|(_, c)| discover::allowed(c, adult))
        .map(|(ix, _)| ix)
        .collect()
}

/// The text of a failure; also the id of its panel.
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
        div().id("discover").size_full().child(Self::body(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        time::UNIX_EPOCH,
    };

    use gpui::{Focusable as _, TestAppContext, VisualTestContext};
    use tracker::{AdultContent, DiscoverList, Error, ListStatus, RemoteId, fake};

    use crate::ui::layout::testing::Beside;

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

    // 2026-12-18T12:00:00Z: Fall 2026, by calendar quarter.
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
        fake.set_tags(&[("Time Skip", false), ("Adult tag", true)]);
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

    fn settle_in(cx: &mut VisualTestContext) {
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

    /// A view that starts its trending views from `trending`.
    fn sharing(
        f: &Fixture,
        trending: &Entity<Trending>,
        cx: &mut TestAppContext,
    ) -> Entity<DiscoverView> {
        cx.new(|cx| {
            let mut v = build(f, cx);
            v.share_trending(trending.clone(), cx);
            v
        })
    }

    #[gpui::test]
    fn the_trending_view_waits_for_the_shared_list_and_starts_from_it(cx: &mut TestAppContext) {
        use crate::services::{catalog::Job, discover::MIN_SHARED};
        let jobs: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
        let queue = jobs.clone();
        let f = fixture_on(
            None,
            Arc::new(move |job| queue.lock().unwrap().push(job)),
            cx,
        );
        let last = MIN_SHARED as u64 + 4;
        anime(&f, 1..=last);
        f.fake
            .put_work(RemoteKind::Manga, 900, "Paper Kites", false);
        let trending = cx.new(|cx| Trending::new(f.services.clone(), cx));
        let view = sharing(&f, &trending, cx);
        let run_all = |cx: &mut TestAppContext| loop {
            let ready: Vec<Job> = std::mem::take(&mut *jobs.lock().unwrap());
            if ready.is_empty() {
                break;
            }
            for job in ready {
                job();
            }
            cx.run_until_parked();
        };
        show(&view, cx);
        view.read_with(cx, |v, _| {
            assert!(!v.reading(), "no read of its own while the shared one runs");
        });
        run_all(cx);
        let kinds: Vec<_> = f.fake.browses().iter().map(|q| q.kind).collect();
        assert_eq!(kinds, [None], "the shared read alone");
        assert_eq!(ids(&view, cx), (1..=last).collect::<Vec<u64>>());
        // The manga tab: one manga is too few, so it reads its own list.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle(cx);
        run_all(cx);
        let kinds: Vec<_> = f.fake.browses().iter().map(|q| q.kind).collect();
        assert_eq!(kinds, [None, Some(RemoteKind::Manga)]);
        assert_eq!(ids(&view, cx), [900]);
        // Another order on the anime tab is Discover's own list.
        view.update(cx, |v, cx| {
            v.set_tab(MediaKind::Anime, cx);
            v.set_sort(DiscoverSort::Score, cx);
        });
        settle(cx);
        run_all(cx);
        assert_eq!(f.fake.browses().len(), 3);
        assert_eq!(f.fake.browses()[2].kind, Some(RemoteKind::Anime));
    }

    #[gpui::test]
    fn an_old_shared_list_leaves_the_view_to_read_its_own(cx: &mut TestAppContext) {
        use crate::services::{discover::MIN_SHARED, trending::SHARE_FOR};
        let f = fixture(None, cx);
        anime(&f, 1..=MIN_SHARED as u64 + 4);
        let trending = cx.new(|cx| Trending::new(f.services.clone(), cx));
        // Home read it a while ago.
        trending.update(cx, Trending::want);
        cx.run_until_parked();
        cx.executor()
            .advance_clock(SHARE_FOR + Duration::from_secs(1));
        let view = sharing(&f, &trending, cx);
        show(&view, cx);
        let kinds: Vec<_> = f.fake.browses().iter().map(|q| q.kind).collect();
        assert_eq!(kinds, [None, Some(RemoteKind::Anime)], "read afresh");
        assert_eq!(ids(&view, cx).len(), MIN_SHARED + 4);
    }

    #[gpui::test]
    fn an_unrelated_services_event_leaves_the_list_where_it_is(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        let view = headless(&f, cx);
        show(&view, cx);
        settle(cx);
        let reads = f.fake.count("browse");
        status_changed(&f, cx);
        view.read_with(cx, |v, _| {
            assert!(v.debounce.is_none(), "the title order changed nothing");
        });
        settle(cx);
        assert_eq!(f.fake.count("browse"), reads, "nothing read again");
        assert_eq!(ids(&view, cx), [1, 2, 3]);
    }

    #[gpui::test]
    fn a_failed_shared_list_leaves_the_view_to_read_its_own(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake
            .fail_next(tracker::Error::Transport("offline".into()));
        let trending = cx.new(|cx| Trending::new(f.services.clone(), cx));
        let view = sharing(&f, &trending, cx);
        show(&view, cx);
        // The failed shared read, then its own.
        assert_eq!(f.fake.count("browse"), 2);
        let kinds: Vec<_> = f.fake.browses().iter().map(|q| q.kind).collect();
        assert_eq!(
            kinds,
            [Some(RemoteKind::Anime)],
            "its own after the failure"
        );
        assert_eq!(ids(&view, cx), [1, 2, 3]);
    }

    #[gpui::test]
    fn nothing_is_read_while_the_screen_is_hidden(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        let view = headless(&f, cx);
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(
                (v.tab(), v.filters()),
                (MediaKind::Anime, Filters::default())
            );
        });
        assert_eq!(f.fake.count("browse"), 0, "built hidden");
        status_changed(&f, cx);
        let reads =
            |f: &Fixture| f.fake.count("browse") + f.fake.count("genres") + f.fake.count("tags");
        assert_eq!(reads(&f), 0);

        show(&view, cx);
        assert_eq!(f.fake.count("browse"), 1);
        assert_eq!(f.fake.count("genres"), 1);
        assert_eq!(f.fake.count("tags"), 1);
        assert_eq!(ids(&view, cx), [1, 2, 3]);

        view.update(cx, |v, cx| {
            v.set_visible(false, cx);
            v.set_sort(DiscoverSort::Score, cx);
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
    fn tabs_and_filters_switch_and_come_back_from_memory(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        f.fake
            .put_work(RemoteKind::Manga, 10, "Ember Library", false);
        let view = headless(&f, cx);
        show(&view, cx);
        assert_eq!(ids(&view, cx), [1, 2]);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            (last.list, last.filters.sort),
            (DiscoverList::Browse, Some(DiscoverSort::Trending))
        );

        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle(cx);
        assert_eq!(ids(&view, cx), [10]);
        assert_eq!(
            f.fake.browses().pop().unwrap().kind,
            Some(RemoteKind::Manga)
        );

        // Back on anime: shown at once, from memory.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        assert_eq!(ids(&view, cx), [1, 2]);
        settle(cx);
        assert_eq!(f.fake.count("browse"), 2);

        view.update(cx, |v, cx| {
            v.update_filters(
                |f| {
                    f.sort = DiscoverSort::Popularity;
                    f.season = Some(Season::Spring);
                    f.statuses = vec![tracker::ReleaseStatus::NotYetReleased];
                },
                cx,
            );
        });
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.sort, Some(DiscoverSort::Popularity));
        assert_eq!(
            (last.filters.season, last.filters.year),
            (Some(Season::Spring), Some(2026)),
            "a season without a year is the last of that name that started"
        );
        view.read_with(cx, |v, cx| {
            assert_eq!(
                v.caption(cx),
                "Most popular · Spring 2026 · Not yet released"
            );
            assert_eq!(drawn_year(&v.controls.year, cx), "2026");
        });

        // Each tab keeps its own filters.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        view.read_with(cx, |v, _| assert_eq!(v.filters(), Filters::default()));
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        view.read_with(cx, |v, _| {
            assert_eq!(v.filters().sort, DiscoverSort::Popularity);
        });
        settle(cx);
        assert_eq!(f.fake.count("browse"), 3, "nothing read twice");
    }

    #[gpui::test]
    fn typing_a_search_reads_once_it_settles_best_match_first(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake.put_work(RemoteKind::Anime, 4, "Kite Season", false);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert_eq!(f.fake.count("browse"), 1);
        let field = view.read_with(cx, |v, _| v.controls.search.clone());
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        // Keys further apart than the switch debounce, closer than the
        // search's: the search waits for the word.
        let gap = SEARCH_DEBOUNCE * 2 / 3;
        assert!(gap > DEBOUNCE);
        for ch in ["k", "i", "t", "e"] {
            cx.simulate_input(ch);
            cx.executor().advance_clock(gap);
            cx.run_until_parked();
            view.read_with(cx, |v, _| assert_eq!(v.filters().search, None, "{ch}"));
        }
        assert_eq!(f.fake.count("browse"), 1, "not while typing");
        cx.executor()
            .advance_clock(SEARCH_DEBOUNCE.saturating_sub(gap));
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.filters().search.as_deref(), Some("kite"));
        });
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(f.fake.count("browse"), 2, "one read for the word");
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            (last.filters.search.as_deref(), last.filters.sort),
            (Some("kite"), Some(DiscoverSort::Relevance))
        );
        assert_eq!(ids(&view, cx), [4]);
        view.read_with(cx, |v, cx| {
            assert_eq!(v.caption(cx), "Best matches for “kite” · from the tracker");
            assert_eq!(v.sorts()[0], DiscoverSort::Relevance);
        });
        // The same search holds on the other tab.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        view.read_with(cx, |v, _| {
            assert_eq!(v.filters().search.as_deref(), Some("kite"));
        });
        // Escape clears it, at once.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |v, _| {
            assert_eq!(
                (v.filters().search, v.filters().sort),
                (None, DiscoverSort::Trending)
            );
        });
    }

    #[gpui::test]
    fn the_filter_selects_narrow_the_list(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(b.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        // Year: the newest offered is the next year, then this one.
        click(cx, "discover-year");
        click(cx, "discover-year-year-2026");
        click(cx, "discover-format");
        click(cx, "discover-format-option-0-2");
        click(cx, "discover-status");
        click(cx, "discover-status-option-0-0");
        // A checklist stays open for more picks; its trigger closes it.
        click(cx, "discover-status");
        click(cx, "discover-sort");
        click(cx, "discover-sort-option-2");
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.year, Some(2026));
        assert_eq!(last.filters.formats, [MediaFormat::Movie]);
        assert_eq!(last.filters.statuses, [tracker::ReleaseStatus::Releasing]);
        assert_eq!(last.filters.sort, Some(DiscoverSort::Score));
        view.read_with(cx, |v, cx| {
            assert_eq!(v.caption(cx), "Top rated · 2026 · Movie · Airing");
        });
        assert!(cx.debug_bounds("discover-empty").is_some(), "no movie airs");
        assert!(
            cx.debug_bounds("discover-filters").is_some(),
            "the filters stay"
        );
        // Clearing takes every filter away but keeps the order picked.
        click(cx, "discover-clear-filters");
        view.read_with(cx, |v, _| {
            assert_eq!(
                v.filters(),
                Filters {
                    sort: DiscoverSort::Score,
                    ..Filters::default()
                }
            );
        });
        settle(cx);
        assert_eq!(ids(&view, cx), [1, 2]);
    }

    /// What the Year control draws: the year, "Any" or "Upcoming".
    fn drawn_year(year: &Entity<YearPicker>, cx: &App) -> String {
        year.read(cx).label().to_string()
    }

    /// What a select draws: its chosen option, or "Any".
    fn drawn(select: &Entity<Select>, cx: &App) -> String {
        let s = select.read(cx);
        s.selected()
            .and_then(|ix| s.options().get(ix))
            .map_or_else(String::new, ToString::to_string)
    }

    #[gpui::test]
    fn the_year_quick_picks_set_the_filters_they_say(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(b.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        // Upcoming: not yet released, in any year, and said so.
        click(cx, "discover-year");
        let menu = cx.debug_bounds("discover-year-menu").expect("the menu");
        assert!(menu.bottom() <= px(600.0), "inside the window: {menu:?}");
        click(cx, "discover-year-upcoming");
        settle_in(cx);
        let sent = f.fake.browses().pop().unwrap().filters;
        assert_eq!(
            (sent.year, sent.season, sent.statuses),
            (None, None, vec![tracker::ReleaseStatus::NotYetReleased])
        );
        view.read_with(cx, |v, cx| {
            assert_eq!(drawn_year(&v.controls.year, cx), "Upcoming");
            assert_eq!(v.caption(cx), "Trending now · Not yet released");
            let chips: Vec<String> = v.chips(cx).iter().map(|c| c.label.to_string()).collect();
            assert_eq!(chips, ["Status: Not yet released"]);
        });
        // This year: the current one, and Upcoming's status goes.
        click(cx, "discover-year");
        click(cx, "discover-year-this-year");
        settle_in(cx);
        let sent = f.fake.browses().pop().unwrap().filters;
        assert_eq!((sent.year, sent.statuses.is_empty()), (Some(2026), true));
        view.read_with(cx, |v, cx| {
            assert_eq!(v.caption(cx), "Trending now · 2026");
        });
        // The menu opens on it, in view, in the narrow window.
        click(cx, "discover-year");
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        let list = cx.debug_bounds("discover-year-list").expect("the list");
        let row = cx.debug_bounds("discover-year-year-2026").expect("the row");
        assert!(row.top() >= list.top() && row.bottom() <= list.bottom() + px(0.5));
        // Any clears it.
        click(cx, "discover-year-any");
        view.read_with(cx, |v, _| assert_eq!(v.filters(), Filters::default()));

        // Upcoming, then a season: the season's year, without the status
        // Upcoming stood for; then Any reads back as Any.
        click(cx, "discover-year");
        click(cx, "discover-year-upcoming");
        click(cx, "discover-season");
        click(cx, "discover-season-option-2");
        settle_in(cx);
        let sent = f.fake.browses().pop().unwrap().filters;
        assert_eq!(
            (sent.season, sent.year, sent.statuses),
            (Some(Season::Spring), Some(2026), vec![])
        );
        view.read_with(cx, |v, cx| {
            assert_eq!(drawn_year(&v.controls.year, cx), "2026");
            assert_eq!(v.caption(cx), "Trending now · Spring 2026");
        });
        click(cx, "discover-year");
        click(cx, "discover-year-any");
        view.read_with(cx, |v, cx| {
            assert_eq!(drawn_year(&v.controls.year, cx), "Any");
            assert_eq!(v.filters(), Filters::default());
        });
    }

    #[gpui::test]
    fn a_season_shows_the_year_it_is_sent_with(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(b.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let pick = |cx: &mut VisualTestContext, select: &'static str, option: &str| {
            click(cx, select);
            // Selectors are static; a test may leak a few.
            click(cx, format!("{select}-{option}").leak());
            settle_in(cx);
        };
        // The Year control, the caption and the query agree.
        let check = |cx: &mut VisualTestContext, year: &str, caption: &str| {
            let sent = f.fake.browses().pop().unwrap().filters;
            view.read_with(cx, |v, cx| {
                assert_eq!(drawn_year(&v.controls.year, cx), year, "{caption}");
                assert_eq!(v.caption(cx), caption);
                let shown = year.parse::<u16>().ok();
                assert_eq!(sent.year, shown, "{caption}");
                assert_eq!(v.filters().year, shown, "{caption}: filled in");
            });
        };
        view.read_with(cx, |v, cx| {
            assert_eq!(drawn_year(&v.controls.year, cx), "Any");
        });
        // 2026-12-18, Year "Any": each season is its last start.
        for (ix, year, caption) in [
            (4, "2026", "Trending now · Fall 2026"),
            (3, "2026", "Trending now · Summer 2026"),
            (2, "2026", "Trending now · Spring 2026"),
            (1, "2026", "Trending now · Winter 2026"),
        ] {
            // From no year each time: "Any" also drops the season.
            pick(cx, "discover-year", "any");
            view.read_with(cx, |v, _| assert_eq!(v.filters().season, None));
            pick(cx, "discover-season", &format!("option-{ix}"));
            check(cx, year, caption);
        }
        // Changing the year keeps the season: options run 2027, 2026,
        // 2025...
        pick(cx, "discover-year", "year-2025");
        check(cx, "2025", "Trending now · Winter 2025");
        // Another season keeps the year picked.
        pick(cx, "discover-season", "option-4");
        check(cx, "2025", "Trending now · Fall 2025");
        // No season keeps the year alone.
        pick(cx, "discover-season", "option-0");
        check(cx, "2025", "Trending now · 2025");
        // A season, then "Any" year: both go.
        pick(cx, "discover-season", "option-4");
        pick(cx, "discover-year", "any");
        view.read_with(cx, |v, cx| {
            assert_eq!((v.filters().year, v.filters().season), (None, None));
            assert_eq!(drawn(&v.controls.season, cx), "Any");
            assert_eq!(v.caption(cx), "Trending now · from the tracker");
        });
        // Manga keeps its own filters and has no season.
        pick(cx, "discover-season", "option-4");
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle_in(cx);
        view.read_with(cx, |v, cx| {
            assert_eq!(v.filters(), Filters::default());
            assert_eq!(drawn_year(&v.controls.year, cx), "Any");
        });
        assert!(cx.debug_bounds("discover-season").is_none());
        pick(cx, "discover-year", "year-2026");
        view.read_with(cx, |v, cx| {
            assert_eq!(v.filters().year, Some(2026));
            assert_eq!(v.caption(cx), "Trending now · 2026");
        });
        // Back on anime, from memory: the season and its year as left.
        let reads = f.fake.count("browse");
        view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
        settle_in(cx);
        assert_eq!(f.fake.count("browse"), reads, "nothing read again");
        view.read_with(cx, |v, cx| {
            assert_eq!(drawn_year(&v.controls.year, cx), "2026");
            assert_eq!(v.caption(cx), "Trending now · Fall 2026");
            assert_eq!(
                (v.filters().season, v.filters().year),
                (Some(Season::Fall), Some(2026))
            );
        });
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
            view.update(cx, |v, cx| {
                v.update_filters(|f| f.genres = vec![name.clone()], cx);
            });
            cx.executor().advance_clock(DEBOUNCE / 10);
            cx.run_until_parked();
        }
        settle(cx);
        let reads = f.fake.count("browse") - before;
        assert!((1..=2).contains(&reads), "{reads} reads");
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genres, ["Genre 29"]);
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
        let kinds: Vec<_> = f.fake.browses().iter().filter_map(|q| q.kind).collect();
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
            assert_eq!(v.genres, Vocab::Failed);
        });
        dropping.store(false, Ordering::SeqCst);
        view.update(cx, DiscoverView::retry);
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), [1, 2]);
        cx.executor().advance_clock(VOCABULARY_RETRY);
        cx.run_until_parked();
        view.read_with(cx, |v, cx| assert_eq!(v.genre_names(cx), ["Drama"]));
    }

    #[test]
    fn the_grid_lays_out_and_walks_only_the_cards_the_policy_allows() {
        use tracker::Tracker as _;
        let fake = CatalogFake::new();
        for (id, adult) in [(1, false), (2, true), (3, false), (4, false)] {
            fake.put_work(RemoteKind::Anime, id, "Work", adult);
        }
        let cards = fake
            .browse(
                None,
                &tracker::BrowseQuery {
                    kind: Some(RemoteKind::Anime),
                    list: DiscoverList::Trending,
                    filters: tracker::DiscoverFilters::default(),
                    adult: AdultContent::Include,
                    page: tracker::PageRequest::first(5),
                },
            )
            .unwrap()
            .items;
        let shown = allowed_indices(&cards, AdultContent::Exclude);
        assert_eq!(shown, [0, 2, 3]);
        assert_eq!(allowed_indices(&cards, AdultContent::Include), [0, 1, 2, 3]);
        // Rows are made of allowed cards only: no hole where one was left
        // out, and the arrow keys count only these.
        let rows: Vec<Vec<usize>> = (0..2)
            .map(|r| row_places(r, 2, shown.len()).map(|p| shown[p]).collect())
            .collect();
        assert_eq!(rows, [vec![0, 2], vec![3]]);
        assert_eq!(layout::grid_step(1, "down", 2, shown.len()), Some(2));
        assert_eq!(
            layout::grid_step(2, "right", 2, shown.len()),
            Some(2),
            "the last allowed card"
        );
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
        assert!(cx.debug_bounds("discover-hint").is_some());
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
    fn a_grid_that_overflows_has_a_scrollbar(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=60);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        let grid = cx.debug_bounds("discover-grid-scrollbar").expect("a bar");
        let view_right = cx.update(|window, _| window.viewport_size().width);
        assert!(grid.right() <= view_right, "{grid:?}");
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
        // The filters stack one to a row there; every one still fits.
        for s in [
            "discover-filters",
            "discover-search",
            "discover-status",
            "discover-sort",
        ] {
            let b = cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
            assert!(
                b.left() >= area.0 && b.right() <= area.1 + px(0.5),
                "{s}: {b:?} {area:?}"
            );
        }
        // Past the header, which scrolls away, the first card shows.
        let header = cx.debug_bounds("discover-header").unwrap().size.height;
        discover.update(cx, |v, _| {
            v.grid
                .0
                .borrow()
                .base_handle
                .set_offset(gpui::point(px(0.0), -header));
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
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
    fn loading_shows_whole_rows_of_skeletons_and_empty_says_so(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(1100.0), px(1000.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        // Drawn before the read's answer is taken.
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let cb = ContentBox::new(px(1100.0), px(1100.0), &theme);
        let grid = Grid::covers(cb.width, CARD_MIN, &theme);
        assert!(grid.cols > 1);
        let skeleton = |ix: usize, cx: &mut VisualTestContext| {
            let selector: &'static str = format!("discover-skeleton-{ix}").leak();
            cx.debug_bounds(selector)
        };
        let drawn: Vec<_> = (0..256).map_while(|ix| skeleton(ix, cx)).collect();
        // Exactly the grid's rows: one card more in a row, or a row cut
        // short, fails.
        assert_eq!(drawn.len(), SKELETON_ROWS * grid.cols, "{drawn:?}");
        for (ix, b) in drawn.iter().enumerate() {
            let (row, col) = (ix / grid.cols, ix % grid.cols);
            let first = drawn[row * grid.cols];
            assert!(
                (b.top() - first.top()).abs() < px(0.5),
                "{ix} is in row {row}"
            );
            #[allow(clippy::cast_precision_loss)]
            let left = cb.pad + (grid.card + grid.gap) * col as f32;
            assert!((b.left() - left).abs() < px(0.5), "{ix}: {b:?}");
            assert!((b.size.width - grid.card).abs() < px(0.5));
        }
        assert!(
            drawn[grid.cols].top() > drawn[0].bottom(),
            "the next row starts below"
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-skeleton-0").is_none());
        assert!(cx.debug_bounds("discover-empty").is_some());
        assert!(
            cx.debug_bounds("discover-hint").is_none(),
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
        view.update(cx, |v, cx| v.set_sort(DiscoverSort::Score, cx));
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
            assert_eq!(v.genre_names(cx), ["Drama"]);
            assert_eq!(v.tag_names(cx), ["Time Skip"], "no adult tag offered");
            assert_eq!(v.feed().unwrap().hidden(), 1);
        });
        // Not even when asked for directly: the request leaves them out.
        view.update(cx, |v, cx| {
            v.update_filters(
                |f| {
                    f.toggle_genre("Adult only");
                    f.toggle_tag("Adult tag");
                    f.toggle_tag("Time Skip");
                },
                cx,
            );
        });
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            (last.filters.genres.len(), last.filters.tags.as_slice()),
            (0, &["Time Skip".to_owned()][..])
        );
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
    fn a_genre_no_longer_offered_stays_picked_as_not_applied(cx: &mut TestAppContext) {
        use filters::ChipLook;
        let f = fixture(Some(session(Some(true))), cx);
        anime(&f, 1..=1);
        f.fake.set_genres(&[("Drama", false), ("Adult only", true)]);
        let view = headless(&f, cx);
        show(&view, cx);
        view.update(cx, |v, cx| {
            v.update_filters(
                |f| {
                    f.toggle_genre("Adult only");
                    f.toggle_genre("Drama");
                    f.toggle_tag("Adult tag");
                },
                cx,
            );
        });
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            last.filters.genres,
            ["Adult only", "Drama"],
            "the account allows it"
        );
        assert_eq!(last.filters.tags, ["Adult tag"]);
        let looks = |view: &Entity<DiscoverView>, cx: &mut TestAppContext| {
            view.read_with(cx, |v, cx| {
                v.chips(cx)
                    .into_iter()
                    .map(|c| (c.label.to_string(), c.look, c.not_applied()))
                    .collect::<Vec<_>>()
            })
        };
        assert!(
            looks(&view, cx)
                .iter()
                .all(|(_, l, why)| *l == ChipLook::In && why.is_none()),
            "{:?}",
            looks(&view, cx)
        );
        f.shared.set(None);
        status_changed(&f, cx);
        // Still picked, never silently dropped: shown as not applied, with
        // the reason, while the list leaves them out.
        view.read_with(cx, |v, _| {
            assert_eq!(v.filters().genres, ["Adult only", "Drama"]);
            assert_eq!(v.filters().tags, ["Adult tag"]);
        });
        let refused = Some("discover-chip-not-applied");
        assert_eq!(
            looks(&view, cx),
            [
                ("Adult only".to_owned(), ChipLook::NotApplied, refused),
                ("Drama".to_owned(), ChipLook::In, None),
                ("Adult tag".to_owned(), ChipLook::NotApplied, refused),
            ]
        );
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genres, ["Drama"]);
        assert_eq!(last.filters.tags, Vec::<String>::new());
        // The tooltip says why, in every language.
        let why = cx.update(|cx| cx.t("discover-chip-not-applied").to_string());
        assert!(why.contains("content settings"), "{why}");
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
        for sort in [
            DiscoverSort::Score,
            DiscoverSort::Popularity,
            DiscoverSort::Trending,
        ] {
            view.update(cx, |v, cx| v.set_sort(sort, cx));
            settle(cx);
        }
        assert_eq!(f.fake.count("genres"), 1, "not on every switch");
        cx.executor().advance_clock(VOCABULARY_RETRY);
        cx.run_until_parked();
        assert_eq!(f.fake.count("genres"), 2);
        view.read_with(cx, |v, cx| assert_eq!(v.genre_names(cx), ["Drama"]));
    }

    #[gpui::test]
    fn the_seasonal_list_moves_on_when_the_season_ends(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=1);
        // 2027-03-31T23:59:00Z, a minute before Spring 2027.
        let now = Rc::new(Cell::new(1_806_537_540));
        let clock = now.clone();
        let view = cx.new(|cx| build_at(&f, clock, cx));
        view.update(cx, |v, cx| {
            v.update_filters(|f| f.season = Some(Season::Spring), cx);
        });
        show(&view, cx);
        let year = |f: &Fixture| f.fake.browses().pop().unwrap().filters.year;
        assert_eq!(year(&f), Some(2026));
        now.set(1_806_537_600);
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(year(&f), Some(2027), "this spring, once it began");
        view.read_with(cx, |v, cx| {
            assert_eq!(drawn_year(&v.controls.year, cx), "2027");
            assert_eq!(v.caption(cx), "Trending now · Spring 2027");
        });
    }

    /// Draws Discover from the view cache, as the app's root does.
    struct Cached(Entity<DiscoverView>);

    impl Render for Cached {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0
                .clone()
                .cached(gpui::StyleRefinement::default().size_full())
        }
    }

    #[gpui::test]
    fn a_filter_picked_redraws_the_cached_screen(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        f.fake.set_genres(&[("Drama", false)]);
        let discover = cx.new(|cx| build(&f, cx));
        let inner = discover.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Cached(inner));
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        discover.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-card-1").is_some());
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(b.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        // The genres arrived after the first frame: the control offers them.
        click(cx, "discover-names");
        assert!(cx.debug_bounds("discover-names-option-0-0").is_some());
        click(cx, "discover-format");
        click(cx, "discover-format-option-0-2");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        assert!(cx.debug_bounds("discover-card-1").is_none(), "redrawn");
        assert!(cx.debug_bounds("discover-empty").is_some());
    }

    #[gpui::test]
    fn genres_and_tags_picked_in_their_control_narrow_the_list(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake
            .edit_card(2, |c| c.genres = vec!["Mystery".into(), "Drama".into()]);
        f.fake.tag_work(2, &["Time Skip"]);
        f.fake.tag_work(3, &["Time Skip"]);
        f.fake.set_genres(&[("Drama", false), ("Mystery", false)]);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(b.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        click(cx, "discover-names");
        click(cx, "discover-names-option-0-1");
        click(cx, "discover-names-option-1-0");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            assert_eq!(v.filters().genres, ["Mystery"]);
            assert_eq!(v.filters().tags, ["Time Skip"]);
            assert_eq!(v.caption(cx), "Trending now · Mystery, Time Skip");
        });
        assert_eq!(ids(&view, cx), [2]);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(
            (last.filters.genres.as_slice(), last.filters.tags.as_slice()),
            (&["Mystery".to_owned()][..], &["Time Skip".to_owned()][..])
        );
        click(cx, "discover-names-clear");
        assert_eq!(ids(&view, cx), [1, 2, 3], "from memory");
    }

    #[gpui::test]
    fn cards_say_their_format_and_count_or_release(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        f.fake.put_work(RemoteKind::Anime, 1, "Kite Season", false);
        f.fake
            .put_work(RemoteKind::Manga, 2, "Ember Library", false);
        f.fake.edit_card(1, |c| c.format = Some(MediaFormat::Tv));
        f.fake.edit_card(2, |c| c.format = Some(MediaFormat::Manga));
        let view = headless(&f, cx);
        show(&view, cx);
        let mut anime = view.read_with(cx, |v, _| v.cards()[0].clone());
        cx.update(|cx| {
            assert_eq!(card_meta(&anime, cx), "TV · 12 episodes");
            anime.media.episodes = None;
            anime.season = Some(Season::Winter);
            anime.season_year = Some(2027);
            assert_eq!(card_meta(&anime, cx), "TV · Winter 2027");
        });
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle(cx);
        let mut manga = view.read_with(cx, |v, _| v.cards()[0].clone());
        cx.update(|cx| {
            assert_eq!(card_meta(&manga, cx), "Manga · publishing");
            manga.status = None;
            assert_eq!(card_meta(&manga, cx), "Manga · 40 chapters");
        });
    }

    #[gpui::test]
    fn the_arrow_keys_walk_the_grid(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=12);
        let (view, cx) = windowed(&f, cx);
        cx.simulate_resize(gpui::size(px(1100.0), px(1000.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let cols = Grid::covers(
            ContentBox::new(px(1100.0), px(1100.0), &theme).width,
            CARD_MIN,
            &theme,
        )
        .cols;
        view.update_in(cx, |v, window, cx| {
            let h = v.focus.handle(0, cx);
            window.focus(&h, cx);
        });
        cx.simulate_keystrokes("right down");
        let at = view.update_in(cx, |v, window, _| v.focus.focused(window));
        assert_eq!(at, Some(1 + cols));
        cx.simulate_keystrokes("end");
        let at = view.update_in(cx, |v, window, _| v.focus.focused(window));
        assert_eq!(at, Some(11));
    }

    /// The content box `discover` gets beside a sidebar `side` wide in a
    /// window `w` wide.
    fn beside_sidebar<'a>(
        f: &Fixture,
        w: f32,
        h: f32,
        cx: &'a mut TestAppContext,
    ) -> (Entity<DiscoverView>, Pixels, &'a mut VisualTestContext) {
        let side = cx.update(|cx| {
            let theme = Theme::get(cx).clone();
            crate::ui::sidebar::width_at(px(w), &theme)
        });
        let discover = cx.new(|cx| build(f, cx));
        let screen = discover.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Beside {
            left: side,
            right: px(0.0),
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(w), px(h)));
        discover.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        (discover, side, cx)
    }

    #[gpui::test]
    fn on_a_wide_window_everything_sits_centred_in_the_box(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=40);
        let (_, side, cx) = beside_sidebar(&f, 2560.0, 1440.0, cx);
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let area = px(2560.0) - side;
        let cb = ContentBox::new(area, px(2560.0), &theme);
        assert_eq!(cb.width, theme.layout.page_max);
        let margin = (area - cb.width) / 2.0;
        let (lo, hi) = (side + margin, side + margin + cb.width);
        let centred = |b: Bounds<Pixels>, what: &str| {
            assert!(
                b.left() >= lo - px(0.5) && b.right() <= hi + px(0.5),
                "{what}: {b:?} in {lo:?}..{hi:?}"
            );
        };
        for s in [
            "discover-header",
            "discover-filters",
            "discover-caption",
            "discover-sort",
        ] {
            centred(cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}")), s);
        }
        let grid = Grid::covers(cb.width, CARD_MIN, &theme);
        let first = cx.debug_bounds("discover-card-0").expect("drawn");
        let last: &'static str = format!("discover-card-{}", grid.cols - 1).leak();
        let last = cx.debug_bounds(last).expect("drawn");
        centred(first, "first card");
        centred(last, "last card");
        // Symmetric margins, within a pixel.
        let left = first.left() - side;
        let right = px(2560.0) - last.right();
        assert!(
            (left - right).abs() <= px(1.0),
            "{left:?} vs {right:?}: {first:?} {last:?} {cb:?}"
        );
        let filters = cx.debug_bounds("discover-filters").unwrap();
        assert!(((filters.left() - side) - (px(2560.0) - filters.right())).abs() <= px(1.0));
        assert!(grid.cols <= 8, "covers stay legible: {grid:?}");
    }

    #[gpui::test]
    fn on_the_smallest_window_nothing_overflows(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=12);
        let (view, side, cx) = beside_sidebar(&f, 880.0, 600.0, cx);
        let inside = |b: Bounds<Pixels>, what: &str| {
            assert!(
                b.left() >= side - px(0.5) && b.right() <= px(880.5),
                "{what}: {b:?}"
            );
        };
        for s in [
            "discover-header",
            "discover-filters",
            "discover-search",
            "discover-names",
            "discover-year",
            "discover-season",
            "discover-format",
            "discover-status",
            "discover-caption",
            "discover-sort",
            "discover-card-0",
        ] {
            inside(cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}")), s);
        }
        // The filters wrap: more than one row, each control at least the
        // prototype's minimum.
        let year = cx.debug_bounds("discover-year").unwrap();
        let status = cx.debug_bounds("discover-status").unwrap();
        assert!(status.top() > year.top(), "wrapped");
        assert!(year.size.width >= filters::BAR_UNIT_MIN, "{year:?}");
        // Manga has one control fewer and still fits.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        settle_in(cx);
        assert!(cx.debug_bounds("discover-season").is_none());
        inside(cx.debug_bounds("discover-status").unwrap(), "manga status");
    }

    #[gpui::test]
    fn at_1280_by_700_the_header_is_one_filter_row_and_scrolls_away(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=40);
        let (view, side, cx) = beside_sidebar(&f, 1280.0, 700.0, cx);
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let cb = ContentBox::new(px(1280.0) - side, px(1280.0), &theme);
        let plan = cx.update(|window, cx| view.read(cx).header_plan(cb.width, window, cx));
        let header = DiscoverView::header_height(&plan, &theme);
        let search = cx.debug_bounds("discover-search").unwrap();
        let status = cx.debug_bounds("discover-status").unwrap();
        assert!(
            (search.top() - status.top()).abs() < px(0.5),
            "one row of filters"
        );
        let drawn = cx.debug_bounds("discover-header").unwrap();
        assert!(
            (drawn.size.height - header).abs() < px(0.5),
            "{drawn:?} {header:?}"
        );
        assert!(header < px(240.0), "compact: {header:?}");
        let card = cx.debug_bounds("discover-card-0").unwrap();
        assert!(card.top() >= drawn.bottom(), "the grid starts under it");
        // Scrolled past the header, two whole rows of covers show.
        view.update(cx, |v, _| {
            v.grid
                .0
                .borrow()
                .base_handle
                .set_offset(gpui::point(px(0.0), -header));
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let grid = Grid::covers(cb.width, CARD_MIN, &theme);
        let below: &'static str = format!("discover-card-{}", grid.cols).leak();
        let first = cx.debug_bounds("discover-card-0").unwrap();
        let second = cx.debug_bounds(below).unwrap();
        assert!(
            first.top() >= px(0.0) && first.top() < LIFT_ROOM + px(1.0),
            "{first:?}"
        );
        assert!(
            second.top() + grid.cover_height() <= px(700.0),
            "{second:?}"
        );
        assert!(
            cx.debug_bounds("discover-header")
                .is_none_or(|h| h.bottom() <= px(0.5)),
            "scrolled away"
        );
    }

    /// Scrolls the grid of `view` down by `by`.
    fn scroll_by(view: &Entity<DiscoverView>, by: Pixels, cx: &mut VisualTestContext) {
        view.update(cx, |v, _| {
            v.grid
                .0
                .borrow()
                .base_handle
                .set_offset(gpui::point(px(0.0), -by));
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_row_scrolling_in_at_the_bottom_is_drawn(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=40);
        let (view, side, cx) = beside_sidebar(&f, 1280.0, 700.0, cx);
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let cb = ContentBox::new(px(1280.0) - side, px(1280.0), &theme);
        let cols = Grid::covers(cb.width, CARD_MIN, &theme).cols;
        let card = |i: usize| -> &'static str { format!("discover-card-{i}").leak() };
        let first = cx.debug_bounds(card(0)).unwrap();
        let row_h = cx.debug_bounds(card(cols)).unwrap().top() - first.top();
        // The third row starts 40 px above the bottom of the window: in
        // what bottom padding would have taken.
        let by = first.top() + row_h * 2.0 - px(700.0) + px(40.0);
        assert!(by > px(0.0));
        scroll_by(&view, by, cx);
        let third = cx
            .debug_bounds(card(2 * cols))
            .expect("the row coming in is drawn");
        assert!((third.top() - px(660.0)).abs() < px(1.0), "{third:?}");
    }

    #[gpui::test]
    fn the_names_menu_stays_open_as_a_toggle_brings_the_list_back_up(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=40);
        f.fake.set_genres(&[("Mystery", false)]);
        // Enough of them that the narrowed list scrolls too.
        for id in 2..=30 {
            f.fake.edit_card(id, |c| c.genres = vec!["Mystery".into()]);
        }
        let (view, _side, cx) = beside_sidebar(&f, 1280.0, 700.0, cx);
        scroll_by(&view, px(40.0), cx);
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(b.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let before = cx.debug_bounds("discover-names").unwrap();
        click(cx, "discover-names");
        click(cx, "discover-names-option-0-0");
        settle_in(cx);
        let after = cx.debug_bounds("discover-names").unwrap();
        assert!(after.top() > before.top(), "the list went back up");
        assert_eq!(ids(&view, cx), (2..=30).collect::<Vec<_>>());
        let open = view.read_with(cx, |v, cx| v.controls.names.read(cx).is_open());
        assert!(open, "still open to pick the next");
        // A scroll of the reader's own still closes it.
        scroll_by(&view, px(40.0), cx);
        let open = view.read_with(cx, |v, cx| v.controls.names.read(cx).is_open());
        assert!(!open);
    }

    #[gpui::test]
    fn names_picked_before_they_are_read_are_sent_once_they_are(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake.tag_work(2, &["Time Skip"]);
        let view = headless(&f, cx);
        // Picked while hidden: nothing is read yet, so nothing vouches for
        // the tag, and neither the list nor the caption carries it.
        view.update(cx, |v, cx| {
            v.update_filters(|f| f.toggle_tag("Time Skip"), cx);
        });
        view.read_with(cx, |v, cx| {
            assert_eq!(v.filters().tags, ["Time Skip"], "kept as picked");
            assert!(v.key().filters.tags.is_empty(), "not sent");
            assert_eq!(v.caption(cx), "Trending now · from the tracker");
        });
        show(&view, cx);
        settle(cx);
        // The list waited for the tags: it was never read without the tag,
        // looking narrowed when it was not.
        let sent: Vec<_> = f
            .fake
            .browses()
            .into_iter()
            .map(|b| b.filters.tags)
            .collect();
        assert_eq!(sent, [["Time Skip".to_owned()]]);
        assert_eq!(ids(&view, cx), [2]);
        view.read_with(cx, |v, cx| {
            assert_eq!(v.caption(cx), "Trending now · Time Skip");
        });
    }

    #[gpui::test]
    fn a_name_waits_for_its_list_and_shows_not_applied_if_it_fails(cx: &mut TestAppContext) {
        use filters::ChipLook;
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake.set_genres(&[("Drama", false)]);
        f.fake.fail_genres(1);
        let view = headless(&f, cx);
        view.update(cx, |v, cx| {
            v.update_filters(|f| f.toggle_genre("Drama"), cx);
        });
        view.read_with(cx, |v, _| assert!(v.waits_for_names()));
        show(&view, cx);
        settle(cx);
        // The genres could not be read: rather than wait for ever, the list
        // is read without the genre, and its chip says it is not applied.
        view.read_with(cx, |v, cx| {
            assert!(!v.waits_for_names());
            let chips = v.chips(cx);
            assert_eq!(chips[0].look, ChipLook::NotRead);
            assert_eq!(chips[0].not_applied(), Some("discover-chip-not-read"));
            assert_eq!(v.filters().genres, ["Drama"], "still picked");
        });
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genres, Vec::<String>::new());
        // Once they come, the list is read with it.
        cx.executor().advance_clock(VOCABULARY_RETRY);
        cx.run_until_parked();
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.genres, ["Drama"]);
        view.read_with(cx, |v, cx| assert_eq!(v.chips(cx)[0].look, ChipLook::In));
    }

    #[gpui::test]
    fn show_trending_drops_every_filter_and_search(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake.put_work(RemoteKind::Anime, 4, "Kite Season", false);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        // Typed into the field, as a reader would.
        let field = view.read_with(cx, |v, _| v.controls.search.clone());
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        cx.simulate_input("kite");
        cx.executor().advance_clock(SEARCH_DEBOUNCE);
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            v.set_sort(DiscoverSort::Score, cx);
            v.update_filters(|f| f.year = Some(2026), cx);
            v.set_tab(MediaKind::Manga, cx);
            v.update_filters(|f| f.statuses = vec![ReleaseStatus::Finished], cx);
            v.set_tab(MediaKind::Anime, cx);
        });
        view.read_with(cx, |v, cx| {
            assert_eq!(v.caption(cx), "Top rated · “kite” · 2026");
            assert_eq!(v.controls.search.read(cx).text(), "kite");
        });
        view.update(cx, DiscoverView::show_trending);
        settle_in(cx);
        view.read_with(cx, |v, cx| {
            assert_eq!(v.filters(), Filters::default());
            assert_eq!(v.controls.search.read(cx).text(), "");
            assert_eq!(v.caption(cx), "Trending now · from the tracker");
        });
        assert_eq!(ids(&view, cx), [1, 2, 3, 4]);
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        view.read_with(cx, |v, _| assert_eq!(v.filters(), Filters::default()));
    }

    #[gpui::test]
    fn a_link_from_a_work_page_narrows_its_tab_by_that_alone(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let (view, cx) = windowed(&f, cx);
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            v.set_search("kite", cx);
            v.update_filters(|f| f.statuses = vec![ReleaseStatus::Finished], cx);
            v.set_tab(MediaKind::Manga, cx);
            v.update_filters(|f| f.year = Some(2001), cx);
        });
        let link = DiscoverLink::Season(SeasonYear {
            season: Season::Fall,
            year: 1998,
        });
        view.update(cx, |v, cx| v.show_filtered(MediaKind::Anime, &link, cx));
        settle_in(cx);
        view.read_with(cx, |v, cx| {
            assert_eq!(v.tab(), MediaKind::Anime);
            assert_eq!(
                v.filters(),
                Filters {
                    sort: LINKED_SORT,
                    season: Some(Season::Fall),
                    year: Some(1998),
                    ..Filters::default()
                },
                "the search and the status are gone"
            );
            assert_eq!(v.controls.search.read(cx).text(), "");
            assert_eq!(
                v.drawn_filters(cx),
                ["1998", "Fall", "", "Most popular · Fall 1998"].map(String::from)
            );
        });
        let sent = f.fake.browses().pop().unwrap().filters;
        assert_eq!(
            (sent.season, sent.year, sent.search, sent.status),
            (Some(Season::Fall), Some(1998), None, None)
        );
        // The other tab keeps its filters, without the search.
        view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
        view.read_with(cx, |v, _| {
            assert_eq!((v.filters().year, v.filters().search), (Some(2001), None));
        });
        // A season link opened on the manga tab keeps only its year.
        view.update(cx, |v, cx| v.show_filtered(MediaKind::Manga, &link, cx));
        view.read_with(cx, |v, _| {
            assert_eq!((v.filters().season, v.filters().year), (None, Some(1998)));
        });
    }

    #[gpui::test]
    fn the_title_order_follows_the_titles_shown(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=2);
        let view = headless(&f, cx);
        show(&view, cx);
        view.update(cx, |v, cx| {
            v.set_sort(DiscoverSort::Title(TitleOrder::Romaji), cx);
        });
        settle(cx);
        let sent = |f: &Fixture| f.fake.browses().pop().unwrap().filters.sort;
        // Signed out, the cards show the default language's title first.
        assert_eq!(sent(&f), Some(DiscoverSort::Title(TitleOrder::English)));
        view.update(cx, |v, cx| v.set_title_order(TitleOrder::Romaji, cx));
        settle(cx);
        assert_eq!(sent(&f), Some(DiscoverSort::Title(TitleOrder::Romaji)));
        let reads = f.fake.count("browse");
        // Another order is not sent in titles at all: nothing to read.
        view.update(cx, |v, cx| v.set_title_order(TitleOrder::Native, cx));
        view.update(cx, |v, cx| v.set_sort(DiscoverSort::Score, cx));
        settle(cx);
        view.update(cx, |v, cx| v.set_title_order(TitleOrder::English, cx));
        settle(cx);
        assert_eq!(f.fake.count("browse"), reads + 1, "only the score list");
    }

    #[gpui::test]
    fn clearing_a_list_narrowed_only_by_a_search_reads_again(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake.put_work(RemoteKind::Anime, 4, "Kite Season", false);
        let view = headless(&f, cx);
        // Searched before anything was read: only that list is in memory.
        view.update(cx, |v, cx| v.set_search("kite", cx));
        show(&view, cx);
        settle(cx);
        assert_eq!(ids(&view, cx), [4]);
        let reads = f.fake.count("browse");
        view.update(cx, DiscoverView::clear_filters);
        settle(cx);
        view.read_with(cx, |v, _| assert_eq!(v.filters(), Filters::default()));
        assert_eq!(
            f.fake.count("browse"),
            reads + 1,
            "the trending list is read"
        );
        assert_eq!(ids(&view, cx), [1, 2, 3, 4]);
    }

    #[gpui::test]
    fn names_are_shown_by_their_labels_and_sent_by_their_names(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=3);
        f.fake.set_tags(&[("Time\u{200b}Skip", false)]);
        f.fake.label_tag("Time\u{200b}Skip", "Time Skip");
        f.fake.tag_work(2, &["Time\u{200b}Skip"]);
        let view = headless(&f, cx);
        show(&view, cx);
        view.update(cx, |v, cx| {
            v.update_filters(|f| f.toggle_tag("Time\u{200b}Skip"), cx);
        });
        settle(cx);
        let last = f.fake.browses().pop().unwrap();
        assert_eq!(last.filters.tags, ["Time\u{200b}Skip"], "sent as received");
        assert_eq!(ids(&view, cx), [2]);
        view.read_with(cx, |v, cx| {
            assert_eq!(v.caption(cx), "Trending now · Time Skip");
            let menu = v.controls.names.read(cx);
            assert_eq!(menu.label(), Some("Time Skip".into()));
        });
    }

    #[gpui::test]
    fn the_grid_ends_with_its_last_cards_when_nothing_follows(cx: &mut TestAppContext) {
        let f = fixture(None, cx);
        anime(&f, 1..=24);
        let (view, side, cx) = beside_sidebar(&f, 1280.0, 700.0, cx);
        view.read_with(cx, |v, _| assert!(!v.feed().unwrap().has_more()));
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        let cb = ContentBox::new(px(1280.0) - side, px(1280.0), &theme);
        let grid = Grid::covers(cb.width, CARD_MIN, &theme);
        // Scrolled as far as it goes: no footer row, no empty row.
        scroll_by(&view, px(100_000.0), cx);
        assert!(cx.debug_bounds("discover-footer").is_none());
        let last: &'static str = format!("discover-card-{}", 23).leak();
        let last = cx.debug_bounds(last).expect("the last card");
        let first = cx.debug_bounds("discover-card-0");
        let row_h = CoverCard::height(grid.card, true, &theme) + theme.layout.grid_gap_y;
        assert!(
            px(700.0) - last.bottom() < row_h / 2.0,
            "{last:?} {first:?}"
        );
    }

    #[gpui::test]
    fn a_cards_quick_action_adds_the_work_to_planning(cx: &mut TestAppContext) {
        use crate::services::{
            Config,
            session::Fixed,
            sync::{self, tests as fixtures},
        };
        crate::ui::library::tests::init(cx);
        let sf = fixtures::fixture();
        let config = Config {
            store: Some(sf.store.clone()),
            tracker: Some(sf.fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: sf.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.expect("a tracker is configured");
        worker.pump();
        worker.pass();
        let fake = fake_catalog::shared();
        let shared = SharedSession::default();
        shared.set(Some(session(Some(false))));
        let catalog = Arc::new(Catalog::new(
            fake.clone(),
            shared.clone(),
            inline_runner(),
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(catalog));
        // Kite Season (12) is being watched; 40 is in no list.
        fake.put_work(RemoteKind::Anime, 12, "Kite Season", false);
        fake.put_work(RemoteKind::Anime, 40, "Paper Harbour", false);
        let f = Fixture {
            fake,
            shared,
            services: services.clone(),
            images: cx.new(|_| ImageCache::new(1024 * 1024)),
        };
        let (view, cx) = windowed(&f, cx);
        let opened = Rc::new(Cell::new(0));
        let count = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, _: &Navigate, _| count.set(count.get() + 1))
                .detach();
        });
        cx.simulate_resize(gpui::size(px(1100.0), px(1000.0)));
        view.update(cx, |v, cx| v.set_visible(true, cx));
        cx.run_until_parked();
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        draw(cx);
        let ix = |id: u64, cx: &mut VisualTestContext| {
            view.read_with(cx, |v, _| {
                v.cards().iter().position(|c| c.media.id == RemoteId(id))
            })
            .unwrap()
        };
        let (listed, free) = (ix(12, cx), ix(40, cx));
        let sel =
            |ix: usize, what: &str| -> &'static str { format!("discover-card-{ix}-{what}").leak() };
        assert!(cx.debug_bounds(sel(listed, "in-lists")).is_some());
        assert!(cx.debug_bounds(sel(listed, "add")).is_none());
        let add = cx.debug_bounds(sel(free, "add")).expect("the quick action");
        cx.simulate_click(add.center(), gpui::Modifiers::none());
        draw(cx);
        assert_eq!(opened.get(), 0, "the click does not open the work");
        assert!(cx.debug_bounds(sel(free, "in-lists")).is_some());
        assert!(cx.debug_bounds(sel(free, "status")).is_some());
        worker.pump();
        let key = sync::tracker_key(sf.fake.as_ref());
        let rows = sf.store.outbox_dequeue(&key, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].adds);
        assert_eq!(
            rows[0].update.status,
            Some(domain::tracker::ListStatus::Planning)
        );
    }

    /// The filter bar, the advanced panel and the chips.
    mod filter_tests {
        use super::*;

        include!("discover_filters_tests.rs");
    }
}
