// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker work page under its header, as the approved "work page
//! with full details" design: the tabs (Overview, Episodes or Chapters,
//! Characters, Staff), the side panel (rankings, facts, tags with their
//! spoilers hidden) and each tab's sections. Nothing social is shown.
//!
//! Each section reads on its own ([`Sections`]): while it loads it draws
//! a skeleton of its own shape, and a section that fails says so with a
//! way to try again, without taking the rest of the page with it. A
//! section with nothing to show is left out, and so is a fact without a
//! value.

use std::{cell::Cell, collections::HashMap, rc::Rc, sync::Arc, time::SystemTime};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Pixels, Rgba, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use jiff::{Timestamp, tz::TimeZone};
use tracker::{
    CharacterCredit, CharacterRole, EpisodeInfo, MediaCard, MediaDetails, MediaFormat,
    MediaKind as RemoteKind, PartialDate, RankKind, RankScope, Ranking, Relation, SeasonYear,
    SourceMaterial, StaffCredit, TitleLanguage, WorkFacts, WorkTag, sync::WorkKey as RemoteKey,
};

use super::{
    ButtonKind, Navigate, action_button, cover,
    discover::{DiscoverLink, OpenDiscover, season_label},
    icons::{Icon, icon},
    muted,
    remote_work::{self, Failure},
    tracked::{self, Tracked, TrackedHost},
    work_header,
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route, WorkKey},
    services::convert,
    theme::{Theme, with_alpha},
};

/// Which part of the page shows under the header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tab {
    /// Related works, characters, staff, the trailer and recommendations.
    #[default]
    Overview,
    /// The episodes, or the chapters of a manga.
    Episodes,
    /// Every character, a page at a time.
    Characters,
    /// The whole staff, a page at a time.
    Staff,
}

impl Tab {
    /// The tabs, in order.
    pub const ALL: [Self; 4] = [
        Self::Overview,
        Self::Episodes,
        Self::Characters,
        Self::Staff,
    ];

    /// The tab's element id, also its test selector.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Overview => "work-tab-overview",
            Self::Episodes => "work-tab-episodes",
            Self::Characters => "work-tab-characters",
            Self::Staff => "work-tab-staff",
        }
    }

    /// The message id of its label for a work of `kind`: a manga has
    /// chapters where an anime has episodes.
    #[must_use]
    pub fn label(self, kind: RemoteKind) -> &'static str {
        match (self, kind) {
            (Self::Overview, _) => "remote-work-tab-overview",
            (Self::Episodes, RemoteKind::Anime) => "remote-work-tab-episodes",
            (Self::Episodes, RemoteKind::Manga) => "remote-work-tab-chapters",
            (Self::Characters, _) => "remote-work-tab-characters",
            (Self::Staff, _) => "remote-work-tab-staff",
        }
    }
}

/// One section's read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load<T> {
    /// Not asked for yet.
    Idle,
    /// Asked for.
    Loading,
    /// Arrived.
    Ready(T),
    /// It could not be read.
    Failed(Failure),
}

impl<T> Load<T> {
    /// What arrived, if anything.
    #[must_use]
    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(t) => Some(t),
            _ => None,
        }
    }
}

/// A list read a page at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged<T> {
    /// Everything read so far, in order.
    pub items: Vec<T>,
    /// How many there are in all, when the tracker says.
    pub total: Option<u32>,
    /// The page to read next; `None` when there is no more, or before
    /// the first page.
    pub next: Option<u32>,
    /// The latest page's read.
    pub state: Load<()>,
}

impl<T> Default for Paged<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: None,
            next: None,
            state: Load::Idle,
        }
    }
}

impl<T> Paged<T> {
    /// How many there are, as far as known.
    #[must_use]
    pub fn count(&self) -> usize {
        self.total
            .map_or(self.items.len(), |t| t as usize)
            .max(self.items.len())
    }
}

/// The sections of one work's page, kept per work so that coming back to
/// it, or to one of its tabs, draws at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sections {
    /// The side panel's facts and the overview's related works,
    /// recommendations and trailer.
    pub facts: Load<Arc<WorkFacts>>,
    /// The characters.
    pub characters: Paged<CharacterCredit>,
    /// The staff.
    pub staff: Paged<StaffCredit>,
    /// The episodes' titles and airing times (anime).
    pub episodes: Load<Arc<Vec<EpisodeInfo>>>,
}

impl Default for Sections {
    fn default() -> Self {
        Self {
            facts: Load::Idle,
            characters: Paged::default(),
            staff: Paged::default(),
            episodes: Load::Idle,
        }
    }
}

impl Sections {
    /// Reads cut short (the page was left, or another work opened) are
    /// asked for again next time.
    pub fn forget_pending(&mut self) {
        if self.facts == Load::Loading {
            self.facts = Load::Idle;
        }
        if self.episodes == Load::Loading {
            self.episodes = Load::Idle;
        }
        for state in [&mut self.characters.state, &mut self.staff.state] {
            if *state == Load::Loading {
                *state = Load::Idle;
            }
        }
    }
}

/// Which section a read or a retry is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    /// [`Sections::facts`].
    Facts,
    /// [`Sections::characters`].
    Characters,
    /// [`Sections::staff`].
    Staff,
    /// [`Sections::episodes`].
    Episodes,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Self::Facts => "facts",
            Self::Characters => "characters",
            Self::Staff => "staff",
            Self::Episodes => "episodes",
        }
    }
}

/// Characters the overview shows.
pub const OVERVIEW_CHARACTERS: usize = 6;
/// Staff the overview shows.
pub const OVERVIEW_STAFF: usize = 3;
/// Characters or staff read per page.
pub const CREDITS_PER_PAGE: u8 = 24;
/// Episode or chapter rows drawn at first, and added by "Show more".
pub const ROWS_STEP: usize = 100;
/// Widest the trailer gets.
const TRAILER_W: f32 = 420.0;
/// Most rankings shown.
const MAX_RANKS: usize = 4;
/// Height of a character card.
const CHARACTER_H: f32 = 76.0;
/// Height of a staff card and of an episode row.
const ROW_H: f32 = 64.0;
/// Space between covers in a grid.
const COVER_GAP: f32 = 14.0;
/// Space between cards.
const CARD_GAP: f32 = 12.0;

/// The width the sections get in a page box `width` wide, beside the
/// side panel or above it (under 900 px).
#[must_use]
pub fn main_width(width: Pixels, theme: &Theme) -> Pixels {
    if width >= px(remote_work::SIDE_BESIDE_FROM) {
        (width - px(remote_work::SIDE_PANEL) - theme.layout.section_gap).max(px(0.0))
    } else {
        width
    }
}

/// Card width for `cols` columns across `width` with `gap` between.
#[allow(clippy::cast_precision_loss)] // A handful of columns.
fn card_w(width: Pixels, cols: usize, gap: Pixels) -> Pixels {
    let n = cols.max(1) as f32;
    ((width - gap * (n - 1.0)) / n).max(px(0.0))
}

/// Columns for cards of at least `min` across `width`, from `lo` to `hi`.
fn cols_for(width: Pixels, min: f32, gap: f32, lo: usize, hi: usize) -> usize {
    let fit = ((width + px(gap)) / px(min + gap)).floor();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fit = fit.max(1.0) as usize;
    fit.clamp(lo, hi)
}

/// Columns of covers across `width`: six as designed, fewer when they
/// would get narrower than 96 px, never under two.
#[must_use]
pub fn cover_cols(width: Pixels) -> usize {
    cols_for(width, 96.0, COVER_GAP, 2, 6)
}

// ---------------------------------------------------------------------------
// Text.

/// The message id of a format's name.
#[must_use]
pub fn format_label(f: MediaFormat) -> &'static str {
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

pub(crate) fn source_label(s: SourceMaterial) -> &'static str {
    match s {
        SourceMaterial::Original => "source-original",
        SourceMaterial::Manga => "source-manga",
        SourceMaterial::LightNovel => "source-light-novel",
        SourceMaterial::VisualNovel => "source-visual-novel",
        SourceMaterial::VideoGame => "source-video-game",
        SourceMaterial::Novel => "source-novel",
        SourceMaterial::Doujinshi => "source-doujinshi",
        SourceMaterial::Anime => "source-anime",
        SourceMaterial::WebNovel => "source-web-novel",
        SourceMaterial::LiveAction => "source-live-action",
        SourceMaterial::Game => "source-game",
        SourceMaterial::Comic => "source-comic",
        SourceMaterial::MultimediaProject => "source-multimedia",
        SourceMaterial::PictureBook => "source-picture-book",
        SourceMaterial::Other => "source-other",
    }
}

fn relation_label(r: Relation) -> &'static str {
    match r {
        Relation::Adaptation => "relation-adaptation",
        Relation::Prequel => "relation-prequel",
        Relation::Sequel => "relation-sequel",
        Relation::Parent => "relation-parent",
        Relation::SideStory => "relation-side-story",
        Relation::Character => "relation-character",
        Relation::Summary => "relation-summary",
        Relation::Alternative => "relation-alternative",
        Relation::SpinOff => "relation-spin-off",
        Relation::Source => "relation-source",
        Relation::Compilation => "relation-compilation",
        Relation::Contains => "relation-contains",
        Relation::Other => "relation-other",
    }
}

fn role_label(r: CharacterRole) -> &'static str {
    match r {
        CharacterRole::Main => "character-role-main",
        CharacterRole::Supporting => "character-role-supporting",
        CharacterRole::Background => "character-role-background",
    }
}

/// "#75" and "Highest rated all time".
#[must_use]
pub fn rank_text(r: &Ranking, cx: &App) -> (SharedString, SharedString) {
    let mut args = FluentArgs::new();
    let when = match r.scope {
        RankScope::AllTime => None,
        RankScope::Year(y) => Some(y.to_string()),
        RankScope::Season(s) => Some(season_label(s, cx).to_string()),
    };
    let id = match (r.kind, &when) {
        (RankKind::Rated, None) => "rank-rated-all-time",
        (RankKind::Popular, None) => "rank-popular-all-time",
        (RankKind::Rated, Some(_)) => "rank-rated-in",
        (RankKind::Popular, Some(_)) => "rank-popular-in",
    };
    if let Some(when) = when {
        args.set("when", when);
    }
    (format!("#{}", r.rank).into(), cx.t_args(id, &args))
}

/// `n` with its thousands grouped by the language's separator.
#[must_use]
pub fn grouped(n: u32, cx: &App) -> String {
    let sep = cx.t("number-group-separator");
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(&sep);
        }
        out.push(ch);
    }
    out
}

fn month_short(month: u8, cx: &App) -> String {
    // A built id: the schedule's test checks that every month has one.
    Translate::t(cx, &format!("month-short-{month}")).to_string()
}

/// "2 Oct 2031", "Oct 2031" or "2031", as much as is known.
#[must_use]
pub fn date_label(d: PartialDate, cx: &App) -> Option<String> {
    let year = d.year?;
    let month = d.month.filter(|m| (1..=12).contains(m));
    Some(match (month, d.day.filter(|d| (1..=31).contains(d))) {
        (Some(m), Some(day)) => {
            let mut args = FluentArgs::new();
            args.set("day", day);
            args.set("month", month_short(m, cx));
            args.set("year", year.to_string());
            cx.t_args("schedule-day-month-year", &args).to_string()
        }
        (Some(m), None) => format!("{} {year}", month_short(m, cx)),
        _ => year.to_string(),
    })
}

fn zoned(at: u64) -> Option<jiff::Zoned> {
    let secs = i64::try_from(at).ok()?;
    Some(
        Timestamp::from_second(secs)
            .ok()?
            .to_zoned(TimeZone::system()),
    )
}

/// "2 Oct 2031" for a moment, in the local time zone.
fn day_label(at: u64, cx: &App) -> Option<String> {
    let z = zoned(at)?;
    date_label(
        PartialDate {
            year: u16::try_from(z.year()).ok(),
            month: u8::try_from(z.month()).ok(),
            day: u8::try_from(z.day()).ok(),
        },
        cx,
    )
}

/// "Sun 20 Dec at 01:30, your time".
fn airs_at_label(at: u64, cx: &App) -> Option<SharedString> {
    use jiff::civil::Weekday;
    let z = zoned(at)?;
    let weekday = match z.weekday() {
        Weekday::Monday => "weekday-mon",
        Weekday::Tuesday => "weekday-tue",
        Weekday::Wednesday => "weekday-wed",
        Weekday::Thursday => "weekday-thu",
        Weekday::Friday => "weekday-fri",
        Weekday::Saturday => "weekday-sat",
        Weekday::Sunday => "weekday-sun",
    };
    let mut args = FluentArgs::new();
    args.set("weekday", cx.t(weekday).to_string());
    args.set("day", z.day());
    args.set("month", month_short(u8::try_from(z.month()).ok()?, cx));
    args.set("time", z.strftime("%H:%M").to_string());
    Some(cx.t_args("remote-work-airs-at", &args))
}

/// "2 days, 5 hours" from `now` until `at`; minutes under an hour.
#[must_use]
pub fn wait_label(now: u64, at: u64, cx: &App) -> SharedString {
    let left = at.saturating_sub(now);
    let days = left / 86_400;
    let hours = (left % 86_400) / 3600;
    let minutes = (left % 3600) / 60;
    let unit = |id: &str, n: u64| {
        let mut args = FluentArgs::new();
        args.set("count", n);
        cx.t_args(id, &args).to_string()
    };
    let text = match (days, hours) {
        (0, 0) => unit("duration-minutes", minutes.max(1)),
        (0, h) => unit("duration-hours", h),
        (d, 0) => unit("duration-days", d),
        (d, h) => format!(
            "{}, {}",
            unit("duration-days", d),
            unit("duration-hours", h)
        ),
    };
    text.into()
}

// ---------------------------------------------------------------------------
// The side panel's facts.

/// One row of the facts list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// Names the row for tests: `work-fact-{key}`.
    pub key: &'static str,
    /// The label.
    pub label: SharedString,
    /// The value.
    pub value: SharedString,
    /// The parts of the value that open Discover, in order, each with its
    /// text; empty for a plain value. Season and genres only.
    pub links: Vec<(SharedString, DiscoverLink)>,
}

/// The facts list: only the rows with a value.
#[must_use]
#[allow(clippy::too_many_lines)] // One row after another.
pub fn facts(d: &MediaDetails, f: Option<&WorkFacts>, cx: &App) -> Vec<Fact> {
    let m = &d.card.media;
    let manga = m.kind == RemoteKind::Manga;
    let mut rows: Vec<Fact> = Vec::new();
    let mut push = |key: &'static str, label: &str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
            rows.push(Fact {
                key,
                label: cx.t(label),
                value: value.into(),
                links: Vec::new(),
            });
        }
    };
    push(
        "format",
        "remote-work-fact-format",
        d.card.format.map(|f| cx.t(format_label(f)).to_string()),
    );
    if manga {
        push(
            "chapters",
            "remote-work-fact-chapters",
            m.chapters.map(|n| n.to_string()),
        );
        push(
            "volumes",
            "remote-work-fact-volumes",
            m.volumes.map(|n| n.to_string()),
        );
    } else {
        let duration = f.and_then(|f| f.duration);
        let value = match (m.episodes, duration) {
            (Some(n), Some(min)) => {
                let mut args = FluentArgs::new();
                args.set("count", n);
                args.set("minutes", min);
                Some(cx.t_args("remote-work-episodes-of", &args).to_string())
            }
            (Some(n), None) => Some(n.to_string()),
            (None, Some(min)) => {
                let mut args = FluentArgs::new();
                args.set("minutes", min);
                Some(cx.t_args("remote-work-minutes-each", &args).to_string())
            }
            (None, None) => None,
        };
        push("episodes", "remote-work-fact-episodes", value);
    }
    push(
        "status",
        "remote-work-fact-status",
        d.card
            .status
            .map(|s| cx.t(remote_work::release_label(s)).to_string()),
    );
    let start = d.started.and_then(|s| date_label(s, cx));
    let end = d.ended.and_then(|e| date_label(e, cx));
    let dates = match (start, end) {
        (Some(from), Some(to)) if from == to => Some(from),
        (Some(from), Some(to)) => Some(format!("{from} – {to}")),
        (Some(from), None) => Some(from),
        (None, Some(to)) => Some(format!("? – {to}")),
        (None, None) => None,
    };
    if manga {
        push("published", "remote-work-fact-published", dates);
    } else {
        push("aired", "remote-work-fact-aired", dates);
    }
    let season = match (d.card.season, d.card.season_year) {
        (Some(season), Some(year)) => {
            Some(season_label(SeasonYear { season, year }, cx).to_string())
        }
        _ => None,
    };
    push("season", "remote-work-fact-season", season);
    let pct = |n: u8| format!("{n}%");
    push(
        "average",
        "remote-work-fact-average",
        d.card.average_score.map(pct),
    );
    push(
        "mean",
        "remote-work-fact-mean",
        f.and_then(|f| f.mean_score).map(pct),
    );
    push(
        "popularity",
        "remote-work-fact-popularity",
        f.and_then(|f| f.popularity).map(|n| grouped(n, cx)),
    );
    push(
        "favourites",
        "remote-work-fact-favourites",
        f.and_then(|f| f.favourites).map(|n| grouped(n, cx)),
    );
    let join = |v: &[String]| (!v.is_empty()).then(|| v.join(", "));
    let names =
        |v: &[tracker::Studio]| -> Vec<String> { v.iter().map(|s| s.name.clone()).collect() };
    let studios = names(f.map_or(&[][..], |f| f.studios.as_slice()));
    push(
        "studio",
        if studios.len() > 1 {
            "remote-work-fact-studios"
        } else {
            "remote-work-fact-studio"
        },
        join(&studios),
    );
    push(
        "producers",
        "remote-work-fact-producers",
        f.and_then(|f| join(&names(&f.producers))),
    );
    push(
        "source",
        "remote-work-fact-source",
        f.and_then(|f| f.source)
            .map(|s| cx.t(source_label(s)).to_string()),
    );
    push("genres", "remote-work-fact-genres", join(&d.card.genres));
    let t = &m.title;
    push("romaji", "remote-work-fact-romaji", t.romaji.clone());
    push("english", "remote-work-fact-english", t.english.clone());
    push("native", "remote-work-fact-native", t.native.clone());
    push("synonyms", "remote-work-fact-synonyms", join(&m.synonyms));
    for row in &mut rows {
        row.links = match row.key {
            "season" => match (d.card.season, d.card.season_year) {
                (Some(season), Some(year)) => vec![(
                    row.value.clone(),
                    DiscoverLink::Season(SeasonYear { season, year }),
                )],
                _ => Vec::new(),
            },
            "genres" => d
                .card
                .genres
                .iter()
                .map(|g| (g.clone().into(), DiscoverLink::Genre(g.clone())))
                .collect(),
            // Each studio opens Discover narrowed to its works.
            "studio" | "producers" => {
                let list = f.map_or(&[][..], |f| {
                    if row.key == "studio" {
                        f.studios.as_slice()
                    } else {
                        f.producers.as_slice()
                    }
                });
                list.iter()
                    .map(|s| {
                        (
                            s.name.clone().into(),
                            DiscoverLink::Studio(crate::services::discover::StudioPick {
                                id: s.id,
                                name: s.name.clone(),
                            }),
                        )
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
    }
    rows
}

/// How a link of the side panel is drawn: its text and underline
/// colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkLook {
    /// The text.
    pub text: gpui::Rgba,
    /// The 1 px underline.
    pub underline: gpui::Rgba,
}

/// The look of a side panel link, at rest or under the pointer. At rest
/// it reads as a link without shouting: the body text colour over a
/// quiet underline in the control outline colour, where the plain facts
/// around it are muted. Under the pointer, text and underline take the
/// accent.
#[must_use]
pub fn link_look(theme: &Theme, hovered: bool) -> LinkLook {
    let c = &theme.colors;
    if hovered {
        LinkLook {
            text: c.accent,
            underline: c.accent,
        }
    } else {
        LinkLook {
            text: c.text,
            underline: c.border_strong,
        }
    }
}

/// `el` drawn as a link, with [`link_look`] at rest and under the
/// pointer: the underline is applied here, where a test can see it.
pub(crate) fn link_styled(
    el: gpui::Stateful<gpui::Div>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let (rest, hover) = (link_look(theme, false), link_look(theme, true));
    el.cursor_pointer()
        .rounded(px(3.0))
        .text_color(rest.text)
        .underline()
        .text_decoration_color(rest.underline)
        .hover(move |s| {
            s.text_color(hover.text)
                .underline()
                .text_decoration_color(hover.underline)
        })
}

/// A word of the side panel that opens Discover narrowed by `link`: the
/// same text, drawn as a link ([`link_look`]), reachable with Tab and
/// pressed with Enter. `selector` names it for tests.
fn discover_link<V: TrackedHost>(
    selector: String,
    text: SharedString,
    tab: MediaKind,
    link: DiscoverLink,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let id = SharedString::from(selector.clone());
    let el = link_styled(div().id(id), &theme)
        .debug_selector(move || selector.clone())
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(OpenDiscover {
                tab,
                link: link.clone(),
            });
        }));
    super::focusable(el, &theme).child(text).into_any_element()
}

/// The tags drawn: spoilers only once asked for.
#[must_use]
pub fn shown_tags(tags: &[WorkTag], spoilers: bool) -> Vec<&WorkTag> {
    tags.iter().filter(|t| spoilers || !t.spoiler).collect()
}

// ---------------------------------------------------------------------------
// Drawing.

fn panel(cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    div()
        .p(px(16.0))
        .rounded(theme.radii.card)
        .bg(theme.colors.surface)
        .border_1()
        .border_color(theme.colors.border)
}

fn heading_row(title: SharedString, right: Option<AnyElement>, cx: &App) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(work_header::section_heading(title, cx))
        .children(right)
}

fn section(selector: &'static str, heading: gpui::Div, body: impl IntoElement) -> AnyElement {
    div()
        .debug_selector(move || selector.into())
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(heading)
        .child(body)
        .into_any_element()
}

/// A link-styled text button in the accent colour.
fn text_button<V: TrackedHost>(
    id: &'static str,
    label: SharedString,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let el = div()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .px(theme.spacing.xs)
        .rounded(theme.radii.sm)
        .text_size(theme.text.caption)
        .font_weight(theme.weights.semibold)
        .text_color(c.accent_hover)
        .cursor_pointer()
        .hover(move |s| s.text_color(c.text))
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)));
    super::focusable(el, &theme).child(label).into_any_element()
}

/// Widest a synopsis runs (`max-width: 760px`).
pub const SYNOPSIS_MAX: f32 = 760.0;

/// Lines of the synopsis shown until "Read more".
pub const SYNOPSIS_LINES: usize = 3;

/// How wide the synopsis runs in a page box `width` wide: the details'
/// column, at most [`SYNOPSIS_MAX`].
#[must_use]
pub fn synopsis_width(width: Pixels, header: super::work_header::Header) -> Pixels {
    let column = if header.stacked {
        width
    } else {
        (width - header.cover - px(super::work_header::COVER_GAP))
            .min(px(super::work_header::INFO_MAX))
    };
    column.min(px(SYNOPSIS_MAX)).max(px(0.0))
}

/// The lines `text` takes wrapped at `width` in the synopsis' type.
#[must_use]
pub fn synopsis_lines(text: &str, width: Pixels, window: &Window, theme: &Theme) -> usize {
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

/// The synopsis: three lines, with "Read more" when it runs past them
/// at `width`, the width it is drawn.
pub fn synopsis<V: TrackedHost>(
    text: &str,
    width: Pixels,
    tracked: &Tracked,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let long = tracked.synopsis_long(text, width, window, &theme);
    let open = tracked.synopsis_open();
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
            .on_click(cx.listener(|this, _, _, cx| this.tracked().toggle_synopsis(cx)));
        super::focusable(el, &theme).child(label)
    });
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
                .child(SharedString::from(text.to_owned())),
        )
        .children(toggle)
        .into_any_element()
}

/// The side panel while the work's page loads: grey blocks where the
/// facts and tags go.
pub fn side_skeleton(cx: &App) -> AnyElement {
    div()
        .debug_selector(|| "work-side".into())
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(skeleton(
            Part::Facts,
            1,
            px(remote_work::SIDE_PANEL),
            px(320.0),
            cx,
        ))
        .into_any_element()
}

/// A tab's sections while the work's page loads, `width` wide.
pub fn main_skeleton(width: Pixels, cx: &App) -> AnyElement {
    let n = cover_cols(width);
    let w = card_w(width, n, px(COVER_GAP));
    skeleton(Part::Facts, n, w, w * 1.5, cx)
}

/// The side panel when the work's page could not be read: why, with
/// Retry when trying again may help.
pub fn page_failed<V: TrackedHost>(failure: Failure, cx: &mut Context<V>) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let retry = (failure == Failure::Offline).then(|| {
        action_button(
            "work-page-retry",
            cx.t("remote-work-retry"),
            ButtonKind::Secondary,
            cx,
        )
        .debug_selector(|| "work-page-retry".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.tracked().load(cx);
            cx.notify();
        }))
    });
    div()
        .debug_selector(|| "work-page-failed".into())
        .w_full()
        .flex()
        .flex_col()
        .items_start()
        .gap(theme.spacing.md)
        .p(px(14.0))
        .rounded(theme.radii.card)
        .border_1()
        .border_color(theme.colors.border)
        .child(muted(cx.t(failure.message()), cx))
        .children(retry)
        .into_any_element()
}

/// Grey blocks where a section's content goes while it loads.
fn skeleton(part: Part, count: usize, w: Pixels, h: Pixels, cx: &App) -> AnyElement {
    let theme = Theme::get(cx);
    div()
        .debug_selector(move || format!("work-loading-{}", part.name()))
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(CARD_GAP))
        .children((0..count).map(|_| {
            div()
                .w(w)
                .max_w_full()
                .h(h)
                .flex_none()
                .rounded(theme.radii.md)
                .bg(theme.colors.surface)
        }))
        .into_any_element()
}

/// A section's failure: what happened and a way to try again.
/// A section that could not be read, with Retry unless it is hidden.
pub fn failed<V: TrackedHost>(part: Part, failure: Failure, cx: &mut Context<V>) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let id: &'static str = match part {
        Part::Facts => "work-retry-facts",
        Part::Characters => "work-retry-characters",
        Part::Staff => "work-retry-staff",
        Part::Episodes => "work-retry-episodes",
    };
    let retry = (failure != Failure::Hidden).then(|| {
        action_button(id, cx.t("remote-work-retry"), ButtonKind::Secondary, cx)
            .debug_selector(move || id.into())
            .on_click(cx.listener(move |this, _, _, cx| this.tracked().retry(part, cx)))
    });
    div()
        .debug_selector(move || format!("work-failed-{}", part.name()))
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme.spacing.md)
        .p(px(14.0))
        .rounded(theme.radii.card)
        .border_1()
        .border_color(theme.colors.border)
        .child(icon(Icon::Alert, 16.0, theme.colors.text_muted))
        .child(muted(cx.t("remote-work-section-failed"), cx))
        .children(retry)
        .into_any_element()
}

/// The tabs row.
pub fn tabs<V: TrackedHost>(current: Tab, kind: RemoteKind, cx: &mut Context<V>) -> AnyElement {
    let options: Vec<(&'static str, SharedString)> = Tab::ALL
        .iter()
        .map(|t| (t.id(), cx.t(t.label(kind))))
        .collect();
    let selected = Tab::ALL.iter().position(|t| *t == current).unwrap_or(0);
    let view = cx.entity().downgrade();
    div()
        .debug_selector(|| "work-tabs".into())
        .mt(px(28.0))
        .flex()
        .child(super::segmented(&options, selected, cx, move |ix, cx| {
            let _ = view.update(cx, |v, cx| v.tracked().pick_tab(Tab::ALL[ix], cx));
        }))
        .into_any_element()
}

/// The side panel: rankings, facts and tags.
pub fn side_panel<V: TrackedHost>(
    d: &MediaDetails,
    sections: &Sections,
    spoilers: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let f = sections.facts.ready().map(AsRef::as_ref);
    let ranks: Vec<AnyElement> = f
        .map_or_else(Vec::new, |f| f.rankings.iter().take(MAX_RANKS).collect())
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let (rank, label) = rank_text(r, cx);
            panel(cx)
                .debug_selector(move || format!("work-rank-{i}"))
                .py(px(10.0))
                .px(px(14.0))
                .rounded(theme.radii.lg)
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(theme.text.caption)
                .child(icon(Icon::Star, 15.0, c.accent))
                .child(
                    div()
                        .flex_none()
                        .font_weight(theme.weights.bold)
                        .child(rank),
                )
                .child(div().min_w_0().text_color(c.text_sub).child(label))
                .into_any_element()
        })
        .collect();
    let rows = facts(d, f, cx);
    let tab = convert::remote_tab(d.card.media.kind);
    let facts_panel = panel(cx)
        .debug_selector(|| "work-facts".into())
        .flex()
        .flex_col()
        .gap(px(12.0))
        .children(rows.into_iter().map(|row| {
            let key = row.key;
            let value = if row.links.is_empty() {
                row.value.into_any_element()
            } else {
                let last = row.links.len() - 1;
                let parts: Vec<AnyElement> = row
                    .links
                    .into_iter()
                    .enumerate()
                    .map(|(i, (text, link))| {
                        let el = discover_link(format!("work-fact-{key}-{i}"), text, tab, link, cx);
                        div()
                            .flex()
                            .child(el)
                            .when(i < last, |d| d.child(div().mr(px(4.0)).child(",")))
                            .into_any_element()
                    })
                    .collect();
                div().flex().flex_wrap().children(parts).into_any_element()
            };
            div()
                .debug_selector(move || format!("work-fact-{key}"))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(theme.text.small)
                        .font_weight(theme.weights.semibold)
                        .text_color(c.text)
                        .child(row.label),
                )
                .child(
                    div()
                        .text_size(theme.text.caption)
                        .line_height(gpui::relative(1.45))
                        .text_color(c.text_muted)
                        .child(value),
                )
        }));
    let tags = match &sections.facts {
        Load::Ready(f) if !f.tags.is_empty() => Some(tags_panel(&f.tags, spoilers, tab, cx)),
        Load::Idle | Load::Loading => Some(skeleton(
            Part::Facts,
            1,
            px(remote_work::SIDE_PANEL),
            px(180.0),
            cx,
        )),
        // Told here, on every tab, with the way to try again.
        Load::Failed(why) => Some(failed(Part::Facts, *why, cx)),
        Load::Ready(_) => None,
    };
    div()
        .debug_selector(|| "work-side".into())
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .children(ranks)
        .child(facts_panel)
        .children(tags)
        .into_any_element()
}

/// A tag's text and bar colours: a spoiler is drawn in the error colour.
fn tag_colors(spoiler: bool, c: &crate::theme::Colors) -> (Rgba, Rgba) {
    if spoiler {
        (c.error, c.error)
    } else {
        (c.text_sub, c.accent)
    }
}

/// The tags, each opening Discover on `tab` narrowed by it.
fn tags_panel<V: TrackedHost>(
    tags: &[WorkTag],
    spoilers: bool,
    tab: MediaKind,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let toggle = tags.iter().any(|t| t.spoiler).then(|| {
        let label = cx.t(if spoilers {
            "remote-work-hide-spoilers"
        } else {
            "remote-work-show-spoilers"
        });
        let el = div()
            .id("work-spoilers")
            .debug_selector(|| "work-spoilers".into())
            .text_size(theme.text.small)
            .text_color(c.text_muted)
            .cursor_pointer()
            .hover(move |s| s.text_color(c.text))
            .on_click(cx.listener(|this, _, _, cx| this.tracked().toggle_spoilers(cx)));
        super::focusable(el, &theme).child(label)
    });
    let rows: Vec<AnyElement> = shown_tags(tags, spoilers)
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let (fg, bar) = tag_colors(t.spoiler, &c);
            let name = discover_link(
                format!("work-tag-link-{i}"),
                t.name.clone().into(),
                tab,
                DiscoverLink::Tag(t.name.clone()),
                cx,
            );
            let pct = f32::from(t.percent.min(100)) / 100.0;
            let spoiler = t.spoiler;
            div()
                .debug_selector(move || {
                    if spoiler {
                        format!("work-tag-spoiler-{i}")
                    } else {
                        format!("work-tag-{i}")
                    }
                })
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(theme.text.small)
                        .child(div().min_w_0().text_color(fg).child(name))
                        .child(
                            div()
                                .flex_none()
                                .text_color(c.text_muted)
                                .child(format!("{}%", t.percent)),
                        ),
                )
                .child(
                    div()
                        .h(px(3.0))
                        .w_full()
                        .rounded(px(2.0))
                        .bg(c.border)
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(pct))
                                .rounded(px(2.0))
                                .bg(with_alpha(bar, 0.75)),
                        ),
                )
                .into_any_element()
        })
        .collect();
    panel(cx)
        .debug_selector(|| "work-tags".into())
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(theme.text.small)
                        .font_weight(theme.weights.semibold)
                        .child(cx.t("remote-work-tags")),
                )
                .children(toggle),
        )
        .children(rows)
        .into_any_element()
}

/// What the main column draws from.
pub struct Main<'a> {
    /// The work.
    pub details: &'a MediaDetails,
    /// Its sections.
    pub sections: &'a Sections,
    /// The column's width.
    pub width: Pixels,
    /// Now, in seconds since the Unix epoch.
    pub now: u64,
    /// Episode or chapter rows drawn.
    pub rows: usize,
    /// The images the page draws with.
    pub images: &'a Entity<ImageCache>,
    /// Rows shown above the window around the next episode.
    pub earlier: usize,
    /// The page's scroll, to bring the next episode into view.
    pub scroll: &'a gpui::ScrollHandle,
    /// Whether to bring it into view on the next frame.
    pub reveal: Rc<Cell<bool>>,
    /// The account's title language, for the works the page shows.
    pub language: TitleLanguage,
    /// The tracker part drawn.
    pub tracked: &'a Tracked,
}

/// The overview: the countdown, related works, characters, staff, the
/// trailer and recommendations.
pub fn overview<V: TrackedHost>(m: &Main<'_>, cx: &mut Context<V>) -> Vec<AnyElement> {
    let mut out = Vec::new();
    out.extend(countdown(m, cx));
    match &m.sections.facts {
        Load::Ready(f) => {
            if !f.related.is_empty() {
                let cards: Vec<(&MediaCard, Option<Relation>)> = f
                    .related
                    .iter()
                    .map(|r| (&r.card, Some(r.relation)))
                    .collect();
                out.push(cover_section(
                    "work-related",
                    cx.t("remote-work-related"),
                    &cards,
                    m.width,
                    m.images,
                    m.language,
                    cx,
                ));
            }
        }
        // The side panel says so, on every tab.
        Load::Failed(_) => {}
        Load::Idle | Load::Loading => {
            let n = cover_cols(m.width);
            let w = card_w(m.width, n, px(COVER_GAP));
            out.push(skeleton(Part::Facts, n, w, w * 1.5, cx));
        }
    }
    out.extend(characters(m, false, cx));
    out.extend(staff(m, false, cx));
    if let Some(f) = m.sections.facts.ready() {
        if let Some(t) = &f.trailer {
            out.push(trailer(m, t, cx));
        }
        if !f.recommendations.is_empty() {
            let cards: Vec<(&MediaCard, Option<Relation>)> =
                f.recommendations.iter().map(|c| (c, None)).collect();
            out.push(cover_section(
                "work-recommendations",
                cx.t("remote-work-recommendations"),
                &cards,
                m.width,
                m.images,
                m.language,
                cx,
            ));
        }
    }
    out
}

/// The next episode's countdown, while an anime airs.
fn countdown(m: &Main<'_>, cx: &App) -> Option<AnyElement> {
    let next = m.details.card.next_airing?;
    if m.details.card.media.kind != RemoteKind::Anime || next.airing_at <= m.now {
        return None;
    }
    let theme = Theme::get(cx);
    let c = theme.colors;
    let mut args = FluentArgs::new();
    args.set("episode", next.episode);
    args.set("wait", wait_label(m.now, next.airing_at, cx).to_string());
    let title = cx.t_args("remote-work-airs-in", &args);
    let mut args = FluentArgs::new();
    args.set("episode", next.episode);
    let of = match m.details.card.media.episodes {
        Some(total) => {
            args.set("total", total);
            cx.t_args("remote-work-episode-of", &args)
        }
        None => cx.t_args("schedule-episode", &args),
    };
    Some(
        div()
            .debug_selector(|| "work-countdown".into())
            .w_full()
            .flex()
            .items_center()
            .gap(px(16.0))
            .py(px(16.0))
            .px(px(18.0))
            .rounded(theme.radii.card)
            .bg(gpui::linear_gradient(
                90.0,
                gpui::linear_color_stop(with_alpha(c.accent, 0.10), 0.0),
                gpui::linear_color_stop(c.surface, 1.0),
            ))
            .border_1()
            .border_color(with_alpha(c.accent, 0.25))
            .child(icon(Icon::Clock, 20.0, c.accent_hover))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(theme.text.body)
                            .font_weight(theme.weights.bold)
                            .child(title),
                    )
                    .children(airs_at_label(next.airing_at, cx).map(|t| muted(t, cx))),
            )
            .child(div().flex_none().child(muted(of, cx)))
            .into_any_element(),
    )
}

/// "Manga · 2031": format and year.
fn card_meta(card: &MediaCard, cx: &App) -> SharedString {
    let mut parts = Vec::new();
    if let Some(f) = card.format {
        parts.push(cx.t(format_label(f)).to_string());
    }
    if let Some(y) = card.media.start_year {
        parts.push(y.to_string());
    }
    parts.join(" · ").into()
}

/// A grid of small covers that open their work.
fn cover_section<V: TrackedHost>(
    selector: &'static str,
    title: SharedString,
    cards: &[(&MediaCard, Option<Relation>)],
    width: Pixels,
    images: &Entity<ImageCache>,
    language: TitleLanguage,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let cols = cover_cols(width);
    let gap = px(COVER_GAP);
    let w = card_w(width, cols, gap);
    let items: Vec<AnyElement> = cards
        .iter()
        .enumerate()
        .map(|(i, (card, relation))| {
            let title = card
                .media
                .title
                .preferred_in(language)
                .unwrap_or("?")
                .to_owned();
            let url = crate::services::covers::best(&card.cover);
            let art = cover::art(
                &title,
                url.as_ref()
                    .map_or(cover::Art::Generated, cover::Art::Remote),
                images,
                false,
                theme.radii.md,
                cx,
            );
            let key = RemoteKey {
                kind: card.media.kind,
                id: card.media.id,
            };
            let chip = relation.map(|r| {
                div()
                    .absolute()
                    .left(px(6.0))
                    .bottom(px(6.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .bg(c.overlay_strong)
                    .text_size(theme.text.micro)
                    .font_weight(theme.weights.semibold)
                    .text_color(c.text)
                    .child(cx.t(relation_label(r)))
            });
            let meta = relation.is_some().then(|| card_meta(card, cx));
            let el = div()
                .id(SharedString::from(format!("{selector}-{i}")))
                .debug_selector(move || format!("{selector}-{i}"))
                .w(w)
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(Navigate(Route::Work(WorkKey::Remote(key))));
                }))
                .child(
                    div()
                        .relative()
                        .w(w)
                        .h(w * 1.5)
                        .rounded(theme.radii.md)
                        .child(art)
                        .children(chip),
                )
                .child({
                    // The title as drawn, for the title-language tests.
                    let shown = title.clone();
                    div()
                        .debug_selector(move || format!("{selector}-{i}-title:{shown}"))
                        .text_size(theme.text.caption)
                        .font_weight(theme.weights.semibold)
                        .line_height(gpui::relative(1.35))
                        .line_clamp(2)
                        .text_ellipsis()
                        .child(title)
                })
                .children(meta.map(|meta| {
                    div()
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .child(meta)
                }));
            super::focusable(el, &theme).into_any_element()
        })
        .collect();
    section(
        selector,
        heading_row(title, None, cx),
        div().flex().flex_wrap().gap(gap).children(items),
    )
}

/// A portrait `w` × `h`, generated art without one.
fn portrait<V: TrackedHost>(
    name: &str,
    image: Option<&tracker::ImageUrl>,
    w: Pixels,
    h: Pixels,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> AnyElement {
    let art = cover::art(
        name,
        image.map_or(cover::Art::Generated, cover::Art::Remote),
        images,
        false,
        px(0.0),
        cx,
    );
    div()
        .w(w)
        .h(h)
        .flex_none()
        .overflow_hidden()
        .child(art)
        .into_any_element()
}

fn character_card<V: TrackedHost>(
    i: usize,
    ch: &CharacterCredit,
    w: Pixels,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let face = portrait(
        &ch.character.name,
        ch.character.image.as_ref(),
        px(56.0),
        px(CHARACTER_H),
        images,
        cx,
    );
    let role = ch.role.map(|r| cx.t(role_label(r)));
    let voice = ch.voice.as_ref().map(|v| {
        let face = portrait(
            &v.actor.name,
            v.actor.image.as_ref(),
            px(56.0),
            px(CHARACTER_H),
            images,
            cx,
        );
        (v.actor.name.clone(), v.language.clone(), face)
    });
    let text = |top: String, bottom: Option<SharedString>, right: bool| {
        div()
            .flex_1()
            .min_w_0()
            .py(px(10.0))
            .px(px(12.0))
            .flex()
            .flex_col()
            .justify_between()
            .when(right, gpui::Styled::items_end)
            .child(
                div()
                    .max_w_full()
                    .text_size(theme.text.caption)
                    .font_weight(if right {
                        theme.weights.regular
                    } else {
                        theme.weights.semibold
                    })
                    .truncate()
                    .child(top),
            )
            .children(bottom.map(|b| {
                div()
                    .max_w_full()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .truncate()
                    .child(b)
            }))
    };
    let mut card = div()
        .debug_selector(move || format!("work-character-{i}"))
        .w(w)
        .h(px(CHARACTER_H))
        .flex_none()
        .flex()
        .rounded(theme.radii.lg)
        .bg(c.surface)
        .border_1()
        .border_color(c.border)
        .overflow_hidden()
        .child(face)
        .child(text(ch.character.name.clone(), role, false));
    if let Some((name, language, face)) = voice {
        card = card
            .child(text(name, language.map(SharedString::from), true))
            .child(face);
    }
    card.into_any_element()
}

fn staff_card<V: TrackedHost>(
    i: usize,
    s: &StaffCredit,
    w: Pixels,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let face = portrait(
        &s.person.name,
        s.person.image.as_ref(),
        px(ROW_H),
        px(ROW_H),
        images,
        cx,
    );
    div()
        .debug_selector(move || format!("work-staff-{i}"))
        .w(w)
        .h(px(ROW_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(12.0))
        .pr(px(12.0))
        .rounded(theme.radii.lg)
        .bg(c.surface)
        .border_1()
        .border_color(c.border)
        .overflow_hidden()
        .child(face)
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(theme.text.caption)
                        .font_weight(theme.weights.semibold)
                        .truncate()
                        .child(s.person.name.clone()),
                )
                .children(s.role.clone().map(|r| {
                    div()
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .truncate()
                        .child(r)
                })),
        )
        .into_any_element()
}

/// The characters: six on the overview with "View all", or every one
/// read so far on their tab, with "Show more".
pub fn characters<V: TrackedHost>(
    m: &Main<'_>,
    all: bool,
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    let list = &m.sections.characters;
    let gap = px(CARD_GAP);
    let cols = cols_for(m.width, 300.0, CARD_GAP, 1, 2);
    let w = card_w(m.width, cols, gap);
    let body = match (&list.state, list.items.is_empty()) {
        (Load::Failed(why), true) => failed(Part::Characters, *why, cx),
        (Load::Idle | Load::Loading, true) => {
            skeleton(Part::Characters, cols * 2, w, px(CHARACTER_H), cx)
        }
        (Load::Ready(()), true) => return None,
        _ => {
            let shown = if all {
                list.items.len()
            } else {
                list.items.len().min(OVERVIEW_CHARACTERS)
            };
            let cards: Vec<AnyElement> = list.items[..shown]
                .iter()
                .enumerate()
                .map(|(i, ch)| character_card(i, ch, w, m.images, cx))
                .collect();
            let more = if all {
                more(Part::Characters, list, cx)
            } else {
                None
            };
            div()
                .flex()
                .flex_col()
                .gap(gap)
                .child(div().flex().flex_wrap().gap(gap).children(cards))
                .children(more)
                .into_any_element()
        }
    };
    let right = (!all && list.count() > OVERVIEW_CHARACTERS).then(|| {
        view_all(
            "work-view-all-characters",
            list.count(),
            Tab::Characters,
            cx,
        )
    });
    let selector = if all {
        "work-all-characters"
    } else {
        "work-characters"
    };
    Some(section(
        selector,
        heading_row(cx.t("remote-work-tab-characters"), right, cx),
        body,
    ))
}

/// The staff: three on the overview, or everyone read so far on their tab.
pub fn staff<V: TrackedHost>(m: &Main<'_>, all: bool, cx: &mut Context<V>) -> Option<AnyElement> {
    let list = &m.sections.staff;
    let gap = px(CARD_GAP);
    let cols = cols_for(m.width, 220.0, CARD_GAP, 1, 3);
    let w = card_w(m.width, cols, gap);
    let body = match (&list.state, list.items.is_empty()) {
        (Load::Failed(why), true) => failed(Part::Staff, *why, cx),
        (Load::Idle | Load::Loading, true) => skeleton(Part::Staff, cols, w, px(ROW_H), cx),
        (Load::Ready(()), true) => return None,
        _ => {
            let shown = if all {
                list.items.len()
            } else {
                list.items.len().min(OVERVIEW_STAFF)
            };
            let cards: Vec<AnyElement> = list.items[..shown]
                .iter()
                .enumerate()
                .map(|(i, s)| staff_card(i, s, w, m.images, cx))
                .collect();
            let more = if all {
                more(Part::Staff, list, cx)
            } else {
                None
            };
            div()
                .flex()
                .flex_col()
                .gap(gap)
                .child(div().flex().flex_wrap().gap(gap).children(cards))
                .children(more)
                .into_any_element()
        }
    };
    let right = (!all && list.count() > OVERVIEW_STAFF)
        .then(|| view_all("work-view-all-staff", list.count(), Tab::Staff, cx));
    let selector = if all { "work-all-staff" } else { "work-staff" };
    Some(section(
        selector,
        heading_row(cx.t("remote-work-tab-staff"), right, cx),
        body,
    ))
}

fn view_all<V: TrackedHost>(
    id: &'static str,
    count: usize,
    tab: Tab,
    cx: &mut Context<V>,
) -> AnyElement {
    let mut args = FluentArgs::new();
    args.set("count", count);
    let label = cx.t_args("remote-work-view-all", &args);
    text_button(id, label, cx, move |this, cx| {
        this.tracked().pick_tab(tab, cx);
    })
}

/// "Show more" under a list with another page, a skeleton while that
/// loads, or its failure.
fn more<T, V: TrackedHost>(part: Part, list: &Paged<T>, cx: &mut Context<V>) -> Option<AnyElement> {
    match &list.state {
        Load::Loading => Some(skeleton(part, 1, px(200.0), px(36.0), cx)),
        Load::Failed(why) => Some(failed(part, *why, cx)),
        _ => {
            list.next?;
            let id: &'static str = match part {
                Part::Staff => "work-more-staff",
                _ => "work-more-characters",
            };
            Some(
                div()
                    .child(
                        action_button(id, cx.t("remote-work-show-more"), ButtonKind::Secondary, cx)
                            .debug_selector(move || id.into())
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.tracked().more(part, cx)),
                            ),
                    )
                    .into_any_element(),
            )
        }
    }
}

/// The trailer: a still with a play mark; a click opens the browser.
fn trailer<V: TrackedHost>(
    main: &Main<'_>,
    t: &tracker::Trailer,
    cx: &mut Context<V>,
) -> AnyElement {
    let (d, images) = (main.details, main.images);
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let w = main.width.min(px(TRAILER_W));
    let title = d
        .card
        .media
        .title
        .preferred_in(main.language)
        .unwrap_or("?")
        .to_owned();
    let art = match &t.thumbnail {
        Some(url) => cover::art(
            &title,
            cover::Art::Remote(url),
            images,
            false,
            theme.radii.card,
            cx,
        ),
        None => remote_work::banner_art(&title, d, images, cx),
    };
    let url = t.url.clone();
    let el = div()
        .id("work-trailer-open")
        .debug_selector(|| "work-trailer-open".into())
        .relative()
        .w(w)
        .h(w * (9.0 / 16.0))
        .flex_none()
        .rounded(theme.radii.card)
        .overflow_hidden()
        .bg(c.placeholder)
        .cursor_pointer()
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(div().absolute().inset_0().child(art))
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(theme.radii.card)
                .bg(with_alpha(c.background, 0.35))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(56.0))
                        .rounded_full()
                        .bg(with_alpha(c.background, 0.8))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(Icon::Play, 20.0, c.text)),
                ),
        )
        .child(
            div()
                .absolute()
                .left(px(12.0))
                .bottom(px(10.0))
                .text_size(theme.text.small)
                .text_color(c.text_sub)
                .child(cx.t("remote-work-opens-browser")),
        );
    section(
        "work-trailer",
        heading_row(cx.t("remote-work-trailer"), None, cx),
        super::focusable(el, &theme),
    )
}

/// Where an episode or chapter stands for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    /// Watched or read.
    Done,
    /// The next one to watch or read.
    Next,
    /// Not out yet.
    NotAired,
    /// Out, not watched yet, and not the next one.
    Open,
}

/// One row of the Episodes (or Chapters) tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Its number.
    pub number: u32,
    /// Its title, when known.
    pub title: Option<String>,
    /// When it aired or airs.
    pub airing_at: Option<u64>,
    /// Where it stands.
    pub state: RowState,
}

/// "Airs 3 Jun" for a row not out yet whose time is known.
#[must_use]
pub fn airs_note(r: &Row, cx: &App) -> Option<SharedString> {
    if r.state != RowState::NotAired {
        return None;
    }
    let day = day_label(r.airing_at?, cx)?;
    let mut args = FluentArgs::new();
    args.set("date", day);
    Some(cx.t_args("remote-work-airs-on", &args))
}

/// Most rows the Episodes tab holds.
pub const MAX_ROWS: u32 = 2000;

/// The rows of the Episodes tab: every episode the work has, as many as
/// the tracker counts or lists, each with its title, date and where it
/// stands against the user's progress; or a manga's chapters, when their
/// count is known. Empty when nothing is known.
#[must_use]
pub fn rows(d: &MediaDetails, episodes: Option<&[EpisodeInfo]>, now: u64) -> Vec<Row> {
    let progress = d.list_entry.as_ref().map_or(0, |e| e.progress.count);
    rows_at(d, episodes, progress, now)
}

/// [`rows`] against `progress`, as the lists have it now.
#[must_use]
pub fn rows_at(
    d: &MediaDetails,
    episodes: Option<&[EpisodeInfo]>,
    progress: u32,
    now: u64,
) -> Vec<Row> {
    let m = &d.card.media;
    let anime = m.kind == RemoteKind::Anime;
    let (airing, titles) = episode_info(episodes.unwrap_or_default(), m.episodes);
    let next_out = d.card.next_airing.filter(|_| anime).map(|n| n.episode);
    let count = if anime {
        // A long runner's count may be unknown and its schedule cut short:
        // never fewer rows than what was watched or has aired.
        let listed = airing
            .keys()
            .chain(titles.keys())
            .copied()
            .max()
            .unwrap_or(0);
        let aired = next_out.map_or(0, |e| e.saturating_sub(1));
        m.episodes.unwrap_or(0).max(listed).max(aired).max(progress)
    } else {
        m.chapters.unwrap_or(0).max(progress)
    };
    (1..=count.min(MAX_ROWS))
        .map(|n| {
            let airing_at = airing.get(&n).copied();
            let not_out = airing_at.is_some_and(|t| t > now) || next_out.is_some_and(|e| n >= e);
            let state = if n <= progress {
                RowState::Done
            } else if not_out {
                RowState::NotAired
            } else if n == progress + 1 {
                RowState::Next
            } else {
                RowState::Open
            };
            Row {
                number: n,
                title: titles.get(&n).map(|t| (*t).to_owned()),
                airing_at,
                state,
            }
        })
        .collect()
}

/// The airing times and titles of `episodes`, by number.
///
/// A title the tracker numbers past the work's `count` with no airing of
/// that number is a later season's numbering ("Episode 13" of a second
/// cour of 12). The titles are numbered again from 1 when the lowest
/// (episode 0 aside) is exactly `count + 1`, or when every title is past
/// the count and they run without a gap through exactly `count` numbers
/// (a third cour titled 25 to 36); other titles past the count are left
/// out, as the offset is not known. A title whose number the airing
/// schedule also uses is kept as numbered.
fn episode_info(
    episodes: &[EpisodeInfo],
    count: Option<u32>,
) -> (HashMap<u32, u64>, HashMap<u32, &str>) {
    let airing: HashMap<u32, u64> = episodes
        .iter()
        .filter_map(|e| Some((e.number, e.airing_at?)))
        .collect();
    let named = episodes
        .iter()
        .filter_map(|e| Some((e.number, e.title.as_deref()?)));
    let titles = match count {
        Some(count) if count > 0 => {
            let scheduled = |n: u32| airing.contains_key(&n);
            let past = |n: u32| n > count && !scheduled(n);
            let mut numbers: Vec<u32> = named.clone().map(|(n, _)| n).filter(|n| *n > 0).collect();
            numbers.sort_unstable();
            numbers.dedup();
            let whole_block = |first: u32| {
                numbers.iter().all(|n| past(*n))
                    && numbers.len() == count as usize
                    && numbers.last() == Some(&(first + count - 1))
            };
            let shift = match numbers.first() {
                Some(&first) if past(first) && (first == count + 1 || whole_block(first)) => {
                    first - 1
                }
                _ => 0,
            };
            named
                .filter_map(|(n, t)| {
                    if past(n) {
                        let n = n.checked_sub(shift)?;
                        (shift > 0 && (1..=count).contains(&n)).then_some((n, t))
                    } else {
                        ((1..=count).contains(&n) || scheduled(n)).then_some((n, t))
                    }
                })
                .collect()
        }
        _ => named.collect(),
    };
    (airing, titles)
}

/// The Episodes (or Chapters) tab.
pub fn episodes_tab<V: TrackedHost>(m: &Main<'_>, cx: &mut Context<V>) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let kind = m.details.card.media.kind;
    let title = cx.t(Tab::Episodes.label(kind));
    if kind == RemoteKind::Anime {
        match &m.sections.episodes {
            Load::Failed(why) => {
                let body = failed(Part::Episodes, *why, cx);
                return section("work-episodes", heading_row(title, None, cx), body);
            }
            Load::Idle | Load::Loading => {
                let body = skeleton(Part::Episodes, 6, m.width, px(ROW_H), cx);
                return section("work-episodes", heading_row(title, None, cx), body);
            }
            Load::Ready(_) => {}
        }
    }
    let known = m.sections.episodes.ready().map(|v| v.as_slice());
    let all = rows(m.details, known, m.now);
    if all.is_empty() {
        let none = match kind {
            RemoteKind::Anime => "remote-work-no-episodes",
            RemoteKind::Manga => "remote-work-no-chapters",
        };
        let body = div()
            .debug_selector(|| "work-episodes-none".into())
            .child(muted(cx.t(none), cx));
        return section("work-episodes", heading_row(title, None, cx), body);
    }
    let done = all.iter().filter(|r| r.state == RowState::Done).count();
    let mut args = FluentArgs::new();
    args.set("done", done);
    args.set("total", all.len());
    let summary = cx.t_args(
        match kind {
            RemoteKind::Anime => "remote-work-watched-of",
            RemoteKind::Manga => "remote-work-read-of",
        },
        &args,
    );
    let (from, to, anchor) = row_window(&all, m.earlier, m.rows.max(ROWS_STEP));
    let (row_focus, focus_at) = (m.tracked.row_focus(), m.tracked.focus_at());
    let row_els: Vec<AnyElement> = all[from..to]
        .iter()
        .enumerate()
        .map(|(i, r)| {
            episode_row(
                r,
                kind,
                (focus_at == Some(from + i)).then_some(&row_focus),
                cx,
            )
        })
        .collect();
    let show_earlier = (from > 0).then(|| earlier_button(m, from, &row_focus, cx));
    // The next episode, brought into view when the tab opens.
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let row_y = (anchor - from) as f32 * ROW_PITCH;
    let measure = rows_measure(m, from, row_y, cx.entity_id());
    let show_more = (to < all.len()).then(|| {
        rows_button(
            "work-more-rows",
            "remote-work-show-more",
            None,
            cx,
            |t, cx| {
                t.more_rows(cx);
            },
        )
    });
    let summary = div()
        .flex_none()
        .text_size(theme.text.caption)
        .text_color(c.text_muted)
        .child(summary)
        .into_any_element();
    section(
        "work-episodes",
        heading_row(title, Some(summary), cx),
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(ROW_GAP))
            .children(show_earlier)
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(ROW_GAP))
                    .child(measure)
                    .children(row_els),
            )
            .children(show_more),
    )
}

/// Measures the episode rows each frame: keeps the row on top in place
/// when rows are added above it, and brings the next episode into view.
fn rows_measure(m: &Main<'_>, from: usize, row_y: f32, view: gpui::EntityId) -> AnyElement {
    let handle = m.scroll.clone();
    let reveal = Rc::clone(&m.reveal);
    let (painted, held) = (m.tracked.rows_painted(), m.tracked.rows_held());
    let corrected = m.tracked.rows_corrected();
    gpui::canvas(
        move |bounds, _, cx| {
            let (top, offset) = (bounds.top().as_f32(), handle.offset().y.as_f32());
            // Rows were added above, and the click moved the scroll by
            // their height. What is left is a change in the layout above
            // them, such as the button going: a wheel scroll since moved
            // the offset and the rows alike, so it stays.
            if let Some(want) = held.take()
                && want.from == from
            {
                let moved = (top - offset) - (want.top - want.offset);
                if moved != 0.0 {
                    corrected.set(corrected.get() + moved.abs());
                    let o = handle.offset();
                    handle.set_offset(gpui::point(o.x, o.y - px(moved)));
                    cx.notify(view);
                }
            }
            painted.set(Some(tracked::RowsAt { from, top, offset }));
            reveal_row(&handle, &reveal, (bounds.top(), row_y), view, cx);
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_0()
    .into_any_element()
}

/// "Show earlier", above rows drawn from `from`.
fn earlier_button<V: TrackedHost>(
    m: &Main<'_>,
    from: usize,
    row_focus: &FocusHandle,
    cx: &mut Context<V>,
) -> AnyElement {
    // The last batch above: the button goes, and focus goes to the first
    // row in view rather than nowhere.
    let last = from <= ROWS_STEP;
    let scroll = m.scroll.clone();
    rows_button(
        "work-earlier-rows",
        "remote-work-show-earlier",
        last.then(|| row_focus.clone()),
        cx,
        move |t, cx| t.earlier_rows(&scroll, cx),
    )
}

/// "Show earlier" or "Show more" around the rows.
fn rows_button<V: TrackedHost>(
    id: &'static str,
    label: &'static str,
    focus_after: Option<FocusHandle>,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut Tracked, &mut Context<V>) + 'static,
) -> AnyElement {
    div()
        .child(
            action_button(id, cx.t(label), ButtonKind::Secondary, cx)
                .debug_selector(move || id.into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_click(this.tracked(), cx);
                    if let Some(f) = &focus_after {
                        window.focus(f, cx);
                    }
                })),
        )
        .into_any_element()
}

/// Space between episode rows.
const ROW_GAP: f32 = 10.0;

/// From the top of one episode row to the next.
pub const ROW_PITCH: f32 = ROW_H + ROW_GAP;

/// Rows shown before the next one when the tab opens.
pub const ROWS_BEFORE: usize = 10;

/// The rows of `all` to draw: from a little before the next one to
/// watch or read, `earlier` more above, and `shown` from there; and that
/// next one. Returns `(from, to, next)`.
#[must_use]
pub fn row_window(all: &[Row], earlier: usize, shown: usize) -> (usize, usize, usize) {
    let next = all
        .iter()
        .position(|r| r.state != RowState::Done)
        .unwrap_or(all.len().saturating_sub(1));
    let top = next.saturating_sub(ROWS_BEFORE);
    let from = top.saturating_sub(earlier);
    let to = all.len().min(top + shown);
    (from, to, next)
}

/// Scrolls `handle`, once `pending` asks for it, so that a row `row_y`
/// below `top` (where the list was painted) sits a third of the way
/// down the viewport.
/// `view` is drawn again with the new offset.
pub fn reveal_row(
    handle: &gpui::ScrollHandle,
    pending: &Cell<bool>,
    (top, row_y): (Pixels, f32),
    view_id: gpui::EntityId,
    cx: &mut App,
) {
    let view = handle.bounds();
    if !pending.get() || view.size.height <= px(0.0) {
        return;
    }
    pending.set(false);
    let offset = handle.offset();
    let row = top.as_f32() + row_y;
    let want = view.top().as_f32() + view.size.height.as_f32() / 3.0;
    let y = (offset.y.as_f32() - (row - want)).min(0.0);
    handle.set_offset(gpui::point(offset.x, px(y)));
    // A cached view draws its last frame again unless it is notified.
    cx.notify(view_id);
}

/// One row; `focus` makes it the row focus goes to.
#[allow(clippy::too_many_lines)] // One row, drawn top to bottom.
fn episode_row(r: &Row, kind: RemoteKind, focus: Option<&FocusHandle>, cx: &App) -> AnyElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let n = r.number;
    let mut args = FluentArgs::new();
    args.set("number", n);
    let fallback = cx.t_args(
        match kind {
            RemoteKind::Anime => "work-episode",
            RemoteKind::Manga => "work-chapter",
        },
        &args,
    );
    let title: SharedString = r.title.clone().map_or(fallback, SharedString::from);
    let date = r.airing_at.and_then(|t| day_label(t, cx)).map(|day| {
        if r.state == RowState::NotAired {
            let mut args = FluentArgs::new();
            args.set("date", day);
            cx.t_args("remote-work-airs-on", &args)
        } else {
            SharedString::from(day)
        }
    });
    let done_fill = with_alpha(c.success, 0.10);
    let next_fill = with_alpha(c.accent, 0.12);
    let (label, fg, bg) = match (r.state, kind) {
        (RowState::Done, RemoteKind::Anime) => ("remote-work-state-watched", c.success, done_fill),
        (RowState::Done, RemoteKind::Manga) => ("remote-work-state-read", c.success, done_fill),
        (RowState::Next, _) => ("remote-work-state-next", c.accent_hover, next_fill),
        (RowState::NotAired, RemoteKind::Anime) => (
            "remote-work-state-not-aired",
            c.text_muted,
            c.surface_raised,
        ),
        (RowState::NotAired, RemoteKind::Manga) => {
            ("remote-work-state-not-out", c.text_muted, c.surface_raised)
        }
        (RowState::Open, _) => ("", c.text_muted, c.surface_raised),
    };
    let chip = (!label.is_empty()).then(|| {
        div()
            .debug_selector(move || format!("work-row-state-{n}"))
            .flex_none()
            .px(px(9.0))
            .py(px(3.0))
            .rounded(px(7.0))
            .bg(bg)
            .text_color(fg)
            .text_size(theme.text.small)
            .font_weight(theme.weights.semibold)
            .child(cx.t(label))
    });
    let faded = r.state == RowState::NotAired;
    let thumb = (kind == RemoteKind::Anime).then(|| {
        div()
            .w(px(84.0))
            .h(px(48.0))
            .flex_none()
            .rounded(px(6.0))
            .bg(gpui::linear_gradient(
                135.0,
                gpui::linear_color_stop(c.surface_raised, 0.0),
                gpui::linear_color_stop(c.placeholder, 1.0),
            ))
            .when(faded, |d| d.opacity(0.4))
    });
    div()
        .debug_selector(move || format!("work-row-{n}"))
        .h(px(ROW_H))
        .w_full()
        .flex()
        .items_center()
        .gap(px(14.0))
        .pl(px(8.0))
        .pr(px(14.0))
        .rounded(theme.radii.lg)
        .bg(c.surface)
        .border_1()
        .border_color(c.border)
        .children(thumb)
        .child(
            div()
                .w(px(36.0))
                .flex_none()
                .text_size(theme.text.caption)
                .font_weight(theme.weights.bold)
                .text_color(c.text_muted)
                .child(n.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(theme.text.caption)
                        .font_weight(theme.weights.semibold)
                        .truncate()
                        .child(title),
                )
                .children(date.map(|d| {
                    div()
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .child(d)
                })),
        )
        .children(chip)
        .when_some(focus, InteractiveElement::track_focus)
        .into_any_element()
}

/// The Characters or Staff tab.
pub fn credits_tab<V: TrackedHost>(m: &Main<'_>, tab: Tab, cx: &mut Context<V>) -> AnyElement {
    let el = match tab {
        Tab::Staff => staff(m, true, cx),
        _ => characters(m, true, cx),
    };
    el.unwrap_or_else(|| {
        let none = match tab {
            Tab::Staff => "remote-work-no-staff",
            _ => "remote-work-no-characters",
        };
        div()
            .debug_selector(|| "work-credits-none".into())
            .child(muted(cx.t(none), cx))
            .into_any_element()
    })
}

/// Now, in seconds since the Unix epoch.
#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[path = "work_details_tests.rs"]
pub(crate) mod tests;
