// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Episodes (or Chapters) tab's list, on the tracker's work page and
//! on the page of a work in the lists: one continuous list of compact
//! rows (number, title, date and where each stands), drawn only near the
//! viewport, with tools to move through a long one.
//!
//! A list asks only for as much as it needs ([`tier`]):
//!
//! - up to [`PLAIN_MAX`] rows, or any list the viewport holds whole: the
//!   rows alone, the next one marked in its own row;
//! - up to [`FULL_FROM`] less one: the page's scrollbar marks the list
//!   and names the row under the pointer, and a button goes to the next
//!   one;
//! - longer: also a field to jump to a number and a menu of runs of
//!   [`RANGE`] rows.
//!
//! The rows are part of the page: no box and no scroll container of their
//! own. The page's [`super::scrollbar`] is the list's: [`EpisodeNav::overlay`]
//! hands it where the rows are, the progress and the next row to mark, and
//! the bubble that names a row.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Element, ElementId, Entity, EntityId,
    FocusHandle, GlobalElementId, InspectorElementId, InteractiveElement, IntoElement,
    KeyDownEvent, LayoutId, ParentElement, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement, Style, Styled, Window, div, point, prelude::FluentBuilder as _, px,
};
use tracker::MediaKind as RemoteKind;

use super::{
    ButtonKind, action_button,
    icons::{Icon, icon},
    input::{FieldEvent, TextField},
    scrollbar::{self, Marks, Overlay, ScrollbarState},
    select::{Select, SelectEvent},
    tracked::TrackedHost,
};
use crate::{
    i18n::Translate,
    scroll::SmoothScrollHandle,
    theme::{Theme, with_alpha},
};

/// The height of a row, and of a heading among them: fixed, so only the
/// rows near the viewport are drawn.
pub const ROW_H: f32 = 44.0;

/// The height of the column titles over the rows.
pub const HEAD_H: f32 = 36.0;

/// The most rows drawn without any tools. Two dozen rows (a season or
/// two, about 1 060 px) are read by scrolling the page; a scrollbar or a
/// jump field would be clutter. Any list the viewport holds whole is drawn
/// this way too: on a tall window, up to about 30 rows.
pub const PLAIN_MAX: usize = 24;

/// The fewest rows that get the jump field and the menu of runs. Up to a
/// hundred rows (about 4 400 px, four or five screens at 1 440 px, eight
/// at 600 px) the scrollbar and the button to the next one are enough;
/// past that, finding a number by dragging takes the jump field.
pub const FULL_FROM: usize = 101;

/// The rows in each run of the menu.
pub const RANGE: usize = 100;

/// The widest the list gets: rows run no wider than the prototype's.
pub const LIST_MAX: f32 = 1100.0;

/// The most digits the jump field takes.
const JUMP_CHARS: usize = 6;

/// How much a list asks for. See the module's documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// The rows alone.
    Plain,
    /// The list marked on the page's scrollbar, and the button to the
    /// next row.
    Bar,
    /// Also the jump field and the menu of runs.
    Full,
}

/// The tier of a list of `rows` rows, `items` with its headings, in a
/// viewport `view_h` tall.
#[must_use]
pub fn tier(rows: usize, items: usize, view_h: f32) -> Tier {
    let fits = HEAD_H + px_of(items) <= view_h;
    if rows <= PLAIN_MAX || fits {
        Tier::Plain
    } else if rows < FULL_FROM {
        Tier::Bar
    } else {
        Tier::Full
    }
}

/// `n` rows' height.
fn px_of(n: usize) -> f32 {
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let n = n as f32;
    n * ROW_H
}

/// Where an episode or chapter stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Watched or read.
    Done,
    /// The next one, or the one being read.
    Next,
    /// Not out yet.
    NotAired,
    /// Out, not done, not the next one.
    Open,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Its number, to jump to and to name it in the bubble.
    pub number: Option<u32>,
    /// What its first column shows: "12", "12.5", or nothing.
    pub shown: SharedString,
    /// Its title, or "Episode 12" when it has none.
    pub title: SharedString,
    /// When it aired, or "Airs 3 Jun".
    pub date: Option<SharedString>,
    /// Where it stands.
    pub state: State,
    /// What its last column says instead of its state: "Page 4",
    /// "On disk".
    pub note: Option<SharedString>,
    /// The chapter on disk it opens.
    pub chapter: Option<domain::ids::ChapterId>,
    /// An anime's episode: its Play, Find, resume bar and stream.
    pub watch: Watch,
}

/// What Play on an episode's row plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Play {
    /// The library's file.
    Chapter(domain::ids::ChapterId),
    /// File `file` of a download in the stream cache.
    Cached {
        /// The cached download.
        download: domain::ids::DownloadId,
        /// The video's index in its torrent.
        file: u32,
    },
    /// Episode `n`, not on disk: a release is picked and streamed
    /// (one-click Play, ADR 0030).
    Episode(u32),
}

/// What an anime episode's row has besides its state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// What its Play plays; `None` for no Play (not out yet).
    pub play: Option<Play>,
    /// It is not on disk: the Find icon at its end opens the release list.
    pub find: bool,
    /// It is on disk or cached: the Other releases icon at its end opens
    /// the release list.
    pub releases: bool,
    /// How far a partly watched episode got, in thousandths: the resume
    /// bar along the row's bottom.
    pub resume: Option<u16>,
    /// Where a partly watched episode resumes, in whole seconds: its
    /// saved position.
    pub at_secs: Option<u64>,
    /// It is being streamed now: a live icon in place of Play.
    pub live: bool,
}

/// A row of the list, or a heading over the rows after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A heading, as a volume's.
    Heading(SharedString),
    /// A row.
    Row(Row),
}

impl Item {
    /// The row, unless it is a heading.
    #[must_use]
    pub fn row(&self) -> Option<&Row> {
        match self {
            Self::Row(r) => Some(r),
            Self::Heading(_) => None,
        }
    }
}

/// The next row to watch or read: the one marked next, else the first
/// not done. `None` when every row is done.
#[must_use]
pub fn next_index(items: &[Item]) -> Option<usize> {
    let at = |want: &dyn Fn(&Row) -> bool| items.iter().position(|i| i.row().is_some_and(want));
    at(&|r| r.state == State::Next).or_else(|| at(&|r| r.state != State::Done))
}

/// Where the track's fill ends, as a fraction of the list: after the last
/// row done.
#[must_use]
pub fn filled(items: &[Item]) -> Option<f32> {
    let last = items
        .iter()
        .rposition(|i| i.row().is_some_and(|r| r.state == State::Done))?;
    Some(fraction(last + 1, items.len()))
}

/// `at` of `len`, as a fraction.
fn fraction(at: usize, len: usize) -> f32 {
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let (at, len) = (at as f32, len.max(1) as f32);
    at / len
}

/// The item `fraction` of the way down `len` items.
#[must_use]
pub fn index_at(fraction: f32, len: usize) -> usize {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the fraction is clamped to 0..=1, and row counts are small"
    )]
    let at = (fraction.clamp(0.0, 1.0) * len as f32).floor() as usize;
    at.min(len.saturating_sub(1))
}

/// The row `fraction` of the way down `items`, as the scrollbar's bubble
/// names it: on a heading, the row after it (or before, at the end).
#[must_use]
pub fn row_at(items: &[Item], fraction: f32) -> Option<&Row> {
    let ix = index_at(fraction, items.len());
    items
        .get(ix..)?
        .iter()
        .chain(items[..ix].iter().rev())
        .find_map(Item::row)
}

/// The runs of the menu: where each starts and its label, "101–200", by
/// the numbers of its first and last rows (or their places).
#[must_use]
pub fn ranges(items: &[Item]) -> Vec<(usize, SharedString)> {
    items
        .chunks(RANGE)
        .enumerate()
        .map(|(n, run)| {
            let start = n * RANGE;
            let first = run.iter().find_map(|i| i.row()?.number);
            let last = run.iter().rev().find_map(|i| i.row()?.number);
            let (first, last) = match (first, last) {
                (Some(a), Some(b)) => (a.to_string(), b.to_string()),
                _ => ((start + 1).to_string(), (start + run.len()).to_string()),
            };
            (start, format!("{first}\u{2013}{last}").into())
        })
        .collect()
}

/// The row a jump to `typed` lands on, and what its first column shows:
/// the row showing just that ("12.5", a recap between two numbers), or
/// else the first numbered at or past the number, clamped to the list's.
/// `None` when `typed` is neither or no row has a number.
#[must_use]
pub fn jump_target(items: &[Item], typed: &str) -> Option<(usize, SharedString)> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    if let Some(ix) = items
        .iter()
        .position(|i| i.row().is_some_and(|r| r.shown == typed))
    {
        return Some((ix, SharedString::from(typed.to_owned())));
    }
    let wanted: u32 = typed.parse().ok()?;
    let numbers = || items.iter().filter_map(|i| i.row()?.number);
    let (lo, hi) = (numbers().min()?, numbers().max()?);
    let n = wanted.clamp(lo, hi);
    let (ix, row) = items.iter().enumerate().find_map(|(ix, i)| {
        i.row()
            .filter(|r| r.number.is_some_and(|m| m >= n))
            .map(|r| (ix, r))
    })?;
    Some((ix, row.shown.clone()))
}

/// Where a jump puts its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    /// At the viewport's top.
    Top,
    /// A third of the way down, as the next episode on opening.
    Third,
}

/// The list's tools and what it last drew, kept by the page's
/// [`Tracked`](super::tracked::Tracked).
pub struct EpisodeNav {
    scroll: ScrollHandle,
    /// The same scroll, to set the offset before the rows are placed.
    smooth: SmoothScrollHandle,
    /// Where the rows were laid out this frame, for the reveal.
    layout: Rc<Cell<Option<LayoutId>>>,
    /// Every frame's painted rows top and rows drawn, for tests.
    #[cfg(test)]
    frames: FrameLog,
    field: Entity<TextField>,
    range: Entity<Select>,
    focus: FocusHandle,
    /// The page's scrollbar's state.
    bar: Rc<RefCell<ScrollbarState>>,
    /// What the list asks of the page's scrollbar, from the last time it
    /// was drawn: taken by the page that draws the bar.
    overlay: RefCell<Option<Overlay>>,
    /// Where the last frame painted the rows' top, and the page's offset
    /// then: with them, a row's place on the page.
    at: Rc<Cell<Option<(f32, f32)>>>,
    /// The items drawn last.
    items: RefCell<Rc<Vec<Item>>>,
    /// The row a jump went to, lit until the next one.
    flash: Cell<Option<usize>>,
    /// The items built last, and a hash of what they were built from.
    built: RefCell<Option<(u64, Rc<Vec<Item>>)>>,
    /// How many times they were built, for tests.
    builds: Cell<usize>,
    /// The menu's labels, as set last.
    labels: RefCell<Vec<SharedString>>,
    /// The rows drawn last, and the tier, for tests.
    drawn: Cell<(usize, usize)>,
    tier: Cell<Option<Tier>>,
}

impl EpisodeNav {
    /// The tools of a list on a page scrolled by `scroll`, drawn by `V`.
    pub fn new<V: TrackedHost>(smooth: SmoothScrollHandle, cx: &mut Context<V>) -> Self {
        let size = Theme::get(cx).text.body;
        let field = cx
            .new(|cx| TextField::new(SharedString::default(), JUMP_CHARS, cx).bare(px(38.0), size));
        cx.subscribe(&field, |this, field, event: &FieldEvent, cx| {
            if *event == FieldEvent::Submit {
                let typed = field.read(cx).text().to_owned();
                this.tracked().nav().jump(&typed, cx);
                cx.notify();
            }
        })
        .detach();
        let range =
            cx.new(|cx| Select::new("work-range", Vec::new(), None, SharedString::default(), cx));
        cx.subscribe(
            &range,
            |this, _, SelectEvent::Picked(run): &SelectEvent, cx| {
                this.tracked().nav().go_to(run * RANGE, Align::Top, false);
                cx.notify();
            },
        )
        .detach();
        Self {
            scroll: smooth.handle().clone(),
            smooth,
            layout: Rc::default(),
            #[cfg(test)]
            frames: Rc::default(),
            field,
            range,
            focus: cx.focus_handle().tab_stop(true),
            bar: ScrollbarState::shared(),
            overlay: RefCell::default(),
            at: Rc::default(),
            items: RefCell::default(),
            flash: Cell::new(None),
            built: RefCell::default(),
            builds: Cell::new(0),
            labels: RefCell::default(),
            drawn: Cell::new((0, 0)),
            tier: Cell::new(None),
        }
    }

    /// Forgets where the list was drawn, as when the tab or the work
    /// changes: the next frame lays it out afresh.
    pub fn reset(&self) {
        self.at.set(None);
        self.flash.set(None);
        self.bar.borrow_mut().reset();
    }

    /// The jump field.
    #[must_use]
    pub fn field(&self) -> &Entity<TextField> {
        &self.field
    }

    /// The menu of runs.
    #[must_use]
    pub fn range(&self) -> &Entity<Select> {
        &self.range
    }

    /// The list's focus.
    #[must_use]
    pub fn focus(&self) -> &FocusHandle {
        &self.focus
    }

    /// The page's scrollbar's state: the page's bar keeps it here, so
    /// the list's bubble and tests read the pointer and the drag.
    #[must_use]
    pub fn bar(&self) -> &Rc<RefCell<ScrollbarState>> {
        &self.bar
    }

    /// What the list drawn in this render asks of the page's scrollbar:
    /// where its rows are, what to mark and the bubble. `None` when it was
    /// not drawn, or drawn plain. Taken: a render that does not draw the
    /// list leaves none.
    #[must_use]
    pub fn overlay(&self) -> Option<Overlay> {
        self.overlay.take()
    }

    /// The page's scrollbar, drawn over `page`, the page's scroll
    /// container (or what holds it): the list's, while it is drawn with
    /// more than its rows ([`Tier::Bar`] and longer).
    #[must_use]
    pub fn page_bar(&self, page: impl IntoElement) -> scrollbar::Scrollbar {
        scrollbar::scrollbar("work-page", &self.scroll, page)
            .state(&self.bar)
            .overlay(self.overlay())
    }

    /// The row a jump lit, if any.
    #[must_use]
    pub fn flash(&self) -> Option<usize> {
        self.flash.get()
    }

    /// The items for what hashes to `key`: those built last when it is the
    /// same, else `build`'s. Formatting every row's title and date is too
    /// slow to do for each frame of a long list.
    pub fn items_for(&self, key: u64, build: impl FnOnce() -> Vec<Item>) -> Rc<Vec<Item>> {
        if let Some((built, items)) = &*self.built.borrow()
            && *built == key
        {
            return Rc::clone(items);
        }
        let items = Rc::new(build());
        self.builds.set(self.builds.get() + 1);
        self.built.replace(Some((key, Rc::clone(&items))));
        items
    }

    /// How many times [`Self::items_for`] built the items.
    #[must_use]
    pub fn builds(&self) -> usize {
        self.builds.get()
    }

    /// The items the last frame drew from.
    #[must_use]
    pub fn items(&self) -> Rc<Vec<Item>> {
        Rc::clone(&self.items.borrow())
    }

    /// The rows the last frame drew, `from..to` of the items.
    #[must_use]
    pub fn drawn(&self) -> (usize, usize) {
        self.drawn.get()
    }

    /// Takes `items` to draw in a viewport `view_h` tall, and returns
    /// their tier. New items put out the lit row and the pointer's place.
    fn take(&self, items: &Rc<Vec<Item>>, view_h: Pixels) -> Tier {
        if !Rc::ptr_eq(&self.items.borrow(), items) {
            self.flash.set(None);
            self.bar.borrow_mut().reset();
        }
        *self.items.borrow_mut() = Rc::clone(items);
        let rows = items.iter().filter(|i| i.row().is_some()).count();
        let tier = tier(rows, items.len(), view_h.as_f32());
        self.tier.set(Some(tier));
        tier
    }

    /// Every frame's painted top of the rows, and the rows it drew.
    #[cfg(test)]
    pub fn frames(&self) -> Vec<(f32, usize, usize)> {
        self.frames.borrow().clone()
    }

    /// The tier the last frame drew, if it drew the list.
    #[must_use]
    pub fn tier(&self) -> Option<Tier> {
        self.tier.get()
    }

    /// Where the rows start on the page, unscrolled, in window
    /// coordinates; known once a frame drew them.
    fn rows_top(&self) -> Option<f32> {
        self.at.get().map(|(painted, offset)| painted - offset)
    }

    /// Sets the page's offset to `y`, kept within what it scrolls.
    fn scroll_to(&self, y: f32) {
        let max = self.scroll.max_offset().y.as_f32();
        let x = self.scroll.offset().x;
        self.scroll.set_offset(point(x, px(y.clamp(-max, 0.0))));
    }

    /// Scrolls the page to the item at `ix`, `align`ed; with `light`, lights
    /// it. Returns whether it could: not before a frame drew the list.
    pub fn go_to(&self, ix: usize, align: Align, light: bool) -> bool {
        let Some(top) = self.rows_top() else {
            return false;
        };
        let view = self.scroll.bounds();
        let row = top + px_of(ix);
        let want = match align {
            Align::Top => view.top().as_f32(),
            Align::Third => view.top().as_f32() + view.size.height.as_f32() / 3.0,
        };
        self.scroll_to(want - row);
        self.flash.set(light.then_some(ix));
        true
    }

    /// Jumps to the row numbered `typed`, or the nearest the list has;
    /// the field then shows the number gone to. Anything but a number
    /// does nothing.
    pub fn jump(&self, typed: &str, cx: &mut App) {
        let items = self.items();
        let Some((ix, shown)) = jump_target(&items, typed) else {
            return;
        };
        self.go_to(ix, Align::Third, true);
        if typed.trim() != shown.as_ref() {
            self.field.update(cx, |f, cx| {
                f.clear(cx);
                f.insert(&shown, cx);
            });
        }
    }

    /// Jumps to what the field holds.
    pub fn jump_typed(&self, cx: &mut App) {
        let typed = self.field.read(cx).text().to_owned();
        self.jump(&typed, cx);
    }

    /// Scrolls to the next row to watch or read, and lights it.
    pub fn go_next(&self) {
        if let Some(ix) = next_index(&self.items()) {
            self.go_to(ix, Align::Third, true);
        }
    }

    /// Moves through the list for a key: Page Up and Down by a viewport,
    /// Home and End to its ends, the arrows by a row. Returns whether the
    /// key was one of them.
    pub fn key(&self, key: &str) -> bool {
        let Some(top) = self.rows_top() else {
            return false;
        };
        let view = self.scroll.bounds();
        let page = (view.size.height.as_f32() - ROW_H).max(ROW_H);
        let y = self.scroll.offset().y.as_f32();
        let end = top + px_of(self.items().len());
        let to = match key {
            "pagedown" => y - page,
            "pageup" => y + page,
            "down" => y - ROW_H,
            "up" => y + ROW_H,
            "home" => view.top().as_f32() - top + HEAD_H,
            "end" => view.bottom().as_f32() - end,
            _ => return false,
        };
        self.scroll_to(to);
        true
    }
}

/// What the list is drawn from.
pub struct List {
    /// Its items.
    pub items: Rc<Vec<Item>>,
    /// Episodes or chapters.
    pub kind: RemoteKind,
    /// The room it has.
    pub width: Pixels,
    /// The page's viewport height.
    pub view_h: Pixels,
    /// Whether to bring the next row into view on the next frame.
    pub reveal: Rc<Cell<bool>>,
    /// The header above may still change height: the reveal waits.
    pub settling: bool,
    /// Opens a chapter on disk.
    pub open: Option<OpenChapter>,
    /// Plays an episode, from its row: an anime's list has the leading
    /// action column.
    pub play: Option<PlayRow>,
    /// Opens the release list for an episode, from its Find icon.
    pub find: Option<FindRow>,
}

/// Opens a chapter on disk, from its row.
pub type OpenChapter = Rc<dyn Fn(domain::ids::ChapterId, &mut App)>;

/// Plays an episode, from its row's Play.
pub type PlayRow = Rc<dyn Fn(Play, &mut App)>;

/// Opens the release list for episode `n`, from its row's Find.
pub type FindRow = Rc<dyn Fn(u32, &mut App)>;

/// The width under which the date column goes: a narrow window keeps the
/// action, the number, the title and the state.
pub const DATED_FROM: f32 = 560.0;

/// The leading action column of an anime's list.
const ACTION_W: f32 = 44.0;

/// The column of a row's state chip; under [`DATED_FROM`] it is as wide
/// as its chip, which keeps the title some room.
const STATE_W: f32 = 110.0;

/// The widths a list's columns take: narrower under [`DATED_FROM`].
#[derive(Clone, Copy)]
struct Grid {
    /// The padding at each end of a row.
    pad: f32,
    /// The number column.
    number: f32,
    /// The state column, when it has a fixed width.
    state: Option<f32>,
}

impl Grid {
    /// The columns of a list `width` wide.
    fn at(width: Pixels) -> Self {
        if width < px(DATED_FROM) {
            Self {
                pad: 12.0,
                number: 40.0,
                state: None,
            }
        } else {
            Self {
                pad: 16.0,
                number: 64.0,
                state: Some(STATE_W),
            }
        }
    }
}

/// The column after the state, of an anime's list: Find, or Other
/// releases.
const TOOL_W: f32 = 36.0;

/// A row's icon buttons, a side.
const ROW_BUTTON: f32 = 32.0;

/// The list's parts: its tools, when its tier has any, and the rows.
pub struct Parts {
    /// The row of tools over the list.
    pub tools: Option<AnyElement>,
    /// The list.
    pub list: AnyElement,
}

/// The list `l`, with the tools of `nav`, drawn by `V`.
pub fn draw<V: TrackedHost>(l: &List, nav: &EpisodeNav, cx: &mut Context<V>) -> Parts {
    let theme = Theme::get(cx).clone();
    let items = Rc::clone(&l.items);
    let len = items.len();
    let tier = nav.take(&items, l.view_h);
    let next = next_index(&items);
    let (from, to) = rows_near(nav, l, next, len);
    let (from, to) = (from, to.max(from));
    nav.drawn.set((from, to));
    let dated = l.width >= px(DATED_FROM)
        && items
            .iter()
            .any(|i| i.row().is_some_and(|r| r.date.is_some()));
    let actions = Actions {
        play: l.play.clone(),
        find: l.find.clone(),
    };
    let grid = Grid::at(l.width);
    let marked = tier != Tier::Plain;
    let flash = nav.flash.get();
    let row_els: Vec<AnyElement> = items[from..to]
        .iter()
        .enumerate()
        .map(|(k, item)| {
            let ix = from + k;
            match item {
                Item::Heading(t) => heading(t.clone(), ix, &theme),
                Item::Row(r) => {
                    let at = RowAt {
                        ix,
                        kind: l.kind,
                        lit: flash == Some(ix),
                        dated,
                        grid,
                    };
                    row(r, &at, l.open.clone(), &actions, cx)
                }
            }
        })
        .collect();
    let view = cx.entity_id();
    if let Some(ix) = next {
        reveal(nav, l, px_of(ix), view);
    }
    let measure = Measure {
        at: Rc::clone(&nav.at),
        layout: Rc::clone(&nav.layout),
        handle: nav.scroll.clone(),
        reveal: Rc::clone(&l.reveal),
        settling: l.settling,
        view_h: l.view_h,
        view,
        drawn: (from, to),
        len,
        #[cfg(test)]
        log: Rc::clone(&nav.frames),
    };
    let body = div()
        .debug_selector(|| "work-list-rows".into())
        .relative()
        .w_full()
        .h(px(px_of(len)))
        .flex()
        .flex_col()
        .child(measure)
        .child(div().flex_none().h(px(px_of(from))))
        .children(row_els);
    nav.overlay
        .replace(marked.then(|| overlay(nav, &items, l.kind, next)));
    let focus = nav.focus.clone();
    let list = div()
        .id("work-list")
        .debug_selector(|| "work-list".into())
        .track_focus(&focus)
        .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
            if this.tracked().nav().key(&e.keystroke.key) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .w(l.width.min(px(LIST_MAX)))
        .max_w_full()
        .flex()
        .flex_col()
        .child(columns(l.kind, dated, grid, &actions, cx))
        .child(body);
    let list = super::focusable(list, &theme).into_any_element();
    let tools = marked.then(|| tools(nav, &items, tier, l.kind, next, cx));
    if tier == Tier::Full {
        sync_range(nav, &items, from, cx);
    }
    Parts { tools, list }
}

/// The rows to draw of `len`: those near the viewport, a viewport's
/// worth each way; on the frame that reveals `next`, those around it.
fn rows_near(nav: &EpisodeNav, l: &List, next: Option<usize>, len: usize) -> (usize, usize) {
    // A viewport's worth each way, so a frame of eased scrolling never
    // shows a gap.
    let per_view = (l.view_h.as_f32() / ROW_H).ceil();
    // The frame that brings the next row into view sets the offset before
    // the rows are placed (see `reveal`): it draws the rows around it.
    let revealing = l.reveal.get() && !l.settling && nav.scroll.bounds().size.height > px(0.0);
    let around = next.filter(|_| revealing);
    match (around, nav.rows_top()) {
        #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
        (Some(ix), _) => (
            clamp_ix(ix as f32 - 2.0 * per_view, len),
            clamp_ix(ix as f32 + 2.0 * per_view, len),
        ),
        (None, Some(top)) => {
            let view = nav.scroll.bounds();
            let shown = top + nav.scroll.offset().y.as_f32();
            let first = ((view.top().as_f32() - shown) / ROW_H).floor() - per_view;
            let last = ((view.bottom().as_f32() - shown) / ROW_H).ceil() + per_view;
            // The offset may be past where these rows end: it scrolled a
            // longer list, as the tracker's rows before the chapters on
            // disk replaced them, and the page clamps it only once laid
            // out, after this. The page then shows its end, where at most
            // a viewport's worth of the last rows can be: they are drawn.
            #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
            let first = first.min(len as f32 - 2.0 * per_view);
            (clamp_ix(first, len), clamp_ix(last, len))
        }
        (None, None) => (0, clamp_ix(3.0 * per_view, len)),
    }
}

/// The rows of `len`, placed from `top` down, that `view` shows.
fn rows_in_view(top: f32, view: Bounds<Pixels>, len: usize) -> (usize, usize) {
    let first = ((view.top().as_f32() - top) / ROW_H).floor();
    let last = ((view.bottom().as_f32() - top) / ROW_H).ceil();
    (clamp_ix(first, len), clamp_ix(last, len))
}

/// `at`, a row count worked out in floats, as an index within `len`.
fn clamp_ix(at: f32, len: usize) -> usize {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=len first, and row counts are small"
    )]
    let ix = at.clamp(0.0, len as f32) as usize;
    ix
}

/// Keeps the menu's runs and its choice in step with the list and the
/// first row drawn.
fn sync_range<V: 'static>(nav: &EpisodeNav, items: &[Item], from: usize, cx: &mut Context<V>) {
    let runs = ranges(items);
    let labels: Vec<SharedString> = runs.iter().map(|(_, l)| l.clone()).collect();
    if *nav.labels.borrow() != labels {
        nav.labels.replace(labels.clone());
        nav.range.update(cx, |s, cx| s.set_options(labels, cx));
    }
    // The run of the first row in view: the rows drawn begin a viewport
    // above it.
    let seen = nav.rows_top().map_or(from, |top| {
        let view = nav.scroll.bounds();
        let shown = top + nav.scroll.offset().y.as_f32();
        clamp_ix((view.top().as_f32() - shown) / ROW_H, items.len())
    });
    let run = (seen / RANGE).min(runs.len().saturating_sub(1));
    if nav.range.read(cx).selected() != Some(run) {
        nav.range.update(cx, |s, cx| s.set_selected(Some(run), cx));
    }
}

/// Each frame's painted top of the rows, and the rows it drew.
#[cfg(test)]
type FrameLog = Rc<RefCell<Vec<(f32, usize, usize)>>>;

/// A point at the top of the rows: records where they were painted and,
/// for the reveal, where they were laid out. While the header is still
/// `settling` and the page is scrolled meanwhile, the reveal is dropped:
/// the page is left where it was put.
struct Measure {
    at: Rc<Cell<Option<(f32, f32)>>>,
    layout: Rc<Cell<Option<LayoutId>>>,
    handle: ScrollHandle,
    reveal: Rc<Cell<bool>>,
    settling: bool,
    /// The viewport height the frame was built for, and the view that
    /// built it: drawn again when the page's viewport turns out another.
    view_h: Pixels,
    view: EntityId,
    /// The rows the frame drew, of `len`: drawn again when the page
    /// shows others (see `rows_in_view`).
    drawn: (usize, usize),
    len: usize,
    #[cfg(test)]
    log: FrameLog,
}

impl Element for Measure {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = px(0.0).into();
        style.size.height = px(0.0).into();
        style.flex_shrink = 0.0;
        let id = window.request_layout(style, [], cx);
        self.layout.set(Some(id));
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        // The tier and the rows drawn go by the viewport's height, known
        // from the frame before: after a resize, build again for the new.
        // And the rows were picked from the page's offset as the view was
        // built; the page may have placed them elsewhere since (clamped
        // to a list that shrank, or moved before its prepaint): when it
        // shows rows this frame did not draw, draw them on the next.
        // A notify while drawing only marks the view: the next frame has
        // to be asked for.
        let view = self.handle.bounds();
        let h = view.size.height;
        let (from, to) = self.drawn;
        let (seen_from, seen_to) = rows_in_view(bounds.top().as_f32(), view, self.len);
        let resized = h > px(0.0) && (h - self.view_h).abs() > px(0.5);
        let gap = h > px(0.0) && seen_from < seen_to && (from > seen_from || to < seen_to);
        if resized || gap {
            let id = self.view;
            window.on_next_frame(move |_, cx| cx.notify(id));
        }
        let offset = self.handle.offset().y.as_f32();
        let last = self.at.replace(Some((bounds.top().as_f32(), offset)));
        #[cfg(test)]
        self.log
            .borrow_mut()
            .push((bounds.top().as_f32(), from, to));
        if self.settling && last.is_some_and(|(_, o)| (o - offset).abs() > 0.5) {
            self.reveal.set(false);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Brings the row `row_y` below the top of the rows into view, a third of
/// the way down, once `l.reveal` asks for it and the header is settled.
/// It runs before the page places its content, from where the rows were
/// laid out, so the frame that opens the list already shows that row.
fn reveal(nav: &EpisodeNav, l: &List, row_y: f32, view_id: EntityId) {
    if !l.reveal.get() || l.settling {
        return;
    }
    let (layout, pending) = (Rc::clone(&nav.layout), Rc::clone(&l.reveal));
    nav.smooth.before_prepaint(move |handle, window, cx| {
        let view = handle.bounds();
        let Some(id) = layout.take() else {
            return;
        };
        if !pending.get() {
            return;
        }
        if view.size.height <= px(0.0) {
            // The page has not been drawn yet: once it has.
            cx.notify(view_id);
            return;
        }
        pending.set(false);
        // Laid out, not yet scrolled: where the rows are at offset 0.
        let top = window.layout_bounds(id).top().as_f32();
        let offset = handle.offset();
        let y = reveal_offset(view, top + row_y);
        handle.set_offset(point(offset.x, px(y)));
    });
}

/// The page offset that puts a row at `row` down the unscrolled page a
/// third of the way down `view`; never above the page's top.
fn reveal_offset(view: Bounds<Pixels>, row: f32) -> f32 {
    let want = view.top().as_f32() + view.size.height.as_f32() / 3.0;
    (want - row).min(0.0)
}

/// What the list asks of the page's scrollbar: its rows' place, read
/// once the page has placed them; the progress filled in and a tick at
/// the next row; and a bubble naming the row under the pointer.
fn overlay(
    nav: &EpisodeNav,
    items: &Rc<Vec<Item>>,
    kind: RemoteKind,
    next: Option<usize>,
) -> Overlay {
    let len = items.len();
    let marks = Marks {
        filled: filled(items),
        tick: next.map(|ix| fraction(ix, len)),
    };
    let at = Rc::clone(&nav.at);
    let height = px(px_of(len));
    let span: scrollbar::Span = Rc::new(move || at.get().map(|(top, _)| (px(top), height)));
    let (items, state) = (Rc::clone(items), Rc::clone(&nav.bar));
    let bubble: scrollbar::Bubble =
        Rc::new(move |f, cx| bubble(row_at(&items, f), kind, state.borrow().dragging(), cx));
    Overlay {
        span,
        marks,
        bubble: Some(bubble),
    }
}

/// The bubble for `row`: "Ep 471" and when it aired.
fn bubble(row: Option<&Row>, kind: RemoteKind, dragging: bool, cx: &App) -> AnyElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let name = row.map(|r| {
        let mut args = FluentArgs::new();
        args.set(
            "number",
            r.number
                .map_or_else(|| r.shown.to_string(), |n| n.to_string()),
        );
        cx.t_args(
            match kind {
                RemoteKind::Anime => "work-bubble-episode",
                RemoteKind::Manga => "work-bubble-chapter",
            },
            &args,
        )
    });
    let when = row.and_then(|r| match r.state {
        State::NotAired => Some(cx.t(match kind {
            RemoteKind::Anime => "remote-work-state-not-aired",
            RemoteKind::Manga => "remote-work-state-not-out",
        })),
        _ => r.date.clone(),
    });
    div()
        .debug_selector(|| "scrollbar-bubble".into())
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .bg(c.surface_raised)
        .border_1()
        .border_color(if dragging { c.accent } else { c.border_strong })
        .shadow(theme.shadows.popover.clone())
        .flex()
        .flex_col()
        .gap(px(1.0))
        .whitespace_nowrap()
        .children(name.map(|n| {
            div()
                .debug_selector(|| "scrollbar-bubble-name".into())
                .text_size(theme.text.caption)
                .font_weight(theme.weights.bold)
                .text_color(c.text)
                .child(n)
        }))
        .children(when.map(|w| {
            div()
                .text_size(theme.text.small)
                .text_color(c.text_muted)
                .child(w)
        }))
        .into_any_element()
}

/// The tools over a long list: the jump field and the menu of runs
/// ([`Tier::Full`]), and the button to the next row.
fn tools<V: TrackedHost>(
    nav: &EpisodeNav,
    items: &[Item],
    tier: Tier,
    kind: RemoteKind,
    next: Option<usize>,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let label = |text: SharedString| {
        div()
            .flex_none()
            .text_size(theme.text.caption)
            .font_weight(theme.weights.semibold)
            .text_color(c.text_sub)
            .child(text)
    };
    let full = tier == Tier::Full;
    let jump = full.then(|| jump_box(nav, kind, &label, cx));
    let range = full.then(|| {
        div()
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .child(label(cx.t("work-range")))
            .child(div().w(px(150.0)).child(nav.range.clone()))
    });
    let next = next.and_then(|ix| items[ix].row()).map(|r| {
        let mut args = FluentArgs::new();
        args.set(
            "number",
            r.number
                .map_or_else(|| r.shown.to_string(), |n| n.to_string()),
        );
        let text = cx.t_args("work-next-row", &args);
        action_button(
            "work-next",
            div()
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .child(icon(Icon::Play, 14.0, c.on_accent))
                .child(text),
            ButtonKind::Primary,
            cx,
        )
        .debug_selector(|| "work-next".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.tracked().nav().go_next();
            cx.notify();
        }))
    });
    div()
        .debug_selector(|| "work-episode-tools".into())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme.spacing.md)
        .children(jump)
        .children(range)
        .child(div().flex_1())
        .children(next)
        .into_any_element()
}

/// The column titles over the rows; with Play, an empty one over the
/// action column, and with Find, the room of its icon after the state.
fn columns(kind: RemoteKind, dated: bool, grid: Grid, actions: &Actions, cx: &App) -> AnyElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .h(px(HEAD_H))
        .flex_none()
        .flex()
        .items_center()
        .px(px(grid.pad))
        .border_b_1()
        .border_color(c.border)
        .text_size(theme.text.small)
        .font_weight(theme.weights.semibold)
        .text_color(c.text_muted)
        .when(actions.play.is_some(), |d| {
            d.child(div().w(px(ACTION_W)).flex_none())
        })
        .child(div().w(px(grid.number)).flex_none().child("#"))
        .child(div().flex_1().min_w_0().child(cx.t("work-list-title")))
        .when(dated, |d| {
            d.child(div().w(px(130.0)).flex_none().child(cx.t(match kind {
                RemoteKind::Anime => "work-list-aired",
                RemoteKind::Manga => "work-list-released",
            })))
        })
        .children(grid.state.map(|w| div().w(px(w)).flex_none()))
        .when(actions.find.is_some(), |d| {
            d.child(div().w(px(TOOL_W)).flex_none())
        })
        .into_any_element()
}

/// A heading among the rows.
fn heading(title: SharedString, ix: usize, theme: &Theme) -> AnyElement {
    let c = theme.colors;
    div()
        .debug_selector(move || format!("work-list-heading-{ix}"))
        .h(px(ROW_H))
        .flex_none()
        .flex()
        .items_center()
        .px(px(16.0))
        .border_b_1()
        .border_color(c.border)
        .bg(c.surface_low)
        .font_weight(theme.weights.bold)
        .text_size(theme.text.caption)
        .truncate()
        .child(title)
        .into_any_element()
}

/// The field to jump to a number, and its Go button.
fn jump_box<V: TrackedHost>(
    nav: &EpisodeNav,
    kind: RemoteKind,
    label: &dyn Fn(SharedString) -> gpui::Div,
    cx: &mut Context<V>,
) -> gpui::Div {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let go = div()
        .id("work-jump-go")
        .debug_selector(|| "work-jump-go".into())
        .h_full()
        .px(theme.spacing.md)
        .flex()
        .items_center()
        .border_l_1()
        .border_color(c.border)
        .bg(c.surface_raised)
        .cursor_pointer()
        .hover(move |s| s.bg(c.border))
        .text_size(theme.text.caption)
        .font_weight(theme.weights.semibold)
        .child(cx.t("work-jump-go"))
        .on_click(cx.listener(|this, _, _, cx| {
            this.tracked().nav().jump_typed(cx);
            cx.notify();
        }));
    div()
        .flex()
        .items_center()
        .gap(theme.spacing.sm)
        .child(label(cx.t(match kind {
            RemoteKind::Anime => "work-jump-episode",
            RemoteKind::Manga => "work-jump-chapter",
        })))
        .child(
            div()
                .debug_selector(|| "work-jump".into())
                .h(px(40.0))
                .flex()
                .rounded(theme.radii.md)
                .border_1()
                .border_color(c.border)
                .bg(c.surface)
                .overflow_hidden()
                .child(
                    div()
                        .w(px(86.0))
                        .px(theme.spacing.md)
                        .child(nav.field.clone()),
                )
                .child(go),
        )
}

/// Where a row is drawn: the `ix`th item, of a list of `kind`; `lit`
/// after a jump to it; with the date column when `dated`.
struct RowAt {
    ix: usize,
    kind: RemoteKind,
    lit: bool,
    dated: bool,
    grid: Grid,
}

/// What an anime's rows do: Play, and Find or Other releases.
struct Actions {
    play: Option<PlayRow>,
    find: Option<FindRow>,
}

/// One row.
fn row<V: 'static>(
    r: &Row,
    at: &RowAt,
    open: Option<OpenChapter>,
    actions: &Actions,
    cx: &Context<V>,
) -> AnyElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let ix = at.ix;
    let selector = r.chapter.map_or_else(
        || format!("work-row-{}", r.shown),
        |ch| format!("work-chapter-{}", ch.raw()),
    );
    let (number, title) = match r.state {
        State::NotAired | State::Done => (c.text_muted, c.text_sub),
        State::Next | State::Open => (c.text, c.text),
    };
    let chip = chip(r, at.kind, theme, cx);
    let fill = if at.lit {
        Some(with_alpha(c.accent, 0.14))
    } else if r.watch.live {
        Some(with_alpha(c.download, 0.08))
    } else if r.state == State::Next {
        Some(with_alpha(c.accent, 0.07))
    } else {
        None
    };
    let opens = open.zip(r.chapter);
    let action = actions
        .play
        .as_ref()
        .map(|play| action_cell(r, play, theme));
    let tool = actions.find.clone().map(|find| tool_cell(r, find, cx));
    let resume = r.watch.resume.map(|t| resume_bar(&r.shown, t, theme));
    div()
        .id(("work-list-row", ix))
        .debug_selector(move || selector.clone())
        .relative()
        .h(px(ROW_H))
        .flex_none()
        .flex()
        .items_center()
        .px(px(at.grid.pad))
        .border_b_1()
        .border_color(c.border)
        .when_some(fill, gpui::Styled::bg)
        .children(action)
        .child(
            div()
                .w(px(at.grid.number))
                .flex_none()
                .text_size(theme.text.caption)
                .font_weight(theme.weights.bold)
                .text_color(number)
                .child(r.shown.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme.text.caption)
                .text_color(title)
                .child(r.title.clone()),
        )
        .when(at.dated, |d| {
            let shown = r.shown.clone();
            d.child(
                div()
                    .debug_selector(move || format!("work-row-date-{shown}"))
                    .w(px(130.0))
                    .flex_none()
                    .truncate()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .children(r.date.clone()),
            )
        })
        .child(state_cell(chip, at.grid))
        .children(tool)
        .children(resume)
        .when_some(opens, |d, (open, chapter)| {
            let hover = c.surface_raised;
            d.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(move |_, _, cx| open(chapter, cx))
        })
        .into_any_element()
}

/// A row's state column: its chip.
fn state_cell(chip: Option<AnyElement>, grid: Grid) -> gpui::Div {
    div()
        .when_some(grid.state, |d, w| d.w(px(w)))
        .flex_none()
        .flex()
        .justify_end()
        .children(chip)
}

/// The resume bar along the bottom of the row `shown`, `t` thousandths
/// long.
fn resume_bar(shown: &SharedString, t: u16, theme: &Theme) -> gpui::Div {
    let shown = shown.clone();
    div()
        .debug_selector(move || format!("work-row-resume-{shown}"))
        .absolute()
        .left_0()
        .bottom_0()
        .h(px(3.0))
        .w(gpui::relative(f32::from(t.min(1000)) / 1000.0))
        .bg(theme.colors.accent)
}

/// The leading cell of an anime's row: Play, accent on the next row; a
/// live icon on the row being streamed; nothing on one not out yet.
fn action_cell(r: &Row, play: &PlayRow, theme: &Theme) -> gpui::Div {
    let c = theme.colors;
    let cell = div().w(px(ACTION_W)).flex_none().flex().items_center();
    if r.watch.live {
        let shown = r.shown.clone();
        return cell.child(
            div()
                .debug_selector(move || format!("work-row-live-{shown}"))
                .child(icon(Icon::Download, 16.0, c.download)),
        );
    }
    let Some(target) = r.watch.play else {
        return cell;
    };
    let tint = if r.state == State::Next {
        c.accent
    } else {
        c.text_sub
    };
    let (play, shown, hover) = (Rc::clone(play), r.shown.clone(), c.surface_raised);
    let selector = format!("work-row-play-{shown}");
    cell.child(
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .size(px(32.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(16.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(icon(Icon::Play, 16.0, tint))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                play(target, cx);
            }),
    )
}

/// The last column of an anime's row: Find on an episode out with
/// neither a file nor a stream, Other releases on one with either; both
/// open the release list for it.
fn tool_cell<V: 'static>(r: &Row, find: FindRow, cx: &Context<V>) -> AnyElement {
    let cell = div().w(px(TOOL_W)).flex_none().flex().justify_end();
    let what = if r.watch.find {
        Some(("find", "work-row-find"))
    } else if r.watch.releases {
        Some(("releases", "work-row-releases"))
    } else {
        None
    };
    let Some(((name, label), n)) = what.zip(r.number) else {
        return cell.into_any_element();
    };
    let theme = Theme::get(cx);
    let c = theme.colors;
    let selector = format!("work-row-{name}-{}", r.shown);
    let label = cx.t(label);
    let hover = c.surface_raised;
    cell.child(
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .size(px(ROW_BUTTON))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(ROW_BUTTON / 2.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .tooltip(super::activity::tooltip(label))
            .child(icon(Icon::Search, 16.0, c.text_muted))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                find(n, cx);
            }),
    )
    .into_any_element()
}

/// The chip of a row's state, or its note.
fn chip<V: 'static>(
    r: &Row,
    kind: RemoteKind,
    theme: &Theme,
    cx: &Context<V>,
) -> Option<AnyElement> {
    let c = theme.colors;
    let anime = kind == RemoteKind::Anime;
    let (text, fg, bg, outline) = match (r.state, r.note.clone()) {
        (_, Some(note)) if r.watch.live => {
            (note, c.download, Some(with_alpha(c.download, 0.12)), false)
        }
        (State::Next, Some(note)) => (
            note,
            c.accent_hover,
            Some(with_alpha(c.accent, 0.12)),
            false,
        ),
        (State::Next, None) => (
            cx.t("remote-work-state-next"),
            c.on_accent,
            Some(c.accent),
            false,
        ),
        (State::Done, _) => (
            cx.t(if anime {
                "remote-work-state-watched"
            } else {
                "remote-work-state-read"
            }),
            c.success,
            Some(with_alpha(c.success, 0.12)),
            false,
        ),
        (State::NotAired, _) => (
            cx.t(if anime {
                "remote-work-state-not-aired"
            } else {
                "remote-work-state-not-out"
            }),
            c.text_muted,
            None,
            true,
        ),
        (State::Open, Some(note)) => (note, c.text_muted, None, false),
        (State::Open, None) => return None,
    };
    let key = r.shown.clone();
    Some(
        div()
            .debug_selector(move || format!("work-row-state-{key}"))
            .h(px(24.0))
            .px(px(9.0))
            .flex()
            .items_center()
            .rounded(px(12.0))
            .when_some(bg, gpui::Styled::bg)
            .when(outline, |d| d.border_1().border_color(c.border))
            .text_color(fg)
            .text_size(theme.text.small)
            .font_weight(theme.weights.semibold)
            .whitespace_nowrap()
            .child(text)
            .into_any_element(),
    )
}

#[cfg(test)]
#[path = "episode_list_tests.rs"]
mod tests;
