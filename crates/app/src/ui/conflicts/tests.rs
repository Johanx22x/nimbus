// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
    waiting_on(cx, |f, e| {
        fixtures::reset_while_reading(f, e);
        e.cycle(SystemTime::now());
    })
}

/// As [`waiting`], with the conflict `make` leaves.
fn waiting_on(
    cx: &mut TestAppContext,
    make: impl FnOnce(&Fixture, &mut crate::services::sync::Engine),
) -> (Fixture, Entity<Services>, Inline) {
    let f = fixtures::fixture();
    let mut e = fixtures::engine(&f, true);
    make(&f, &mut e);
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

fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn escape_closes_the_dialog_and_gives_focus_back_to_the_chip(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    // From one of its buttons, as from the dialog itself.
    press(cx, "tab");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_none()));
    assert_eq!(worker.pump(), 0, "nothing was chosen");
    let chip = root.read_with(cx, |r, cx| r.activity().read(cx).focus_handle().clone());
    assert!(cx.update(|window, _| chip.is_focused(window)));
    worker.pass();
    assert_eq!(updates(&f), Vec::<u32>::new(), "still held");
}

#[gpui::test]
fn the_choices_are_reached_with_tab_and_pressed_with_enter(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    // Keep the tracker, then Keep this device.
    press(cx, "tab");
    press(cx, "tab");
    press(cx, "enter");
    assert_eq!(worker.pump(), 1);
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_none()));
    worker.pass();
    assert_eq!(updates(&f), [3], "this device's value went");
}

#[gpui::test]
fn space_presses_a_choice_too(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (_root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    press(cx, "tab");
    press(cx, "space");
    assert_eq!(worker.pump(), 1);
    worker.pass();
    cx.run_until_parked();
    assert_eq!(updates(&f), Vec::<u32>::new(), "the tracker's was kept");
}

#[gpui::test]
fn a_conflict_that_changed_since_it_was_drawn_is_drawn_again(cx: &mut TestAppContext) {
    init(cx);
    let (f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    // A pass stored new values the dialog has not drawn yet.
    let key = fixtures::engine(&f, true).key().clone();
    let mut stored = f.store.sync_conflicts(&key).unwrap();
    stored[0].tracker.progress = 2;
    let owner = crate::services::sync::account_id(tracker::UserId(7));
    f.store
        .set_sync_conflicts(&key, &owner, stored.clone())
        .unwrap();
    click(cx, "conflict-keep-device");
    assert_eq!(worker.pump(), 1);
    cx.run_until_parked();
    assert!(
        root.read_with(cx, |r, _| r.conflict_dialog().is_some()),
        "still asking"
    );
    assert_eq!(
        services.read_with(cx, |s, _| s.status().conflicts.clone()),
        stored,
        "with the values stored now"
    );
    assert_eq!(f.store.sync_conflicts(&key).unwrap(), stored);
    // Answered as drawn now, it settles.
    click(cx, "conflict-keep-device");
    assert_eq!(worker.pump(), 1);
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_none()));
}

#[gpui::test]
fn a_removal_on_the_tracker_says_so(cx: &mut TestAppContext) {
    init(cx);
    let (_f, services, mut worker) = waiting_on(cx, fixtures::removed_while_reading);
    let (_root, cx) = root(&services, 1280.0, 800.0, cx);
    open_dialog(&mut worker, cx);
    assert!(cx.debug_bounds("conflict-removed").is_some());
}

/// An entry question about the anime 1, the score here against the
/// tracker's, for the account whose lists are shown.
fn entry_question(services: &Entity<Services>, cx: &mut VisualTestContext) {
    use domain::entry::{EntryConflict, EntryField, FieldValue, FormatScore, ScoreFormat};
    let owner = services.read_with(cx, |s, _| s.remote().owner);
    let key = crate::services::entry::entry_key(tracker::sync::WorkKey {
        kind: tracker::MediaKind::Anime,
        id: tracker::RemoteId(1),
    });
    let score = |t| FieldValue::Score(FormatScore::new(ScoreFormat::Point10Decimal, t));
    let edits = crate::services::entry::EntryEdits {
        owner,
        score_format: Some(ScoreFormat::Point10Decimal),
        conflicts: vec![EntryConflict {
            key,
            field: EntryField::Score,
            base: score(70),
            device: score(85),
            device_at: domain::time::Timestamp::from_system_time(SystemTime::now()),
            tracker: score(60),
            tracker_entry: None,
            tracker_at: None,
        }],
        ..crate::services::entry::EntryEdits::default()
    };
    services.update(cx, |s, cx| {
        s.apply(Event::Entries(std::sync::Arc::new(edits)), cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn an_entry_question_shows_both_values_and_settles_with_a_choice(cx: &mut TestAppContext) {
    init(cx);
    let (_f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    // A pass reads the account's lists, so they are shown.
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    entry_question(&services, cx);
    assert_eq!(
        services.read_with(cx, |s, _| s.entry_conflicts().len()),
        1,
        "the account's question"
    );
    open_dialog(&mut worker, cx);
    assert!(cx.debug_bounds("conflict-entry-row").is_some());
    assert!(cx.debug_bounds("conflict-entry-field").is_some());
    // The reading question first, then the entry's.
    let reading = bounds(cx, "conflict-row");
    let entry = bounds(cx, "conflict-entry-row");
    assert!(reading.bottom() <= entry.top());
    click(cx, "conflict-entry-keep-device");
    assert_eq!(worker.pump(), 1, "the choice went to the worker");
    assert!(root.read_with(cx, |r, _| r.conflict_dialog().is_some()));
}

#[gpui::test]
fn an_entry_questions_choices_are_reached_with_tab(cx: &mut TestAppContext) {
    init(cx);
    let (_f, services, mut worker) = waiting(cx);
    let (root, cx) = root(&services, 1280.0, 800.0, cx);
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    entry_question(&services, cx);
    open_dialog(&mut worker, cx);
    // Past the reading question's two choices, to the entry's second.
    for _ in 0..4 {
        press(cx, "tab");
    }
    press(cx, "enter");
    assert_eq!(worker.pump(), 1, "the choice went to the worker");
    cx.run_until_parked();
    assert_eq!(
        services.read_with(cx, |s, _| s.entry_conflicts().len()),
        0,
        "the entry's question settled"
    );
    assert!(
        root.read_with(cx, |r, _| r.conflict_dialog().is_some()),
        "the reading question still waits"
    );
}

#[gpui::test]
fn an_entry_question_names_a_work_no_longer_listed(cx: &mut TestAppContext) {
    init(cx);
    let (_f, services, mut worker) = waiting(cx);
    let (_root, cx) = root(&services, 1280.0, 800.0, cx);
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    // The work page read it, though the lists do not hold it.
    let media = tracker::fake::entry(
        tracker::MediaKind::Anime,
        1,
        "Paper Lantern Road",
        tracker::ListStatus::Planning,
        0,
    )
    .media;
    services.update(cx, |s, _| s.note_work(&media));
    entry_question(&services, cx);
    open_dialog(&mut worker, cx);
    assert!(
        cx.debug_bounds("conflict-entry-title:Paper Lantern Road")
            .is_some(),
        "named from the page"
    );
}
