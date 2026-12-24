// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library screen, design direction A "Shelf": the media switch
//! (anime first), the lists on the left (status lists, the user's own
//! lists, "New list"), and a cover grid with progress bars, filtered by
//! the chips. The grid is virtualised by rows, so a list of thousands
//! scrolls as smoothly as a short one.

use std::{collections::HashMap, rc::Rc};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, rgb, uniform_list,
};
use tracker::ListStatus;

use super::{
    Navigate, chip,
    cover::{self, CoverCard},
    headline,
    layout::{self, ContentBox, Grid},
    lists::OpenListDialog,
    media_switch, muted,
};
use crate::{
    i18n::Translate,
    images::{ImageCache, art::Kind},
    nav::{MediaKind, Route, WorkKey},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services, convert,
        library::{self, Filter, Item, ListSel, STATUS_LISTS},
        session::SessionState,
    },
    theme::Theme,
};

/// Swatch colours of the user's own lists, by position: coral, violet,
/// green, amber, pink and lime. Each is set apart from the others and
/// from the accent by lightness, not hue alone, and none is a blue that
/// would read as the accent (a test checks).
const SWATCHES: [u32; 6] = [
    0x00e7_6056,
    0x00b3_81ed,
    0x0072_ca9e,
    0x00f4_c47c,
    0x00f8_cfe3,
    0x00de_efbd,
];

/// The swatch of the list at `index`.
#[must_use]
pub fn swatch(index: usize) -> gpui::Rgba {
    rgb(SWATCHES[index % SWATCHES.len()])
}

/// The label of a status list, which depends on the medium: anime is
/// watched, manga is read.
pub fn status_label(status: ListStatus, tab: MediaKind, cx: &gpui::App) -> SharedString {
    let anime = tab == MediaKind::Anime;
    cx.t(match status {
        ListStatus::Current if anime => "status-current-anime",
        ListStatus::Current => "status-current-manga",
        ListStatus::Planning => "status-planning",
        ListStatus::Paused => "status-paused",
        ListStatus::Completed => "status-completed",
        ListStatus::Dropped => "status-dropped",
        ListStatus::Repeating if anime => "status-repeating-anime",
        ListStatus::Repeating => "status-repeating-manga",
    })
}

/// "Ch. 5 of 12", "Ep. 3", for a card.
pub fn progress_line(item: &Item, cx: &gpui::App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("done", item.progress);
    let anime = item.tab == MediaKind::Anime;
    match item.total {
        Some(total) => {
            args.set("total", total);
            cx.t_args(
                if anime {
                    "progress-episodes-of"
                } else {
                    "progress-chapters-of"
                },
                &args,
            )
        }
        None => cx.t_args(
            if anime {
                "progress-episodes"
            } else {
                "progress-chapters"
            },
            &args,
        ),
    }
}

/// Whether a card shows how far along `item` is: only once something
/// was watched or read, and not for a planned work.
#[must_use]
pub fn started(item: &Item) -> bool {
    item.progress > 0 && item.status != ListStatus::Planning
}

/// The line under a card's title: how far along a started work is ("Ep.
/// 3 of 12"), else what the work holds ("12 episodes"), so an unstarted
/// work does not read "Ep. 0".
pub fn card_meta(item: &Item, cx: &gpui::App) -> SharedString {
    if started(item) {
        return progress_line(item, cx);
    }
    let anime = item.tab == MediaKind::Anime;
    match item.total.filter(|t| *t > 0) {
        Some(total) => {
            let mut args = FluentArgs::new();
            args.set("count", total);
            cx.t_args(
                if anime {
                    "card-episodes"
                } else {
                    "card-chapters"
                },
                &args,
            )
        }
        None => cx.t("card-not-started"),
    }
}

/// How far along `item` is, 0 to 1, for a card's bar: `None` when the
/// card shows no bar ([`started`]) or the total is not known.
#[must_use]
#[allow(clippy::cast_precision_loss)] // Episode and chapter counts.
pub fn card_progress(item: &Item) -> Option<f32> {
    if !started(item) {
        return None;
    }
    item.total
        .filter(|t| *t > 0)
        .map(|t| (item.progress as f32 / t as f32).clamp(0.0, 1.0))
}

/// The library screen.
pub struct LibraryView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    tab: MediaKind,
    lists: HashMap<MediaKind, ListSel>,
    filter: Filter,
    items: Vec<Item>,
    /// What the grid shows, as indices into `items`: worked out when the
    /// items, the list or the filter change, not on every frame.
    shown: Rc<[usize]>,
    grid: UniformListScrollHandle,
    /// The cards' focus, for the arrow keys.
    focus: layout::CardFocus,
    smooth: SmoothScrollHandle,
    /// The list column's scroll.
    lists_scroll: SmoothScrollHandle,
    /// What the covers were last prefetched for: a hash of the covers the
    /// cards show, in order, the cache's prefetch epoch after asking and
    /// its display scale. Asked again when any of them changes, so after
    /// leaving the screen too, but not for a list sent again unchanged.
    prefetched: Option<(u64, u64, f32)>,
    /// How many times the screen was drawn, so tests can tell a cached
    /// frame from a fresh one.
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl EventEmitter<Navigate> for LibraryView {}
impl EventEmitter<OpenListDialog> for LibraryView {}

impl LibraryView {
    /// A library over `services`, drawing covers through `images`.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Library {
                this.rebuild(cx);
            }
            cx.notify();
        })
        .detach();
        let grid = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(grid.0.borrow().base_handle.clone());
        let mut this = Self {
            services,
            images,
            tab: MediaKind::default(),
            lists: HashMap::new(),
            filter: Filter::All,
            items: Vec::new(),
            shown: Rc::from([]),
            grid,
            focus: layout::CardFocus::default(),
            smooth,
            lists_scroll: SmoothScrollHandle::new(),
            prefetched: None,
            #[cfg(test)]
            renders: 0,
        };
        this.rebuild(cx);
        this
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let before = self.shown_keys();
        let s = self.services.read(cx);
        self.items = library::items(s.local(), s.remote(), self.tab);
        self.reselect_from(&before);
    }

    fn reselect(&mut self) {
        self.reselect_from(&[]);
    }

    /// Selects again; `before` names the cards as they were shown, so
    /// focus follows its work to the new place.
    fn reselect_from(&mut self, before: &[WorkKey]) {
        self.shown = library::select_indices(&self.items, &self.list(), self.filter).into();
        let after = self.shown_keys();
        self.focus.remap(before, &after);
    }

    fn shown_keys(&self) -> Vec<WorkKey> {
        self.shown.iter().map(|ix| self.items[*ix].key).collect()
    }

    /// The media tab shown.
    #[must_use]
    pub fn tab(&self) -> MediaKind {
        self.tab
    }

    /// The list selected in the current tab.
    #[must_use]
    pub fn list(&self) -> ListSel {
        self.lists.get(&self.tab).cloned().unwrap_or_default()
    }

    /// The filter chip that is on.
    #[must_use]
    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Switches the media tab.
    pub fn set_tab(&mut self, tab: MediaKind, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.rebuild(cx);
            self.grid.scroll_to_item(0, gpui::ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// Selects a list of `tab`, e.g. one just created.
    pub fn select_list(&mut self, tab: MediaKind, list: ListSel, cx: &mut Context<Self>) {
        self.lists.insert(tab, list);
        self.set_tab(tab, cx);
        self.reselect();
        cx.notify();
    }

    /// Turns on a filter chip.
    pub fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let before = self.shown_keys();
        self.filter = filter;
        self.reselect_from(&before);
        cx.notify();
    }

    /// Asks the image cache to load the covers of every card ahead, top
    /// first, so the grid scrolls onto covers already held. The cache does
    /// it when it has nothing else to do, within a share of its budget,
    /// and never downloads for it. Once per list shown.
    fn prefetch_covers(&mut self, cx: &mut Context<Self>) {
        let cache = self.images.read(cx);
        let (epoch, scale) = (cache.prefetch_epoch(), cache.scale());
        let covers = {
            use std::hash::{Hash as _, Hasher as _};
            let mut hasher = std::hash::DefaultHasher::new();
            for ix in self.shown.iter() {
                cover::cover_sources(&self.items[*ix])
                    .first()
                    .hash(&mut hasher);
            }
            hasher.finish()
        };
        if let Some((was_covers, at, was)) = &self.prefetched
            && *was_covers == covers
            && *at == epoch
            && was.to_bits() == scale.to_bits()
        {
            return;
        }
        let items: Vec<_> = self
            .shown
            .iter()
            .filter_map(|ix| {
                let source = *cover::cover_sources(&self.items[*ix]).first()?;
                cover::request_for(source, Kind::Cover, cache, cx)
            })
            .collect();
        self.images
            .update(cx, |cache, cx| cache.prefetch(items, cx));
        let epoch = self.images.read(cx).prefetch_epoch();
        self.prefetched = Some((covers, epoch, scale));
    }

    /// The works the grid shows, in order.
    #[must_use]
    pub fn visible(&self) -> Vec<&Item> {
        self.shown.iter().map(|ix| &self.items[*ix]).collect()
    }

    /// What the work page's back button says when it returns here: the
    /// screen and the list, as in "Library · Watching".
    pub fn back_label(&self, cx: &gpui::App) -> SharedString {
        let list = match self.list() {
            ListSel::Status(s) => status_label(s, self.tab, cx),
            ListSel::Custom(name) => self.custom_label(&name, cx),
        };
        let mut args = FluentArgs::new();
        args.set("list", list.to_string());
        cx.t_args("back-to-library-list", &args)
    }

    /// The custom list `name` of this tab, as the sidebar shows it.
    fn custom_label(&self, name: &str, cx: &gpui::App) -> SharedString {
        let kind = convert::tab_kind(self.tab);
        let s = self.services.read(cx);
        let names = s
            .remote()
            .custom_lists
            .get(&kind)
            .map_or(&[][..], Vec::as_slice);
        super::lists::list_label_in(names, name, cx)
    }

    #[allow(clippy::too_many_arguments)] // One per part of the row.
    fn list_row(
        &self,
        id: SharedString,
        label: SharedString,
        count: usize,
        sel: ListSel,
        swatch: Option<gpui::Rgba>,
        stacked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let on = self.list() == sel;
        let tab = self.tab;
        let selector = id.to_string();
        div()
            .id(id)
            .debug_selector(|| selector)
            .min_h(px(40.0))
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .gap(px(10.0))
            .rounded(px(8.0))
            .text_size(theme.text.body)
            .when(on, |d| {
                d.bg(c.surface_raised)
                    .text_color(c.text)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!on, move |d| {
                d.text_color(c.text_sub).hover(move |s| s.bg(c.surface))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.select_list(tab, sel.clone(), cx)))
            .when_some(swatch, |d, color| {
                d.child(div().size(px(9.0)).rounded(px(3.0)).flex_none().bg(color))
            })
            .when(stacked, |d| d.flex_none().child(label.clone()))
            .when(!stacked, |d| {
                d.child(div().flex_1().truncate().child(label))
            })
            .when(count > 0, |d| {
                d.child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .child(count.to_string()),
                )
            })
    }

    #[allow(clippy::too_many_lines)] // The column's layout tree, top to bottom.
    fn lists_panel(&self, stacked: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let kind = convert::tab_kind(self.tab);
        let heading = |text: SharedString, first: bool| {
            div()
                .when(stacked, gpui::Styled::hidden)
                .px(theme.spacing.md)
                .pt(if first { px(0.0) } else { theme.spacing.lg })
                .pb(theme.spacing.sm)
                .text_size(theme.text.small)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.text_muted)
                .child(text)
        };
        let status_rows: Vec<_> = STATUS_LISTS
            .into_iter()
            .map(|s| {
                let sel = ListSel::Status(s);
                let n = library::count(&self.items, &sel);
                self.list_row(
                    format!("list-{}", convert::to_domain_status(s).as_str()).into(),
                    status_label(s, self.tab, cx),
                    n,
                    sel,
                    Some(theme.colors.status.of(s)),
                    stacked,
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let names = self
            .services
            .read(cx)
            .remote()
            .custom_lists
            .get(&kind)
            .cloned()
            .unwrap_or_default();
        let labels = super::lists::list_labels(&names, cx);
        let custom_rows: Vec<_> = names
            .iter()
            .zip(labels)
            .enumerate()
            .map(|(i, (name, label))| {
                let sel = ListSel::Custom(name.clone());
                let n = library::count(&self.items, &sel);
                self.list_row(
                    format!("list-custom-{i}").into(),
                    label,
                    n,
                    sel,
                    Some(swatch(i)),
                    stacked,
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let signed_in = matches!(
            self.services.read(cx).status().session,
            SessionState::SignedIn { .. }
        );
        div()
            .id("library-lists")
            .debug_selector(|| "library-lists".into())
            .flex_none()
            .pr(super::scrollbar::LANE)
            .flex()
            .gap(px(2.0))
            // Many lists in a short window: the column scrolls on its
            // own, and the wrapped rows above the grid stop at three
            // lines and scroll, so the grid keeps its room.
            .when(stacked, |d| {
                d.w_full()
                    .flex_row()
                    .flex_wrap()
                    .max_h(px(40.0 * 3.0 + 2.0 * 2.0))
                    .overflow_y_scroll()
                    .track_scroll(self.lists_scroll.handle())
            })
            .when(!stacked, |d| {
                d.w(theme.layout.lists)
                    .h_full()
                    .min_h_0()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(self.lists_scroll.handle())
            })
            .child(heading(cx.t("lists-status"), true))
            .children(status_rows)
            .when(signed_in || !names.is_empty(), |d| {
                d.child(heading(cx.t("lists-mine"), false))
                    .children(custom_rows)
            })
            .when(signed_in, |d| {
                d.child(
                    div()
                        .id("list-new")
                        .debug_selector(|| "list-new".into())
                        .mt(theme.spacing.sm)
                        .min_h(px(40.0))
                        .px(theme.spacing.md)
                        .flex()
                        .items_center()
                        .rounded(px(8.0))
                        .border_1()
                        .border_dashed()
                        .border_color(c.border_strong)
                        .text_color(c.accent)
                        .text_size(theme.text.body)
                        .hover(move |s| s.bg(c.surface).border_color(c.accent))
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(OpenListDialog::Create(kind));
                        }))
                        .child(cx.t("lists-new")),
                )
            })
    }
}

impl Render for LibraryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        // Laid out in the width the screen really has: the window less the
        // sidebar and any docked reader.
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.page(size.width, window, cx))
        })
    }
}

impl LibraryView {
    #[allow(clippy::too_many_lines)] // The screen's layout tree, top to bottom.
    fn page(&mut self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let cb = ContentBox::in_window(area, window, &theme);
        // Too narrow for the list column beside a card (a docked reader,
        // a small window): the lists wrap in a row above the grid.
        let stacked = stacks(cb.width, &theme);
        // Less the bar's lane: the last column stays clear of it.
        let grid_w = if stacked {
            cb.width
        } else {
            cb.width - theme.layout.lists - theme.spacing.xl
        } - super::scrollbar::LANE;
        let grid = Grid::covers(grid_w, theme.layout.card_min, &theme);
        let (cols, card) = (grid.cols, grid.card);
        // Each row keeps the gap above its cards, so a card lifted under
        // the pointer has room and the first row is not cut.
        let row_h = CoverCard::height(card, true, &theme) + theme.layout.grid_gap_y;
        let shown = Rc::clone(&self.shown);
        let count = shown.len();
        let rows = grid.rows(count);
        self.focus.follow(cols, &self.grid, window);
        // After this frame, so the cards on screen ask first.
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = view.update(cx, LibraryView::prefetch_covers);
        });

        let list_name = match self.list() {
            ListSel::Status(s) => status_label(s, self.tab, cx),
            ListSel::Custom(n) => self.custom_label(&n, cx),
        };
        let mut args = FluentArgs::new();
        args.set("count", count);
        let works = cx.t_args("library-works", &args);

        let chips: Vec<_> = Filter::ALL
            .into_iter()
            .map(|f| {
                let (id, label) = match f {
                    Filter::All => ("chip-all", "filter-all"),
                    Filter::OnDisk => ("chip-on-disk", "filter-on-disk"),
                    Filter::TrackerOnly => ("chip-tracker-only", "filter-tracker-only"),
                };
                chip(
                    id,
                    cx.t(label),
                    self.filter == f,
                    cx,
                    cx.listener(move |this, _, _, cx| this.set_filter(f, cx)),
                )
                .into_any_element()
            })
            .collect();

        let grid = uniform_list(
            "library-grid",
            rows,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let theme = Theme::get(cx).clone();
                range
                    .map(|row| {
                        let cards: Vec<_> = shown
                            .iter()
                            .enumerate()
                            .skip(row * cols)
                            .take(cols)
                            .map(|(ix, at)| {
                                let focus = this.focus.handle(ix, cx);
                                this.card(ix, &this.items[*at], card, focus, cx)
                            })
                            .collect();
                        div()
                            .h(row_h)
                            .pt(LIFT_ROOM)
                            .flex()
                            .gap(theme.layout.grid_gap_x)
                            .children(cards)
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.grid)
        .size_full();

        let tab_pick = cx.entity().downgrade();
        let page = div()
            .w(cb.width)
            .h_full()
            .flex()
            .flex_col()
            .pt(theme.layout.page_top)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(headline(cx.t("library-title"), cx))
                    .child(media_switch(self.tab, cx, move |tab, cx| {
                        let _ = tab_pick.update(cx, |this, cx| this.set_tab(tab, cx));
                    }))
                    .child(div().flex_1())
                    .when(self.services.read(cx).scanning(), |d| {
                        d.child(muted(cx.t("library-scanning"), cx))
                    }),
            )
            .child(
                div()
                    .mt(px(22.0))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(stacked, gpui::Styled::flex_col)
                    .gap(if stacked {
                        theme.spacing.md
                    } else {
                        theme.spacing.xl
                    })
                    .child(super::scrollbar::scrollbar(
                        "library-lists",
                        self.lists_scroll.handle(),
                        smooth_scroll(&self.lists_scroll, self.lists_panel(stacked, cx)),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(theme.spacing.lg)
                            .child(
                                // Wraps: in a narrow grid the chips go
                                // under the list's name.
                                div()
                                    .debug_selector(|| "library-list-header".into())
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(theme.spacing.sm)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(160.0))
                                            .flex()
                                            .items_baseline()
                                            .gap(theme.spacing.sm)
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(21.0))
                                                    .font_weight(FontWeight::EXTRA_BOLD)
                                                    .child(list_name),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(15.0))
                                                    .text_color(c.text_muted)
                                                    .child(works),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap(theme.spacing.sm)
                                            .children(chips),
                                    ),
                            )
                            .child(if count == 0 {
                                self.empty_state(cx)
                            } else {
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .on_key_down(cx.listener(
                                        move |this, e: &gpui::KeyDownEvent, window, cx| {
                                            if this
                                                .focus
                                                .key_down(e, cols, count, &this.grid, window, cx)
                                            {
                                                cx.stop_propagation();
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .child(super::scrollbar::scrollbar(
                                        "library-grid",
                                        self.smooth.handle(),
                                        smooth_scroll(&self.smooth, grid),
                                    ))
                                    .into_any_element()
                            }),
                    ),
            );
        div()
            .size_full()
            .px(cb.pad)
            .flex()
            .justify_center()
            .child(page)
            .into_any_element()
    }

    /// What the grid says when the list is empty: centred in the grid's
    /// room, with why it may be empty when that is known.
    fn empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let s = self.services.read(cx);
        let signed_in = matches!(s.status().session, SessionState::SignedIn { .. });
        // One line: why the list is empty when there is a reason to say.
        let line = if s.scanning() {
            "library-empty-scanning"
        } else if self.filter == Filter::OnDisk {
            "library-empty-on-disk"
        } else if !signed_in {
            "library-empty-signed-out"
        } else {
            "library-empty"
        };
        div()
            .debug_selector(|| "library-empty".into())
            .flex_1()
            .min_h(px(160.0))
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme.text.title)
            .font_weight(theme.weights.strong)
            .child(cx.t(line))
            .into_any_element()
    }

    fn card(
        &self,
        ix: usize,
        item: &Item,
        width: Pixels,
        focus: gpui::FocusHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = Theme::get(cx).radii.md;
        let route = Route::Work(item.key);
        let art = cover::item_cover(item, &self.images, true, radius, cx);
        // A custom list mixes statuses: each card says its own.
        let status = matches!(self.list(), ListSel::Custom(_)).then_some(item.status);
        CoverCard::new(
            ("card", ix),
            format!("card-{ix}"),
            width,
            art,
            item.title.clone().into(),
        )
        .meta(card_meta(item, cx))
        .progress(card_progress(item))
        .status(status, item.tab)
        .focus(focus)
        .render(cx)
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
        .into_any_element()
    }
}

/// Whether a library `width` wide stacks its list column above the grid:
/// it does when the column, the gap and one card do not fit side by side.
fn stacks(width: Pixels, theme: &Theme) -> bool {
    width < theme.layout.lists + theme.spacing.xl + theme.layout.card_min
}

/// Room above a row of cards for a card lifted under the pointer.
const LIFT_ROOM: Pixels = px(6.0);

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use gpui::{AppContext as _, TestAppContext};
    use tracker::{MediaKind as RKind, fake};

    use super::*;
    use crate::{
        i18n::I18n,
        prefs::Prefs,
        services::{model::RemoteSnapshot, worker::Event},
        settings::SettingsStore,
    };

    pub(crate) fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.set_global(I18n::new("en"));
            cx.set_global(Theme::shelf_dark("sans-serif".into()));
            cx.bind_keys(crate::shell::key_bindings());
        });
    }

    fn remote() -> RemoteSnapshot {
        let mut shelf = fake::entry(RKind::Manga, 20, "Glass Orchard", ListStatus::Current, 7);
        shelf.custom_lists = vec!["Weekend reads".into()];
        RemoteSnapshot {
            entries: vec![
                fake::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 3),
                fake::entry(RKind::Anime, 2, "Quiet Station", ListStatus::Planning, 0),
                shelf,
            ],
            custom_lists: [(RKind::Manga, vec!["Weekend reads".into()])].into(),
            owner: None,
            title_language: None,
        }
    }

    #[gpui::test]
    fn the_library_opens_on_anime_and_filters_by_list_and_chip(cx: &mut TestAppContext) {
        init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        cx.run_until_parked();
        let titles = |v: &LibraryView| {
            v.visible()
                .iter()
                .map(|i| i.title.clone())
                .collect::<Vec<_>>()
        };
        view.read_with(cx, |v, _| {
            assert_eq!(v.tab(), MediaKind::Anime);
            assert_eq!(titles(v), ["Kite Season"]);
        });

        // Clicking the "On disk" chip hides everything: nothing is local.
        let chip = cx.debug_bounds("chip-on-disk").expect("the chip is drawn");
        cx.simulate_click(chip.center(), gpui::Modifiers::none());
        view.read_with(cx, |v, _| {
            assert_eq!(v.filter(), Filter::OnDisk);
            assert_eq!(v.visible().len(), 0);
        });

        view.update(cx, |v, cx| {
            v.set_filter(Filter::All, cx);
            v.select_list(
                MediaKind::Manga,
                ListSel::Custom("Weekend reads".into()),
                cx,
            );
        });
        view.read_with(cx, |v, cx| {
            assert_eq!(titles(v), ["Glass Orchard"]);
            assert_eq!(v.back_label(cx), "Library · Weekend reads");
        });
    }

    #[gpui::test]
    fn the_arrows_reach_cards_not_drawn_yet(cx: &mut TestAppContext) {
        init(cx);
        let snap = RemoteSnapshot {
            entries: (1..=60)
                .map(|n| {
                    fake::entry(
                        RKind::Anime,
                        n,
                        &format!("Work {n}"),
                        ListStatus::Current,
                        1,
                    )
                })
                .collect(),
            custom_lists: std::collections::BTreeMap::default(),
            owner: None,
            title_language: None,
        };
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        cx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("card-59").is_none(),
            "the last card starts out of view"
        );
        let first = cx.debug_bounds("card-0").expect("the first card is drawn");
        cx.simulate_click(first.center(), gpui::Modifiers::none());
        let focused = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| view.read(cx).focus.focused(window))
        };
        assert_eq!(focused(cx), Some(0));
        cx.simulate_keystrokes("end");
        assert_eq!(focused(cx), Some(59));
        assert!(
            cx.debug_bounds("card-59").is_some(),
            "the list scrolled to it"
        );
        cx.simulate_keystrokes("home right down");
        let at = focused(cx).expect("a card has focus");
        assert!(at > 1, "down moved a row: {at}");
        let selector: &'static str = format!("card-{at}").leak();
        assert!(cx.debug_bounds(selector).is_some());
        // Focus that comes another way, as by Tab or a click on a card cut
        // by the edge of the list, brings the card into view as well.
        assert!(cx.debug_bounds("card-40").is_none());
        cx.update(|window, cx| {
            let h = view.update(cx, |v, cx| v.focus.handle(40, cx));
            window.focus(&h, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("card-40").is_some(),
            "the focused card scrolled in"
        );
    }

    #[gpui::test]
    fn beside_the_dock_at_the_minimum_window_the_lists_stack(cx: &mut TestAppContext) {
        use crate::ui::layout::testing::{Beside, docked};
        init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (left, right) = docked(880.0);
        let (_, cx) = cx.add_window_view(|_, cx| Beside {
            left,
            right,
            screen: cx
                .new(|cx| LibraryView::new(services.clone(), images.clone(), cx))
                .into(),
        });
        cx.simulate_resize(gpui::size(px(880.0), px(700.0)));
        cx.run_until_parked();
        let area = (left, px(880.0) - right);
        let card = cx.debug_bounds("card-0").expect("a card is drawn");
        let list = cx
            .debug_bounds("list-current")
            .expect("the lists are drawn");
        assert!(
            card.left() >= area.0 && card.right() <= area.1,
            "{card:?} {area:?}"
        );
        assert!(card.size.width >= px(150.0), "{card:?}");
        assert!(list.bottom() <= card.top(), "the lists sit above the grid");
        assert!(list.right() <= area.1, "{list:?}");
    }

    #[gpui::test]
    fn custom_list_names_are_shown_without_hidden_characters(cx: &mut TestAppContext) {
        init(cx);
        // Made on the tracker's site, so never checked by Nimbus.
        let raw = "\u{202e}Weekend\u{200b} reads\u{3164}";
        let mut snap = remote();
        snap.entries[2].custom_lists = vec![raw.into()];
        snap.custom_lists = [(RKind::Manga, vec![raw.into()])].into();
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        view.update(cx, |v, cx| {
            v.select_list(MediaKind::Manga, ListSel::Custom(raw.into()), cx);
        });
        view.read_with(cx, |v, cx| {
            // The list is still found by its name as the tracker has it.
            assert_eq!(v.visible().len(), 1);
            assert_eq!(v.back_label(cx), "Library · Weekend reads");
        });
    }

    #[gpui::test]
    fn the_sidebar_tells_apart_lists_that_look_the_same(cx: &mut TestAppContext) {
        init(cx);
        let names: Vec<String> = ["Weekend reads", "Weekend\u{200b} reads", "\u{3164}"]
            .map(str::to_owned)
            .into();
        let mut snap = remote();
        snap.entries[2].custom_lists = vec![names[1].clone()];
        snap.custom_lists = [(RKind::Manga, names.clone())].into();
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        view.update(cx, |v, cx| {
            v.select_list(MediaKind::Manga, ListSel::Custom(names[1].clone()), cx);
        });
        view.read_with(cx, |v, cx| {
            // The raw name still finds the list's works.
            assert_eq!(v.visible().len(), 1);
            assert_eq!(v.back_label(cx), "Library · Weekend reads (2)");
        });
        view.update(cx, |v, cx| {
            v.select_list(MediaKind::Manga, ListSel::Custom(names[2].clone()), cx);
        });
        view.read_with(cx, |v, cx| {
            assert_eq!(v.visible().len(), 0);
            assert_eq!(v.back_label(cx), "Library · Untitled list");
        });
    }

    #[gpui::test]
    fn frames_draw_the_grid_without_selecting_again(cx: &mut TestAppContext) {
        use crate::services::library::calls;
        init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        cx.run_until_parked();
        let before = calls::get().select;
        for _ in 0..3 {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        }
        assert_eq!(calls::get().select, before, "no selection per frame");
        // A filter change selects again, once.
        view.update(cx, |v, cx| v.set_filter(Filter::OnDisk, cx));
        assert_eq!(calls::get().select, before + 1);
        view.read_with(cx, |v, _| assert_eq!(v.visible().len(), 0));
    }

    #[gpui::test]
    fn new_snapshots_redraw_the_grid(cx: &mut TestAppContext) {
        init(cx);
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        view.read_with(cx, |v, _| assert_eq!(v.visible().len(), 0));
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        view.read_with(cx, |v, _| assert_eq!(v.visible().len(), 1));
    }

    #[gpui::test]
    fn tracker_only_works_show_their_list_cover(cx: &mut TestAppContext) {
        use crate::ui::cover::testing::{Recorder, url, with_art};
        init(cx);
        let recorder = Recorder::install(cx);
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![with_art(fake::entry(
                RKind::Anime,
                1,
                "Kite Season",
                ListStatus::Current,
                3,
            ))],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (_view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        cx.run_until_parked();
        assert!(recorder.asked(&url("list-cover/1.png")));
    }

    /// Every cover's resized copy is on disk and current; nothing is
    /// ever downloaded.
    struct Shelf {
        thumbs: crate::images::thumbs::ThumbStore,
        downloads: std::sync::atomic::AtomicUsize,
    }

    impl crate::services::covers::CoverFetch for Shelf {
        fn fetch(&self, _: &tracker::ImageUrl) -> Result<Vec<u8>, String> {
            self.downloads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("offline".into())
        }

        fn version(
            &self,
            _: &tracker::ImageUrl,
            _: u64,
        ) -> Option<crate::services::covers::Version> {
            Some(crate::services::covers::Version {
                version: "v1".into(),
                stale: false,
            })
        }

        fn thumbs(&self) -> Option<&crate::images::thumbs::ThumbStore> {
            Some(&self.thumbs)
        }
    }

    #[gpui::test]
    fn the_library_loads_the_covers_below_the_fold_ahead(cx: &mut TestAppContext) {
        use crate::ui::cover::testing::{url, with_art};
        init(cx);
        let dir = tempfile::tempdir().unwrap();
        let shelf = Arc::new(Shelf {
            thumbs: crate::images::thumbs::ThumbStore::open(dir.path(), u64::MAX).unwrap(),
            downloads: std::sync::atomic::AtomicUsize::new(0),
        });
        let fetch: Arc<dyn crate::services::covers::CoverFetch> = shelf.clone();
        cx.update(|cx| cx.set_global(crate::services::covers::Covers::with(fetch)));
        let mut snap = many(60);
        snap.entries = snap.entries.into_iter().map(with_art).collect();
        let images = cx.new(|_| ImageCache::new(64 * 1024 * 1024));
        let key = |id: u64, cx: &mut TestAppContext| {
            images.read_with(cx, |images, _| {
                cover::remote_key(&url(&format!("list-cover/{id}.png")), Kind::Cover, images)
            })
        };
        let picture = image::RgbaImage::from_pixel(4, 6, image::Rgba([200, 40, 40, 255]));
        for id in 1..=60 {
            shelf.thumbs.put(&key(id, cx), "v1", &picture).unwrap();
        }
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        let (view, cx) =
            cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images.clone(), cx));
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        cx.run_until_parked();

        // The window shows a few rows; every cover is held all the same,
        // under the key the cards ask with, and none was downloaded.
        let last = cx
            .debug_bounds("card-59")
            .is_none_or(|b| b.top() > px(800.0));
        assert!(last, "the last card is below the fold");
        for id in 1..=60 {
            let key = key(id, cx);
            images.update(cx, |images, cx| {
                assert!(
                    matches!(
                        images.request(key, || unreachable!("held"), cx),
                        crate::images::ImageState::Ready(_)
                    ),
                    "cover {id}"
                );
            });
        }
        assert_eq!(shelf.downloads.load(std::sync::atomic::Ordering::SeqCst), 0);
        // Its placeholder has its colour, as the app sets it up.
        let tones = Arc::clone(&shelf);
        let first = key(1, cx);
        images.update(cx, |images, _| {
            images.set_tones(Arc::new(move |key| tones.thumbs.tone(key)));
            let tone = images.placeholder_color(&first).expect("a colour");
            let rgba = tone.to_rgb();
            assert!(rgba.r > 0.7 && rgba.g < 0.3, "{rgba:?}");
        });

        // Drawing again, or the same list sent again, asks for nothing
        // more.
        let epoch = images.read_with(cx, |images, _| images.prefetch_epoch());
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(
            images.read_with(cx, |images, _| images.prefetch_epoch()),
            epoch
        );
        let again = services.read_with(cx, |s, _| s.remote().clone());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(again)), cx));
        cx.run_until_parked();
        assert_eq!(
            images.read_with(cx, |images, _| images.prefetch_epoch()),
            epoch
        );
    }

    fn sel(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    /// The library beside the sidebar of a window `w` x `h`, drawn.
    fn beside_sidebar(
        snap: RemoteSnapshot,
        w: f32,
        h: f32,
        cx: &mut TestAppContext,
    ) -> (
        gpui::Pixels,
        Entity<LibraryView>,
        &mut gpui::VisualTestContext,
    ) {
        use crate::ui::layout::testing::Beside;
        init(cx);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let theme = Theme::shelf_dark("sans-serif".into());
        let left = crate::ui::sidebar::width_at(px(w), &theme);
        let view = cx.new(|cx| LibraryView::new(services.clone(), images.clone(), cx));
        let screen = view.clone();
        let (_, cx) = cx.add_window_view(|_, _| Beside {
            left,
            right: px(0.0),
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(w), px(h)));
        cx.run_until_parked();
        (left, view, cx)
    }

    fn many(n: u64) -> RemoteSnapshot {
        RemoteSnapshot {
            entries: (1..=n)
                .map(|id| {
                    fake::entry(
                        RKind::Anime,
                        id,
                        &format!("Work {id}"),
                        ListStatus::Current,
                        1,
                    )
                })
                .collect(),
            ..RemoteSnapshot::default()
        }
    }

    #[gpui::test]
    fn on_a_wide_window_the_library_sits_in_the_centred_box(cx: &mut TestAppContext) {
        let (left, _view, cx) = beside_sidebar(many(30), 2560.0, 1440.0, cx);
        let lists = cx.debug_bounds("library-lists").unwrap();
        let header = cx.debug_bounds("library-list-header").unwrap();
        let area = (left, px(2560.0));
        let content_l = lists.left();
        let content_r = header.right();
        assert!(
            (content_r - content_l - px(1500.0)).abs() < px(0.5),
            "{lists:?} {header:?}"
        );
        let (l, r) = (content_l - area.0, area.1 - content_r);
        assert!((l - r).abs() <= px(1.0), "symmetric margins: {l:?} {r:?}");
        // The grid stays inside the box too.
        for ix in 0..8 {
            if let Some(card) = cx.debug_bounds(sel(format!("card-{ix}"))) {
                assert!(card.right() <= content_r + px(0.5), "{card:?}");
            }
        }
    }

    /// The rightmost card of the grid's first row, at a window `w` × `h`
    /// with a bar, opens from a press on its very right edge: it stays
    /// clear of the bar's strip.
    fn last_column_opens_at_its_edge(w: f32, h: f32, cx: &mut TestAppContext) {
        let (_, view, cx) = beside_sidebar(many(60), w, h, cx);
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = std::rc::Rc::clone(&opened);
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, _: &Navigate, _| count.set(count.get() + 1))
                .detach();
        });
        let track = cx
            .debug_bounds("library-grid-scrollbar")
            .expect("the grid has a bar");
        let last = (0..12)
            .filter_map(|ix| cx.debug_bounds(sel(format!("card-{ix}"))))
            .max_by(|a, b| a.right().partial_cmp(&b.right()).unwrap())
            .expect("cards");
        let strip = track.center().x - px(crate::ui::scrollbar::HIT_W / 2.0);
        assert!(
            last.right() <= strip,
            "{last:?} clear of the strip at {strip:?}"
        );
        // Its cover's top, in view: the card runs below the window.
        let edge = gpui::point(last.right() - px(1.0), last.top() + px(40.0));
        cx.simulate_click(edge, gpui::Modifiers::none());
        assert_eq!(opened.get(), 1, "the card opened");
    }

    #[gpui::test]
    fn the_last_column_opens_at_its_edge_at_1000_by_700(cx: &mut TestAppContext) {
        last_column_opens_at_its_edge(1000.0, 700.0, cx);
    }

    #[gpui::test]
    fn the_last_column_opens_at_its_edge_at_the_minimum_window(cx: &mut TestAppContext) {
        last_column_opens_at_its_edge(880.0, 600.0, cx);
    }

    #[gpui::test]
    fn at_the_minimum_window_nothing_overflows(cx: &mut TestAppContext) {
        let mut snap = many(12);
        let names: Vec<String> = (1..=20).map(|n| format!("List number {n}")).collect();
        snap.custom_lists = [(RKind::Anime, names)].into();
        let (_, view, cx) = beside_sidebar(snap, 880.0, 600.0, cx);
        for part in [
            "library-lists",
            "library-list-header",
            "chip-tracker-only",
            "card-0",
        ] {
            let b = cx
                .debug_bounds(part)
                .unwrap_or_else(|| panic!("{part} is drawn"));
            assert!(b.right() <= px(880.0), "{part}: {b:?}");
        }
        // Twenty lists do not fit 600 px: the column scrolls instead of
        // running off the bottom.
        let lists = cx.debug_bounds("library-lists").unwrap();
        assert!(lists.bottom() <= px(600.0), "{lists:?}");
        let max = view.read_with(cx, |v, _| v.lists_scroll.handle().max_offset().y);
        assert!(max > px(0.0), "the column scrolls");
    }

    fn progress_snapshot() -> RemoteSnapshot {
        let mut planned = fake::entry(RKind::Anime, 1, "Planned", ListStatus::Planning, 0);
        planned.media.episodes = Some(1);
        let mut zero = fake::entry(RKind::Anime, 2, "Not yet", ListStatus::Current, 0);
        zero.media.episodes = Some(13);
        let mut going = fake::entry(RKind::Anime, 3, "Going", ListStatus::Current, 8);
        going.media.episodes = Some(26);
        RemoteSnapshot {
            entries: vec![planned, zero, going],
            ..RemoteSnapshot::default()
        }
    }

    #[gpui::test]
    fn only_started_works_show_a_progress_bar(cx: &mut TestAppContext) {
        let (_, view, cx) = beside_sidebar(progress_snapshot(), 1600.0, 900.0, cx);
        let at = |title: &str, view: &Entity<LibraryView>, cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |v, _| {
                v.visible().iter().position(|i| i.title == title).unwrap()
            })
        };
        let zero = at("Not yet", &view, cx);
        let going = at("Going", &view, cx);
        assert!(cx.debug_bounds(sel(format!("card-{going}"))).is_some());
        assert!(
            cx.debug_bounds(sel(format!("card-{going}-bar"))).is_some(),
            "8 of 26"
        );
        assert!(cx.debug_bounds(sel(format!("card-{zero}"))).is_some());
        assert!(
            cx.debug_bounds(sel(format!("card-{zero}-bar"))).is_none(),
            "0 of 13"
        );
        view.update(cx, |v, cx| {
            v.select_list(MediaKind::Anime, ListSel::Status(ListStatus::Planning), cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("card-0").is_some());
        assert!(cx.debug_bounds("card-0-bar").is_none(), "planned");
        // And the line under the title says what the work holds.
        view.read_with(cx, |v, cx| {
            let lines: Vec<String> = v
                .visible()
                .iter()
                .map(|i| card_meta(i, cx).to_string())
                .collect();
            assert_eq!(lines, ["1 episode"]);
        });
        view.update(cx, |v, cx| {
            v.select_list(MediaKind::Anime, ListSel::Status(ListStatus::Current), cx);
        });
        view.read_with(cx, |v, cx| {
            let mut lines: Vec<String> = v
                .visible()
                .iter()
                .map(|i| card_meta(i, cx).to_string())
                .collect();
            lines.sort();
            assert_eq!(lines, ["13 episodes", "Ep. 8 of 26"]);
        });
    }

    #[gpui::test]
    fn cards_in_a_custom_list_show_their_status(cx: &mut TestAppContext) {
        let (_, view, cx) = beside_sidebar(remote(), 1600.0, 900.0, cx);
        assert!(cx.debug_bounds("card-0").is_some());
        assert!(cx.debug_bounds("card-0-status").is_none(), "a status list");
        view.update(cx, |v, cx| {
            v.select_list(
                MediaKind::Manga,
                ListSel::Custom("Weekend reads".into()),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("card-0-status").is_some(), "a custom list");
    }

    #[gpui::test]
    fn focus_stays_on_its_work_when_the_cards_change_places(cx: &mut TestAppContext) {
        let (_, view, cx) = beside_sidebar(many(6), 1600.0, 900.0, cx);
        let card = cx.debug_bounds("card-2").unwrap();
        cx.simulate_click(card.center(), gpui::Modifiers::none());
        let key = view.read_with(cx, |v, _| v.visible()[2].key);
        // The first two works leave the list: the focused one moves up.
        let mut snap = many(6);
        snap.entries.drain(..2);
        let services = view.read_with(cx, |v, _| v.services.clone());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snap)), cx));
        cx.run_until_parked();
        let (at, now) = cx.update(|window, cx| {
            let v = view.read(cx);
            let at = v.focus.focused(window).expect("still focused");
            (at, v.visible()[at].key)
        });
        assert_eq!(now, key, "the same work");
        assert_eq!(at, 0);
    }

    #[test]
    fn the_list_swatches_are_apart_by_lightness_and_read() {
        use crate::theme::{Theme, contrast, lightness};
        let c = Theme::shelf_dark("sans-serif".into()).colors;
        let all: Vec<_> = (0..SWATCHES.len()).map(swatch).collect();
        for (i, a) in all.iter().enumerate() {
            let ratio = contrast(*a, c.background);
            assert!(ratio >= 4.5, "swatch {i}: {ratio:.2}");
            for (name, accent) in [("accent", c.accent), ("accent_hover", c.accent_hover)] {
                let gap = (lightness(*a) - lightness(accent)).abs();
                assert!(gap >= 3.0, "swatch {i} vs {name}: ΔL* {gap:.1}");
            }
            for (j, b) in all.iter().enumerate().skip(i + 1) {
                let gap = (lightness(*a) - lightness(*b)).abs();
                assert!(gap >= 4.0, "swatches {i} and {j}: ΔL* {gap:.1}");
            }
        }
    }
}
