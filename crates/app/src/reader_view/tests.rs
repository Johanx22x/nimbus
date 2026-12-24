// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The reader through a real GPUI test window: keys, wheel, modes, events,
//! the dock, the mini card and failing pages.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use domain::ids::ChapterId;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    ParentElement, Render, ScrollDelta, ScrollEvent, Styled, TestAppContext, VisualTestContext,
    Window, div, point, px,
};
use reader::{Direction, Page, PageSource, ReaderError};

use super::*;
use crate::{
    cbz,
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

    /// `count` pages, all `width`×`height`.
    fn sized(count: usize, width: u32, height: u32) -> Self {
        let page = cbz::page_png(0, width, height);
        let mut book = Self::new(0);
        book.pages = (0..count)
            .map(|i| Page {
                name: format!("{i:05}.png").into(),
                size: None,
            })
            .collect();
        book.data = vec![Some(page); count];
        book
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

/// The mini card at its first size.
const MINI_CARD: Extent = mini_card(MiniSize::Small.width());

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
            Presentation::Docked => div()
                .size_full()
                .flex()
                .child(
                    div()
                        .debug_selector(|| "host-main".into())
                        .flex_1()
                        .min_w_0()
                        .h_full(),
                )
                .child(reader),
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

fn open(
    cx: &mut TestAppContext,
    source: impl PageSource + 'static,
    start: usize,
    mode: Mode,
) -> Rig<'_> {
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
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    // As a host does: subscribe in the update that creates the reader.
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let reader = cx.new(|cx| ReaderView::new(book, start, mode, cache, cx));
        cx.subscribe(&reader, move |_, _, event: &ReaderEvent, _| {
            sink.borrow_mut().push(*event);
        })
        .detach();
        let focus = reader.read(cx).focus.clone();
        window.focus(&focus, cx);
        Host { reader }
    });
    let reader = host.read_with(cx, |host, _| host.reader.clone());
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
    rig.keys("left");
    assert_eq!(
        rig.page(),
        2,
        "the arrows step the strip one page at a time"
    );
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

fn no_wheel_easing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(ScrollMotion {
            wheel: false,
            ..ScrollMotion::default()
        });
    });
}

#[gpui::test]
fn the_wheel_scrolls_the_strip_in_webtoon_mode(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::new(6), 0, Mode::Webtoon);
    let (width, _) = rig.viewport();
    // Pages are 32×48, shown as wide as the window.
    let page_height = width * 1.5;
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-200.0))));
    assert_eq!(rig.page(), 0, "a short scroll turned the page");
    let anchor = rig.reader.read_with(rig.cx, |r, _| r.anchor());
    assert_eq!(anchor.page, 0);
    assert!((anchor.fraction * page_height - 200.0).abs() < 0.5);
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-page_height))));
    assert_eq!(rig.page(), 1, "the page under the top edge is current");
}

/// Where page `index` is drawn.
fn page_bounds(rig: &mut Rig<'_>, index: usize) -> Option<gpui::Bounds<gpui::Pixels>> {
    // The selector must be static; tests ask for a handful of pages.
    let name: &'static str = Box::leak(format!("reader-page-{index}").into_boxed_str());
    rig.cx.debug_bounds(name)
}

/// Moves the pointer without a button down.
fn hover(rig: &mut Rig<'_>, x: f32, y: f32) {
    rig.cx
        .simulate_mouse_move(point(px(x), px(y)), None, Modifiers::none());
    rig.draw();
}

fn wait(rig: &mut Rig<'_>, time: Duration) {
    rig.cx.executor().advance_clock(time);
    rig.draw();
}

#[gpui::test]
fn the_bars_stay_while_the_pointer_rests(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    hover(&mut rig, 300.0, 300.0);
    wait(&mut rig, Duration::from_secs(30));
    assert!(rig.reader.read_with(rig.cx, |r, _| r.controls_visible()));
    assert!(rig.cx.debug_bounds("reader-top").is_some());
    assert!(rig.cx.debug_bounds("reader-bottom").is_some());
}

#[gpui::test]
fn immersive_gives_the_page_the_whole_reader(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    hover(&mut rig, w / 2.0, h / 2.0);
    rig.keys("h");
    assert!(rig.reader.read_with(rig.cx, |r, _| r.immersive()));
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 1);
    assert!(rig.cx.debug_bounds("reader-top").is_none());
    assert!(rig.cx.debug_bounds("reader-bottom").is_none());
    let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
    assert_eq!(stage.size, gpui::size(px(w), px(h)));

    // The pointer at the top edge shows the top bar over the page.
    hover(&mut rig, w / 2.0, 4.0);
    assert!(rig.cx.debug_bounds("reader-top").is_some());
    assert!(rig.cx.debug_bounds("reader-bottom").is_none());
    assert_eq!(
        rig.cx.debug_bounds("reader-stage").map(|b| b.size),
        Some(stage.size),
        "the shown bar moved the page"
    );
    // Away from it, it goes a moment later.
    hover(&mut rig, w / 2.0, h / 2.0);
    assert!(
        rig.cx.debug_bounds("reader-top").is_some(),
        "it went at once"
    );
    wait(&mut rig, REVEAL_LINGER + BARS_FADE * 2);
    assert!(rig.cx.debug_bounds("reader-top").is_none());
    // The bottom edge shows the bottom bar.
    hover(&mut rig, w / 2.0, h - 4.0);
    assert!(rig.cx.debug_bounds("reader-bottom").is_some());
    assert!(rig.cx.debug_bounds("reader-top").is_none());

    // H again lays the bars out around the page.
    rig.keys("h");
    assert!(!rig.reader.read_with(rig.cx, |r, _| r.immersive()));
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 2);
    let top = rig.cx.debug_bounds("reader-top").expect("the top bar");
    let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
    assert!(
        stage.top() >= top.bottom() - px(0.5),
        "{stage:?} under {top:?}"
    );
}

#[gpui::test]
fn a_shown_bar_stays_under_the_pointer(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let (w, _) = rig.viewport();
    rig.update(|r, cx| r.set_immersive(true, cx));
    hover(&mut rig, w / 2.0, 4.0);
    hover(&mut rig, w / 2.0, 30.0);
    wait(&mut rig, REVEAL_LINGER * 4);
    assert!(
        rig.cx.debug_bounds("reader-top").is_some(),
        "it hid under the pointer"
    );
    // The top bar's button takes the bars back.
    let button = rig.cx.debug_bounds("immersive").expect("the button");
    rig.cx.simulate_click(button.center(), Modifiers::none());
    rig.draw();
    assert!(!rig.reader.read_with(rig.cx, |r, _| r.immersive()));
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

/// Where the current view's pages are drawn, from the left.
fn pages_x(rig: &mut Rig<'_>) -> f32 {
    rig.cx
        .debug_bounds("reader-pages")
        .expect("the pages are drawn")
        .origin
        .x
        .as_f32()
}

#[gpui::test]
fn a_page_turn_slides_in_unless_motion_is_reduced(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.cx.executor().advance_clock(TURN_DURATION * 2);
    rig.draw();
    let rest = pages_x(&mut rig);
    rig.keys("pagedown");
    let moving = pages_x(&mut rig);
    // Right to left: the next page comes in from the left.
    assert!(moving < rest - TURN_SLIDE / 2.0, "{moving} vs {rest}");
    rig.cx.executor().advance_clock(TURN_DURATION * 2);
    rig.draw();
    assert!((pages_x(&mut rig) - rest).abs() < 0.5);

    rig.cx.update(|_, cx| cx.set_reduce_motion(true));
    rig.keys("pagedown");
    assert!(
        (pages_x(&mut rig) - rest).abs() < 0.5,
        "the page slid with reduced motion"
    );
}

#[gpui::test]
fn the_dock_resizes_within_its_range(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Spread);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Docked, cx));
    assert_eq!(rig.count(ReaderEvent::Dock), 1);
    // Once it has slid in.
    rig.cx.executor().advance_clock(BARS_FADE * 2);
    rig.draw();
    let (width, _) = rig.viewport();
    let edge = width - DOCK_DEFAULT;
    rig.mouse_down(edge, 300.0);
    rig.mouse_move(edge - 50.0, 300.0);
    let dock = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.dock_width());
    assert!((dock(&mut rig) - (DOCK_DEFAULT + 50.0)).abs() < 0.5);
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 0, "kept mid-drag");
    rig.mouse_move(10.0, 300.0);
    assert!((dock(&mut rig) - dock_max(width)).abs() < 0.5);
    assert!(
        dock_max(width) >= width * DOCK_MAX_SHARE - 10.0,
        "wider than before"
    );
    // The screen beside it gives way and never goes under it.
    let main = rig.cx.debug_bounds("host-main").expect("the screen");
    let panel = rig.cx.debug_bounds("reader-dock").expect("the dock");
    assert!(
        main.right() <= panel.left() + px(0.5),
        "{main:?} under {panel:?}"
    );
    assert!((panel.size.width.as_f32() - dock_max(width)).abs() < 0.5);
    rig.mouse_move(width - 10.0, 300.0);
    assert!((dock(&mut rig) - DOCK_MIN).abs() < f32::EPSILON);
    rig.mouse_up(width - 10.0, 300.0);
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 1, "kept on release");
    rig.mouse_move(edge - 300.0, 300.0);
    assert!(
        (dock(&mut rig) - DOCK_MIN).abs() < f32::EPSILON,
        "resized after release"
    );
    let main = rig.cx.debug_bounds("host-main").expect("the screen");
    let panel = rig.cx.debug_bounds("reader-dock").expect("the dock");
    assert!((main.size.width + panel.size.width - px(width)).abs() < px(0.5));

    // Docked, the reader shows one page at a time and still turns.
    rig.keys("pagedown");
    assert_eq!(rig.page(), 1);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..2);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Full, cx));
    assert_eq!(rig.count(ReaderEvent::Expand), 1);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..3);
}

#[gpui::test]
fn the_dock_handle_takes_the_keyboard_and_a_double_click(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Docked, cx));
    rig.cx.executor().advance_clock(BARS_FADE * 2);
    rig.draw();
    let dock = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.dock_width());
    let handle = rig.cx.debug_bounds("dock-resize").expect("the handle");
    // A press focuses it.
    rig.mouse_down(handle.center().x.as_f32(), 300.0);
    rig.mouse_up(handle.center().x.as_f32(), 300.0);
    let before = rig.count(ReaderEvent::LayoutChanged);
    rig.keys("left left");
    assert!((dock(&mut rig) - (DOCK_DEFAULT + 2.0 * DOCK_STEP)).abs() < 0.5);
    assert_eq!(rig.page(), 0, "the arrows turned the page");
    rig.keys("right");
    assert!((dock(&mut rig) - (DOCK_DEFAULT + DOCK_STEP)).abs() < 0.5);
    rig.keys("end");
    let (width, _) = rig.viewport();
    assert!((dock(&mut rig) - dock_max(width)).abs() < 0.5);
    rig.keys("home");
    assert!((dock(&mut rig) - DOCK_MIN).abs() < 0.5);
    // At its narrowest, its controls still fit inside it.
    let panel = rig.cx.debug_bounds("reader-dock").expect("the dock");
    for name in ["expand", "mini", "close", "zoom-out", "fit", "zoom-in"] {
        let b = rig
            .cx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name}"));
        assert!(
            b.left() >= panel.left() && b.right() <= panel.right(),
            "{name}: {b:?} outside {panel:?}"
        );
    }
    // Kept once the keys settle, not on every press.
    rig.cx.executor().advance_clock(DOCK_KEY_SETTLE * 2);
    rig.draw();
    let kept = rig.count(ReaderEvent::LayoutChanged);
    assert_eq!(kept, before + 1);
    assert!((rig.reader.read_with(rig.cx, |r, _| r.layout().dock_width) - DOCK_MIN).abs() < 0.5);
    // A double click puts the default back.
    let handle = rig.cx.debug_bounds("dock-resize").expect("the handle");
    double_click(&mut rig, handle.center().x.as_f32(), 300.0);
    assert!((dock(&mut rig) - DOCK_DEFAULT).abs() < 0.5);
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), kept + 1);
}

#[gpui::test]
fn a_held_arrow_on_the_dock_handle_keeps_the_width_once(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Docked, cx));
    rig.cx.executor().advance_clock(BARS_FADE * 2);
    rig.draw();
    let handle = rig.cx.debug_bounds("dock-resize").expect("the handle");
    rig.mouse_down(handle.center().x.as_f32(), 300.0);
    rig.mouse_up(handle.center().x.as_f32(), 300.0);
    let before = rig.count(ReaderEvent::LayoutChanged);
    // A held key: presses that repeat, then one key-up.
    for _ in 0..6 {
        rig.cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("left").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        rig.cx.executor().advance_clock(Duration::from_millis(30));
    }
    rig.draw();
    let width = rig.reader.read_with(rig.cx, |r, _| r.dock_width());
    assert!((width - (DOCK_DEFAULT + 6.0 * DOCK_STEP)).abs() < 0.5);
    assert_eq!(
        rig.count(ReaderEvent::LayoutChanged),
        before,
        "not per repeat"
    );
    rig.cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("left").unwrap(),
    });
    rig.draw();
    assert_eq!(
        rig.count(ReaderEvent::LayoutChanged),
        before + 1,
        "on key-up"
    );
    let kept = rig.reader.read_with(rig.cx, |r, _| r.layout().dock_width);
    assert!((kept - width).abs() < 0.5);
    // Nothing more once it settles.
    rig.cx.executor().advance_clock(DOCK_KEY_SETTLE * 2);
    rig.draw();
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), before + 1);
}

/// The role and label of each node of the last accessibility tree whose
/// element is `id`.
fn a11y(rig: &mut Rig<'_>, id: &str) -> Vec<(String, Option<String>)> {
    let json = rig
        .cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("a tree was built");
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    let element = format!("Name({id:?})");
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|n| n["element_id"].as_str() == Some(element.as_str()))
        .map(|n| {
            (
                n["aria"]["role"].as_str().unwrap_or_default().to_owned(),
                n["aria"]["label"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[gpui::test]
fn the_dock_handle_and_the_icon_buttons_are_named_for_a_screen_reader(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Docked, cx));
    rig.cx.simulate_accessibility_activation();
    rig.cx.executor().advance_clock(BARS_FADE * 2);
    rig.draw();
    let (resize, close) = rig.cx.update(|_, cx| {
        use crate::i18n::Translate as _;
        (cx.t("reader-dock-resize"), cx.t("reader-close"))
    });
    assert_eq!(
        a11y(&mut rig, "dock-resize"),
        [("Splitter".to_owned(), Some(resize.to_string()))]
    );
    assert_eq!(
        a11y(&mut rig, "close"),
        [("Button".to_owned(), Some(close.to_string()))]
    );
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
    let (x, y) = corner_origin(Corner::BottomRight, MINI_CARD, area);
    // Grab the card in the middle of its page.
    let grab = (x + MINI_CARD.w / 2.0, y + MINI_CARD.h / 2.0);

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
    // It eases into the corner: still near the drop at first, then there.
    let card_at = |rig: &mut Rig<'_>| {
        let bounds = rig.cx.debug_bounds("mini-card").expect("the card is drawn");
        (bounds.origin.x.as_f32(), bounds.origin.y.as_f32())
    };
    let top_left = corner_origin(Corner::TopLeft, MINI_CARD, area);
    assert!(card_at(&mut rig).0 > top_left.0 + 100.0, "no easing");
    rig.cx.executor().advance_clock(SNAP_DURATION * 2);
    rig.draw();
    let (cx_, cy_) = card_at(&mut rig);
    assert!((cx_ - top_left.0).abs() < 0.5 && (cy_ - top_left.1).abs() < 0.5);

    rig.mouse_down(CORNER_MARGIN + 100.0, CORNER_MARGIN + 200.0);
    rig.mouse_move(w - 50.0, 40.0);
    rig.mouse_up(w - 50.0, 40.0);
    assert_eq!(corner(&mut rig), Corner::TopRight);

    rig.update(|reader, cx| reader.set_presentation(Presentation::Full, cx));
    assert_eq!(rig.count(ReaderEvent::Expand), 1);
}

#[gpui::test]
fn with_reduced_motion_the_card_lands_in_its_corner_at_once(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Mini, cx));
    let (w, h) = rig.viewport();
    let area = Extent::new(w, h);
    let (x, y) = corner_origin(Corner::BottomRight, MINI_CARD, area);
    let grab = (x + MINI_CARD.w / 2.0, y + MINI_CARD.h / 2.0);
    rig.mouse_down(grab.0, grab.1);
    rig.mouse_move(w / 2.0 - 200.0, h / 2.0 - 100.0);
    rig.mouse_up(w / 2.0 - 200.0, h / 2.0 - 100.0);
    let bounds = rig.cx.debug_bounds("mini-card").unwrap();
    let top_left = corner_origin(Corner::TopLeft, MINI_CARD, area);
    assert!((bounds.origin.x.as_f32() - top_left.0).abs() < 0.5);
    assert!((bounds.origin.y.as_f32() - top_left.1).abs() < 0.5);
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
fn the_bottom_bar_says_how_many_files_were_skipped(cx: &mut TestAppContext) {
    let mut source = FakeBook::new(3);
    source.skipped = 2;
    let rig = open(cx, source, 0, Mode::Single);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.skipped()), 2);
    assert!(rig.cx.debug_bounds("reader-skipped").is_some());

    let rig = open(cx, FakeBook::new(3), 0, Mode::Single);
    assert!(rig.cx.debug_bounds("reader-skipped").is_none());
}

const FINISHED: ReaderEvent = ReaderEvent::ChapterFinished { chapter: CHAPTER };

#[gpui::test]
fn a_one_page_book_is_finished_on_opening(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(1), 0, Mode::Single);
    assert_eq!(rig.count(FINISHED), 1);
    rig.keys("end pagedown");
    rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    rig.draw();
    rig.keys("escape");
    assert_eq!(rig.count(FINISHED), 1);
}

#[gpui::test]
fn opening_on_or_past_the_last_page_finishes_the_chapter(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(6), 99, Mode::Spread);
    assert_eq!(rig.page(), 5, "past the end opens the last view");
    assert_eq!(rig.count(FINISHED), 1);
    rig.keys("end");
    assert_eq!(rig.count(FINISHED), 1);

    let rig = open(cx, FakeBook::new(6), 5, Mode::Single);
    assert_eq!(rig.count(FINISHED), 1);
    let rig = open(cx, FakeBook::new(6), 2, Mode::Single);
    assert_eq!(rig.count(FINISHED), 0, "finished without reaching the end");
}

#[gpui::test]
fn a_book_that_names_its_direction_keeps_it_over_the_default(cx: &mut TestAppContext) {
    let mut rtl = FakeBook::new(3);
    rtl.direction = Some(Direction::RightToLeft);
    let rig = open(cx, rtl, 0, Mode::Single);
    rig.reader.update(rig.cx, |v, cx| {
        v.set_default_direction(Direction::LeftToRight, cx);
    });
    assert_eq!(
        rig.reader.read_with(rig.cx, |v, _| v.direction()),
        Direction::RightToLeft
    );

    let rig = open(cx, FakeBook::new(3), 0, Mode::Single);
    rig.reader.update(rig.cx, |v, cx| {
        v.set_default_direction(Direction::LeftToRight, cx);
    });
    assert_eq!(
        rig.reader.read_with(rig.cx, |v, _| v.direction()),
        Direction::LeftToRight,
        "a book that names none takes the default"
    );
}

#[gpui::test]
fn a_book_without_pages_opens_and_closes(cx: &mut TestAppContext) {
    for mode in [Mode::Single, Mode::Spread, Mode::Webtoon] {
        let mut rig = open(cx, FakeBook::new(0), 3, mode);
        rig.keys("end home pagedown pageup left right");
        rig.wheel(ScrollDelta::Lines(point(0.0, -3.0)));
        rig.update(|r, cx| r.set_presentation(Presentation::Docked, cx));
        rig.keys("end pagedown");
        rig.update(|r, cx| r.set_presentation(Presentation::Mini, cx));
        rig.update(|r, cx| r.set_presentation(Presentation::Full, cx));
        rig.update(|r, cx| r.set_mode(Mode::Webtoon, cx));
        rig.keys("escape");
        assert_eq!(rig.count(FINISHED), 0, "{mode:?}");
        assert!(rig.progress().is_empty(), "{mode:?}");
        assert_eq!(rig.count(ReaderEvent::Close), 1, "{mode:?}");
    }
}

/// Draws `frames` more frames and lists the page after each.
fn settle(rig: &mut Rig<'_>, frames: usize) -> Vec<usize> {
    (0..frames)
        .map(|_| {
            rig.draw();
            rig.page()
        })
        .collect()
}

#[gpui::test]
fn the_strip_opens_where_it_was_asked_and_stays(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(40, 32, 480), 30, Mode::Webtoon);
    assert!(settle(&mut rig, 20).iter().all(|p| *p == 30));
    rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    rig.draw();
    assert!(rig.progress().is_empty(), "opening reported progress");
    assert_eq!(rig.count(FINISHED), 0);
    // Page 30's top is at the top of the window.
    let anchor = rig.reader.read_with(rig.cx, |r, _| r.anchor());
    assert_eq!(anchor, Anchor::top_of(30));
}

#[gpui::test]
fn switching_to_the_strip_keeps_the_page(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    for (w, h) in [(32, 64), (32, 480), (1000, 1414)] {
        let mut rig = open(cx, FakeBook::sized(40, w, h), 30, Mode::Single);
        rig.update(|r, cx| r.set_mode(Mode::Webtoon, cx));
        assert!(
            settle(&mut rig, 20).iter().all(|p| *p == 30),
            "{w}×{h} pages drifted"
        );
        rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
        rig.draw();
        assert!(rig.progress().is_empty(), "{w}×{h}: {:?}", rig.progress());
    }
}

#[gpui::test]
fn the_strip_keeps_its_page_through_dock_and_resize(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(40, 1000, 1414), 30, Mode::Webtoon);
    rig.update(|r, cx| r.set_presentation(Presentation::Docked, cx));
    assert_eq!(rig.page(), 30);
    rig.update(|r, cx| r.set_presentation(Presentation::Full, cx));
    assert!(settle(&mut rig, 5).iter().all(|p| *p == 30));

    let (w, h) = rig.viewport();
    rig.cx.simulate_resize(gpui::size(px(w / 2.0), px(h)));
    assert!(settle(&mut rig, 5).iter().all(|p| *p == 30));
    assert_eq!(rig.count(FINISHED), 0, "a resize finished the chapter");
}

#[gpui::test]
fn a_short_strip_finishes_once(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(3, 480, 200), 0, Mode::Webtoon);
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-2000.0))));
    rig.keys("end");
    assert_eq!(rig.page(), 2);
    assert_eq!(rig.count(FINISHED), 1);
}

#[gpui::test]
fn page_keys_move_the_strip_by_a_screen(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(10, 32, 480), 0, Mode::Webtoon);
    // A screen of the strip: the page area between the bars.
    let h = rig.reader.read_with(rig.cx, |r, _| r.stage.h);
    let strip = |rig: &mut Rig<'_>| {
        rig.reader.read_with(rig.cx, |r, _| {
            let strip = r.strip_layout();
            strip.offset_of(r.anchor(), r.stage.h)
        })
    };
    rig.keys("pagedown");
    assert!((strip(&mut rig) - h * STRIP_PAGE).abs() < 1.0);
    assert_eq!(rig.page(), 0, "a tall page is still current");
    rig.keys("pagedown pageup");
    assert!((strip(&mut rig) - h * STRIP_PAGE).abs() < 1.0);
    // The arrows still step whole pages.
    rig.keys("left");
    assert_eq!(rig.page(), 1);
}

#[gpui::test]
fn the_strip_draws_only_what_is_near_the_screen(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(10_000, 32, 48), 5_000, Mode::Webtoon);
    let drawn = rig.reader.read_with(rig.cx, |r, _| r.stats.1);
    assert!(drawn > 0 && drawn < 8, "{drawn} pages drawn");
    assert_eq!(rig.page(), 5_000);
}

#[gpui::test]
fn unrelated_images_do_not_redraw_the_reader(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let notified = Rc::new(std::cell::Cell::new(0));
    let count = Rc::clone(&notified);
    let reader = rig.reader.clone();
    rig.cx.update(|_, cx| {
        cx.observe(&reader, move |_, _| count.set(count.get() + 1))
            .detach();
    });
    let images = rig.images.clone();
    rig.cx.update(|_, cx| {
        images.update(cx, |cache, cx| {
            for i in 0..8 {
                let bytes: Arc<[u8]> = cbz::page_png(i, 8, 8).into();
                cache.request(format!("someone-else-{i}"), || ImageInput::Bytes(bytes), cx);
            }
        });
    });
    rig.draw();
    assert_eq!(notified.get(), 0, "another key redrew the reader");
    // One of its own pages arriving does.
    rig.keys("pagedown pagedown pagedown");
    assert!(notified.get() > 0);
}

#[gpui::test]
fn the_page_scroll_stays_within_a_smaller_page(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::sized(3, 32, 480), 0, Mode::Single);
    rig.update(|r, cx| r.set_fit(Fit::Width, cx));
    for _ in 0..40 {
        rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-2000.0))));
    }
    let scrolled = rig.reader.read_with(rig.cx, |r, _| r.page_scroll);
    assert!(scrolled > 0.0);
    let (w, h) = rig.viewport();
    rig.cx.simulate_resize(gpui::size(px(w / 4.0), px(h)));
    rig.draw();
    let (scroll, overflow) = rig
        .reader
        .read_with(rig.cx, |r, _| (r.page_scroll, r.page_overflow()));
    assert!(scroll <= overflow + 0.5, "{scroll} past {overflow}");
    assert!(scroll < scrolled);
}

#[gpui::test]
fn a_page_wider_than_the_screen_pans(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::sized(2, 8000, 100), 0, Mode::Single);
    rig.update(|r, cx| r.set_fit(Fit::Original, cx));
    let pan = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.pan_left());
    let (w, h) = rig.viewport();
    let end = 8000.0 - w;
    // Right to left: the page opens at its right edge.
    assert!((pan(&mut rig) - end).abs() < 0.5, "{}", pan(&mut rig));
    rig.wheel(ScrollDelta::Pixels(point(px(300.0), px(0.0))));
    assert!((pan(&mut rig) - (end - 300.0)).abs() < 0.5);
    let (x, y) = (w / 2.0, h / 2.0);
    rig.mouse_down(x, y);
    rig.mouse_move(x + 100.0, y);
    rig.mouse_up(x + 100.0, y);
    assert!((pan(&mut rig) - (end - 400.0)).abs() < 0.5);
    rig.wheel(ScrollDelta::Pixels(point(px(100_000.0), px(0.0))));
    assert!(pan(&mut rig).abs() < 0.5, "panned past the edge");
    assert_eq!(rig.page(), 0, "a sideways wheel turned the page");
}

#[gpui::test]
fn a_spread_wider_than_the_screen_opens_where_reading_starts(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::sized(4, 48, 48), 1, Mode::Spread);
    rig.update(|r, cx| r.set_fit(Fit::Height, cx));
    // Two square pages as tall as the stage are wider than the window.
    rig.cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    rig.draw();
    let (w, _) = rig.viewport();
    assert!(rig.reader.read_with(rig.cx, |r, _| r.overflow_x()) > 0.0);
    // Right to left: page 2 is the right one, and shows whole.
    let first = rig.cx.debug_bounds("reader-page-1").expect("page 2");
    assert!(first.right().as_f32() <= w + 0.5, "{first:?}");
    assert!((first.right().as_f32() - w).abs() < 0.5, "{first:?}");
    let second = rig.cx.debug_bounds("reader-page-2").expect("page 3");
    assert!(second.right() <= first.left() + px(0.5));
}

/// Pages 1 and 2 of a book whose page 2 is wider than page 1.
fn mixed_spread() -> FakeBook {
    let mut source = FakeBook::new(4);
    source.data[2] = Some(cbz::page_png(2, 44, 48));
    source
}

#[gpui::test]
fn a_spread_fits_inside_the_stage_at_one_height(cx: &mut TestAppContext) {
    let mut rig = open(cx, mixed_spread(), 1, Mode::Spread);
    for (w, h) in [
        (880.0, 600.0),
        (1280.0, 800.0),
        (2560.0, 1440.0),
        (360.0, 640.0),
    ] {
        rig.cx.simulate_resize(gpui::size(px(w), px(h)));
        rig.draw();
        let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
        let a = rig.cx.debug_bounds("reader-page-1").expect("page 2");
        let b = rig.cx.debug_bounds("reader-page-2").expect("page 3");
        assert!(
            (a.size.height - b.size.height).abs() < px(0.5),
            "{w}: {a:?} {b:?}"
        );
        for page in [a, b] {
            assert!(
                page.left() >= stage.left() - px(0.5)
                    && page.right() <= stage.right() + px(0.5)
                    && page.top() >= stage.top() - px(0.5)
                    && page.bottom() <= stage.bottom() + px(0.5),
                "{w}: {page:?} outside {stage:?}"
            );
        }
        // Centred both ways.
        let (left, right) = (b.left().min(a.left()), a.right().max(b.right()));
        let margins = (left - stage.left(), stage.right() - right);
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{w}: {margins:?}");
        let margins = (a.top() - stage.top(), stage.bottom() - a.bottom());
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{w}: {margins:?}");
    }
}

#[gpui::test]
fn the_dock_leaves_room_in_a_narrow_window(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|r, cx| r.set_presentation(Presentation::Docked, cx));
    let (_, h) = rig.viewport();
    rig.cx.simulate_resize(gpui::size(px(600.0), px(h)));
    rig.draw();
    let bounds = rig.cx.debug_bounds("reader-dock").unwrap();
    // At 600 px the sidebar keeps its icons alone.
    let room = 600.0 - crate::ui::layout::main_min(600.0);
    assert!(room > 600.0 - MAIN_MIN);
    assert!((bounds.size.width.as_f32() - room).abs() < 0.5);
    // Dragging wider still stops there.
    let edge = bounds.origin.x.as_f32();
    rig.mouse_down(edge, 300.0);
    rig.mouse_move(10.0, 300.0);
    rig.mouse_up(10.0, 300.0);
    let bounds = rig.cx.debug_bounds("reader-dock").unwrap();
    assert!(bounds.size.width.as_f32() <= room + 0.5);
}

#[gpui::test]
fn progress_not_yet_reported_can_be_read(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(6), 0, Mode::Single);
    rig.keys("pagedown");
    let pending = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.pending_progress());
    assert_eq!(pending(&mut rig), Some(1));
    rig.cx.executor().advance_clock(PROGRESS_DEBOUNCE * 2);
    rig.draw();
    assert_eq!(pending(&mut rig), None);
    assert_eq!(rig.progress(), [1]);
}

#[gpui::test]
fn wide_pages_stand_alone_in_a_spread(cx: &mut TestAppContext) {
    let mut source = FakeBook::new(7);
    source.data[3] = Some(cbz::page_png(3, 96, 48));
    let mut rig = open(cx, source, 0, Mode::Spread);
    rig.keys("pagedown");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..3);
    rig.keys("pagedown");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 3..4);
    rig.keys("pagedown");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 4..6);
}

#[gpui::test]
fn pages_over_the_texture_limit_are_cut_or_refused(cx: &mut TestAppContext) {
    let mut source = FakeBook::sized(3, 32, 480);
    source.data[2] = Some(cbz::page_png(2, 200, 48));
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.update(|r, _| r.set_texture_limit(100));
    rig.state(0);
    match rig.state(0) {
        PageState::Ready(image) => {
            let heights: Vec<_> = image.tiles.iter().map(|t| t.size(0).height.0).collect();
            assert_eq!(heights, [100, 100, 100, 100, 80]);
        }
        other => panic!("not cut: {other:?}"),
    }
    rig.keys("end");
    assert_eq!(rig.state(2).error(), Some(PageError::TooLarge));
}

#[test]
fn the_fixture_draws_short_wide_pages() {
    for (w, h) in [(1400, 60), (60, 4), (1, 1)] {
        assert!(cbz::page_png(5, w, h).len() > 8, "{w}×{h}");
    }
}

/// A book that remembers which pages were read.
struct Counting {
    inner: FakeBook,
    reads: std::sync::Mutex<Vec<usize>>,
}

impl PageSource for Counting {
    fn pages(&self) -> &[Page] {
        self.inner.pages()
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        self.reads.lock().unwrap().push(index);
        self.inner.read_page(index)
    }
}

#[gpui::test]
fn opening_the_strip_reads_only_pages_near_the_start(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let source = Arc::new(Counting {
        inner: FakeBook::sized(40, 32, 48),
        reads: std::sync::Mutex::default(),
    });
    let book = Book {
        source: source.clone(),
        chapter: CHAPTER,
        key: "counting".into(),
        title: "A Fictional Work".into(),
        chapter_label: "Chapter 1".into(),
    };
    let mut rig = open_book(cx, book, 10, Mode::Webtoon);
    rig.draw();
    let reads = source.reads.lock().unwrap().clone();
    assert!(
        reads.iter().all(|page| (9..=14).contains(page)),
        "read {reads:?}"
    );
    assert_eq!(rig.page(), 10);
}

#[gpui::test]
fn a_strip_that_fits_on_screen_finishes_without_input(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let rig = open(cx, FakeBook::sized(2, 480, 100), 0, Mode::Webtoon);
    assert_eq!(rig.count(FINISHED), 1);
    // A long strip opened at its start does not.
    let rig = open(cx, FakeBook::sized(40, 32, 480), 0, Mode::Webtoon);
    assert_eq!(rig.count(FINISHED), 0);
}

#[gpui::test]
fn decoded_pages_beyond_the_view_stay_in_the_cache_budget(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
    // Each 1024×1024 page weighs 4 MiB decoded, over the whole budget.
    let budget = 3 * 1024 * 1024;
    let images = cx.new(|_| ImageCache::new(budget));
    let cache = images.clone();
    let book = book(FakeBook::sized(20, 1024, 1024));
    let (host, cx) = cx.add_window_view(move |_, cx| {
        let reader = cx.new(|cx| ReaderView::new(book, 5, Mode::Spread, cache, cx));
        Host { reader }
    });
    for _ in 0..6 {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }
    let reader = host.read_with(cx, |host, _| host.reader.clone());
    let (held, visible, tiles) = reader.read_with(cx, |r, _| {
        (
            r.decoded.keys().copied().collect::<Vec<_>>(),
            r.visible(),
            r.tiles.len(),
        )
    });
    assert!(
        held.iter().all(|i| visible.contains(i)),
        "{held:?} beyond {visible:?}"
    );
    assert!(held.len() <= visible.len());
    assert_eq!(tiles, 0);
    // What the reader holds is what the cache holds for the view: the
    // cache's two oversized slots, nothing more.
    let page = 1024 * 1024 * 4;
    let used = images.read_with(cx, |c, _| c.used_bytes());
    assert!(used <= budget.max(2 * page), "cache over: {used}");
    let reader_bytes: usize = reader.read_with(cx, |r, _| {
        r.decoded
            .values()
            .map(|i| crate::images::decode::weight(i))
            .sum()
    });
    assert!(reader_bytes <= visible.len() * page);
}

#[gpui::test]
fn the_strip_lets_go_of_pages_scrolled_past(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(200, 32, 48), 0, Mode::Webtoon);
    rig.keys("end");
    rig.draw();
    let (held, visible) = rig.reader.read_with(rig.cx, |r, _| {
        (r.decoded.keys().copied().collect::<Vec<_>>(), r.held())
    });
    assert!(held.contains(&199), "the last page is not held: {held:?}");
    assert!(
        held.iter().all(|i| visible.contains(i)),
        "{held:?} beyond {visible:?}"
    );
    assert_eq!(rig.page(), 199);
    assert_eq!(rig.count(FINISHED), 1);
    rig.keys("home");
    assert_eq!(rig.page(), 0);
}

#[gpui::test]
fn tiles_meet_without_a_seam(cx: &mut TestAppContext) {
    // 32×300 pages at the window's width, cut at 70 px: five tiles with
    // fractional heights before rounding.
    let mut rig = open(cx, FakeBook::sized(2, 32, 300), 0, Mode::Single);
    rig.update(|r, cx| {
        r.set_texture_limit(70);
        r.set_fit(Fit::Height, cx);
    });
    rig.state(0);
    assert!(rig.state(0).is_ready());
    rig.draw();
    let tiles: Vec<_> = (0..5)
        .map(|k| {
            let name: &'static str = [
                "reader-tile-0-0",
                "reader-tile-0-1",
                "reader-tile-0-2",
                "reader-tile-0-3",
                "reader-tile-0-4",
            ][k];
            rig.cx
                .debug_bounds(name)
                .unwrap_or_else(|| panic!("{name} not drawn"))
        })
        .collect();
    let scale = rig.cx.update(|window, _| window.scale_factor());
    for pair in tiles.windows(2) {
        assert_eq!(pair[0].bottom(), pair[1].top(), "a seam between tiles");
    }
    for tile in &tiles {
        let top = tile.top().as_f32() * scale;
        let page_top = tiles[0].top().as_f32() * scale;
        assert!(((top - page_top) - (top - page_top).round()).abs() < 1e-3);
    }
}

#[gpui::test]
fn a_page_exactly_at_the_limit_is_one_tile(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::sized(2, 10, 100), 0, Mode::Single);
    rig.update(|r, _| r.set_texture_limit(100));
    rig.state(0);
    let PageState::Ready(image) = rig.state(0) else {
        panic!("not ready");
    };
    assert_eq!(image.tiles.len(), 1);
    rig.update(|r, cx| {
        r.set_texture_limit(99);
        r.retry(0, cx);
    });
    rig.state(0);
    let PageState::Ready(image) = rig.state(0) else {
        panic!("not ready");
    };
    let heights: Vec<_> = image.tiles.iter().map(|t| t.size(0).height.0).collect();
    assert_eq!(heights, [99, 1]);
}

#[gpui::test]
fn dropping_the_reader_while_a_page_is_cut_is_safe(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::sized(2, 10, 1000), 0, Mode::Single);
    rig.update(|r, _| r.set_texture_limit(10));
    let reader = rig.reader.clone();
    rig.cx.update(|_, cx| {
        reader.update(cx, |r, cx| {
            r.page_state(0, cx);
        });
    });
    drop(reader);
    rig.draw();
}

#[gpui::test]
fn a_wide_page_found_late_repairs_the_spreads(cx: &mut TestAppContext) {
    let mut source = FakeBook::new(9);
    source.data[1] = Some(cbz::page_png(1, 96, 48));
    let mut rig = open(cx, source, 3, Mode::Spread);
    // Page 1 loads as the previous view and turns out wide: 2 and 3 pair.
    let visible = rig.reader.read_with(rig.cx, |r, _| r.visible());
    assert_eq!(visible, 2..4);
    rig.keys("pageup");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..2);
    rig.keys("pagedown pagedown");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 4..6);
}

/// Draws one frame and splits the pages on screen into those drawn as an
/// image and those still a placeholder.
fn on_screen(rig: &mut Rig<'_>) -> (Vec<usize>, Vec<usize>) {
    rig.cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let pages = rig.reader.read_with(rig.cx, |r, _| {
        let strip = r.strip_layout();
        strip.visible(strip.offset_of(r.anchor(), r.stage.h), r.stage.h)
    });
    pages.partition(|i| {
        let name: &'static str = Box::leak(format!("reader-tile-{i}-0").into_boxed_str());
        rig.cx.debug_bounds(name).is_some()
    })
}

#[gpui::test]
fn page_down_finds_its_pages_already_decoded(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    // Short pages: a screen holds several of them.
    let mut rig = open(cx, FakeBook::sized(40, 480, 100), 0, Mode::Webtoon);
    rig.draw();
    for n in 0..4 {
        let reader = rig.reader.clone();
        rig.cx
            .update(|_, cx| reader.update(cx, |r, cx| r.page_key(true, cx)));
        let (_, loading) = on_screen(&mut rig);
        assert!(
            loading.is_empty(),
            "PageDown {n}: pages {loading:?} still loading"
        );
        rig.draw();
    }
}

#[gpui::test]
fn narrowing_the_window_does_not_finish_the_chapter(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, FakeBook::sized(40, 1000, 1414), 30, Mode::Webtoon);
    let (_, h) = rig.viewport();
    for w in [400.0, 120.0, 60.0] {
        rig.cx.simulate_resize(gpui::size(px(w), px(h)));
        rig.draw();
        assert_eq!(rig.count(FINISHED), 0, "finished at {w} px wide");
    }
    assert_eq!(rig.page(), 30);
    // Input still finishes it once the end is on screen.
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-50.0))));
    assert_eq!(rig.count(FINISHED), 1);
}

#[gpui::test]
fn a_shown_bar_fades_out_before_it_goes(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    rig.update(|r, cx| r.set_immersive(true, cx));
    hover(&mut rig, w / 2.0, 4.0);
    hover(&mut rig, w / 2.0, h / 2.0);
    wait(&mut rig, REVEAL_LINGER + Duration::from_millis(10));
    let drawn = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.bars_drawn());
    assert!(!rig.reader.read_with(rig.cx, |r, _| r.controls_visible()));
    assert!(drawn(&mut rig), "the bar popped out instead of fading");
    assert!(rig.cx.debug_bounds("reader-top").is_some());
    wait(&mut rig, BARS_FADE * 2);
    assert!(!drawn(&mut rig));
    assert!(rig.cx.debug_bounds("reader-top").is_none());
}

#[gpui::test]
fn with_reduced_motion_the_bars_go_at_once(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    rig.update(|r, cx| r.set_immersive(true, cx));
    hover(&mut rig, w / 2.0, 4.0);
    hover(&mut rig, w / 2.0, h / 2.0);
    wait(&mut rig, REVEAL_LINGER + Duration::from_millis(10));
    assert!(!rig.reader.read_with(rig.cx, |r, _| r.bars_drawn()));
}

#[gpui::test]
fn the_page_is_never_drawn_under_a_bar(cx: &mut TestAppContext) {
    let mut rig = open(cx, mixed_spread(), 1, Mode::Single);
    for mode in [Mode::Single, Mode::Spread, Mode::Webtoon] {
        rig.update(|r, cx| r.set_mode(mode, cx));
        for (w, h) in [(360.0, 640.0), (1280.0, 800.0), (2560.0, 1440.0)] {
            rig.cx.simulate_resize(gpui::size(px(w), px(h)));
            rig.draw();
            let top = rig.cx.debug_bounds("reader-top").expect("the top bar");
            let bottom = rig
                .cx
                .debug_bounds("reader-bottom")
                .expect("the bottom bar");
            let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
            let at = format!("{mode:?} at {w}");
            assert!(
                stage.top() >= top.bottom() - px(0.5),
                "{at}: {stage:?} {top:?}"
            );
            assert!(
                stage.bottom() <= bottom.top() + px(0.5),
                "{at}: {stage:?} {bottom:?}"
            );
            assert!(stage.size.height > px(0.0), "{at}: no room for the page");
            for name in [
                "close",
                "fit",
                "immersive",
                "dock",
                "mini",
                "turn-left",
                "turn-right",
            ] {
                let b = rig
                    .cx
                    .debug_bounds(name)
                    .unwrap_or_else(|| panic!("{at}: {name}"));
                assert!(
                    b.left() >= px(0.0)
                        && b.right() <= px(w)
                        && b.bottom() <= top.bottom().max(bottom.bottom()),
                    "{at}: {name} {b:?}"
                );
            }
            if mode != Mode::Webtoon {
                for page in rig.reader.read_with(rig.cx, |r, _| r.visible()) {
                    let b = page_bounds(&mut rig, page).expect("the page");
                    assert!(
                        b.top() >= stage.top() - px(0.5) && b.bottom() <= stage.bottom() + px(0.5),
                        "{at}: page {page} {b:?} outside {stage:?}"
                    );
                }
            }
        }
    }
}

#[gpui::test]
fn the_top_bar_has_icon_buttons_and_a_fit_menu(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    for name in ["close", "zoom-out", "zoom-in", "immersive", "dock", "mini"] {
        let b = rig
            .cx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name} is drawn"));
        assert_eq!(
            (b.size.width, b.size.height),
            (px(44.0), px(44.0)),
            "{name}"
        );
    }
    let fit = rig.cx.debug_bounds("fit").unwrap();
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    assert!(rig.reader.read_with(rig.cx, |r, _| r.fit_menu_open()));
    // Escape closes the menu, not the reader.
    rig.keys("escape");
    assert!(!rig.reader.read_with(rig.cx, |r, _| r.fit_menu_open()));
    assert_eq!(rig.count(ReaderEvent::Close), 0);
    // A fit picked from the menu applies, and closes it.
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    let original = rig
        .cx
        .debug_bounds("reader-fit-3")
        .expect("the menu lists Original");
    rig.cx.simulate_click(original.center(), Modifiers::none());
    rig.draw();
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.fit()), Fit::Original);
    assert!(!rig.reader.read_with(rig.cx, |r, _| r.fit_menu_open()));
}

#[gpui::test]
fn the_bars_fit_the_minimum_window_and_the_pages_are_centred_on_a_wide_one(
    cx: &mut TestAppContext,
) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Spread);
    rig.cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
    rig.draw();
    for name in ["close", "fit", "dock", "mini", "turn-left", "turn-right"] {
        let b = rig
            .cx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name}"));
        assert!(
            b.left() >= px(0.0) && b.right() <= px(880.0),
            "{name}: {b:?}"
        );
    }
    rig.cx.simulate_resize(gpui::size(px(2560.0), px(1440.0)));
    rig.draw();
    let pages = rig.cx.debug_bounds("reader-pages").expect("the pages");
    let margins = (pages.left(), px(2560.0) - pages.right());
    assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
}

#[gpui::test]
fn the_fit_button_closes_the_menu_it_opened(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let fit = rig.cx.debug_bounds("fit").expect("the fit button");
    let open_menu = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.fit_menu_open());
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    assert!(open_menu(&mut rig));
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    assert!(!open_menu(&mut rig), "the second press reopened it");
    // A press elsewhere still closes it.
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    rig.cx
        .simulate_click(point(px(300.0), px(300.0)), Modifiers::none());
    rig.draw();
    assert!(!open_menu(&mut rig));
}

#[gpui::test]
fn the_mini_cards_buttons_show_while_one_has_focus(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|reader, cx| reader.set_presentation(Presentation::Mini, cx));
    let shown = |rig: &mut Rig<'_>| {
        let reader = rig.reader.clone();
        rig.cx
            .update(|window, cx| reader.read(cx).mini_controls_shown(window, cx))
    };
    assert!(!shown(&mut rig));
    assert!(rig.cx.debug_bounds("mini-controls-0").is_some());
    assert!(rig.cx.debug_bounds("expand").is_some(), "drawn, if hidden");
    // Tab walks onto the buttons.
    for _ in 0..3 {
        if shown(&mut rig) {
            break;
        }
        rig.cx.update(gpui::Window::focus_next);
        rig.draw();
    }
    assert!(shown(&mut rig), "a focused button stayed hidden");
    assert!(
        rig.cx.debug_bounds("mini-controls-1").is_some(),
        "the buttons were not painted shown"
    );
    assert!(rig.cx.debug_bounds("mini-controls-0").is_none());
}

/// The zoom in percent of the page's own pixels.
fn percent(rig: &mut Rig<'_>) -> f32 {
    rig.reader.read_with(rig.cx, |r, _| r.zoom_percent())
}

fn zoom(rig: &mut Rig<'_>) -> f32 {
    rig.reader.read_with(rig.cx, |r, _| r.zoom())
}

/// A book of `count` pages 400 by 600 px, large enough to zoom into.
fn zoomable(count: usize) -> FakeBook {
    FakeBook::sized(count, 400, 600)
}

#[gpui::test]
fn zoom_keys_step_and_stop_at_the_limits(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    let stage = rig.reader.read_with(rig.cx, |r, _| r.stage);
    // Fit page: as tall as the stage.
    let fit = stage.h / 600.0 * 100.0;
    assert!(
        (percent(&mut rig) - fit).abs() < 0.5,
        "{} vs {fit}",
        percent(&mut rig)
    );
    rig.keys("ctrl-=");
    let next = ZOOM_STEPS.iter().copied().find(|p| *p > fit + 0.5).unwrap();
    assert!(
        (percent(&mut rig) - next).abs() < 0.5,
        "{}",
        percent(&mut rig)
    );
    rig.keys("ctrl-0");
    assert!((zoom(&mut rig) - 1.0).abs() < 1e-4);
    for _ in 0..30 {
        rig.keys("ctrl-=");
    }
    assert!((percent(&mut rig) - MAX_ZOOM * 100.0).abs() < 0.5);
    for _ in 0..30 {
        rig.keys("ctrl--");
    }
    assert!((percent(&mut rig) - MIN_ZOOM * 100.0).abs() < 0.5);
    // The buttons step the same way.
    rig.keys("ctrl-0");
    let button = rig.cx.debug_bounds("zoom-in").expect("zoom in");
    rig.cx.simulate_click(button.center(), Modifiers::none());
    rig.draw();
    assert!((percent(&mut rig) - next).abs() < 0.5);
    let button = rig.cx.debug_bounds("zoom-out").expect("zoom out");
    rig.cx.simulate_click(button.center(), Modifiers::none());
    rig.draw();
    assert!((percent(&mut rig) - fit).abs() < 0.5, "back at the fit");
    assert_eq!(
        rig.count(ReaderEvent::LayoutChanged),
        0,
        "the zoom is not kept"
    );
}

#[gpui::test]
fn the_fit_menu_picks_a_fit_and_keeps_it_for_the_mode(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    rig.keys("ctrl-= ctrl-=");
    let fit = rig.cx.debug_bounds("fit").expect("the percent button");
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    assert!(rig.reader.read_with(rig.cx, |r, _| r.fit_menu_open()));
    for k in 0..4 {
        let name: &'static str = Box::leak(format!("reader-fit-{k}").into_boxed_str());
        assert!(rig.cx.debug_bounds(name).is_some(), "{name} is listed");
    }
    let original = rig.cx.debug_bounds("reader-fit-3").expect("Original size");
    rig.cx.simulate_click(original.center(), Modifiers::none());
    rig.draw();
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.fit()), Fit::Original);
    assert!((percent(&mut rig) - 100.0).abs() < 0.5);
    assert!(
        (zoom(&mut rig) - 1.0).abs() < 1e-4,
        "picking a fit resets the zoom"
    );
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 1);
    // Each mode has its own fit.
    rig.update(|r, cx| r.set_mode(Mode::Spread, cx));
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.fit()), Fit::Page);
    rig.update(|r, cx| r.set_mode(Mode::Single, cx));
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.fit()), Fit::Original);
    let layout = rig.reader.read_with(rig.cx, |r, _| r.layout());
    assert_eq!(layout.fits[mode_index(Mode::Single)], Fit::Original);
    assert_eq!(layout.fits[mode_index(Mode::Spread)], Fit::Page);
}

/// The pan from the left and the vertical scroll, and how far each may go.
fn pan_state(rig: &mut Rig<'_>) -> ((f32, f32), (f32, f32)) {
    rig.reader.read_with(rig.cx, |r, _| {
        (
            (r.pan_left(), r.page_scroll),
            (r.overflow_x().max(0.0), r.page_overflow().max(0.0)),
        )
    })
}

#[gpui::test]
fn a_zoomed_page_pans_within_its_edges(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    for _ in 0..6 {
        rig.keys("ctrl-=");
    }
    let ((x, y), (wide, tall)) = pan_state(&mut rig);
    assert!(wide > 0.0 && tall > 0.0, "zoomed past the stage both ways");
    assert!((0.0..=wide).contains(&x) && (0.0..=tall).contains(&y));
    let (w, h) = rig.viewport();
    let (cx_, cy) = (w / 2.0, h / 2.0);
    // A drag far past every edge stops at them.
    for (dx, dy) in [(5000.0, 5000.0), (-5000.0, -5000.0)] {
        rig.mouse_down(cx_, cy);
        rig.mouse_move(cx_ + dx, cy + dy);
        rig.mouse_up(cx_ + dx, cy + dy);
        let ((x, y), (wide, tall)) = pan_state(&mut rig);
        assert!((-0.01..=wide + 0.01).contains(&x), "{x} of {wide}");
        assert!((-0.01..=tall + 0.01).contains(&y), "{y} of {tall}");
    }
    let ((x, y), (wide, tall)) = pan_state(&mut rig);
    assert!(
        (x - wide).abs() < 0.5 && (y - tall).abs() < 0.5,
        "dragged to the far corner"
    );
    // The wheel scrolls it, and the arrows pan it.
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(200.0))));
    assert!((pan_state(&mut rig).0.1 - (tall - 200.0)).abs() < 0.5);
    rig.keys("up");
    assert!(pan_state(&mut rig).0.1 < tall - 200.0);
    rig.keys("left");
    assert!(pan_state(&mut rig).0.0 < wide, "left panned");
    assert_eq!(rig.page(), 0, "panning turned the page");
}

#[gpui::test]
fn arrows_pan_to_the_edge_then_turn_and_the_next_page_starts_fresh(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    rig.cx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    rig.draw();
    for _ in 0..8 {
        rig.keys("ctrl-=");
    }
    // Zoomed around the middle; left pans on to the edge, then turns.
    let ((_, _), (wide, _)) = pan_state(&mut rig);
    assert!(wide > 0.0, "not wider than the stage");
    let mut presses = 0;
    while rig.page() == 0 && presses < 100 {
        rig.keys("left");
        presses += 1;
    }
    assert!(presses > 1, "the first press turned the page");
    assert_eq!(rig.page(), 1);
    // Back at the fit and at the page's start.
    assert!((zoom(&mut rig) - 1.0).abs() < 1e-4);
    let ((_, y), _) = pan_state(&mut rig);
    assert!(y.abs() < 0.5);
    // Page Down still turns at once, zoomed or not.
    rig.keys("ctrl-= ctrl-= pagedown");
    assert_eq!(rig.page(), 2);
}

/// A wheel event with Ctrl held at `(x, y)`.
fn ctrl_wheel(rig: &mut Rig<'_>, x: f32, y: f32, lines: f32) {
    rig.cx.simulate_event(ScrollEvent {
        position: point(px(x), px(y)),
        delta: ScrollDelta::Lines(point(0.0, lines)),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::default()
        },
        ..Default::default()
    });
    rig.draw();
}

#[gpui::test]
fn ctrl_and_the_wheel_zoom_around_the_pointer(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    rig.cx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    rig.draw();
    // Larger than the stage both ways, so that nothing is centred.
    for _ in 0..8 {
        rig.keys("ctrl-=");
    }
    let (_, (wide, tall)) = pan_state(&mut rig);
    assert!(wide > 0.0 && tall > 0.0);
    let page = page_bounds(&mut rig, 0).expect("the page");
    let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
    // A point a third of the way into the stage, and where it is on the page.
    let (x, y) = (
        stage.left().as_f32() + stage.size.width.as_f32() / 3.0,
        stage.top().as_f32() + stage.size.height.as_f32() / 3.0,
    );
    let fraction = (
        (x - page.left().as_f32()) / page.size.width.as_f32(),
        (y - page.top().as_f32()) / page.size.height.as_f32(),
    );
    let before = zoom(&mut rig);
    for _ in 0..3 {
        ctrl_wheel(&mut rig, x, y, 1.0);
    }
    assert!(zoom(&mut rig) > before * 1.5, "{}", zoom(&mut rig));
    let after = page_bounds(&mut rig, 0).expect("the page");
    let at = (
        after.left().as_f32() + after.size.width.as_f32() * fraction.0,
        after.top().as_f32() + after.size.height.as_f32() * fraction.1,
    );
    assert!(
        (at.0 - x).abs() < 1.0 && (at.1 - y).abs() < 1.0,
        "{at:?} vs {:?}",
        (x, y)
    );
    let zoomed = zoom(&mut rig);
    ctrl_wheel(&mut rig, x, y, -1.0);
    assert!(zoom(&mut rig) < zoomed);
    assert_eq!(rig.page(), 0, "the wheel turned the page while zooming");
}

#[gpui::test]
fn a_pinch_zooms(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    rig.cx.simulate_event(gpui::PinchEvent {
        position: point(px(w / 2.0), px(h / 2.0)),
        delta: 0.5,
        ..Default::default()
    });
    rig.draw();
    assert!((zoom(&mut rig) - 1.5).abs() < 0.01, "{}", zoom(&mut rig));
}

fn double_click(rig: &mut Rig<'_>, x: f32, y: f32) {
    for click_count in [1, 2] {
        rig.cx.simulate_event(gpui::MouseDownEvent {
            position: point(px(x), px(y)),
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
        rig.cx.simulate_event(gpui::MouseUpEvent {
            position: point(px(x), px(y)),
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
    }
    rig.draw();
}

#[gpui::test]
fn a_double_click_toggles_between_the_fit_and_twice_the_size(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    double_click(&mut rig, w / 2.0 + 20.0, h / 2.0);
    assert!(
        (percent(&mut rig) - DOUBLE_CLICK_ZOOM).abs() < 0.5,
        "{}",
        percent(&mut rig)
    );
    double_click(&mut rig, w / 2.0, h / 2.0);
    assert!((zoom(&mut rig) - 1.0).abs() < 1e-4);
    // From another zoom it goes back to the fit too.
    rig.keys("ctrl-= ctrl-= ctrl-= ctrl-=");
    double_click(&mut rig, w / 2.0, h / 2.0);
    assert!((zoom(&mut rig) - 1.0).abs() < 1e-4);
}

#[gpui::test]
fn the_strip_zooms_and_keeps_its_place(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, zoomable(20), 6, Mode::Webtoon);
    assert_eq!(rig.page(), 6);
    rig.keys("ctrl-= ctrl-=");
    assert!(zoom(&mut rig) > 1.0);
    assert_eq!(rig.page(), 6, "zooming moved the strip to another page");
    // Wider than the stage: it pans sideways.
    let wide = rig.reader.read_with(rig.cx, |r, _| r.overflow_x());
    assert!(wide > 0.0);
    // The arrows pan it to its edge, then step pages; the strip keeps its
    // zoom, being one long page.
    for _ in 0..100 {
        if rig.page() != 6 {
            break;
        }
        rig.keys("left");
    }
    assert_eq!(rig.page(), 7);
    assert!(zoom(&mut rig) > 1.0);
    rig.keys("ctrl-0");
    assert!((zoom(&mut rig) - 1.0).abs() < 1e-4);
}

#[gpui::test]
fn the_dock_and_the_mini_card_zoom_too(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    rig.update(|r, cx| r.set_presentation(Presentation::Docked, cx));
    rig.cx.executor().advance_clock(BARS_FADE * 2);
    rig.draw();
    assert!(
        rig.cx.debug_bounds("zoom-in").is_some(),
        "the dock has the zoom"
    );
    rig.keys("ctrl-= ctrl-=");
    assert!(zoom(&mut rig) > 1.0);
    let fit = rig.cx.debug_bounds("fit").expect("the percent button");
    rig.cx.simulate_click(fit.center(), Modifiers::none());
    rig.draw();
    assert!(rig.cx.debug_bounds("reader-fit-menu").is_some());
    rig.keys("escape");

    rig.update(|r, cx| r.set_presentation(Presentation::Mini, cx));
    let corner = rig.reader.read_with(rig.cx, |r, _| r.corner());
    let card = rig.cx.debug_bounds("mini-card").expect("the card");
    let stage = rig.cx.debug_bounds("reader-stage").expect("its page");
    assert!(card.contains(&stage.center()));
    rig.keys("ctrl-= ctrl-= ctrl-=");
    assert!(zoom(&mut rig) > 1.0);
    let before = pan_state(&mut rig).0;
    // Dragging a zoomed page pans it and leaves the card where it is.
    let (x, y) = (stage.center().x.as_f32(), stage.center().y.as_f32());
    rig.mouse_down(x, y);
    rig.mouse_move(x - 300.0, y - 300.0);
    rig.mouse_up(x - 300.0, y - 300.0);
    assert_ne!(pan_state(&mut rig).0, before, "the page did not pan");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.corner()), corner);
    assert_eq!(
        rig.cx.debug_bounds("mini-card"),
        Some(card),
        "the card moved"
    );
}

#[gpui::test]
fn zooming_decodes_nothing_more(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    let images = rig.images.clone();
    let used = |rig: &mut Rig<'_>| images.read_with(rig.cx, |c, _| c.used_bytes());
    let before = used(&mut rig);
    assert!(before > 0);
    for _ in 0..10 {
        rig.keys("ctrl-=");
    }
    // The pages are decoded at their own size: zooming draws them larger
    // and reads nothing again.
    assert_eq!(used(&mut rig), before);
}

#[gpui::test]
fn nothing_redraws_while_nothing_changes(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(6), 1, Mode::Spread);
    let notified = Rc::new(std::cell::Cell::new(0));
    let count = Rc::clone(&notified);
    let reader = rig.reader.clone();
    rig.cx.update(|_, cx| {
        cx.observe(&reader, move |_, _| count.set(count.get() + 1))
            .detach();
    });
    let idle = |rig: &mut Rig<'_>| {
        wait(rig, Duration::from_secs(10));
        notified.set(0);
        wait(rig, Duration::from_secs(10));
        notified.get()
    };
    assert_eq!(idle(&mut rig), 0, "the reader redrew at rest");
    rig.keys("ctrl-= ctrl-=");
    assert_eq!(idle(&mut rig), 0, "the zoomed reader redrew at rest");
    rig.keys("h");
    let (w, _) = rig.viewport();
    hover(&mut rig, w / 2.0, 4.0);
    assert_eq!(idle(&mut rig), 0, "the immersive reader redrew at rest");
    rig.update(|r, cx| r.set_mode(Mode::Webtoon, cx));
    assert_eq!(idle(&mut rig), 0, "the strip redrew at rest");
}

/// Drags from `from` to `to` with the left button.
fn drag(rig: &mut Rig<'_>, from: (f32, f32), to: (f32, f32)) {
    rig.mouse_down(from.0, from.1);
    rig.mouse_move(to.0, to.1);
    rig.mouse_up(to.0, to.1);
}

fn center_of(rig: &mut Rig<'_>, name: &'static str) -> (f32, f32) {
    let b = rig
        .cx
        .debug_bounds(name)
        .unwrap_or_else(|| panic!("{name}"));
    (b.center().x.as_f32(), b.center().y.as_f32())
}

#[gpui::test]
fn the_mini_card_resizes_by_its_inner_edges_keeping_its_shape(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|r, cx| r.set_presentation(Presentation::Mini, cx));
    let (w, h) = rig.viewport();
    let card = rig.cx.debug_bounds("mini-card").expect("the card");
    assert_eq!(card.size.width, px(MINI_CARD.w));
    // Resting bottom right, its left edge widens it.
    let grip = center_of(&mut rig, "mini-resize-x");
    drag(&mut rig, grip, (grip.0 - 100.0, grip.1));
    let after = rig.cx.debug_bounds("mini-card").expect("the card");
    assert!(
        (after.size.width.as_f32() - (MINI_CARD.w + 100.0)).abs() < 0.5,
        "{after:?}"
    );
    assert_eq!(
        after.size.height.as_f32(),
        mini_card(after.size.width.as_f32()).h,
        "the page area kept its shape"
    );
    assert!(
        (after.right() - card.right()).abs() < px(0.5),
        "it left its corner"
    );
    assert!((after.bottom() - card.bottom()).abs() < px(0.5));
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 1, "kept on release");
    assert_eq!(
        rig.reader.read_with(rig.cx, |r, _| r.corner()),
        Corner::BottomRight
    );
    // The top edge: a height turned into the width that gives it.
    let grip = center_of(&mut rig, "mini-resize-y");
    drag(&mut rig, grip, (grip.0, grip.1 - 150.0));
    let width = rig.reader.read_with(rig.cx, |r, _| r.mini_width());
    assert!((width - (MINI_CARD.w + 200.0)).abs() < 0.5, "{width}");
    // The corner, far out: as large as the window lets it be.
    let grip = center_of(&mut rig, "mini-resize-corner");
    drag(&mut rig, grip, (0.0, 0.0));
    let max = clamp_mini(f32::INFINITY, Extent::new(w, h));
    let width = rig.reader.read_with(rig.cx, |r, _| r.mini_width());
    assert!((width - max).abs() < 0.5, "{width} vs {max}");
    let card = rig.cx.debug_bounds("mini-card").expect("the card");
    assert!(
        card.top() >= px(CORNER_MARGIN - 0.5) && card.left() >= px(0.0),
        "{card:?}"
    );
    // And far in: no smaller than its least.
    let grip = center_of(&mut rig, "mini-resize-corner");
    drag(&mut rig, grip, (w, h));
    let width = rig.reader.read_with(rig.cx, |r, _| r.mini_width());
    assert!((width - MINI_MIN).abs() < 0.5, "{width}");
}

#[gpui::test]
fn the_mini_cards_size_menu_offers_three_sizes(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|r, cx| r.set_presentation(Presentation::Mini, cx));
    let open_menu = |rig: &mut Rig<'_>| rig.reader.read_with(rig.cx, |r, _| r.size_menu_open());
    let button = center_of(&mut rig, "mini-size");
    rig.cx
        .simulate_click(point(px(button.0), px(button.1)), Modifiers::none());
    rig.draw();
    assert!(open_menu(&mut rig));
    assert_eq!(
        rig.reader.read_with(rig.cx, |r, _| r.mini_size()),
        Some(MiniSize::Small)
    );
    for name in ["mini-size-small", "mini-size-medium", "mini-size-large"] {
        let b = rig
            .cx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name}"));
        let (w, h) = rig.viewport();
        assert!(
            b.right() <= px(w) && b.bottom() <= px(h),
            "{name} off the window: {b:?}"
        );
    }
    let large = center_of(&mut rig, "mini-size-large");
    rig.cx
        .simulate_click(point(px(large.0), px(large.1)), Modifiers::none());
    rig.draw();
    assert!(!open_menu(&mut rig));
    assert_eq!(
        rig.reader.read_with(rig.cx, |r, _| r.mini_size()),
        Some(MiniSize::Large)
    );
    let card = rig.cx.debug_bounds("mini-card").expect("the card");
    assert_eq!(card.size.width, px(MiniSize::Large.width()));
    assert_eq!(rig.count(ReaderEvent::LayoutChanged), 1);
    // The button moved with the card.
    let button = center_of(&mut rig, "mini-size");
    rig.cx
        .simulate_click(point(px(button.0), px(button.1)), Modifiers::none());
    rig.draw();
    assert!(open_menu(&mut rig));
    rig.keys("escape");
    assert!(!open_menu(&mut rig));
    assert_eq!(rig.count(ReaderEvent::Close), 0);
}

#[gpui::test]
fn the_mini_card_stays_inside_a_smaller_window(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    rig.update(|r, cx| r.set_presentation(Presentation::Mini, cx));
    rig.update(|r, cx| r.set_mini_size(MiniSize::Large, cx));
    for (w, h) in [
        (360.0, 640.0),
        (600.0, 500.0),
        (1280.0, 800.0),
        (2560.0, 1440.0),
    ] {
        rig.cx.simulate_resize(gpui::size(px(w), px(h)));
        rig.draw();
        let card = rig.cx.debug_bounds("mini-card").expect("the card");
        assert!(
            card.left() >= px(0.0)
                && card.top() >= px(0.0)
                && card.right() <= px(w)
                && card.bottom() <= px(h),
            "{w}x{h}: {card:?}"
        );
        assert_eq!(
            card.size.height.as_f32(),
            mini_card(card.size.width.as_f32()).h
        );
    }
    // The size asked for comes back with the room.
    let card = rig.cx.debug_bounds("mini-card").expect("the card");
    assert_eq!(card.size.width, px(MiniSize::Large.width()));
    assert!(
        (rig.reader.read_with(rig.cx, |r, _| r.mini_width()) - MiniSize::Large.width()).abs() < 0.5
    );
}

#[gpui::test]
fn h_only_hides_the_bars_of_the_full_reader(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    for presentation in [Presentation::Docked, Presentation::Mini] {
        rig.update(|r, cx| r.set_presentation(presentation, cx));
        rig.cx.executor().advance_clock(BARS_FADE * 2);
        rig.draw();
        let focus = rig.reader.read_with(rig.cx, |r, _| r.focus.clone());
        rig.cx.update(|window, cx| window.focus(&focus, cx));
        rig.keys("h");
        assert!(
            !rig.reader.read_with(rig.cx, |r, _| r.immersive()),
            "{presentation:?}: H hid bars that are not there"
        );
        assert_eq!(rig.count(ReaderEvent::LayoutChanged), 0, "{presentation:?}");
    }
    rig.update(|r, cx| r.set_presentation(Presentation::Full, cx));
    rig.keys("h");
    assert!(rig.reader.read_with(rig.cx, |r, _| r.immersive()));
}

#[gpui::test]
fn a_larger_window_keeps_the_zoom_within_its_limit(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    rig.cx.simulate_resize(gpui::size(px(900.0), px(500.0)));
    rig.draw();
    for _ in 0..30 {
        rig.keys("ctrl-=");
    }
    assert!((percent(&mut rig) - MAX_ZOOM * 100.0).abs() < 0.5);
    // The fit grows with the window; the zoom on top of it may not take
    // the page past the most it is zoomed to.
    rig.cx.simulate_resize(gpui::size(px(1800.0), px(1400.0)));
    rig.draw();
    assert!(
        percent(&mut rig) <= MAX_ZOOM * 100.0 + 0.5,
        "{}",
        percent(&mut rig)
    );
    // And zooming in never zooms out.
    let before = percent(&mut rig);
    rig.keys("ctrl-=");
    assert!(percent(&mut rig) >= before - 0.5, "{}", percent(&mut rig));
    rig.keys("ctrl-0");
    let fit = percent(&mut rig);
    rig.keys("ctrl--");
    assert!(percent(&mut rig) < fit);
}

#[gpui::test]
fn the_strip_zooms_around_the_pointer_from_narrower_than_the_stage(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, zoomable(20), 6, Mode::Webtoon);
    rig.cx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    rig.draw();
    // Under the fit: the pages are narrower than the stage, centred.
    rig.keys("ctrl--");
    assert!(zoom(&mut rig) < 1.0);
    assert!(rig.reader.read_with(rig.cx, |r, _| r.overflow_x()) < 0.0);
    let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
    let (x, y) = (
        stage.left().as_f32() + stage.size.width.as_f32() / 3.0,
        stage.top().as_f32() + stage.size.height.as_f32() / 2.0,
    );
    let page = (0..20)
        .filter_map(|i| page_bounds(&mut rig, i).map(|b| (i, b)))
        .find(|(_, b)| b.top().as_f32() <= y && y < b.bottom().as_f32())
        .expect("a page under the point");
    let fraction = (x - page.1.left().as_f32()) / page.1.size.width.as_f32();
    // One pinch from narrower than the stage to wider than it.
    hover(&mut rig, x, y);
    rig.cx.simulate_event(gpui::PinchEvent {
        position: point(px(x), px(y)),
        delta: 1.0,
        ..Default::default()
    });
    rig.draw();
    let wide = rig
        .reader
        .read_with(rig.cx, |r, _| (r.zoom(), r.overflow_x()));
    assert!(wide.1 > 0.0, "{wide:?}");
    let after = page_bounds(&mut rig, page.0).expect("the page");
    let at = after.left().as_f32() + after.size.width.as_f32() * fraction;
    assert!((at - x).abs() < 1.0, "{at} vs {x}");
}

/// Where the scrubber's one thumb is along its track, as shares of the
/// track's width from the left: its start and its width.
fn thumb(rig: &mut Rig<'_>) -> (f32, f32) {
    let track = rig.cx.debug_bounds("reader-scrub").expect("the scrubber");
    let thumb = rig
        .cx
        .debug_bounds("reader-scrub-thumb")
        .expect("one thumb for the view");
    let w = track.size.width.as_f32();
    (
        (thumb.left() - track.left()).as_f32() / w,
        thumb.size.width.as_f32() / w,
    )
}

#[gpui::test]
fn a_spread_has_one_thumb_on_the_scrubber(cx: &mut TestAppContext) {
    for rtl in [true, false] {
        let mut source = FakeBook::new(9);
        if !rtl {
            source.direction = Some(Direction::LeftToRight);
        }
        let mut rig = open(cx, source, 1, Mode::Spread);
        assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.visible()), 1..3);
        // One shape over both pages, from the side reading starts at.
        let (start, width) = thumb(&mut rig);
        let expected = if rtl { 6.0 / 9.0 } else { 1.0 / 9.0 };
        assert!((start - expected).abs() < 0.01, "rtl {rtl}: {start}");
        assert!((width - 2.0 / 9.0).abs() < 0.01, "rtl {rtl}: {width}");
        // The cover and the last page stand alone: a thumb of one page.
        rig.keys("home");
        let (start, width) = thumb(&mut rig);
        let expected = if rtl { 8.0 / 9.0 } else { 0.0 };
        assert!((start - expected).abs() < 0.01, "rtl {rtl}: {start}");
        assert!((width - 1.0 / 9.0).abs() < 0.01, "rtl {rtl}: {width}");
        rig.keys("end");
        let view = rig.reader.read_with(rig.cx, |r, _| r.visible());
        let (start, width) = thumb(&mut rig);
        #[expect(clippy::cast_precision_loss, reason = "a handful of pages")]
        let (first, len) = (view.start as f32, view.len() as f32);
        let expected = if rtl { 9.0 - first - len } else { first } / 9.0;
        assert!((start - expected).abs() < 0.01, "rtl {rtl}: {start}");
        assert!((width - len / 9.0).abs() < 0.01, "rtl {rtl}: {width}");
    }
}

#[gpui::test]
fn a_long_book_has_one_thumb_where_a_spread_crosses_segments(cx: &mut TestAppContext) {
    // 188 pages on 120 segments: some stand for one page, some for two.
    let count = 188;
    let segments = scrub_segments(count);
    let mut rig = open(cx, FakeBook::new(count), 19, Mode::Spread);
    let view = rig.reader.read_with(rig.cx, |r, _| r.visible());
    let current: Vec<usize> = (0..segments.len())
        .filter(|&n| segments[n].start < view.end && view.start < segments[n].end)
        .collect();
    let (_, width) = thumb(&mut rig);
    #[expect(clippy::cast_precision_loss, reason = "a handful of segments")]
    let expected = current.len() as f32 / segments.len() as f32;
    assert!((width - expected).abs() < 0.005, "{width} vs {expected}");
}

#[gpui::test]
fn a_left_to_right_page_pans_right_to_its_edge_then_turns(cx: &mut TestAppContext) {
    let mut source = zoomable(4);
    source.direction = Some(Direction::LeftToRight);
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.cx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    rig.draw();
    for _ in 0..8 {
        rig.keys("ctrl-=");
    }
    let mut presses = 0;
    while rig.page() == 0 && presses < 100 {
        rig.keys("right");
        presses += 1;
    }
    assert!(presses > 1, "the first press turned the page");
    assert_eq!(rig.page(), 1, "the right edge never turned the page");
}

#[gpui::test]
fn a_touchpad_with_ctrl_zooms_the_way_it_scrolls(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    let scroll = |rig: &mut Rig<'_>, dy: f32| {
        rig.cx.simulate_event(ScrollEvent {
            position: point(px(w / 2.0), px(h / 2.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: Modifiers {
                control: true,
                ..Modifiers::default()
            },
            ..Default::default()
        });
        rig.draw();
        zoom(rig)
    };
    // GPUI's sign: positive is up, zooming in.
    assert!(scroll(&mut rig, 60.0) > 1.0);
    rig.keys("ctrl-0");
    assert!(scroll(&mut rig, -60.0) < 1.0);
}

#[gpui::test]
fn a_page_under_its_fit_zooms_around_the_pointer(cx: &mut TestAppContext) {
    let mut rig = open(cx, zoomable(4), 0, Mode::Single);
    rig.cx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    rig.draw();
    // Smaller than the stage both ways: centred.
    rig.keys("ctrl--");
    let (_, (wide, tall)) = pan_state(&mut rig);
    assert!(wide == 0.0 && tall == 0.0);
    let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
    let page = page_bounds(&mut rig, 0).expect("the page");
    let (x, y) = (
        page.left().as_f32() + page.size.width.as_f32() / 3.0,
        page.top().as_f32() + page.size.height.as_f32() / 3.0,
    );
    assert!(stage.contains(&point(px(x), px(y))));
    hover(&mut rig, x, y);
    rig.cx.simulate_event(gpui::PinchEvent {
        position: point(px(x), px(y)),
        delta: 3.0,
        ..Default::default()
    });
    rig.draw();
    let (_, (wide, tall)) = pan_state(&mut rig);
    assert!(wide > 0.0 && tall > 0.0, "not past the stage both ways");
    let after = page_bounds(&mut rig, 0).expect("the page");
    let at = (
        after.left().as_f32() + after.size.width.as_f32() / 3.0,
        after.top().as_f32() + after.size.height.as_f32() / 3.0,
    );
    assert!(
        (at.0 - x).abs() < 1.0 && (at.1 - y).abs() < 1.0,
        "{at:?} vs {:?}",
        (x, y)
    );
}

#[gpui::test]
fn zooming_out_at_the_end_of_the_strip_leaves_no_gap_under_it(cx: &mut TestAppContext) {
    no_wheel_easing(cx);
    let mut rig = open(cx, zoomable(20), 19, Mode::Webtoon);
    // Scrolled to the very end of the strip.
    rig.wheel(ScrollDelta::Pixels(point(px(0.0), px(-1_000_000.0))));
    let stage = rig.cx.debug_bounds("reader-stage").expect("the stage");
    let (x, y) = (stage.center().x.as_f32(), stage.top().as_f32() + 10.0);
    hover(&mut rig, x, y);
    rig.cx.simulate_event(gpui::PinchEvent {
        position: point(px(x), px(y)),
        delta: -0.5,
        ..Default::default()
    });
    rig.draw();
    assert!(zoom(&mut rig) < 1.0);
    let last = page_bounds(&mut rig, 19).expect("the last page");
    assert!(
        last.bottom() >= stage.bottom() - px(1.0),
        "{last:?} in {stage:?}"
    );
}

#[gpui::test]
fn a_shown_bar_goes_a_moment_after_the_pointer_left_it(cx: &mut TestAppContext) {
    let mut rig = open(cx, FakeBook::new(4), 0, Mode::Single);
    let (w, h) = rig.viewport();
    rig.update(|r, cx| r.set_immersive(true, cx));
    hover(&mut rig, w / 2.0, 4.0);
    hover(&mut rig, w / 2.0, h / 2.0);
    // Moving on over the page does not hold it.
    wait(&mut rig, REVEAL_LINGER * 3 / 4);
    hover(&mut rig, w / 2.0 + 10.0, h / 2.0);
    wait(&mut rig, REVEAL_LINGER * 3 / 4);
    // Gone by now: the linger counts from when the pointer left the bar.
    wait(&mut rig, BARS_FADE + Duration::from_millis(20));
    assert!(rig.cx.debug_bounds("reader-top").is_none());
}

/// A PDF of `pages` vector pages, written here: 360 × 540 points each,
/// a red square at the bottom left and a blue band across the top.
fn vector_pdf(pages: usize) -> Vec<u8> {
    use std::fmt::Write as _;
    let content = b"1 0 0 rg 0 0 100 100 re f 0 0 1 rg 0 480 360 60 re f";
    let mut objects: Vec<Vec<u8>> = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()];
    let kids: Vec<usize> = (0..pages).map(|p| 3 + 2 * p).collect();
    let list = kids.iter().fold(String::new(), |mut s, k| {
        let _ = write!(s, "{k} 0 R ");
        s
    });
    objects.push(format!("<< /Type /Pages /Kids [{list}] /Count {pages} >>").into_bytes());
    for kid in &kids {
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 360 540] /Resources << >> \
                 /Contents {} 0 R >>",
                kid + 1
            )
            .into_bytes(),
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"\nendstream");
        objects.push(stream);
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(table, "{offset:010} 00000 n ");
    }
    let _ = write!(
        table,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    out.extend_from_slice(table.as_bytes());
    out
}

/// A book that remembers the sizes pages were read at for zoom.
struct Zoomed {
    inner: Box<dyn PageSource>,
    at: Arc<std::sync::Mutex<Vec<(usize, reader::TargetSize)>>>,
}

impl PageSource for Zoomed {
    fn pages(&self) -> &[Page] {
        self.inner.pages()
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        self.inner.read_page(index)
    }

    fn read_page_at(
        &self,
        index: usize,
        target: reader::TargetSize,
    ) -> Result<Vec<u8>, ReaderError> {
        self.at.lock().unwrap().push((index, target));
        self.inner.read_page_at(index, target)
    }

    fn renders_page(&self, index: usize) -> bool {
        self.inner.renders_page(index)
    }

    fn want(&self, pages: std::ops::Range<usize>) {
        self.inner.want(pages);
    }
}

type ZoomReads = Arc<std::sync::Mutex<Vec<(usize, reader::TargetSize)>>>;

/// A two-page vector PDF rendered into 400 × 600 at first, at one image
/// pixel per logical pixel, and what it was read at for zoom.
fn open_pdf(cx: &mut TestAppContext) -> (Rig<'_>, ZoomReads) {
    let limits = reader::BookLimits {
        pdf: reader::PdfLimits {
            render_width: 400,
            render_height: 600,
            ..reader::PdfLimits::default()
        },
        ..reader::BookLimits::default()
    };
    let pdf = reader::PdfSource::from_bytes(vector_pdf(2), limits).unwrap();
    let at = ZoomReads::default();
    let source = Zoomed {
        inner: Box::new(pdf),
        at: Arc::clone(&at),
    };
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.update(|r, cx| r.set_fit(Fit::Original, cx));
    rig.zoom_device(1.0);
    rig.state(0);
    (rig, at)
}

impl Rig<'_> {
    /// Zooms so that a page is drawn `share` times its pixels on the
    /// device, at the fit of one image pixel per logical pixel.
    fn zoom_device(&mut self, share: f32) {
        self.update(|r, cx| {
            let zoom = share / r.device_scale;
            r.zoom_to(zoom, None, cx);
        });
    }

    fn rest(&mut self, time: std::time::Duration) {
        self.cx.executor().advance_clock(time);
        self.draw();
    }

    fn drawn_size(&mut self, index: usize) -> Extent {
        let PageState::Ready(image) = self.state(index) else {
            panic!("page {index} is not ready");
        };
        image.size
    }
}

#[gpui::test]
fn a_zoomed_vector_page_is_rendered_again_sharper(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    let base = rig.drawn_size(0);
    assert!(base.w > 350.0 && base.w <= 400.0, "{base:?}");
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert!(at.lock().unwrap().is_empty(), "drawn at its own size");
    let laid_out = rig.cx.debug_bounds("reader-page-0").unwrap().size;

    rig.zoom_device(2.0);
    let zoomed = rig.cx.debug_bounds("reader-page-0").unwrap().size;
    rig.rest(sharp::SHARPEN_DELAY);
    let sharp = rig.drawn_size(0);
    assert!(
        sharp.w >= base.w * 1.9 && sharp.h >= base.h * 1.9,
        "{sharp:?}"
    );
    assert_eq!(
        at.lock().unwrap().as_slice(),
        [(0, sharp::target(base, 2))],
        "one render, at the zoom's bucket"
    );
    // Drawn into the same box: the layout follows the base.
    assert_eq!(rig.cx.debug_bounds("reader-page-0").unwrap().size, zoomed);
    assert!(zoomed.width > laid_out.width);
}

#[gpui::test]
fn the_sharper_render_waits_for_the_zoom_to_rest(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    rig.zoom_device(2.0);
    rig.rest(sharp::SHARPEN_DELAY / 2);
    rig.zoom_device(3.0);
    rig.rest(sharp::SHARPEN_DELAY / 2);
    assert!(at.lock().unwrap().is_empty(), "still zooming");
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.sharp_bucket(0)), None);
    rig.rest(sharp::SHARPEN_DELAY);
    let asked: Vec<usize> = at.lock().unwrap().iter().map(|(i, _)| *i).collect();
    assert_eq!(asked, [0], "only the zoom it rested at");
    // 3× its pixels: up to 2^(4/2) = 4×.
    assert_eq!(
        rig.reader.read_with(rig.cx, |r, _| r.sharp_bucket(0)),
        Some(4)
    );
}

#[gpui::test]
fn a_bucket_rendered_once_is_found_again_in_the_cache(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    let base = rig.drawn_size(0);
    rig.zoom_device(2.0);
    rig.rest(sharp::SHARPEN_DELAY);
    assert!(rig.drawn_size(0).w > base.w);
    // Back at its own size: the base is drawn again.
    rig.zoom_device(1.0);
    rig.rest(sharp::SHARPEN_DELAY);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.sharp_bucket(0)), None);
    assert_eq!(rig.drawn_size(0), base);
    rig.zoom_device(2.0);
    rig.rest(sharp::SHARPEN_DELAY);
    let two = rig.drawn_size(0);
    assert!(two.w > base.w);
    assert_eq!(at.lock().unwrap().len(), 1, "rendered once");
    // Another bucket is a render of its own, and sharper.
    rig.zoom_device(3.0);
    rig.rest(sharp::SHARPEN_DELAY);
    assert!(rig.drawn_size(0).w > two.w);
    assert_eq!(at.lock().unwrap().len(), 2);
    rig.zoom_device(2.0);
    rig.rest(sharp::SHARPEN_DELAY);
    assert_eq!(rig.drawn_size(0), two);
    assert_eq!(at.lock().unwrap().len(), 2, "each bucket once");
}

#[gpui::test]
fn the_sharper_render_stays_within_the_texture_limit(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    rig.update(|r, _| r.set_texture_limit(1000));
    rig.zoom_device(6.0);
    rig.rest(sharp::SHARPEN_DELAY);
    let sharp = rig.drawn_size(0);
    assert!(sharp.w <= 1000.0 && sharp.h <= 1000.0, "{sharp:?}");
    assert_eq!(at.lock().unwrap().len(), 1);
}

#[gpui::test]
fn stored_page_images_are_never_rendered_again(cx: &mut TestAppContext) {
    let at = ZoomReads::default();
    let source = Zoomed {
        inner: Box::new(FakeBook::sized(2, 40, 60)),
        at: Arc::clone(&at),
    };
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.update(|r, cx| r.set_fit(Fit::Original, cx));
    rig.zoom_device(4.0);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert!(at.lock().unwrap().is_empty());
    assert_eq!(rig.drawn_size(0), Extent::new(40.0, 60.0));
}

#[gpui::test]
fn a_sharper_page_is_kept_while_shown_and_let_go_once_turned(cx: &mut TestAppContext) {
    let (mut rig, _) = open_pdf(cx);
    let base = rig.drawn_size(0);
    rig.zoom_device(2.0);
    rig.rest(sharp::SHARPEN_DELAY);
    assert!(rig.drawn_size(0).w > base.w);
    // Reading on around it keeps it.
    rig.update(ReaderView::prefetch);
    assert!(rig.drawn_size(0).w > base.w, "kept while shown");
    rig.update(ReaderView::next);
    assert_eq!(rig.reader.read_with(rig.cx, |r, _| r.sharp_bucket(0)), None);
}

/// A book whose pages fail their first read only.
struct FailsOnce {
    inner: FakeBook,
    failed: std::sync::Mutex<std::collections::HashSet<usize>>,
}

impl PageSource for FailsOnce {
    fn pages(&self) -> &[Page] {
        self.inner.pages()
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        if self.failed.lock().unwrap().insert(index) {
            return Err(ReaderError::Io(std::io::Error::other("not yet")));
        }
        self.inner.read_page(index)
    }
}

#[gpui::test]
fn trying_a_failed_page_again_can_show_it(cx: &mut TestAppContext) {
    let source = FailsOnce {
        inner: FakeBook::new(3),
        failed: std::sync::Mutex::default(),
    };
    let mut rig = open(cx, source, 0, Mode::Single);
    assert_eq!(rig.state(0).error(), Some(PageError::Unreadable));
    rig.update(|reader, cx| reader.retry(0, cx));
    rig.state(0);
    assert!(rig.state(0).is_ready(), "read anew");
}

#[gpui::test]
fn the_device_scale_counts_in_the_size_drawn(cx: &mut TestAppContext) {
    let (mut rig, _) = open_pdf(cx);
    let wanted = |rig: &mut Rig<'_>, device: f32| {
        rig.cx.update(|_, cx| {
            rig.reader.update(cx, |r, _| {
                // One image pixel per logical pixel, on a display of
                // `device` pixels per logical pixel.
                r.zoom = 1.0;
                r.device_scale = device;
                r.sharp_wanted()
            })
        })
    };
    assert_eq!(wanted(&mut rig, 1.0), []);
    assert_eq!(wanted(&mut rig, 2.0), [(0, 2)]);
    assert_eq!(wanted(&mut rig, 4.0), [(0, 4)]);
}

/// Asks now for what the frame wants sharper, without waiting for the
/// zoom to rest, and says how many page jobs the image cache has started
/// or queued before any of them ran: once the reader has settled, only
/// sharper renders.
fn sharpen_at_once(rig: &mut Rig<'_>) -> usize {
    rig.cx.update(|_, cx| {
        rig.reader.update(cx, |r, cx| {
            r.sharp_planned = r.sharp_wanted();
            r.sharpen_now(cx);
            let cache = r.images.read(cx);
            cache.running_in(crate::images::Lane::Page)
                + cache.waiting_in(crate::images::Lane::Page)
        })
    })
}

#[gpui::test]
fn the_pages_of_a_spread_are_rendered_sharper_one_at_a_time(cx: &mut TestAppContext) {
    let limits = reader::BookLimits {
        pdf: reader::PdfLimits {
            render_width: 400,
            render_height: 600,
            ..reader::PdfLimits::default()
        },
        ..reader::BookLimits::default()
    };
    let pdf = reader::PdfSource::from_bytes(vector_pdf(3), limits).unwrap();
    let at = ZoomReads::default();
    let source = Zoomed {
        inner: Box::new(pdf),
        at: Arc::clone(&at),
    };
    let mut rig = open(cx, source, 1, Mode::Spread);
    rig.update(|r, cx| r.set_fit(Fit::Original, cx));
    rig.zoom_device(1.0);
    let base = (rig.drawn_size(1), rig.drawn_size(2));
    rig.zoom_device(2.0);
    let wanted = rig.reader.read_with(rig.cx, |r, _| r.sharp_wanted());
    assert_eq!(wanted.len(), 2, "both pages want it: {wanted:?}");
    // One page decode slot is always left for the pages themselves.
    assert_eq!(sharpen_at_once(&mut rig), 1);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert_eq!(at.lock().unwrap().len(), 2, "the other followed");
    assert!(rig.drawn_size(1).w > base.0.w);
    assert!(rig.drawn_size(2).w > base.1.w);
}

#[gpui::test]
fn a_render_under_way_is_not_doubled_by_another_zoom(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    let zoom_and_sharpen = |rig: &mut Rig<'_>, share: f32| {
        rig.cx.update(|_, cx| {
            rig.reader.update(cx, |r, cx| {
                r.zoom_to(share / r.device_scale, None, cx);
                r.sharp_planned = r.sharp_wanted();
                r.sharpen_now(cx);
                let cache = r.images.read(cx);
                cache.running_in(crate::images::Lane::Page)
                    + cache.waiting_in(crate::images::Lane::Page)
            })
        })
    };
    assert_eq!(zoom_and_sharpen(&mut rig, 2.0), 1);
    // Zoomed again before it ended: it is not stopped, so none other
    // starts until it ends.
    assert_eq!(zoom_and_sharpen(&mut rig, 3.0), 1);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    let asked: Vec<reader::TargetSize> = at.lock().unwrap().iter().map(|(_, t)| *t).collect();
    let base = rig.reader.read_with(rig.cx, |r, _| r.sizes[&0]);
    assert_eq!(asked, [sharp::target(base, 2), sharp::target(base, 4)]);
    assert_eq!(
        rig.reader.read_with(rig.cx, |r, _| r.sharp_bucket(0)),
        Some(4)
    );
    assert!(rig.drawn_size(0).w >= base.w * 3.5);
}

/// A vector book whose sharper renders all fail, as a page too heavy to
/// render within the time limit at a larger size.
struct HeavyWhenZoomed {
    inner: reader::PdfSource,
    at: ZoomReads,
}

impl PageSource for HeavyWhenZoomed {
    fn pages(&self) -> &[Page] {
        self.inner.pages()
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        self.inner.read_page(index)
    }

    fn read_page_at(
        &self,
        index: usize,
        target: reader::TargetSize,
    ) -> Result<Vec<u8>, ReaderError> {
        self.at.lock().unwrap().push((index, target));
        Err(ReaderError::RenderTimeout {
            index,
            limit_ms: 10_000,
        })
    }

    fn renders_page(&self, index: usize) -> bool {
        self.inner.renders_page(index)
    }
}

#[gpui::test]
fn a_page_that_failed_to_render_sharper_is_not_asked_again(cx: &mut TestAppContext) {
    let limits = reader::BookLimits {
        pdf: reader::PdfLimits {
            render_width: 400,
            render_height: 600,
            ..reader::PdfLimits::default()
        },
        ..reader::BookLimits::default()
    };
    let at = ZoomReads::default();
    let source = HeavyWhenZoomed {
        inner: reader::PdfSource::from_bytes(vector_pdf(2), limits).unwrap(),
        at: Arc::clone(&at),
    };
    let mut rig = open(cx, source, 0, Mode::Single);
    rig.update(|r, cx| r.set_fit(Fit::Original, cx));
    rig.zoom_device(1.0);
    let base = rig.drawn_size(0);
    rig.zoom_device(2.0);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert_eq!(at.lock().unwrap().len(), 1);
    assert_eq!(rig.drawn_size(0), base, "the base is still drawn");
    // Neither another bucket nor zooming out and in again tries anew.
    rig.zoom_device(3.0);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    rig.zoom_device(1.0);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    rig.zoom_device(4.0);
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert_eq!(at.lock().unwrap().len(), 1, "asked once");
    // Read again, it may.
    rig.update(|r, cx| r.retry(0, cx));
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert_eq!(at.lock().unwrap().len(), 2);
}

/// Fills the image cache's page decode slots with jobs of other keys,
/// started and not yet run.
fn fill_page_slots(r: &mut ReaderView, cx: &mut Context<ReaderView>) {
    r.images.update(cx, |cache, cx| {
        for n in 0..crate::images::PAGE_DECODES {
            cache.request(
                format!("elsewhere:{n}"),
                || ImageInput::Load(Arc::new(|| Err("elsewhere".into()))),
                cx,
            );
        }
    });
}

#[gpui::test]
fn a_render_not_started_yet_gives_way_to_the_next_zoom(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    let base = rig.reader.read_with(rig.cx, |r, _| r.sizes[&0]);
    rig.cx.update(|_, cx| {
        rig.reader.update(cx, |r, cx| {
            fill_page_slots(r, cx);
            r.zoom_to(2.0 / r.device_scale, None, cx);
            r.sharp_planned = r.sharp_wanted();
            r.sharpen_now(cx);
            // Queued behind the others: dropped for the bucket after.
            r.zoom_to(3.0 / r.device_scale, None, cx);
            r.sharp_planned = r.sharp_wanted();
            r.sharpen_now(cx);
        });
    });
    rig.rest(sharp::SHARPEN_DELAY * 2);
    let asked: Vec<reader::TargetSize> = at.lock().unwrap().iter().map(|(_, t)| *t).collect();
    assert_eq!(asked, [sharp::target(base, 4)], "only the bucket wanted");
}

#[gpui::test]
fn letting_go_of_one_page_keeps_the_others_render_waiting(cx: &mut TestAppContext) {
    let (mut rig, at) = open_pdf(cx);
    rig.cx.update(|_, cx| {
        rig.reader.update(cx, |r, cx| {
            fill_page_slots(r, cx);
            r.zoom_to(2.0 / r.device_scale, None, cx);
            r.sharp_planned = r.sharp_wanted();
            r.sharpen_now(cx);
            r.drop_sharp(1, cx);
            assert_eq!(
                r.images.read(cx).waiting_in(crate::images::Lane::Page),
                1,
                "page 0's render still waits for a slot"
            );
        });
    });
    rig.rest(sharp::SHARPEN_DELAY * 2);
    assert_eq!(at.lock().unwrap().len(), 1, "page 0's render still ran");
    assert!(rig.drawn_size(0).w > 500.0);
}

#[gpui::test]
fn a_started_render_is_waited_for_even_once_its_page_is_let_go(cx: &mut TestAppContext) {
    let (mut rig, _) = open_pdf(cx);
    let zoom_and_sharpen = |rig: &mut Rig<'_>, share: f32| {
        rig.cx.update(|_, cx| {
            rig.reader.update(cx, |r, cx| {
                r.zoom_to(share / r.device_scale, None, cx);
                r.sharp_planned = r.sharp_wanted();
                r.sharpen_now(cx);
                let cache = r.images.read(cx);
                cache.running_in(crate::images::Lane::Page)
                    + cache.waiting_in(crate::images::Lane::Page)
            })
        })
    };
    assert_eq!(zoom_and_sharpen(&mut rig, 2.0), 1);
    // Zoomed out: page 0 wants nothing sharper, but its render goes on.
    assert_eq!(zoom_and_sharpen(&mut rig, 1.0), 1);
    assert_eq!(zoom_and_sharpen(&mut rig, 3.0), 1, "the next waits");
}
