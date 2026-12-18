// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library screen, design direction A "Shelf": the media switch
//! (anime first), the lists on the left (status lists, the user's own
//! lists, "New list"), and a cover grid with progress bars, filtered by
//! the chips. The grid is virtualised by rows, so a list of thousands
//! scrolls as smoothly as a short one.

use std::{collections::HashMap, rc::Rc};

use fluent_bundle::FluentArgs;
use gpui::{
    Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, UniformListScrollHandle,
    Window, div, prelude::FluentBuilder as _, px, rgb, uniform_list,
};
use tracker::ListStatus;

use super::{Navigate, chip, cover, headline, lists::OpenListDialog, media_switch, muted};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services, convert,
        library::{self, Filter, Item, ListSel, STATUS_LISTS},
        session::SessionState,
    },
    theme::Theme,
};

/// Swatch colours of the user's own lists, by position.
const SWATCHES: [u32; 6] = [
    0x00f2_a541,
    0x009c_c9f5,
    0x00c9_a0f0,
    0x007b_d3a8,
    0x00f2_8b82,
    0x00a0_c4ff,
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
    smooth: SmoothScrollHandle,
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
            smooth,
            #[cfg(test)]
            renders: 0,
        };
        this.rebuild(cx);
        this
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let s = self.services.read(cx);
        self.items = library::items(s.local(), s.remote(), self.tab);
        self.reselect();
    }

    fn reselect(&mut self) {
        self.shown = library::select_indices(&self.items, &self.list(), self.filter).into();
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
        self.filter = filter;
        self.reselect();
        cx.notify();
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

    fn list_row(
        &self,
        id: SharedString,
        label: SharedString,
        count: usize,
        sel: ListSel,
        swatch: Option<gpui::Rgba>,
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
            .child(div().flex_1().truncate().child(label))
            .when(count > 0, |d| {
                d.child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .child(count.to_string()),
                )
            })
    }

    fn lists_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let kind = convert::tab_kind(self.tab);
        let heading = |text: SharedString, first: bool| {
            div()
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
                    None,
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
            .w(theme.layout.lists)
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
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
                        .hover(move |s| s.bg(c.surface))
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(OpenListDialog::Create(kind));
                        }))
                        .child(cx.t("lists-new")),
                )
            })
    }

    /// Grid geometry for a window this wide: columns and card width.
    fn grid_geometry(window: &Window, theme: &Theme) -> (usize, Pixels) {
        let l = theme.layout;
        let side = theme.spacing.xl * 2.0 + px(16.0) * 2.0;
        let avail =
            (window.viewport_size().width - l.sidebar - l.lists - side - px(24.0)).max(l.card_min);
        let cols = ((avail + l.grid_gap_x) / (l.card_min + l.grid_gap_x))
            .floor()
            .max(1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = cols as usize;
        let card = (avail - l.grid_gap_x * (cols - 1.0)) / cols;
        (n, card)
    }
}

impl Render for LibraryView {
    #[allow(clippy::too_many_lines)] // The screen's layout tree, top to bottom.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (cols, card) = Self::grid_geometry(window, &theme);
        let cover_h = card * 1.5;
        let row_h = cover_h + px(92.0);
        let shown = Rc::clone(&self.shown);
        let count = shown.len();
        let rows = count.div_ceil(cols);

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
                            .map(|(ix, at)| this.card(ix, &this.items[*at], card, cover_h, cx))
                            .collect();
                        div()
                            .h(row_h)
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
        div()
            .size_full()
            .flex()
            .flex_col()
            .px(theme.spacing.xl + px(16.0))
            .pt(px(26.0))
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
                    .gap(theme.spacing.xl)
                    .child(self.lists_panel(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(theme.spacing.lg)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(theme.spacing.sm)
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .items_baseline()
                                            .gap(theme.spacing.sm)
                                            .child(
                                                div()
                                                    .text_size(px(21.0))
                                                    .font_weight(FontWeight::EXTRA_BOLD)
                                                    .child(list_name),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(15.0))
                                                    .text_color(c.text_muted)
                                                    .child(works),
                                            ),
                                    )
                                    .children(chips),
                            )
                            .child(if count == 0 {
                                div()
                                    .pt(theme.spacing.lg)
                                    .child(muted(cx.t("library-empty"), cx))
                                    .into_any_element()
                            } else {
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .child(smooth_scroll(&self.smooth, grid))
                                    .into_any_element()
                            }),
                    ),
            )
    }
}

impl LibraryView {
    fn card(
        &self,
        ix: usize,
        item: &Item,
        width: Pixels,
        cover_h: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let route = Route::Work(item.key);
        let art = cover::item_cover(item, &self.images, true, cx);
        #[allow(clippy::cast_precision_loss)]
        let fraction = item
            .total
            .filter(|t| *t > 0)
            .map(|t| (item.progress as f32 / t as f32).clamp(0.0, 1.0));
        let meta = progress_line(item, cx);
        div()
            .id(("card", ix))
            .debug_selector(|| format!("card-{ix}"))
            .w(width)
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
            .child(
                div()
                    .relative()
                    .w(width)
                    .h(cover_h)
                    .rounded(theme.radii.md)
                    .overflow_hidden()
                    .bg(c.placeholder)
                    .child(art)
                    .when_some(fraction, |d, f| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(4.0))
                                .bg(gpui::rgba(0x0000_0073))
                                .child(div().h_full().w(gpui::relative(f)).bg(c.accent)),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(theme.text.body)
                    .font_weight(FontWeight::MEDIUM)
                    .line_clamp(2)
                    .child(item.title.clone()),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(meta),
            )
            .into_any_element()
    }
}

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
    fn custom_list_names_are_shown_without_hidden_characters(cx: &mut TestAppContext) {
        init(cx);
        // Made on the tracker's site, so never checked by Teno.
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
}
