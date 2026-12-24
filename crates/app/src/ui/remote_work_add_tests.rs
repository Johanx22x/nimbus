// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Adding a work that is not in the lists from its page: through the
//! outbox and the sync worker, shown at once, rolled back when refused.

use std::{sync::Arc, time::Duration};

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use tracker::{Error, ListStatus, MediaKind, RemoteId, fake::FakeWrite, sync::WorkKey};

use super::*;
use crate::{
    nav,
    services::{
        Config,
        catalog::{Catalog, inline_runner, tests::session},
        fake_catalog,
        library::{self as lib},
        session::{Fixed, SharedSession},
        sync::{self, tests as fixtures},
        worker::Inline,
    },
};

/// The page over services with the sync worker run by hand, signed in or
/// not, open on the anime 40, which no list holds.
struct Rig<'a> {
    f: fixtures::Fixture,
    view: Entity<RemoteWorkView>,
    services: Entity<Services>,
    worker: Inline,
    key: WorkKey,
    cx: &'a mut VisualTestContext,
}

fn rig(cx: &mut TestAppContext, signed_in: bool) -> Rig<'_> {
    crate::ui::library::tests::init(cx);
    let f = fixtures::fixture();
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(Fixed(signed_in.then(fixtures::token))),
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
    let pages = fake_catalog::shared();
    let key = pages.put_work(MediaKind::Anime, 40, "Paper Harbour", false);
    let shared = SharedSession::default();
    shared.set(Some(session(Some(false))));
    let catalog = Arc::new(Catalog::new(
        pages,
        shared,
        inline_runner(),
        Arc::new(|| {}),
    ));
    services.update(cx, |s, _| s.set_catalog(catalog));
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let s = services.clone();
    let view = cx.new(|cx| RemoteWorkView::new(s, images, cx));
    let screen = view.clone();
    let (_, cx) = cx.add_window_view(move |_, _| crate::ui::layout::testing::Beside {
        left: px(0.0),
        right: px(0.0),
        screen: screen.into(),
    });
    cx.simulate_resize(gpui::size(px(1400.0), px(900.0)));
    view.update(cx, |v, cx| v.open(key, "Discover".into(), cx));
    cx.run_until_parked();
    let mut r = Rig {
        f,
        view,
        services,
        worker,
        key,
        cx,
    };
    r.draw();
    r
}

impl Rig<'_> {
    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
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

    /// Lets the worker take what the page asked and answer it.
    fn worker_answers(&mut self) {
        self.worker.pump();
        self.draw();
    }

    fn pass(&mut self) {
        self.worker.pass();
        self.draw();
    }

    fn adds(&self) -> Vec<domain::outbox::OutboxEntry> {
        let key = sync::tracker_key(self.f.fake.as_ref());
        self.f
            .store
            .outbox_dequeue(&key, 10)
            .unwrap()
            .into_iter()
            .filter(|o| o.adds)
            .collect()
    }

    /// The status the Library, Home and the palette list the work under.
    fn listed_as(&self) -> Option<ListStatus> {
        let key = self.key;
        self.services.read_with(self.cx, |s, _| {
            lib::items(s.local(), s.remote(), nav::MediaKind::Anime)
                .into_iter()
                .find(|i| i.remote == Some(key))
                .map(|i| i.status)
        })
    }
}

#[gpui::test]
fn adding_queues_one_planning_change_and_the_lists_show_it_at_once(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    assert!(r.shown("remote-work-not-listed"));
    assert_eq!(r.listed_as(), None);
    let writes = r.f.fake.writes().len();

    r.click("remote-work-add-planning");
    // Before the worker has even seen it: the page and the lists.
    assert!(r.shown("remote-work-status"), "In lists · Planning");
    assert!(!r.shown("remote-work-not-listed"));
    assert!(
        !r.shown("remote-work-add-planning"),
        "nothing more to click"
    );
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));

    r.worker_answers();
    let adds = r.adds();
    assert_eq!(adds.len(), 1, "{adds:?}");
    assert_eq!(
        adds[0].update.status,
        Some(domain::tracker::ListStatus::Planning)
    );
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));

    r.pass();
    assert_eq!(r.adds().len(), 0, "sent");
    let sent: Vec<_> = r.f.fake.writes()[writes..].to_vec();
    assert!(
        matches!(
            sent.as_slice(),
            [FakeWrite::UpdateEntry(u)]
                if u.media == RemoteId(40) && u.status == Some(ListStatus::Planning)
        ),
        "{sent:?}"
    );
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));
    assert!(r.shown("remote-work-status"));
}

#[gpui::test]
fn asking_twice_before_the_worker_answers_queues_one_add(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    // As a double click: the second ask comes before any redraw.
    r.view.update(r.cx, |v, cx| {
        v.add(ListStatus::Planning, cx);
        v.add(ListStatus::Planning, cx);
    });
    r.worker_answers();
    r.view.update(r.cx, |v, cx| v.add(ListStatus::Planning, cx));
    r.worker_answers();
    assert_eq!(r.adds().len(), 1);
    let entries = r.services.read_with(r.cx, |s, _| {
        s.remote()
            .entries
            .iter()
            .filter(|e| e.media.id == RemoteId(40))
            .count()
    });
    assert_eq!(entries, 1, "shown once");
}

#[gpui::test]
fn the_menu_adds_with_another_status(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    let select = r.view.read_with(r.cx, |v, _| v.add_as.clone());
    // The first option: Watching.
    select.update(r.cx, |s, cx| s.pick(0, cx));
    r.draw();
    assert_eq!(r.listed_as(), Some(ListStatus::Current));
    r.worker_answers();
    assert_eq!(
        r.adds()[0].update.status,
        Some(domain::tracker::ListStatus::Current)
    );
}

#[gpui::test]
fn offline_the_add_waits_and_goes_once_the_tracker_answers(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    r.f.fake.set_offline(true);
    r.click("remote-work-add-planning");
    r.worker_answers();
    r.pass();
    assert_eq!(r.adds().len(), 1, "kept for later");
    assert_eq!(r.listed_as(), Some(ListStatus::Planning), "still shown");
    assert!(r.shown("remote-work-status"));
    r.f.fake.set_offline(false);
    r.pass();
    assert_eq!(r.adds().len(), 0);
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));
}

#[gpui::test]
fn a_refused_add_comes_off_the_lists_and_the_page_says_why(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    r.f.fake.refuse_updates(
        RemoteId(40),
        Error::Server {
            status: 400,
            message: "refused".into(),
        },
    );
    r.click("remote-work-add-planning");
    r.worker_answers();
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));
    r.pass();
    assert_eq!(r.listed_as(), None, "rolled back");
    assert_eq!(r.adds().len(), 0);
    assert!(r.shown("remote-work-not-listed"));
    assert!(r.shown("remote-work-add-failure:Refused"));
    // Back in the lists (added on the site): the note stays until the
    // user dismisses it.
    r.f.fake.put_entry(tracker::fake::entry(
        MediaKind::Anime,
        40,
        "Paper Harbour",
        ListStatus::Current,
        2,
    ));
    r.pass();
    assert_eq!(r.listed_as(), Some(ListStatus::Current));
    assert!(r.shown("remote-work-add-failure:Refused"));
    r.click("remote-work-add-dismiss");
    assert!(!r.shown("remote-work-add-failure:Refused"));
    r.f.fake.remove_entry(MediaKind::Anime, RemoteId(40));
    r.pass();
    // It can be tried again, which clears the message.
    r.f.fake.clear_refusals();
    r.click("remote-work-add-planning");
    assert!(!r.shown("remote-work-add-failure:Refused"));
    r.worker_answers();
    r.pass();
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));
}

#[gpui::test]
fn signed_out_the_action_is_disabled_with_the_reason(cx: &mut TestAppContext) {
    let mut r = rig(cx, false);
    assert!(r.shown("remote-work-not-listed"));
    assert!(!r.shown("remote-work-add-planning"));
    assert!(r.shown("remote-work-add-disabled"));
    assert!(r.shown("remote-work-add-reason"));
    r.click("remote-work-add-disabled");
    r.view.update(r.cx, |v, cx| v.add(ListStatus::Planning, cx));
    r.worker_answers();
    r.pass();
    assert_eq!(r.adds().len(), 0, "nothing queued");
    assert_eq!(r.listed_as(), None);
}

#[gpui::test]
fn an_adult_work_offers_no_add_for_an_account_without_adult_works(cx: &mut TestAppContext) {
    let r = rig(cx, true);
    let media = tracker::Media {
        is_adult: None,
        ..tracker::fake::entry(MediaKind::Anime, 41, "Unknown", ListStatus::Planning, 0).media
    };
    let blocked = r.services.read_with(r.cx, |s, _| s.can_add(&media));
    assert_eq!(blocked, Err(AddBlocked::Hidden));
}

#[gpui::test]
fn the_refusal_note_goes_when_the_user_leaves_the_work(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    r.f.fake.refuse_updates(RemoteId(40), Error::NotFound);
    r.click("remote-work-add-planning");
    r.worker_answers();
    r.pass();
    assert!(r.shown("remote-work-add-failure:Refused"));
    r.view.update(r.cx, |v, cx| v.set_visible(false, cx));
    r.view.update(r.cx, |v, cx| v.set_visible(true, cx));
    r.draw();
    assert!(!r.shown("remote-work-add-failure:Refused"));
}

#[gpui::test]
fn the_services_send_one_add_for_a_double_click(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    let add = r.view.read_with(r.cx, |v, cx| {
        let PageState::Ready(d) = v.state() else {
            panic!("shown")
        };
        let owner = v.services.read(cx).account().unwrap();
        ListAdd {
            media: d.card.media.clone(),
            status: ListStatus::Planning,
            cover: None,
            banner: None,
            owner,
        }
    });
    r.services.update(r.cx, |s, cx| {
        s.add_to_list(&add, cx);
        s.add_to_list(&add, cx);
    });
    assert_eq!(r.worker.pump(), 1, "one command reached the worker");
}

#[gpui::test]
fn an_add_the_worker_could_not_queue_comes_off_with_its_reason(cx: &mut TestAppContext) {
    let mut r = rig(cx, true);
    // Built for another account's lists: the worker refuses it.
    let add = r.view.read_with(r.cx, |v, _| {
        let PageState::Ready(d) = v.state() else {
            panic!("shown")
        };
        ListAdd {
            media: d.card.media.clone(),
            status: ListStatus::Planning,
            cover: None,
            banner: None,
            owner: tracker::UserId(99),
        }
    });
    r.services.update(r.cx, |s, cx| s.add_to_list(&add, cx));
    r.draw();
    assert_eq!(r.listed_as(), Some(ListStatus::Planning), "shown at once");
    r.worker_answers();
    assert_eq!(r.listed_as(), None, "taken back");
    assert_eq!(r.adds().len(), 0);
    let failure = r.services.read_with(r.cx, |s, _| s.add_failure(r.key));
    assert_eq!(failure, Some(AddFailure::SignedOut));
    assert!(r.shown("remote-work-add-failure:SignedOut"));
    assert!(r.shown("remote-work-not-listed"));
}

/// The rig with the work in the lists: added from the page, answered and
/// sent.
fn listed_rig(cx: &mut TestAppContext) -> Rig<'_> {
    let mut r = rig(cx, true);
    r.click("remote-work-add-planning");
    r.worker_answers();
    r.pass();
    assert_eq!(r.listed_as(), Some(ListStatus::Planning));
    r
}

fn view_of(r: &Rig<'_>) -> Option<crate::services::entry::EntryView> {
    let key = r.key;
    r.services.read_with(r.cx, |s, _| s.entry_view(key))
}

#[gpui::test]
fn the_header_edits_the_entry_at_once(cx: &mut TestAppContext) {
    let mut r = listed_rig(cx);
    assert!(r.shown("entry-controls"), "the entry's controls");
    assert!(!r.shown("remote-work-add-planning"));
    r.click("entry-progress-plus");
    // Shown before the worker has seen it, with its side effect.
    let v = view_of(&r).expect("the entry");
    assert_eq!(v.values.progress, 1);
    assert_eq!(v.values.status, Some(domain::tracker::ListStatus::Current));
    assert!(v.values.started.is_some(), "the start date filled");
    assert_eq!(r.listed_as(), Some(ListStatus::Current), "the lists too");
    r.worker_answers();
    assert_eq!(view_of(&r).map(|v| v.values.progress), Some(1));
}

#[gpui::test]
fn the_heart_marks_the_work_a_favourite(cx: &mut TestAppContext) {
    let mut r = listed_rig(cx);
    let key = r.key;
    let before = r.services.read_with(r.cx, |s, _| s.favourite(key, None));
    let header = r.view.read_with(r.cx, |v, _| v.entry_header().clone());
    header.update(
        r.cx,
        super::super::entry::header::EntryHeader::toggle_favourite,
    );
    r.draw();
    let after = r.services.read_with(r.cx, |s, _| s.favourite(key, None));
    assert_ne!(after, before);
    assert_eq!(after, Some(!before.unwrap_or(false)));
}

#[gpui::test]
fn a_removal_undone_within_the_window_keeps_the_entry(cx: &mut TestAppContext) {
    let mut r = listed_rig(cx);
    let key = r.key;
    let until = r
        .services
        .update(r.cx, |s, cx| s.delete_entry(key, cx))
        .expect("removed");
    assert!(until > std::time::SystemTime::now());
    r.draw();
    assert_eq!(r.listed_as(), None, "gone from the lists at once");
    assert!(r.shown("remote-work-not-listed"));
    assert!(r.services.update(r.cx, |s, cx| s.undo_delete(key, cx)));
    r.draw();
    assert_eq!(r.listed_as(), Some(ListStatus::Planning), "back at once");
    assert!(r.shown("entry-controls"));
    r.worker_answers();
    r.pass();
    assert_eq!(r.listed_as(), Some(ListStatus::Planning), "never removed");
    assert!(view_of(&r).is_some_and(|v| v.deleting.is_none()));
}

#[gpui::test]
fn the_entry_controls_fit_the_header_at_any_window(cx: &mut TestAppContext) {
    let mut r = listed_rig(cx);
    for (w, h) in [(880.0, 600.0), (2560.0, 1440.0)] {
        r.cx.simulate_resize(gpui::size(px(w), px(h)));
        r.draw();
        r.draw();
        let info = r.cx.debug_bounds("work-info").expect("the details");
        let top = r.cx.debug_bounds("work-top").expect("the header");
        for part in [
            "entry-controls",
            "entry-lists",
            "entry-edit",
            "entry-progress-plus",
        ] {
            let b =
                r.cx.debug_bounds(part)
                    .unwrap_or_else(|| panic!("{w}x{h}: {part} is drawn"));
            assert!(
                b.left() >= info.left() - px(0.5) && b.right() <= info.right() + px(0.5),
                "{w}x{h}: {part} {b:?} outside {info:?}"
            );
            assert!(b.right() <= px(w), "{w}x{h}: {part} past the window");
        }
        if w > 2000.0 {
            let margins = (top.left(), px(w) - top.right());
            assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
        }
    }
}

#[gpui::test]
fn a_removal_waiting_to_go_leaves_the_header_without_the_entry(cx: &mut TestAppContext) {
    let mut r = listed_rig(cx);
    let key = r.key;
    r.services
        .update(r.cx, |s, cx| s.delete_entry(key, cx))
        .expect("removed");
    r.draw();
    // The services still list it while the removal waits; the header
    // does not offer it.
    assert!(view_of(&r).is_some_and(|v| v.listed && v.deleting.is_some()));
    let header = r.view.read_with(r.cx, |v, _| v.entry_header().clone());
    assert!(
        header.read_with(r.cx, |h, _| h.data().is_some_and(|d| d.entry.is_none())),
        "no entry to edit"
    );
    assert!(!r.shown("entry-controls"));
    assert!(!r.shown("entry-progress-plus"));
}

#[gpui::test]
fn a_refused_edit_says_why_until_dismissed(cx: &mut TestAppContext) {
    use crate::services::{
        entry::{EditRefusal, Refused},
        worker::Event,
    };
    let mut r = listed_rig(cx);
    let key = r.key;
    r.services.update(r.cx, |s, cx| {
        s.apply(
            Event::EditRefused(EditRefusal {
                key,
                fields: vec![domain::entry::EntryField::Progress],
                why: Refused::ListGone,
            }),
            cx,
        );
    });
    r.draw();
    assert!(r.shown("entry-refusal:entry-refused-list-gone"));
    r.click("entry-refusal-dismiss");
    r.draw();
    assert!(!r.shown("entry-refusal:entry-refused-list-gone"));
    assert!(
        r.services
            .read_with(r.cx, |s, _| s.edit_refusal(key).is_none())
    );
}
