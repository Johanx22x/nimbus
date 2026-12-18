// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page of a work that is not in the user's lists, such as a search
//! hit: read-only, from the tracker's catalogue. Banner, cover, title,
//! format, year, counts, release status, genres and the synopsis (plain
//! text, as the tracker crate leaves it), with the same back button as
//! the work page. The header is the work page's ([`work_header`]); under
//! it, the sections go in a main column, with room for a side panel.
//!
//! There is no "Add to list" here yet: the list editor only changes the
//! lists of works that already have an entry, and adding one is a write
//! this page should not make without its own review step.

use std::sync::Arc;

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
    Back, cover, kind_badge,
    layout::{self, ContentBox, page_row},
    muted, primary_button,
    work_header::{self, Header},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{Changed, Services, catalog::ReadTag, convert, covers},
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
    fn of(e: &Error) -> Self {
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
}

impl EventEmitter<Back> for RemoteWorkView {}

impl RemoteWorkView {
    /// A page with nothing open.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // A sign-in, sign-out or another account may change what the page
        // may show: read it again under the new session.
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Status && this.key.is_some() && this.stale(cx) {
                this.load(cx);
                cx.notify();
            }
            // New lists may come with another title language.
            if *changed == Changed::Library {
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
        }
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
        if self.key != Some(key) || !loaded || self.stale(cx) {
            self.key = Some(key);
            self.load(cx);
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

    /// The line under the title: format-free counts, year and status.
    fn meta(d: &MediaDetails, cx: &gpui::App) -> SharedString {
        let m = &d.card.media;
        let mut parts: Vec<String> = Vec::new();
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
        parts.extend(m.start_year.map(|y| y.to_string()));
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

    /// The header's details: kind and counts, the title, whether it is in
    /// the lists, and the genres.
    fn info(d: &MediaDetails, title: String, header: Header, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let tab = convert::remote_tab(d.card.media.kind);
        let genres = d.card.genres.clone();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::kind_line(
                kind_badge(tab, cx),
                Self::meta(d, cx),
                cx,
            ))
            .child({
                // The title as drawn, for the title-language tests.
                let shown = title.clone();
                div()
                    .debug_selector(move || format!("remote-work-title:{shown}"))
                    .child(
                        work_header::title(title.into(), header.title, cx)
                            .debug_selector(|| "remote-work-title".into()),
                    )
            })
            .child(
                div().flex().child(
                    div()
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
                        .child(cx.t("remote-work-not-in-lists")),
                ),
            )
            .when(!genres.is_empty(), |el| {
                el.child(div().flex().flex_wrap().gap(theme.spacing.sm).children(
                    genres.into_iter().map(|g| {
                        div()
                            .h(px(28.0))
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .rounded(theme.radii.chip)
                            .bg(c.surface_raised)
                            .text_size(theme.text.small)
                            .child(g)
                    }),
                ))
            })
            .into_any_element()
    }

    /// The synopsis section, when the tracker has one.
    fn synopsis(d: &MediaDetails, cx: &App) -> Option<AnyElement> {
        let theme = Theme::get(cx);
        let text = d.synopsis.clone()?;
        Some(
            div()
                .debug_selector(|| "remote-work-synopsis".into())
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(work_header::section_heading(
                    cx.t("remote-work-synopsis"),
                    cx,
                ))
                .child(
                    div()
                        .debug_selector(|| "remote-work-synopsis-text".into())
                        .max_w(px(SYNOPSIS_MAX))
                        .text_size(theme.text.body)
                        .line_height(gpui::relative(theme.line.base))
                        .text_color(theme.colors.text_sub)
                        .child(text),
                )
                .into_any_element(),
        )
    }

    /// The page for `d` in `cb`.
    fn ready(&self, cb: ContentBox, d: &MediaDetails, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let header = Header::at(cb.width, &theme);
        let language = self.services.read(cx).title_language();
        let title = d
            .card
            .media
            .title
            .preferred_in(language)
            .unwrap_or("?")
            .to_owned();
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
        let info = Self::info(d, title, header, cx);
        // Each section is its own function; more join them here.
        let main: Vec<AnyElement> = [Self::synopsis(d, cx)].into_iter().flatten().collect();
        self.frame(
            cb,
            Top {
                banner,
                cover: cover_art,
                info,
            },
            main,
            None,
            cx,
        )
    }

    /// The page laid out in `area`, the width the screen really has.
    fn page(&mut self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        match &self.state {
            PageState::Ready(d) => {
                let d = d.clone();
                self.ready(cb, &d, cx)
            }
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
}

/// The side panel's width, when the page has one beside its sections.
const SIDE_PANEL: f32 = 260.0;

/// The narrowest page box that keeps the side panel beside the sections.
const SIDE_BESIDE_FROM: f32 = 900.0;

/// Widest a synopsis runs (`max-width: 680px`).
const SYNOPSIS_MAX: f32 = 680.0;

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
fn banner_art<V: 'static>(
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
fn release_label(status: ReleaseStatus) -> &'static str {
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
