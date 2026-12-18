// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, SystemTime};

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px, size};

use super::*;
use crate::{
    i18n::I18n,
    images::ImageCache,
    nav::Route,
    prefs::Prefs,
    services::{
        Config, Services,
        activity::{Activity, Download, Pass, Problem, Reach},
        session::{Fixed, SessionState},
        sync::{SyncStatus, tests as fixtures},
        worker::{Event, Inline},
    },
    settings::SettingsStore,
    theme::Theme,
    ui::root::AppRoot,
};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
    });
}

fn signed_in(pending: usize) -> SyncStatus {
    SyncStatus {
        session: SessionState::SignedIn {
            name: "example-reader".into(),
        },
        pending,
        ..SyncStatus::default()
    }
}

fn ended(at: SystemTime, reach: Reach) -> Event {
    Event::Pass(Pass::Ended {
        at,
        ok: reach == Reach::Answered,
        reach,
        retry_in: None,
    })
}

fn root<'a>(
    services: &Entity<Services>,
    cx: &'a mut TestAppContext,
) -> (Entity<AppRoot>, &'a mut VisualTestContext) {
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let services = services.clone();
    let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    cx.run_until_parked();
    (root, cx)
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(cx, selector).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

fn indicator(root: &Entity<AppRoot>, cx: &mut VisualTestContext) -> Entity<ActivityIndicator> {
    root.read_with(cx, |r, _| r.activity().clone())
}

#[gpui::test]
fn each_state_has_its_words(cx: &mut TestAppContext) {
    init(cx);
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    cx.update(|cx| {
        let w = |a: Activity| words(&a, true, now, cx);
        let idle = w(Activity::Idle {
            last_ok: Some(now - Duration::from_mins(5)),
            signed_in: true,
        });
        assert_eq!(
            (idle.title.as_ref(), idle.sub.as_ref()),
            ("Synced", "5 min ago")
        );
        assert_eq!(idle.tooltip().as_ref(), "Synced · 5 min ago");
        let syncing = w(Activity::Syncing {
            pending: 3,
            running: true,
        });
        assert_eq!(
            (syncing.title.as_ref(), syncing.sub.as_ref()),
            ("Syncing", "3 changes to your tracker")
        );
        let downloading = w(Activity::Downloading {
            count: 2,
            progress: 0.62,
            rate: 4_100_000,
            left: None,
        });
        assert_eq!(
            (downloading.title.as_ref(), downloading.sub.as_ref()),
            ("Downloading 2", "4.1 MB/s")
        );
        let offline = w(Activity::Offline { pending: 3 });
        assert_eq!(
            (offline.title.as_ref(), offline.sub.as_ref()),
            ("Offline", "3 changes will sync later")
        );
        for problem in [Problem::SignInExpired, Problem::Refused(2)] {
            let error = w(Activity::Error(problem));
            assert_eq!(
                (error.title.as_ref(), error.sub.as_ref()),
                ("Sync failed", "Click to see why")
            );
        }
        let out = w(Activity::Idle {
            last_ok: None,
            signed_in: false,
        });
        assert_eq!(
            (out.title.as_ref(), out.sub.as_ref()),
            ("Not syncing", "Not signed in")
        );
    });
}

#[gpui::test]
fn times_and_rates_read_short(cx: &mut TestAppContext) {
    init(cx);
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
    cx.update(|cx| {
        let ago = |secs| ago(now - Duration::from_secs(secs), now, cx).to_string();
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(120), "2 min ago");
        assert_eq!(ago(3 * 3600), "3 h ago");
        assert_eq!(ago(86_400), "yesterday");
        assert_eq!(ago(3 * 86_400), "3 days ago");
        assert_eq!(
            super::ago(now + Duration::from_secs(30), now, cx).as_ref(),
            "just now",
            "a clock that went back is not in the future"
        );
    });
    assert_eq!(rate(820_000), "820 KB/s");
    assert_eq!(rate(4_100_000), "4.1 MB/s");
}

#[gpui::test]
fn the_words_follow_the_language(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        cx.set_global(I18n::new("es"));
        let w = words(
            &Activity::Offline { pending: 1 },
            true,
            SystemTime::now(),
            cx,
        );
        assert_eq!(w.title.as_ref(), "Sin conexión");
        assert_eq!(w.sub.as_ref(), "1 cambio se sincronizará después");
    });
}

#[gpui::test]
fn the_chip_shows_the_state_with_the_highest_priority(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    let activity = indicator(&root, cx);
    let now = SystemTime::now();
    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(0)), cx);
        s.apply(ended(now, Reach::Answered), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("activity-chip").is_some(), "always there");
    assert!(cx.debug_bounds("activity-spinner").is_none());
    assert_eq!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Idle {
            last_ok: Some(now),
            signed_in: true
        }
    );

    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(3)), cx);
        s.apply(Event::Pass(Pass::Started), cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("activity-spinner").is_some(),
        "a pass spins"
    );

    // Offline wins over syncing; an expired session over offline.
    services.update(cx, |s, cx| s.apply(ended(now, Reach::Unreachable), cx));
    cx.run_until_parked();
    assert_eq!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Offline { pending: 3 }
    );
    let mut expired = signed_in(3);
    expired.session = SessionState::Expired;
    services.update(cx, |s, cx| s.apply(Event::Status(expired), cx));
    cx.run_until_parked();
    assert_eq!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Error(Problem::SignInExpired)
    );
}

#[gpui::test]
fn the_popover_opens_closes_and_signs_in_again(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    let activity = indicator(&root, cx);
    assert!(cx.debug_bounds("activity-popover").is_none());

    click(cx, "activity-chip");
    assert!(activity.read_with(cx, |a, _| a.is_open()));
    assert!(cx.debug_bounds("activity-popover").is_some());
    assert!(
        cx.debug_bounds("activity-no-downloads").is_some(),
        "an empty downloads section says so"
    );
    let popover = bounds(cx, "activity-popover");
    assert!(
        (popover.size.width - px(POPOVER_WIDTH)).abs() < px(0.5),
        "the design's width"
    );
    assert!(
        popover.bottom() <= bounds(cx, "activity-chip").top(),
        "it opens above the chip"
    );

    // The chip toggles it closed again; a press outside closes it too.
    click(cx, "activity-chip");
    assert!(!activity.read_with(cx, |a, _| a.is_open()));
    click(cx, "activity-chip");
    let away = point(px(900.0), px(400.0));
    cx.simulate_mouse_move(away, None, Modifiers::none());
    cx.simulate_click(away, Modifiers::none());
    cx.run_until_parked();
    assert!(
        !activity.read_with(cx, |a, _| a.is_open()),
        "a press outside"
    );

    let mut expired = signed_in(3);
    expired.session = SessionState::Expired;
    services.update(cx, |s, cx| s.apply(Event::Status(expired), cx));
    cx.run_until_parked();
    click(cx, "activity-chip");
    click(cx, "activity-action");
    root.read_with(cx, |r, _| assert_eq!(r.history().current(), Route::Login));
    assert!(
        !activity.read_with(cx, |a, _| a.is_open()),
        "leaving for the sign-in closes it"
    );
    assert!(
        cx.debug_bounds("login-connect").is_some(),
        "\"Sign in again\" lands on the connect button"
    );
}

#[gpui::test]
fn a_refused_change_stays_visible_and_leads_to_settings(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    let mut refused = signed_in(0);
    refused.refused = 2;
    services.update(cx, |s, cx| s.apply(Event::Status(refused), cx));
    cx.run_until_parked();
    let activity = indicator(&root, cx);
    assert_eq!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Error(Problem::Refused(2))
    );
    click(cx, "activity-chip");
    click(cx, "activity-action");
    root.read_with(cx, |r, _| {
        assert_eq!(r.history().current(), Route::Settings);
    });
}

#[gpui::test]
fn sync_now_asks_the_engine_for_a_pass_and_offline_comes_from_it(cx: &mut TestAppContext) {
    init(cx);
    let f = fixtures::fixture();
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(Fixed(Some(fixtures::token()))),
        folders: Vec::new(),
        backup_dir: f.backups.clone(),
        debounce: Duration::ZERO,
    };
    let mut worker: Option<Inline> = None;
    let services = cx.new(|cx| {
        let (s, w) = Services::start_inline(config, cx);
        worker = w;
        s
    });
    let mut worker = worker.unwrap();
    worker.pump();
    worker.pass();
    let (root, cx) = root(&services, cx);
    let activity = indicator(&root, cx);
    assert!(matches!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Idle {
            last_ok: Some(_),
            signed_in: true
        }
    ));
    assert_eq!(
        services.read_with(cx, |s, _| s.network()),
        crate::services::activity::Network::Online
    );

    click(cx, "activity-chip");
    click(cx, "activity-action");
    assert_eq!(worker.pump(), 1, "Sync now asks the worker for a pass");

    f.fake.set_offline(true);
    worker.pass();
    cx.run_until_parked();
    assert!(matches!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Offline { .. }
    ));
    assert!(cx.debug_bounds("activity-network").is_some());

    f.fake.set_offline(false);
    worker.pass();
    cx.run_until_parked();
    assert!(matches!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Idle { .. }
    ));
}

#[gpui::test]
fn downloads_show_once_a_source_reports_them(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(0)), cx);
        s.apply(
            Event::Downloads(vec![Download {
                id: 7,
                name: "Episode 7".into(),
                progress: 0.78,
                rate: 2_900_000,
                peers: 31,
                paused: false,
                eta: None,
            }]),
            cx,
        );
    });
    cx.run_until_parked();
    let activity = indicator(&root, cx);
    assert!(matches!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Downloading { count: 1, .. }
    ));
    let asked = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = asked.clone();
    cx.update(|_, cx| {
        cx.subscribe(&activity, move |_, event: &ActivityEvent, _| {
            seen.set(Some(*event));
        })
        .detach();
    });
    click(cx, "activity-chip");
    assert!(cx.debug_bounds("activity-no-downloads").is_none());
    let toggle = cx
        .debug_bounds("activity-download-toggle")
        .expect("each download has its pause button");
    cx.simulate_mouse_move(toggle.center(), None, Modifiers::none());
    cx.simulate_click(toggle.center(), Modifiers::none());
    assert_eq!(asked.get(), Some(ActivityEvent::ToggleDownload(7)));
}

#[gpui::test]
fn a_narrow_window_keeps_icons_and_the_mark_with_its_badge(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (_root, cx) = root(&services, cx);
    assert!((bounds(cx, "sidebar").size.width - px(232.0)).abs() < px(0.5));
    assert!(cx.debug_bounds("activity-mark").is_none());

    cx.simulate_resize(size(px(760.0), px(700.0)));
    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(3)), cx);
        s.apply(Event::Pass(Pass::Started), cx);
    });
    cx.run_until_parked();
    let sidebar = bounds(cx, "sidebar");
    assert!(
        (sidebar.size.width - px(68.0)).abs() < px(0.5),
        "{sidebar:?}"
    );
    let mark = bounds(cx, "activity-mark");
    assert!((mark.size.width - px(44.0)).abs() < px(0.5));
    assert!(cx.debug_bounds("activity-chip").is_none(), "no words");
    assert!(cx.debug_bounds("activity-badge").is_some(), "the count");
    let home = bounds(cx, "nav-home");
    assert!(home.right() <= sidebar.right(), "entries fit the rail");

    cx.simulate_resize(size(px(1000.0), px(700.0)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("activity-chip").is_some(), "words again");
}

#[gpui::test]
fn the_pill_slides_unless_motion_is_reduced(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    let top = |cx: &mut VisualTestContext, s| bounds(cx, s).top();
    assert!((top(cx, "nav-pill") - top(cx, "nav-home")).abs() < px(0.5));

    root.update(cx, |r, cx| r.navigate(Route::Settings, cx));
    cx.run_until_parked();
    assert!(
        (top(cx, "nav-pill") - top(cx, "nav-settings")).abs() > px(1.0),
        "the pill starts where it was and slides"
    );

    cx.update(|_, cx| cx.set_reduce_motion(true));
    root.update(cx, |r, cx| r.navigate(Route::Discover, cx));
    cx.run_until_parked();
    assert!(
        (top(cx, "nav-pill") - top(cx, "nav-discover")).abs() < px(0.5),
        "with reduced motion it is drawn where it ends"
    );
}

#[gpui::test]
fn the_account_lives_in_settings(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    assert!(
        cx.debug_bounds("nav-account").is_none(),
        "no entry of its own"
    );
    root.update(cx, |r, cx| r.navigate(Route::Login, cx));
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.run_until_parked();
    let pill = bounds(cx, "nav-pill").top();
    assert!(
        (pill - bounds(cx, "nav-settings").top()).abs() < px(0.5),
        "signing in shows under Settings"
    );
}
