// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The work page: banner, cover, title and metadata; Continue, status and
//! score; the lists it is in, with "Add to list"; and the chapters by
//! volume (or the episodes), each read, current or unread. The back
//! button names the screen it returns to; alt+left and the mouse's back
//! button do the same through the root.

use std::{collections::BTreeMap, rc::Rc};

use domain::ids::WorkId;
use fluent_bundle::FluentArgs;
use gpui::{
    Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, WeakEntity, Window, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
};
use tracker::MediaKind as RemoteKind;

use super::{
    Back, Navigate, ReadChapter, cover, kind_badge,
    library::{progress_line, status_label, swatch},
    lists::OpenListDialog,
    primary_button,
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

/// The page's children before the groups, whose bounds the scroll handle
/// records: banner, header and the section's title.
const GROUPS_CHILD: usize = 3;

/// The rows of each group that fall within `from..to`, in pixels down the
/// column of groups. Each group is a heading and its rows, `ROW_H` each,
/// with `gap` between groups.
#[must_use]
pub fn rows_in_view(lens: &[usize], gap: f32, from: f32, to: f32) -> Vec<std::ops::Range<usize>> {
    let mut top = 0.0;
    lens.iter()
        .map(|&len| {
            let rows_top = top + ROW_H;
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
            #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
            let height = ROW_H * (len as f32 + 1.0);
            top += height + gap;
            range
        })
        .collect()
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

/// Rows grouped under a heading: a volume, or one group for everything.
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

/// Groups chapters by volume. A chapter counts as read when it was read
/// to the end here, or its number is within `tracker_progress`.
pub fn chapter_groups(rows: &[ChapterRow], tracker_progress: u32, cx: &gpui::App) -> Vec<Group> {
    let current = rows
        .iter()
        .filter(|r| r.progress.is_some_and(|p| !p.completed))
        .max_by_key(|r| r.progress.map(|p| p.updated_at))
        .map(|r| r.chapter.id);
    let mut groups: BTreeMap<Option<u32>, Vec<Row>> = BTreeMap::new();
    for r in rows {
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
        let label = chapter_label(r, cx);
        groups
            .entry(r.volume.map(domain::library::Number::thousandths))
            .or_default()
            .push(Row {
                label,
                state,
                chapter: Some(r.chapter.id),
                page: (state == RowState::Current).then(|| r.progress.map_or(0, |p| p.page) + 1),
            });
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
                None => cx.t("work-chapters"),
            };
            Group { title, rows }
        })
        .collect()
}

/// Episodes 1 to `total`, the first `watched` done.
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
            }
        })
        .collect();
    vec![Group {
        title: cx.t("work-episodes"),
        rows,
    }]
}

/// The space `rows` rows take, drawn as nothing.
fn spacer(rows: usize) -> gpui::Div {
    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
    let h = px(ROW_H * rows as f32);
    div().h(h).flex_none()
}

/// The work page.
pub struct WorkView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    key: Option<WorkKey>,
    back_label: SharedString,
    chapters: Vec<ChapterRow>,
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
    /// A new work was opened: the layout the scroll handle recorded is
    /// the last work's, so the next frame must not trust it.
    layout_stale: bool,
    scroll: SmoothScrollHandle,
    load: Option<Task<()>>,
}

impl EventEmitter<Navigate> for WorkView {}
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
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Library {
                this.refresh_item(cx);
                this.reload(cx);
            }
            cx.notify();
        })
        .detach();
        Self {
            services,
            images,
            key: None,
            back_label: SharedString::default(),
            chapters: Vec::new(),
            item: None,
            groups: None,
            drawn: Vec::new(),
            drawn_spans: Vec::new(),
            layout_stale: false,
            scroll: SmoothScrollHandle::new(),
            load: None,
        }
    }

    /// Opens `key`. `back_label` names where the back button returns.
    pub fn open(&mut self, key: WorkKey, back_label: SharedString, cx: &mut Context<Self>) {
        if self.key != Some(key) {
            self.key = Some(key);
            self.chapters.clear();
            self.scroll.handle().set_offset(gpui::Point::default());
            self.layout_stale = true;
        }
        self.back_label = back_label;
        self.refresh_item(cx);
        self.reload(cx);
        cx.notify();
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

    fn reload(&mut self, cx: &mut Context<Self>) {
        let (Some(WorkKey::Local(id)), Some(store)) =
            (self.key, self.services.read(cx).store().cloned())
        else {
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { model::load_chapters(&store, id) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let rows = read.await;
            let _ = this.update(cx, |this, cx| {
                match rows {
                    Ok(rows) if this.key == Some(WorkKey::Local(id)) => {
                        this.chapters = rows;
                        this.groups = None;
                    }
                    Ok(_) => {}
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
    /// chapters or the language changed.
    fn groups(&mut self, item: &Item, cx: &gpui::App) -> Rc<Vec<Group>> {
        let language = cx.global::<crate::i18n::I18n>().language();
        if let Some((built_in, groups)) = &self.groups
            && *built_in == language
        {
            return Rc::clone(groups);
        }
        let groups = Rc::new(if item.local.is_some() {
            chapter_groups(&self.chapters, item.progress, cx)
        } else if item.tab == MediaKind::Anime {
            item.total
                .map_or_default(|t| episode_groups(t, item.progress, cx))
        } else {
            Vec::new()
        });
        self.groups = Some((language, Rc::clone(&groups)));
        groups
    }

    /// Where the viewport falls within the column of groups, from the last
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
        let top = handle
            .bounds_for_item(GROUPS_CHILD)
            .map_or(0.0, |b| (b.top() - view.top()).as_f32());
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

    fn pill(label: SharedString, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .h(theme.layout.control)
            .px(theme.spacing.lg)
            .flex()
            .items_center()
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(theme.colors.border_strong)
            .text_size(theme.text.body)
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
                    .text_size(theme.text.small)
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
                    .rounded(px(8.0))
                    .bg(c.surface_raised)
                    .text_size(theme.text.small)
                    .child(div().size(px(9.0)).rounded(px(3.0)).bg(swatch(ix)))
                    .child(label)
            }))
            .when_some(add, |d, request| {
                d.child(
                    div()
                        .id("work-add-to-list")
                        .debug_selector(|| "work-add-to-list".into())
                        .h(px(32.0))
                        .px(px(11.0))
                        .flex()
                        .items_center()
                        .rounded(px(8.0))
                        .border_1()
                        .border_dashed()
                        .border_color(c.border_strong)
                        .text_color(c.accent)
                        .text_size(theme.text.small)
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(request.clone())))
                        .child(cx.t("work-add-to-list")),
                )
            })
    }

    /// One volume's rows; only those in `shown` are drawn, with space kept
    /// for the rest. With `opener`, chapter rows open the reader.
    fn group_box(
        group: &Group,
        ix: usize,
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
        div()
            .id(("group", ix))
            .flex()
            .flex_col()
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .overflow_hidden()
            .child(
                div()
                    .h(px(ROW_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(theme.spacing.lg)
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::BOLD)
                            .child(group.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .text_color(c.text_muted)
                            .child(cx.t_args("work-read-of", &args)),
                    ),
            )
            .child(spacer(shown.start))
            .children(
                group.rows[shown.clone()]
                    .iter()
                    .zip(shown.clone())
                    .map(|(row, j)| Self::row(row, ix * 100_000 + j, opener, cx)),
            )
            .child(spacer(group.rows.len() - shown.end))
    }

    /// One chapter or episode row. With `opener`, it opens the reader.
    fn row(
        row: &Row,
        id: usize,
        opener: Option<&(WeakEntity<Self>, WorkId)>,
        cx: &gpui::App,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let (ring, fill, text) = match row.state {
            RowState::Done => (c.success, Some(c.success), c.text_muted),
            RowState::Current => (c.accent, None, c.text),
            RowState::Unread => (gpui::rgb(0x0055_5c63), None, c.text),
        };
        let right: Option<(SharedString, gpui::Rgba)> = match row.state {
            RowState::Current => row.page.map(|p| {
                let mut a = FluentArgs::new();
                a.set("page", p);
                (cx.t_args("work-page", &a), c.accent)
            }),
            _ => None,
        };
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
            .child(
                div()
                    .size(px(18.0))
                    .flex_none()
                    .rounded_full()
                    .border_2()
                    .border_color(ring)
                    .when_some(fill, gpui::Styled::bg)
                    .when(row.state == RowState::Current, |d| {
                        d.child(
                            div()
                                .size_full()
                                .rounded_full()
                                .border_4()
                                .border_color(c.accent)
                                .opacity(0.35),
                        )
                    }),
            )
            // One line, so every row has the same height.
            .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
            .when_some(right, |d, (t, color)| {
                d.child(div().text_size(theme.text.small).text_color(color).child(t))
            })
    }

    fn info(&self, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let key = item.key;
        let can_continue = item.local.is_some() && item.tab == MediaKind::Manga;
        let anime = item.tab == MediaKind::Anime;

        let mut read_args = FluentArgs::new();
        read_args.set("done", item.progress);
        read_args.set(
            "total",
            item.total.map_or_else(|| "?".to_owned(), |t| t.to_string()),
        );
        let read_line = cx.t_args(if anime { "work-watched" } else { "work-read" }, &read_args);
        let disk_line = item.local.as_ref().map(|w| {
            let mut a = FluentArgs::new();
            a.set("count", w.progress.chapters_total);
            cx.t_args("work-on-disk", &a)
        });

        let status = item.entry.as_ref().map(|_| {
            let mut a = FluentArgs::new();
            a.set(
                "status",
                status_label(item.status, item.tab, cx).to_string(),
            );
            cx.t_args("work-status", &a)
        });
        let score = item.entry.as_ref().and_then(|e| e.score).map(|s| {
            let mut a = FluentArgs::new();
            a.set("score", s.points());
            cx.t_args("work-score", &a)
        });

        div()
            .flex_1()
            .min_w_0()
            .pt(px(70.0))
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(kind_badge(item.tab, cx))
                    .child(super::muted(Self::meta(item, cx), cx)),
            )
            .child({
                let title = item.title.clone();
                div()
                    .debug_selector(move || format!("work-title:{title}"))
                    .text_size(theme.text.display)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_height(gpui::relative(1.1))
                    .child(item.title.clone())
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.md)
                    .mt(theme.spacing.xs)
                    .when(can_continue, |d| {
                        let mut a = FluentArgs::new();
                        a.set("line", progress_line(item, cx).to_string());
                        d.child(primary_button(
                            "work-continue",
                            cx.t_args("work-continue", &a),
                            cx,
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(Navigate(Route::Reader(key)));
                            }),
                        ))
                    })
                    .when_some(status, |d, s| d.child(Self::pill(s, cx)))
                    .when_some(score, |d, s| d.child(Self::pill(s, cx))),
            )
            .when(item.remote.is_some(), |d| d.child(self.lists_row(item, cx)))
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.xl)
                    .pt(px(14.0))
                    .border_t_1()
                    .border_color(c.border)
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(read_line)
                    .when_some(disk_line, gpui::ParentElement::child),
            )
    }

    /// The section's title, then its groups: two children of the page, so
    /// the scroll handle records where the groups start
    /// ([`GROUPS_CHILD`]).
    fn chapters_section(
        item: &Item,
        groups: &[Group],
        shown: &[std::ops::Range<usize>],
        opener: Option<&(WeakEntity<Self>, WorkId)>,
        cx: &gpui::App,
    ) -> [gpui::AnyElement; 2] {
        let theme = Theme::get(cx);
        let side = theme.spacing.xl + px(16.0);
        let title = div()
            .px(side)
            .mt(px(34.0))
            .text_size(theme.text.title)
            .font_weight(FontWeight::EXTRA_BOLD)
            .child(cx.t(if item.tab == MediaKind::Anime {
                "work-episodes"
            } else {
                "work-chapters"
            }))
            .into_any_element();
        let body =
            div()
                .debug_selector(|| "work-groups".into())
                .px(side)
                .mt(px(14.0))
                .child(if groups.is_empty() {
                    super::muted(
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
                    )
                    .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.lg)
                        .children(
                            groups.iter().zip(shown).enumerate().map(|(i, (g, rows))| {
                                Self::group_box(g, i, rows.clone(), opener, cx)
                            }),
                        )
                        .into_any_element()
                });
        [title, body.into_any_element()]
    }

    fn back_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .id("work-back")
            .debug_selector(|| "work-back".into())
            .h(px(40.0))
            .pl(px(10.0))
            .pr(px(14.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(theme.radii.pill)
            .bg(theme.colors.overlay)
            .text_size(theme.text.body)
            .cursor_pointer()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Back)))
            .child("‹")
            .child(self.back_label.clone())
    }
}

impl Render for WorkView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let Some(item) = self.item.clone() else {
            // Nothing to show, but the way back is always there.
            return div()
                .p(theme.spacing.xl)
                .flex()
                .flex_col()
                .items_start()
                .gap(theme.spacing.lg)
                .child(self.back_button(cx))
                .child(super::muted(cx.t("work-missing"), cx))
                .into_any_element();
        };
        // The page draws its own cover beside the banner: the wash alone.
        let banner_art = cover::item_banner_wash(&item, &self.images, px(0.0), cx);
        let cover_art = cover::item_cover(&item, &self.images, true, theme.radii.md, cx);
        let side = theme.spacing.xl + px(16.0);

        // A manga's chapters on disk open in the reader.
        let opener = match item.key {
            WorkKey::Local(work) if item.tab == MediaKind::Manga => Some((cx.weak_entity(), work)),
            _ => None,
        };
        let groups = self.groups(&item, cx);
        let (from, to) = self.groups_in_view(window);
        let lens: Vec<usize> = groups.iter().map(|g| g.rows.len()).collect();
        let shown = rows_in_view(&lens, theme.spacing.lg.as_f32(), from, to);
        self.drawn.clone_from(&shown);
        if cfg!(test) {
            self.drawn_spans.push((from, to));
        }
        if self.layout_stale {
            // Draw again once this work's own layout is known.
            self.layout_stale = false;
            window.request_animation_frame();
        }
        let content = div()
            .id("work-page")
            .debug_selector(|| "work-page".into())
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            .pb(px(60.0))
            .child(
                div()
                    .relative()
                    .h(theme.layout.banner)
                    .flex_none()
                    .overflow_hidden()
                    .child(banner_art)
                    .child(div().absolute().inset_0().bg(linear_gradient(
                        180.0,
                        linear_color_stop(gpui::rgba(0x1113_1633), 0.0),
                        linear_color_stop(c.background, 1.0),
                    )))
                    .child(
                        div()
                            .absolute()
                            .top(px(18.0))
                            .left(side)
                            .child(self.back_button(cx)),
                    ),
            )
            .child(
                div()
                    .px(side)
                    .flex()
                    .gap(px(30.0))
                    .mt(px(-150.0))
                    .child(
                        div()
                            .w(theme.layout.detail_cover)
                            .h(theme.layout.detail_cover * 1.5)
                            .flex_none()
                            .rounded(theme.radii.md)
                            .overflow_hidden()
                            .shadow_lg()
                            .child(cover_art),
                    )
                    .child(self.info(&item, cx)),
            )
            .children(Self::chapters_section(
                &item,
                &groups,
                &shown,
                opener.as_ref(),
                cx,
            ));
        div()
            .size_full()
            .child(smooth_scroll(&self.scroll, content))
            .into_any_element()
    }
}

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

    fn row(id: i64, volume: Option<u32>, number: u32, progress: Option<(bool, i64)>) -> ChapterRow {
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
        let groups = cx.update(|cx| chapter_groups(&rows, 2, cx));
        let titles: Vec<_> = groups.iter().map(|g| g.title.to_string()).collect();
        assert_eq!(titles, ["Volume 1", "Volume 2", "Chapters"]);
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
        assert_eq!(rows_in_view(&lens, 16.0, 0.0, 440.0), [0..9, 0..0]);
        assert_eq!(rows_in_view(&lens, 16.0, 440.0, 880.0), [9..19, 0..0]);
        let second = 101.0 * ROW_H + 16.0 + ROW_H;
        assert_eq!(
            rows_in_view(&lens, 16.0, second - 10.0, second + 100.0),
            [100..100, 0..3]
        );
        // Far above or below the column: nothing.
        assert_eq!(rows_in_view(&lens, 16.0, -900.0, -100.0), [0..0, 0..0]);
        assert_eq!(
            rows_in_view(&lens, 16.0, 1.0e6, 2.0e6),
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
        assert_eq!(drawn.len(), 1);
        assert_eq!(drawn[0].start, 0);
        assert!(
            !drawn[0].is_empty() && drawn[0].len() < 100,
            "drew {:?} of 500",
            drawn[0]
        );
        // The page is as tall as with every row drawn.
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        let max = scroll.handle().max_offset().y;
        let tall = max + scroll.handle().bounds().size.height;
        assert!(tall > px(501.0 * ROW_H), "{tall:?}");
        // At the bottom, the last rows are drawn.
        scroll.handle().set_offset(gpui::point(px(0.0), -max));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        let drawn = view.read_with(cx, |v, _| v.drawn.clone());
        assert_eq!(drawn[0].end, 500, "{drawn:?}");
        assert!(drawn[0].start > 400, "{drawn:?}");
    }

    /// The span down the groups that the frame just drawn should cover:
    /// what the page shows of them, and a viewport more each way, from
    /// where the frame put the page and the groups.
    fn expected_span(cx: &mut gpui::VisualTestContext) -> (f32, f32) {
        let page = cx.debug_bounds("work-page").expect("the page is drawn");
        let groups = cx
            .debug_bounds("work-groups")
            .expect("the groups are drawn");
        let from = (page.top() - groups.top()).as_f32();
        let h = page.size.height.as_f32();
        (from - h, from + 2.0 * h)
    }

    fn assert_span(view: &Entity<WorkView>, cx: &mut gpui::VisualTestContext) {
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
        assert_eq!(title(&view, cx), ("Episodes".into(), "Episode 1".into()));
        cx.update(|_, cx| cx.set_global(crate::i18n::I18n::new("es")));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert_eq!(title(&view, cx), ("Episodios".into(), "Episodio 1".into()));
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
}
