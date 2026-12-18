// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page of a work that is not in the user's lists, such as a search
//! hit: read-only, from the tracker's catalogue. Banner, cover, title,
//! format, year, counts, release status, genres and the synopsis (plain
//! text, as the tracker crate leaves it), with the same back button as
//! the work page.
//!
//! There is no "Add to list" here yet: the list editor only changes the
//! lists of works that already have an entry, and adding one is a write
//! this page should not make without its own review step.

use std::sync::Arc;

use fluent_bundle::FluentArgs;
use gpui::{
    App, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px,
};
use tracker::{
    Error, MediaDetails, MediaKind as RemoteKind, ReleaseStatus, sync::WorkKey as RemoteKey,
};

use super::{Back, cover, kind_badge, muted, primary_button};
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

    fn message(&self, failure: Failure, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx);
        div()
            .id("remote-work")
            .debug_selector(|| "remote-work".into())
            .p(theme.spacing.xl)
            .flex()
            .flex_col()
            .items_start()
            .gap(theme.spacing.lg)
            .child(self.back_button(cx))
            .child(
                div()
                    .debug_selector(move || format!("remote-work-{failure:?}"))
                    .child(muted(cx.t(failure.message()), cx)),
            )
            .when(failure == Failure::Offline, |d| {
                d.child(primary_button(
                    "remote-work-retry",
                    cx.t("remote-work-retry"),
                    cx,
                    cx.listener(|this, _, _, cx| {
                        this.load(cx);
                        cx.notify();
                    }),
                ))
            })
            .into_any_element()
    }

    fn info(d: &MediaDetails, title: String, cx: &App) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let tab = convert::remote_tab(d.card.media.kind);
        let genres = d.card.genres.clone();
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
                    .child(kind_badge(tab, cx))
                    .child(muted(Self::meta(d, cx), cx)),
            )
            .child(
                div()
                    .debug_selector(|| "remote-work-title".into())
                    .text_size(theme.text.display)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_height(gpui::relative(1.1))
                    .child({
                        let shown = title.clone();
                        div()
                            .debug_selector(move || format!("remote-work-title:{shown}"))
                            .child(title)
                    }),
            )
            .child(muted(cx.t("remote-work-not-in-lists"), cx))
            .when(!genres.is_empty(), |el| {
                el.child(div().flex().flex_wrap().gap(theme.spacing.sm).children(
                    genres.into_iter().map(|g| {
                        div()
                            .h(px(28.0))
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .rounded(px(8.0))
                            .bg(c.surface_raised)
                            .text_size(theme.text.small)
                            .child(g)
                    }),
                ))
            })
    }

    fn page(&self, d: &MediaDetails, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let language = self.services.read(cx).title_language();
        let title = d
            .card
            .media
            .title
            .preferred_in(language)
            .unwrap_or("?")
            .to_owned();
        let cover_url = covers::best(&d.card.cover);
        let banner_art = banner_art(&title, d, &self.images, cx);
        let cover_art = cover::art(
            &title,
            source(cover_url.as_ref()),
            &self.images,
            true,
            theme.radii.md,
            cx,
        );
        let side = theme.spacing.xl + px(16.0);
        let content = div()
            .id("remote-work")
            .debug_selector(|| "remote-work".into())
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
                    .child(Self::info(d, title, cx)),
            )
            .when_some(d.synopsis.clone(), |el, text| {
                el.child(
                    div()
                        .px(side)
                        .mt(px(34.0))
                        .flex()
                        .flex_col()
                        .gap(px(14.0))
                        .child(
                            div()
                                .text_size(theme.text.title)
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .child(cx.t("remote-work-synopsis")),
                        )
                        .child(
                            div()
                                .max_w(px(760.0))
                                .text_size(theme.text.body)
                                .text_color(c.text_sub)
                                .child(text),
                        ),
                )
            });
        div()
            .size_full()
            .child(smooth_scroll(&self.scroll, content))
            .into_any_element()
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
    cover::banner_wash(title, d.banner.as_ref(), &covers, images, px(0.0), cx).art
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        match &self.state {
            PageState::Ready(d) => {
                let d = d.clone();
                self.page(&d, cx)
            }
            PageState::Failed(f) => self.message(*f, cx),
            PageState::Idle | PageState::Loading => div()
                .id("remote-work")
                .debug_selector(|| "remote-work".into())
                .p(theme.spacing.xl)
                .flex()
                .flex_col()
                .items_start()
                .gap(theme.spacing.lg)
                .child(self.back_button(cx))
                .child(muted(cx.t("remote-work-loading"), cx))
                .into_any_element(),
        }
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
}
