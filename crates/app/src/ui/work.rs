// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The work page: banner, cover, title and metadata; Continue, status and
//! score; the lists it is in, with "Add to list"; and the chapters by
//! volume (or the episodes, twelve to a card), each read, current or
//! unread, in a grid of cards as wide as the prototype's. The back button
//! names the screen it returns to; alt+left and the mouse's back button
//! do the same through the root.
//!
//! A work with an entry on the tracker also gets what the tracker's own
//! work page shows ([`work_details`](super::work_details)), once its page
//! there arrived: the tabs, the side panel and the Overview, Characters
//! and Staff tabs. Its Episodes (or Chapters) tab is this page's list,
//! with the tracker's states: an anime's episodes that are not out yet,
//! their titles and dates; the chapters on disk stay as they are. A work
//! only on disk keeps the page as it was.

use std::{collections::BTreeMap, rc::Rc};

use domain::ids::WorkId;
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Task, WeakEntity, Window,
    div, prelude::FluentBuilder as _, px,
};
use tracker::MediaKind as RemoteKind;

use super::{
    Back, BadgeOn, ButtonKind, Navigate, ReadChapter, action_button, cover,
    icons::{Icon, icon},
    kind_badge,
    layout::{self, ContentBox, Grid, page_row},
    library::{progress_line, swatch},
    lists::OpenListDialog,
    remote_work, status_badge,
    tracked::{Tracked, TrackedHost},
    work_details::{self as details, Load, Main, Part, Sections, Tab},
    work_header::{self, Header},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route, WorkKey},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services,
        library::{self, Item},
        model::{self, ChapterRow},
        session::SessionState,
    },
    theme::Theme,
};

/// Most episode rows drawn for a work with nothing on disk.
const MAX_EPISODE_ROWS: u32 = 500;

/// The height of a chapter or episode row, and of a group's heading. Both
/// are fixed so the rows can be drawn only near the viewport.
const ROW_H: f32 = 44.0;

/// Rows to a card when nothing groups them, as episodes or chapters
/// without a volume: a season's worth.
pub const CHUNK: usize = 12;

/// The narrowest a card of rows gets in the grid (`.vols`, `minmax(340px,
/// 1fr)`).
pub const GROUP_MIN: f32 = 340.0;

/// Space between the cards, both ways.
pub const GROUP_GAP: f32 = 16.0;

/// Skeleton rows shown while the chapters load.
const SKELETON_ROWS: usize = 4;

/// The page's children before the groups, whose bounds the scroll handle
/// records: banner, header and the section's title.
const GROUPS_CHILD: usize = 3;

/// The rows of each group that fall within `from..to`, in pixels down the
/// grid of groups. Groups go `cols` to a grid row; each is a heading and
/// its rows, `ROW_H` each, and a grid row is as tall as its tallest
/// group, with `gap` between grid rows.
#[must_use]
pub fn rows_in_view(
    lens: &[usize],
    cols: usize,
    gap: f32,
    from: f32,
    to: f32,
) -> Vec<std::ops::Range<usize>> {
    let mut top = 0.0;
    let mut out = Vec::with_capacity(lens.len());
    for line in lens.chunks(cols.max(1)) {
        let rows_top = top + ROW_H;
        for &len in line {
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "row counts are small, and the values are clamped first"
            )]
            let range = {
                let first = ((from - rows_top) / ROW_H).floor().clamp(0.0, len as f32) as usize;
                let end = ((to - rows_top) / ROW_H).ceil().clamp(0.0, len as f32) as usize;
                first..end.max(first)
            };
            out.push(range);
        }
        top += line_height(line.iter().copied().max().unwrap_or(0)) + gap;
    }
    out
}

/// The height of a line of groups whose longest has `tallest` rows: its
/// heading and its rows.
fn line_height(tallest: usize) -> f32 {
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let rows = tallest as f32;
    ROW_H * (rows + 1.0)
}

/// Where a chapter or episode stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    /// Read or watched.
    Done,
    /// Started and not finished: where Continue goes.
    Current,
    /// Not started.
    Unread,
    /// Not out yet.
    NotAired,
}

/// One row of the chapter list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// "Chapter 12", "Volume 3", "Episode 4".
    pub label: SharedString,
    /// Its state.
    pub state: RowState,
    /// The page reached, for the current chapter.
    pub page: Option<u32>,
    /// The chapter on disk the row opens, if it is one.
    pub chapter: Option<domain::ids::ChapterId>,
    /// Its number, for the title of a card of numbered rows.
    pub number: Option<String>,
    /// What the row says on its right, when its state does not say it:
    /// when an episode airs.
    pub note: Option<SharedString>,
}

/// "Chapter 12", "Volume 3", or the file's name: how a chapter on disk is
/// named on the work page and in the reader.
pub fn chapter_label(r: &ChapterRow, cx: &gpui::App) -> SharedString {
    let mut args = FluentArgs::new();
    match (r.chapter.number, r.volume) {
        (Some(n), _) => {
            args.set("number", n.to_string());
            cx.t_args("work-chapter", &args)
        }
        (None, Some(v)) => {
            args.set("number", v.to_string());
            cx.t_args("work-volume", &args)
        }
        (None, None) => r
            .chapter
            .file
            .path
            .file_name()
            .map_or_else(SharedString::default, |n| {
                n.to_string_lossy().into_owned().into()
            }),
    }
}

/// Rows grouped under a heading: a volume, or a run of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The heading.
    pub title: SharedString,
    /// The rows, in reading order.
    pub rows: Vec<Row>,
}

/// Whether the tracker's count, `tracker_progress`, covers a chapter
/// numbered `number`. Chapter 0 and unnumbered ones are never covered:
/// the count says how many were read from chapter 1.
#[must_use]
pub fn read_on_tracker(number: Option<domain::library::Number>, tracker_progress: u32) -> bool {
    number.is_some_and(|n| n.floor() > 0 && n.floor() <= tracker_progress)
}

/// `rows` in cards of [`CHUNK`], each titled by the run it holds with
/// `range` ("Chapters 1–12"): by the rows' numbers when both ends have
/// one, else by their places.
fn chunked(rows: Vec<Row>, range: &str, cx: &gpui::App) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut start = 0;
    let mut rows = rows.into_iter().peekable();
    while rows.peek().is_some() {
        let part: Vec<Row> = rows.by_ref().take(CHUNK).collect();
        let first = part.first().and_then(|r| r.number.clone());
        let last = part.last().and_then(|r| r.number.clone());
        let (first, last) = match (first, last) {
            (Some(a), Some(b)) => (a, b),
            _ => ((start + 1).to_string(), (start + part.len()).to_string()),
        };
        let mut args = FluentArgs::new();
        args.set("first", first);
        args.set("last", last);
        start += part.len();
        groups.push(Group {
            title: cx.t_args(range, &args),
            rows: part,
        });
    }
    groups
}

/// Groups chapters by volume, or, without `by_volume` or when none has a
/// volume, in runs of [`CHUNK`]. A chapter counts as read when it was read
/// to the end here, or its number is within `tracker_progress`.
pub fn chapter_groups(
    rows: &[ChapterRow],
    tracker_progress: u32,
    by_volume: bool,
    cx: &gpui::App,
) -> Vec<Group> {
    let current = rows
        .iter()
        .filter(|r| r.progress.is_some_and(|p| !p.completed))
        .max_by_key(|r| r.progress.map(|p| p.updated_at))
        .map(|r| r.chapter.id);
    let row_of = |r: &ChapterRow| {
        let number = r.chapter.number;
        let done =
            r.progress.is_some_and(|p| p.completed) || read_on_tracker(number, tracker_progress);
        let state = if Some(r.chapter.id) == current {
            RowState::Current
        } else if done {
            RowState::Done
        } else {
            RowState::Unread
        };
        Row {
            label: chapter_label(r, cx),
            state,
            chapter: Some(r.chapter.id),
            page: (state == RowState::Current).then(|| r.progress.map_or(0, |p| p.page) + 1),
            number: number.map(|n| n.to_string()),
            note: None,
        }
    };
    if !by_volume || rows.iter().all(|r| r.volume.is_none()) {
        return chunked(rows.iter().map(row_of).collect(), "work-chapter-range", cx);
    }
    let mut groups: BTreeMap<Option<u32>, Vec<Row>> = BTreeMap::new();
    for r in rows {
        groups
            .entry(r.volume.map(domain::library::Number::thousandths))
            .or_default()
            .push(row_of(r));
    }
    // Chapters without a volume come last.
    let mut ordered: Vec<_> = groups.into_iter().collect();
    ordered.sort_by_key(|(v, _)| v.unwrap_or(u32::MAX));
    ordered
        .into_iter()
        .map(|(volume, rows)| {
            let title = match volume {
                Some(v) => {
                    let mut args = FluentArgs::new();
                    args.set(
                        "number",
                        domain::library::Number::from_thousandths(v).to_string(),
                    );
                    cx.t_args("work-volume", &args)
                }
                None => cx.t("work-no-volume"),
            };
            Group { title, rows }
        })
        .collect()
}

/// Whether any of `rows` has a volume: then the page offers both ways of
/// grouping them.
#[must_use]
pub fn has_volumes(rows: &[ChapterRow]) -> bool {
    rows.iter().any(|r| r.volume.is_some())
}

/// Episodes 1 to `total`, the first `watched` done, in cards of
/// [`CHUNK`].
pub fn episode_groups(total: u32, watched: u32, cx: &gpui::App) -> Vec<Group> {
    let rows = (1..=total.min(MAX_EPISODE_ROWS))
        .map(|n| {
            let mut args = FluentArgs::new();
            args.set("number", n);
            let state = if n <= watched {
                RowState::Done
            } else if n == watched + 1 && watched > 0 {
                RowState::Current
            } else {
                RowState::Unread
            };
            Row {
                label: cx.t_args("work-episode", &args),
                state,
                chapter: None,
                page: None,
                number: Some(n.to_string()),
                note: None,
            }
        })
        .collect();
    chunked(rows, "work-episode-range", cx)
}

/// The tracker's rows for a work with nothing on disk, in cards of
/// [`CHUNK`]: each episode's title when it has one, and the date of
/// those not out yet.
pub fn tracker_groups(rows: &[details::Row], kind: MediaKind, cx: &gpui::App) -> Vec<Group> {
    let (one, range) = match kind {
        MediaKind::Anime => ("work-episode", "work-episode-range"),
        MediaKind::Manga => ("work-chapter", "work-chapter-range"),
    };
    let rows = rows
        .iter()
        .map(|r| {
            let label = r.title.clone().map_or_else(
                || {
                    let mut args = FluentArgs::new();
                    args.set("number", r.number);
                    cx.t_args(one, &args)
                },
                SharedString::from,
            );
            Row {
                label,
                state: match r.state {
                    details::RowState::Done => RowState::Done,
                    details::RowState::Next => RowState::Current,
                    details::RowState::NotAired => RowState::NotAired,
                    details::RowState::Open => RowState::Unread,
                },
                chapter: None,
                page: None,
                number: Some(r.number.to_string()),
                note: details::airs_note(r, cx),
            }
        })
        .collect();
    chunked(rows, range, cx)
}

/// How far down the grid of `groups`, `cols` to a line with `gap` between
/// lines, the next row to watch or read starts: the current one, else the
/// first not done. `None` when there is none.
#[must_use]
pub fn next_row_y(groups: &[Group], cols: usize, gap: f32) -> Option<f32> {
    let at = |want: &dyn Fn(&Row) -> bool| {
        groups
            .iter()
            .enumerate()
            .find_map(|(g, group)| group.rows.iter().position(want).map(|j| (g, j)))
    };
    let (g, j) =
        at(&|r| r.state == RowState::Current).or_else(|| at(&|r| r.state != RowState::Done))?;
    let cols = cols.max(1);
    let mut top = 0.0;
    for line in groups.chunks(cols).take(g / cols) {
        top += line_height(line.iter().map(|g| g.rows.len()).max().unwrap_or(0)) + gap;
    }
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let row = ROW_H * (j as f32 + 1.0);
    Some(top + row)
}

/// The space `rows` rows take, drawn as nothing.
fn spacer(rows: usize) -> gpui::Div {
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let h = px(ROW_H * rows as f32);
    div().h(h).flex_none()
}

/// The page.
pub struct WorkView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    key: Option<WorkKey>,
    back_label: SharedString,
    chapters: Vec<ChapterRow>,
    /// The chapters of a local work are being read: the list shows a
    /// skeleton, not "nothing to show".
    loading: bool,
    /// Chapters by volume (the default), or all in runs.
    by_volume: bool,
    /// The work open, from the library: worked out when it changes, not
    /// on every frame.
    item: Option<Item>,
    /// Its rows, grouped, and the language they were written in; `None`
    /// when the work or its chapters changed since.
    groups: Option<(&'static str, Rc<Vec<Group>>)>,
    /// The rows of each group the last frame drew, and the spans down the
    /// groups every frame drew them for, for tests.
    drawn: Vec<std::ops::Range<usize>>,
    drawn_spans: Vec<(f32, f32)>,
    /// How many times the rows were grouped, for tests.
    regrouped: usize,
    /// Cards to a grid row in the last frame, for tests.
    drawn_cols: usize,
    /// A new work was opened: the layout the scroll handle recorded is
    /// the last work's, so the next frame must not trust it.
    layout_stale: bool,
    /// Where the last frame painted the cards' top, and the scroll offset
    /// it was painted at: under the tracker's tabs the cards are not a
    /// child of the page of their own, so their place is measured.
    list_top: Rc<std::cell::Cell<Option<(f32, f32)>>>,
    scroll: SmoothScrollHandle,
    load: Option<Task<()>>,
    /// The tracker's page of the work and its sections, when it has an
    /// entry there.
    tracked: Tracked,
}

impl TrackedHost for WorkView {
    fn tracked(&mut self) -> &mut Tracked {
        &mut self.tracked
    }

    fn tracked_changed(&mut self, part: Option<Part>, _: &mut Context<Self>) {
        // The page or its schedule: the list's rows may change.
        if matches!(part, None | Some(Part::Episodes)) {
            self.groups = None;
        }
    }
}

impl EventEmitter<Navigate> for WorkView {}
impl EventEmitter<super::discover::OpenDiscover> for WorkView {}
impl EventEmitter<OpenListDialog> for WorkView {}
impl EventEmitter<Back> for WorkView {}
impl EventEmitter<ReadChapter> for WorkView {}

impl WorkView {
    /// A page with nothing open.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        // An image arrived: redrawn only while on screen; shown again, the
        // page redraws anyway.
        cx.observe(&images, |this, _, cx| {
            if this.tracked.visible() {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Library {
                this.refresh_item(cx);
                this.reload(cx);
                this.sync_tracked(false, cx);
            }
            // A sign-in, sign-out or another account may change what the
            // tracker's part may show: read it again under the new session.
            if *changed == Changed::Status {
                this.tracked.reload_if_stale(cx);
            }
            cx.notify();
        })
        .detach();
        let tracked = Tracked::new(services.clone(), cx);
        Self {
            services,
            images,
            key: None,
            back_label: SharedString::default(),
            chapters: Vec::new(),
            loading: false,
            by_volume: true,
            item: None,
            groups: None,
            drawn: Vec::new(),
            drawn_spans: Vec::new(),
            regrouped: 0,
            drawn_cols: 1,
            layout_stale: false,
            list_top: Rc::default(),
            scroll: SmoothScrollHandle::new(),
            load: None,
            tracked,
        }
    }

    /// Opens `key`. `back_label` names where the back button returns.
    pub fn open(&mut self, key: WorkKey, back_label: SharedString, cx: &mut Context<Self>) {
        if self.key != Some(key) {
            self.key = Some(key);
            self.chapters.clear();
            self.by_volume = true;
            self.scroll.handle().set_offset(gpui::Point::default());
            self.layout_stale = true;
            self.list_top.set(None);
        }
        self.back_label = back_label;
        self.refresh_item(cx);
        self.reload(cx);
        self.sync_tracked(true, cx);
        cx.notify();
    }

    /// Opens the tracker's page of the work, when it has an entry there:
    /// as the user does when `navigated`, else as the lists or the library
    /// changed, which never asks again for a page that failed.
    fn sync_tracked(&mut self, navigated: bool, cx: &mut Context<Self>) {
        // On disk, the Episodes tab is the files: no schedule to read.
        let on_disk = self.item.as_ref().is_some_and(|i| i.local.is_some());
        self.tracked.want_episodes(!on_disk);
        // A work on disk opens on its own chapters.
        self.tracked.set_first_tab(if on_disk {
            Tab::Episodes
        } else {
            Tab::Overview
        });
        match self.item.as_ref().and_then(|i| i.remote) {
            Some(remote) if navigated => {
                self.tracked.open(remote, cx);
            }
            Some(remote) => self.tracked.follow(remote, cx),
            None => self.tracked.close(),
        }
    }

    /// Tells the page whether it is on screen: the tracker's sections are
    /// read only then.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.tracked.set_visible(visible, cx);
    }

    /// The tracker's part, for tests.
    #[cfg(test)]
    pub(crate) fn tracked_part(&mut self) -> &mut Tracked {
        &mut self.tracked
    }

    /// Whether the page counts itself on screen, for tests.
    #[cfg(test)]
    pub(crate) fn tracked_visible(&self) -> bool {
        self.tracked.visible()
    }

    /// Whether the tracker's tabs show: the work has an entry there and
    /// a tracker to read it from. They show while its page loads, with
    /// grey blocks, so nothing jumps when it arrives or is read again.
    fn tabbed(&self) -> bool {
        self.item.as_ref().is_some_and(|i| i.remote.is_some())
            && !matches!(
                self.tracked.state(),
                remote_work::PageState::Idle
                    | remote_work::PageState::Failed(remote_work::Failure::Unavailable)
            )
    }

    /// What the back button says.
    #[must_use]
    pub fn back_label(&self) -> &SharedString {
        &self.back_label
    }

    /// The chapters loaded, for tests.
    #[must_use]
    pub fn chapters(&self) -> &[ChapterRow] {
        &self.chapters
    }

    /// Whether the chapters are being read, for tests.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Groups the chapters by volume, or all in runs.
    pub fn set_by_volume(&mut self, by_volume: bool, cx: &mut Context<Self>) {
        if self.by_volume != by_volume {
            self.by_volume = by_volume;
            self.groups = None;
            cx.notify();
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let (Some(WorkKey::Local(id)), Some(store)) =
            (self.key, self.services.read(cx).store().cloned())
        else {
            self.loading = false;
            return;
        };
        self.loading = true;
        let read = cx
            .background_executor()
            .spawn(async move { model::load_chapters(&store, id) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let rows = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.key != Some(WorkKey::Local(id)) {
                    return;
                }
                this.loading = false;
                match rows {
                    Ok(rows) => {
                        this.chapters = rows;
                        this.groups = None;
                    }
                    Err(e) => tracing::warn!("cannot read the chapters: {e}"),
                }
                cx.notify();
            });
        }));
    }

    /// Looks the work up again in the library.
    fn refresh_item(&mut self, cx: &gpui::App) {
        let s = self.services.read(cx);
        self.item = self
            .key
            .and_then(|key| library::find(s.local(), s.remote(), key));
        self.groups = None;
    }

    /// The rows of `item`, grouped; built again only when the work, its
    /// chapters, the grouping or the language changed.
    fn groups(&mut self, item: &Item, cx: &gpui::App) -> Rc<Vec<Group>> {
        let language = cx.global::<crate::i18n::I18n>().language();
        if let Some((built_in, groups)) = &self.groups
            && *built_in == language
        {
            return Rc::clone(groups);
        }
        let tracker_rows = self
            .tracked
            .details()
            .filter(|_| item.local.is_none() && item.remote.is_some())
            .and_then(|d| {
                let episodes = self.tracked.sections().map(|s| &s.episodes);
                match (item.tab, episodes) {
                    (MediaKind::Anime, Some(Load::Ready(e))) => Some(details::rows_at(
                        d,
                        Some(e),
                        item.progress,
                        self.tracked.now(),
                    )),
                    (MediaKind::Manga, _) => {
                        Some(details::rows_at(d, None, item.progress, self.tracked.now()))
                    }
                    _ => None,
                }
            })
            .filter(|rows| !rows.is_empty());
        let groups = Rc::new(if item.local.is_some() {
            chapter_groups(&self.chapters, item.progress, self.by_volume, cx)
        } else if let Some(rows) = tracker_rows {
            tracker_groups(&rows, item.tab, cx)
        } else if item.tab == MediaKind::Anime {
            item.total
                .map_or_default(|t| episode_groups(t, item.progress, cx))
        } else {
            Vec::new()
        });
        self.groups = Some((language, Rc::clone(&groups)));
        self.regrouped += 1;
        groups
    }

    /// Where the viewport falls within the grid of groups, from the last
    /// frame's layout, widened by a viewport each way so a frame of
    /// scrolling never shows a gap. Before the first layout of a work, the
    /// window from the top: the page opens at the top, and the groups
    /// start below it, so that covers whatever shows.
    fn groups_in_view(&self, window: &Window) -> (f32, f32) {
        let handle = self.scroll.handle();
        if self.layout_stale {
            let height = window.viewport_size().height.as_f32();
            return (-height, 2.0 * height);
        }
        let view = handle.bounds();
        let height = if view.size.height > px(0.0) {
            view.size.height
        } else {
            window.viewport_size().height
        }
        .as_f32();
        // Where the cards start below the page's top, unscrolled.
        let top = self.list_top.get().map_or_else(
            || {
                handle
                    .bounds_for_item(GROUPS_CHILD)
                    .map_or(0.0, |b| (b.top() - view.top()).as_f32())
            },
            |(painted, offset)| painted - offset - view.top().as_f32(),
        );
        let scrolled = -handle.offset().y.as_f32();
        let from = scrolled - top;
        (from - height, from + 2.0 * height)
    }

    fn meta(item: &Item, cx: &gpui::App) -> SharedString {
        let mut parts: Vec<String> = Vec::new();
        let media = item.entry.as_ref().map(|e| &e.media);
        let mut args = FluentArgs::new();
        match item.tab {
            MediaKind::Anime => {
                if let Some(n) = media.and_then(|m| m.episodes) {
                    args.set("count", n);
                    parts.push(cx.t_args("meta-episodes", &args).to_string());
                }
            }
            MediaKind::Manga => {
                if let Some(n) = media.and_then(|m| m.volumes) {
                    args.set("count", n);
                    parts.push(cx.t_args("meta-volumes", &args).to_string());
                }
                if let Some(n) = media.and_then(|m| m.chapters) {
                    let mut args = FluentArgs::new();
                    args.set("count", n);
                    parts.push(cx.t_args("meta-chapters", &args).to_string());
                }
            }
        }
        if let Some(y) = media.and_then(|m| m.start_year) {
            parts.push(y.to_string());
        }
        parts.join(" · ").into()
    }

    /// A read-only fact beside the status badge, such as the score.
    fn fact(label: SharedString, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .debug_selector(|| "work-score".into())
            .h(px(24.0))
            .px(theme.spacing.sm)
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme.radii.pill)
            .bg(theme.colors.surface_raised)
            .text_size(theme.text.small)
            .font_weight(theme.weights.bold)
            .text_color(theme.colors.text_sub)
            .whitespace_nowrap()
            .child(label)
    }

    fn lists_row(&self, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let s = self.services.read(cx);
        let signed_in = matches!(s.status().session, SessionState::SignedIn { .. });
        let available = item
            .remote
            .and_then(|r| s.remote().custom_lists.get(&r.kind).cloned())
            .unwrap_or_default();
        let add = item
            .remote
            .filter(|_| signed_in)
            .map(|r| OpenListDialog::AddTo {
                kind: r.kind,
                media: r.id,
                current: item.custom_lists.clone(),
                available: available.clone(),
            });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .text_size(theme.text.caption)
                    .text_color(c.text_muted)
                    .child(cx.t("work-in-lists")),
            )
            .children(item.custom_lists.iter().map(|name| {
                let ix = available.iter().position(|n| n == name).unwrap_or(0);
                let label = super::lists::list_label_in(&available, name, cx);
                div()
                    .h(px(32.0))
                    .px(px(11.0))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .rounded(theme.radii.chip)
                    .bg(c.surface_raised)
                    .text_size(theme.text.caption)
                    .child(div().size(px(9.0)).rounded(px(3.0)).bg(swatch(ix)))
                    .child(label)
            }))
            .when_some(add, |d, request| {
                d.child(super::focusable(
                    div()
                        .id("work-add-to-list")
                        .debug_selector(|| "work-add-to-list".into())
                        .h(px(32.0))
                        .px(px(11.0))
                        .flex()
                        .items_center()
                        .rounded(theme.radii.chip)
                        .border_1()
                        .border_dashed()
                        .border_color(c.border_strong)
                        .text_color(c.accent)
                        .text_size(theme.text.caption)
                        .cursor_pointer()
                        .hover(move |s| s.bg(c.surface).border_color(c.accent))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(request.clone())))
                        .child(cx.t("work-add-to-list")),
                    &theme,
                ))
            })
    }

    /// One card of rows, `width` wide; only those in `shown` are drawn,
    /// with space kept for the rest. With `opener`, chapter rows open the
    /// reader.
    fn group_box(
        group: &Group,
        ix: usize,
        width: Pixels,
        shown: std::ops::Range<usize>,
        opener: Option<&(WeakEntity<Self>, WorkId)>,
        cx: &gpui::App,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let done = group
            .rows
            .iter()
            .filter(|r| r.state == RowState::Done)
            .count();
        let mut args = FluentArgs::new();
        args.set("done", done);
        args.set("total", group.rows.len());
        let last = group.rows.len().checked_sub(1);
        div()
            .id(("group", ix))
            .debug_selector(move || format!("work-group-{ix}"))
            .w(width)
            .flex_none()
            .flex()
            .flex_col()
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .child(Self::group_heading(
                group.title.clone(),
                cx.t_args("work-read-of", &args),
                cx,
            ))
            .child(spacer(shown.start))
            .children(
                group.rows[shown.clone()]
                    .iter()
                    .zip(shown.clone())
                    .map(|(row, j)| Self::row(row, ix * 100_000 + j, Some(j) == last, opener, cx)),
            )
            .child(spacer(group.rows.len() - shown.end))
    }

    fn group_heading(title: SharedString, count: SharedString, cx: &gpui::App) -> gpui::Div {
        let theme = Theme::get(cx);
        div()
            .h(px(ROW_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .px(theme.spacing.lg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(theme.weights.bold)
                    .child(title),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme.text.small)
                    .text_color(theme.colors.text_muted)
                    .child(count),
            )
    }

    /// The state ring of a row: full green when done, half the accent
    /// when current, an empty ring when unread, a faint one when not out
    /// yet.
    fn ring(state: RowState, cx: &gpui::App) -> impl IntoElement {
        let c = Theme::get(cx).colors;
        let (border, fill) = match state {
            RowState::Done => (c.success, Some(c.success)),
            RowState::Current => (c.accent, None),
            RowState::Unread => (c.unread_ring, None),
            RowState::NotAired => (c.border, None),
        };
        div()
            .size(px(18.0))
            .flex_none()
            .relative()
            .rounded_full()
            .border_2()
            .border_color(border)
            .when_some(fill, gpui::Styled::bg)
            .when(state == RowState::Current, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(gpui::relative(0.5))
                        .rounded_l_full()
                        .bg(c.accent),
                )
            })
    }

    /// One chapter or episode row; the `last` of its card rounds its
    /// foot. With `opener`, it opens the reader.
    fn row(
        row: &Row,
        id: usize,
        last: bool,
        opener: Option<&(WeakEntity<Self>, WorkId)>,
        cx: &gpui::App,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let text = if matches!(row.state, RowState::Done | RowState::NotAired) {
            c.text_muted
        } else {
            c.text
        };
        let note = row.note.clone().map(|n| (n, c.text_muted));
        let right: Option<(SharedString, gpui::Rgba)> = note.or_else(|| match row.state {
            RowState::Current => row.page.map(|p| {
                let mut a = FluentArgs::new();
                a.set("page", p);
                (cx.t_args("work-page", &a), c.accent)
            }),
            RowState::Unread if row.chapter.is_some() => {
                Some((cx.t("work-row-on-disk"), c.text_muted))
            }
            _ => None,
        });
        let open = opener.cloned().zip(row.chapter);
        div()
            .id(("work-row", id))
            .h(px(ROW_H))
            .flex_none()
            .overflow_hidden()
            .px(theme.spacing.lg)
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .border_t_1()
            .border_color(c.border)
            .when(last, |d| d.rounded_b(theme.radii.xl))
            .text_size(theme.text.body)
            .text_color(text)
            .when_some(open, |d, ((view, work), chapter)| {
                let hover = c.surface_raised;
                let id = format!("work-chapter-{}", chapter.raw());
                d.debug_selector(move || id.clone())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, _, cx| {
                        let _ = view.update(cx, |_, cx| {
                            cx.emit(ReadChapter { work, chapter });
                        });
                    })
            })
            .child(Self::ring(row.state, cx))
            // One line, so every row has the same height.
            .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
            .when_some(right, |d, (t, color)| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(theme.text.small)
                        .text_color(color)
                        .child(t),
                )
            })
    }

    /// A figure of the stats line: `value` in bold ink, then `label`.
    fn stat(value: SharedString, label: SharedString, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .flex()
            .flex_none()
            .gap(theme.spacing.xs)
            .child(
                div()
                    .font_weight(theme.weights.bold)
                    .text_color(theme.colors.text)
                    .child(value),
            )
            .child(label)
    }

    fn stats(item: &Item, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let anime = item.tab == MediaKind::Anime;
        let total = item.total.map_or_else(|| "?".to_owned(), |t| t.to_string());
        let read = Self::stat(
            format!("{} / {total}", item.progress).into(),
            cx.t(if anime {
                "work-stat-watched"
            } else {
                "work-stat-read"
            }),
            cx,
        );
        let disk = item.local.as_ref().map(|w| {
            let mut a = FluentArgs::new();
            a.set("count", w.progress.chapters_total);
            Self::stat(
                w.progress.chapters_total.to_string().into(),
                cx.t_args("work-stat-on-disk", &a),
                cx,
            )
        });
        let folder: Option<SharedString> = item
            .local
            .as_ref()
            .map(|w| w.work.path.display().to_string().into());
        div()
            .debug_selector(|| "work-stats".into())
            .flex()
            .flex_wrap()
            .gap_x(theme.spacing.xl)
            .gap_y(theme.spacing.xs)
            .pt(px(14.0))
            .border_t_1()
            .border_color(c.border)
            .text_size(theme.text.caption)
            .text_color(c.text_muted)
            .child(read)
            .children(disk)
            .when_some(folder, |d, path| {
                d.child(
                    div()
                        .id("work-folder")
                        .min_w_0()
                        .max_w(px(360.0))
                        .truncate()
                        .tooltip(super::activity::tooltip(path.clone()))
                        .child(path),
                )
            })
    }

    /// The header's details; `synopsis` goes under the title.
    fn info(
        &self,
        item: &Item,
        header: Header,
        synopsis: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let key = item.key;
        let can_continue = item.local.is_some() && item.tab == MediaKind::Manga;
        let status = item.entry.as_ref().map(|_| {
            status_badge(item.status, item.tab, BadgeOn::Surface, cx)
                .debug_selector(|| "work-status".into())
        });
        let score = item.entry.as_ref().and_then(|e| e.score).map(|s| {
            let mut a = FluentArgs::new();
            a.set("score", s.points());
            cx.t_args("work-score", &a)
        });
        let continue_button = can_continue.then(|| {
            let mut a = FluentArgs::new();
            a.set("line", progress_line(item, cx).to_string());
            action_button(
                "work-continue",
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(icon(Icon::Play, 16.0, theme.colors.on_accent))
                    .child(cx.t_args("work-continue", &a)),
                ButtonKind::Primary,
                cx,
            )
            .debug_selector(|| "work-continue".into())
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(Navigate(Route::Reader(key)));
            }))
        });
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::kind_line(
                kind_badge(item.tab, cx),
                Self::meta(item, cx),
                cx,
            ))
            .child({
                // The title as drawn, for the title-language tests.
                let title = item.title.clone();
                div()
                    .debug_selector(move || format!("work-title:{title}"))
                    .child(
                        work_header::title(item.title.clone().into(), header.title, cx)
                            .debug_selector(|| "work-title".into()),
                    )
            })
            .children(synopsis)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.md)
                    .mt(theme.spacing.xs)
                    .children(continue_button)
                    .children(status)
                    .when_some(score, |d, s| d.child(Self::fact(s, cx))),
            )
            .when(item.remote.is_some(), |d| d.child(self.lists_row(item, cx)))
            .child(Self::stats(item, cx))
            .into_any_element()
    }

    /// The section's heading row, then its cards: two children of the
    /// page, so the scroll handle records where the groups start
    /// ([`GROUPS_CHILD`]); under the tracker's tabs, the first two of the
    /// Episodes tab, whose body is that child.
    fn chapters_section(
        &self,
        item: &Item,
        width: Pixels,
        groups: &[Group],
        shown: &[std::ops::Range<usize>],
        opener: Option<&(WeakEntity<Self>, WorkId)>,
        cx: &mut Context<Self>,
    ) -> [AnyElement; 2] {
        let theme = Theme::get(cx).clone();
        let switch = item.local.is_some() && has_volumes(&self.chapters);
        let by_volume = self.by_volume;
        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                work_header::section_heading(
                    cx.t(if item.tab == MediaKind::Anime {
                        "work-episodes"
                    } else {
                        "work-chapters"
                    }),
                    cx,
                )
                .flex_1(),
            )
            .when(switch, |d| {
                d.child(super::chip(
                    "work-by-volume",
                    cx.t("work-by-volume"),
                    by_volume,
                    cx,
                    cx.listener(|this, _, _, cx| this.set_by_volume(true, cx)),
                ))
                .child(super::chip(
                    "work-all-chapters",
                    cx.t("work-all-chapters"),
                    !by_volume,
                    cx,
                    cx.listener(|this, _, _, cx| this.set_by_volume(false, cx)),
                ))
            })
            .into_any_element();
        let grid = Grid::fit(width, px(GROUP_MIN), px(GROUP_GAP));
        let measured = Rc::clone(&self.list_top);
        let handle = self.scroll.handle().clone();
        let reveal = self.tracked.reveal();
        // Brought into view once the header is settled: the tracker's
        // synopsis, still to come, would push the list down after it.
        let settling = matches!(self.tracked.state(), remote_work::PageState::Loading);
        let next = next_row_y(groups, grid.cols, GROUP_GAP).filter(|_| !settling);
        let view = cx.entity_id();
        let body = div()
            .debug_selector(|| "work-groups".into())
            .relative()
            .flex()
            .flex_col()
            .gap(px(GROUP_GAP))
            .child(
                gpui::canvas(
                    move |bounds, _, cx| {
                        let offset = handle.offset().y.as_f32();
                        // Scrolled while the header settles: they went
                        // where they wanted, so the list is not moved.
                        let last = measured.replace(Some((bounds.top().as_f32(), offset)));
                        if settling && last.is_some_and(|(_, o)| (o - offset).abs() > 0.5) {
                            reveal.set(false);
                        }
                        if let Some(y) = next {
                            details::reveal_row(&handle, &reveal, (bounds.top(), y), view, cx);
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_0(),
            );
        let body = if groups.is_empty() && (self.loading || self.tracker_rows_pending(item)) {
            body.child(Self::skeleton(grid.card, cx))
        } else if groups.is_empty() {
            body.child(super::muted(
                cx.t(
                    if item.local.is_none()
                        && item.remote.map(|r| r.kind) == Some(RemoteKind::Manga)
                    {
                        "work-nothing-on-disk"
                    } else {
                        "work-no-episodes"
                    },
                ),
                cx,
            ))
        } else {
            let mut lines = Vec::new();
            for (n, line) in groups.chunks(grid.cols).enumerate() {
                let first = n * grid.cols;
                lines.push(div().flex().items_start().gap(px(GROUP_GAP)).children(
                    line.iter().enumerate().map(|(k, g)| {
                        let i = first + k;
                        Self::group_box(g, i, grid.card, shown[i].clone(), opener, cx)
                    }),
                ));
            }
            body.children(lines)
        };
        [heading, body.into_any_element()]
    }

    /// A card of grey bars where the chapters will be, while they load.
    fn skeleton(width: Pixels, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        div()
            .debug_selector(|| "work-skeleton".into())
            .w(width)
            .flex()
            .flex_col()
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .child(
                div()
                    .h(px(ROW_H))
                    .px(theme.spacing.lg)
                    .flex()
                    .items_center()
                    .child(work_header::skeleton_bar(px(110.0), px(12.0), cx).bg(c.surface_raised)),
            )
            .children((0..SKELETON_ROWS).map(|i| {
                div()
                    .h(px(ROW_H))
                    .px(theme.spacing.lg)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .border_t_1()
                    .border_color(c.border)
                    .child(div().size(px(18.0)).rounded_full().bg(c.surface_raised))
                    .child(
                        work_header::skeleton_bar(
                            px(if i % 2 == 0 { 120.0 } else { 96.0 }),
                            px(12.0),
                            cx,
                        )
                        .bg(c.surface_raised),
                    )
            }))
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

    /// The page laid out in `area`, the width the screen really has.
    fn page(&mut self, area: Pixels, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        let header = Header::at(cb.width, &theme);
        let page = div()
            .id("work-page")
            .debug_selector(|| "work-page".into())
            .size_full()
            .overflow_y_scroll()
            // Only up and down: a sideways swipe over a row of cards
            // scrolls the row, never the page.
            .restrict_scroll_to_axis()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            // No top padding: the banner starts at the top of the screen.
            .pb(theme.layout.page_bottom);
        let Some(item) = self.item.clone() else {
            // Nothing to show, but the frame and the way back are there.
            let back = self.back_button(cx);
            let page = page
                .child(work_header::banner_band(
                    div().into_any_element(),
                    back,
                    cb,
                    cx,
                ))
                .child(page_row(
                    cb,
                    div()
                        .debug_selector(|| "work-missing".into())
                        .pt(theme.spacing.xl)
                        .flex()
                        .justify_center()
                        .child(super::muted(cx.t("work-missing"), cx)),
                ));
            return div()
                .size_full()
                .child(smooth_scroll(&self.scroll, page))
                .into_any_element();
        };
        // The page draws its own cover beside the banner: the wash alone.
        let banner_art =
            cover::item_banner_wash(&item, &self.images, work_header::banner_corners(), cx);
        let cover_art = cover::item_cover(&item, &self.images, true, theme.radii.md, cx);

        let tabbed = self.tabbed();
        let tab = self.tracked.tab();
        // The list is the Episodes tab, or the whole page without tabs.
        let list_shown = !tabbed || tab == Tab::Episodes;
        let list_width = if tabbed {
            details::main_width(cb.width, &theme)
        } else {
            cb.width
        };
        // A manga's chapters on disk open in the reader.
        let opener = match item.key {
            WorkKey::Local(work) if item.tab == MediaKind::Manga => Some((cx.weak_entity(), work)),
            _ => None,
        };
        let groups = if list_shown {
            self.groups(&item, cx)
        } else {
            Rc::new(Vec::new())
        };
        let (from, to) = self.groups_in_view(window);
        let lens: Vec<usize> = groups.iter().map(|g| g.rows.len()).collect();
        let cols = Grid::fit(list_width, px(GROUP_MIN), px(GROUP_GAP)).cols;
        let shown = rows_in_view(&lens, cols, GROUP_GAP, from, to);
        self.drawn.clone_from(&shown);
        self.drawn_cols = cols;
        if cfg!(test) {
            self.drawn_spans.push((from, to));
        }
        if self.layout_stale {
            // Draw again once this work's own layout is known.
            self.layout_stale = false;
            window.request_animation_frame();
        }
        let back = self.back_button(cx);
        // The tracker's synopsis, for a work with an entry there.
        let synopsis = self
            .tracked
            .details()
            .filter(|_| item.remote.is_some())
            .and_then(|d| d.synopsis.as_deref())
            .map(|text| {
                let width = details::synopsis_width(cb.width, header);
                details::synopsis(text, width, &self.tracked, window, cx)
            });
        let info = self.info(&item, header, synopsis, cx);
        let page = page
            .child(work_header::banner_band(banner_art, back, cb, cx))
            .child(page_row(cb, work_header::top(header, cover_art, info, cx)));
        let [heading, list] =
            self.chapters_section(&item, list_width, &groups, &shown, opener.as_ref(), cx);
        let page = match item.remote.filter(|_| tabbed) {
            Some(remote) => {
                let [tabs, body] = self.tracker_rows(remote.kind, &item, cb, [heading, list], cx);
                page.child(tabs).child(body)
            }
            None => page
                .child(page_row(cb, heading).mt(theme.layout.section_gap))
                // The gap goes on the row, so the row starts where the
                // groups do.
                .child(page_row(cb, list).mt(px(14.0))),
        };
        div()
            .size_full()
            .child(smooth_scroll(&self.scroll, page))
            .into_any_element()
    }

    /// The tracker's tabs and, under them, the side panel beside the open
    /// tab's sections, two rows of the page in `cb`; the Episodes tab is
    /// `list`, this page's heading and cards.
    fn tracker_rows(
        &self,
        kind: RemoteKind,
        item: &Item,
        cb: ContentBox,
        list: [AnyElement; 2],
        cx: &mut Context<Self>,
    ) -> [gpui::Div; 2] {
        let theme = Theme::get(cx).clone();
        let t = &self.tracked;
        let tab = t.tab();
        let tabs = details::tabs(tab, kind, cx);
        let width = details::main_width(cb.width, &theme);
        let Some(d) = t.details() else {
            // Loading, or failed: the list stays; the rest waits, or says
            // why it cannot come.
            let failed = match t.state() {
                remote_work::PageState::Failed(why) => Some(*why),
                _ => None,
            };
            let main = match (tab, failed) {
                (Tab::Episodes, _) => list.into_iter().collect(),
                (_, Some(_)) => Vec::new(),
                (_, None) => vec![details::main_skeleton(width, cx)],
            };
            let side = match failed {
                Some(why) => details::page_failed(why, cx),
                None => details::side_skeleton(cx),
            };
            return [
                page_row(cb, tabs),
                page_row(cb, remote_work::body(cb.width, main, Some(side), cx)),
            ];
        };
        let none = Sections::default();
        let sections = t.sections().unwrap_or(&none);
        let m = Main {
            details: d,
            sections,
            width,
            now: t.now(),
            rows: t.rows(),
            images: &self.images,
            earlier: t.earlier(),
            scroll: self.scroll.handle(),
            reveal: t.reveal(),
            language: self.services.read(cx).title_language(),
            tracked: t,
        };
        let main: Vec<AnyElement> = match tab {
            Tab::Overview => details::overview(&m, cx),
            Tab::Episodes => {
                let failed = if let Load::Failed(why) = &sections.episodes
                    && item.tab == MediaKind::Anime
                    && item.local.is_none()
                {
                    Some(details::failed(Part::Episodes, *why, cx))
                } else {
                    None
                };
                failed.into_iter().chain(list).collect()
            }
            Tab::Characters | Tab::Staff => vec![details::credits_tab(&m, tab, cx)],
        };
        let side = details::side_panel(d, sections, t.spoilers(), cx);
        [
            page_row(cb, tabs),
            page_row(cb, remote_work::body(cb.width, main, Some(side), cx)),
        ]
    }

    /// Whether the tracker's rows for the list are still on their way.
    fn tracker_rows_pending(&self, item: &Item) -> bool {
        item.local.is_none()
            && item.tab == MediaKind::Anime
            && self.tabbed()
            && self
                .tracked
                .sections()
                .is_none_or(|s| matches!(s.episodes, Load::Idle | Load::Loading))
    }
}

impl Render for WorkView {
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
#[path = "work_tracked_tests.rs"]
mod tracked_tests;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use RowState::{Current, Done, Unread};
    use domain::{
        ids::{ChapterId, WorkId},
        library::{Chapter, ChapterFile, ContentHash, Number},
        progress::ChapterProgress,
        time::Timestamp,
    };
    use gpui::TestAppContext;

    use super::*;

    pub(super) fn row(
        id: i64,
        volume: Option<u32>,
        number: u32,
        progress: Option<(bool, i64)>,
    ) -> ChapterRow {
        ChapterRow {
            chapter: Chapter {
                id: ChapterId::from_raw(id),
                work: WorkId::from_raw(1),
                volume: None,
                number: Number::whole(number),
                title: None,
                file: ChapterFile {
                    path: PathBuf::from(format!("c{number}.cbz")),
                    size: 1,
                    modified: Timestamp::EPOCH,
                    hash: ContentHash::from_bytes([0; 32]),
                },
                missing_since: None,
            },
            volume: volume.and_then(Number::whole),
            progress: progress.map(|(completed, at)| ChapterProgress {
                page: 11,
                completed,
                updated_at: Timestamp::from_millis(at),
            }),
        }
    }

    #[gpui::test]
    fn chapters_group_by_volume_with_read_current_and_unread(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let rows = [
            row(1, Some(1), 1, Some((true, 1))),
            row(2, Some(1), 2, None),
            row(3, Some(2), 3, Some((false, 5))),
            row(4, Some(2), 4, None),
            row(5, None, 5, None),
        ];
        let groups = cx.update(|cx| chapter_groups(&rows, 2, true, cx));
        let titles: Vec<_> = groups.iter().map(|g| g.title.to_string()).collect();
        assert_eq!(titles, ["Volume 1", "Volume 2", "Without a volume"]);
        let states: Vec<_> = groups
            .iter()
            .flat_map(|g| g.rows.iter().map(|r| r.state))
            .collect();
        // Chapter 2 is read on the tracker; chapter 3 was left on page 12.
        assert_eq!(states, [Done, Done, Current, Unread, Unread]);
        assert_eq!(groups[1].rows[0].page, Some(12));
        assert_eq!(groups[0].rows[0].label, "Chapter 1");
    }

    #[gpui::test]
    fn episodes_mark_the_next_one_current(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let groups = cx.update(|cx| episode_groups(4, 2, cx));
        let states: Vec<_> = groups[0].rows.iter().map(|r| r.state).collect();
        assert_eq!(states, [Done, Done, Current, Unread]);
    }

    #[gpui::test]
    fn episodes_come_twelve_to_a_card_titled_by_their_run(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let groups = cx.update(|cx| episode_groups(26, 0, cx));
        let titles: Vec<_> = groups.iter().map(|g| g.title.to_string()).collect();
        assert_eq!(
            titles,
            ["Episodes 1–12", "Episodes 13–24", "Episodes 25–26"]
        );
        assert!(groups.iter().all(|g| g.rows.len() <= CHUNK));
    }

    #[gpui::test]
    fn all_chapters_puts_them_in_runs_and_volumes_alone_keep_volumes(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let rows: Vec<_> = (1..=14)
            .map(|n| row(i64::from(n), Some(1 + (n - 1) / 7), n, None))
            .collect();
        let by_volume = cx.update(|cx| chapter_groups(&rows, 0, true, cx));
        let titles: Vec<_> = by_volume.iter().map(|g| g.title.to_string()).collect();
        assert_eq!(titles, ["Volume 1", "Volume 2"]);
        let all = cx.update(|cx| chapter_groups(&rows, 0, false, cx));
        let titles: Vec<_> = all.iter().map(|g| g.title.to_string()).collect();
        assert_eq!(titles, ["Chapters 1–12", "Chapters 13–14"]);
        // Without any volume, runs either way.
        let loose: Vec<_> = (1..=3).map(|n| row(i64::from(n), None, n, None)).collect();
        let groups = cx.update(|cx| chapter_groups(&loose, 0, true, cx));
        assert_eq!(groups[0].title, "Chapters 1–3");
        assert!(!has_volumes(&loose) && has_volumes(&rows));
    }

    #[test]
    fn a_grid_row_is_as_tall_as_its_tallest_card() {
        // Two to a row: 3 and 10 rows, then a card of 5 under them.
        let lens = [3, 10, 5];
        let second_row = 11.0 * ROW_H + 16.0;
        let all = rows_in_view(&lens, 2, 16.0, 0.0, 1.0e6);
        assert_eq!(all, [0..3, 0..10, 0..5]);
        // Just the top of the second grid row.
        let top = rows_in_view(&lens, 2, 16.0, second_row, second_row + 2.0 * ROW_H);
        assert_eq!(top, [3..3, 10..10, 0..1]);
    }

    #[gpui::test]
    fn the_page_of_a_listed_work_shows_its_list_cover_and_banner(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::{
            services::{model::RemoteSnapshot, worker::Event},
            ui::cover::testing::{Recorder, url, with_art},
        };
        crate::ui::library::tests::init(cx);
        let recorder = Recorder::install(cx);
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![with_art(fake::entry(
                RKind::Anime,
                4,
                "Kite Season",
                ListStatus::Current,
                1,
            ))],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(services, images, cx));
        let key = WorkKey::Remote(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(4),
        });
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        cx.run_until_parked();
        assert!(recorder.asked(&url("list-cover/4.png")));
        assert!(recorder.asked(&url("list-banner/4.png")));
    }

    #[test]
    fn only_the_rows_in_view_are_drawn() {
        // Two groups of 100 rows, 16 px apart: the second group's heading
        // starts at 101 rows plus the gap.
        let lens = [100, 100];
        assert_eq!(rows_in_view(&lens, 1, 16.0, 0.0, 440.0), [0..9, 0..0]);
        assert_eq!(rows_in_view(&lens, 1, 16.0, 440.0, 880.0), [9..19, 0..0]);
        let second = 101.0 * ROW_H + 16.0 + ROW_H;
        assert_eq!(
            rows_in_view(&lens, 1, 16.0, second - 10.0, second + 100.0),
            [100..100, 0..3]
        );
        // Far above or below the column: nothing.
        assert_eq!(rows_in_view(&lens, 1, 16.0, -900.0, -100.0), [0..0, 0..0]);
        assert_eq!(
            rows_in_view(&lens, 1, 16.0, 1.0e6, 2.0e6),
            [100..100, 100..100]
        );
    }

    /// A window over a listed anime with `episodes` episodes, open.
    fn long_page(
        cx: &mut TestAppContext,
        episodes: u32,
    ) -> (
        Entity<WorkView>,
        Entity<Services>,
        &mut gpui::VisualTestContext,
    ) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::services::{model::RemoteSnapshot, worker::Event};
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        // Two works of that length: 4 is opened, 5 is there to open next.
        let entries = [(4, "Kite Season"), (5, "Quiet Station")]
            .map(|(id, title)| {
                let mut entry = fake::entry(RKind::Anime, id, title, ListStatus::Current, 1);
                entry.media.episodes = Some(episodes);
                entry
            })
            .into();
        let remote = RemoteSnapshot {
            entries,
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(s, images, cx));
        let key = WorkKey::Remote(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(4),
        });
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        draw(cx);
        (view, services, cx)
    }

    fn draw(cx: &mut gpui::VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn a_long_episode_list_draws_only_what_is_near_the_viewport(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 500);
        let drawn = view.read_with(cx, |v, _| v.drawn.clone());
        assert_eq!(drawn.len(), 500usize.div_ceil(CHUNK));
        assert_eq!(drawn[0], 0..CHUNK);
        let count: usize = drawn.iter().map(ExactSizeIterator::len).sum();
        assert!(count > 0 && count < 200, "drew {count} of 500: {drawn:?}");
        // The page is as tall as with every row drawn.
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        let max = scroll.handle().max_offset().y;
        let tall = max + scroll.handle().bounds().size.height;
        let cols = view.read_with(cx, |v, _| v.drawn_cols);
        let grid_rows = 500usize.div_ceil(CHUNK).div_ceil(cols);
        #[expect(clippy::cast_precision_loss, reason = "small counts")]
        let grid = (grid_rows * (CHUNK + 1)) as f32 * ROW_H;
        assert!(tall > px(grid), "{tall:?}");
        // At the bottom, the last rows are drawn.
        scroll.handle().set_offset(gpui::point(px(0.0), -max));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        let drawn = view.read_with(cx, |v, _| v.drawn.clone());
        let last = drawn.last().expect("groups");
        assert_eq!(last.end, 500 % CHUNK, "{drawn:?}");
        assert!(drawn[0].is_empty(), "the top is not drawn: {drawn:?}");
    }

    /// The span down the groups that the frame just drawn should cover:
    /// what the page shows of them, and a viewport more each way, from
    /// where the frame put the page and the groups.
    pub(super) fn expected_span(cx: &mut gpui::VisualTestContext) -> (f32, f32) {
        let page = cx.debug_bounds("work-page").expect("the page is drawn");
        let groups = cx
            .debug_bounds("work-groups")
            .expect("the groups are drawn");
        let from = (page.top() - groups.top()).as_f32();
        let h = page.size.height.as_f32();
        (from - h, from + 2.0 * h)
    }

    pub(super) fn assert_span(view: &Entity<WorkView>, cx: &mut gpui::VisualTestContext) {
        let span = view.read_with(cx, |v, _| *v.drawn_spans.last().expect("drawn"));
        let want = expected_span(cx);
        assert!(
            (span.0 - want.0).abs() < 1.0 && (span.1 - want.1).abs() < 1.0,
            "drew for {span:?}, should be {want:?}"
        );
    }

    #[gpui::test]
    fn the_rows_drawn_cover_the_viewport_and_one_more_each_way(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 500);
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        for y in [0.0, -3000.0, -9000.0] {
            scroll.handle().set_offset(gpui::point(px(0.0), px(y)));
            view.update(cx, |_, cx| cx.notify());
            draw(cx);
            assert_span(&view, cx);
        }
    }

    #[gpui::test]
    fn a_new_work_does_not_use_the_last_ones_layout(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 500);
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        scroll
            .handle()
            .set_offset(gpui::point(px(0.0), px(-3000.0)));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        let other = WorkKey::Remote(tracker::sync::WorkKey {
            kind: tracker::MediaKind::Anime,
            id: tracker::RemoteId(5),
        });
        let before = view.read_with(cx, |v, _| v.drawn_spans.len());
        view.update(cx, |v, cx| v.open(other, "Home".into(), cx));
        draw(cx);
        // Its first frame draws from the top, a window and more...
        let window = cx.update(|window, _| window.viewport_size().height.as_f32());
        let spans = view.read_with(cx, |v, _| v.drawn_spans[before..].to_vec());
        assert_eq!(spans[0], (-window, 2.0 * window));
        // ...and asks for another, which uses its own layout.
        assert!(spans.len() > 1, "{spans:?}");
        assert_span(&view, cx);
    }

    #[gpui::test]
    fn the_rows_follow_a_change_of_language(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 3);
        let title = |view: &Entity<WorkView>, cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |v, _| {
                let groups = &v.groups.as_ref().expect("grouped").1;
                (
                    groups[0].title.to_string(),
                    groups[0].rows[0].label.to_string(),
                )
            })
        };
        assert_eq!(
            title(&view, cx),
            ("Episodes 1–3".into(), "Episode 1".into())
        );
        cx.update(|_, cx| cx.set_global(crate::i18n::I18n::new("es")));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert_eq!(
            title(&view, cx),
            ("Episodios 1–3".into(), "Episodio 1".into())
        );
    }

    #[gpui::test]
    fn frames_do_not_look_the_work_up_again(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use tracker::{ListStatus, MediaKind as RKind, fake};

        use crate::services::{library::calls, model::RemoteSnapshot, worker::Event};
        let (view, services, cx) = long_page(cx, 12);
        let before = calls::get().find;
        for _ in 0..3 {
            view.update(cx, |_, cx| cx.notify());
            draw(cx);
        }
        assert_eq!(calls::get().find, before, "no lookup per frame");
        // A library change is picked up.
        let entry = fake::entry(RKind::Anime, 4, "Kite Season", ListStatus::Current, 7);
        let remote = RemoteSnapshot {
            entries: vec![entry],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        draw(cx);
        view.read_with(cx, |v, _| {
            assert_eq!(v.item.as_ref().map(|i| i.progress), Some(7));
            let groups = &v.groups.as_ref().expect("grouped").1;
            assert_eq!(groups[0].rows[6].state, RowState::Done);
            assert_eq!(groups[0].rows[7].state, RowState::Current);
        });
    }

    /// A listed anime of `episodes` episodes open beside a sidebar, in a
    /// window `w` × `h`. Returns the screen's left and right edges.
    fn framed(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
        episodes: u32,
    ) -> (
        Entity<WorkView>,
        gpui::Pixels,
        gpui::Pixels,
        &mut gpui::VisualTestContext,
    ) {
        framed_beside(cx, w, h, episodes, px(0.0))
    }

    /// [`framed`] with a panel `dock` wide on the right, as the docked
    /// reader.
    fn framed_beside(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
        episodes: u32,
        dock: gpui::Pixels,
    ) -> (
        Entity<WorkView>,
        gpui::Pixels,
        gpui::Pixels,
        &mut gpui::VisualTestContext,
    ) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::{
            services::{model::RemoteSnapshot, worker::Event},
            ui::layout::testing::Beside,
        };
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let mut entry = fake::entry(
            RKind::Anime,
            4,
            "A title long enough to wrap over two lines of the header",
            ListStatus::Planning,
            0,
        );
        entry.media.episodes = Some(episodes);
        let remote = RemoteSnapshot {
            entries: vec![entry],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let view = cx.new(|cx| WorkView::new(services, images, cx));
        let theme = Theme::shelf_dark("sans-serif".into());
        let left = crate::ui::sidebar::width_at(px(w), &theme);
        let screen = view.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Beside {
            left,
            right: dock,
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(w), px(h)));
        let key = WorkKey::Remote(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(4),
        });
        view.update(cx, |v, cx| v.open(key, "Library · Planning".into(), cx));
        draw(cx);
        draw(cx);
        (view, left, px(w) - dock, cx)
    }

    fn bounds(cx: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Bounds<Pixels> {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    #[gpui::test]
    fn on_a_wide_window_the_page_is_centred_in_the_content_box(cx: &mut TestAppContext) {
        let (_, left, right, cx) = framed(cx, 2560.0, 1440.0, 24);
        // The banner runs edge to edge of the screen, from its top.
        let banner = bounds(cx, "work-banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?} {left:?}..{right:?}"
        );
        assert_eq!(banner.top(), bounds(cx, "work-page").top());
        assert_eq!(
            bounds(cx, "work-banner-scrim"),
            bounds(cx, "work-banner-art")
        );
        // The box: 1500 wide, the same margin each side of it.
        let page = bounds(cx, "work-top");
        assert!((page.size.width - px(1500.0)).abs() < px(1.0), "{page:?}");
        let margins = (page.left() - left, right - page.right());
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
        // The way back sits over the banner, at the box's left edge.
        let back = bounds(cx, "work-back");
        assert!((back.left() - page.left()).abs() <= px(0.5), "{back:?}");
        assert!(banner.contains(&back.origin), "{back:?}");
        for selector in ["work-groups", "work-info", "work-group-0", "work-group-1"] {
            let b = bounds(cx, selector);
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{selector}: {b:?} outside {page:?}"
            );
        }
        // The cards keep the prototype's width instead of filling the box.
        let card = bounds(cx, "work-group-0");
        assert!(card.size.width < px(400.0), "{card:?}");
        let info = bounds(cx, "work-info");
        assert!(
            info.size.width <= px(work_header::INFO_MAX) + px(0.5),
            "{info:?}"
        );
        // The status is the coloured badge, and there is one heading.
        assert!(cx.debug_bounds("work-status").is_some());
    }

    #[gpui::test]
    fn at_the_minimum_window_nothing_runs_past_the_screen(cx: &mut TestAppContext) {
        let (_, left, right, cx) = framed(cx, 880.0, 600.0, 24);
        let banner = bounds(cx, "work-banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?}"
        );
        let page = bounds(cx, "work-top");
        assert!(page.left() >= left && page.right() <= right, "{page:?}");
        for selector in [
            "work-top",
            "work-cover",
            "work-info",
            "work-title",
            "work-stats",
            "work-groups",
            "work-group-0",
            "work-back",
        ] {
            let b = bounds(cx, selector);
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{selector}: {b:?} outside {page:?}"
            );
        }
        // The cover shrinks, and the details stay beside it.
        let cover = bounds(cx, "work-cover");
        assert_eq!(cover.size.width, px(work_header::NARROW_COVER));
        let info = bounds(cx, "work-info");
        assert!(info.left() > cover.right(), "{info:?} {cover:?}");
    }

    #[gpui::test]
    fn beside_the_dock_at_the_minimum_window_the_page_still_fits(cx: &mut TestAppContext) {
        let (_, dock) = crate::ui::layout::testing::docked(880.0);
        let (_, left, right, cx) = framed_beside(cx, 880.0, 600.0, 24, dock);
        let banner = bounds(cx, "work-banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?}"
        );
        let page = bounds(cx, "work-top");
        assert!(page.left() >= left && page.right() <= right, "{page:?}");
        for selector in [
            "work-top",
            "work-info",
            "work-title",
            "work-group-0",
            "work-back",
        ] {
            let b = bounds(cx, selector);
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{selector}: {b:?} outside {page:?}"
            );
        }
    }
}
