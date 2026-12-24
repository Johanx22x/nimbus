// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use gpui::{Modifiers, TestAppContext, VisualTestContext};

use super::*;
use crate::{
    account::Account,
    i18n::I18n,
    links::LinkInbox,
    services::{
        Config,
        session::{Fixed, SessionState},
        sync::{SyncStatus, tests as fixtures},
        worker::{Event, Inline},
    },
    settings::{ReaderSettings, SettingsStore},
};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
}

fn open<'a>(
    services: &Entity<Services>,
    cx: &'a mut TestAppContext,
) -> (Entity<SettingsView>, &'a mut VisualTestContext) {
    let services = services.clone();
    cx.add_window_view(move |_, cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
        let login = cx.new(|cx| LoginView::new(account, services.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let feeds = cx.new(|cx| FeedsView::new(crate::feeds::FeedsService::detached(), cx));
        SettingsView::new(services, login, folders, feeds, cx)
    })
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"));
    cx.simulate_click(at.center(), Modifiers::none());
}

#[gpui::test]
fn every_section_opens_from_the_list(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    cx.run_until_parked();
    for section in Section::ALL {
        click(cx, section.id());
        assert_eq!(view.read_with(cx, |v, _| v.section()), section);
    }
}

#[gpui::test]
fn reader_defaults_are_saved(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    view.update(cx, |v, cx| v.show(Section::Reader, cx));
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| Prefs::settings(cx).reader.rtl),
        "right to left is the default"
    );
    click(cx, "reader-ltr");
    assert!(!cx.update(|_, cx| Prefs::settings(cx).reader.rtl));
    click(cx, "settings-mode-webtoon");
    click(cx, "reader-rtl");
    // A fit the reader kept for a mode gives way to a new default.
    cx.update(|_, cx| {
        Prefs::update(cx, |s| {
            s.reader_layout
                .fits
                .insert("single".into(), "original".into());
        });
    });
    click(cx, "settings-fit-width");
    assert!(cx.update(|_, cx| Prefs::settings(cx).reader_layout.fits.is_empty()));
    assert_eq!(
        cx.update(|_, cx| Prefs::settings(cx).reader),
        ReaderSettings {
            mode: ReadMode::Webtoon,
            rtl: true,
            fit: PageFit::Width,
        }
    );
    click(cx, "reader-ltr");
    assert!(!cx.update(|_, cx| Prefs::settings(cx).reader.rtl));
}

#[gpui::test]
fn the_language_switches_live(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    view.update(cx, |v, cx| v.show(Section::Appearance, cx));
    cx.run_until_parked();
    click(cx, "language-es");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| Prefs::settings(cx).language.clone()),
        Some("es".into())
    );
    assert_eq!(cx.update(|_, cx| cx.global::<I18n>().language()), "es");
    let title = cx.update(|_, cx| cx.t("settings-title"));
    assert_eq!(title, "Ajustes");
    click(cx, "language-system");
    assert_eq!(
        cx.update(|_, cx| Prefs::settings(cx).language.clone()),
        None
    );
}

#[gpui::test]
fn about_shows_the_version_and_the_licences(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    view.update(cx, |v, cx| v.show(Section::About, cx));
    cx.run_until_parked();
    let (lines, components) = cx.update(|_, cx| SettingsView::about_text(cx));
    assert!(lines[0].contains(env!("CARGO_PKG_VERSION")), "{}", lines[0]);
    assert!(lines[1].contains("GNU General Public License, version 3 or later"));
    assert!(lines[2].contains("no content sources"), "{}", lines[2]);
    assert!(
        components
            .iter()
            .any(|c| c.name.starts_with("GPUI") && c.licence == "Apache-2.0")
    );
    assert!(cx.debug_bounds("about-version").is_some());
    let last = components.len() - 1;
    assert!(cx.debug_bounds("about-licence-0").is_some());
    let drawn = (0..=last + 1)
        .filter(|i| {
            let id: &'static str = Box::leak(format!("about-licence-{i}").into_boxed_str());
            cx.debug_bounds(id).is_some()
        })
        .count();
    assert_eq!(drawn, components.len(), "one row per component");
}

#[gpui::test]
fn the_tracker_section_shows_sync_state_and_syncs_now(cx: &mut TestAppContext) {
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
    let (_view, cx) = open(&services, cx);
    services.update(cx, |s, cx| {
        s.apply(
            Event::Status(SyncStatus {
                session: SessionState::SignedIn {
                    name: "example-reader".into(),
                    avatar: None,
                },
                pending: 2,
                refused: 0,
                last_error: Some("the tracker is busy".into()),
                sign_out_pending: false,
                held: 0,
                conflicts: Vec::new(),
            }),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-pending").is_some());
    assert!(cx.debug_bounds("settings-last-error").is_some());
    assert!(
        cx.debug_bounds("settings-refused").is_none(),
        "silent while nothing was refused"
    );
    assert!(
        cx.debug_bounds("login-sign-out").is_some(),
        "the account panel is on the section"
    );
    click(cx, "settings-sync-now");
    assert_eq!(worker.pump(), 1, "Sync now asks the worker for a pass");

    services.update(cx, |s, cx| {
        let mut status = s.status().clone();
        status.refused = 3;
        s.apply(Event::Status(status), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-refused").is_some());
}

#[gpui::test]
fn the_wheel_scrolls_settings_smoothly(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    // About lists every third-party library: longer than the window.
    view.update(cx, |v, cx| v.show(Section::About, cx));
    let scroll = view.read_with(cx, |v, _| v.scroll.clone());
    crate::scroll::testing::assert_wheel_is_eased(cx, &scroll, gpui::point(px(600.0), px(300.0)));
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
}

/// Every section's rows and controls lie within `[from, to]`.
fn sections_within(
    view: &Entity<SettingsView>,
    cx: &mut VisualTestContext,
    from: gpui::Pixels,
    to: gpui::Pixels,
) {
    let inside =
        |b: gpui::Bounds<gpui::Pixels>| b.left() >= from - px(0.5) && b.right() <= to + px(0.5);
    for section in Section::ALL {
        view.update(cx, |v, cx| v.show(section, cx));
        for selector in [
            "settings-section",
            "settings-nav",
            "settings-sync-now",
            "login-sign-out",
            "login-connect",
            "settings-mode-webtoon",
            "settings-fit-height",
            "language-es",
            "about-licence-0",
            "player",
            "player-mpv-change",
            "player-sub",
            "player-quality-2160",
            "player-keeps",
            "player-watched-at",
            "network-anime-folder-change",
        ] {
            if let Some(b) = drawn(cx, selector) {
                assert!(
                    inside(b),
                    "{section:?}: {selector} {b:?} not in {from:?}..{to:?}"
                );
            }
        }
    }
}

#[gpui::test]
fn on_a_wide_window_settings_are_centred_and_capped(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    cx.simulate_resize(gpui::size(px(2560.0), px(1440.0)));
    let content = drawn(cx, "settings-content").expect("drawn");
    let (left, right) = (content.left(), px(2560.0) - content.right());
    assert!((left - right).abs() <= px(1.0), "{left:?} {right:?}");
    assert!(content.size.width <= px(220.0 + 24.0 + 760.0) + px(0.5));
    let section = drawn(cx, "settings-section").unwrap();
    assert!(section.size.width <= px(760.5), "{section:?}");
    let nav = drawn(cx, "settings-nav").unwrap();
    assert!(
        nav.right() <= section.left(),
        "the list is beside the section"
    );
    sections_within(&view, cx, content.left(), content.right());
}

#[gpui::test]
fn at_the_smallest_window_settings_fit_beside_the_sidebar(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let s = services.clone();
    let settings = cx.new(|cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(s.clone(), &inbox, cx));
        let login = cx.new(|cx| LoginView::new(account, s.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(s.clone(), cx));
        let feeds = cx.new(|cx| FeedsView::new(crate::feeds::FeedsService::detached(), cx));
        SettingsView::new(s, login, folders, feeds, cx)
    });
    let screen = settings.clone();
    let (_, cx) = cx.add_window_view(move |_, _| crate::ui::layout::testing::Beside {
        left: px(232.0),
        right: px(0.0),
        screen: screen.into(),
    });
    cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
    let content = drawn(cx, "settings-content").expect("drawn");
    assert!(
        content.left() > px(232.0) && content.right() < px(880.0),
        "{content:?}"
    );
    let nav = drawn(cx, "settings-nav").unwrap();
    let section = drawn(cx, "settings-section").unwrap();
    assert!(
        nav.bottom() <= section.top(),
        "the list goes above the section"
    );
    sections_within(&settings, cx, content.left(), content.right());
}

#[gpui::test]
fn the_tracker_section_shows_the_saved_data_and_clears_it(cx: &mut TestAppContext) {
    use std::sync::Arc;

    use crate::services::{
        catalog::{Catalog, inline_runner},
        catalog_cache::DiskCache,
        fake_catalog,
        session::SharedSession,
    };
    init(cx);
    let fake = fake_catalog::shared();
    let key = fake.put_work(tracker::MediaKind::Anime, 1, "Kite Season", false);
    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::new(
        storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
    );
    let catalog = Arc::new(
        Catalog::new(
            fake.clone(),
            SharedSession::default(),
            inline_runner(),
            Arc::new(|| {}),
        )
        .keeping_in(disk),
    );
    catalog.details_tagged(key).0.unwrap();
    let services = cx.new(|_| Services::detached());
    services.update(cx, |s, _| s.set_catalog(Arc::clone(&catalog)));
    let (_view, cx) = open(&services, cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-cache-size").is_some());
    assert!(catalog.peek_details(key).is_some());
    click(cx, "settings-cache-clear");
    cx.run_until_parked();
    assert!(catalog.peek_details(key).is_none(), "emptied");
    assert!(
        cx.debug_bounds("settings-cache-size").is_some(),
        "and still shown"
    );
}

#[gpui::test]
fn without_a_tracker_there_is_no_saved_data_to_show(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (_view, cx) = open(&services, cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-cache").is_none());
}

#[gpui::test]
fn library_says_in_one_line_when_archives_are_repacked_without_a_sandbox(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    view.update(cx, |v, cx| {
        v.set_unsandboxed_check(|| true);
        v.show(Section::Library, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-repack-unsandboxed").is_some());
    let text = cx.update(|_, cx| cx.t("settings-repack-unsandboxed"));
    assert_eq!(text.as_ref(), "Archives are repacked without a sandbox");
}

#[gpui::test]
fn library_says_nothing_of_the_sandbox_when_there_is_one(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    view.update(cx, |v, cx| {
        v.set_unsandboxed_check(|| false);
        v.show(Section::Library, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-section").is_some());
    assert!(cx.debug_bounds("settings-repack-unsandboxed").is_none());
}

#[gpui::test]
fn the_sandbox_is_asked_about_once(cx: &mut TestAppContext) {
    static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (view, cx) = open(&services, cx);
    view.update(cx, |v, cx| {
        v.set_unsandboxed_check(|| {
            ASKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        });
        v.show(Section::Library, cx);
        // Asked again before the first answer came: still once.
        v.check_sandbox(cx);
        v.check_sandbox(cx);
    });
    for _ in 0..3 {
        cx.run_until_parked();
        view.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }
    cx.run_until_parked();
    assert_eq!(ASKED.load(std::sync::atomic::Ordering::SeqCst), 1);
}
