// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Edit entry" dialog and the undo line as the root hosts them,
//! over services with the sync worker run by hand.

use std::time::Duration;

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use tracker::{MediaKind, RemoteId, sync::WorkKey as RemoteKey};

use super::host::OpenEntryDialog;
use crate::{
    i18n::I18n,
    images::ImageCache,
    prefs::Prefs,
    services::{
        Config, Services,
        entry::UNDO_WINDOW,
        session::Fixed,
        sync::tests::{self as fixtures, Fixture},
        worker::Inline,
    },
    settings::SettingsStore,
    theme::Theme,
    ui::root::AppRoot,
};

/// The fixture's anime, which the lists hold as Planning.
const KEY: RemoteKey = RemoteKey {
    kind: MediaKind::Anime,
    id: RemoteId(11),
};

struct Rig<'a> {
    _f: Fixture,
    services: Entity<Services>,
    root: Entity<AppRoot>,
    worker: Inline,
    cx: &'a mut VisualTestContext,
}

fn rig(cx: &mut TestAppContext) -> Rig<'_> {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
        cx.bind_keys(crate::ui::focus_key_bindings());
    });
    let f = fixtures::fixture();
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
    let mut worker = worker.expect("a tracker is configured");
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let s = services.clone();
    let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, s, window, cx));
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    cx.run_until_parked();
    Rig {
        _f: f,
        services,
        root,
        worker,
        cx,
    }
}

impl Rig<'_> {
    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn click(&mut self, selector: &'static str) {
        let at = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
            .center();
        self.cx.simulate_click(at, Modifiers::none());
        self.draw();
    }

    fn open(&mut self) {
        let root = self.root.clone();
        self.cx.update(|window, cx| {
            root.update(cx, |r, cx| {
                r.open_entry_dialog(
                    OpenEntryDialog {
                        key: KEY,
                        title: "Salt Road".into(),
                        cover: None,
                    },
                    window,
                    cx,
                );
            });
        });
        self.draw();
    }

    fn progress(&self) -> Option<u32> {
        self.services
            .read_with(self.cx, |s, _| s.entry_view(KEY))
            .filter(|v| v.listed && v.deleting.is_none())
            .map(|v| v.values.progress)
    }

    fn listed(&self) -> bool {
        self.progress().is_some()
    }
}

#[gpui::test]
fn save_sends_the_dialogs_edits_and_closes_it(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    assert!(r.listed(), "the fixture's anime is in the lists");
    r.open();
    assert!(r.root.read_with(r.cx, |r, _| r.entry_dialog().is_some()));
    assert!(r.cx.debug_bounds("entry-dialog-backdrop").is_some());
    r.click("entry-dialog-progress-plus");
    r.click("entry-dialog-progress-plus");
    assert_eq!(r.progress(), Some(0), "nothing sent before Save");
    r.click("entry-save:true");
    assert!(r.root.read_with(r.cx, |r, _| r.entry_dialog().is_none()));
    assert_eq!(r.progress(), Some(2), "shown at once");
    r.worker.pump();
    r.draw();
    assert_eq!(r.progress(), Some(2));
}

#[gpui::test]
fn a_removal_offers_undo_for_ten_seconds(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-delete");
    r.click("entry-delete-yes");
    assert!(!r.listed(), "gone at once");
    assert!(r.cx.debug_bounds("entry-undo-bar").is_some());
    r.click("entry-undo");
    assert!(r.listed(), "back at once");
    assert!(r.cx.debug_bounds("entry-undo-bar").is_none());
    r.worker.pump();
    r.worker.pass();
    r.draw();
    assert!(r.listed(), "never removed");
}

#[gpui::test]
fn the_undo_line_goes_when_the_window_ends(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-delete");
    r.click("entry-delete-yes");
    assert!(r.root.read_with(r.cx, |r, _| r.undo_bar().is_some()));
    r.cx.executor()
        .advance_clock(UNDO_WINDOW + Duration::from_secs(1));
    r.draw();
    assert!(r.root.read_with(r.cx, |r, _| r.undo_bar().is_none()));
    assert!(!r.listed(), "still removed");
}

#[gpui::test]
fn escape_closes_the_dialog_without_sending(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-dialog-progress-plus");
    r.cx.simulate_keystrokes("escape");
    r.draw();
    assert!(r.root.read_with(r.cx, |r, _| r.entry_dialog().is_none()));
    assert_eq!(r.progress(), Some(0));
}

#[gpui::test]
fn the_undo_line_sits_over_the_screen_with_focus_on_undo(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-delete");
    r.click("entry-delete-yes");
    r.draw();
    let bar = r.cx.debug_bounds("entry-undo-bar").expect("the undo line");
    let screen = r.cx.debug_bounds("screen").expect("the screen");
    assert!(
        bar.left() >= screen.left() && bar.right() <= screen.right(),
        "{bar:?} clear of the sidebar, in {screen:?}"
    );
    let undo = r
        .root
        .read_with(r.cx, |r, _| r.undo_bar().cloned())
        .unwrap();
    assert!(
        r.cx.update(|w, cx| undo.read(cx).focused(w)),
        "Undo has focus"
    );
    r.cx.simulate_keystrokes("escape");
    r.draw();
    assert!(r.root.read_with(r.cx, |r, _| r.undo_bar().is_none()));
    assert!(!r.listed(), "dismissed, still removed");
}

#[gpui::test]
fn planning_one_more_and_back_to_planning_saves_as_shown(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-dialog-progress-plus");
    let dialog = r
        .root
        .read_with(r.cx, |r, _| r.entry_dialog().cloned())
        .unwrap();
    dialog.update(r.cx, |d, cx| {
        d.set_status(tracker::ListStatus::Planning, cx);
    });
    let shown = dialog.read_with(r.cx, |d, _| d.draft().clone());
    r.click("entry-save:true");
    let view = r
        .services
        .read_with(r.cx, |s, _| s.entry_view(KEY))
        .unwrap();
    assert_eq!(
        view.values, shown,
        "the services hold what the dialog showed"
    );
    assert_eq!(
        view.values.status,
        Some(domain::tracker::ListStatus::Planning)
    );
}

#[gpui::test]
fn a_save_on_an_entry_removed_meanwhile_keeps_the_dialog_and_says_why(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-dialog-progress-plus");
    r.services
        .update(r.cx, |s, cx| s.delete_entry(KEY, cx))
        .expect("removed");
    r.draw();
    r.click("entry-save:true");
    assert!(
        r.root.read_with(r.cx, |r, _| r.entry_dialog().is_some()),
        "still open"
    );
    assert!(
        r.cx.debug_bounds("entry-dialog-error:entry-blocked-deleting")
            .is_some()
    );
    let dialog = r
        .root
        .read_with(r.cx, |r, _| r.entry_dialog().cloned())
        .unwrap();
    assert_eq!(dialog.read_with(r.cx, |d, _| d.draft().progress), 1, "kept");
}

#[gpui::test]
fn a_progress_moved_meanwhile_asks_which_to_keep(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.open();
    r.click("entry-dialog-progress-plus");
    r.click("entry-dialog-progress-plus");
    // The header, or a sync, moved it to 5 behind the dialog.
    r.services
        .update(r.cx, |s, cx| {
            s.edit_entry(KEY, &domain::entry::EntryChange::Progress(5), cx)
        })
        .expect("sent");
    r.draw();
    r.click("entry-save:true");
    assert!(r.cx.debug_bounds("entry-progress-question").is_some());
    assert_eq!(r.progress(), Some(5), "nothing sent before the answer");
    r.click("entry-keep-mine");
    assert!(r.root.read_with(r.cx, |r, _| r.entry_dialog().is_none()));
    assert_eq!(r.progress(), Some(2), "the dialog's count");
}
