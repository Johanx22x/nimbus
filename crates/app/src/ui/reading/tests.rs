// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading sessions through the root view, over a real store with real
//! chapter files and the fake tracker.

use std::{path::PathBuf, time::Duration};

use domain::{
    ids::{ChapterId, WorkId},
    library::{Chapter, ChapterFile, ContentHash, Number},
    progress::ChapterProgress,
    time::Timestamp,
};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use super::*;
use crate::{
    cbz,
    i18n::I18n,
    images::ImageCache,
    nav::Route,
    prefs::Prefs,
    reader_view::PROGRESS_DEBOUNCE,
    services::{
        Config,
        session::Fixed,
        sync::{self, tests as fixtures},
        worker::Inline,
    },
    settings::SettingsStore,
    ui::root::AppRoot,
};

/// Pages in every chapter file.
const PAGES: usize = 5;

fn row(id: i64, number: Option<u32>, progress: Option<(u32, bool, i64)>) -> ChapterRow {
    ChapterRow {
        chapter: Chapter {
            id: ChapterId::from_raw(id),
            work: WorkId::from_raw(1),
            volume: None,
            number: number.and_then(Number::whole),
            title: None,
            file: ChapterFile {
                path: PathBuf::from(format!("c{id}.cbz")),
                size: 1,
                modified: Timestamp::EPOCH,
                hash: ContentHash::from_bytes([0; 32]),
            },
            missing_since: None,
        },
        volume: None,
        progress: progress.map(|(page, completed, at)| ChapterProgress {
            page,
            completed,
            updated_at: Timestamp::from_millis(at),
        }),
    }
}

#[test]
fn reading_resumes_where_it_was_left() {
    assert_eq!(resume(&[], 0, None), None, "nothing on disk");
    let fresh = [
        row(1, Some(1), None),
        row(2, Some(2), None),
        row(3, Some(3), None),
    ];
    assert_eq!(resume(&fresh, 0, None), Some((0, 0)), "from the start");
    assert_eq!(
        resume(&fresh, 2, None),
        Some((2, 0)),
        "past what the tracker has"
    );
    assert_eq!(
        resume(&fresh, 9, None),
        Some((2, 0)),
        "all read: the last one"
    );

    let started = [
        row(1, Some(1), Some((19, true, 5))),
        row(2, Some(2), Some((6, false, 9))),
        row(3, Some(3), Some((2, false, 1))),
    ];
    assert_eq!(resume(&started, 0, None), Some((1, 6)), "the latest page");
    let done = [
        row(1, Some(1), Some((19, true, 9))),
        row(2, Some(2), Some((4, false, 1))),
    ];
    assert_eq!(
        resume(&done, 0, None),
        Some((1, 4)),
        "after a finished chapter, the next one where it was left"
    );
    assert_eq!(
        resume(&done[..1], 0, None),
        Some((0, 0)),
        "the last chapter finished: again from its start"
    );
    assert_eq!(
        resume(&started, 0, Some(ChapterId::from_raw(3))),
        Some((2, 2))
    );
    assert_eq!(
        resume(&started, 0, Some(ChapterId::from_raw(1))),
        Some((0, 0)),
        "a finished chapter asked for opens at its start"
    );
    assert_eq!(resume(&started, 0, Some(ChapterId::from_raw(99))), None);
}

#[test]
fn a_new_work_starts_after_the_tracker_count_and_at_the_prologue_without_one() {
    let rows = [
        row(1, Some(0), None),
        row(2, Some(1), None),
        row(3, Some(2), None),
        row(4, Some(3), None),
    ];
    assert_eq!(resume(&rows, 0, None), Some((0, 0)), "the prologue first");
    assert_eq!(resume(&rows, 2, None), Some((3, 0)), "chapter 3 is next");
    let extras = [
        row(1, Some(0), None),
        row(2, None, None),
        row(3, Some(1), None),
        row(4, Some(2), None),
    ];
    assert_eq!(
        resume(&extras, 1, None),
        Some((3, 0)),
        "neither the prologue nor an unnumbered extra"
    );
}

#[test]
fn continue_after_the_latest_chapter_skips_what_the_tracker_counts() {
    let rows = [
        row(1, Some(1), Some((4, true, 9))),
        row(2, Some(2), None),
        row(3, Some(3), None),
        row(4, Some(4), None),
    ];
    assert_eq!(resume(&rows, 3, None), Some((3, 0)), "past chapter 3");
    assert_eq!(
        resume(&rows, 9, None),
        Some((3, 0)),
        "all counted: the last"
    );
}

#[test]
fn reading_an_earlier_chapter_again_keeps_continue_at_the_furthest() {
    let rows = [
        row(1, Some(1), Some((4, true, 9))),
        row(2, Some(2), Some((4, true, 2))),
        row(3, Some(3), None),
    ];
    assert_eq!(resume(&rows, 0, None), Some((2, 0)), "past chapter 2");
    let all = [
        row(1, Some(1), Some((4, true, 9))),
        row(2, Some(2), Some((4, true, 2))),
    ];
    assert_eq!(
        resume(&all, 0, None),
        Some((1, 0)),
        "all read: the last one"
    );
}

#[test]
fn modes_convert_both_ways() {
    for mode in [Mode::Single, Mode::Spread, Mode::Webtoon] {
        assert_eq!(mode_of(stored_mode(mode)), mode);
    }
}

/// The app over the sync fixture's library, with every chapter written as
/// a real file, signed in and linked: "Lantern Atlas" is at chapter 1 on
/// the tracker.
struct App<'a> {
    cx: &'a mut VisualTestContext,
    root: Entity<AppRoot>,
    worker: Inline,
    store: storage::Store,
    key: domain::tracker::TrackerKey,
    work: WorkId,
    chapters: Vec<ChapterId>,
    dir: tempfile::TempDir,
    fake: std::sync::Arc<tracker::fake::FakeTracker>,
    services: Entity<Services>,
}

fn app(cx: &mut TestAppContext) -> App<'_> {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(crate::theme::Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
    });
    let f = fixtures::fixture();
    for work in ["Lantern Atlas", "Salt Road"] {
        let dir = f.dir.path().join("library").join(work);
        std::fs::create_dir_all(&dir).unwrap();
        for n in 1..=4 {
            cbz::write_cbz(&dir.join(format!("c{n:03}.cbz")), PAGES, 32, 48, None);
        }
    }
    let key = sync::tracker_key(f.fake.as_ref());
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(Fixed(Some(fixtures::token()))),
        folders: Vec::new(),
        backup_dir: f.backups.clone(),
        debounce: Duration::ZERO,
    };
    let images = cx.new(|_| ImageCache::new(64 * 1024 * 1024));
    let mut worker = None;
    let services = cx.new(|cx| {
        let (s, w) = Services::start_inline(config, cx);
        worker = w;
        s
    });
    let mut worker = worker.expect("a tracker is configured");
    let (root, cx) =
        cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
    cx.update(|window, _| window.activate_window());
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    let work = f
        .store
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.title == "Lantern Atlas")
        .unwrap()
        .id;
    let chapters = f
        .store
        .chapters(work)
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    App {
        cx,
        root,
        worker,
        store: f.store.clone(),
        key,
        work,
        chapters,
        dir: f.dir,
        fake: f.fake,
        services,
    }
}

impl App<'_> {
    fn draw(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        }
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.draw();
    }

    fn reading(&mut self) -> Entity<Reading> {
        self.root.read_with(self.cx, |r, _| r.reading().clone())
    }

    /// Opens the work as Home's Play and the work page's Continue do.
    fn continue_reading(&mut self) {
        let key = WorkKey::Local(self.work);
        self.root
            .update(self.cx, |r, cx| r.navigate(Route::Reader(key), cx));
        self.draw();
    }

    fn view(&mut self) -> Option<Entity<ReaderView>> {
        let reading = self.reading();
        reading.read_with(self.cx, |r, _| r.view().cloned())
    }

    fn presentation(&mut self) -> Option<Presentation> {
        let reading = self.reading();
        reading.read_with(self.cx, Reading::presentation)
    }

    fn page(&mut self) -> usize {
        let view = self.view().expect("a chapter is open");
        view.read_with(self.cx, |v, _| v.page())
    }

    fn chapter(&mut self) -> Option<ChapterId> {
        let reading = self.reading();
        reading.read_with(self.cx, |r, _| r.chapter())
    }

    fn present(&mut self, presentation: Presentation) {
        let view = self.view().expect("a chapter is open");
        view.update(self.cx, |v, cx| v.set_presentation(presentation, cx));
        self.draw();
    }

    /// Runs what the UI asked of the sync worker.
    fn pump(&mut self) -> usize {
        let n = self.worker.pump();
        self.draw();
        n
    }

    fn stored(&self, n: usize) -> Option<ChapterProgress> {
        self.store.progress(self.chapters[n]).unwrap()
    }

    /// The chapter count queued for the tracker, if any.
    fn queued(&self) -> Option<u32> {
        self.store
            .outbox_dequeue(&self.key, 10)
            .unwrap()
            .into_iter()
            .filter(|o| o.work() == Some(self.work))
            .map(|o| o.update.chapters)
            .max()
    }

    fn route(&mut self) -> Route {
        self.root.read_with(self.cx, |r, _| r.history().current())
    }

    fn reader_focused(&mut self) -> bool {
        let view = self.view().expect("a chapter is open");
        self.cx.update(|window, cx| {
            gpui::Focusable::focus_handle(view.read(cx), cx).is_focused(window)
        })
    }
}

#[gpui::test]
fn continue_opens_the_chapter_where_it_was_left_and_focuses_it(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let at = |page| ChapterProgress {
        page,
        completed: false,
        updated_at: Timestamp::from_millis(10),
    };
    app.store.set_progress(app.chapters[2], at(3)).unwrap();
    app.continue_reading();
    assert_eq!(app.chapter(), Some(app.chapters[2]));
    assert_eq!(app.page(), 3, "at the stored page");
    assert_eq!(app.presentation(), Some(Presentation::Full));
    assert!(app.reader_focused(), "keys go to the reader");
    assert_eq!(app.route(), Route::Home, "the reader is not a screen");
}

#[gpui::test]
fn a_chapter_row_of_the_work_page_opens_that_chapter(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let key = WorkKey::Local(app.work);
    app.root
        .update(app.cx, |r, cx| r.navigate(Route::Work(key), cx));
    app.draw();
    let id = app.chapters[1].raw();
    let row = app
        .cx
        .debug_bounds(Box::leak(format!("work-chapter-{id}").into_boxed_str()))
        .expect("the chapter row is drawn");
    app.cx.simulate_click(row.center(), Modifiers::none());
    app.draw();
    assert_eq!(app.chapter(), Some(app.chapters[1]));
    assert_eq!(app.page(), 0);
}

#[gpui::test]
fn reading_to_the_end_saves_the_chapter_and_queues_the_tracker(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.store
        .set_progress(
            app.chapters[1],
            ChapterProgress {
                page: 1,
                completed: false,
                updated_at: Timestamp::from_millis(10),
            },
        )
        .unwrap();
    app.continue_reading();
    assert_eq!(app.chapter(), Some(app.chapters[1]));
    app.keys("pagedown");
    app.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    app.draw();
    assert!(app.pump() >= 1, "the page went to the worker");
    let saved = app.stored(1).unwrap();
    assert_eq!((saved.page, saved.completed), (2, false));
    assert_eq!(app.queued(), None, "nothing finished yet");

    app.keys("end");
    app.pump();
    let saved = app.stored(1).unwrap();
    assert!(saved.completed, "the chapter is read");
    assert_eq!(saved.page, u32::try_from(PAGES - 1).unwrap());
    assert_eq!(app.queued(), Some(2), "the tracker gets chapter 2");
}

#[gpui::test]
fn a_page_turned_just_before_closing_is_saved(cx: &mut TestAppContext) {
    let mut app = app(cx);
    // The tracker has chapter 1: reading resumes at chapter 2.
    app.continue_reading();
    assert_eq!(app.chapter(), Some(app.chapters[1]));
    app.keys("pagedown");
    app.keys("escape");
    assert!(app.view().is_none(), "Esc closed the reader");
    app.pump();
    assert_eq!(app.stored(1).map(|p| p.page), Some(1));
}

#[gpui::test]
fn a_page_turned_just_before_navigating_is_saved(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.keys("pagedown pagedown");
    app.keys("ctrl-1");
    assert!(app.view().is_none(), "leaving the full reader ends it");
    assert_eq!(app.route(), Route::Library);
    app.pump();
    assert_eq!(app.stored(1).map(|p| p.page), Some(2));
}

#[gpui::test]
fn back_from_the_full_reader_returns_to_the_screen_under_it(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.keys("ctrl-1");
    app.continue_reading();
    app.keys("pagedown");
    app.keys("alt-left");
    assert!(app.view().is_none());
    assert_eq!(app.route(), Route::Library, "the history did not move");
    app.pump();
    assert_eq!(app.stored(1).map(|p| p.page), Some(1));
}

#[gpui::test]
fn the_full_reader_hides_the_schedule_under_it(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let root = app.root.clone();
    root.update(app.cx, |r, cx| r.navigate(Route::Schedule, cx));
    app.draw();
    let seen =
        |app: &mut App<'_>| root.read_with(app.cx, |r, cx| r.schedule_view().read(cx).visible());
    assert!(seen(&mut app));
    app.continue_reading();
    assert!(app.view().is_some());
    assert!(!seen(&mut app), "the full reader covers it");
    app.keys("escape");
    assert!(app.view().is_none());
    assert_eq!(app.route(), Route::Schedule);
    assert!(seen(&mut app), "seen again once the reader closes");
}

#[gpui::test]
fn the_full_reader_hides_discover_under_it(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let root = app.root.clone();
    root.update(app.cx, |r, cx| r.navigate(Route::Discover, cx));
    app.draw();
    let seen =
        |app: &mut App<'_>| root.read_with(app.cx, |r, cx| r.discover_view().read(cx).visible());
    assert!(seen(&mut app));
    app.continue_reading();
    assert!(app.view().is_some());
    assert!(!seen(&mut app), "the full reader covers it");
    app.keys("escape");
    assert!(app.view().is_none());
    assert_eq!(app.route(), Route::Discover);
    assert!(seen(&mut app), "seen again once the reader closes");
}

#[gpui::test]
fn a_page_saved_on_closing_is_on_disk_before_the_worker_runs(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.keys("pagedown");
    app.keys("escape");
    // Quit with the sync worker's queue never run.
    TestAppContext::update(app.cx, gpui::App::shutdown);
    assert_eq!(app.stored(1).map(|p| p.page), Some(1));
}

#[gpui::test]
fn the_last_page_is_written_as_the_window_closes(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.keys("pagedown pagedown");
    // Only the window holds the root now, as in the app.
    let App {
        cx,
        root,
        store,
        chapters,
        dir: _dir,
        ..
    } = app;
    drop(root);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(
        store.progress(chapters[1]).unwrap().map(|p| p.page),
        Some(2)
    );
}

#[gpui::test]
fn a_read_chapter_stays_read_when_a_page_is_turned_in_it(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    assert_eq!(app.chapter(), Some(app.chapters[1]));
    // Finished elsewhere after this session read its chapters, as when a
    // write that finished it lands after the reopen read the rows.
    let read = ChapterProgress {
        page: 4,
        completed: true,
        updated_at: Timestamp::from_millis(10),
    };
    app.store.set_progress(app.chapters[1], read).unwrap();
    app.keys("pagedown");
    app.keys("escape");
    let stored = app.stored(1).unwrap();
    assert_eq!(stored.page, 1);
    assert!(stored.completed, "the write kept it read");
}

#[gpui::test]
fn leaving_before_the_chapter_arrives_cancels_it(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let key = WorkKey::Local(app.work);
    app.root.update(app.cx, |r, cx| {
        r.navigate(Route::Reader(key), cx);
        r.navigate(Route::Library, cx);
    });
    app.draw();
    assert!(app.view().is_none(), "no reader over the library");
    assert_eq!(app.route(), Route::Library);

    app.root
        .update(app.cx, |r, cx| r.navigate(Route::Reader(key), cx));
    app.cx.simulate_keystrokes("alt-left");
    app.draw();
    assert!(app.view().is_none(), "back cancels it too");
    assert_eq!(app.route(), Route::Library, "and stays put");
}

#[gpui::test]
fn home_holds_still_under_the_full_reader(cx: &mut TestAppContext) {
    use crate::ui::home::INTERVAL;
    let mut app = app(cx);
    let index = |app: &mut App<'_>| {
        app.root
            .read_with(app.cx, |r, cx| r.home_view().read(cx).index())
    };
    app.continue_reading();
    app.cx.executor().advance_clock(INTERVAL * 3);
    app.draw();
    assert_eq!(index(&mut app), 0, "no autoplay under the reader");
    app.keys("escape");
    app.cx.executor().advance_clock(INTERVAL);
    app.draw();
    assert_eq!(index(&mut app), 1, "back on Home it plays again");
}

#[gpui::test]
fn the_last_page_is_written_as_the_app_quits(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.keys("pagedown pagedown pagedown");
    // Not through the window: quitting closes it.
    TestAppContext::update(app.cx, gpui::App::shutdown);
    assert_eq!(
        app.stored(1).map(|p| p.page),
        Some(3),
        "written without the worker"
    );
}

#[gpui::test]
fn finishing_an_earlier_chapter_never_lowers_the_tracker(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let read = |at| ChapterProgress {
        page: 4,
        completed: true,
        updated_at: Timestamp::from_millis(at),
    };
    app.store.set_progress(app.chapters[2], read(10)).unwrap();
    // Chapter 3 is read here; the tracker hears of it.
    app.reading().update(app.cx, |r, cx| {
        r.open(WorkKey::Local(app.work), Some(app.chapters[2]), cx);
    });
    app.draw();
    app.keys("end");
    app.pump();
    assert_eq!(app.queued(), Some(3));

    // Reading chapter 2 again, to its end, asks for nothing lower.
    app.reading().update(app.cx, |r, cx| {
        r.open(WorkKey::Local(app.work), Some(app.chapters[1]), cx);
    });
    app.draw();
    app.keys("end");
    app.pump();
    assert!(app.stored(1).unwrap().completed);
    assert_eq!(app.queued(), Some(3), "still chapter 3");

    // And going back a page in a read chapter keeps it read.
    app.keys("home");
    app.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    app.draw();
    app.pump();
    let again = app.stored(1).unwrap();
    assert_eq!(again.page, 0);
    assert!(again.completed, "a read chapter stays read");
}

#[gpui::test]
fn the_next_chapter_opens_in_the_same_dock(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.present(Presentation::Docked);
    let view = app.view().unwrap();
    view.update(app.cx, |v, cx| v.set_dock_width(500.0, cx));
    assert!(app.cx.debug_bounds("reader-next-chapter").is_none());
    app.update_focus_to_reader();
    app.keys("end");
    let reading = app.reading();
    assert!(reading.read_with(app.cx, |r, _| r.offers_next()));
    let next = app
        .cx
        .debug_bounds("reader-next-chapter")
        .expect("the next chapter is offered");
    app.cx.simulate_click(next.center(), Modifiers::none());
    app.draw();
    assert_eq!(app.chapter(), Some(app.chapters[2]));
    assert_eq!(app.page(), 0);
    assert_eq!(app.presentation(), Some(Presentation::Docked));
    let view = app.view().unwrap();
    assert_eq!(view.read_with(app.cx, |v, _| v.dock_width()), 500.0);
    assert!(
        !reading.read_with(app.cx, |r, _| r.offers_next()),
        "not before this one is finished"
    );
}

#[gpui::test]
fn the_reader_layout_is_kept_for_the_next_session(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.keys("h");
    let view = app.view().unwrap();
    assert!(view.read_with(app.cx, |v, _| v.immersive()));
    view.update(app.cx, |v, cx| v.pick_fit(Fit::Width, cx));
    app.draw();
    let stored = app
        .cx
        .update(|_, cx| Prefs::settings(cx).reader_layout.clone());
    assert!(stored.immersive, "not saved: {stored:?}");
    assert_eq!(
        stored.fits.get("single").map(String::as_str),
        Some("width"),
        "{stored:?}"
    );
    // The dock's width, dragged.
    app.present(Presentation::Docked);
    app.cx.executor().advance_clock(Duration::from_secs(1));
    app.draw();
    let handle = app.cx.debug_bounds("dock-resize").expect("the handle");
    let (x, y) = (handle.center().x, handle.center().y);
    app.cx.simulate_mouse_down(
        gpui::point(x, y),
        gpui::MouseButton::Left,
        Modifiers::none(),
    );
    app.cx.simulate_mouse_move(
        gpui::point(x - gpui::px(100.0), y),
        Some(gpui::MouseButton::Left),
        Modifiers::none(),
    );
    app.cx.simulate_mouse_up(
        gpui::point(x - gpui::px(100.0), y),
        gpui::MouseButton::Left,
        Modifiers::none(),
    );
    app.draw();
    let width = view.read_with(app.cx, |v, _| v.dock_width());
    assert!((width - (DOCK_DEFAULT + 100.0)).abs() < 0.5, "{width}");
    let stored = app
        .cx
        .update(|_, cx| Prefs::settings(cx).reader_layout.clone());
    assert_eq!(stored.dock_width, Some(width));
    // The mini card's size.
    app.present(Presentation::Mini);
    view.update(app.cx, |v, cx| {
        v.set_mini_size(crate::reader_view::MiniSize::Large, cx);
    });
    app.draw();
    let stored = app
        .cx
        .update(|_, cx| Prefs::settings(cx).reader_layout.clone());
    assert_eq!(stored.mini_width, Some(440.0));
    app.present(Presentation::Full);
    app.keys("escape");
    assert!(app.view().is_none(), "the reader stayed open");
    app.continue_reading();
    let view = app.view().unwrap();
    assert!(
        view.read_with(app.cx, |v, _| v.immersive()),
        "the next session forgot"
    );
    assert_eq!(view.read_with(app.cx, |v, _| v.fit()), Fit::Width);
    assert!((view.read_with(app.cx, |v, _| v.dock_width()) - width).abs() < 0.5);
    assert!((view.read_with(app.cx, |v, _| v.mini_width()) - 440.0).abs() < 0.5);
}

#[test]
fn a_stored_layout_reads_back_and_unknown_fits_fall_back() {
    let mut stored = ReaderLayout::default();
    let mut layout = layout_of(&stored, Fit::Page);
    assert_eq!(layout.fits, [Fit::Page, Fit::Page, Fit::Width]);
    layout.fits[1] = Fit::Height;
    layout.fits[2] = Fit::Original;
    store_layout(layout, Fit::Page, &mut stored);
    // Only what differs from the default is written.
    assert_eq!(stored.fits.len(), 2, "{stored:?}");
    assert_eq!(layout_of(&stored, Fit::Page), layout);
    // The mini card's corner and size.
    layout.corner = crate::reader_view::Corner::TopLeft;
    layout.mini_width = 320.0;
    store_layout(layout, Fit::Page, &mut stored);
    assert_eq!(stored.mini_corner.as_deref(), Some("top-left"));
    assert_eq!(layout_of(&stored, Fit::Page), layout);
    stored.mini_corner = Some("middle".into());
    assert_eq!(
        layout_of(&stored, Fit::Page).corner,
        crate::reader_view::Corner::BottomRight
    );
    // A name from a newer version reads as the default.
    stored.fits.insert("single".into(), "zoomed-to-fill".into());
    assert_eq!(layout_of(&stored, Fit::Width).fits[0], Fit::Width);
    let text = "[reader_layout]\nimmersive = 3\nfits = { spread = \"height\" }\n";
    let parsed: crate::settings::Settings = toml::from_str(text).unwrap();
    assert!(
        !parsed.reader_layout.immersive,
        "a broken value reads as off"
    );
    assert_eq!(
        layout_of(&parsed.reader_layout, Fit::Page).fits[1],
        Fit::Height
    );
}

impl App<'_> {
    fn update_focus_to_reader(&mut self) {
        let view = self.view().unwrap();
        self.cx.update(|window, cx| {
            let handle = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&handle, cx);
        });
        self.draw();
    }
}

#[gpui::test]
fn docked_and_mini_readers_survive_browsing(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    app.present(Presentation::Docked);
    assert!(app.cx.debug_bounds("reader-dock").is_some());
    app.keys("ctrl-1");
    app.keys("ctrl-,");
    app.keys("alt-left");
    assert_eq!(app.route(), Route::Library);
    assert_eq!(app.presentation(), Some(Presentation::Docked));
    assert!(app.cx.debug_bounds("reader-dock").is_some(), "still drawn");

    app.present(Presentation::Mini);
    app.keys("alt-right");
    app.keys("ctrl-k");
    app.cx.simulate_input("settings");
    app.keys("enter");
    assert_eq!(app.route(), Route::Settings);
    assert_eq!(app.presentation(), Some(Presentation::Mini));
    assert!(app.cx.debug_bounds("mini-card").is_some());

    // Opening the work again brings the same reader back to full.
    let view = app.view().unwrap();
    app.continue_reading();
    assert_eq!(app.presentation(), Some(Presentation::Full));
    assert_eq!(app.view(), Some(view), "the same session");
    assert!(app.reader_focused());
}

#[gpui::test]
fn escape_closes_the_full_reader_then_the_dock(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    // The palette over the full reader takes Esc first.
    app.keys("ctrl-k");
    app.keys("escape");
    let palette_open = app.root.read_with(app.cx, |r, _| r.palette().is_some());
    assert!(!palette_open);
    assert_eq!(app.presentation(), Some(Presentation::Full));
    app.keys("escape");
    assert!(app.view().is_none(), "Esc closes the full reader");

    // Docked, with the app focused.
    app.continue_reading();
    app.present(Presentation::Docked);
    app.keys("ctrl-1");
    assert!(!app.reader_focused(), "docked, the app keeps focus");
    // The palette takes the first Esc, the dock the second.
    app.keys("ctrl-k");
    app.keys("escape");
    let palette_open = app.root.read_with(app.cx, |r, _| r.palette().is_some());
    assert!(!palette_open);
    assert_eq!(app.presentation(), Some(Presentation::Docked));
    app.keys("escape");
    assert!(app.view().is_none(), "then the dock closes");
    assert_eq!(app.route(), Route::Library);

    // The mini card stays: Esc only closes it when it has focus.
    app.continue_reading();
    app.present(Presentation::Mini);
    app.keys("ctrl-1");
    app.keys("escape");
    assert_eq!(app.presentation(), Some(Presentation::Mini));
}

#[gpui::test]
fn the_mode_is_remembered_per_work(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    let view = app.view().unwrap();
    assert_eq!(view.read_with(app.cx, |v, _| v.mode()), Mode::Single);
    view.update(app.cx, |v, cx| v.set_mode(Mode::Webtoon, cx));
    app.draw();
    app.keys("escape");
    let work = app.work;
    let stored = app
        .cx
        .update(|_, cx| Prefs::settings(cx).reading.mode(work));
    assert_eq!(stored, Some(ReadingMode::Webtoon));
    app.continue_reading();
    let view = app.view().unwrap();
    assert_eq!(view.read_with(app.cx, |v, _| v.mode()), Mode::Webtoon);
}

#[gpui::test]
fn chapters_open_with_the_reader_defaults_unless_the_work_has_its_own(cx: &mut TestAppContext) {
    use crate::settings::{PageFit, ReadMode};
    let mut app = app(cx);
    app.cx.update(|_, cx| {
        Prefs::update(cx, |s| {
            s.reader.mode = ReadMode::Spread;
            s.reader.fit = PageFit::Width;
            s.reader.rtl = false;
        });
    });
    app.continue_reading();
    let view = app.view().unwrap();
    let (mode, fit, direction) = view.read_with(app.cx, |v, _| (v.mode(), v.fit(), v.direction()));
    assert_eq!(mode, Mode::Spread);
    assert_eq!(fit, Fit::Width);
    assert_eq!(direction, Direction::LeftToRight, "the book names none");
    view.update(app.cx, |v, cx| v.set_mode(Mode::Single, cx));
    app.draw();
    app.keys("escape");
    app.continue_reading();
    let view = app.view().unwrap();
    assert_eq!(
        view.read_with(app.cx, |v, _| v.mode()),
        Mode::Single,
        "the work's own choice wins over the default"
    );
}

#[gpui::test]
fn an_open_reader_takes_a_new_default_fit(cx: &mut TestAppContext) {
    use crate::settings::PageFit;
    let mut app = app(cx);
    app.continue_reading();
    let view = app.view().unwrap();
    view.update(app.cx, |v, cx| v.pick_fit(Fit::Height, cx));
    app.draw();
    assert_eq!(view.read_with(app.cx, |v, _| v.fit()), Fit::Height);
    // As Settings → Reader does: a new default, and the kept fits gone.
    app.cx.update(|_, cx| {
        Prefs::update(cx, |s| {
            s.reader.fit = PageFit::Width;
            s.reader_layout.fits.clear();
        });
    });
    app.draw();
    let fits = view.read_with(app.cx, |v, _| v.layout().fits);
    assert_eq!(fits, [Fit::Width, Fit::Width, Fit::Width]);
    assert!(
        app.cx
            .update(|_, cx| Prefs::settings(cx).reader_layout.fits.is_empty()),
        "taking the default writes nothing back"
    );
    // A fit picked in the reader after it holds, and another setting
    // changing leaves it be.
    view.update(app.cx, |v, cx| v.pick_fit(Fit::Page, cx));
    app.cx
        .update(|_, cx| Prefs::update(cx, |s| s.reader.rtl = !s.reader.rtl));
    app.draw();
    assert_eq!(view.read_with(app.cx, |v, _| v.fit()), Fit::Page);
}

#[gpui::test]
fn a_book_that_names_no_direction_opens_right_to_left_by_default(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    let view = app.view().unwrap();
    assert_eq!(
        view.read_with(app.cx, |v, _| v.direction()),
        Direction::RightToLeft
    );
}

#[test]
fn page_fit_defaults_map_to_the_reader() {
    use crate::settings::{PageFit, ReadMode};
    assert_eq!(fit_of(PageFit::Page), Fit::Page);
    assert_eq!(fit_of(PageFit::Height), Fit::Height);
    assert_eq!(fit_of(PageFit::Width), Fit::Width);
    for (stored, mode) in [
        (ReadMode::Single, Mode::Single),
        (ReadMode::Spread, Mode::Spread),
        (ReadMode::Webtoon, Mode::Webtoon),
    ] {
        assert_eq!(default_mode(stored), mode);
    }
}

#[gpui::test]
fn a_chapter_that_cannot_be_opened_says_so(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let path = app.dir.path().join("library/Lantern Atlas/c002.cbz");
    std::fs::write(&path, b"not an archive").unwrap();
    app.continue_reading();
    assert!(app.view().is_none());
    let reading = app.reading();
    assert!(reading.read_with(app.cx, |r, _| r.failed()));
    let dismiss = app
        .cx
        .debug_bounds("reader-open-failed-dismiss")
        .expect("the notice is drawn");
    app.cx.simulate_click(dismiss.center(), Modifiers::none());
    app.draw();
    assert!(!reading.read_with(app.cx, |r, _| r.failed()));
}

#[gpui::test]
fn opening_a_chapter_the_last_account_finished_reads_nothing_for_the_next(cx: &mut TestAppContext) {
    let mut app = app(cx);
    // The first account finished chapter 4 on this device.
    let finished = ChapterProgress {
        page: 4,
        completed: true,
        updated_at: Timestamp::from_system_time(std::time::SystemTime::now()),
    };
    app.store.set_progress(app.chapters[3], finished).unwrap();
    // It signs out; another account, with the work at 0, signs in.
    let services = app.services.clone();
    let _out = services.read_with(app.cx, |s, _| s.sign_out());
    app.pump();
    app.fake.switch_account(tracker::Viewer {
        id: tracker::UserId(8),
        name: "second-reader".into(),
        display_adult: None,
        title_language: None,
        avatar: None,
    });
    app.fake.put_entry(tracker::fake::entry(
        tracker::MediaKind::Manga,
        10,
        "Lantern Atlas",
        tracker::ListStatus::Planning,
        0,
    ));
    let viewer = tracker::Tracker::viewer(app.fake.as_ref(), &fixtures::token()).unwrap();
    let _in = services.read_with(app.cx, |s, _| s.sign_in(fixtures::token(), viewer));
    app.pump();
    app.worker.pass();
    app.draw();
    let writes = app.fake.writes().len();

    // It opens chapter 4 and turns a page.
    app.reading().update(app.cx, |r, cx| {
        r.open(WorkKey::Local(app.work), Some(app.chapters[3]), cx);
    });
    app.draw();
    app.keys("pagedown");
    app.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    app.draw();
    app.pump();
    app.worker.pass();
    app.draw();
    assert_eq!(
        app.stored(3).map(|p| (p.page, p.completed)),
        Some((1, true))
    );
    assert_eq!(app.queued(), None, "nothing queued for it");
    assert_eq!(app.fake.writes().len(), writes, "nothing sent to it");
    assert_eq!(
        app.fake.entries(tracker::MediaKind::Manga)[0]
            .progress
            .count,
        0
    );
}

#[gpui::test]
fn the_mini_card_never_covers_the_sidebar(cx: &mut TestAppContext) {
    use crate::reader_view::Corner;
    let mut app = app(cx);
    app.continue_reading();
    app.present(Presentation::Mini);
    let view = app.view().unwrap();
    view.update(app.cx, |v, cx| v.set_corner(Corner::BottomLeft, cx));
    app.draw();
    app.draw();
    let card = app.cx.debug_bounds("mini-card").expect("the card");
    let chip = app
        .cx
        .debug_bounds("activity-chip")
        .or_else(|| app.cx.debug_bounds("activity-mark"))
        .expect("the activity indicator");
    let sidebar = app.cx.update(|window, cx| {
        let theme = crate::theme::Theme::get(cx).clone();
        app.root.read(cx).sidebar().read(cx).width(window, &theme)
    });
    assert!(card.left() >= sidebar, "{card:?} over the sidebar");
    assert!(card.left() > chip.right(), "{card:?} covers {chip:?}");
}

#[gpui::test]
fn the_mini_card_follows_the_folded_sidebar(cx: &mut TestAppContext) {
    use crate::reader_view::Corner;
    use crate::ui::sidebar::NARROW_SIDEBAR;
    let mut app = app(cx);
    app.continue_reading();
    app.present(Presentation::Mini);
    let view = app.view().unwrap();
    view.update(app.cx, |v, cx| v.set_corner(Corner::BottomLeft, cx));
    app.draw();
    let area = |app: &mut App<'_>| {
        app.cx
            .debug_bounds("reader-mini-area")
            .expect("the mini area")
    };
    let full = app
        .cx
        .update(|_, cx| crate::theme::Theme::get(cx).layout.sidebar);
    assert_eq!(area(&mut app).left(), full, "beside the full sidebar");
    app.keys("ctrl-b");
    let folded = app
        .root
        .read_with(app.cx, |r, cx| r.sidebar().read(cx).is_collapsed());
    assert!(
        folded,
        "ctrl-b did not fold the sidebar under the mini card"
    );
    // Halfway through the slide: the area keeps clear of the edge as it
    // closes in.
    let fast = app
        .cx
        .update(|_, cx| crate::theme::Theme::get(cx).motion.fast);
    let frame = |app: &mut App<'_>| {
        app.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    };
    frame(&mut app);
    app.cx.executor().advance_clock(fast / 2);
    frame(&mut app);
    frame(&mut app);
    let edge = app.cx.debug_bounds("sidebar").expect("the sidebar").right();
    let mid = area(&mut app).left();
    assert!(
        mid >= edge,
        "mid-fold the mini area at {mid:?} is under the sidebar's edge at {edge:?}"
    );
    assert!(
        mid < full,
        "mid-fold the area did not follow the edge: {mid:?}"
    );
    // The slide's end redraws the root, which moves the area to the rail.
    let told = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = told.clone();
    let root = app.root.clone();
    app.cx.update(|_, cx| {
        cx.observe(&root, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    app.cx.executor().advance_clock(fast);
    app.cx.run_until_parked();
    assert!(
        told.get() > 0,
        "nothing redrew the root once the slide ended"
    );
    app.draw();
    assert_eq!(
        area(&mut app).left(),
        NARROW_SIDEBAR,
        "the mini area kept the full sidebar's width once it folded"
    );
}

#[gpui::test]
fn a_local_works_page_shows_a_skeleton_until_its_chapters_are_read(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let key = WorkKey::Local(app.work);
    app.root
        .update(app.cx, |r, cx| r.navigate(Route::Work(key), cx));
    // One frame, before the background read of the chapters has run.
    app.cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let page = app
        .root
        .read_with(app.cx, |r, cx| r.work_view().read(cx).is_loading());
    assert!(page, "the page did not say it is reading");
    assert!(app.cx.debug_bounds("work-skeleton").is_some());
    app.draw();
    let work = app.root.read_with(app.cx, |r, _| r.work_view().clone());
    assert!(!work.read_with(app.cx, |w, _| w.is_loading()));
    assert!(!work.read_with(app.cx, |w, _| w.chapters().is_empty()));
    assert!(app.cx.debug_bounds("work-skeleton").is_none());
}

#[gpui::test]
fn the_mini_card_is_never_placed_before_its_area_is_measured(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    // A new reader, its area beside the sidebar not measured yet.
    app.present(Presentation::Mini);
    let view = app.view().unwrap();
    let frames = view.read_with(app.cx, |v, _| v.cards_drawn().to_vec());
    assert!(!frames.is_empty(), "the card was never drawn");
    assert!(
        frames.iter().all(|measured| *measured),
        "a frame placed the card from the window, not its area: {frames:?}"
    );
    let width = app.cx.update(|window, _| window.viewport_size().width);
    let card = app
        .cx
        .debug_bounds("mini-card")
        .expect("drawn once measured");
    assert!(card.right() <= width, "{card:?}");
}

#[gpui::test]
fn ctrl_b_leaves_the_sidebar_under_the_full_reader(cx: &mut TestAppContext) {
    let mut app = app(cx);
    app.continue_reading();
    assert_eq!(app.presentation(), Some(Presentation::Full));
    let folded = |app: &mut App<'_>| {
        app.root
            .read_with(app.cx, |r, cx| r.sidebar().read(cx).is_collapsed())
    };
    app.keys("ctrl-b");
    assert!(!folded(&mut app), "the reader covers the sidebar");
    app.present(Presentation::Docked);
    app.keys("ctrl-b");
    assert!(folded(&mut app), "docked, the sidebar shows and folds");
}
