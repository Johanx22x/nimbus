// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The manga reader: full screen, docked beside the app, or as a mini card
//! (issue #18).
//!
//! A host opens a book with [`ReaderView::new`] and subscribes to
//! [`ReaderEvent`]s. The view never navigates on its own: it reports what
//! happened, and the host decides where it lives.
//!
//! ```ignore
//! let reader = cx.new(|cx| ReaderView::new(book, start, Mode::Single, images, cx));
//! cx.subscribe(&reader, |host, reader, event: &ReaderEvent, cx| match event {
//!     ReaderEvent::Close => host.close_reader(cx),
//!     ReaderEvent::Dock | ReaderEvent::Mini | ReaderEvent::Expand => host.relayout(cx),
//!     ReaderEvent::ProgressChanged { chapter, page } => host.save(*chapter, *page, cx),
//!     ReaderEvent::ChapterFinished { chapter } => host.finish(*chapter, cx),
//! })
//! .detach();
//! ```
//!
//! Where each presentation goes:
//! - [`Presentation::Full`] fills its parent.
//! - [`Presentation::Docked`] is a fixed-width column; put it last in a
//!   horizontal flex row beside the screen being browsed.
//! - [`Presentation::Mini`] fills its parent with an overlay that only the
//!   card itself catches the mouse in; make it the last child of a
//!   `relative()` container that covers the window.
//!
//! Key bindings ([`key_bindings`]) work while the reader has focus. In the
//! docked and mini presentations focus stays with the screen being browsed
//! until the reader is clicked.
//!
//! Progress is debounced. A host that ends a session must call
//! [`ReaderView::close`] (or read [`ReaderView::pending_progress`]) before
//! dropping the view: a view cannot send events while it is dropped, so a
//! page turned less than [`PROGRESS_DEBOUNCE`] before would be lost.

mod layout;
mod pages;
mod render;
mod sharp;
mod strip;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use domain::ids::ChapterId;
use gpui::{
    Animation, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    SharedString, Task, actions, ease_out_quint,
};
use reader::{Direction, PageSource};

pub use layout::{
    CORNER_MARGIN, Corner, DOCK_DEFAULT, DOCK_MAX_SHARE, DOCK_MIN, DOCK_STEP, Extent, Fit,
    MAIN_MIN, MINI_ASPECT, MINI_FOOTER, MINI_MAX, MINI_MIN, MiniSize, Mode, Presentation,
    SCRUB_SEGMENTS, UNKNOWN_PAGE, WHEEL_TURN_PX, clamp_dock, clamp_mini, contain, corner_origin,
    dock_max, mini_card, nearest_corner, next_view, page_box, previous_view, scrub_segments,
    spread_boxes, view_at,
};
pub use pages::{PageError, PageImage, PageState, TEXTURE_LIMIT};
pub use strip::{Anchor, Strip};

use crate::{
    images::{ImageCache, ImageInput, ImageState},
    scroll::ScrollMotion,
};
use layout::WheelTurns;
use pages::{Slot, Tiles};

/// The key context the reader's bindings live in.
pub const KEY_CONTEXT: &str = "ReaderView";

/// Progress is reported once page turns pause this long.
pub const PROGRESS_DEBOUNCE: Duration = Duration::from_millis(750);

/// How long after the last arrow key on the dock's handle its width is
/// kept, when no key-up comes first: a held key repeats, and the
/// settings are written once, not on every repeat.
pub const DOCK_KEY_SETTLE: Duration = Duration::from_millis(500);

/// In the immersive reader, a bar shows while the pointer is this close
/// to its edge of the window, in logical pixels.
pub const REVEAL_EDGE: f32 = 24.0;

/// A bar the immersive reader showed goes this long after the pointer
/// leaves it.
pub const REVEAL_LINGER: Duration = Duration::from_millis(800);

/// How long the page-turn animation lasts.
pub const TURN_DURATION: Duration = Duration::from_millis(260);

/// How far a turning page slides, in logical pixels.
pub const TURN_SLIDE: f32 = 28.0;

/// How long the full reader's bars take to fade in or out.
pub const BARS_FADE: Duration = Duration::from_millis(240);

/// How long the mini card takes to settle in its corner.
pub const SNAP_DURATION: Duration = Duration::from_millis(180);

/// How much of the screen `PageUp` and `PageDown` scroll the strip by.
pub const STRIP_PAGE: f32 = 0.9;

/// Pages before and after the current view kept read, so a turn back is
/// instant too.
const KEEP_BEHIND: usize = 3;
const KEEP_AHEAD: usize = 5;

/// The least a page is zoomed to, as a share of its own pixels.
pub const MIN_ZOOM: f32 = 0.25;

/// The most a page is zoomed to, as a share of its own pixels.
pub const MAX_ZOOM: f32 = 8.0;

/// The zoom levels the zoom buttons and keys step through, in percent of
/// a page's own pixels.
pub const ZOOM_STEPS: [f32; 18] = [
    25.0, 33.0, 50.0, 67.0, 75.0, 90.0, 100.0, 110.0, 125.0, 150.0, 175.0, 200.0, 250.0, 300.0,
    400.0, 500.0, 600.0, 800.0,
];

/// The zoom a double click goes to from the fit, in percent.
pub const DOUBLE_CLICK_ZOOM: f32 = 200.0;

/// How far an arrow key pans a zoomed page, as a share of the stage.
pub const ARROW_PAN: f32 = 0.2;

/// Pointer travel before a press on the mini card counts as a drag.
const DRAG_SLOP: f32 = 4.0;

actions!(
    reader_view,
    [
        /// Turn towards the left: forward in a right-to-left book.
        TurnLeft,
        /// Turn towards the right: forward in a left-to-right book.
        TurnRight,
        /// The next page or spread; a screen further down the strip.
        NextPage,
        /// The previous page or spread; a screen back up the strip.
        PreviousPage,
        /// The first page.
        FirstPage,
        /// The last page.
        LastPage,
        /// Close the reader.
        CloseReader,
        /// Hide the full reader's bars, or show them again.
        ToggleImmersive,
        /// Zoom in a step.
        ZoomIn,
        /// Zoom out a step.
        ZoomOut,
        /// Back to the fit.
        ZoomReset,
        /// Pan a zoomed page up, or scroll the strip up.
        PanUp,
        /// Pan a zoomed page down, or scroll the strip down.
        PanDown,
    ]
);

/// The reader's key bindings, in the [`KEY_CONTEXT`] context. The host adds
/// them once with `cx.bind_keys(reader_view::key_bindings())`.
#[must_use]
pub fn key_bindings() -> Vec<KeyBinding> {
    let context = Some(KEY_CONTEXT);
    vec![
        KeyBinding::new("left", TurnLeft, context),
        KeyBinding::new("right", TurnRight, context),
        KeyBinding::new("pagedown", NextPage, context),
        KeyBinding::new("pageup", PreviousPage, context),
        KeyBinding::new("home", FirstPage, context),
        KeyBinding::new("end", LastPage, context),
        KeyBinding::new("escape", CloseReader, context),
        KeyBinding::new("h", ToggleImmersive, context),
        KeyBinding::new("ctrl-=", ZoomIn, context),
        KeyBinding::new("ctrl-+", ZoomIn, context),
        KeyBinding::new("ctrl-shift-=", ZoomIn, context),
        KeyBinding::new("ctrl--", ZoomOut, context),
        KeyBinding::new("ctrl-0", ZoomReset, context),
        KeyBinding::new("up", PanUp, context),
        KeyBinding::new("down", PanDown, context),
    ]
}

/// A chapter to read.
#[derive(Clone)]
pub struct Book {
    /// Its pages.
    pub source: Arc<dyn PageSource>,
    /// The chapter, as progress events name it.
    pub chapter: ChapterId,
    /// A key unique to this file, such as its content hash: image cache
    /// keys are built from it.
    pub key: SharedString,
    /// The work's title, for the top bar.
    pub title: SharedString,
    /// The chapter's label, such as "Chapter 12", for the top bar.
    pub chapter_label: SharedString,
}

/// What the reader tells its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderEvent {
    /// The user closed the reader. Progress is reported first.
    Close,
    /// The reader moved into the docked presentation.
    Dock,
    /// The reader moved into the mini presentation.
    Mini,
    /// The reader went back to the full presentation.
    Expand,
    /// The reader settled on a page: the zero-based index of the last page
    /// shown, as `domain::progress::ChapterProgress` stores it. Debounced
    /// by [`PROGRESS_DEBOUNCE`].
    ProgressChanged {
        /// The chapter read.
        chapter: ChapterId,
        /// The last page shown.
        page: u32,
    },
    /// The last page was shown, or the chapter opened on it. Sent once per
    /// opened chapter.
    ChapterFinished {
        /// The chapter finished.
        chapter: ChapterId,
    },
    /// The user changed how the reader is laid out, in a way worth keeping
    /// for the next session: [`ReaderView::layout`] says how it is now.
    LayoutChanged,
}

/// A bar of the full reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// The top bar: title, layout and view controls.
    Top,
    /// The bottom bar: page turns and the scrubber.
    Bottom,
}

/// How the user left the reader's layout, kept between sessions. The host
/// saves it on [`ReaderEvent::LayoutChanged`] and hands it to the next
/// reader with [`ReaderView::set_layout`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The fit picked for each layout mode, by [`mode_index`].
    pub fits: [Fit; 3],
    /// The full reader hides its bars.
    pub immersive: bool,
    /// The docked reader's width asked for ([`ReaderView::dock_width`]).
    pub dock_width: f32,
    /// The mini card's width asked for ([`ReaderView::mini_width`]).
    pub mini_width: f32,
    /// The corner the mini card rests in.
    pub corner: Corner,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            fits: [Fit::default(); 3],
            immersive: false,
            dock_width: DOCK_DEFAULT,
            mini_width: MiniSize::Small.width(),
            corner: Corner::default(),
        }
    }
}

/// Where `mode`'s entry is in [`Layout::fits`].
#[must_use]
pub const fn mode_index(mode: Mode) -> usize {
    match mode {
        Mode::Single => 0,
        Mode::Spread => 1,
        Mode::Webtoon => 2,
    }
}

/// A press on the mini card, and how far it has moved.
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// Pointer position minus card origin when the press began.
    grab: (f32, f32),
    /// Where the press began, in window coordinates.
    start: (f32, f32),
    /// The card's origin now, inside its area.
    at: (f32, f32),
    moved: bool,
}

/// A resize of the mini card by one of its edges or its inner corner.
#[derive(Clone, Copy, Debug)]
struct MiniResize {
    /// Where the press began, in window coordinates.
    start: (f32, f32),
    /// The card's width drawn when it began.
    width: f32,
    /// Which way growing goes: -1 for an edge on the left or the top, 1
    /// for one on the right or the bottom, 0 for the axis not held.
    grow: (f32, f32),
}

/// A press on the page that pans it: the pointer's last position.
#[derive(Clone, Copy, Debug)]
struct Pan {
    last: (f32, f32),
}

/// The reader.
// The flags are independent: bars shown, pointer on a bar, chapter
// finished, prefetch queued.
#[allow(clippy::struct_excessive_bools)]
pub struct ReaderView {
    book: Book,
    images: Entity<ImageCache>,
    focus: FocusHandle,
    direction: Direction,

    page: usize,
    mode: Mode,
    /// The fit of each layout mode, by [`mode_index`].
    fits: [Fit; 3],
    /// The zoom on top of the fit: 1 draws the fit.
    zoom: f32,
    presentation: Presentation,

    slots: HashMap<usize, Slot>,
    /// Pages the image cache has decoded, held here so that drawing never
    /// touches the cache: GPUI redraws a view whenever an entity it read
    /// while rendering changes, and the cache changes for every image in
    /// the app.
    decoded: HashMap<usize, Arc<gpui::RenderImage>>,
    tiles: HashMap<usize, Tiles>,
    /// Pages the last frame wanted and did not have; loaded after it.
    missing: Vec<usize>,
    /// Pages whose bytes the image cache is decoding: only their arrival
    /// redraws the reader.
    waiting: HashSet<usize>,
    /// Sizes of pages decoded so far, so the strip keeps its layout when
    /// far pages are let go.
    sizes: HashMap<usize, Extent>,
    texture_limit: u32,
    /// Sharper renders of zoomed pages the book draws itself
    /// ([`sharp`]).
    sharp: HashMap<usize, sharp::Sharp>,
    /// The pages and buckets the last frame wanted sharper.
    sharp_planned: Vec<(usize, u32)>,
    /// The one sharper render asked for and not yet ended: page and
    /// bucket.
    sharp_flight: Option<(usize, u32)>,
    /// Pages whose sharper render failed, not asked again while held.
    sharp_failed: HashSet<usize>,
    /// Waits for the zoom to rest before asking for them.
    sharpen: Option<Task<()>>,

    /// The bars are hidden, and the page has the whole reader.
    immersive: bool,
    /// While immersive, a bar shows over the page: [`Self::revealed`].
    controls: bool,
    /// The bar shown, or fading out, while immersive.
    revealed: Edge,
    over_controls: bool,
    /// Hides a shown bar once the pointer has been away from it a while.
    idle: Option<Task<()>>,
    /// Counts the bars showing and hiding, to key their fade.
    bars_serial: usize,
    /// The bars are fading out: still drawn until the fade ends.
    bars_fading: bool,
    fade: Option<Task<()>>,
    /// The page-fit menu of the full reader is open.
    fit_menu: bool,
    /// Where the page-fit button was last drawn: a press on it is not a
    /// press outside its menu, so the button closes the menu it opened.
    fit_button: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// Holds the mini card's buttons, so they show while one has focus.
    mini_controls: FocusHandle,
    /// Counts the changes of presentation, to key the dock's entrance.
    presentation_serial: usize,

    pending_progress: Option<u32>,
    reported: Option<u32>,
    progress: Option<Task<()>>,
    finished: bool,

    /// The last page turn, for its animation: +1 forward, -1 back, and a
    /// serial that restarts the animation.
    turn: (i8, u64),
    wheel: WheelTurns,
    /// How far a page taller than the stage is scrolled down, in pixels.
    page_scroll: f32,
    /// How far a view wider than the stage is panned from the edge its
    /// reading starts at (the right one in a right-to-left book), in
    /// pixels.
    pan_x: f32,
    pan: Option<Pan>,
    /// Where the strip is.
    anchor: Anchor,
    /// The strip's eased wheel motion: how far the shown offset trails the
    /// real one when the motion started, and when.
    lag: Option<(f32, Instant)>,
    /// The pages the strip drew last.
    strip_visible: Range<usize>,
    /// The stage's last laid-out size.
    stage: Extent,
    /// Where the stage was last laid out, in window coordinates.
    stage_origin: (f32, f32),
    /// The stage's first measured size.
    first_stage: Option<Extent>,
    /// A deferred prefetch is pending.
    prefetch_queued: bool,
    /// The window's width at the last frame.
    window_width: f32,
    /// Device pixels per logical pixel at the last frame.
    device_scale: f32,

    dock_width: f32,
    /// A dock resize in progress: pointer x, the width drawn and the
    /// width asked for when it began.
    resizing: Option<(f32, f32, f32)>,
    /// The dock's resize handle, which the arrow keys resize while it has
    /// focus.
    dock_handle_focus: FocusHandle,
    /// A width set by the keyboard and not yet kept: kept on key-up, or
    /// [`DOCK_KEY_SETTLE`] after the last key.
    dock_unsaved: Option<Task<()>>,

    corner: Corner,
    /// The mini card's width asked for; drawn narrower when its area is
    /// too small ([`clamp_mini`]).
    mini_width: f32,
    mini_resize: Option<MiniResize>,
    /// The mini card's size menu is open.
    size_menu: bool,
    /// Where the size button was last drawn, for its menu to hang from.
    size_button: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    drag: Option<Drag>,
    /// The card's last laid-out area: origin and size.
    mini_area: ((f32, f32), Extent),
    /// Where the card was dropped, to ease it into its corner.
    snap: Option<((f32, f32), u64)>,

    /// Frames rendered and pages the strip drew in the last one.
    #[cfg(test)]
    stats: (usize, usize),
    /// For each frame that drew the mini card, whether its area had been
    /// measured, for tests.
    #[cfg(test)]
    cards_drawn: Vec<bool>,
}

impl EventEmitter<ReaderEvent> for ReaderView {}

impl Focusable for ReaderView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ReaderView {
    /// Opens `book` at page `start` in `mode`, drawing pages through
    /// `images`. The reader starts full; focus it with
    /// `window.focus(&reader.focus_handle(cx), cx)`.
    ///
    /// A chapter that opens on its last page reports
    /// [`ReaderEvent::ChapterFinished`] right after, so a host subscribing
    /// in the same update hears it.
    pub fn new(
        book: Book,
        start: usize,
        mode: Mode,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, Self::images_changed).detach();
        let direction = book.source.direction().unwrap_or(Direction::RightToLeft);
        let count = book.source.len();
        let page = view_at(mode, start, count, &|_| false).start;
        let mut this = Self {
            book,
            images,
            focus: cx.focus_handle(),
            direction,
            page,
            mode,
            fits: [Fit::default(); 3],
            zoom: 1.0,
            presentation: Presentation::Full,
            slots: HashMap::new(),
            decoded: HashMap::new(),
            tiles: HashMap::new(),
            missing: Vec::new(),
            waiting: HashSet::new(),
            sizes: HashMap::new(),
            texture_limit: TEXTURE_LIMIT,
            sharp: HashMap::new(),
            sharp_planned: Vec::new(),
            sharp_flight: None,
            sharp_failed: HashSet::new(),
            sharpen: None,
            immersive: false,
            controls: false,
            revealed: Edge::Top,
            over_controls: false,
            idle: None,
            bars_serial: 0,
            bars_fading: false,
            fade: None,
            fit_menu: false,
            fit_button: std::rc::Rc::default(),
            mini_controls: cx.focus_handle(),
            presentation_serial: 0,
            pending_progress: None,
            reported: None,
            progress: None,
            finished: false,
            turn: (0, 0),
            wheel: WheelTurns::default(),
            page_scroll: 0.0,
            pan_x: 0.0,
            pan: None,
            anchor: Anchor::top_of(page),
            lag: None,
            strip_visible: 0..0,
            stage: Extent::default(),
            stage_origin: (0.0, 0.0),
            first_stage: None,
            prefetch_queued: false,
            window_width: 0.0,
            device_scale: 1.0,
            dock_width: DOCK_DEFAULT,
            resizing: None,
            dock_handle_focus: cx.focus_handle(),
            dock_unsaved: None,
            corner: Corner::default(),
            mini_width: MiniSize::Small.width(),
            mini_resize: None,
            size_menu: false,
            size_button: std::rc::Rc::default(),
            drag: None,
            mini_area: ((0.0, 0.0), Extent::default()),
            snap: None,
            #[cfg(test)]
            stats: (0, 0),
            #[cfg(test)]
            cards_drawn: Vec::new(),
        };
        this.prefetch(cx);
        // After the host has subscribed.
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, Self::check_finished);
        })
        .detach();
        this
    }

    /// The book being read.
    #[must_use]
    pub fn book(&self) -> &Book {
        &self.book
    }

    /// The current page: the first one of the view, or in the strip the
    /// one at the top edge (the last one once the end is in view).
    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    /// The pages on screen, in reading order.
    #[must_use]
    pub fn visible(&self) -> Range<usize> {
        self.view_of(self.page)
    }

    /// The number of pages.
    #[must_use]
    pub fn count(&self) -> usize {
        self.book.source.len()
    }

    /// The layout mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// How pages are scaled in the mode they are stepped through now.
    #[must_use]
    pub fn fit(&self) -> Fit {
        self.fits[mode_index(self.paging())]
    }

    /// The zoom on top of the fit: 1 draws the fit, 2 twice as large.
    #[must_use]
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// The scale the fit draws the current page at: logical pixels per
    /// pixel of the page.
    fn fit_scale(&self) -> f32 {
        let (size, fitted) = if self.paging() == Mode::Webtoon {
            let size = self.size_of(self.page);
            (size, page_box(self.strip_fit(), self.stage, 1, size))
        } else {
            let sizes: Vec<Extent> = self.visible().map(|i| self.size_of(i)).collect();
            let boxes = spread_boxes(self.paged_fit(), self.stage, &sizes);
            match (sizes.first(), boxes.first()) {
                (Some(s), Some(b)) => (*s, *b),
                _ => return 1.0,
            }
        };
        let size = if size.h > 0.0 { size } else { UNKNOWN_PAGE };
        if fitted.h > 0.0 {
            fitted.h / size.h
        } else {
            1.0
        }
    }

    /// The current zoom in percent of the page's own pixels, as the top
    /// bar shows it.
    #[must_use]
    pub fn zoom_percent(&self) -> f32 {
        self.zoom * self.fit_scale() * 100.0
    }

    /// The zoom range on top of the fit: [`MIN_ZOOM`] to [`MAX_ZOOM`] of
    /// the page's own pixels, and the fit itself whatever its scale.
    fn zoom_range(&self) -> (f32, f32) {
        let scale = self.fit_scale().max(f32::EPSILON);
        ((MIN_ZOOM / scale).min(1.0), (MAX_ZOOM / scale).max(1.0))
    }

    /// Zooms to `zoom` (1 is the fit) around the window point `at`, or
    /// the stage's middle: what is under it stays under it.
    pub fn zoom_to(&mut self, zoom: f32, at: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let (low, high) = self.zoom_range();
        let zoom = zoom.clamp(low, high);
        #[allow(clippy::float_cmp)]
        if zoom == self.zoom || !zoom.is_finite() {
            return;
        }
        let stage = self.stage;
        let (px_, py) = at.map_or((stage.w / 2.0, stage.h / 2.0), |(x, y)| {
            (x - self.stage_origin.0, y - self.stage_origin.1)
        });
        let ratio = zoom / self.zoom;
        // Where the point is in the content, before.
        let content = self.content_size();
        let x0 = if content.w <= stage.w {
            (stage.w - content.w) / 2.0
        } else {
            -self.pan_left()
        };
        let u = px_ - x0;
        let strip = self.paging() == Mode::Webtoon;
        let (y0, offset) = if strip {
            let layout = self.strip_layout();
            (0.0, layout.offset_of(self.anchor, stage.h))
        } else if content.h <= stage.h {
            ((stage.h - content.h) / 2.0, 0.0)
        } else {
            (-self.page_scroll, 0.0)
        };
        let v = py - y0 + offset;
        self.zoom = zoom;
        self.lag = None;
        let content = self.content_size();
        if content.w > stage.w {
            self.set_pan_left(u * ratio - px_);
        }
        if strip {
            let layout = self.strip_layout();
            let offset = (v * ratio - py).clamp(0.0, layout.max_offset(stage.h));
            self.anchor = layout.anchor_at(offset);
        } else if content.h > stage.h {
            self.page_scroll = v * ratio - py;
        }
        self.clamp_scroll();
        if strip {
            self.strip_moved(cx);
        }
        self.prefetch(cx);
        cx.notify();
    }

    /// Zooms by `factor` around the window point `at`.
    fn zoom_by(&mut self, factor: f32, at: Option<(f32, f32)>, cx: &mut Context<Self>) {
        self.zoom_to(self.zoom * factor, at, cx);
    }

    /// The zoom steps in percent, the fit's among them so that stepping
    /// across it stops there.
    fn zoom_steps(&self) -> Vec<f32> {
        let fit = self.fit_scale() * 100.0;
        let mut steps: Vec<f32> = ZOOM_STEPS
            .iter()
            .copied()
            .filter(|p| (p - fit).abs() > 0.5)
            .chain([fit])
            .collect();
        steps.sort_by(f32::total_cmp);
        steps
    }

    /// The next zoom step up ([`ZOOM_STEPS`]), around the stage's middle.
    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        let now = self.zoom_percent();
        let next = self
            .zoom_steps()
            .into_iter()
            .find(|p| *p > now + 0.5)
            .unwrap_or(MAX_ZOOM * 100.0)
            .max(now);
        self.zoom_to(self.zoom * next / now.max(f32::EPSILON), None, cx);
    }

    /// The next zoom step down, around the stage's middle.
    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let now = self.zoom_percent();
        let next = self
            .zoom_steps()
            .into_iter()
            .rev()
            .find(|p| *p < now - 0.5)
            .unwrap_or(MIN_ZOOM * 100.0)
            .min(now);
        self.zoom_to(self.zoom * next / now.max(f32::EPSILON), None, cx);
    }

    /// Back to the fit, the view at its start.
    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoom = 1.0;
        self.page_scroll = 0.0;
        self.pan_x = 0.0;
        self.lag = None;
        self.clamp_scroll();
        self.prefetch(cx);
        cx.notify();
    }

    /// A double click at the window point `at`: from the fit to
    /// [`DOUBLE_CLICK_ZOOM`] there, and from any other zoom back to the fit.
    pub fn toggle_zoom(&mut self, at: (f32, f32), cx: &mut Context<Self>) {
        if (self.zoom - 1.0).abs() < 0.01 {
            let target = DOUBLE_CLICK_ZOOM / 100.0 / self.fit_scale().max(f32::EPSILON);
            self.zoom_to(target, Some(at), cx);
        } else {
            self.zoom_to(1.0, Some(at), cx);
        }
    }

    /// The size of what the stage shows, zoomed: the view's pages side by
    /// side, or the strip's widest page drawn and the stage's height.
    fn content_size(&self) -> Extent {
        if self.paging() == Mode::Webtoon {
            // The widest page drawn: narrower ones are centred too.
            let widest = self
                .strip_visible
                .clone()
                .map(|i| self.strip_box(i).w)
                .fold(0.0, f32::max);
            let width = if widest > 0.0 { widest } else { self.stage.w };
            Extent::new(width, self.stage.h)
        } else {
            let boxes = self.view_boxes();
            Extent::new(
                boxes.iter().map(|b| b.w).sum(),
                boxes.iter().map(|b| b.h).fold(0.0, f32::max),
            )
        }
    }

    /// Where the reader is drawn.
    #[must_use]
    pub fn presentation(&self) -> Presentation {
        self.presentation
    }

    /// The docked width asked for, in logical pixels. It is drawn narrower
    /// when the window leaves less room ([`clamp_dock`]).
    #[must_use]
    pub fn dock_width(&self) -> f32 {
        self.dock_width
    }

    /// The corner the mini card rests in.
    #[must_use]
    pub fn corner(&self) -> Corner {
        self.corner
    }

    /// The mini card's width asked for, in logical pixels. It is drawn
    /// narrower when the window leaves less room ([`clamp_mini`]).
    #[must_use]
    pub fn mini_width(&self) -> f32 {
        self.mini_width
    }

    /// The mini card's size on screen: as asked, within its area.
    #[must_use]
    pub fn mini_drawn(&self) -> Extent {
        let area = self.mini_area.1;
        let width = if area.w > 0.0 {
            clamp_mini(self.mini_width, area)
        } else {
            self.mini_width
        };
        mini_card(width)
    }

    /// Gives the mini card one of its menu's sizes, and keeps it.
    pub fn set_mini_size(&mut self, size: MiniSize, cx: &mut Context<Self>) {
        self.size_menu = false;
        self.snap = None;
        #[allow(clippy::float_cmp)]
        if self.mini_width != size.width() {
            self.mini_width = size.width();
            cx.emit(ReaderEvent::LayoutChanged);
        }
        cx.notify();
    }

    /// The size of the mini card's menu it has now, if it is one of them.
    #[must_use]
    pub fn mini_size(&self) -> Option<MiniSize> {
        let drawn = self.mini_drawn().w;
        MiniSize::ALL
            .into_iter()
            .find(|s| (s.width() - drawn).abs() < 0.5)
    }

    /// Whether the mini card's size menu is open.
    #[must_use]
    pub fn size_menu_open(&self) -> bool {
        self.size_menu
    }

    /// Opens or closes the mini card's size menu.
    pub fn toggle_size_menu(&mut self, cx: &mut Context<Self>) {
        self.size_menu = !self.size_menu;
        cx.notify();
    }

    /// Whether the full reader shows its bars: always, unless immersive.
    #[must_use]
    pub fn controls_visible(&self) -> bool {
        !self.immersive || self.controls
    }

    /// Whether the full reader hides its bars and gives the page the
    /// whole of it.
    #[must_use]
    pub fn immersive(&self) -> bool {
        self.immersive
    }

    /// Hides the full reader's bars, or lays them out again around the
    /// page.
    pub fn set_immersive(&mut self, immersive: bool, cx: &mut Context<Self>) {
        if self.immersive == immersive {
            return;
        }
        self.immersive = immersive;
        self.controls = false;
        self.bars_fading = false;
        self.fade = None;
        self.idle = None;
        self.over_controls = false;
        self.clamp_scroll();
        cx.emit(ReaderEvent::LayoutChanged);
        cx.notify();
    }

    /// Hides the bars, or shows them again: the H key and the top bar's
    /// button.
    pub fn toggle_immersive(&mut self, cx: &mut Context<Self>) {
        self.set_immersive(!self.immersive, cx);
    }

    /// What is worth keeping of the reader's layout for the next session.
    #[must_use]
    pub fn layout(&self) -> Layout {
        Layout {
            fits: self.fits,
            immersive: self.immersive,
            dock_width: self.dock_width,
            mini_width: self.mini_width,
            corner: self.corner,
        }
    }

    /// Takes the layout a previous session left, without reporting it.
    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.fits = layout.fits;
        self.zoom = 1.0;
        self.immersive = layout.immersive;
        self.dock_width = clamp_dock(layout.dock_width, f32::INFINITY);
        self.mini_width = layout.mini_width.clamp(MINI_MIN, MINI_MAX);
        self.corner = layout.corner;
        self.snap = None;
        self.controls = false;
        cx.notify();
    }

    /// Files the book left out, as its source reports them.
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.book.source.skipped()
    }

    /// Where the strip is.
    #[must_use]
    pub fn anchor(&self) -> Anchor {
        self.anchor
    }

    /// Progress not reported yet: the page a
    /// [`ReaderEvent::ProgressChanged`] waiting for its debounce would
    /// carry. A host that drops the view without [`Self::close`] saves
    /// this itself.
    #[must_use]
    pub fn pending_progress(&self) -> Option<u32> {
        self.pending_progress.filter(|p| self.reported != Some(*p))
    }

    /// Asks for a docked width, as a resize would: a host that opens the
    /// next chapter in a new view keeps the width the user chose.
    pub fn set_dock_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.dock_width = clamp_dock(width, f32::INFINITY);
        cx.notify();
    }

    /// The direction pages turn in.
    #[must_use]
    pub fn direction(&self) -> Direction {
        self.direction
    }

    /// Sets the direction for a book that does not say its own: the
    /// user's default. A book's own direction always wins.
    pub fn set_default_direction(&mut self, direction: Direction, cx: &mut Context<Self>) {
        if self.book.source.direction().is_none() {
            self.direction = direction;
            cx.notify();
        }
    }

    /// Puts the mini card in `corner`, without the snap animation.
    pub fn set_corner(&mut self, corner: Corner, cx: &mut Context<Self>) {
        self.corner = corner;
        self.snap = None;
        cx.notify();
    }

    /// Sets the largest image side the GPU takes, for a host that knows
    /// the device's limit. Pages decoded later follow it.
    pub fn set_texture_limit(&mut self, limit: u32) {
        self.texture_limit = limit.max(1);
    }

    /// The mode pages are stepped through: the docked and mini readers show
    /// one page at a time whatever the mode.
    fn paging(&self) -> Mode {
        if self.presentation == Presentation::Full {
            self.mode
        } else {
            Mode::Single
        }
    }

    /// Whether page `index` is known to be a double page.
    fn wide(&self, index: usize) -> bool {
        self.sizes.get(&index).is_some_and(|s| s.w > s.h)
    }

    /// The view that holds `page` in the current paging.
    fn view_of(&self, page: usize) -> Range<usize> {
        view_at(self.paging(), page, self.count(), &|i| self.wide(i))
    }

    /// Changes the layout mode, keeping the current page in view.
    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.zoom = 1.0;
        self.page = self.view_of(self.page).start;
        self.page_scroll = 0.0;
        self.pan_x = 0.0;
        self.anchor = Anchor::top_of(self.page);
        self.lag = None;
        self.prefetch(cx);
        cx.notify();
    }

    /// Changes how pages are scaled in the mode they are stepped through
    /// now, back at the fit.
    pub fn set_fit(&mut self, fit: Fit, cx: &mut Context<Self>) {
        self.fits[mode_index(self.paging())] = fit;
        self.zoom = 1.0;
        self.page_scroll = 0.0;
        self.pan_x = 0.0;
        self.lag = None;
        self.clamp_scroll();
        self.prefetch(cx);
        cx.notify();
    }

    /// Takes a fit for every mode, as a new default in the settings
    /// gives, without reporting it; the current mode goes back to its fit.
    pub fn set_fits(&mut self, fits: [Fit; 3], cx: &mut Context<Self>) {
        if self.fits == fits {
            return;
        }
        let current = fits[mode_index(self.paging())];
        self.fits = fits;
        self.set_fit(current, cx);
    }

    /// A fit picked from the menu: applied, and kept for the mode.
    pub fn pick_fit(&mut self, fit: Fit, cx: &mut Context<Self>) {
        self.set_fit(fit, cx);
        cx.emit(ReaderEvent::LayoutChanged);
    }

    /// Moves the reader to another presentation and tells the host with
    /// [`ReaderEvent::Dock`], [`ReaderEvent::Mini`] or [`ReaderEvent::Expand`].
    pub fn set_presentation(&mut self, presentation: Presentation, cx: &mut Context<Self>) {
        if self.presentation == presentation {
            return;
        }
        self.presentation = presentation;
        self.presentation_serial += 1;
        self.fit_menu = false;
        self.size_menu = false;
        self.drag = None;
        self.resizing = None;
        self.mini_resize = None;
        self.snap = None;
        self.pan = None;
        self.page = self.view_of(self.page).start;
        if self.paging() == Mode::Webtoon && self.anchor.page != self.page {
            // The page changed while docked or mini: the strip follows.
            self.anchor = Anchor::top_of(self.page);
        }
        self.lag = None;
        self.controls = false;
        self.bars_fading = false;
        self.idle = None;
        cx.emit(match presentation {
            Presentation::Full => ReaderEvent::Expand,
            Presentation::Docked => ReaderEvent::Dock,
            Presentation::Mini => ReaderEvent::Mini,
        });
        cx.notify();
    }

    /// Shows the view that holds `page`.
    pub fn go_to(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.count() == 0 {
            return;
        }
        let page = self.view_of(page).start;
        if self.paging() == Mode::Webtoon {
            self.anchor = Anchor::top_of(page);
            self.lag = None;
        }
        if page == self.page {
            self.prefetch(cx);
            cx.notify();
            return;
        }
        let forward = page > self.page;
        self.turn = (if forward { 1 } else { -1 }, self.turn.1 + 1);
        self.page = page;
        // A new page opens at its fit and its start; the strip keeps its
        // zoom, being one long page.
        if self.paging() != Mode::Webtoon {
            self.zoom = 1.0;
        }
        self.page_scroll = 0.0;
        self.pan_x = 0.0;
        self.page_changed(cx);
    }

    /// The next page or spread.
    pub fn next(&mut self, cx: &mut Context<Self>) {
        let next = next_view(self.paging(), self.page, self.count(), &|i| self.wide(i));
        if let Some(page) = next {
            self.go_to(page, cx);
        }
    }

    /// The previous page or spread.
    pub fn previous(&mut self, cx: &mut Context<Self>) {
        let previous = previous_view(self.paging(), self.page, self.count(), &|i| self.wide(i));
        if let Some(page) = previous {
            self.go_to(page, cx);
        }
    }

    /// `PageDown` and `PageUp`: a screen along the strip, a view elsewhere.
    fn page_key(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.paging() == Mode::Webtoon && self.stage.h > 0.0 {
            let by = self.stage.h * STRIP_PAGE;
            let smooth = !cx.reduce_motion() && Self::motion(cx).wheel;
            self.scroll_strip(if forward { by } else { -by }, smooth, cx);
        } else if forward {
            self.next(cx);
        } else {
            self.previous(cx);
        }
    }

    /// The left or right arrow: pans a view wider than the stage until its
    /// edge, then turns.
    fn arrow(&mut self, left: bool, cx: &mut Context<Self>) {
        let overflow = self.overflow_x();
        if overflow > 0.5 {
            let at = self.pan_left();
            let room = if left { at > 0.5 } else { at < overflow - 0.5 };
            if room {
                let step = (self.stage.w * ARROW_PAN).max(1.0);
                self.set_pan_left(if left { at - step } else { at + step });
                cx.notify();
                return;
            }
        }
        self.turn_towards(left, cx);
    }

    /// The up or down arrow: pans a page taller than the stage, or scrolls
    /// the strip.
    fn arrow_vertical(&mut self, down: bool, cx: &mut Context<Self>) {
        let step = (self.stage.h * ARROW_PAN).max(1.0);
        if self.paging() == Mode::Webtoon {
            self.scroll_strip(if down { step } else { -step }, false, cx);
            return;
        }
        let overflow = self.page_overflow().max(0.0);
        let to = (self.page_scroll + if down { step } else { -step }).clamp(0.0, overflow);
        #[allow(clippy::float_cmp)]
        if to != self.page_scroll {
            self.page_scroll = to;
            cx.notify();
        }
    }

    /// A turn towards the left or the right, following the book's direction.
    fn turn_towards(&mut self, left: bool, cx: &mut Context<Self>) {
        let rtl = self.direction == Direction::RightToLeft;
        if left == rtl {
            self.next(cx);
        } else {
            self.previous(cx);
        }
    }

    /// Reports progress now and asks the host to close the reader.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.flush_progress(cx);
        cx.emit(ReaderEvent::Close);
    }

    /// Bookkeeping after the current page changed, however it did.
    fn page_changed(&mut self, cx: &mut Context<Self>) {
        let view = self.visible();
        // Zero-based index of the last page shown; books stay far below
        // u32::MAX pages (BookLimits::max_entries).
        let shown = u32::try_from(view.end.saturating_sub(1)).unwrap_or(u32::MAX);
        self.pending_progress = Some(shown);
        self.progress = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PROGRESS_DEBOUNCE).await;
            let _ = this.update(cx, Self::flush_progress);
        }));
        self.check_finished(cx);
        self.prefetch(cx);
        cx.notify();
    }

    /// Reports the chapter finished the first time its last page shows:
    /// the last view is current, or the strip's end is on screen.
    fn check_finished(&mut self, cx: &mut Context<Self>) {
        let count = self.count();
        if count == 0 || self.finished {
            return;
        }
        if self.visible().end == count || self.strip_at_end() {
            self.finished = true;
            cx.emit(ReaderEvent::ChapterFinished {
                chapter: self.book.chapter,
            });
        }
    }

    /// Whether the strip, laid out on a measured stage, shows its end.
    fn strip_at_end(&self) -> bool {
        if self.paging() != Mode::Webtoon {
            return false;
        }
        let strip = self.strip_layout();
        !strip.is_empty() && strip.at_end(strip.offset_of(self.anchor, self.stage.h), self.stage.h)
    }

    /// Runs [`Self::check_finished`] after the current update: layout
    /// changes found while rendering call this.
    /// Only while the stage keeps its first measured size: after a resize,
    /// only input finishes the chapter, so that narrowing the window until
    /// the whole strip fits does not.
    fn check_finished_later(&self, cx: &mut Context<Self>) {
        if self.finished || self.paging() != Mode::Webtoon || self.first_stage != Some(self.stage) {
            return;
        }
        let entity = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = entity.update(cx, Self::check_finished);
        });
    }

    fn flush_progress(&mut self, cx: &mut Context<Self>) {
        self.progress = None;
        if let Some(page) = self.pending_progress.take()
            && self.reported != Some(page)
        {
            self.reported = Some(page);
            cx.emit(ReaderEvent::ProgressChanged {
                chapter: self.book.chapter,
                page,
            });
        }
    }

    /// Shows the bar at `edge` over the page of the immersive reader.
    fn reveal(&mut self, edge: Edge, cx: &mut Context<Self>) {
        self.idle = None;
        if self.controls && self.revealed == edge {
            return;
        }
        self.revealed = edge;
        self.controls = true;
        self.bars_serial += 1;
        self.bars_fading = false;
        self.fade = None;
        cx.notify();
    }

    /// Hides the immersive reader's bar once the pointer has stayed away
    /// from it for [`REVEAL_LINGER`].
    fn conceal_later(&mut self, cx: &mut Context<Self>) {
        if !self.immersive || !self.controls || self.idle.is_some() {
            return;
        }
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REVEAL_LINGER).await;
            let _ = this.update(cx, |this, cx| {
                this.idle = None;
                if this.controls && !this.over_controls && !this.fit_menu {
                    this.hide_controls(cx);
                }
            });
        }));
    }

    /// The pointer moved to `y`, in window coordinates, over the full
    /// reader: near an edge of the immersive reader, its bar shows.
    fn pointer_over(&mut self, y: f32, cx: &mut Context<Self>) {
        if !self.immersive || self.stage.h <= 0.0 {
            return;
        }
        let y = y - self.stage_origin.1;
        if y <= REVEAL_EDGE {
            self.reveal(Edge::Top, cx);
        } else if y >= self.stage.h - REVEAL_EDGE {
            self.reveal(Edge::Bottom, cx);
        } else if !self.over_controls {
            self.conceal_later(cx);
        }
    }

    /// Hides the immersive reader's bar: it fades out, then is no longer
    /// drawn.
    fn hide_controls(&mut self, cx: &mut Context<Self>) {
        self.controls = false;
        self.bars_serial += 1;
        self.bars_fading = !cx.reduce_motion();
        if self.bars_fading {
            self.fade = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(BARS_FADE).await;
                let _ = this.update(cx, |this, cx| {
                    this.bars_fading = false;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Whether the bars are drawn: laid out around the page, or while
    /// immersive shown over it or fading out.
    #[must_use]
    pub fn bars_drawn(&self) -> bool {
        !self.immersive || self.controls || self.bars_fading
    }

    /// Whether the page-fit menu is open.
    #[must_use]
    pub fn fit_menu_open(&self) -> bool {
        self.fit_menu
    }

    /// For each frame that drew the mini card, whether it was placed in a
    /// measured area.
    #[cfg(test)]
    pub(crate) fn cards_drawn(&self) -> &[bool] {
        &self.cards_drawn
    }

    /// Whether the mini card's buttons show without the pointer: while
    /// one of them has focus, so the keyboard never lands on a hidden one.
    #[must_use]
    pub fn mini_controls_shown(&self, window: &gpui::Window, cx: &App) -> bool {
        self.mini_controls.contains_focused(window, cx)
    }

    /// Opens or closes the page-fit menu.
    pub fn toggle_fit_menu(&mut self, cx: &mut Context<Self>) {
        self.fit_menu = !self.fit_menu;
        if !self.fit_menu {
            self.conceal_later(cx);
        }
        cx.notify();
    }

    /// The image cache key of page `index`.
    fn cache_key(&self, index: usize) -> SharedString {
        format!("reader:{}:{index}", self.book.key).into()
    }

    /// Reads the pages around the current view and hands them to the image
    /// cache, and lets go of pages far from it.
    fn prefetch(&mut self, cx: &mut Context<Self>) {
        let count = self.count();
        if count == 0 {
            return;
        }
        let view = self.visible();
        let wide = |i| self.wide(i);
        let strip = self.strip_layout();
        let (behind, ahead) = if self.paging() == Mode::Webtoon && !strip.is_empty() {
            // Measured in screens, not pages: two screens either way, so
            // that a screen's jump finds its pages decoded.
            let screen = self.stage.h;
            let offset = strip.offset_of(self.anchor, screen);
            let near = strip.visible((offset - 2.0 * screen).max(0.0), 5.0 * screen);
            // What the next frame draws, held from now on so that it is
            // taken from the cache before that frame.
            let drawn = strip.visible((offset - screen / 2.0).max(0.0), 2.0 * screen);
            self.strip_visible = if self.strip_visible.is_empty() {
                drawn
            } else {
                self.strip_visible.start.min(drawn.start)..self.strip_visible.end.max(drawn.end)
            };
            (near.start, near.end)
        } else if self.paging() == Mode::Webtoon {
            (view.start.saturating_sub(1), (view.end + 3).min(count))
        } else {
            let paging = self.paging();
            let ahead = next_view(paging, self.page, count, &wide)
                .map_or(view.end, |next| view_at(paging, next, count, &wide).end);
            let behind = previous_view(paging, self.page, count, &wide).unwrap_or(view.start);
            (behind, ahead)
        };
        // Nearest first: the cache decodes the newest request first.
        let mut wanted: Vec<usize> = (behind..ahead).collect();
        wanted.sort_by_key(|i| (i.abs_diff(self.page), *i));
        for index in wanted.into_iter().rev() {
            self.ensure(index, cx);
        }
        let keep = self.keep(behind..ahead);
        // A PDF drops renders it has not started for pages left behind.
        self.book.source.want(keep.clone());
        self.slots
            .retain(|index, slot| keep.contains(index) || matches!(slot, Slot::Failed(_)));
        self.waiting.retain(|i| keep.contains(i));
        self.release_unheld(cx);
    }

    /// The pages this reader holds decoded pixels for: the ones drawn now.
    /// Every other page lives only in the image cache, within its budget.
    fn held(&self) -> Range<usize> {
        let view = self.visible();
        if self.paging() == Mode::Webtoon && !self.strip_visible.is_empty() {
            view.start.min(self.strip_visible.start)..view.end.max(self.strip_visible.end)
        } else {
            view
        }
    }

    /// Runs [`Self::prefetch`] after the current update, once however
    /// often it is asked for: page sizes found while rendering ask.
    fn prefetch_later(&mut self, cx: &mut Context<Self>) {
        if self.prefetch_queued {
            return;
        }
        self.prefetch_queued = true;
        let entity = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = entity.update(cx, |this, cx| {
                this.prefetch_queued = false;
                this.prefetch(cx);
            });
        });
    }

    /// Records a stage measurement. The first one checks whether the
    /// chapter is already finished; later ones, resizes, do not.
    fn stage_measured(&mut self, origin: (f32, f32), size: Extent, cx: &mut Context<Self>) {
        self.stage_origin = origin;
        self.stage = size;
        if size.w > 0.0 && size.h > 0.0 {
            // The zoom is on top of the fit, which grows and shrinks with
            // the stage: kept within the zoom's limits of the page's pixels.
            let (low, high) = self.zoom_range();
            self.zoom = self.zoom.clamp(low, high);
        }
        self.clamp_scroll();
        self.prefetch(cx);
        if self.first_stage.is_none() && size.w > 0.0 && size.h > 0.0 {
            self.first_stage = Some(size);
            self.check_finished(cx);
        }
    }

    /// Lets go of decoded pages and tiles that are no longer drawn.
    fn release_unheld(&mut self, cx: &mut Context<Self>) {
        let held = self.held();
        self.decoded.retain(|index, _| held.contains(index));
        let unsharp: Vec<usize> = self
            .sharp
            .keys()
            .copied()
            .filter(|i| !held.contains(i))
            .collect();
        for index in unsharp {
            self.drop_sharp(index, cx);
        }
        self.sharp_failed.retain(|index| held.contains(index));
        let dropped: Vec<usize> = self
            .tiles
            .keys()
            .copied()
            .filter(|i| !held.contains(i))
            .collect();
        for index in dropped {
            if let Some(Tiles::Ready(image)) = self.tiles.remove(&index) {
                for tile in image.tiles {
                    cx.drop_image(tile, None);
                }
            }
        }
    }

    /// The pages kept read: around the current view, what the strip
    /// shows, and `wanted`.
    fn keep(&self, wanted: Range<usize>) -> Range<usize> {
        let view = self.visible();
        let start = self
            .page
            .saturating_sub(KEEP_BEHIND)
            .min(self.strip_visible.start)
            .min(wanted.start);
        let end = (view.end + KEEP_AHEAD)
            .max(self.strip_visible.end)
            .max(wanted.end);
        start..end
    }

    /// Starts reading page `index` unless it is read or being read, and
    /// asks the cache for it if its bytes are here.
    fn ensure(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.decoded.contains_key(&index) || self.tiles.contains_key(&index) {
            return;
        }
        match self.slots.get(&index) {
            Some(Slot::Reading(_) | Slot::Failed(_)) => {}
            Some(Slot::Bytes(_)) => {
                if self.poll(index, cx) {
                    cx.notify();
                }
            }
            None => {
                let source = Arc::clone(&self.book.source);
                let task = cx.spawn(async move |this, cx| {
                    let read = cx
                        .background_executor()
                        .spawn(async move { source.read_page(index) })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match read {
                            Ok(bytes) => {
                                this.slots.insert(index, Slot::Bytes(bytes.into()));
                                this.ensure(index, cx);
                            }
                            Err(err) => {
                                tracing::debug!("page {index} could not be read: {err}");
                                this.slots
                                    .insert(index, Slot::Failed(PageError::from(&err)));
                            }
                        }
                        cx.notify();
                    });
                });
                self.slots.insert(index, Slot::Reading(task));
            }
        }
    }

    /// Asks the cache for page `index`, whose bytes are here. Returns
    /// whether it is done: decoded, or failed.
    fn poll(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(Slot::Bytes(bytes)) = self.slots.get(&index) else {
            return false;
        };
        let bytes = Arc::clone(bytes);
        let key = self.cache_key(index);
        let state = self.images.update(cx, |cache, cx| {
            cache.request(key, || ImageInput::Bytes(bytes), cx)
        });
        match state {
            ImageState::Loading => {
                self.waiting.insert(index);
                false
            }
            ImageState::Ready(image) => {
                self.waiting.remove(&index);
                // Its size is known now: spreads and the strip lay out with
                // it. Pages not drawn stay in the cache only.
                self.record_size(index, pages::size_of(&image), cx);
                if self.held().contains(&index) {
                    self.decoded.insert(index, image);
                    true
                } else {
                    false
                }
            }
            ImageState::Failed(err) => {
                self.waiting.remove(&index);
                self.slots
                    .insert(index, Slot::Failed(PageError::from(&err)));
                true
            }
        }
    }

    /// The image cache changed: redraws only if one of the pages it was
    /// decoding for this reader arrived.
    fn images_changed(&mut self, _: Entity<ImageCache>, cx: &mut Context<Self>) {
        let waiting: Vec<usize> = self.waiting.iter().copied().collect();
        let mut arrived = false;
        for index in waiting {
            arrived |= self.poll(index, cx);
        }
        if arrived {
            cx.notify();
        }
        self.sharp_changed(cx);
    }

    /// What there is to draw for page `index`, starting its load if needed.
    pub fn page_state(&mut self, index: usize, cx: &mut Context<Self>) -> PageState {
        let state = self.lookup(index, cx);
        if matches!(state, PageState::Loading) {
            self.ensure(index, cx);
            return self.lookup(index, cx);
        }
        state
    }

    /// What there is to draw for page `index` while rendering: it never
    /// touches the image cache, and pages still to load are noted in
    /// [`Self::missing`] for after the frame.
    fn drawn(&mut self, index: usize, cx: &mut Context<Self>) -> PageState {
        let state = self.lookup(index, cx);
        if matches!(state, PageState::Loading) {
            self.missing.push(index);
        }
        state
    }

    /// Loads the pages the last frame missed.
    fn load_missing(&mut self, cx: &mut Context<Self>) {
        if self.missing.is_empty() {
            return;
        }
        let entity = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = entity.update(cx, |this, cx| {
                for index in std::mem::take(&mut this.missing) {
                    this.ensure(index, cx);
                }
            });
        });
    }

    /// What this reader holds for page `index`.
    fn lookup(&mut self, index: usize, cx: &mut Context<Self>) -> PageState {
        if index >= self.count() {
            return PageState::Failed(PageError::Missing);
        }
        match self.tiles.get(&index) {
            Some(Tiles::Ready(image)) => return PageState::Ready(image.clone()),
            Some(Tiles::Cutting(_)) => return PageState::Loading,
            None => {}
        }
        if let Some(image) = self.decoded.get(&index).cloned() {
            let size = pages::size_of(&image);
            self.record_size(index, size, cx);
            #[allow(clippy::cast_precision_loss)]
            let limit = self.texture_limit as f32;
            return if size.w > limit {
                PageState::Failed(PageError::TooLarge)
            } else if size.h > limit {
                self.decoded.remove(&index);
                self.cut(index, image, cx);
                PageState::Loading
            } else if let Some(sharp) = self.sharp_image(index) {
                // Laid out at the base's size, drawn from more pixels.
                let size = pages::size_of(&sharp);
                PageState::Ready(PageImage {
                    tiles: vec![sharp],
                    size,
                })
            } else {
                PageState::Ready(PageImage {
                    tiles: vec![image],
                    size,
                })
            };
        }
        match self.slots.get(&index) {
            Some(Slot::Failed(err)) => PageState::Failed(*err),
            _ => PageState::Loading,
        }
    }

    /// Cuts a page taller than the texture limit into tiles, then lets the
    /// cache drop the whole image.
    fn cut(&mut self, index: usize, image: Arc<gpui::RenderImage>, cx: &mut Context<Self>) {
        let limit = self.texture_limit;
        let size = pages::size_of(&image);
        let task = cx.spawn(async move |this, cx| {
            let tiles = cx
                .background_executor()
                .spawn(async move { pages::cut(&image, limit) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let tiles = tiles.into_iter().map(Arc::new).collect();
                this.tiles
                    .insert(index, Tiles::Ready(PageImage { tiles, size }));
                let key = this.cache_key(index);
                this.images.update(cx, |cache, cx| cache.forget(&key, cx));
                cx.notify();
            });
        });
        self.tiles.insert(index, Tiles::Cutting(task));
    }

    fn record_size(&mut self, index: usize, size: Extent, cx: &mut Context<Self>) {
        if self.sizes.insert(index, size) != Some(size) {
            self.clamp_scroll();
            self.check_finished_later(cx);
            if self.paging() == Mode::Webtoon {
                // The strip's screens hold more or fewer pages now.
                self.prefetch_later(cx);
            }
            cx.notify();
        }
    }

    /// Forgets page `index` and reads it again.
    pub fn retry(&mut self, index: usize, cx: &mut Context<Self>) {
        self.drop_sharp(index, cx);
        self.forgive_sharp(index);
        self.slots.remove(&index);
        self.tiles.remove(&index);
        self.decoded.remove(&index);
        let key = self.cache_key(index);
        self.images.update(cx, |cache, cx| cache.forget(&key, cx));
        self.ensure(index, cx);
        cx.notify();
    }

    /// The size page `index` is known to have.
    fn size_of(&self, index: usize) -> Extent {
        self.sizes.get(&index).copied().unwrap_or(UNKNOWN_PAGE)
    }

    fn motion(cx: &App) -> ScrollMotion {
        cx.try_global::<ScrollMotion>().copied().unwrap_or_default()
    }

    /// Wheel input. `dx` and `dy` are in GPUI's sign: negative moves right
    /// and down the book.
    /// Wheel input with Ctrl held, at the window point `at`: zooms. `dy`
    /// is in GPUI's sign: positive is up, zooming in.
    fn wheel_zoom(&mut self, dy: f32, notch: bool, at: (f32, f32), cx: &mut Context<Self>) {
        if dy == 0.0 {
            return;
        }
        let factor = if notch {
            if dy > 0.0 { 1.25 } else { 0.8 }
        } else {
            (dy / 300.0).exp()
        };
        self.zoom_by(factor, Some(at), cx);
    }

    fn wheel(&mut self, dx: f32, dy: f32, notch: bool, cx: &mut Context<Self>) {
        if dx != 0.0 && self.overflow_x() > 0.0 {
            self.set_pan_left(self.pan_left() - dx);
            cx.notify();
        }
        if dy == 0.0 {
            return;
        }
        if self.paging() == Mode::Webtoon {
            let smooth = notch && !cx.reduce_motion() && Self::motion(cx).wheel;
            self.scroll_strip(-dy, smooth, cx);
            return;
        }
        let overflow = self.page_overflow();
        if overflow > 0.0 {
            let down = dy < 0.0;
            let room = if down {
                self.page_scroll < overflow
            } else {
                self.page_scroll > 0.0
            };
            if room {
                self.page_scroll = (self.page_scroll - dy).clamp(0.0, overflow);
                self.wheel = WheelTurns::default();
                cx.notify();
                return;
            }
        }
        match self.wheel.push(dy, notch) {
            Some(true) => self.next(cx),
            Some(false) => self.previous(cx),
            None => {}
        }
    }

    /// The boxes the current view's pages are laid out in, in reading
    /// order.
    fn view_boxes(&self) -> Vec<Extent> {
        let sizes: Vec<Extent> = self.visible().map(|i| self.size_of(i)).collect();
        spread_boxes(self.paged_fit(), self.stage, &sizes)
            .into_iter()
            .map(|b| Extent::new(b.w * self.zoom, b.h * self.zoom))
            .collect()
    }

    /// How the paged view is scaled: the mini card shows the whole page;
    /// the full and docked readers use the fit chosen for the mode.
    fn paged_fit(&self) -> Fit {
        if self.presentation == Presentation::Mini {
            Fit::Page
        } else {
            self.fit()
        }
    }

    /// How far the view is panned from the stage's left edge: the stored
    /// pan counts from the edge reading starts at.
    #[must_use]
    pub fn pan_left(&self) -> f32 {
        let overflow = self.overflow_x().max(0.0);
        let pan = self.pan_x.clamp(0.0, overflow);
        if self.rtl() { overflow - pan } else { pan }
    }

    /// Pans the view to `left` pixels from the stage's left edge, within
    /// what it overflows by.
    fn set_pan_left(&mut self, left: f32) {
        let overflow = self.overflow_x().max(0.0);
        let left = left.clamp(0.0, overflow);
        self.pan_x = if self.rtl() { overflow - left } else { left };
    }

    fn rtl(&self) -> bool {
        self.direction == Direction::RightToLeft
    }

    /// How much taller than the stage the current view is.
    fn page_overflow(&self) -> f32 {
        if self.paging() == Mode::Webtoon {
            return 0.0;
        }
        self.view_boxes().iter().map(|b| b.h).fold(0.0, f32::max) - self.stage.h
    }

    /// How much wider than the stage the widest thing on it is.
    pub(crate) fn overflow_x(&self) -> f32 {
        let width = if self.paging() == Mode::Webtoon {
            self.strip_visible
                .clone()
                .map(|i| self.strip_box(i).w)
                .fold(0.0, f32::max)
        } else {
            self.view_boxes().iter().map(|b| b.w).sum()
        };
        width - self.stage.w
    }

    /// Keeps the page scroll and pan within what the page now allows.
    fn clamp_scroll(&mut self) {
        self.page_scroll = self.page_scroll.clamp(0.0, self.page_overflow().max(0.0));
        self.pan_x = self.pan_x.clamp(0.0, self.overflow_x().max(0.0));
    }

    /// How the strip scales pages: as wide as the stage, or at their size.
    fn strip_fit(&self) -> Fit {
        if self.fits[mode_index(Mode::Webtoon)] == Fit::Original {
            Fit::Original
        } else {
            Fit::Width
        }
    }

    /// The strip laid out on the current stage; empty until the stage has
    /// a size, so nothing is drawn or read from a layout of zeros.
    fn strip_layout(&self) -> Strip {
        if self.stage.w <= 0.0 || self.stage.h <= 0.0 {
            return Strip::default();
        }
        Strip::new((0..self.count()).map(|i| self.strip_box(i).h))
    }

    /// The box page `index` is drawn in on the strip, zoomed.
    fn strip_box(&self, index: usize) -> Extent {
        let fitted = page_box(self.strip_fit(), self.stage, 1, self.size_of(index));
        Extent::new(fitted.w * self.zoom, fitted.h * self.zoom)
    }

    /// How far the shown strip trails the real offset at `now`.
    fn lag_at(&self, now: Instant) -> f32 {
        let Some((lag, start)) = self.lag else {
            return 0.0;
        };
        let settle = Self::motion_settle();
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= settle {
            return 0.0;
        }
        let s = elapsed.as_secs_f32() / settle.as_secs_f32();
        let inv = 1.0 - s;
        lag * inv * inv * inv
    }

    fn motion_settle() -> Duration {
        crate::scroll::easing::DEFAULT_SETTLE
    }

    /// Moves the strip `by` pixels down (negative: up), eased or at once.
    fn scroll_strip(&mut self, by: f32, smooth: bool, cx: &mut Context<Self>) {
        let strip = self.strip_layout();
        let view = self.stage.h;
        let now = cx.background_executor().now();
        let old = strip.offset_of(self.anchor, view);
        let shown = old + self.lag_at(now);
        let new = (old + by).clamp(0.0, strip.max_offset(view));
        #[allow(clippy::float_cmp)]
        if new == old {
            // Input at the end: a strip resized to fit is finished now.
            self.check_finished(cx);
            return;
        }
        self.anchor = strip.anchor_at(new);
        self.lag = smooth.then_some((shown - new, now));
        let page = if strip.at_end(new, view) {
            self.count().saturating_sub(1)
        } else {
            self.anchor.page
        };
        if page == self.page {
            self.prefetch(cx);
            cx.notify();
        } else {
            self.page = page;
            self.page_changed(cx);
        }
    }

    /// Bookkeeping after the strip's anchor moved other than by a scroll.
    fn strip_moved(&mut self, cx: &mut Context<Self>) {
        let strip = self.strip_layout();
        let view = self.stage.h;
        let offset = strip.offset_of(self.anchor, view);
        let page = if !strip.is_empty() && strip.at_end(offset, view) {
            self.count().saturating_sub(1)
        } else {
            self.anchor.page
        };
        if page != self.page && page < self.count() {
            self.page = page;
            self.page_changed(cx);
        }
    }

    /// Resizes the dock by `by` pixels from the width drawn, within its
    /// range: the dock handle's arrow keys. The width is kept once the
    /// key is let go ([`Self::keep_dock`]), or [`DOCK_KEY_SETTLE`] after
    /// the last key, not on every repeat of a held one.
    fn resize_dock_by(&mut self, by: f32, cx: &mut Context<Self>) {
        let drawn = clamp_dock(self.dock_width, self.window_width);
        let width = clamp_dock(drawn + by, self.window_width);
        #[allow(clippy::float_cmp)]
        if width != self.dock_width {
            self.dock_width = width;
            self.dock_unsaved = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DOCK_KEY_SETTLE).await;
                let _ = this.update(cx, Self::keep_dock);
            }));
            cx.notify();
        }
    }

    /// Keeps a width the keyboard set, if one is waiting.
    fn keep_dock(&mut self, cx: &mut Context<Self>) {
        if self.dock_unsaved.take().is_some() {
            cx.emit(ReaderEvent::LayoutChanged);
        }
    }

    /// Puts the dock's default width back and keeps it.
    fn reset_dock(&mut self, cx: &mut Context<Self>) {
        self.dock_unsaved = None;
        self.dock_width = DOCK_DEFAULT;
        cx.emit(ReaderEvent::LayoutChanged);
        cx.notify();
    }

    /// Starts a dock resize at pointer `x`.
    fn start_resize(&mut self, x: f32) {
        let drawn = clamp_dock(self.dock_width, self.window_width);
        self.resizing = Some((x, drawn, self.dock_width));
    }

    /// Starts resizing the mini card at window position `(x, y)` by the
    /// handle that grows it along `grow`.
    fn start_mini_resize(&mut self, x: f32, y: f32, grow: (f32, f32)) {
        self.snap = None;
        self.mini_resize = Some(MiniResize {
            start: (x, y),
            width: self.mini_drawn().w,
            grow,
        });
    }

    /// Starts panning a page larger than the stage, if it is.
    fn start_pan(&mut self, x: f32, y: f32) {
        let strip = self.paging() == Mode::Webtoon;
        if self.overflow_x() > 0.0 || self.page_overflow() > 0.0 || strip {
            self.pan = Some(Pan { last: (x, y) });
        }
    }

    /// Moves the pointer during a dock resize, a card drag or a pan.
    fn pointer_moved(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if let Some((start, width, _)) = self.resizing {
            // The panel sits on the right: moving left widens it.
            self.dock_width = clamp_dock(width + start - x, self.window_width);
            cx.notify();
        }
        if let Some(resize) = self.mini_resize {
            // The card keeps its page's shape: the axis moved further
            // decides, a height turned into the width that gives it.
            let across = (x - resize.start.0) * resize.grow.0;
            let down = (y - resize.start.1) * resize.grow.1 / MINI_ASPECT;
            let by = if across.abs() >= down.abs() {
                across
            } else {
                down
            };
            self.mini_width = clamp_mini(resize.width + by, self.mini_area.1);
            cx.notify();
        }
        if let Some(pan) = self.pan.as_mut() {
            let (dx, dy) = (x - pan.last.0, y - pan.last.1);
            pan.last = (x, y);
            self.set_pan_left(self.pan_left() - dx);
            if self.paging() == Mode::Webtoon {
                self.scroll_strip(-dy, false, cx);
            } else {
                self.page_scroll =
                    (self.page_scroll - dy).clamp(0.0, self.page_overflow().max(0.0));
            }
            cx.notify();
        }
        if let Some(drag) = self.drag.as_mut() {
            if !drag.moved && (x - drag.start.0).hypot(y - drag.start.1) < DRAG_SLOP {
                return;
            }
            drag.moved = true;
            let ((ox, oy), _) = self.mini_area;
            drag.at = (x - ox - drag.grab.0, y - oy - drag.grab.1);
            cx.notify();
        }
    }

    /// Ends a dock resize, a pan or a card drag; a dragged card snaps to
    /// the nearest corner.
    fn pointer_released(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, asked)) = self.resizing.take() {
            #[allow(clippy::float_cmp)]
            if asked != self.dock_width {
                cx.emit(ReaderEvent::LayoutChanged);
            }
        }
        if let Some(resize) = self.mini_resize.take() {
            #[allow(clippy::float_cmp)]
            if resize.width != self.mini_width {
                cx.emit(ReaderEvent::LayoutChanged);
            }
        }
        self.pan = None;
        if let Some(drag) = self.drag.take()
            && drag.moved
        {
            let area = self.mini_area.1;
            let card = self.mini_drawn();
            let corner = nearest_corner(drag.at.0, drag.at.1, card, area);
            if corner != self.corner {
                self.corner = corner;
                cx.emit(ReaderEvent::LayoutChanged);
            }
            self.snap = Some((drag.at, self.snap.map_or(0, |(_, n)| n + 1)));
        }
        cx.notify();
    }

    /// Starts a press on the mini card at window position `(x, y)`.
    fn start_drag(&mut self, x: f32, y: f32) {
        let ((ox, oy), area) = self.mini_area;
        let origin = self.card_origin(area);
        self.drag = Some(Drag {
            grab: (x - ox - origin.0, y - oy - origin.1),
            start: (x, y),
            at: origin,
            moved: false,
        });
    }

    fn card_origin(&self, area: Extent) -> (f32, f32) {
        match self.drag {
            Some(drag) if drag.moved => drag.at,
            _ => corner_origin(self.corner, self.mini_drawn(), area),
        }
    }
}

/// The bars' fade, or none when the system asks for reduced motion.
#[must_use]
pub fn bars_animation(cx: &App) -> Option<Animation> {
    (!cx.reduce_motion()).then(|| Animation::new(BARS_FADE).with_easing(ease_out_quint()))
}

/// The page-turn animation, or none when the system asks for reduced
/// motion.
#[must_use]
pub fn turn_animation(cx: &App) -> Option<Animation> {
    (!cx.reduce_motion()).then(|| Animation::new(TURN_DURATION).with_easing(ease_out_quint()))
}

/// The corner-snap animation, or none when the system asks for reduced
/// motion.
#[must_use]
pub fn snap_animation(cx: &App) -> Option<Animation> {
    (!cx.reduce_motion()).then(|| Animation::new(SNAP_DURATION).with_easing(ease_out_quint()))
}
