// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The work page of a work in the lists, with the tracker's tabs, drawn
//! as the root draws it: a cached view beside the sidebar. Every title,
//! name and id is fictional.

use std::sync::{Arc, Mutex};

use gpui::{AnyView, Bounds, TestAppContext, VisualTestContext};
use tracker::{ListStatus, MediaKind as RKind, fake as entries, sync::WorkKey as RemoteKey};

use super::*;
use crate::services::{
    catalog::{Catalog, Job, Runner, inline_runner, tests::session},
    fake_catalog::CatalogFake,
    model::{LocalSnapshot, RemoteSnapshot},
    session::SharedSession,
    worker::Event,
};
use crate::ui::episode_list::{Item as ListItem, Row as ListRow, State};
use crate::ui::work_details::tests::{self as fixtures, Host, NOW};
use domain::ids::WorkId;

/// The lists: the airing anime (7 watched), the manga (10 read) and
/// an anime the tracker may mark adult.
fn lists() -> RemoteSnapshot {
    let mut anime = entries::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 7);
    anime.media.episodes = Some(12);
    RemoteSnapshot {
        entries: vec![
            anime,
            entries::entry(RKind::Manga, 2, "Ember Library", ListStatus::Current, 10),
            entries::entry(RKind::Anime, 3, "Velvet Hour", ListStatus::Paused, 2),
        ],
        ..RemoteSnapshot::default()
    }
}

fn listed(kind: RKind, id: u64) -> WorkKey {
    WorkKey::Remote(RemoteKey {
        kind,
        id: tracker::RemoteId(id),
    })
}

struct Rig<'a> {
    view: Entity<WorkView>,
    left: Pixels,
    right: Pixels,
    cx: &'a mut VisualTestContext,
}

impl Rig<'_> {
    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(selector)
    }

    fn has(&mut self, selector: &'static str) -> bool {
        self.bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        let b = self
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        self.cx.simulate_click(b.center(), gpui::Modifiers::none());
        self.draw();
    }

    fn items(&mut self) -> Rc<Vec<ListItem>> {
        super::tests::items(&self.view, self.cx)
    }

    /// The row numbered `n`.
    fn row(&mut self, n: u32) -> ListRow {
        self.items()
            .iter()
            .find_map(|i| i.row().filter(|r| r.number == Some(n)).cloned())
            .unwrap_or_else(|| panic!("row {n}"))
    }
}

/// The page over `fake` and `local` in a window `w` × `h`, with `open`
/// open, its tracker reads run on `runner`.
fn rig_with<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<CatalogFake>,
    runner: Runner,
    local: LocalSnapshot,
    size: (f32, f32),
    open: WorkKey,
) -> Rig<'a> {
    let shared = SharedSession::default();
    shared.set(Some(session(None)));
    rig_in(cx, fake, shared, runner, local, size, open)
}

/// [`rig_with`] under a session the test changes.
fn rig_in<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<CatalogFake>,
    shared: SharedSession,
    runner: Runner,
    local: LocalSnapshot,
    (w, h): (f32, f32),
    open: WorkKey,
) -> Rig<'a> {
    crate::ui::library::tests::init(cx);
    let services = cx.new(|_| Services::detached());
    let c = Arc::new(Catalog::new(fake.clone(), shared, runner, Arc::new(|| {})));
    services.update(cx, |s, cx| {
        s.set_catalog(c);
        s.apply(Event::Remote(Arc::new(lists())), cx);
        s.apply(Event::Local(Arc::new(local)), cx);
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let view = cx.new(|cx| {
        let mut v = WorkView::new(services, images, cx);
        v.tracked_part().set_now(NOW);
        v
    });
    let theme = Theme::shelf_dark("sans-serif".into());
    let left = crate::ui::sidebar::width_at(px(w), &theme);
    let screen: AnyView = view.clone().into();
    let (_, cx) = cx.add_window_view(move |_, _| Host { left, screen });
    cx.simulate_resize(gpui::size(px(w), px(h)));
    view.update(cx, |v, cx| v.open(open, "Library · Watching".into(), cx));
    let mut rig = Rig {
        view,
        left,
        right: px(w),
        cx,
    };
    rig.draw();
    rig.draw();
    rig
}

fn rig(cx: &mut TestAppContext, w: f32, h: f32, open: WorkKey) -> (Rig<'_>, Arc<CatalogFake>) {
    let fake = fixtures::fake();
    let rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (w, h),
        open,
    );
    (rig, fake)
}

const PARTS: [&str; 8] = [
    "work-tabs",
    "work-side",
    "work-facts",
    "work-tags",
    "work-related",
    "work-characters",
    "work-staff",
    "work-status",
];

#[gpui::test]
fn a_listed_work_gets_the_trackers_tabs_centred_on_a_wide_window(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 2560.0, 1440.0, listed(RKind::Anime, 1));
    assert_eq!(fake.count("details"), 1);
    let banner = rig.bounds("work-banner").expect("the banner");
    assert!(
        (banner.left() - rig.left).abs() <= px(1.0)
            && (banner.right() - rig.right).abs() <= px(1.0),
        "{banner:?}"
    );
    let page = rig.bounds("work-top").expect("the header");
    assert!((page.size.width - px(1500.0)).abs() < px(1.0), "{page:?}");
    let margins = (page.left() - rig.left, rig.right - page.right());
    assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
    for part in PARTS {
        let b = rig
            .bounds(part)
            .unwrap_or_else(|| panic!("{part} is drawn"));
        assert!(
            b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
            "{part}: {b:?}"
        );
    }
    // The side panel on the left of the sections.
    let side = rig.bounds("work-side").unwrap();
    let related = rig.bounds("work-related").unwrap();
    assert!(side.right() <= related.left());
}

#[gpui::test]
fn at_the_minimum_window_nothing_runs_past_the_screen(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 880.0, 600.0, listed(RKind::Anime, 1));
    let (left, right) = (rig.left, rig.right);
    for part in PARTS.iter().copied().chain(["work-banner", "work-top"]) {
        let b = rig
            .bounds(part)
            .unwrap_or_else(|| panic!("{part} is drawn"));
        assert!(
            b.left() >= left - px(0.5) && b.right() <= right + px(0.5),
            "{part}: {b:?}"
        );
    }
    // The tabs sit under the header's actions: scrolled to.
    let top = rig.bounds("work-top").unwrap();
    rig.cx.simulate_event(gpui::ScrollEvent {
        position: top.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-300.0))),
        ..Default::default()
    });
    rig.draw();
    rig.cx
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    rig.draw();
    rig.click("work-tab-episodes");
    let groups = rig.bounds("work-groups").expect("the list");
    assert!(groups.left() >= left - px(0.5) && groups.right() <= right + px(0.5));
}

#[gpui::test]
fn the_tabs_switch_what_the_cached_view_draws(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, listed(RKind::Anime, 1));
    assert!(rig.has("work-related") && !rig.has("work-groups"));
    rig.click("work-tab-characters");
    assert!(rig.has("work-all-characters") && !rig.has("work-related"));
    rig.click("work-tab-staff");
    assert!(rig.has("work-all-staff"));
    rig.click("work-tab-overview");
    assert!(rig.has("work-related"));
    assert_eq!(fake.count("facts"), 1, "read once");
    rig.click("work-spoilers");
    assert!(rig.has("work-tag-spoiler-2"));
}

#[gpui::test]
fn the_episodes_tab_is_the_list_with_the_trackers_states(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, listed(RKind::Anime, 1));
    assert_eq!(fake.count("episodes"), 0, "not before the tab is open");
    rig.click("work-tab-episodes");
    assert_eq!(fake.count("episodes"), 1);
    assert!(rig.has("work-groups") && rig.has("work-list"));
    let items = rig.items();
    let rows: Vec<&ListRow> = items.iter().filter_map(ListItem::row).collect();
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[0].title, "Title 1", "the tracker's title");
    assert_eq!(rows[2].title, "Episode 3");
    assert_eq!(rows[6].state, State::Done);
    assert_eq!(rows[7].state, State::Next);
    assert_eq!(rows[8].state, State::NotAired);
    assert!(
        rows[8]
            .date
            .as_deref()
            .is_some_and(|n| n.starts_with("Airs"))
    );
    assert_eq!(rows[7].note, None);
}

#[gpui::test]
fn the_trackers_sections_are_read_only_while_the_page_is_shown(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let (jobs, runner) = fixtures::held();
    let mut rig = rig_with(
        cx,
        &fake,
        runner,
        LocalSnapshot::default(),
        (1600.0, 3200.0),
        listed(RKind::Anime, 1),
    );
    rig.view.update(rig.cx, |v, cx| v.set_visible(false, cx));
    let run = |jobs: &Mutex<Vec<Job>>| {
        let queued = std::mem::take(&mut *jobs.lock().unwrap());
        let n = queued.len();
        for job in queued {
            job();
        }
        n
    };
    assert_eq!(run(&jobs), 1, "the page");
    rig.draw();
    assert!(rig.has("work-tabs"));
    assert_eq!(run(&jobs), 0, "nothing read while hidden");
    rig.view.update(rig.cx, |v, cx| v.set_visible(true, cx));
    assert_eq!(run(&jobs), 3, "facts, characters and staff");
    rig.draw();
    assert!(rig.has("work-related") && rig.has("work-character-0"));
}

#[gpui::test]
fn a_work_only_on_disk_keeps_its_page(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let local = LocalSnapshot {
        works: vec![crate::services::library::tests::work(
            5,
            "Paper Kite",
            3,
            1,
            None,
        )],
    };
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        local,
        (1600.0, 1200.0),
        WorkKey::Local(WorkId::from_raw(5)),
    );
    assert!(rig.has("work-title") && rig.has("work-stats"));
    assert!(!rig.has("work-tabs") && !rig.has("work-side"));
    assert_eq!(fake.count("details"), 0, "nothing asked of the tracker");
}

#[gpui::test]
fn a_linked_manga_on_disk_keeps_its_chapters_under_the_tabs(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let local = LocalSnapshot {
        works: vec![crate::services::library::tests::work(
            6,
            "Ember Library",
            3,
            0,
            Some(2),
        )],
    };
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        local,
        (1600.0, 3200.0),
        WorkKey::Local(WorkId::from_raw(6)),
    );
    assert!(rig.has("work-tabs") && rig.has("work-side"));
    assert!(rig.has("work-continue"), "the local header stays");
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.tracked.tab()),
        Tab::Episodes,
        "a work on disk opens on its chapters"
    );
    rig.view.update(rig.cx, |v, cx| {
        v.chapters = (1..=3)
            .map(|n| super::tests::row(i64::from(n), None, n, None))
            .collect();
        v.rows = None;
        cx.notify();
    });
    rig.click("work-tab-episodes");
    assert_eq!(fake.count("episodes"), 0, "a manga has no airing schedule");
    // The chapters on disk, read on the tracker up to 10, open the reader.
    assert!(rig.has("work-chapter-1"));
    let items = rig.items();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|i| i.row().unwrap().state == State::Done));
    let label = rig
        .cx
        .update(|_, cx| cx.t("remote-work-tab-chapters").to_string());
    assert_eq!(label, "Chapters");
}

#[gpui::test]
fn a_hidden_page_is_not_asked_for_again_when_the_lists_change(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    // The work is adult, and the session leaves adult works out.
    fake.put_work(RKind::Anime, 3, "Velvet Hour", true);
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 1200.0),
        listed(RKind::Anime, 3),
    );
    assert_eq!(fake.count("details"), 1);
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.tracked.state().clone()),
        remote_work::PageState::Failed(remote_work::Failure::Hidden)
    );
    // A sync pull, a progress write: the lists change, again and again.
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    for _ in 0..3 {
        services.update(rig.cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(lists())), cx);
        });
        rig.draw();
    }
    // Opened again, shown again: nothing a new read would change.
    rig.view.update(rig.cx, |v, cx| {
        v.open(listed(RKind::Anime, 3), "Library".into(), cx);
        v.set_visible(false, cx);
        v.set_visible(true, cx);
    });
    rig.draw();
    assert_eq!(fake.count("details"), 1);
}

fn frames(rig: &mut Rig<'_>) -> usize {
    rig.view.read_with(rig.cx, |v, _| v.frames)
}

#[gpui::test]
fn a_hidden_page_skips_image_redraws_and_redraws_when_shown(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 1600.0, 1200.0, listed(RKind::Anime, 1));
    let images = rig.view.read_with(rig.cx, |v, _| v.images.clone());
    let shown = frames(&mut rig);
    images.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert!(
        frames(&mut rig) > shown,
        "an image redraws a page on screen"
    );
    rig.view.update(rig.cx, |v, cx| v.set_visible(false, cx));
    rig.draw();
    let hidden = frames(&mut rig);
    images.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert_eq!(frames(&mut rig), hidden, "not behind another screen");
    let hidden = frames(&mut rig);
    rig.view.update(rig.cx, |v, cx| v.set_visible(true, cx));
    rig.draw();
    assert!(frames(&mut rig) > hidden, "shown again, it redraws");
}

#[gpui::test]
fn the_header_has_the_trackers_synopsis_with_read_more_when_long(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    fake.edit_work(1, |d| d.synopsis = Some("A kite festival. ".repeat(60)));
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 1200.0),
        listed(RKind::Anime, 1),
    );
    let text = rig
        .bounds("remote-work-synopsis-text")
        .expect("the synopsis");
    let info = rig.bounds("work-info").expect("the details");
    assert!(text.left() >= info.left() && text.right() <= info.right());
    rig.click("remote-work-read-more");
    assert!(rig.view.read_with(rig.cx, |v, _| v.tracked.synopsis_open()));
    // A short one has nothing more to read.
    fake.edit_work(2, |d| d.synopsis = Some("Short.".into()));
    rig.view.update(rig.cx, |v, cx| {
        v.open(listed(RKind::Manga, 2), "Library".into(), cx);
    });
    rig.draw();
    assert!(rig.has("remote-work-synopsis-text"));
    assert!(!rig.has("remote-work-read-more"));
}

#[gpui::test]
fn the_tabs_show_at_once_and_stay_while_the_page_is_read_again(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let (jobs, runner) = fixtures::held();
    let shared = SharedSession::default();
    shared.set(Some(session(None)));
    let mut rig = rig_in(
        cx,
        &fake,
        shared.clone(),
        runner,
        LocalSnapshot::default(),
        (1600.0, 3200.0),
        listed(RKind::Anime, 1),
    );
    let run = |rig: &mut Rig<'_>| {
        loop {
            let queued = std::mem::take(&mut *jobs.lock().unwrap());
            if queued.is_empty() {
                break;
            }
            for job in queued {
                job();
            }
            rig.draw();
        }
    };
    // Before the tracker answers: the tabs, and grey blocks.
    assert!(rig.has("work-tabs") && rig.has("work-side"));
    assert!(rig.has("work-loading-facts") && !rig.has("work-facts"));
    run(&mut rig);
    assert!(rig.has("work-facts") && rig.has("work-related"));
    // Another account: read again, the tabs stay.
    shared.set(Some(crate::services::catalog::tests::session_of(8, None)));
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    services.update(rig.cx, |s, cx| {
        s.apply(
            Event::Status(crate::services::sync::SyncStatus::default()),
            cx,
        );
    });
    rig.draw();
    assert_eq!(fake.count("details"), 1, "asked, not yet answered");
    assert!(rig.has("work-tabs") && rig.has("work-loading-facts"));
    run(&mut rig);
    assert_eq!(fake.count("details"), 2);
    assert!(rig.has("work-facts"));
}

#[gpui::test]
fn a_page_the_tracker_hides_says_so_beside_the_list(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    fake.put_work(RKind::Anime, 3, "Velvet Hour", true);
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 1200.0),
        listed(RKind::Anime, 3),
    );
    assert!(rig.has("work-tabs") && rig.has("work-page-failed"));
    assert!(!rig.has("work-page-retry"), "nothing to try again");
    rig.click("work-tab-episodes");
    assert!(rig.has("work-groups"), "the list stays");
}

#[gpui::test]
fn under_the_tabs_the_rows_drawn_follow_the_list_itself(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let mut p = fixtures::page(RKind::Anime);
    p.episodes = (1..=400)
        .map(|n| tracker::EpisodeInfo {
            number: n,
            title: None,
            airing_at: Some(NOW - 86_400 * u64::from(500 - n)),
        })
        .collect();
    fake.put_page(1, p);
    fake.edit_work(1, |d| d.card.next_airing = None);
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 900.0),
        listed(RKind::Anime, 1),
    );
    rig.click("work-tab-episodes");
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll.clone());
    for y in [-2000.0, -6000.0] {
        scroll.handle().set_offset(gpui::point(px(0.0), px(y)));
        rig.view.update(rig.cx, |_, cx| cx.notify());
        rig.draw();
        rig.view.update(rig.cx, |_, cx| cx.notify());
        rig.draw();
        super::tests::assert_drawn(&rig.view, rig.cx);
    }
}

#[gpui::test]
fn a_long_list_opens_around_the_next_episode_from_the_lists(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let mut p = fixtures::page(RKind::Anime);
    p.episodes = (1..=400)
        .map(|n| tracker::EpisodeInfo {
            number: n,
            title: None,
            airing_at: Some(NOW - 86_400 * u64::from(500 - n)),
        })
        .collect();
    fake.put_page(1, p);
    fake.edit_work(1, |d| {
        d.card.media.episodes = None;
        d.card.next_airing = None;
    });
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 900.0),
        listed(RKind::Anime, 1),
    );
    // The lists say 300 watched; the tracker's page, read before, said 7.
    let mut snapshot = lists();
    snapshot.entries[0].progress.count = 300;
    snapshot.entries[0].media.episodes = None;
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    services.update(rig.cx, |s, cx| {
        s.apply(Event::Remote(Arc::new(snapshot)), cx);
    });
    rig.click("work-tab-episodes");
    rig.draw();
    rig.draw();
    assert_eq!(rig.row(300).state, State::Done);
    assert_eq!(rig.row(301).state, State::Next);
    let (from, to) = rig.view.read_with(rig.cx, |v, _| v.tracked.nav().drawn());
    assert!(from > 0, "the first episodes are far above");
    assert!((from..to).contains(&300), "the next one is in view");
    let page = rig.bounds("work-page").expect("the page");
    let next = rig.bounds("work-row-301").expect("episode 301");
    assert!(next.top() >= page.top() && next.bottom() <= page.bottom());
}

#[gpui::test]
fn an_unknown_count_waits_for_the_schedule_with_a_skeleton(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    fake.edit_work(1, |d| d.card.media.episodes = None);
    let (jobs, runner) = fixtures::held();
    let mut rig = rig_with(
        cx,
        &fake,
        runner,
        LocalSnapshot::default(),
        (1600.0, 3200.0),
        listed(RKind::Anime, 1),
    );
    let run = |rig: &mut Rig<'_>| {
        for job in std::mem::take(&mut *jobs.lock().unwrap()) {
            job();
        }
        rig.draw();
    };
    run(&mut rig);
    run(&mut rig);
    // The lists do not count the episodes either.
    let mut snapshot = lists();
    snapshot.entries[0].media.episodes = None;
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    services.update(rig.cx, |s, cx| {
        s.apply(Event::Remote(Arc::new(snapshot)), cx);
    });
    rig.click("work-tab-episodes");
    assert!(rig.has("work-skeleton"), "the schedule is on its way");
    run(&mut rig);
    assert!(!rig.has("work-skeleton") && rig.has("work-list"));
}

#[gpui::test]
fn a_schedule_that_fails_says_so_above_the_list(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, listed(RKind::Anime, 1));
    fake.fail_next(tracker::Error::Transport("offline".into()));
    rig.click("work-tab-episodes");
    assert!(rig.has("work-failed-episodes") && rig.has("work-groups"));
    rig.click("work-retry-episodes");
    assert!(!rig.has("work-failed-episodes"));
    assert_eq!(fake.count("episodes"), 2);
    assert_eq!(rig.row(9).state, State::NotAired);
}

#[gpui::test]
fn the_next_chapter_stays_put_when_the_synopsis_arrives(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let local = LocalSnapshot {
        works: vec![crate::services::library::tests::work(
            6,
            "Ember Library",
            300,
            0,
            Some(2),
        )],
    };
    let (jobs, runner) = fixtures::held();
    let mut rig = rig_with(
        cx,
        &fake,
        runner,
        local,
        (1600.0, 900.0),
        WorkKey::Local(WorkId::from_raw(6)),
    );
    let mut snapshot = lists();
    snapshot.entries[1].progress.count = 200;
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    services.update(rig.cx, |s, cx| {
        s.apply(Event::Remote(Arc::new(snapshot)), cx);
    });
    rig.view.update(rig.cx, |v, cx| {
        v.chapters = (1..=300)
            .map(|n| super::tests::row(i64::from(n), None, n, None))
            .collect();
        v.rows = None;
        cx.notify();
    });
    rig.draw();
    rig.draw();
    assert!(!rig.has("remote-work-synopsis"), "the tracker is still out");
    // The tracker's page comes, and with it the synopsis over the list.
    drain(&jobs, &mut rig);
    rig.draw();
    assert!(rig.has("remote-work-synopsis"));
    let next = rig.bounds("work-chapter-201").expect("the next chapter");
    // Brought into view again on the page as it now stands, it does not
    // move: it was brought there with the synopsis in place.
    rig.view.update(rig.cx, |v, cx| {
        v.tracked.reveal().set(true);
        cx.notify();
    });
    rig.draw();
    rig.draw();
    assert_eq!(
        rig.bounds("work-chapter-201").map(|b| b.top()),
        Some(next.top())
    );
}

#[gpui::test]
fn a_list_scrolled_while_the_page_loads_is_left_where_it_was(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let local = LocalSnapshot {
        works: vec![crate::services::library::tests::work(
            6,
            "Ember Library",
            300,
            0,
            Some(2),
        )],
    };
    let (jobs, runner) = fixtures::held();
    let mut rig = rig_with(
        cx,
        &fake,
        runner,
        local,
        (1600.0, 900.0),
        WorkKey::Local(WorkId::from_raw(6)),
    );
    let mut snapshot = lists();
    snapshot.entries[1].progress.count = 200;
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    services.update(rig.cx, |s, cx| {
        s.apply(Event::Remote(Arc::new(snapshot)), cx);
    });
    rig.view.update(rig.cx, |v, cx| {
        v.chapters = (1..=300)
            .map(|n| super::tests::row(i64::from(n), None, n, None))
            .collect();
        v.rows = None;
        cx.notify();
    });
    rig.draw();
    rig.draw();
    // Scrolled down a little while the tracker's page is out.
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll.clone());
    scroll.handle().set_offset(gpui::point(px(0.0), px(-300.0)));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    drain(&jobs, &mut rig);
    rig.draw();
    assert!(rig.has("remote-work-synopsis"), "the page came");
    assert_eq!(
        scroll.handle().offset().y,
        px(-300.0),
        "not moved to the next"
    );
}

/// Runs the held jobs, and those they start, until none is left.
fn drain(jobs: &Mutex<Vec<Job>>, rig: &mut Rig<'_>) {
    loop {
        let queued = std::mem::take(&mut *jobs.lock().unwrap());
        if queued.is_empty() {
            break;
        }
        for job in queued {
            job();
        }
        rig.draw();
    }
}

#[gpui::test]
fn an_offline_page_is_read_again_when_shown_again_not_when_the_lists_change(
    cx: &mut TestAppContext,
) {
    let fake = fixtures::fake();
    fake.fail_next(tracker::Error::Transport("offline".into()));
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 1200.0),
        listed(RKind::Anime, 1),
    );
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.tracked.state().clone()),
        remote_work::PageState::Failed(remote_work::Failure::Offline)
    );
    assert_eq!(fake.count("details"), 1);
    // Past the wait, the lists change: following them reads nothing.
    rig.view
        .update(rig.cx, |v, _| v.tracked_part().set_now(NOW + 31));
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    for _ in 0..2 {
        services.update(rig.cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(lists())), cx);
        });
        rig.draw();
    }
    assert_eq!(fake.count("details"), 1, "a list change is no retry");
    // Shown again, it tries again.
    rig.view.update(rig.cx, |v, cx| {
        v.set_visible(false, cx);
        v.set_visible(true, cx);
    });
    rig.draw();
    assert_eq!(fake.count("details"), 2);
    assert!(matches!(
        rig.view.read_with(rig.cx, |v, _| v.tracked.state().clone()),
        remote_work::PageState::Ready(_)
    ));
}

#[gpui::test]
fn an_anime_on_disk_reads_the_airing_schedule_once(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let mut work = crate::services::library::tests::work(6, "Kite Season", 3, 0, Some(1));
    work.work.kind = domain::library::MediaKind::Anime;
    let local = LocalSnapshot { works: vec![work] };
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        local,
        (1600.0, 1200.0),
        WorkKey::Local(WorkId::from_raw(6)),
    );
    assert!(rig.has("work-tabs"));
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.tracked.tab()),
        Tab::Episodes
    );
    rig.click("work-tab-overview");
    rig.click("work-tab-episodes");
    assert_eq!(fake.count("details"), 1);
    assert_eq!(
        fake.count("episodes"),
        1,
        "every episode is listed, on disk or not"
    );
}

#[gpui::test]
fn the_rows_are_grouped_again_only_for_the_page_or_the_schedule(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let (jobs, runner) = fixtures::held();
    let mut rig = rig_with(
        cx,
        &fake,
        runner,
        LocalSnapshot::default(),
        (1600.0, 1200.0),
        listed(RKind::Anime, 1),
    );
    let regrouped = |rig: &mut Rig<'_>| rig.view.read_with(rig.cx, |v, _| v.regrouped);
    // The page alone, then the Episodes tab over it.
    let queued = std::mem::take(&mut *jobs.lock().unwrap());
    assert_eq!(queued.len(), 1, "the page first");
    for job in queued {
        job();
    }
    rig.draw();
    rig.click("work-tab-episodes");
    // Its facts, characters, staff and schedule, one by one: only the
    // schedule changes the rows.
    let mut seen = Vec::new();
    loop {
        let queued = std::mem::take(&mut *jobs.lock().unwrap());
        if queued.is_empty() {
            break;
        }
        for job in queued {
            let before = regrouped(&mut rig);
            let calls = fake.calls().len();
            job();
            rig.draw();
            let read = fake.calls()[calls..]
                .iter()
                .map(|c| c.what)
                .collect::<Vec<_>>();
            seen.push((read, regrouped(&mut rig) - before));
        }
    }
    let by = |what: &str| {
        seen.iter()
            .find(|(read, _)| read.contains(&what))
            .unwrap_or_else(|| panic!("{what} read: {seen:?}"))
            .1
    };
    for part in ["facts", "characters", "staff"] {
        assert_eq!(by(part), 0, "{part}: {seen:?}");
    }
    assert_eq!(by("episodes"), 1, "{seen:?}");
}

#[gpui::test]
fn an_offline_listed_page_offers_to_try_again(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    fake.fail_next(tracker::Error::Transport("offline".into()));
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        LocalSnapshot::default(),
        (1600.0, 1200.0),
        listed(RKind::Anime, 1),
    );
    assert!(rig.has("work-page-failed") && rig.has("work-page-retry"));
    rig.click("work-page-retry");
    assert_eq!(fake.count("details"), 2);
    assert!(!rig.has("work-page-failed") && !rig.has("work-page-retry"));
    assert!(rig.has("work-side") && rig.has("work-characters"));
}

#[gpui::test]
fn a_listed_works_related_works_and_recommendations_are_one_row(cx: &mut TestAppContext) {
    for (w, h) in [(2560.0, 1440.0), (880.0, 600.0)] {
        let fake = fixtures::fake_with_many();
        let rig = rig_with(
            cx,
            &fake,
            inline_runner(),
            LocalSnapshot::default(),
            (w, h),
            listed(RKind::Anime, 1),
        );
        let rows = rig.view.update(rig.cx, |v, _| {
            (
                v.tracked().related_row().clone(),
                v.tracked().recommended_row().clone(),
            )
        });
        fixtures::one_row_to_the_end(rig.cx, "work-related", &rows.0);
        fixtures::one_row_to_the_end(rig.cx, "work-recommendations", &rows.1);
    }
}

/// The tracker's cover the page read is noted for the screens with no
/// list entry to take it from, as a download's row in the popover.
#[gpui::test]
fn the_page_notes_the_trackers_cover_it_read(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 1280.0, 800.0, listed(RKind::Manga, 2));
    rig.draw();
    let read = rig.view.read_with(rig.cx, |v, _| {
        v.tracked
            .details()
            .and_then(|d| crate::services::covers::best(&d.card.cover))
    });
    assert!(read.is_some(), "the page was read with a cover");
    let key = RemoteKey {
        kind: RKind::Manga,
        id: tracker::RemoteId(2),
    };
    let services = rig.view.read_with(rig.cx, |v, _| v.services.clone());
    assert_eq!(services.read_with(rig.cx, |s, _| s.work_cover(key)), read);
}

/// A library in a store on disk, for the pages that read their chapters
/// from it, and the tracker key its links are under.
struct Disk {
    dir: tempfile::TempDir,
    store: storage::Store,
    key: domain::tracker::TrackerKey,
}

impl Disk {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = storage::Store::open(dir.path().join("db.sqlite3")).unwrap();
        Self {
            dir,
            store,
            key: domain::tracker::TrackerKey::new("example-tracker").unwrap(),
        }
    }

    /// Scans the library again with `title` holding `chapters`, each a
    /// volume (if any) and a chapter number, as a placement's rescan
    /// does; returns the work's id.
    fn place(&self, title: &str, chapters: &[(Option<u32>, u32)]) -> WorkId {
        use domain::library::{
            ChapterFile, ContentHash, MediaKind as Kind, Number, ScannedChapter, ScannedLibrary,
            ScannedWork,
        };
        use domain::time::Timestamp;
        let chapters = chapters
            .iter()
            .map(|&(volume, n)| {
                let mut hash = [0u8; 32];
                hash[0] = u8::try_from(n).unwrap();
                ScannedChapter {
                    volume: volume.and_then(Number::whole),
                    number: Number::whole(n),
                    title: None,
                    file: ChapterFile {
                        path: std::path::PathBuf::from(format!("{title}/c{n:03}.cbz")),
                        size: 10,
                        modified: Timestamp::from_millis(1),
                        hash: ContentHash::from_bytes(hash),
                    },
                    video: None,
                }
            })
            .collect();
        self.store
            .upsert_library(
                ScannedLibrary {
                    folder: self.dir.path().join("library"),
                    works: vec![ScannedWork {
                        path: std::path::PathBuf::from(title),
                        title: title.into(),
                        kind: Kind::Manga,
                        chapters,
                    }],
                },
                Timestamp::from_millis(1),
            )
            .unwrap();
        self.store
            .works(None)
            .unwrap()
            .into_iter()
            .find(|w| w.title == title)
            .unwrap()
            .id
    }

    /// Links `work` to the tracker's entry `id`, as matching a placed
    /// download does.
    fn link(&self, work: WorkId, id: u64) {
        self.store
            .set_link(domain::tracker::TrackerLink {
                work,
                tracker: self.key.clone(),
                remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(id)),
                status: None,
                score: None,
                remote_progress: None,
                synced_at: None,
            })
            .unwrap();
    }

    /// The library as read from the store.
    fn local(&self) -> Event {
        Event::Local(Arc::new(
            crate::services::model::load_local(&self.store, Some(&self.key)).unwrap(),
        ))
    }
}

/// The page over `disk` and the tracker's `lists`, read from `fake`, in
/// a window 1600 × 900, with `open` open. Its chapters are read at once:
/// a read lands before the next frame, as it may in the app.
fn rig_on_disk<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<CatalogFake>,
    disk: &Disk,
    lists: RemoteSnapshot,
    open: WorkKey,
) -> Rig<'a> {
    rig_on_disk_at(cx, fake, disk, lists, open, (1600.0, 900.0))
}

/// [`rig_on_disk`] in a window `w` × `h`.
fn rig_on_disk_at<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<CatalogFake>,
    disk: &Disk,
    lists: RemoteSnapshot,
    open: WorkKey,
    (w, h): (f32, f32),
) -> Rig<'a> {
    crate::ui::library::tests::init(cx);
    let config = crate::services::Config {
        store: Some(disk.store.clone()),
        tracker: None,
        tokens: Box::new(crate::services::session::Fixed(None)),
        folders: Vec::new(),
        backup_dir: disk.dir.path().join("backups"),
        debounce: std::time::Duration::ZERO,
    };
    let services = cx.new(|cx| Services::start_inline(config, cx).0);
    let shared = SharedSession::default();
    shared.set(Some(session(None)));
    let c = Arc::new(Catalog::new(
        fake.clone(),
        shared,
        inline_runner(),
        Arc::new(|| {}),
    ));
    // The services' own first read of the library, done before the
    // test's, which has the links.
    cx.run_until_parked();
    services.update(cx, |s, cx| {
        s.set_catalog(c);
        s.apply(Event::Remote(Arc::new(lists)), cx);
        s.apply(disk.local(), cx);
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let view = cx.new(|cx| {
        let mut v = WorkView::new(services, images, cx);
        v.tracked_part().set_now(NOW);
        v.inline_reads = true;
        v
    });
    let theme = Theme::shelf_dark("sans-serif".into());
    let left = crate::ui::sidebar::width_at(px(w), &theme);
    let screen: AnyView = view.clone().into();
    let (_, cx) = cx.add_window_view(move |_, _| Host { left, screen });
    cx.simulate_resize(gpui::size(px(w), px(h)));
    view.update(cx, |v, cx| v.open(open, "Library · Reading".into(), cx));
    let mut rig = Rig {
        view,
        left,
        right: px(w),
        cx,
    };
    rig.draw();
    rig.draw();
    rig
}

impl Rig<'_> {
    /// The library was read again, as after a placement's rescan: the
    /// services say so, and the window draws what follows. Then checks
    /// the first frame drawn after it, which is all the app may draw.
    fn library_changed(&mut self, disk: &Disk) {
        let services = self.view.read_with(self.cx, |v, _| v.services.clone());
        let before = self
            .view
            .read_with(self.cx, |v, _| v.tracked.nav().frames().len());
        services.update(self.cx, |s, cx| s.apply(disk.local(), cx));
        self.cx.run_until_parked();
        self.assert_frame_drew_the_rows_in_view(before);
    }

    /// The frame logged at `ix`, the first after something changed, drew
    /// every row of the list in the page's viewport: nothing but a later
    /// frame, which nothing may ask for, would fill a gap it left.
    fn assert_frame_drew_the_rows_in_view(&mut self, ix: usize) {
        let frames = self
            .view
            .read_with(self.cx, |v, _| v.tracked.nav().frames());
        let &(top, from, to) = frames.get(ix).expect("a frame drew the list");
        let len = self
            .view
            .read_with(self.cx, |v, _| v.tracked.nav().items().len());
        let view = self.bounds("work-page").expect("the page is drawn");
        let row = |y: f32| (y - top) / episode_list::ROW_H;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "clamped to the list's rows, a few hundred"
        )]
        let seen = |r: f32| r.clamp(0.0, len as f32) as usize;
        let first = seen(row(view.top().as_f32()).floor());
        let last = seen(row(view.bottom().as_f32()).ceil());
        assert!(first < last, "the list is in view: rows {first}..{last}");
        assert!(
            from <= first && to >= last,
            "the frame drew rows {from}..{to} of {len}, with {first}..{last} in view"
        );
        // Near the viewport only: a viewport's worth each way, and the
        // end's two when past it.
        let per_view = (view.size.height.as_f32() / episode_list::ROW_H).ceil();
        #[expect(clippy::cast_precision_loss, reason = "a few hundred rows")]
        let drawn = (to - from) as f32;
        assert!(
            drawn <= 3.0 * per_view + 2.0,
            "the frame drew {drawn} rows, {per_view} to a viewport"
        );
    }

    /// The numbers of the chapters on disk whose rows the window shows.
    fn chapters_shown(&mut self) -> Vec<u32> {
        let rows: Vec<_> = self.view.read_with(self.cx, |v, _| {
            v.chapters
                .iter()
                .map(|r| (r.chapter.id, r.chapter.number))
                .collect()
        });
        let view = self.bounds("work-page").expect("the page is drawn");
        let mut shown = Vec::new();
        for (id, number) in rows {
            let selector: &'static str =
                Box::leak(format!("work-chapter-{}", id.raw()).into_boxed_str());
            if self
                .bounds(selector)
                .is_some_and(|b| b.bottom() > view.top() && b.top() < view.bottom())
            {
                shown.push(number.map_or(0, domain::library::Number::floor));
            }
        }
        shown
    }

    fn tab(&mut self) -> Tab {
        self.view.read_with(self.cx, |v, _| v.tracked.tab())
    }
}

/// The tracker's lists with the manga "Ember Library" (entry 2) read to
/// `progress` of `chapters`, its page saying the same.
fn manga_read_to(fake: &CatalogFake, progress: u32, chapters: Option<u32>) -> RemoteSnapshot {
    fake.edit_work(2, |d| d.card.media.chapters = chapters);
    let mut manga = entries::entry(
        RKind::Manga,
        2,
        "Ember Library",
        ListStatus::Current,
        progress,
    );
    manga.media.chapters = chapters;
    RemoteSnapshot {
        entries: vec![manga],
        ..RemoteSnapshot::default()
    }
}

/// The owner's case: a page open on a tracker entry with nothing on
/// disk, its Chapters tab showing the tracker's rows scrolled down to the
/// next one, when a download for it is placed. The frame that follows
/// shows the chapters placed, under their volumes, with no switch of tab.
#[gpui::test]
fn chapters_placed_for_an_entry_show_on_its_open_chapters_tab(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let lists = manga_read_to(&fake, 120, Some(200));
    let disk = Disk::new();
    let mut rig = rig_on_disk(cx, &fake, &disk, lists, listed(RKind::Manga, 2));
    rig.click("work-tab-episodes");
    assert!(rig.has("work-row-121"), "the tracker's rows, at the next");
    // The rescan finds the work, then matching links it to the entry.
    let work = disk.place(
        "Ember Library",
        &[(Some(1), 1), (Some(1), 2), (Some(2), 3), (Some(2), 4)],
    );
    rig.library_changed(&disk);
    disk.link(work, 2);
    rig.library_changed(&disk);
    assert_eq!(rig.tab(), Tab::Episodes);
    assert_eq!(rig.chapters_shown(), vec![1, 2, 3, 4]);
    assert!(rig.has("work-list-heading-0") && rig.has("work-list-heading-3"));

    // A second placement adds volumes while the tab is open.
    disk.place(
        "Ember Library",
        &(1..=8u32)
            .map(|n| (Some(n.div_ceil(2)), n))
            .collect::<Vec<_>>(),
    );
    rig.library_changed(&disk);
    assert_eq!(rig.chapters_shown(), (1..=8).collect::<Vec<_>>());
    assert!(
        rig.has("work-list-heading-9"),
        "the fourth volume's heading"
    );
}

/// An entry the tracker counts no chapters of says it has nothing on
/// disk; once a download for it is placed, the open tab lists it.
#[gpui::test]
fn the_empty_chapters_tab_turns_into_the_list_placed(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let lists = manga_read_to(&fake, 0, None);
    let disk = Disk::new();
    let mut rig = rig_on_disk(cx, &fake, &disk, lists, listed(RKind::Manga, 2));
    rig.click("work-tab-episodes");
    assert!(!rig.has("work-list"), "nothing to list yet");
    let work = disk.place("Ember Library", &[(None, 1), (None, 2)]);
    disk.link(work, 2);
    rig.library_changed(&disk);
    assert_eq!(rig.tab(), Tab::Episodes);
    assert!(rig.has("work-list"));
    assert_eq!(rig.chapters_shown(), vec![1, 2]);
}

/// A page opened on a work on disk of 150 chapters, linked to an entry,
/// its Chapters tab open and scrolled to the end of the list, when a
/// rescan finds `after` instead: the frame that follows shows the end of
/// the shorter list: the chapters it shows.
fn shorten_a_list_scrolled_to_its_end(cx: &mut TestAppContext, after: &[u32]) -> Vec<u32> {
    let fake = fixtures::fake();
    let lists = manga_read_to(&fake, 0, Some(200));
    let disk = Disk::new();
    let all: Vec<_> = (1..=150).map(|n| (None, n)).collect();
    let work = disk.place("Ember Library", &all);
    disk.link(work, 2);
    let mut rig = rig_on_disk(cx, &fake, &disk, lists, WorkKey::Local(work));
    assert_eq!(
        rig.tab(),
        Tab::Episodes,
        "a work on disk opens on its chapters"
    );
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll.clone());
    let max = scroll.handle().max_offset().y;
    scroll.handle().set_offset(gpui::point(px(0.0), -max));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert!(rig.chapters_shown().contains(&150));
    let after: Vec<_> = after.iter().map(|&n| (None, n)).collect();
    disk.place("Ember Library", &after);
    rig.library_changed(&disk);
    rig.chapters_shown()
}

/// A rescan leaves three of the chapters: the whole list is in view.
#[gpui::test]
fn a_rescan_down_to_a_few_chapters_shows_them_all(cx: &mut TestAppContext) {
    let shown = shorten_a_list_scrolled_to_its_end(cx, &[1, 2, 151]);
    assert_eq!(shown, vec![1, 2, 151]);
}

/// A rescan leaves sixty, still more than two viewports: the page is
/// still past their end, and shows the last of them.
#[gpui::test]
fn a_rescan_down_to_a_shorter_long_list_shows_its_end(cx: &mut TestAppContext) {
    let after: Vec<u32> = (1..=60).collect();
    let shown = shorten_a_list_scrolled_to_its_end(cx, &after);
    assert_eq!(shown.last(), Some(&60), "the end: {shown:?}");
    assert!(shown.len() > 10, "a viewport of them: {shown:?}");
    assert!(shown.windows(2).all(|w| w[1] == w[0] + 1), "{shown:?}");
}

/// The page's offset moved after the rows were picked, as an eased
/// scroll or the page's clamping of a list that shrank moves it: the
/// frame shows rows it did not draw. It asks for the next frame, which
/// draws them: nothing else may.
#[gpui::test]
fn a_frame_that_shows_rows_it_did_not_draw_asks_for_the_next(cx: &mut TestAppContext) {
    let fake = fixtures::fake();
    let lists = manga_read_to(&fake, 0, Some(200));
    let disk = Disk::new();
    let all: Vec<_> = (1..=150).map(|n| (None, n)).collect();
    let work = disk.place("Ember Library", &all);
    disk.link(work, 2);
    let mut rig = rig_on_disk(cx, &fake, &disk, lists, WorkKey::Local(work));
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll.clone());
    let y = -scroll.handle().max_offset().y;
    scroll.before_prepaint(move |handle, _, _| handle.set_offset(gpui::point(px(0.0), y)));
    let before = rig
        .view
        .read_with(rig.cx, |v, _| v.tracked.nav().frames().len());
    // One frame, and the frames it asked for, with nothing between.
    let view = rig.view.clone();
    let asked = rig.cx.update(|window, cx| {
        view.update(cx, |_, cx| cx.notify());
        let _ = window.draw(cx);
        window.simulate_next_frame(cx)
    });
    let frames = rig.view.read_with(rig.cx, |v, _| v.tracked.nav().frames());
    assert!(
        asked > 0,
        "the frame asked for the next: {:?}",
        &frames[before..]
    );
    let len = rig
        .view
        .read_with(rig.cx, |v, _| v.tracked.nav().items().len());
    let (_, _, to) = frames[before];
    assert!(
        to < len,
        "the frame drew the top rows, not the end: {frames:?}"
    );
    rig.cx.run_until_parked();
    rig.assert_frame_drew_the_rows_in_view(before + 1);
    assert!(rig.chapters_shown().contains(&150));
}

#[cfg(test)]
#[path = "work_episodes_tests.rs"]
mod episodes;
