// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "+1" on Home's in-progress cards, over services with the sync
//! worker run by hand and the fake tracker.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use tracker::{
    ListStatus, MediaKind, RemoteId,
    fake::{self, FakeWrite},
    sync::WorkKey as RemoteKey,
};

use super::HomeView;
use crate::{
    images::ImageCache,
    services::{
        Config, Services,
        entry::EditBlocked,
        home::FixedAiring,
        search::NoSearch,
        session::Fixed,
        sync::tests::{self as fixtures, Fixture},
        upstream::Upstream,
        worker::Inline,
    },
    ui::{Navigate, library::tests::init},
};

/// The fixture's "Kite Season": Current, 12 episodes.
const KITE: RemoteKey = RemoteKey {
    kind: MediaKind::Anime,
    id: RemoteId(12),
};

struct Rig<'a> {
    f: Fixture,
    services: Entity<Services>,
    view: Entity<HomeView>,
    worker: Option<Inline>,
    cx: &'a mut VisualTestContext,
}

/// Home over the fixture, with "Kite Season" at `kite` episodes, signed
/// in or not.
fn rig(cx: &mut TestAppContext, kite: u32, signed_in: bool) -> Rig<'_> {
    rig_with(cx, kite, signed_in, |_| {})
}

/// [`rig`], with "Kite Season"'s entry changed by `adjust` first.
fn rig_with(
    cx: &mut TestAppContext,
    kite: u32,
    signed_in: bool,
    adjust: impl FnOnce(&mut tracker::ListEntry),
) -> Rig<'_> {
    init(cx);
    cx.update(|cx| {
        cx.set_global(Upstream {
            airing: Arc::new(FixedAiring(Vec::new())),
            search: Arc::new(NoSearch),
        });
    });
    let f = fixtures::fixture();
    let mut entry = fake::entry(
        MediaKind::Anime,
        12,
        "Kite Season",
        ListStatus::Current,
        kite,
    );
    adjust(&mut entry);
    f.fake.put_entry(entry);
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
    if let Some(w) = worker.as_mut() {
        w.pump();
        w.pass();
    }
    cx.run_until_parked();
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let s = services.clone();
    let (view, cx) = cx.add_window_view(|window, cx| HomeView::new(s, images, window, cx));
    cx.simulate_resize(size(px(1600.0), px(2400.0)));
    view.update(cx, |v, cx| v.set_visible(true, cx));
    cx.run_until_parked();
    Rig {
        f,
        services,
        view,
        worker,
        cx,
    }
}

impl Rig<'_> {
    fn click(&mut self, selector: &'static str) {
        let at = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
            .center();
        self.cx.simulate_click(at, Modifiers::none());
        self.cx.run_until_parked();
    }

    /// Lets the worker take the queued edits and run a pass that sends
    /// them.
    fn pump(&mut self) {
        let worker = self.worker.as_mut().expect("signed in");
        worker.pump();
        worker.pass();
        self.cx.run_until_parked();
    }

    /// Kite Season's progress as the services show it.
    fn progress(&self) -> Option<u32> {
        self.services
            .read_with(self.cx, |s, _| s.entry_view(KITE))
            .map(|v| v.values.progress)
    }

    /// The anime cards' titles and counts, in order.
    fn anime(&self) -> Vec<(String, u32)> {
        self.view.read_with(self.cx, |v, _| {
            v.anime
                .iter()
                .map(|c| (c.item.title.clone(), c.item.progress))
                .collect()
        })
    }

    /// What was saved on the tracker for Kite Season.
    fn saves(&self) -> Vec<tracker::EntryWrite> {
        self.f
            .fake
            .writes()
            .into_iter()
            .filter_map(|w| match w {
                FakeWrite::SaveEntry(w) if w.media == KITE.id => Some(w),
                _ => None,
            })
            .collect()
    }

    /// Records the routes Home asks for.
    fn routes(&mut self) -> Arc<Mutex<Vec<crate::nav::Route>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        let view = self.view.clone();
        self.cx.update(|_, cx| {
            cx.subscribe(&view, move |_, Navigate(route), _| {
                into.lock().unwrap().push(*route);
            })
            .detach();
        });
        seen
    }
}

#[gpui::test]
fn one_click_sends_one_progress_edit_and_shows_it_at_once(cx: &mut TestAppContext) {
    let mut r = rig(cx, 3, true);
    assert_eq!(r.anime(), [("Kite Season".to_owned(), 3)]);
    let routes = r.routes();
    r.click("anime-ip-plus-0");
    assert_eq!(r.progress(), Some(4), "queued");
    assert_eq!(
        r.anime(),
        [("Kite Season".to_owned(), 4)],
        "the card at once"
    );
    assert!(routes.lock().unwrap().is_empty(), "the work did not open");
    assert!(r.saves().is_empty(), "nothing sent before the worker runs");
    r.pump();
    let saves = r.saves();
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(saves[0].progress, Some(4));
    assert_eq!(saves[0].status, None, "no side effect below the total");
    assert_eq!(
        r.f.fake
            .listed(MediaKind::Anime, KITE.id)
            .map(|e| e.progress.count),
        Some(4)
    );
}

#[gpui::test]
fn a_refused_edit_rolls_the_card_back(cx: &mut TestAppContext) {
    let mut r = rig(cx, 3, true);
    r.f.fake
        .refuse_updates(KITE.id, tracker::Error::Invalid("not accepted"));
    r.click("anime-ip-plus-0");
    assert_eq!(r.anime(), [("Kite Season".to_owned(), 4)]);
    r.pump();
    assert_eq!(r.progress(), Some(3), "rolled back");
    assert_eq!(r.anime(), [("Kite Season".to_owned(), 3)]);
}

#[gpui::test]
fn reaching_the_total_completes_the_work(cx: &mut TestAppContext) {
    let mut r = rig(cx, 11, true);
    r.click("anime-ip-plus-0");
    assert_eq!(r.progress(), Some(12));
    assert!(r.anime().is_empty(), "completed, it leaves the grid");
    r.pump();
    let saves = r.saves();
    assert_eq!(saves.len(), 1, "one edit, its side effects with it");
    assert_eq!(saves[0].progress, Some(12));
    assert_eq!(saves[0].status, Some(ListStatus::Completed));
}

#[gpui::test]
fn at_the_total_the_button_is_disabled(cx: &mut TestAppContext) {
    let mut r = rig(cx, 12, true);
    assert_eq!(r.anime(), [("Kite Season".to_owned(), 12)]);
    let plus = r
        .services
        .read_with(r.cx, |s, _| super::sections::plus_one(s, KITE, 12));
    assert_eq!(plus, Some(super::sections::PlusOne::Done));
    assert!(r.cx.debug_bounds("anime-ip-plus-0").is_none());
    let routes = r.routes();
    r.click("anime-ip-plus-done-0");
    assert!(routes.lock().unwrap().is_empty(), "the work did not open");
    assert_eq!(r.progress(), Some(12));
    r.pump();
    assert_eq!(r.saves().len(), 0, "nothing sent");
}

#[gpui::test]
fn a_manga_of_unknown_length_counts_on(cx: &mut TestAppContext) {
    let mut r = rig(cx, 3, true);
    let atlas = RemoteKey {
        kind: MediaKind::Manga,
        id: RemoteId(10),
    };
    let before = r
        .services
        .read_with(r.cx, |s, _| s.entry_view(atlas))
        .map(|v| v.values.progress);
    assert_eq!(before, Some(1));
    r.click("manga-ip-plus-0");
    let after = r
        .services
        .read_with(r.cx, |s, _| s.entry_view(atlas))
        .map(|v| v.values.progress);
    assert_eq!(after, Some(2));
}

#[gpui::test]
fn signed_out_there_is_no_plus_one(cx: &mut TestAppContext) {
    let r = rig(cx, 3, false);
    let blocked = r.services.read_with(r.cx, |s, _| s.can_edit(KITE));
    assert_eq!(blocked, Err(EditBlocked::SignedOut));
    let plus = r
        .services
        .read_with(r.cx, |s, _| super::sections::plus_one(s, KITE, 3));
    assert_eq!(plus, None, "a card would offer no +1");
}

#[gpui::test]
fn a_card_whose_entry_cannot_be_edited_offers_no_plus_one(cx: &mut TestAppContext) {
    // Not known to be safe to show, with the account's setting unknown:
    // the card is drawn, its entry is never edited.
    let r = rig_with(cx, 3, true, |e| e.media.is_adult = None);
    assert_eq!(r.anime(), [("Kite Season".to_owned(), 3)]);
    assert!(
        r.cx.debug_bounds("anime-ip-0").is_some(),
        "the card is drawn"
    );
    let blocked = r.services.read_with(r.cx, |s, _| s.can_edit(KITE));
    assert_eq!(blocked, Err(EditBlocked::Hidden));
    assert!(r.cx.debug_bounds("anime-ip-plus-0").is_none());
    assert!(r.cx.debug_bounds("anime-ip-plus-done-0").is_none());
}

#[gpui::test]
fn a_second_click_before_the_first_is_sent_counts_from_the_first(cx: &mut TestAppContext) {
    let mut r = rig(cx, 3, true);
    r.click("anime-ip-plus-0");
    r.click("anime-ip-plus-0");
    assert_eq!(r.progress(), Some(5), "each click one more");
    assert_eq!(r.anime(), [("Kite Season".to_owned(), 5)]);
    r.pump();
    assert_eq!(
        r.f.fake
            .listed(MediaKind::Anime, KITE.id)
            .map(|e| e.progress.count),
        Some(5)
    );
    let last = r.saves().last().and_then(|w| w.progress);
    assert_eq!(last, Some(5), "{:?}", r.saves());
}

#[gpui::test]
fn the_plus_one_counts_from_the_progress_the_card_shows(cx: &mut TestAppContext) {
    let mut r = rig(cx, 3, true);
    let atlas = RemoteKey {
        kind: MediaKind::Manga,
        id: RemoteId(10),
    };
    // Three chapters read here, not sent yet: the tracker still says 1.
    let work =
        r.f.store
            .works(None)
            .unwrap()
            .into_iter()
            .find(|w| w.title == "Lantern Atlas")
            .unwrap();
    let chapters = r.f.store.chapters(work.id).unwrap();
    let services = r.services.clone();
    r.cx.update(|_, cx| {
        for (at, c) in (10..).zip(chapters.iter().take(3)) {
            let read = domain::progress::ChapterProgress {
                page: 20,
                completed: true,
                updated_at: domain::time::Timestamp::from_millis(at),
            };
            services.read(cx).record_progress(c.id, read, cx);
        }
    });
    r.cx.run_until_parked();
    r.worker.as_mut().unwrap().pump();
    r.cx.run_until_parked();
    let shown = r.view.read_with(r.cx, |v, _| {
        v.manga
            .iter()
            .map(|c| (c.item.title.clone(), c.item.progress))
            .collect::<Vec<_>>()
    });
    assert_eq!(shown, [("Lantern Atlas".to_owned(), 3)]);
    let tracker = |r: &Rig<'_>| {
        r.services
            .read_with(r.cx, |s, _| s.entry_view(atlas))
            .map(|v| v.values.progress)
    };
    assert_eq!(tracker(&r), Some(1), "the tracker is behind");
    r.click("manga-ip-plus-0");
    assert_eq!(
        tracker(&r),
        Some(4),
        "one past the card's 3, not the tracker's 1"
    );
}

#[gpui::test]
fn the_plus_one_is_reached_with_the_keyboard(cx: &mut TestAppContext) {
    let mut r = rig(cx, 3, true);
    let routes = r.routes();
    // Tab through Home, pressing Enter at each stop, until one adds one.
    let mut reached = false;
    for _ in 0..80 {
        // What Tab does in the app's root ([`crate::ui::with_focus_keys`]).
        r.cx.update(gpui::Window::focus_next);
        r.cx.run_until_parked();
        let before = routes.lock().unwrap().len();
        r.cx.simulate_keystrokes("enter");
        r.cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        r.cx.run_until_parked();
        if r.progress() == Some(4) {
            assert_eq!(
                routes.lock().unwrap().len(),
                before,
                "Enter on the +1 does not open the work"
            );
            reached = true;
            break;
        }
    }
    assert!(reached, "no tab stop adds one");
    assert_eq!(r.progress(), Some(4), "one Enter, one more");
}
