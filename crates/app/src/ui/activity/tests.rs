// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
            avatar: None,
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
            left: Some(Duration::from_mins(7)),
        });
        assert_eq!(
            (downloading.title.as_ref(), downloading.sub.as_ref()),
            ("Downloading 2", "4.1 MB/s · 7 min left")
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
                remote: None,
                work: None,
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

/// Services over a tracker with nobody signed in, run on the test thread.
fn signed_out(
    cx: &mut TestAppContext,
) -> (
    Entity<Services>,
    Inline,
    std::sync::Arc<crate::services::fake_catalog::CatalogFake>,
    fixtures::Fixture,
) {
    let f = fixtures::fixture();
    let fake = crate::services::fake_catalog::shared();
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(fake.clone()),
        tokens: Box::new(Fixed(None)),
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
    (services, worker, fake, f)
}

#[gpui::test]
fn signed_out_the_card_offers_the_sign_in(cx: &mut TestAppContext) {
    init(cx);
    let (services, _worker, _fake, _f) = signed_out(cx);
    let (root, cx) = root(&services, cx);
    let activity = indicator(&root, cx);
    assert!(matches!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Idle {
            signed_in: false,
            ..
        }
    ));
    click(cx, "activity-chip");
    assert!(cx.debug_bounds("activity-see-changes").is_none());
    click(cx, "activity-action");
    root.read_with(cx, |r, _| {
        assert_eq!(r.history().current(), Route::Login);
    });
}

#[gpui::test]
fn signed_out_offline_is_checked_with_a_read_and_never_kept_stale(cx: &mut TestAppContext) {
    use crate::services::activity::Network;
    init(cx);
    let (services, mut worker, fake, _f) = signed_out(cx);
    let (root, cx) = root(&services, cx);
    let activity = indicator(&root, cx);
    // A screen's read finds the tracker unreachable.
    fake.fail_next(tracker::Error::Transport("offline".into()));
    services.read_with(cx, |s, _| s.probe_network());
    cx.run_until_parked();
    assert_eq!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Offline { pending: 0 }
    );

    // The connection is back: "Try again" reads once, and asks no pass,
    // which would ask the tracker nothing while signed out.
    click(cx, "activity-chip");
    click(cx, "activity-action");
    assert_eq!(worker.pump(), 0, "no sync pass");
    assert_eq!(services.read_with(cx, |s, _| s.network()), Network::Online);
    assert!(matches!(
        activity.read_with(cx, ActivityIndicator::activity),
        Activity::Idle { .. }
    ));

    // Offline again, then a pass that asked nothing: offline is no
    // longer known.
    fake.fail_next(tracker::Error::Transport("offline".into()));
    services.read_with(cx, |s, _| s.probe_network());
    cx.run_until_parked();
    assert_eq!(services.read_with(cx, |s, _| s.network()), Network::Offline);
    worker.pass();
    cx.run_until_parked();
    assert_eq!(services.read_with(cx, |s, _| s.network()), Network::Unknown);
}

#[gpui::test]
fn an_ended_session_takes_its_last_sync_along(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let at = SystemTime::now();
    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(0)), cx);
        s.apply(
            Event::Pass(Pass::Ended {
                at,
                ok: true,
                reach: Reach::Answered,
                retry_in: Some(Duration::from_mins(1)),
            }),
            cx,
        );
        s.apply(
            Event::Ended(crate::services::sync::Ended {
                account_gone: true,
                adult: false,
            }),
            cx,
        );
    });
    services.read_with(cx, |s, _| {
        assert_eq!(s.sync_activity().last_ok, None, "not the next account's");
        assert_eq!(s.sync_activity().retry_at, None);
    });
}

#[gpui::test]
fn see_changes_opens_the_sync_settings(cx: &mut TestAppContext) {
    use crate::ui::settings::Section;
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    let settings = root.read_with(cx, |r, _| r.settings_view().clone());
    settings.update(cx, |s, cx| s.show(Section::Reader, cx));
    services.update(cx, |s, cx| s.apply(Event::Status(signed_in(2)), cx));
    cx.run_until_parked();
    click(cx, "activity-chip");
    click(cx, "activity-see-changes");
    root.read_with(cx, |r, _| {
        assert_eq!(r.history().current(), Route::Settings);
    });
    assert_eq!(settings.read_with(cx, |s, _| s.section()), Section::Tracker);
    let activity = indicator(&root, cx);
    assert!(!activity.read_with(cx, |a, _| a.is_open()));

    services.update(cx, |s, cx| s.apply(Event::Status(signed_in(0)), cx));
    cx.run_until_parked();
    click(cx, "activity-chip");
    assert!(
        cx.debug_bounds("activity-see-changes").is_none(),
        "only while changes wait"
    );
}

#[gpui::test]
fn the_keyboard_reaches_opens_and_closes_the_popover(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    let activity = indicator(&root, cx);
    // After the sidebar's toggle, Search and its six entries.
    for _ in 0..9 {
        cx.simulate_keystrokes("tab");
    }
    let focused = cx.update(|window, cx| {
        let handle = activity.read(cx).focus_handle().clone();
        handle.is_focused(window)
    });
    assert!(focused, "Tab reaches the chip");
    cx.simulate_keystrokes("enter");
    assert!(activity.read_with(cx, |a, _| a.is_open()));
    cx.simulate_keystrokes("escape");
    assert!(
        !activity.read_with(cx, |a, _| a.is_open()),
        "Escape closes it"
    );
    cx.simulate_keystrokes("space");
    assert!(activity.read_with(cx, |a, _| a.is_open()), "Space opens it");

    // A click focuses the chip too, so Escape closes what it opened.
    cx.simulate_keystrokes("escape");
    click(cx, "activity-chip");
    assert!(activity.read_with(cx, |a, _| a.is_open()));
    cx.simulate_keystrokes("escape");
    assert!(!activity.read_with(cx, |a, _| a.is_open()));
}

#[gpui::test]
fn a_long_downloads_list_scrolls_in_a_short_window(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (root, cx) = root(&services, cx);
    // Short, but tall enough for the sidebar's six entries and the chip.
    cx.simulate_resize(size(px(1000.0), px(470.0)));
    let downloads = (0..12)
        .map(|i| Download {
            id: i,
            name: format!("Episode {i}"),
            progress: 0.5,
            rate: 1_000_000,
            peers: 4,
            paused: false,
            eta: None,
            remote: None,
            work: None,
        })
        .collect();
    services.update(cx, |s, cx| s.apply(Event::Downloads(downloads), cx));
    cx.run_until_parked();
    let _ = root;
    click(cx, "activity-chip");
    let popover = bounds(cx, "activity-popover");
    assert!(popover.top() >= px(0.0), "it fits the window: {popover:?}");
    let body = bounds(cx, "activity-body");
    assert!(
        body.bottom() <= popover.bottom(),
        "the body scrolls inside it"
    );
}

fn failing_covers(images: &Entity<ImageCache>, from: usize, n: usize, cx: &mut VisualTestContext) {
    use crate::images::{ImageInput, Job, Lane, decode::DecodeError};
    images.update(cx, |cache, cx| {
        for i in from..from + n {
            let job = Job::new(Lane::Art, || Err(DecodeError::UnknownFormat));
            cache.request(format!("cover-{i}"), || ImageInput::Job(job), cx);
        }
    });
}

#[gpui::test]
fn covers_show_only_while_they_load(cx: &mut TestAppContext) {
    use crate::images::Lanes;

    init(cx);
    // One artwork slot: the covers end one by one.
    let lanes = Lanes {
        pages: 1,
        fetches: 1,
        art: 1,
        artwork: 1,
    };
    let images = cx.new(|_| ImageCache::with_lanes(1024 * 1024, lanes));
    let services = cx.new(|_| Services::detached());
    let (root, cx) = cx.add_window_view({
        let images = images.clone();
        |window, cx| AppRoot::new(images, services, window, cx)
    });
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    cx.run_until_parked();
    let activity = indicator(&root, cx);
    click(cx, "activity-chip");
    assert!(cx.debug_bounds("activity-popover").is_some());
    assert!(
        cx.debug_bounds("activity-covers").is_none(),
        "nothing loads: no row, and no footer either"
    );

    failing_covers(&images, 0, 4, cx);
    let row = |cx: &mut VisualTestContext| activity.read_with(cx, ActivityIndicator::covers_row);
    let first = row(cx).expect("the row shows");
    assert_eq!(first.left, 4);
    assert!(first.done.abs() < 1e-6, "it starts empty: {first:?}");
    let label = cx.update(|_, cx| cx.t_args("activity-covers-left", &count(4)));
    assert_eq!(label, "4 left");

    // Step by step, the count follows the cache and the bar only grows.
    let mut last = 0.0_f32;
    let mut steps = 0;
    while cx.executor().tick() {
        let loading = images.read_with(cx, |c, _| c.artwork_loading());
        if loading == 0 {
            break;
        }
        let now = row(cx).expect("still loading");
        assert_eq!(now.left, loading);
        assert!(now.done + 1e-6 >= last, "the bar never shrinks: {now:?}");
        last = now.done;
        steps += 1;
    }
    assert!(steps > 0 && last >= 0.74, "it came near the end: {last}");
    cx.run_until_parked();
    let row_bounds = bounds(cx, "activity-covers");
    let popover = bounds(cx, "activity-popover");
    assert!(
        row_bounds.bottom() <= popover.bottom(),
        "the popover's last row"
    );
    assert!(row_bounds.top() > bounds(cx, "activity-body").bottom() - px(0.5));
    let full = bounds(cx, "activity-covers-bar");
    assert!(
        (full.size.width - (row_bounds.size.width - px(12.0))).abs() < px(1.0),
        "a moment full once done: {full:?} in {row_bounds:?}"
    );
    assert_eq!(row(cx), Some(CoversRow { left: 0, done: 1.0 }));

    cx.executor()
        .advance_clock(COVERS_GRACE + Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(row(cx), None);
    assert!(cx.debug_bounds("activity-covers").is_none(), "then it goes");

    // A new batch starts empty, even inside the last one's grace.
    failing_covers(&images, 10, 2, cx);
    cx.run_until_parked();
    assert_eq!(
        row(cx),
        Some(CoversRow { left: 0, done: 1.0 }),
        "in its grace"
    );
    failing_covers(&images, 20, 2, cx);
    let next = row(cx).expect("loading again");
    assert_eq!(next.left, 2);
    assert!(next.done.abs() < 1e-6, "{next:?}");
}

/// A download row's cover: the tracker's cover of the entry it was
/// picked for, from the lists or from a page read this session; for a
/// local work only, its first page; else the plain tile.
#[gpui::test]
fn download_rows_show_the_cover_of_the_work_they_were_picked_for(cx: &mut TestAppContext) {
    use std::{path::PathBuf, sync::Arc};

    use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

    use crate::services::model::{LocalSnapshot, RemoteSnapshot};
    use crate::ui::cover::testing::{Recorder, url, with_art};

    init(cx);
    let recorder = Recorder::install(cx);
    let services = cx.new(|_| Services::detached());
    let manga = |id| RemoteKey {
        kind: RKind::Manga,
        id: tracker::RemoteId(id),
    };
    let remote = RemoteSnapshot {
        entries: vec![with_art(fake::entry(
            RKind::Manga,
            4,
            "Example Manga",
            ListStatus::Current,
            0,
        ))],
        ..RemoteSnapshot::default()
    };
    // A local work linked to the listed entry, with a file on disk, and
    // one on its own.
    let file = PathBuf::from("/library/Example Manga/v01.cbz");
    let loose = PathBuf::from("/library/Lantern Atlas/v01.cbz");
    let mut linked = crate::services::library::tests::work(6, "Example Manga", 1, 0, Some(4));
    linked.cover = Some(file.clone());
    let mut alone = crate::services::library::tests::work(8, "Lantern Atlas", 1, 0, None);
    alone.cover = Some(loose.clone());
    let local = LocalSnapshot {
        works: vec![linked, alone],
    };
    let read = url("page-cover/5.png");
    services.update(cx, |s, cx| {
        s.apply(Event::Remote(Arc::new(remote)), cx);
        s.apply(Event::Local(Arc::new(local)), cx);
        s.note_cover(manga(5), Some(read.clone()), cx);
    });
    let work = domain::ids::WorkId::from_raw;
    let picked = |remote, local| services.read_with(cx, |s, _| s.download_cover(remote, local));
    let listed = url("list-cover/4.png");
    assert_eq!(
        picked(Some(manga(4)), Some(work(6))),
        (Some(file.clone()), Some(listed.clone())),
        "the entry's cover, the linked work's file behind it"
    );
    assert_eq!(
        picked(Some(manga(4)), None),
        (Some(file), Some(listed.clone())),
        "the work placed for the entry is found through the link"
    );
    assert_eq!(picked(Some(manga(5)), None), (None, Some(read.clone())));
    assert_eq!(picked(None, Some(work(8))), (Some(loose), None));
    assert_eq!(picked(Some(manga(9)), None), (None, None));

    let download = |id, remote| Download {
        id,
        name: format!("Example Manga v0{id}"),
        progress: 0.99,
        rate: 0,
        peers: 2,
        paused: false,
        eta: None,
        remote,
        work: None,
    };
    let (_root, cx) = root(&services, cx);
    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(0)), cx);
        s.apply(
            Event::Downloads(vec![
                download(1, Some(manga(4))),
                download(2, Some(manga(5))),
                download(3, None),
            ]),
            cx,
        );
    });
    cx.run_until_parked();
    click(cx, "activity-chip");
    cx.run_until_parked();
    assert!(recorder.asked(&listed), "the listed entry's cover");
    assert!(recorder.asked(&read), "the cover of a page read");
    for selector in [
        "activity-download-cover-1",
        "activity-download-cover-2",
        "activity-download-cover-3",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
}

/// The download rows' covers are looked up once, not on every frame, and
/// again when the lists change: an entry that arrives brings its cover.
#[gpui::test]
fn download_covers_are_looked_up_again_when_the_lists_change(cx: &mut TestAppContext) {
    use std::sync::Arc;

    use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

    use crate::services::model::RemoteSnapshot;
    use crate::ui::cover::testing::{Recorder, url, with_art};

    init(cx);
    let _recorder = Recorder::install(cx);
    let services = cx.new(|_| Services::detached());
    let picked = RemoteKey {
        kind: RKind::Manga,
        id: tracker::RemoteId(9),
    };
    let (root, cx) = root(&services, cx);
    services.update(cx, |s, cx| {
        s.apply(Event::Status(signed_in(0)), cx);
        s.apply(
            Event::Downloads(vec![Download {
                id: 1,
                name: "Example Manga v01".into(),
                progress: 0.5,
                rate: 0,
                peers: 2,
                paused: false,
                eta: None,
                remote: Some(picked),
                work: None,
            }]),
            cx,
        );
    });
    cx.run_until_parked();
    click(cx, "activity-chip");
    let held = |cx: &mut VisualTestContext| {
        indicator(&root, cx).read_with(cx, |i, _| {
            i.arts
                .borrow()
                .as_ref()
                .map(|(_, arts)| arts.iter().map(|(_, url)| url.clone()).collect::<Vec<_>>())
        })
    };
    assert_eq!(held(cx), Some(vec![None]), "not in the lists yet");

    let lists = RemoteSnapshot {
        entries: vec![with_art(fake::entry(
            RKind::Manga,
            9,
            "Salt Road",
            ListStatus::Current,
            0,
        ))],
        ..RemoteSnapshot::default()
    };
    services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(lists)), cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert_eq!(
        held(cx),
        Some(vec![Some(url("list-cover/9.png"))]),
        "the cover of the entry now listed"
    );
}
