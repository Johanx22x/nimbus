// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Discover's filter bar, its advanced panel and the chips of the
//! filters on, as the approved design draws them.
//!
//! - The bar is one row on a wide window: the search twice as wide as
//!   each control, then the controls, then the sliders button that opens
//!   the advanced panel, with a badge of how many of its filters are on.
//!   On a narrow one it wraps into rows of three equal cells, the search
//!   alone on the first and the button gaining its label.
//! - The panel holds the filters the bar has no room for: country of
//!   origin, source material, the ranges (years, then episodes and
//!   duration for anime, chapters and volumes for manga), the minimum tag
//!   percentage and whether works in the user's lists show. Three columns
//!   wide, one narrow. It stays open or closed for the app session.
//! - Every filter on is a chip that removes it, with Clear all. On a
//!   narrow window, chips that would wrap past two lines collapse into one
//!   "N filters" chip that opens them.
//!
//! The header scrolls with the grid, drawn over its top padding, so its
//! height is worked out before it is drawn: every part here has a fixed
//! height, and chips are laid out in rows here from their measured text
//! rather than left to wrap.

use std::ops::Range;

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Context, DragMoveEvent, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, canvas, div,
    prelude::FluentBuilder as _, px, relative,
};
use tracker::{CountRange, Country, SourceMaterial};

use super::{
    DiscoverView, FILTER_GAP, FIRST_YEAR, LABEL_GAP, LABEL_H, format_label, season_label,
    status_label,
};
use crate::{
    i18n::Translate,
    nav::MediaKind,
    services::discover::{self, Filters, NameState, Presence, SOURCES},
    theme::Theme,
    ui::{
        focusable,
        icons::{Icon, icon},
    },
};

/// The narrowest a unit of the bar gets before it wraps: each control is
/// one unit, the search two.
pub const BAR_UNIT_MIN: Pixels = px(110.0);

/// Cells to a row of the wrapped bar.
const NARROW_COLS: usize = 3;

/// Between the bar, the panel and the chips.
pub const SECTION_GAP: Pixels = px(16.0);

/// The panel's padding, across and down.
const PANEL_PAD_X: Pixels = px(22.0);
const PANEL_PAD_Y: Pixels = px(20.0);

/// The panel's grid gaps, wide: across and down; narrow, down.
const PANEL_GAP_X: Pixels = px(32.0);
const PANEL_GAP_Y: Pixels = px(24.0);
const PANEL_GAP_NARROW: Pixels = px(22.0);

/// The narrowest the panel is laid out in three columns.
pub const PANEL_WIDE_MIN: Pixels = px(768.0);

/// A chip of the chips row, and of the panel's chip groups.
pub const CHIP_H: Pixels = px(32.0);
const CHIP_GAP: Pixels = px(8.0);
const OPTION_GAP: Pixels = px(6.0);

/// Between a panel cell's label and its control.
const CELL_GAP: Pixels = px(10.0);

/// A range: its track and the line of its ends under it.
const TRACK_H: Pixels = px(22.0);
const ENDS_H: Pixels = px(16.0);
const KNOB: Pixels = px(16.0);

/// The "In my lists" switch.
const PRESENCE_H: Pixels = px(44.0);

/// The panel's foot: the line above it, the gap under it, and Reset.
const FOOT_TOP: Pixels = px(14.0);
const RESET_H: Pixels = px(36.0);
const RESET_PAD_X: Pixels = px(14.0);

/// The badge on the sliders button.
const BADGE: Pixels = px(18.0);

/// Most chip rows shown before a narrow window collapses them.
pub const CHIP_ROWS_MAX: usize = 2;

/// The ranges' bounds: the ends of their tracks. The top end of every
/// count is open ("150+").
const EPISODES_MAX: u32 = 150;
const DURATION_MAX: u32 = 170;
const CHAPTERS_MAX: u32 = 500;
const VOLUMES_MAX: u32 = 50;

/// A slider of the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slider {
    /// The years the works started in.
    Years,
    /// Episodes.
    Episodes,
    /// Minutes per episode.
    Duration,
    /// Chapters.
    Chapters,
    /// Volumes.
    Volumes,
    /// The minimum tag percentage: one knob.
    TagRank,
}

/// One end of a range slider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Knob {
    /// The lower end, or the only knob.
    Lo,
    /// The upper end.
    Hi,
}

/// A knob being dragged.
#[derive(Clone, Copy, Debug)]
struct Dragged(Slider, Knob);

/// What a dragged knob draws under the pointer: nothing, the knob itself
/// moves.
struct NoGhost;

impl Render for NoGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Slider {
    /// The ends of its track.
    #[must_use]
    pub fn bounds(self, newest_year: u16) -> (u32, u32) {
        match self {
            Self::Years => (u32::from(FIRST_YEAR), u32::from(newest_year)),
            Self::Episodes => (1, EPISODES_MAX),
            Self::Duration => (1, DURATION_MAX),
            Self::Chapters => (1, CHAPTERS_MAX),
            Self::Volumes => (1, VOLUMES_MAX),
            Self::TagRank => (0, 100),
        }
    }

    /// The range it sets in `f`.
    fn range(self, f: &Filters) -> CountRange {
        let a = &f.advanced;
        match self {
            Self::Years => a.years,
            Self::Episodes => a.episodes,
            Self::Duration => a.duration,
            Self::Chapters => a.chapters,
            Self::Volumes => a.volumes,
            Self::TagRank => CountRange {
                min: a.min_tag_rank.map(u32::from),
                max: None,
            },
        }
    }

    fn range_mut(self, f: &mut Filters) -> Option<&mut CountRange> {
        let a = &mut f.advanced;
        Some(match self {
            Self::Years => &mut a.years,
            Self::Episodes => &mut a.episodes,
            Self::Duration => &mut a.duration,
            Self::Chapters => &mut a.chapters,
            Self::Volumes => &mut a.volumes,
            Self::TagRank => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Years => "discover-years",
            Self::Episodes => "discover-episodes",
            Self::Duration => "discover-duration",
            Self::Chapters => "discover-chapters",
            Self::Volumes => "discover-volumes",
            Self::TagRank => "discover-tag-rank",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Years => "years",
            Self::Episodes => "episodes",
            Self::Duration => "duration",
            Self::Chapters => "chapters",
            Self::Volumes => "volumes",
            Self::TagRank => "tag-rank",
        }
    }

    /// The sliders of `tab`'s panel, in order.
    #[must_use]
    pub fn of(tab: MediaKind) -> [Self; 4] {
        match tab {
            MediaKind::Anime => [Self::Years, Self::Episodes, Self::Duration, Self::TagRank],
            MediaKind::Manga => [Self::Years, Self::Chapters, Self::Volumes, Self::TagRank],
        }
    }
}

/// Sets knob `knob` of `slider` in `f` to `value`, kept inside the track
/// and on its side of the other knob. A knob at the end of its track
/// leaves that end open.
pub fn set_knob(f: &mut Filters, slider: Slider, knob: Knob, value: u32, newest_year: u16) {
    let (lo, hi) = slider.bounds(newest_year);
    let value = value.clamp(lo, hi);
    let Some(range) = slider.range_mut(f) else {
        // The tag rank: 0 is any.
        f.advanced.min_tag_rank = u8::try_from(value).ok().filter(|v| *v > 0);
        return;
    };
    match knob {
        Knob::Lo => {
            let value = value.min(range.max.unwrap_or(hi));
            range.min = (value > lo).then_some(value);
        }
        Knob::Hi => {
            let value = value.max(range.min.unwrap_or(lo));
            range.max = (value < hi).then_some(value);
        }
    }
}

/// The value at `frac` (0 to 1) of `slider`'s track.
#[must_use]
pub fn value_at(slider: Slider, frac: f32, newest_year: u16) -> u32 {
    let (lo, hi) = slider.bounds(newest_year);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )] // Spans of a few thousand at most.
    let step = ((hi - lo) as f32 * frac.clamp(0.0, 1.0)).round() as u32;
    lo + step
}

/// The fraction of `slider`'s track at `value`.
fn frac_of(slider: Slider, value: u32, newest_year: u16) -> f32 {
    let (lo, hi) = slider.bounds(newest_year);
    #[allow(clippy::cast_precision_loss)] // Spans of a few thousand at most.
    let f = (value.clamp(lo, hi) - lo) as f32 / (hi - lo).max(1) as f32;
    f
}

/// The value a range shows: "12 – 26", "150+" at an open top, the unit
/// after; `None` while nothing is set.
fn range_text(slider: Slider, r: CountRange, newest_year: u16, cx: &App) -> Option<SharedString> {
    if r.is_open() {
        return None;
    }
    let (lo, hi) = slider.bounds(newest_year);
    let end = |v: u32, top: bool| -> String {
        if top && slider != Slider::Years {
            let mut args = FluentArgs::new();
            args.set("from", v.to_string());
            cx.t_args("discover-range-open", &args).to_string()
        } else {
            v.to_string()
        }
    };
    let from = end(r.min.unwrap_or(lo), false);
    let to = end(r.max.unwrap_or(hi), r.max.is_none());
    let mut args = FluentArgs::new();
    args.set("from", from);
    args.set("to", to);
    let text = cx.t_args("discover-range", &args);
    Some(if slider == Slider::Duration {
        let mut args = FluentArgs::new();
        args.set("value", text.to_string());
        cx.t_args("discover-minutes", &args)
    } else {
        text
    })
}

/// The width `text` takes in `size` and `weight`, as it is drawn.
#[must_use]
pub fn text_width(
    text: &str,
    size: Pixels,
    weight: FontWeight,
    window: &Window,
    theme: &Theme,
) -> Pixels {
    let mut font = gpui::font(theme.font_family.clone());
    font.weight = weight;
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(SharedString::from(text.to_owned()), size, &[run], None)
        .width
}

/// Items of `widths` in rows of at most `avail`, `gap` apart: the range
/// of each row. An item wider than the row has one to itself.
#[must_use]
pub fn flow(widths: &[Pixels], avail: Pixels, gap: Pixels) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut start = 0;
    let mut used = px(0.0);
    for (ix, w) in widths.iter().enumerate() {
        let need = if ix == start { *w } else { used + gap + *w };
        if ix > start && need > avail {
            rows.push(start..ix);
            start = ix;
            used = *w;
        } else {
            used = need;
        }
    }
    if start < widths.len() {
        rows.push(start..widths.len());
    }
    rows
}

#[allow(clippy::cast_precision_loss)] // A handful of rows.
fn rows_h(rows: usize, h: Pixels, gap: Pixels) -> Pixels {
    if rows == 0 {
        px(0.0)
    } else {
        h * rows as f32 + gap * (rows - 1) as f32
    }
}

/// How the bar is laid out across a width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarPlan {
    /// One row: search, controls and the button side by side.
    pub wide: bool,
    /// A control's width; the search takes two and a gap (wide) or the
    /// whole row (narrow).
    pub unit: Pixels,
    /// Rows of cells.
    pub rows: usize,
}

impl BarPlan {
    /// The bar across `width` with `controls` controls besides the search
    /// and the button, in controls `control` px tall.
    #[must_use]
    pub fn new(width: Pixels, controls: usize, control: Pixels) -> Self {
        #[allow(clippy::cast_precision_loss)] // A handful of controls.
        let n = controls as f32;
        // The search is two units and the gap between them: n + 2 units
        // and as many gaps, with the button's.
        let unit = (width - control - FILTER_GAP * (n + 2.0)) / (n + 2.0);
        if unit >= BAR_UNIT_MIN {
            return Self {
                wide: true,
                unit,
                rows: 1,
            };
        }
        #[allow(clippy::cast_precision_loss)] // Three.
        let cols = NARROW_COLS as f32;
        Self {
            wide: false,
            unit: ((width - FILTER_GAP * (cols - 1.0)) / cols).max(px(0.0)),
            rows: 1 + (controls + 1).div_ceil(NARROW_COLS),
        }
    }

    /// Its height.
    #[must_use]
    pub fn height(&self, control: Pixels) -> Pixels {
        rows_h(self.rows, LABEL_H + LABEL_GAP + control, FILTER_GAP)
    }
}

/// How a chip of the chips row looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipLook {
    /// A filter on.
    Plain,
    /// A genre or tag picked in.
    In,
    /// A genre or tag picked out: struck through.
    Out,
    /// The studio.
    Studio,
    /// Picked but not applied, as the account's content settings leave
    /// it out: dimmed, with a tooltip saying so.
    NotApplied,
    /// Picked but not applied, as the genres and tags could not be read
    /// to vouch for it: dimmed, with a tooltip saying so.
    NotRead,
}

/// What removing a chip takes away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipAction {
    /// The search.
    Search,
    /// A genre, in or out.
    Genre(String),
    /// A tag, in or out.
    Tag(String),
    /// The year, and the season with it.
    Year,
    /// The season.
    Season,
    /// Every format.
    Formats,
    /// Every status.
    Statuses,
    /// The country.
    Country,
    /// Every source.
    Sources,
    /// A range.
    Range(Slider),
    /// The list filter.
    Presence,
    /// The studio.
    Studio,
}

/// A chip of the chips row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    /// What it says.
    pub label: SharedString,
    /// How it looks.
    pub look: ChipLook,
    /// What removing it does.
    pub action: ChipAction,
}

/// The chips row across a width.
#[derive(Clone, Debug, PartialEq)]
pub struct ChipsPlan {
    /// The chips, in order.
    pub chips: Vec<Chip>,
    /// Each chip's width.
    pub widths: Vec<Pixels>,
    /// Folded into one "N filters" chip.
    pub collapsed: bool,
    /// The items of each row drawn: chip indices, then Clear all (and the
    /// folding chip) as the last items.
    pub rows: Vec<Range<usize>>,
    /// Widths of the items drawn, in order: the chips shown, then the
    /// folding chip if any, then Clear all.
    pub items: Vec<Pixels>,
}

impl Chip {
    /// Why it is not applied, as the id of the tooltip that says so:
    /// `None` for a chip that is.
    #[must_use]
    pub fn not_applied(&self) -> Option<&'static str> {
        match self.look {
            ChipLook::NotApplied => Some("discover-chip-not-applied"),
            ChipLook::NotRead => Some("discover-chip-not-read"),
            _ => None,
        }
    }
}

impl ChipsPlan {
    /// Its height; nothing without chips.
    #[must_use]
    pub fn height(&self) -> Pixels {
        rows_h(self.rows.len(), CHIP_H, CHIP_GAP)
    }
}

/// The advanced panel across a width.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelPlan {
    /// Three columns, or one.
    pub wide: bool,
    /// A column's width.
    pub cell: Pixels,
    /// Rows of the country chips and of the source chips.
    pub country_rows: Vec<Range<usize>>,
    /// Rows of the source chips.
    pub source_rows: Vec<Range<usize>>,
    /// Lines of the note.
    pub note_lines: usize,
    /// Its height, border included.
    pub height: Pixels,
}

/// The header's parts across a width: what every height is.
#[derive(Clone, Debug, PartialEq)]
pub struct HeaderPlan {
    /// The bar.
    pub bar: BarPlan,
    /// The panel, when open.
    pub panel: Option<PanelPlan>,
    /// The chips row.
    pub chips: ChipsPlan,
}

fn chip_cell_h(rows: usize) -> Pixels {
    LABEL_H + CELL_GAP + rows_h(rows, CHIP_H, OPTION_GAP)
}

const RANGE_CELL_H: Pixels = px(18.0 + 10.0 + 22.0 + 10.0 + 16.0);
const PRESENCE_CELL_H: Pixels = px(18.0 + 10.0 + 44.0);

/// The labels of the country chips: Any, then each country.
fn country_labels(cx: &App) -> Vec<SharedString> {
    std::iter::once(cx.t("discover-any"))
        .chain(discover::COUNTRIES.iter().map(|c| cx.t(country_label(*c))))
        .collect()
}

/// The sources a tab offers: every one, as the tracker files both kinds
/// under the same set.
fn sources() -> &'static [SourceMaterial] {
    &SOURCES
}

pub(super) fn country_label(c: Country) -> &'static str {
    match c {
        Country::Japan => "country-japan",
        Country::SouthKorea => "country-south-korea",
        Country::China => "country-china",
        Country::Taiwan => "country-taiwan",
    }
}

fn option_width(label: &str, window: &Window, theme: &Theme) -> Pixels {
    text_width(
        label,
        theme.text.caption,
        theme.weights.semibold,
        window,
        theme,
    ) + px(24.0)
}

/// Lines `text` takes at `width` in the panel note's type.
fn note_lines(text: &str, width: Pixels, window: &Window, theme: &Theme) -> usize {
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
            theme.text.caption,
            &[run],
            Some(width.max(px(1.0))),
            None,
        )
        .map_or(1, |lines| {
            lines.iter().map(|l| l.wrap_boundaries().len() + 1).sum()
        })
}

fn note_line_h(theme: &Theme) -> Pixels {
    theme.text.caption * theme.line.base
}

/// The note's width inside the panel: the foot less its icon and Reset.
/// `reset` is Reset's text width; the icon and Reset sit beside the
/// note, a medium gap apart.
fn note_width(inner: Pixels, reset: Pixels, theme: &Theme) -> Pixels {
    let reset = reset + RESET_PAD_X * 2.0 + px(2.0);
    (inner - px(15.0) - reset - theme.spacing.md * 2.0).max(px(1.0))
}

impl PanelPlan {
    /// The panel across `width` on `tab`.
    #[must_use]
    pub fn new(width: Pixels, window: &Window, cx: &App) -> Self {
        let theme = Theme::get(cx);
        let inner = (width - PANEL_PAD_X * 2.0 - px(2.0)).max(px(0.0));
        let wide = width >= PANEL_WIDE_MIN;
        let cell = if wide {
            (inner - PANEL_GAP_X * 2.0) / 3.0
        } else {
            inner
        };
        let span2 = if wide {
            cell * 2.0 + PANEL_GAP_X
        } else {
            inner
        };
        let widths = |labels: Vec<SharedString>| -> Vec<Pixels> {
            labels
                .iter()
                .map(|l| option_width(l, window, theme))
                .collect()
        };
        let country_rows = flow(&widths(country_labels(cx)), cell, OPTION_GAP);
        let source_labels: Vec<SharedString> = sources()
            .iter()
            .map(|s| cx.t(super::super::work_details::source_label(*s)))
            .collect();
        let source_rows = flow(&widths(source_labels), span2, OPTION_GAP);
        let reset = text_width(
            &cx.t("discover-reset-advanced"),
            theme.text.caption,
            theme.weights.semibold,
            window,
            theme,
        );
        let note = cx.t("discover-advanced-note");
        let note_lines = note_lines(&note, note_width(inner, reset, theme), window, theme);
        #[allow(clippy::cast_precision_loss)] // A few lines.
        let foot = (note_line_h(theme) * note_lines as f32).max(RESET_H);
        let country = chip_cell_h(country_rows.len());
        let source = chip_cell_h(source_rows.len());
        let grid = if wide {
            country.max(source)
                + PANEL_GAP_Y
                + RANGE_CELL_H
                + PANEL_GAP_Y
                + RANGE_CELL_H.max(PRESENCE_CELL_H)
        } else {
            country + source + RANGE_CELL_H * 4.0 + PRESENCE_CELL_H + PANEL_GAP_NARROW * 6.0
        };
        let height = px(2.0) + PANEL_PAD_Y * 2.0 + grid + px(20.0) + px(1.0) + FOOT_TOP + foot;
        Self {
            wide,
            cell,
            country_rows,
            source_rows,
            note_lines,
            height,
        }
    }
}

impl DiscoverView {
    /// The caption's words for the ranges and the tag rank `f` sends.
    pub(super) fn range_parts(&self, f: &Filters, cx: &App) -> Vec<SharedString> {
        let newest = self.newest_year();
        let mut out = Vec::new();
        for slider in Slider::of(self.tab) {
            let id = match slider {
                Slider::Years => None,
                Slider::Episodes => Some("discover-caption-episodes"),
                Slider::Duration => Some("discover-caption-duration"),
                Slider::Chapters => Some("discover-caption-chapters"),
                Slider::Volumes => Some("discover-caption-volumes"),
                Slider::TagRank => {
                    if let Some(rank) = f.advanced.min_tag_rank {
                        let mut args = FluentArgs::new();
                        args.set("value", rank.to_string());
                        out.push(cx.t_args("discover-caption-tag-rank", &args));
                    }
                    continue;
                }
            };
            let Some(text) = range_text(slider, slider.range(f), newest, cx) else {
                continue;
            };
            out.push(match id {
                Some(id) => {
                    let mut args = FluentArgs::new();
                    args.set("value", text.to_string());
                    cx.t_args(id, &args)
                }
                None => text,
            });
        }
        out
    }

    /// The newest year the Year range reaches: next year.
    pub(super) fn newest_year(&self) -> u16 {
        self.lists
            .seasons()
            .map_or(2026, |s| s.current.year)
            .saturating_add(1)
    }

    /// The controls of the bar besides the search: four for manga, which
    /// has no season, five for anime.
    pub(super) fn control_count(&self) -> usize {
        if self.tab == MediaKind::Anime { 5 } else { 4 }
    }

    /// How many filters of the advanced panel are on: the button's badge.
    #[must_use]
    pub fn advanced_count(&self) -> usize {
        let signed_in = self.lists.tag().viewer.is_some();
        self.filters().advanced.count(self.tab, signed_in)
    }

    /// Whether the advanced panel is open.
    #[must_use]
    pub fn panel_open(&self) -> bool {
        self.panel_open
    }

    /// Opens or closes the advanced panel.
    pub fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        self.panel_open = !self.panel_open;
        cx.notify();
    }

    /// Opens or closes the chips folded into one.
    pub fn toggle_chips(&mut self, cx: &mut Context<Self>) {
        self.chips_open = !self.chips_open;
        cx.notify();
    }

    /// Puts back every filter of the advanced panel.
    pub fn reset_advanced(&mut self, cx: &mut Context<Self>) {
        self.update_filters(Filters::reset_advanced, cx);
    }

    /// Moves knob `knob` of `slider` to `value`.
    pub fn set_slider(&mut self, slider: Slider, knob: Knob, value: u32, cx: &mut Context<Self>) {
        let newest = self.newest_year();
        self.update_filters(|f| set_knob(f, slider, knob, value, newest), cx);
    }

    /// The chips of the filters on, in the bar's order, then the panel's.
    /// The studio comes first. A genre or tag picked that cannot be sent
    /// shows as not applied.
    #[must_use]
    #[allow(clippy::too_many_lines)] // One chip per filter, in the bar's order.
    pub fn chips(&self, cx: &App) -> Vec<Chip> {
        let f = self.filters();
        let tab = self.tab;
        let adult = self.lists.adult();
        let vocab = self.lists.vocabulary();
        let mut out = Vec::new();
        let chip = |label: SharedString, look, action| Chip {
            label,
            look,
            action,
        };
        let arg = |id: &str, key: &str, value: String| {
            let mut args = FluentArgs::new();
            args.set(key.to_owned(), value);
            cx.t_args(id, &args)
        };
        if let Some(s) = &f.studio {
            out.push(chip(
                arg("discover-chip-studio", "name", s.name.clone()),
                ChipLook::Studio,
                ChipAction::Studio,
            ));
        }
        if let Some(text) = &f.search {
            out.push(chip(
                arg("discover-caption-search", "text", text.clone()),
                ChipLook::Plain,
                ChipAction::Search,
            ));
        }
        let genres = self.genres.ready().unwrap_or_default();
        let tags = self.tags.ready().unwrap_or_default();
        let genre_label = |n: &String| -> SharedString {
            genres
                .iter()
                .find(|g| g.name == *n)
                .map_or_else(|| n.clone(), |g| g.label.clone())
                .into()
        };
        let tag_label = |n: &String| -> SharedString {
            tags.iter()
                .find(|t| t.name == *n)
                .map_or_else(|| n.clone(), |t| t.label.clone())
                .into()
        };
        let unread = self.names_failed();
        let look = |state: NameState, picked: ChipLook| match state {
            NameState::Refused => ChipLook::NotApplied,
            NameState::Waiting if unread => ChipLook::NotRead,
            _ => picked,
        };
        for (names, out_names, label, state, action) in [
            (
                &f.genres,
                &f.genres_out,
                &genre_label as &dyn Fn(&String) -> SharedString,
                &(|n: &str| vocab.genre_state(n, adult)) as &dyn Fn(&str) -> NameState,
                ChipAction::Genre as fn(String) -> ChipAction,
            ),
            (
                &f.tags,
                &f.tags_out,
                &tag_label,
                &|n: &str| vocab.tag_state(n, adult),
                ChipAction::Tag,
            ),
        ] {
            for n in names {
                out.push(chip(
                    label(n),
                    look(state(n), ChipLook::In),
                    action(n.clone()),
                ));
            }
            for n in out_names {
                out.push(chip(
                    label(n),
                    look(state(n), ChipLook::Out),
                    action(n.clone()),
                ));
            }
        }
        let year = discover::sent_year(tab, &f, self.lists.seasons());
        match (f.season.filter(|_| tab == MediaKind::Anime), year) {
            (Some(season), Some(year)) => {
                out.push(chip(
                    season_label(tracker::SeasonYear { season, year }, cx),
                    ChipLook::Plain,
                    ChipAction::Season,
                ));
                if f.year.is_some() {
                    out.push(chip(
                        year.to_string().into(),
                        ChipLook::Plain,
                        ChipAction::Year,
                    ));
                }
            }
            (None, Some(year)) => {
                out.push(chip(
                    year.to_string().into(),
                    ChipLook::Plain,
                    ChipAction::Year,
                ));
            }
            _ => {}
        }
        let kind = crate::services::convert::tab_kind(tab);
        let formats: Vec<String> = f
            .formats
            .iter()
            .filter(|x| x.kind() == kind)
            .map(|x| cx.t(format_label(*x)).to_string())
            .collect();
        if !formats.is_empty() {
            out.push(chip(
                arg("discover-chip-format", "value", formats.join(", ")),
                ChipLook::Plain,
                ChipAction::Formats,
            ));
        }
        if !f.statuses.is_empty() {
            let names: Vec<String> = f
                .statuses
                .iter()
                .map(|s| cx.t(status_label(*s, tab)).to_string())
                .collect();
            out.push(chip(
                arg("discover-chip-status", "value", names.join(", ")),
                ChipLook::Plain,
                ChipAction::Statuses,
            ));
        }
        let a = &f.advanced;
        if let Some(c) = a.country {
            out.push(chip(
                arg(
                    "discover-chip-country",
                    "value",
                    cx.t(country_label(c)).to_string(),
                ),
                ChipLook::Plain,
                ChipAction::Country,
            ));
        }
        if !a.sources.is_empty() {
            let names: Vec<String> = a
                .sources
                .iter()
                .map(|s| {
                    cx.t(super::super::work_details::source_label(*s))
                        .to_string()
                })
                .collect();
            out.push(chip(
                arg("discover-chip-source", "value", names.join(", ")),
                ChipLook::Plain,
                ChipAction::Sources,
            ));
        }
        let newest = self.newest_year();
        for slider in Slider::of(tab) {
            let id = match slider {
                Slider::Years => "discover-chip-years",
                Slider::Episodes => "discover-chip-episodes",
                Slider::Duration => "discover-chip-duration",
                Slider::Chapters => "discover-chip-chapters",
                Slider::Volumes => "discover-chip-volumes",
                Slider::TagRank => {
                    if let Some(rank) = a.min_tag_rank {
                        out.push(chip(
                            arg("discover-chip-tag-rank", "value", rank.to_string()),
                            ChipLook::Plain,
                            ChipAction::Range(slider),
                        ));
                    }
                    continue;
                }
            };
            if let Some(text) = range_text(slider, slider.range(&f), newest, cx) {
                out.push(chip(
                    arg(id, "value", text.to_string()),
                    ChipLook::Plain,
                    ChipAction::Range(slider),
                ));
            }
        }
        // Signed out, the list filter is not sent: no chip says it is.
        let presence = if self.lists.tag().viewer.is_some() {
            a.presence
        } else {
            Presence::Any
        };
        match presence {
            Presence::Any => {}
            Presence::Hide => out.push(chip(
                cx.t("discover-chip-hide-listed"),
                ChipLook::Plain,
                ChipAction::Presence,
            )),
            Presence::Only => out.push(chip(
                cx.t("discover-chip-only-listed"),
                ChipLook::Plain,
                ChipAction::Presence,
            )),
        }
        out
    }

    /// Takes away what the chip `action` stands for.
    pub fn remove_chip(&mut self, action: &ChipAction, cx: &mut Context<Self>) {
        if *action == ChipAction::Search {
            self.controls.search.update(cx, super::TextField::clear);
            self.search_debounce = None;
            self.set_search("", cx);
            return;
        }
        let action = action.clone();
        self.update_filters(
            move |f| match action {
                ChipAction::Search => {}
                ChipAction::Genre(n) => {
                    f.genres.retain(|g| *g != n);
                    f.genres_out.retain(|g| *g != n);
                }
                ChipAction::Tag(n) => {
                    f.tags.retain(|t| *t != n);
                    f.tags_out.retain(|t| *t != n);
                }
                ChipAction::Year => {
                    f.year = None;
                    f.season = None;
                }
                ChipAction::Season => f.season = None,
                ChipAction::Formats => f.formats.clear(),
                ChipAction::Statuses => f.statuses.clear(),
                ChipAction::Country => f.advanced.country = None,
                ChipAction::Sources => f.advanced.sources.clear(),
                ChipAction::Range(Slider::TagRank) => f.advanced.min_tag_rank = None,
                ChipAction::Range(s) => {
                    if let Some(r) = s.range_mut(f) {
                        *r = CountRange::default();
                    }
                }
                ChipAction::Presence => f.advanced.presence = Presence::Any,
                ChipAction::Studio => f.studio = None,
            },
            cx,
        );
    }

    /// Lays out the chips row across `width`, folding it into one chip
    /// on a narrow bar when it would take more than [`CHIP_ROWS_MAX`]
    /// rows, unless it was opened.
    pub(super) fn chips_plan(
        &self,
        width: Pixels,
        narrow: bool,
        window: &Window,
        cx: &App,
    ) -> ChipsPlan {
        let theme = Theme::get(cx);
        let chips = self.chips(cx);
        if chips.is_empty() {
            return ChipsPlan {
                chips,
                widths: Vec::new(),
                collapsed: false,
                rows: Vec::new(),
                items: Vec::new(),
            };
        }
        let widths: Vec<Pixels> = chips
            .iter()
            .map(|c| chip_width(&c.label, window, theme))
            .collect();
        let clear = text_width(
            &cx.t("discover-clear-all"),
            theme.text.caption,
            theme.weights.semibold,
            window,
            theme,
        ) + px(20.0);
        let mut items = widths.clone();
        items.push(clear);
        let rows = flow(&items, width, CHIP_GAP);
        if !narrow || rows.len() <= CHIP_ROWS_MAX {
            return ChipsPlan {
                chips,
                widths,
                collapsed: false,
                rows,
                items,
            };
        }
        let fold = chip_width(&self.fold_label(chips.len(), cx), window, theme);
        let items = if self.chips_open {
            let mut items = widths.clone();
            items.push(fold);
            items.push(clear);
            items
        } else {
            vec![fold, clear]
        };
        ChipsPlan {
            rows: flow(&items, width, CHIP_GAP),
            chips,
            widths,
            collapsed: !self.chips_open,
            items,
        }
    }

    fn fold_label(&self, count: usize, cx: &App) -> SharedString {
        if self.chips_open {
            return cx.t("discover-chips-fewer");
        }
        let mut args = FluentArgs::new();
        args.set("count", count);
        cx.t_args("discover-chips-collapsed", &args)
    }

    /// The header's parts across `width`.
    pub(super) fn header_plan(&self, width: Pixels, window: &Window, cx: &App) -> HeaderPlan {
        let theme = Theme::get(cx);
        let bar = BarPlan::new(width, self.control_count(), theme.layout.control);
        HeaderPlan {
            bar,
            panel: self.panel_open.then(|| PanelPlan::new(width, window, cx)),
            chips: self.chips_plan(width, !bar.wide, window, cx),
        }
    }

    /// The height of the parts between the title and the caption: the
    /// bar, the panel and the chips, with their gaps.
    pub(super) fn filters_height(plan: &HeaderPlan, theme: &Theme) -> Pixels {
        let mut h = plan.bar.height(theme.layout.control);
        if let Some(p) = &plan.panel {
            h += SECTION_GAP + p.height;
        }
        if !plan.chips.rows.is_empty() {
            h += SECTION_GAP + plan.chips.height();
        }
        h
    }

    // -----------------------------------------------------------------
    // Drawing.

    /// The bar, the panel and the chips, as `plan` lays them out.
    pub(super) fn filter_area(
        &mut self,
        plan: &HeaderPlan,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bar = self.filter_bar(plan.bar, width, window, cx);
        let panel = plan
            .panel
            .as_ref()
            .map(|p| self.advanced_panel(p, width, cx));
        let chips = (!plan.chips.rows.is_empty()).then(|| self.chips_row(&plan.chips, window, cx));
        div()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .child(bar)
            .children(panel)
            .children(chips)
            .into_any_element()
    }

    fn filter_bar(
        &mut self,
        plan: BarPlan,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = &self.controls;
        let labelled = |label: &str, el: AnyElement, cx: &App| {
            super::DiscoverView::labelled(cx.t(label), el, Theme::get(cx))
        };
        let mut cells: Vec<AnyElement> = vec![
            labelled("discover-names", c.names.clone().into_any_element(), cx),
            labelled("discover-year", c.year.clone().into_any_element(), cx),
        ];
        if self.tab == MediaKind::Anime {
            cells.push(labelled(
                "discover-season",
                c.season.clone().into_any_element(),
                cx,
            ));
        }
        cells.push(labelled(
            "discover-format",
            c.format.clone().into_any_element(),
            cx,
        ));
        cells.push(labelled(
            if self.tab == MediaKind::Anime {
                "discover-status"
            } else {
                "discover-status-manga"
            },
            c.status.clone().into_any_element(),
            cx,
        ));
        let search = labelled(
            "discover-search",
            div()
                .debug_selector(|| "discover-search".into())
                .child(c.search.clone())
                .into_any_element(),
            cx,
        );
        let button = self.filters_button(!plan.wide, window, cx);
        // The button lines up with the controls: an empty label above it.
        let button = div()
            .flex()
            .flex_col()
            .gap(LABEL_GAP)
            .child(div().h(LABEL_H))
            .child(button)
            .into_any_element();
        let row = |items: Vec<(Pixels, AnyElement)>| {
            div().flex().gap(FILTER_GAP).children(
                items
                    .into_iter()
                    .map(|(w, el)| div().w(w).flex_none().min_w_0().child(el)),
            )
        };
        let body = if plan.wide {
            let mut items = vec![(plan.unit * 2.0 + FILTER_GAP, search)];
            items.extend(cells.into_iter().map(|el| (plan.unit, el)));
            items.push((theme.layout.control, button));
            vec![row(items)]
        } else {
            let mut rows = vec![row(vec![(width, search)])];
            cells.push(button);
            let mut cells = cells.into_iter().peekable();
            while cells.peek().is_some() {
                rows.push(row(cells
                    .by_ref()
                    .take(NARROW_COLS)
                    .map(|el| (plan.unit, el))
                    .collect()));
            }
            rows
        };
        div()
            .debug_selector(|| "discover-filters".into())
            .flex()
            .flex_col()
            .gap(FILTER_GAP)
            .children(body)
            .into_any_element()
    }

    /// The sliders button: an icon (with its label on a narrow bar), and
    /// the badge while advanced filters are on.
    fn filters_button(
        &mut self,
        labelled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let open = self.panel_open;
        let count = self.advanced_count();
        let fg = if open { c.accent_hover } else { c.text_sub };
        let el = div()
            .id("discover-more-filters")
            .debug_selector(|| "discover-more-filters".into())
            .relative()
            .h(theme.layout.control)
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(theme.spacing.sm)
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(if open { c.accent } else { c.border })
            .bg(if open {
                gpui::Rgba {
                    a: 0.14,
                    ..c.accent
                }
            } else {
                c.surface
            })
            .text_color(fg)
            .text_size(theme.text.caption)
            .font_weight(theme.weights.semibold)
            .hover(move |s| s.border_color(c.border_strong))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx)))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    this.toggle_panel(cx);
                    cx.stop_propagation();
                }
            }))
            .tooltip(crate::ui::activity::tooltip(cx.t("discover-advanced")))
            .when(!labelled, |el| {
                self.with_focus_hint(
                    "discover-more-filters",
                    el,
                    cx.t("discover-advanced"),
                    window,
                    cx,
                )
            })
            .child(icon(Icon::Filters, 18.0, fg))
            .when(labelled, |d| d.child(cx.t("discover-more-filters")))
            .when(count > 0, |d| {
                d.child(
                    div()
                        .debug_selector(|| "discover-filters-badge".into())
                        .absolute()
                        .top(px(-6.0))
                        .right(px(-6.0))
                        .h(BADGE)
                        .min_w(BADGE)
                        .px(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(BADGE / 2.0)
                        .bg(c.accent)
                        .text_color(c.on_accent)
                        .text_size(theme.text.micro)
                        .font_weight(theme.weights.heavy)
                        .child(count.to_string()),
                )
            });
        focusable(el, &theme).into_any_element()
    }

    /// One chip of the panel's chip groups.
    fn option_chip(
        selector: String,
        label: SharedString,
        on: bool,
        theme: &Theme,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let id = SharedString::from(selector.clone());
        let el = div()
            .id(id)
            .debug_selector(move || selector.clone())
            .h(CHIP_H)
            .px(px(11.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme.radii.chip)
            .border_1()
            .whitespace_nowrap()
            .text_size(theme.text.caption)
            .font_weight(theme.weights.semibold)
            .when(on, |d| {
                d.border_color(c.accent)
                    .bg(gpui::Rgba {
                        a: 0.14,
                        ..c.accent
                    })
                    .text_color(c.accent_hover)
            })
            .when(!on, move |d| {
                d.border_color(c.border_strong)
                    .text_color(c.text_sub)
                    .hover(move |s| s.bg(c.surface_raised))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)));
        focusable(el, theme).child(label).into_any_element()
    }

    fn cell_label(label: SharedString, hint: Option<SharedString>, theme: &Theme) -> AnyElement {
        div()
            .h(LABEL_H)
            .flex()
            .justify_between()
            .gap(theme.spacing.sm)
            .text_size(theme.text.caption)
            .line_height(relative(theme.line.card))
            .font_weight(theme.weights.semibold)
            .text_color(theme.colors.text_sub)
            .child(div().min_w_0().truncate().child(label))
            .children(hint.map(|h| {
                div()
                    .flex_none()
                    .font_weight(theme.weights.medium)
                    .text_color(theme.colors.text_muted)
                    .child(h)
            }))
            .into_any_element()
    }

    fn chip_group(
        label: SharedString,
        hint: SharedString,
        rows: &[Range<usize>],
        chips: Vec<AnyElement>,
        width: Pixels,
        theme: &Theme,
    ) -> AnyElement {
        let mut chips = chips.into_iter();
        let rows: Vec<_> = rows
            .iter()
            .map(|r| {
                div()
                    .h(CHIP_H)
                    .flex()
                    .gap(OPTION_GAP)
                    .children(chips.by_ref().take(r.len()))
            })
            .collect();
        div()
            .w(width)
            .flex_none()
            .flex()
            .flex_col()
            .gap(CELL_GAP)
            .child(Self::cell_label(label, Some(hint), theme))
            .child(div().flex().flex_col().gap(OPTION_GAP).children(rows))
            .into_any_element()
    }

    fn country_group(&self, plan: &PanelPlan, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let picked = self.filters().advanced.country;
        let mut chips = vec![Self::option_chip(
            "discover-country-any".into(),
            cx.t("discover-any"),
            picked.is_none(),
            &theme,
            |this, cx| this.update_filters(|f| f.advanced.country = None, cx),
            cx,
        )];
        for (ix, country) in discover::COUNTRIES.iter().copied().enumerate() {
            chips.push(Self::option_chip(
                format!("discover-country-{ix}"),
                cx.t(country_label(country)),
                picked == Some(country),
                &theme,
                move |this, cx| this.update_filters(|f| f.advanced.country = Some(country), cx),
                cx,
            ));
        }
        Self::chip_group(
            cx.t("discover-country"),
            cx.t("discover-country-hint"),
            &plan.country_rows,
            chips,
            plan.cell,
            &theme,
        )
    }

    fn source_group(&self, plan: &PanelPlan, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let picked = self.filters().advanced.sources;
        let chips = sources()
            .iter()
            .copied()
            .enumerate()
            .map(|(ix, s)| {
                Self::option_chip(
                    format!("discover-source-{ix}"),
                    cx.t(super::super::work_details::source_label(s)),
                    picked.contains(&s),
                    &theme,
                    move |this, cx| this.update_filters(|f| f.advanced.toggle_source(s), cx),
                    cx,
                )
            })
            .collect();
        Self::chip_group(
            cx.t("discover-sources"),
            cx.t("discover-sources-hint"),
            &plan.source_rows,
            chips,
            width,
            &theme,
        )
    }

    /// A range slider, or the tag rank's single knob.
    #[allow(clippy::too_many_lines)] // The label line, the track and its ends.
    fn slider(&self, slider: Slider, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let f = self.filters();
        let newest = self.newest_year();
        let (lo, hi) = slider.bounds(newest);
        let range = slider.range(&f);
        let on = !range.is_open();
        let value = if slider == Slider::TagRank {
            range.min.map(|v| {
                let mut args = FluentArgs::new();
                args.set("value", v.to_string());
                cx.t_args("discover-percent", &args)
            })
        } else {
            range_text(slider, range, newest, cx)
        };
        let unit = |v: u32, top: bool| -> SharedString {
            let text = if top && slider != Slider::Years && slider != Slider::TagRank {
                format!("{v}+")
            } else {
                v.to_string()
            };
            match slider {
                Slider::Duration => {
                    let mut args = FluentArgs::new();
                    args.set("value", text);
                    cx.t_args("discover-minutes", &args)
                }
                Slider::TagRank => {
                    let mut args = FluentArgs::new();
                    args.set("value", text);
                    cx.t_args("discover-percent", &args)
                }
                _ => text.into(),
            }
        };
        let knobs: Vec<(Knob, f32)> = if slider == Slider::TagRank {
            vec![(Knob::Lo, frac_of(slider, range.min.unwrap_or(lo), newest))]
        } else {
            vec![
                (Knob::Lo, frac_of(slider, range.min.unwrap_or(lo), newest)),
                (Knob::Hi, frac_of(slider, range.max.unwrap_or(hi), newest)),
            ]
        };
        let (from, to) = if slider == Slider::TagRank {
            (0.0, knobs[0].1)
        } else {
            (knobs[0].1, knobs[1].1)
        };
        let fill = if on { c.accent } else { c.border_strong };
        let tracks = self.tracks.clone();
        let track_id = format!("discover-slider-{}", slider.id());
        let knob_els: Vec<AnyElement> = knobs
            .iter()
            .map(|(knob, frac)| {
                let (knob, frac) = (*knob, *frac);
                let selector = format!("{track_id}-{}", if knob == Knob::Lo { "lo" } else { "hi" });
                let id = SharedString::from(selector.clone());
                let step = |v: u32, down: bool, (lo, hi): (u32, u32)| {
                    if down {
                        v.saturating_sub(1).max(lo)
                    } else {
                        (v + 1).min(hi)
                    }
                };
                let el = div()
                    .id(id)
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .top(px(3.0))
                    .left(relative(frac))
                    .ml(-KNOB / 2.0)
                    .size(KNOB)
                    .rounded_full()
                    .bg(c.text)
                    .border_2()
                    .border_color(if on { c.accent } else { c.border_strong })
                    .cursor_pointer()
                    .on_drag(Dragged(slider, knob), |_, _, _, cx| cx.new(|_| NoGhost))
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                        let down = match e.keystroke.key.as_str() {
                            "left" | "down" => true,
                            "right" | "up" => false,
                            _ => return,
                        };
                        let f = this.filters();
                        let newest = this.newest_year();
                        let bounds = slider.bounds(newest);
                        let r = slider.range(&f);
                        let now = match knob {
                            Knob::Lo => r.min.unwrap_or(bounds.0),
                            Knob::Hi => r.max.unwrap_or(bounds.1),
                        };
                        this.set_slider(slider, knob, step(now, down, bounds), cx);
                        cx.stop_propagation();
                    }));
                focusable(el, &theme).into_any_element()
            })
            .collect();
        let track = div()
            .id(SharedString::from(track_id.clone()))
            .debug_selector(move || track_id.clone())
            .relative()
            .h(TRACK_H)
            .w_full()
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<Dragged>, _, cx| {
                let Dragged(s, knob) = *e.drag(cx);
                if s != slider {
                    return;
                }
                let b = e.bounds;
                let frac = (e.event.position.x - b.left()) / b.size.width.max(px(1.0));
                let value = value_at(slider, frac, this.newest_year());
                this.set_slider(slider, knob, value, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let Some(b) = this.tracks.borrow().get(&slider).copied() else {
                        return;
                    };
                    let frac = (e.position.x - b.left()) / b.size.width.max(px(1.0));
                    let newest = this.newest_year();
                    let value = value_at(slider, frac, newest);
                    // The nearer knob moves to where the track was pressed.
                    let f = this.filters();
                    let r = slider.range(&f);
                    let (lo, hi) = slider.bounds(newest);
                    let knob = if slider == Slider::TagRank
                        || value.abs_diff(r.min.unwrap_or(lo))
                            <= value.abs_diff(r.max.unwrap_or(hi))
                    {
                        Knob::Lo
                    } else {
                        Knob::Hi
                    };
                    this.set_slider(slider, knob, value, cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(9.0))
                    .h(px(4.0))
                    .rounded(px(2.0))
                    .bg(c.border_strong),
            )
            .child(
                div()
                    .absolute()
                    .top(px(9.0))
                    .h(px(4.0))
                    .left(relative(from))
                    .w(relative((to - from).max(0.0)))
                    .rounded(px(2.0))
                    .bg(fill),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        tracks.borrow_mut().insert(slider, bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .children(knob_els);
        let value_el = div()
            .flex_none()
            .font_weight(theme.weights.semibold)
            .text_color(if on { c.accent_hover } else { c.text_muted })
            .child(value.unwrap_or_else(|| cx.t("discover-any")));
        let top_open = slider != Slider::Years && slider != Slider::TagRank;
        div()
            .w(width)
            .flex_none()
            .flex()
            .flex_col()
            .gap(CELL_GAP)
            .child(
                div()
                    .h(LABEL_H)
                    .flex()
                    .justify_between()
                    .gap(theme.spacing.sm)
                    .text_size(theme.text.caption)
                    .line_height(relative(theme.line.card))
                    .font_weight(theme.weights.semibold)
                    .text_color(c.text_sub)
                    .child(div().min_w_0().truncate().child(cx.t(slider.label())))
                    .child(value_el),
            )
            .child(track)
            .child(
                div()
                    .h(ENDS_H)
                    .flex()
                    .justify_between()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(unit(lo, false))
                    .child(unit(hi, top_open)),
            )
            .into_any_element()
    }

    /// The "In my lists" switch: three segments, off while signed out.
    fn presence(&self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let picked = self.filters().advanced.presence;
        let signed_in = self.lists.tag().viewer.is_some();
        let segments = [
            (Presence::Any, "discover-presence-any"),
            (Presence::Hide, "discover-presence-hide"),
            (Presence::Only, "discover-presence-only"),
        ]
        .into_iter()
        .map(|(p, label)| {
            let on = p == picked;
            let selector = format!(
                "discover-presence-{}",
                label.trim_start_matches("discover-presence-")
            );
            let el = div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .flex_1()
                .min_w_0()
                .h_full()
                .px(theme.spacing.sm)
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .rounded(px(7.0))
                .text_size(theme.text.small)
                .line_height(relative(1.2))
                .font_weight(if on {
                    theme.weights.semibold
                } else {
                    theme.weights.medium
                })
                .when(on, |d| d.bg(c.border_strong).text_color(c.text))
                .when(!on, |d| d.text_color(c.text_muted))
                .when(signed_in, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.text_color(c.text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_filters(|f| f.advanced.presence = p, cx);
                        }))
                });
            // Signed out they cannot be picked: no tab stops.
            if signed_in {
                focusable(el, &theme).child(cx.t(label)).into_any_element()
            } else {
                el.child(cx.t(label)).into_any_element()
            }
        })
        .collect::<Vec<_>>();
        let switch = div()
            .id("discover-presence")
            .debug_selector(|| "discover-presence".into())
            .h(PRESENCE_H)
            .p(theme.spacing.xs)
            .flex()
            .gap(theme.spacing.xs)
            .rounded(theme.radii.lg)
            .bg(c.background)
            .border_1()
            .border_color(c.border)
            .when(!signed_in, |d| {
                d.opacity(0.45).tooltip(crate::ui::activity::tooltip(
                    cx.t("discover-presence-signed-out"),
                ))
            })
            .children(segments);
        div()
            .w(width)
            .flex_none()
            .flex()
            .flex_col()
            .gap(CELL_GAP)
            .child(Self::cell_label(cx.t("discover-presence"), None, &theme))
            .child(switch)
            .into_any_element()
    }

    fn advanced_panel(
        &self,
        plan: &PanelPlan,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let inner = (width - PANEL_PAD_X * 2.0 - px(2.0)).max(px(0.0));
        let span2 = if plan.wide {
            plan.cell * 2.0 + PANEL_GAP_X
        } else {
            inner
        };
        let [years, a, b, rank] = Slider::of(self.tab);
        let country = self.country_group(plan, cx);
        let source = self.source_group(plan, span2, cx);
        let years = self.slider(years, plan.cell, cx);
        let a = self.slider(a, plan.cell, cx);
        let b = self.slider(b, plan.cell, cx);
        let rank = self.slider(rank, plan.cell, cx);
        let presence = self.presence(span2, cx);
        let grid = if plan.wide {
            let row = |items: Vec<AnyElement>| {
                div().flex().items_start().gap(PANEL_GAP_X).children(items)
            };
            div()
                .flex()
                .flex_col()
                .gap(PANEL_GAP_Y)
                .child(row(vec![country, source]))
                .child(row(vec![years, a, b]))
                .child(row(vec![rank, presence]))
        } else {
            div()
                .flex()
                .flex_col()
                .gap(PANEL_GAP_NARROW)
                .children([country, source, years, a, b, rank, presence])
        };
        #[allow(clippy::cast_precision_loss)] // A few lines.
        let note_h = note_line_h(&theme) * plan.note_lines as f32;
        let reset = action_reset(cx);
        div()
            .debug_selector(|| "discover-advanced".into())
            .h(plan.height)
            .overflow_hidden()
            .px(PANEL_PAD_X)
            .py(PANEL_PAD_Y)
            .flex()
            .flex_col()
            .gap(px(20.0))
            .rounded(theme.radii.card)
            .bg(c.surface_low)
            .border_1()
            .border_color(c.border)
            .child(grid)
            .child(
                div()
                    .pt(FOOT_TOP)
                    .border_t_1()
                    .border_color(c.border)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(icon(Icon::Info, 15.0, c.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(note_h)
                            .text_size(theme.text.caption)
                            .line_height(relative(theme.line.base))
                            .text_color(c.text_muted)
                            // Its own height, as the text wraps: what the
                            // planned one is checked against.
                            .child(
                                div()
                                    .debug_selector(|| "discover-advanced-note".into())
                                    .child(cx.t("discover-advanced-note")),
                            ),
                    )
                    .child(reset),
            )
            .into_any_element()
    }

    fn chips_row(
        &mut self,
        plan: &ChipsPlan,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let mut items: Vec<AnyElement> = Vec::new();
        if !plan.collapsed {
            for (ix, (chip, w)) in plan.chips.iter().zip(&plan.widths).enumerate() {
                items.push(self.filter_chip(ix, chip, *w, window, cx));
            }
        }
        let folds = plan.items.len() > plan.chips.len() + 1 || plan.collapsed;
        if folds {
            let fold_w = if plan.collapsed {
                plan.items[0]
            } else {
                plan.items[plan.chips.len()]
            };
            items.push(self.fold_chip(plan.chips.len(), fold_w, cx));
        }
        items.push(clear_all(*plan.items.last().unwrap_or(&px(0.0)), cx));
        let mut items = items.into_iter();
        let rows: Vec<_> = plan
            .rows
            .iter()
            .map(|r| {
                div()
                    .h(CHIP_H)
                    .flex()
                    .items_center()
                    .gap(CHIP_GAP)
                    .children(items.by_ref().take(r.len()))
            })
            .collect();
        div()
            .debug_selector(|| "discover-chips".into())
            .flex()
            .flex_col()
            .gap(CHIP_GAP)
            .text_size(theme.text.caption)
            .children(rows)
            .into_any_element()
    }

    fn fold_chip(&self, count: usize, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let el = div()
            .id("discover-chips-fold")
            .debug_selector(|| "discover-chips-fold".into())
            .w(width)
            .h(CHIP_H)
            .flex_none()
            .px(px(11.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .rounded(CHIP_H / 2.0)
            .border_1()
            .border_color(c.accent)
            .bg(gpui::Rgba { a: 0.1, ..c.accent })
            .text_color(c.accent_hover)
            .font_weight(theme.weights.semibold)
            .whitespace_nowrap()
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.toggle_chips(cx)))
            .child(self.fold_label(count, cx))
            .child(icon(
                if self.chips_open {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                },
                13.0,
                c.accent_hover,
            ));
        focusable(el, &theme).into_any_element()
    }

    fn filter_chip(
        &mut self,
        ix: usize,
        chip: &Chip,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let tint = |color: gpui::Rgba, a: f32| gpui::Rgba { a, ..color };
        let (fg, border, bg) = match chip.look {
            ChipLook::Plain => (c.text_sub, c.border_strong, c.surface),
            ChipLook::In => (c.accent_hover, tint(c.accent, 0.45), tint(c.accent, 0.1)),
            ChipLook::Out => (c.error, tint(c.error, 0.45), tint(c.error, 0.1)),
            ChipLook::Studio => (c.anime.0, tint(c.anime.0, 0.45), tint(c.anime.0, 0.1)),
            ChipLook::NotApplied | ChipLook::NotRead => (c.text_muted, c.border, c.surface_low),
        };
        let selector = format!("discover-chip-{ix}");
        let action = chip.action.clone();
        let mut args = FluentArgs::new();
        args.set("label", chip.label.to_string());
        let remove_label = cx.t_args("discover-chip-remove", &args);
        // Reached with Tab, the remove button says what the tooltip would:
        // a chip not applied, why.
        let hint = chip
            .not_applied()
            .map_or_else(|| remove_label.clone(), |why| cx.t(why));
        let remove = div()
            .id(("discover-chip-remove", ix))
            .debug_selector(move || format!("discover-chip-remove-{ix}"))
            .size(px(22.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(tint(fg, 0.15)))
            .tooltip(crate::ui::activity::tooltip(remove_label))
            .on_click(cx.listener(move |this, _, _, cx| this.remove_chip(&action, cx)))
            .child(icon(Icon::Close, 13.0, fg));
        let remove = self.with_focus_hint(
            format!("discover-chip-remove-{ix}"),
            focusable(remove, &theme),
            hint,
            window,
            cx,
        );
        let el = div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .w(width)
            .h(CHIP_H)
            .flex_none()
            .pl(px(11.0))
            .pr(px(4.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .rounded(CHIP_H / 2.0)
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .whitespace_nowrap()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(chip.look == ChipLook::Out, Styled::line_through)
                    .when(chip.look == ChipLook::Studio, |d| {
                        d.font_weight(theme.weights.semibold)
                    })
                    .child(chip.label.clone()),
            )
            .when_some(chip.not_applied(), |d, why| {
                d.tooltip(crate::ui::activity::tooltip(cx.t(why)))
            })
            .child(remove);
        el.into_any_element()
    }
}

impl DiscoverView {
    /// `el`, tracked by a focus handle of its own under `key`, showing
    /// `hint` under it while focused from the keyboard: what its tooltip
    /// says to the pointer, which GPUI shows on hover only.
    fn with_focus_hint(
        &mut self,
        key: impl Into<SharedString>,
        el: gpui::Stateful<gpui::Div>,
        hint: SharedString,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let key = key.into();
        let handle = self
            .hint_focus
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let shown = handle.is_focused(window) && window.last_input_was_keyboard();
        let theme = Theme::get(cx);
        let c = theme.colors;
        el.track_focus(&handle).relative().when(shown, |el| {
            el.child(
                gpui::deferred(
                    div()
                        .debug_selector(move || format!("{key}-hint"))
                        .absolute()
                        .top(relative(1.0))
                        .right_0()
                        .mt(px(6.0))
                        .px(theme.spacing.sm)
                        .py(theme.spacing.xs)
                        .rounded(theme.radii.md)
                        .bg(c.surface_raised)
                        .border_1()
                        .border_color(c.border_strong)
                        .text_size(theme.text.small)
                        .font_weight(theme.weights.regular)
                        .text_color(c.text)
                        .whitespace_nowrap()
                        .child(hint),
                )
                .with_priority(1),
            )
        })
    }
}

/// A chip's width: its label, the padding and the remove button.
fn chip_width(label: &str, window: &Window, theme: &Theme) -> Pixels {
    text_width(
        label,
        theme.text.caption,
        theme.weights.semibold,
        window,
        theme,
    ) + px(11.0 + 4.0 + 22.0 + 4.0 + 2.0)
}

fn clear_all(width: Pixels, cx: &mut Context<DiscoverView>) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let el = div()
        .id("discover-clear-all")
        .debug_selector(|| "discover-clear-all".into())
        .w(width)
        .h(CHIP_H)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.radii.chip)
        .text_color(c.accent_hover)
        .font_weight(theme.weights.semibold)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(c.surface_raised))
        .on_click(cx.listener(|this, _, _, cx| this.clear_filters(cx)))
        .child(cx.t("discover-clear-all"));
    focusable(el, &theme).into_any_element()
}

impl DiscoverView {
    /// The caption's quiet Retry, while a studio's works stopped coming.
    pub(super) fn studio_retry(cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let el = div()
            .id("discover-studio-retry")
            .debug_selector(|| "discover-studio-retry".into())
            .flex_none()
            .px(theme.spacing.xs)
            .rounded(theme.radii.sm)
            .text_size(theme.text.caption)
            .font_weight(theme.weights.semibold)
            .text_color(c.text)
            .underline()
            .text_decoration_color(c.border_strong)
            .cursor_pointer()
            .hover(move |s| s.text_color(c.accent).text_decoration_color(c.accent))
            .on_click(cx.listener(|this, _, _, cx| this.retry_studio(cx)))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    this.retry_studio(cx);
                    cx.stop_propagation();
                }
            }));
        focusable(el, &theme)
            .child(cx.t("discover-studio-retry"))
            .into_any_element()
    }
}

fn action_reset(cx: &mut Context<DiscoverView>) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let el = div()
        .id("discover-reset-advanced")
        .debug_selector(|| "discover-reset-advanced".into())
        .flex_none()
        .h(RESET_H)
        .px(RESET_PAD_X)
        .flex()
        .items_center()
        .rounded(theme.radii.md)
        .border_1()
        .border_color(c.border_strong)
        .bg(c.surface)
        .text_size(theme.text.caption)
        .font_weight(theme.weights.semibold)
        .text_color(c.text)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(c.surface_raised))
        .on_click(cx.listener(|this, _, _, cx| this.reset_advanced(cx)));
    focusable(el, &theme)
        .child(cx.t("discover-reset-advanced"))
        .into_any_element()
}
