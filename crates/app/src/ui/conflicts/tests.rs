// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, SystemTime};

use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size,
};
use tracker::fake::FakeWrite;

use crate::{
    i18n::I18n,
    images::ImageCache,
    prefs::Prefs,
    services::{
        Config, Services,
        session::Fixed,
        sync::tests::{self as fixtures, Fixture},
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

/// A library whose "Lantern Atlas" waits for the user: read to 3 here,
/// reset to 0 on the tracker. Services start over it, as a new run.
fn waiting(cx: &mut TestAppContext) -> (Fixture, Entity<Services>, Inline) {
    let f = fixtures::fixture();
    let mut e = fixtures::engine(&f, true);
    fixtures::reset_while_reading(&f, &mut e);
    e.cycle(SystemTime::now());
    assert_eq!(e.current_status().conflicts.len(), 1);
    drop(e);
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(Fixed(Some(fixtures::token()))),
        folders: Vec::new(),
        backup_dir: f.backups.clone(),
        debounce: Duration::ZERO,
    };
    let mut worker = None;
    let services = cx.new(|cx| {
        let (s, w) = Services::start_inline(config, cx);
        worker = w;
        s
    });
    (f, services, worker.unwrap())
}

fn root<'a>(
    services: &Entity<Services>,
    width: f32,
    height: f32,
    cx: &'a mut TestAppContext,
) -> (Entity<AppRoot>, &'a mut VisualTestContext) {
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let services = services.clone();
    let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
    cx.simulate_resize(size(px(width), px(height)));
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

/// Opens the dialog the way the user does: the chip, then the entry.
/// What the screens asked of the worker at start is handled first.
fn open_dialog(worker: &mut Inline, cx: &mut VisualTestContext) {
    worker.pump();
    cx.run_until_parked();
    click(cx, "activity-chip");
    click(cx, "activity-needs-you");
}

fn updates(f: &Fixture) -> Vec<u32> {
    f.fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) => u.progress.map(|p| p.count),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn the_activity_entry_shows_while_a_change_needs_the_user(cx: &mut TestAppContext) {
    init(cx);
    let (_f, services, _worker) = waiting(cx);
    let (_root, cx) = root(&services, 1280.0, 800.0, cx);
    // Known from the database at start, before any pass.
    assert!(cx.debug_bounds("activity-needs-you-dot").is_some());
    click(cx, "activity-chip");
    assert!(cx.debug_bounds("activity-needs-you").is_some());

    // Settled elsewhere: the entry and the dot go.
    services.update(cx, |s, cx| {
        let mut status = s.status().clone();
        status.conflicts.clear();
        s.apply(Event::Status(status), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("activity-needs-you").is_none());
    assert!(cx.debug_bounds("activity-needs-you-dot").is_none());
}

#[gpui::test]
fn keeping_this_device_sends_its_value_and_closes_the_dialog(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_some()));
    assert!(cx.debug_bounds("conflict-row").is_some());
    click(cx, "conflict-keep-device");
    assert_eq!(worker.pump(), 1);
    cx.run_until_parked();
    assert!(
        root.read_with(cx, |r, _| r.conflict_dialog().is_none()),
        "nothing left to decide"
    );
    assert!(cx.debug_bounds("activity-needs-you-dot").is_none());
    worker.pass();
    assert_eq!(updates(&f), [3]);
}

#[gpui::test]
fn keeping_the_tracker_sends_nothing(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    click(cx, "conflict-keep-tracker");
    assert_eq!(worker.pump(), 1);
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_none()));
    worker.pass();
    cx.run_until_parked();
    assert_eq!(updates(&f), Vec::<u32>::new());
    assert_eq!(
        services.read_with(cx, |s, _| s.status().pending),
        0,
        "the held change was dropped"
    );
}

#[gpui::test]
fn later_closes_the_dialog_and_keeps_the_question(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    click(cx, "conflict-later");
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_none()));
    assert_eq!(worker.pump(), 0, "nothing was chosen");
    worker.pass();
    cx.run_until_parked();
    assert_eq!(updates(&f), Vec::<u32>::new(), "still held");
    assert!(cx.debug_bounds("activity-needs-you-dot").is_some());
}

/// The dialog is centred and within the window, at the largest and the
/// smallest window size.
#[gpui::test]
fn the_dialog_is_centred_and_fits_at_any_size(cx: &mut TestAppContext) {
    init(cx);
    for (w, h) in [(2560.0, 1440.0), (880.0, 600.0)] {
        let (_f, services, mut worker) = waiting(cx);
        let (_root, vcx) = root(&services, w, h, cx);
        open_dialog(&mut worker, vcx);
        let dialog = bounds(vcx, "conflict-dialog");
        let window = bounds(vcx, "conflict-backdrop");
        let left = dialog.left() - window.left();
        let right = window.right() - dialog.right();
        assert!(
            (left - right).abs() <= px(1.0),
            "{w}x{h}: centred ({left:?} against {right:?})"
        );
        assert!(dialog.left() >= window.left() && dialog.right() <= window.right());
        assert!(dialog.top() >= window.top() && dialog.bottom() <= window.bottom());
        assert!(
            dialog.size.width <= super::CONFLICT_DIALOG_MAX,
            "{w}x{h}: it does not stretch"
        );
        for side in ["conflict-keep-device", "conflict-keep-tracker"] {
            let b = bounds(vcx, side);
            assert!(
                b.right() <= dialog.right() && b.left() >= dialog.left(),
                "{w}x{h}: {side}"
            );
        }
    }
}
