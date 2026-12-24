// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every place that shows a tracker title shows it in the account's
//! language, and redraws when that changes. Screens are cached views: one
//! that is not told keeps the titles of the order before.

use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use gpui::{AppContext, Entity, IntoElement, Render, TestAppContext, VisualTestContext};
use tracker::{ListEntry, ListStatus, MediaKind as RKind, TitleLanguage, fake};

use crate::{
    images::ImageCache,
    nav::WorkKey,
    services::{
        Services,
        catalog::{Catalog, inline_runner, tests::session},
        fake_catalog::{self, CatalogFake},
        model::RemoteSnapshot,
        search::FixedSearch,
        session::SharedSession,
        upstream::Upstream,
        worker::Event,
    },
    ui::{
        discover::DiscoverView, home::HomeView, library::LibraryView, palette::Palette,
        remote_work::RemoteWorkView, schedule::ScheduleView, work::WorkView,
    },
};

const ROMAJI: &str = "Rantan Atorasu";
const ENGLISH: &str = "Lantern Atlas";
const NATIVE: &str = "ランタン";

struct Blank;

impl Render for Blank {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        gpui::Empty
    }
}

fn entry() -> ListEntry {
    let mut e = fake::entry(RKind::Anime, 1, ROMAJI, ListStatus::Current, 3);
    e.media.title.english = Some(ENGLISH.into());
    e.media.title.native = Some(NATIVE.into());
    e
}

fn lists() -> Event {
    Event::Remote(Arc::new(RemoteSnapshot {
        entries: vec![entry()],
        ..RemoteSnapshot::default()
    }))
}

/// A catalogue with the same work as [`entry`], airing once.
fn catalogue() -> Arc<CatalogFake> {
    let fake = fake_catalog::shared();
    fake.put_work(RKind::Anime, 1, ROMAJI, false);
    fake.edit_card(1, |c| {
        c.media.title.english = Some(ENGLISH.into());
        c.media.title.native = Some(NATIVE.into());
    });
    fake.put_airing(1, 4, 1_900_000_100);
    fake
}

/// Signs the shared session in as an account preferring `language`.
fn sign_in(shared: &SharedSession, language: Option<TitleLanguage>) {
    let mut s = session(None);
    s.viewer.title_language = language;
    shared.set(Some(s));
}

/// Services over `shared`, with the lists of [`entry`] and a catalogue.
fn services(shared: &SharedSession, cx: &mut TestAppContext) -> Entity<Services> {
    services_over(shared, catalogue(), cx)
}

/// [`services`] over the catalogue `fake`.
fn services_over(
    shared: &SharedSession,
    fake: Arc<CatalogFake>,
    cx: &mut TestAppContext,
) -> Entity<Services> {
    crate::ui::library::tests::init(cx);
    cx.update(|cx| {
        cx.set_global(Upstream {
            search: Arc::new(FixedSearch::new(Vec::new())),
            ..Upstream::default()
        });
    });
    let catalog = Arc::new(Catalog::new(
        fake,
        shared.clone(),
        inline_runner(),
        Arc::new(|| {}),
    ));
    let s = shared.clone();
    let services = cx.new(|_| {
        let mut services = Services::detached();
        services.share_session(s);
        services.set_catalog(catalog);
        services
    });
    services.update(cx, |s, cx| s.apply(lists(), cx));
    services
}

/// The session changed; any worker event tells the services.
fn tell(services: &Entity<Services>, cx: &mut VisualTestContext) {
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    cx.run_until_parked();
}

/// Which of the three titles `selector` (followed by `:` and the title)
/// is drawn with.
fn drawn(selector: &str, cx: &mut VisualTestContext) -> Option<&'static str> {
    [ROMAJI, ENGLISH, NATIVE].into_iter().find(|t| {
        // The test context looks selectors up by `'static` name.
        let name: &'static str = String::leak(format!("{selector}:{t}"));
        cx.debug_bounds(name).is_some()
    })
}

/// Counts the times `view` notifies, which is when its cached view
/// draws again.
fn notifies<V: 'static>(view: &Entity<V>, cx: &mut VisualTestContext) -> Rc<Cell<usize>> {
    let n = Rc::new(Cell::new(0));
    let seen = Rc::clone(&n);
    cx.update(|_, cx| {
        cx.observe(view, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    n
}

#[gpui::test]
fn every_screen_with_titles_redraws_when_the_language_changes(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::English));
    let services = services(&shared, cx);
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let (_, cx) = cx.add_window_view(|_, _| Blank);
    let s = services.clone();
    let i = images.clone();
    let (library, home, schedule, discover, work, remote_work, palette) =
        cx.update(|window, cx| {
            (
                cx.new(|cx| LibraryView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| HomeView::new(s.clone(), i.clone(), window, cx)),
                cx.new(|cx| ScheduleView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| DiscoverView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| WorkView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| RemoteWorkView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| Palette::new(&s, i.clone(), window, cx)),
            )
        });
    // Hidden screens catch up when shown; these two are on screen.
    schedule.update(cx, |v, cx| v.set_visible(true, cx));
    discover.update(cx, |v, cx| v.set_visible(true, cx));
    cx.run_until_parked();

    let counts = [
        ("library", notifies(&library, cx)),
        ("home", notifies(&home, cx)),
        ("schedule", notifies(&schedule, cx)),
        ("discover", notifies(&discover, cx)),
        ("work", notifies(&work, cx)),
        ("remote work", notifies(&remote_work, cx)),
        ("palette", notifies(&palette, cx)),
    ];
    sign_in(&shared, Some(TitleLanguage::Native));
    tell(&services, cx);
    for (name, n) in &counts {
        assert!(n.get() > 0, "{name} did not redraw");
    }
    assert_eq!(
        services.read_with(cx, |s, _| s.title_language()),
        TitleLanguage::Native
    );
}

#[gpui::test]
fn the_library_draws_the_accounts_title(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    let services = services(&shared, cx);
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let (_, cx) = cx.add_window_view(|_, cx| LibraryView::new(services.clone(), images, cx));
    cx.run_until_parked();
    assert_eq!(drawn("card-0-title", cx), Some(ENGLISH), "signed out");
    sign_in(&shared, Some(TitleLanguage::Native));
    tell(&services, cx);
    assert_eq!(drawn("card-0-title", cx), Some(NATIVE));
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(drawn("card-0-title", cx), Some(ROMAJI));
}

#[gpui::test]
fn home_draws_the_accounts_title(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let (view, cx) =
        cx.add_window_view(|window, cx| HomeView::new(services.clone(), images, window, cx));
    // Tall enough for every section, and seen.
    cx.simulate_resize(gpui::size(gpui::px(1600.0), gpui::px(2000.0)));
    view.update(cx, |v, cx| v.set_visible(true, cx));
    cx.run_until_parked();
    assert_eq!(drawn("spot-title", cx), Some(NATIVE));
    // "Anime in progress" has the same work ("Trending now" leaves out
    // works in the lists).
    assert_eq!(drawn("anime-ip-0-title", cx), Some(NATIVE));
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(drawn("spot-title", cx), Some(ROMAJI));
    assert_eq!(drawn("anime-ip-0-title", cx), Some(ROMAJI));
    sign_in(&shared, Some(TitleLanguage::English));
    tell(&services, cx);
    assert_eq!(drawn("anime-ip-0-title", cx), Some(ENGLISH));
}

#[gpui::test]
fn the_schedule_draws_the_accounts_title(cx: &mut TestAppContext) {
    use crate::services::{airing::CatalogSchedule, upstream::Schedules};
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let catalog = services.read_with(cx, |s, _| Arc::clone(s.catalog().unwrap()));
    cx.update(|cx| cx.set_global(Schedules(Arc::new(CatalogSchedule(catalog)))));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    // The day the catalogue's episode airs.
    let now = UNIX_EPOCH + Duration::from_secs(1_900_000_000);
    let (view, cx) = cx.add_window_view(|_, cx| {
        ScheduleView::with_clock(
            services.clone(),
            images,
            Some(now),
            jiff::tz::TimeZone::UTC,
            cx,
        )
    });
    view.update(cx, |v, cx| v.set_visible(true, cx));
    cx.run_until_parked();
    // The read ran inline; the catalogue's notice would say so.
    services.update(cx, |s, cx| s.apply(Event::Upstream, cx));
    cx.run_until_parked();
    assert_eq!(drawn("schedule-title", cx), Some(NATIVE));
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(drawn("schedule-title", cx), Some(ROMAJI));
}

#[gpui::test]
fn discover_draws_the_accounts_title(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let (view, cx) = cx.add_window_view(|_, cx| DiscoverView::new(services.clone(), images, cx));
    view.update(cx, |v, cx| v.set_visible(true, cx));
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    cx.run_until_parked();
    assert_eq!(drawn("discover-card-0-title", cx), Some(NATIVE));
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(drawn("discover-card-0-title", cx), Some(ROMAJI));
}

#[gpui::test]
fn discover_sorts_a_to_z_by_the_accounts_title_language(cx: &mut TestAppContext) {
    use tracker::{DiscoverSort, TitleOrder};
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let (view, cx) = cx.add_window_view(|_, cx| DiscoverView::new(services.clone(), images, cx));
    view.update(cx, |v, cx| {
        v.set_visible(true, cx);
        // Whichever title the pick names, the account's is sent.
        v.set_sort(DiscoverSort::Title(TitleOrder::Romaji), cx);
    });
    cx.run_until_parked();
    let sent = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.key().filters.sort);
    assert_eq!(sent(cx), DiscoverSort::Title(TitleOrder::Native));
    sign_in(&shared, Some(TitleLanguage::English));
    tell(&services, cx);
    assert_eq!(sent(cx), DiscoverSort::Title(TitleOrder::English));
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(sent(cx), DiscoverSort::Title(TitleOrder::Romaji));
    // Without a language of the account's, the cards show the default
    // one first, and the order follows them.
    let shown = DiscoverSort::Title(super::discover::title_order(TitleLanguage::default()));
    sign_in(&shared, None);
    tell(&services, cx);
    assert_eq!(sent(cx), shown, "an account that does not say");
    cx.executor().advance_clock(crate::ui::discover::DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(
        drawn("discover-card-0-title", cx),
        Some(ENGLISH),
        "the default shows English first"
    );
    sign_in(&shared, Some(TitleLanguage::Native));
    tell(&services, cx);
    shared.set(None);
    tell(&services, cx);
    assert_eq!(sent(cx), shown, "signed out");
    assert_eq!(shown, DiscoverSort::Title(TitleOrder::English));
}

#[gpui::test]
fn the_work_page_draws_the_accounts_title(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let key = WorkKey::Remote(tracker::sync::WorkKey {
        kind: RKind::Anime,
        id: tracker::RemoteId(1),
    });
    let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(services.clone(), images, cx));
    view.update(cx, |v, cx| v.open(key, "Library".into(), cx));
    cx.run_until_parked();
    assert_eq!(drawn("work-title", cx), Some(NATIVE));
    sign_in(&shared, None);
    tell(&services, cx);
    assert_eq!(drawn("work-title", cx), Some(ENGLISH), "the default order");
}

#[gpui::test]
fn the_tracker_work_page_draws_the_accounts_title(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let key = tracker::sync::WorkKey {
        kind: RKind::Anime,
        id: tracker::RemoteId(1),
    };
    let (view, cx) = cx.add_window_view(|_, cx| RemoteWorkView::new(services.clone(), images, cx));
    view.update(cx, |v, cx| v.open(key, "Discover".into(), cx));
    cx.run_until_parked();
    assert_eq!(drawn("remote-work-title", cx), Some(NATIVE));
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(drawn("remote-work-title", cx), Some(ROMAJI));
}

#[gpui::test]
fn airing_listings_are_titled_in_the_accounts_language(cx: &mut TestAppContext) {
    use crate::services::{
        airing::CatalogSchedule,
        schedule::{Query, ScheduleSource},
    };
    let _ = cx;
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let source = CatalogSchedule(Arc::new(Catalog::new(
        catalogue(),
        shared.clone(),
        inline_runner(),
        Arc::new(|| {}),
    )));
    let from = UNIX_EPOCH + Duration::from_secs(1_900_000_000);
    let until = from + Duration::from_hours(24);
    let titles = || -> Vec<Option<String>> {
        // The first ask starts the read; it runs inline.
        let _ = source.airing(&Query::Everything, from, until);
        let got = source.airing(&Query::Everything, from, until).unwrap();
        got.listings.into_iter().map(|l| l.title).collect()
    };
    assert_eq!(titles(), [Some(NATIVE.to_owned())]);
    sign_in(&shared, Some(TitleLanguage::Romaji));
    assert_eq!(titles(), [Some(ROMAJI.to_owned())]);
}

/// Tracker hits already in the palette take the new language too.
#[gpui::test]
fn palette_hits_on_screen_are_titled_again(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    let services = services(&shared, cx);
    let s = services.clone();
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let (palette, cx) = cx.add_window_view(|window, cx| Palette::new(&s, images, window, cx));
    cx.run_until_parked();
    cx.simulate_input("lantern");
    cx.run_until_parked();
    // Another work: hits already in the lists are not shown twice.
    let mut other = entry().media;
    other.id = tracker::RemoteId(2);
    let hit = crate::services::search::RemoteHit::from_media(&other);
    palette.update(cx, |p, cx| {
        let generation = p.generation();
        p.apply_hits(generation, vec![hit], cx);
    });
    let shown = |cx: &mut VisualTestContext| {
        palette.read_with(cx, |p, _| {
            (
                p.hit(0).map(|h| h.title.clone()),
                p.item(0).map(|i| i.title.clone()),
            )
        })
    };
    assert_eq!(
        shown(cx),
        (Some(ENGLISH.to_owned()), Some(ENGLISH.to_owned()))
    );
    sign_in(&shared, Some(TitleLanguage::Native));
    tell(&services, cx);
    assert_eq!(
        shown(cx),
        (Some(NATIVE.to_owned()), Some(NATIVE.to_owned()))
    );
}

/// The account panel says where the order comes from, read-only, and
/// only when the account named a language.
#[gpui::test]
fn the_account_panel_names_the_accounts_title_language(cx: &mut TestAppContext) {
    use crate::{
        account::Account,
        links::LinkInbox,
        prefs::Prefs,
        services::{session::SessionState, sync::SyncStatus},
        ui::login::LoginView,
    };
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services(&shared, cx);
    services.update(cx, |s, cx| {
        s.apply(
            Event::Status(SyncStatus {
                session: SessionState::SignedIn {
                    name: "example-reader".into(),
                    avatar: None,
                },
                ..SyncStatus::default()
            }),
            cx,
        );
    });
    let s = services.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(s.clone(), &inbox, cx));
        LoginView::new(account, s, cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_some());

    // Not on the first-run step.
    cx.update(|_, cx| {
        Prefs::update(cx, |s| {
            s.first_run = Some(crate::settings::FirstRunStep::Tracker);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_none());
    cx.update(|_, cx| Prefs::update(cx, |s| s.first_run = None));
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_some());

    // An account that does not say: nothing to name.
    sign_in(&shared, None);
    tell(&services, cx);
    assert!(cx.debug_bounds("login-title-language").is_none());
}

/// [`catalogue`] with the tracker's page of work 1: a related work and a
/// recommendation, each with a title in every language.
fn catalogue_with_page() -> Arc<CatalogFake> {
    let fake = catalogue();
    let mut page = crate::ui::work_details::tests::page(RKind::Anime);
    let titled = |card: &mut tracker::MediaCard, [romaji, english, native]: [&str; 3]| {
        card.media.title = tracker::Title {
            romaji: Some(romaji.into()),
            english: Some(english.into()),
            native: Some(native.into()),
        };
    };
    titled(
        &mut page.facts.related[0].card,
        ["Kami no Kaze", "Paper Wind", "紙の風"],
    );
    titled(
        &mut page.facts.recommendations[0],
        ["Minato no Kane", "Harbor Bells", "港の鐘"],
    );
    fake.put_page(1, page);
    fake
}

/// Which title the card `selector` draws, of `titles` (romaji, English,
/// native).
fn drawn_of(
    selector: &str,
    titles: [&'static str; 3],
    cx: &mut VisualTestContext,
) -> Option<&'static str> {
    titles.into_iter().find(|t| {
        let name: &'static str = String::leak(format!("{selector}:{t}"));
        cx.debug_bounds(name).is_some()
    })
}

const RELATED: [&str; 3] = ["Kami no Kaze", "Paper Wind", "紙の風"];
const RECOMMENDED: [&str; 3] = ["Minato no Kane", "Harbor Bells", "港の鐘"];

#[gpui::test]
fn the_tracker_details_title_related_and_recommended_works_in_the_accounts_language(
    cx: &mut TestAppContext,
) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::Native));
    let services = services_over(&shared, catalogue_with_page(), cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let key = tracker::sync::WorkKey {
        kind: RKind::Anime,
        id: tracker::RemoteId(1),
    };
    let s = services.clone();
    let (view, cx) = cx.add_window_view(|_, cx| RemoteWorkView::new(s, images, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.0), gpui::px(3000.0)));
    view.update(cx, |v, cx| {
        v.set_visible(true, cx);
        v.open(key, "Discover".into(), cx);
    });
    cx.run_until_parked();
    assert_eq!(drawn("remote-work-title", cx), Some(NATIVE));
    assert_eq!(
        drawn_of("work-related-0-title", RELATED, cx),
        Some(RELATED[2])
    );
    assert_eq!(
        drawn_of("work-recommendations-0-title", RECOMMENDED, cx),
        Some(RECOMMENDED[2])
    );
    sign_in(&shared, Some(TitleLanguage::Romaji));
    tell(&services, cx);
    assert_eq!(drawn("remote-work-title", cx), Some(ROMAJI));
    assert_eq!(
        drawn_of("work-related-0-title", RELATED, cx),
        Some(RELATED[0])
    );
    assert_eq!(
        drawn_of("work-recommendations-0-title", RECOMMENDED, cx),
        Some(RECOMMENDED[0])
    );
}

#[gpui::test]
fn the_listed_work_pages_related_works_follow_the_accounts_language(cx: &mut TestAppContext) {
    let shared = SharedSession::default();
    sign_in(&shared, Some(TitleLanguage::English));
    let services = services_over(&shared, catalogue_with_page(), cx);
    services.update(cx, |s, cx| s.apply(Event::Network, cx));
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let key = WorkKey::Remote(tracker::sync::WorkKey {
        kind: RKind::Anime,
        id: tracker::RemoteId(1),
    });
    let s = services.clone();
    let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(s, images, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.0), gpui::px(3000.0)));
    view.update(cx, |v, cx| v.open(key, "Library".into(), cx));
    cx.run_until_parked();
    assert_eq!(drawn("work-title", cx), Some(ENGLISH));
    assert_eq!(
        drawn_of("work-related-0-title", RELATED, cx),
        Some(RELATED[1])
    );
    sign_in(&shared, Some(TitleLanguage::Native));
    tell(&services, cx);
    assert_eq!(drawn("work-title", cx), Some(NATIVE));
    assert_eq!(
        drawn_of("work-related-0-title", RELATED, cx),
        Some(RELATED[2])
    );
    assert_eq!(
        drawn_of("work-recommendations-0-title", RECOMMENDED, cx),
        Some(RECOMMENDED[2])
    );
}
