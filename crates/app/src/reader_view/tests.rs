// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The reader through a real GPUI test window: keys, wheel, modes, events,
//! the dock, the mini card and failing pages.

#[path = "../../tests/fixtures/cbz.rs"]
mod cbz;

use std::{cell::RefCell, rc::Rc, sync::Arc};

use domain::ids::ChapterId;
use gpui::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton, ParentElement, Render,
    ScrollDelta, ScrollEvent, Styled, TestAppContext, VisualTestContext, Window, div, point, px,
};
use reader::{Direction, Page, PageSource, ReaderError};

use super::*;
use crate::{
    i18n::I18n,
    images::{DEFAULT_BUDGET, ImageCache, ImageInput, ImageState},
    scroll::ScrollMotion,
    theme::Theme,
};

/// A book in memory. `None` pages fail to read.
struct FakeBook {
    pages: Vec<Page>,
    data: Vec<Option<Vec<u8>>>,
    direction: Option<Direction>,
    skipped: usize,
}

impl FakeBook {
    fn new(count: usize) -> Self {
        Self {
            pages: (0..count)
                .map(|i| Page {
                    name: format!("{i:03}.png").into(),
                    size: None,
                })
                .collect(),
            data: (0..count).map(|i| Some(cbz::page_png(i, 32, 48))).collect(),
            direction: None,
            skipped: 0,
        }
    }
}

impl PageSource for FakeBook {
    fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        match self.data.get(index) {
            Some(Some(bytes)) => Ok(bytes.clone()),
            Some(None) => Err(ReaderError::Io(std::io::Error::other("unreadable"))),
            None => Err(ReaderError::PageOutOfRange {
                index,
                count: self.data.len(),
            }),
        }
    }

    fn direction(&self) -> Option<Direction> {
        self.direction
    }

    fn skipped(&self) -> usize {
        self.skipped
    }
}

const CHAPTER: ChapterId = ChapterId::from_raw(7);

fn book(source: impl PageSource + 'static) -> Book {
    Book {
        source: Arc::new(source),
        chapter: CHAPTER,
        key: "test".into(),
        title: "A Fictional Work".into(),
        chapter_label: "Chapter 1".into(),
    }
}

/// Lays the reader out as a host would for each presentation.
struct Host {
    reader: Entity<ReaderView>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reader = self.reader.clone();
        match self.reader.read(cx).presentation() {
            Presentation::Full => div().size_full().child(reader),
            Presentation::Docked => div().size_full().flex().child(div().flex_1()).child(reader),
            Presentation::Mini => div()
                .size_full()
                .relative()
                .child(div().size_full())
                .child(reader),
        }
    }
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    images: Entity<ImageCache>,
    events: Rc<RefCell<Vec<ReaderEvent>>>,
}

fn open(cx: &mut TestAppContext, source: FakeBook, start: usize, mode: Mode) -> Rig<'_> {
    open_book(cx, book(source), start, mode)
}

fn open_book(cx: &mut TestAppContext, book: Book, start: usize, mode: Mode) -> Rig<'_> {
    cx.update(|cx| {
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(key_bindings());
    });
    let images = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
    let cache = images.clone();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let reader = cx.new(|cx| ReaderView::new(book, start, mode, cache, cx));
        let focus = reader.read(cx).focus.clone();
        window.focus(&focus, cx);
        Host { reader }
    });
    let reader = host.read_with(cx, |host, _| host.reader.clone());
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    cx.update(|_, cx| {
        cx.subscribe(&reader, move |_, event: &ReaderEvent, _| {
            sink.borrow_mut().push(*event);
        })
        .detach();
    });
    let mut rig = Rig {
        cx,
        reader,
        images,
        events,
    };
    rig.draw();
    rig
}

impl Rig<'_> {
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

    fn page(&mut self) -> usize {
        self.reader.read_with(self.cx, |reader, _| reader.page())
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut ReaderView, &mut Context<ReaderView>) -> R) -> R {
        let reader = self.reader.clone();
        let result = self.cx.update(|_, cx| reader.update(cx, f));
        self.draw();
        result
    }

    fn state(&mut self, index: usize) -> PageState {
        self.update(|reader, cx| reader.page_state(index, cx))
    }

    fn progress(&self) -> Vec<u32> {
        self.events
            .borrow()
            .iter()
            .filter_map(|e| match e {
                ReaderEvent::ProgressChanged { page, .. } => Some(*page),
                _ => None,
            })
            .collect()
    }

    fn count(&self, wanted: ReaderEvent) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|e| **e == wanted)
            .count()
    }

    fn viewport(&mut self) -> (f32, f32) {
        self.cx.update(|window, _| {
            let size = window.viewport_size();
            (size.width.as_f32(), size.height.as_f32())
        })
    }

    fn mouse_down(&mut self, x: f32, y: f32) {
        self.cx
            .simulate_mouse_down(point(px(x), px(y)), MouseButton::Left, Modifiers::none());
        self.draw();
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        self.cx.simulate_mouse_move(
            point(px(x), px(y)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        self.draw();
    }

    fn mouse_up(&mut self, x: f32, y: f32) {
        self.cx
            .simulate_mouse_up(point(px(x), px(y)), MouseButton::Left, Modifiers::none());
        self.draw();
    }

    fn wheel(&mut self, delta: ScrollDelta) {
        let (w, h) = self.viewport();
        self.cx.simulate_event(ScrollEvent {
            position: point(px(w / 2.0), px(h / 2.0)),
            delta,
            ..Default::default()
        });
        self.draw();
    }
}

#[gpui::test]
fn arrows_follow_the_book_direction_and_keys_reach_the_ends(cx: &mut TestAppContext) {
    // No declared direction: right to left, as manga reads.
    let mut rig = open(cx, FakeBook::new(6), 0, Mode::Single);
    rig.keys("left");
    assert_eq!(rig.page(), 1, "left turns forward in a right-to-left book");
    rig.keys("right");
    assert_eq!(rig.page(), 0);
    rig.keys("pagedown pagedown");
    assert_eq!(rig.page(), 2);
    rig.keys("pageup");
    assert_eq!(rig.page(), 1);
    rig.keys("end");
    assert_eq!(rig.page(), 5);
    rig.keys("pagedown");
    assert_eq!(rig.page(), 5, "the last page stays");
    rig.keys("home");
    assert_eq!(rig.page(), 0);
    assert_eq!(rig.count(ReaderEvent::Close), 0);
    rig.keys("escape");
    assert_eq!(rig.count(ReaderEvent::Close), 1);
}

#[gpui::test]
fn a_left_to_right_book_turns_forward_with_the_right_arrow(cx: &mut TestAppContext) {
    let mut source = FakeBook::new(4);
    source.direction = Some(Direction::LeftToRight);
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.keys("right");
    assert_eq!(rig.page(), 1);
    rig.keys("left");
    assert_eq!(rig.page(), 0);
}

#[gpui::test]
fn spreads_step_by_two_after_the_cover(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(6), 4, Mode::Single);
    rig.update(|reader, cx| reader.set_mode(Mode::Spread, cx));
    assert_eq!(rig.page(), 3, "page 4 is shown with page 3");
    let visible = rig.reader.read_with(rig.cx, |r, _| r.visible());
    assert_eq!(visible, 3..5);
    rig.keys("pagedown");
    assert_eq!(rig.page(), 5);
    rig.keys("home pagedown");
    let visible = rig.reader.read_with(rig.cx, |r, _| r.visible());
    assert_eq!(visible, 1..3, "the cover is alone, then pages pair up");

    rig.update(|reader, cx| reader.set_mode(Mode::Webtoon, cx));
    rig.keys("pagedown");
    assert_eq!(rig.page(), 2, "the strip steps one page at a time");
    rig.update(|reader, cx| reader.set_mode(Mode::Single, cx));
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.mode()), Mode::Single);
}

#[gpui::test]
fn progress_is_reported_once_turning_pauses(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(10), 0, Mode::Single);
    for _ in 0..3 {
        rig.keys("pagedown");
        rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE / 3);
        rig.draw();
    }
    assert!(rig.progress().is_empty(), "reported while still turning");
    rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE);
    rig.draw();
    assert_eq!(rig.progress(), [3]);

    // Closing reports at once.
    rig.keys("pagedown");
    rig.keys("escape");
    assert_eq!(rig.progress(), [3, 4]);
    let events = rig.events.borrow().clone();
    assert_eq!(events.last(), Some(&ReaderEvent::Close));
}

#[gpui::test]
fn a_spread_reports_its_last_page_and_finishes_the_chapter_once(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(5), 0, Mode::Spread);
    rig.keys("pagedown");
    rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    rig.draw();
    assert_eq!(
        rig.progress(),
        [2],
        "pages 1 and 2 are shown: index 2 is the last"
    );
    let finished = ReaderEvent::ChapterFinished { chapter: CHAPTER };
    assert_eq!(rig.count(finished), 0);
    rig.keys("end");
    assert_eq!(rig.count(finished), 1);
    rig.keys("home end");
    assert_eq!(rig.count(finished), 1, "finished twice");
}

#[gpui::test]
fn a_failing_page_shows_its_error_and_reading_goes_on(cx: &mut TestAppContext) {
    let mut source = FakeBook::new(5);
    source.data[1] = None;
    source.data[2] = Some(cbz::BROKEN_PAGE.to_vec());
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.keys("pagedown");
    assert_eq!(rig.state(1).error(), Some(PageError::Unreadable));
    rig.keys("pagedown");
    assert_eq!(rig.state(2).error(), Some(PageError::Unsupported));
    rig.keys("pagedown");
    assert_eq!(rig.page(), 3);
    assert!(rig.state(3).is_ready(), "the page after a broken one loads");

    // Trying again reads the page anew; it still fails, and says so.
    rig.update(|reader, cx| reader.retry(1, cx));
    assert_eq!(rig.state(1).error(), Some(PageError::Unreadable));
}

#[gpui::test]
fn the_pages_around_the_current_one_are_preloaded(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(10), 4, Mode::Single);
    let images = rig.images.clone();
    let cached = |index: usize, rig: &mut Rig<'_>| {
        let mut asked = false;
        let state = rig.cx.update(|_, cx| {
            images.update(cx, |cache, cx| {
                cache.request(
                    format!("reader:test:{index}"),
                    || {
                        asked = true;
                        ImageInput::Bytes(Arc::from(&b""[..]))
                    },
                    cx,
                )
            })
        });
        !asked && matches!(state, ImageState::Ready(_))
    };
    assert!(cached(4, &mut rig));
    assert!(cached(5, &mut rig), "the next page is not preloaded");
    assert!(cached(3, &mut rig), "the previous page is not preloaded");
    assert!(!cached(8, &mut rig), "far pages are loaded too early");
}

#[gpui::test]
fn the_wheel_turns_pages_in_paged_modes(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.wheel(ScrollDelta::Lines(point(0.0, -1.0)));
    assert_eq!(rig.page(), 1);
    rig.wheel(ScrollDelta::Lines(point(0.0, 1.0)));
    assert_eq!(rig.page(), 0);
}

#[gpui::test]
fn the_wheel_scrolls_the_strip_in_webtoon_mode(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(ScrollMotion {
            wheel: false,
            ..ScrollMotion::default()
        });
    });
    let mut rig = open(cx, FakeBook::new(6), 0, Mode::Webtoon);
    let (width, _) = rig.viewport();
    // Pages are 32×48, shown as wide as the window.
    let page_height = width * 1.5;
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-200.0))));
    assert_eq!(rig.page(), 0, "a short scroll turned the page");
    let offset = rig
        .reader
        .read_with(rig.cx, |r, _| r.strip.handle().offset().y);
    assert_eq!(offset, px(-200.0));
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-page_height))));
    assert_eq!(rig.page(), 1, "the page under the top edge is current");
}

#[gpui::test]
fn the_bars_hide_when_the_pointer_rests(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let visible = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.controls_visible());
    // Rest the pointer over the page, not over a bar.
    rig.cx
        .simulate_mouse_move(point(px(300.0), px(300.0)), None, Modifiers::none());
    rig.draw();
    assert!(visible(&mut rig));
    rig.cx
        .executor()
        .advance_clock(CONTROLS_IDLE + Duration::from_millis(10));
    rig.draw();
    assert!(!visible(&mut rig));
    rig.cx
        .simulate_mouse_move(point(px(320.0), px(300.0)), None, Modifiers::none());
    rig.draw();
    assert!(visible(&mut rig), "moving the pointer brings the bars back");

    // Over a bar, they stay.
    rig.cx
        .simulate_mouse_move(point(px(320.0), px(10.0)), None, Modifiers::none());
    rig.draw();
    rig.cx.executor().advance_clock(CONTROLS_IDLE * 2);
    rig.draw();
    assert!(visible(&mut rig), "the bars hid under the pointer");
}

#[gpui::test]
fn reduced_motion_turns_the_animations_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(turn_animation(cx).is_some());
        assert!(snap_animation(cx).is_some());
        cx.set_reduce_motion(true);
        assert!(turn_animation(cx).is_none());
        assert!(snap_animation(cx).is_none());
    });
}

#[gpui::test]
fn the_dock_resizes_within_its_range(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Spread);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Docked, cx));
    assert_eq!(rig.count(ReaderEvent::Dock), 1);
    let (width, _) = rig.viewport();
    let edge = width - DOCK_DEFAULT;
    rig.mouse_down(edge, 300.0);
    rig.mouse_move(edge - 50.0, 300.0);
    let dock = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.dock_width());
    assert!((dock(&mut rig) - (DOCK_DEFAULT + 50.0)).abs() < 0.5);
    rig.mouse_move(edge - 500.0, 300.0);
    assert!((dock(&mut rig) - DOCK_MAX).abs() < f32::EPSILON);
    rig.mouse_move(width - 10.0, 300.0);
    assert!((dock(&mut rig) - DOCK_MIN).abs() < f32::EPSILON);
    rig.mouse_up(width - 10.0, 300.0);
    rig.mouse_move(edge - 300.0, 300.0);
    assert!(
        (dock(&mut rig) - DOCK_MIN).abs() < f32::EPSILON,
        "resized after release"
    );

    // Docked, the reader shows one page at a time and still turns.
    rig.keys("pagedown");
    assert_eq!(rig.page(), 1);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..2);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Full, cx));
    assert_eq!(rig.count(ReaderEvent::Expand), 1);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..3);
}

#[gpui::test]
fn the_mini_card_snaps_to_the_nearest_corner(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Mini, cx));
    assert_eq!(rig.count(ReaderEvent::Mini), 1);
    let (w, h) = rig.viewport();
    let area = Extent::new(w, h);
    let corner = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.corner());
    assert_eq!(corner(&mut rig), Corner::BottomRight);
    let (x, y) = corner_origin(Corner::BottomRight, render::MINI_CARD, area);
    // Grab the card in the middle of its page.
    let grab = (x + render::MINI_CARD.w / 2.0, y + render::MINI_CARD.h / 2.0);

    // A press that barely moves is not a drag.
    rig.mouse_down(grab.0, grab.1);
    rig.mouse_move(grab.0 + 2.0, grab.1);
    rig.mouse_up(grab.0 + 2.0, grab.1);
    assert_eq!(corner(&mut rig), Corner::BottomRight);

    // Dropped past the middle towards the top left, it settles there.
    rig.mouse_down(grab.0, grab.1);
    rig.mouse_move(w / 2.0 - 200.0, h / 2.0 - 100.0);
    rig.mouse_up(w / 2.0 - 200.0, h / 2.0 - 100.0);
    assert_eq!(corner(&mut rig), Corner::TopLeft);
    // It eases into the corner, unless motion is reduced.
    rig.cx.executor().advance_clock(SNAP_DURATION * 2);
    rig.draw();

    rig.mouse_down(CORNER_MARGIN + 100.0, CORNER_MARGIN + 200.0);
    rig.mouse_move(w - 50.0, 40.0);
    rig.mouse_up(w - 50.0, 40.0);
    assert_eq!(corner(&mut rig), Corner::TopRight);

    rig.update(|reader, cx| reader.set_presentation(Presentation::Full, cx));
    assert_eq!(rig.count(ReaderEvent::Expand), 1);
}

#[gpui::test]
fn the_generated_cbz_opens_with_the_reader_crate(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fictional.cbz");
    cbz::write_cbz(&path, 4, 40, 60, Some(2));
    let source = reader::open(&path, reader::BookLimits::default()).unwrap();
    assert_eq!(source.len(), 4);
    let book = Book {
        source: Arc::from(source),
        chapter: CHAPTER,
        key: "fixture".into(),
        title: "A Fictional Work".into(),
        chapter_label: "Chapter 1".into(),
    };
    let mut rig = open_book(cx, book, 0, Mode::Single);
    assert!(rig.state(0).is_ready());
    rig.keys("end");
    assert!(rig.state(3).is_ready());
    rig.update(|reader, cx| reader.go_to(2, cx));
    assert_eq!(rig.state(2).error(), Some(PageError::Unsupported));
}

#[gpui::test]
fn skipped_files_are_reported(cx: &mut TestAppContext) {
    let mut source = FakeBook::new(3);
    source.skipped = 2;
    let rig = open(cx, source, 0, Mode::Single);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.skipped()), 2);
}
