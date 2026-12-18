// SPDX-FileCopyrightText: 2026 The Teno contributors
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

mod layout;
mod pages;
mod render;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, sync::Arc, time::Duration};

use domain::ids::ChapterId;
use gpui::{
    Animation, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    SharedString, Task, actions, ease_out_quint,
};
use reader::{Direction, PageSource};

pub use layout::{
    CORNER_MARGIN, Corner, DOCK_DEFAULT, DOCK_MAX, DOCK_MIN, Extent, Fit, Mode, Presentation,
    UNKNOWN_PAGE, WHEEL_TURN_PX, clamp_dock, contain, corner_origin, nearest_corner, next_view,
    page_box, previous_view, view_at,
};
pub use pages::{PageError, PageState};

use crate::{
    images::{ImageCache, ImageInput, ImageState},
    scroll::SmoothScrollHandle,
};
use layout::WheelTurns;
use pages::Slot;

/// The key context the reader's bindings live in.
pub const KEY_CONTEXT: &str = "ReaderView";

/// Progress is reported once page turns pause this long.
pub const PROGRESS_DEBOUNCE: Duration = Duration::from_millis(750);

/// The full reader hides its bars after the pointer rests this long.
pub const CONTROLS_IDLE: Duration = Duration::from_millis(2500);

/// How long the page-turn animation lasts.
pub const TURN_DURATION: Duration = Duration::from_millis(200);

/// How far a turning page slides, in logical pixels.
pub const TURN_SLIDE: f32 = 24.0;

/// How long the mini card takes to settle in its corner.
pub const SNAP_DURATION: Duration = Duration::from_millis(180);

/// Pages before and after the current view kept read, so a turn back is
/// instant too.
const KEEP_BEHIND: usize = 3;
const KEEP_AHEAD: usize = 5;

/// Pointer travel before a press on the mini card counts as a drag.
const DRAG_SLOP: f32 = 4.0;

actions!(
    reader_view,
    [
        /// Turn towards the left: forward in a right-to-left book.
        TurnLeft,
        /// Turn towards the right: forward in a left-to-right book.
        TurnRight,
        /// The next page or spread.
        NextPage,
        /// The previous page or spread.
        PreviousPage,
        /// The first page.
        FirstPage,
        /// The last page.
        LastPage,
        /// Close the reader.
        CloseReader,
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
    /// The last page was shown. Sent once per opened chapter.
    ChapterFinished {
        /// The chapter finished.
        chapter: ChapterId,
    },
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

/// The reader.
// The flags are independent: bars shown, pointer on a bar, chapter
// finished, strip waiting to jump.
#[allow(clippy::struct_excessive_bools)]
pub struct ReaderView {
    book: Book,
    images: Entity<ImageCache>,
    focus: FocusHandle,
    direction: Direction,

    page: usize,
    mode: Mode,
    fit: Fit,
    presentation: Presentation,

    slots: HashMap<usize, Slot>,
    /// Sizes of pages decoded so far, so the strip keeps its layout when
    /// far pages are let go.
    sizes: HashMap<usize, Extent>,

    controls: bool,
    over_controls: bool,
    idle: Option<Task<()>>,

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
    strip: SmoothScrollHandle,
    /// The strip should show `page` at the top on its next layout.
    strip_jump: bool,
    /// The stage's last laid-out size.
    stage: Extent,

    dock_width: f32,
    /// A dock resize in progress: pointer x and width when it began.
    resizing: Option<(f32, f32)>,

    corner: Corner,
    drag: Option<Drag>,
    /// The card's last laid-out area: origin and size.
    mini_area: ((f32, f32), Extent),
    /// Where the card was dropped, to ease it into its corner.
    snap: Option<((f32, f32), u64)>,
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
    pub fn new(
        book: Book,
        start: usize,
        mode: Mode,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        let direction = book.source.direction().unwrap_or(Direction::RightToLeft);
        let count = book.source.len();
        let mut this = Self {
            book,
            images,
            focus: cx.focus_handle(),
            direction,
            page: view_at(mode, start, count).start,
            mode,
            fit: Fit::default(),
            presentation: Presentation::Full,
            slots: HashMap::new(),
            sizes: HashMap::new(),
            controls: true,
            over_controls: false,
            idle: None,
            pending_progress: None,
            reported: None,
            progress: None,
            finished: false,
            turn: (0, 0),
            wheel: WheelTurns::default(),
            page_scroll: 0.0,
            strip: SmoothScrollHandle::new(),
            strip_jump: mode == Mode::Webtoon,
            stage: Extent::default(),
            dock_width: DOCK_DEFAULT,
            resizing: None,
            corner: Corner::default(),
            drag: None,
            mini_area: ((0.0, 0.0), Extent::default()),
            snap: None,
        };
        this.show_controls(cx);
        this.prefetch(cx);
        this
    }

    /// The book being read.
    #[must_use]
    pub fn book(&self) -> &Book {
        &self.book
    }

    /// The current page: the first one of the view.
    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    /// The pages on screen, in reading order.
    #[must_use]
    pub fn visible(&self) -> std::ops::Range<usize> {
        view_at(self.paging(), self.page, self.count())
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

    /// How pages are scaled.
    #[must_use]
    pub fn fit(&self) -> Fit {
        self.fit
    }

    /// Where the reader is drawn.
    #[must_use]
    pub fn presentation(&self) -> Presentation {
        self.presentation
    }

    /// The docked width, in logical pixels.
    #[must_use]
    pub fn dock_width(&self) -> f32 {
        self.dock_width
    }

    /// The corner the mini card rests in.
    #[must_use]
    pub fn corner(&self) -> Corner {
        self.corner
    }

    /// Whether the full reader shows its bars.
    #[must_use]
    pub fn controls_visible(&self) -> bool {
        self.controls
    }

    /// Files the book left out, as its source reports them.
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.book.source.skipped()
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

    /// Changes the layout mode, keeping the current page in view.
    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.page = view_at(self.paging(), self.page, self.count()).start;
        self.page_scroll = 0.0;
        self.strip_jump = mode == Mode::Webtoon;
        self.prefetch(cx);
        cx.notify();
    }

    /// Changes how pages are scaled.
    pub fn set_fit(&mut self, fit: Fit, cx: &mut Context<Self>) {
        self.fit = fit;
        self.page_scroll = 0.0;
        cx.notify();
    }

    /// Moves the reader to another presentation and tells the host with
    /// [`ReaderEvent::Dock`], [`ReaderEvent::Mini`] or [`ReaderEvent::Expand`].
    pub fn set_presentation(&mut self, presentation: Presentation, cx: &mut Context<Self>) {
        if self.presentation == presentation {
            return;
        }
        self.presentation = presentation;
        self.drag = None;
        self.resizing = None;
        self.snap = None;
        self.page = view_at(self.paging(), self.page, self.count()).start;
        self.strip_jump = self.paging() == Mode::Webtoon;
        self.show_controls(cx);
        cx.emit(match presentation {
            Presentation::Full => ReaderEvent::Expand,
            Presentation::Docked => ReaderEvent::Dock,
            Presentation::Mini => ReaderEvent::Mini,
        });
        cx.notify();
    }

    /// Shows the view that holds `page`.
    pub fn go_to(&mut self, page: usize, cx: &mut Context<Self>) {
        let count = self.count();
        let page = view_at(self.paging(), page, count).start;
        if page == self.page {
            return;
        }
        let forward = page > self.page;
        self.turn = (if forward { 1 } else { -1 }, self.turn.1 + 1);
        self.page = page;
        self.page_scroll = 0.0;
        if self.paging() == Mode::Webtoon {
            self.strip_jump = true;
        }
        self.page_changed(cx);
    }

    /// The next page or spread.
    pub fn next(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = next_view(self.paging(), self.page, self.count()) {
            self.go_to(page, cx);
        }
    }

    /// The previous page or spread.
    pub fn previous(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = previous_view(self.paging(), self.page, self.count()) {
            self.go_to(page, cx);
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
        let count = self.count();
        let view = self.visible();
        // Zero-based index of the last page shown; books stay far below
        // u32::MAX pages (BookLimits::max_entries).
        let shown = u32::try_from(view.end.saturating_sub(1)).unwrap_or(u32::MAX);
        self.pending_progress = Some(shown);
        self.progress = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PROGRESS_DEBOUNCE).await;
            let _ = this.update(cx, Self::flush_progress);
        }));
        if view.end == count && !self.finished {
            self.finished = true;
            cx.emit(ReaderEvent::ChapterFinished {
                chapter: self.book.chapter,
            });
        }
        self.prefetch(cx);
        cx.notify();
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

    /// Shows the full reader's bars until the pointer rests.
    fn show_controls(&mut self, cx: &mut Context<Self>) {
        if !self.controls {
            self.controls = true;
            cx.notify();
        }
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROLS_IDLE).await;
            let _ = this.update(cx, |this, cx| {
                if !this.over_controls {
                    this.controls = false;
                    cx.notify();
                }
            });
        }));
    }

    /// The image cache key of page `index`.
    fn cache_key(&self, index: usize) -> SharedString {
        format!("reader:{}:{index}", self.book.key).into()
    }

    /// Reads the pages around the current view and hands them to the image
    /// cache, and lets go of pages far from it.
    fn prefetch(&mut self, cx: &mut Context<Self>) {
        let count = self.count();
        let paging = self.paging();
        let view = self.visible();
        let ahead = next_view(paging, self.page, count)
            .map_or(view.end, |next| view_at(paging, next, count).end);
        let behind = previous_view(paging, self.page, count).unwrap_or(view.start);
        let ahead = if paging == Mode::Webtoon {
            (view.end + 3).min(count)
        } else {
            ahead
        };
        // Nearest first: the cache decodes the newest request first.
        let mut wanted: Vec<usize> = (behind..ahead).collect();
        wanted.sort_by_key(|i| (i.abs_diff(self.page), *i));
        for index in wanted.into_iter().rev() {
            self.ensure(index, cx);
        }
        let keep = self.page.saturating_sub(KEEP_BEHIND)..view.end + KEEP_AHEAD;
        self.slots
            .retain(|index, slot| keep.contains(index) || matches!(slot, Slot::Failed(_)));
    }

    /// Starts reading page `index` unless it is read or being read, and
    /// asks the cache for it if its bytes are here.
    fn ensure(&mut self, index: usize, cx: &mut Context<Self>) {
        match self.slots.get(&index) {
            Some(Slot::Reading(_) | Slot::Failed(_)) => {}
            Some(Slot::Bytes(bytes)) => {
                let bytes = Arc::clone(bytes);
                let key = self.cache_key(index);
                self.images.update(cx, |cache, cx| {
                    cache.request(key, || ImageInput::Bytes(bytes), cx);
                });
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

    /// What there is to draw for page `index`, starting its load if needed.
    pub fn page_state(&mut self, index: usize, cx: &mut Context<Self>) -> PageState {
        if index >= self.count() {
            return PageState::Failed(PageError::Missing);
        }
        match self.slots.get(&index) {
            Some(Slot::Failed(err)) => PageState::Failed(*err),
            Some(Slot::Bytes(bytes)) => {
                let bytes = Arc::clone(bytes);
                let key = self.cache_key(index);
                let state = self.images.update(cx, |cache, cx| {
                    cache.request(key, || ImageInput::Bytes(bytes), cx)
                });
                match state {
                    ImageState::Loading => PageState::Loading,
                    ImageState::Ready(image) => {
                        let size = image.size(0);
                        #[allow(clippy::cast_precision_loss)]
                        self.sizes.insert(
                            index,
                            Extent::new(size.width.0 as f32, size.height.0 as f32),
                        );
                        PageState::Ready(image)
                    }
                    ImageState::Failed(err) => PageState::Failed(PageError::from(&err)),
                }
            }
            Some(Slot::Reading(_)) => PageState::Loading,
            None => {
                self.ensure(index, cx);
                PageState::Loading
            }
        }
    }

    /// Forgets page `index` and reads it again.
    pub fn retry(&mut self, index: usize, cx: &mut Context<Self>) {
        self.slots.remove(&index);
        let key = self.cache_key(index);
        self.images.update(cx, |cache, cx| cache.forget(&key, cx));
        self.ensure(index, cx);
        cx.notify();
    }

    /// The size page `index` is known to have.
    fn size_of(&self, index: usize) -> Extent {
        self.sizes.get(&index).copied().unwrap_or(UNKNOWN_PAGE)
    }

    /// Wheel input in the paged modes: scrolls a page taller than the
    /// stage, and turns the page at its ends.
    fn wheel(&mut self, delta: f32, notch: bool, cx: &mut Context<Self>) {
        let overflow = self.page_overflow();
        if overflow > 0.0 {
            let down = delta < 0.0;
            let room = if down {
                self.page_scroll < overflow
            } else {
                self.page_scroll > 0.0
            };
            if room {
                self.page_scroll = (self.page_scroll - delta).clamp(0.0, overflow);
                self.wheel = WheelTurns::default();
                cx.notify();
                return;
            }
        }
        match self.wheel.push(delta, notch) {
            Some(true) => self.next(cx),
            Some(false) => self.previous(cx),
            None => {}
        }
    }

    /// How much taller than the stage the current view is.
    fn page_overflow(&self) -> f32 {
        if self.presentation != Presentation::Full {
            return 0.0;
        }
        let view = self.visible();
        let columns = view.len();
        view.map(|i| page_box(self.fit, self.stage, columns, self.size_of(i)).h)
            .fold(0.0, f32::max)
            - self.stage.h
    }

    /// Keeps the current page in step with the strip's scroll position.
    fn sync_strip(&mut self, cx: &mut Context<Self>) {
        if self.paging() != Mode::Webtoon {
            return;
        }
        let handle = self.strip.handle();
        if handle.children_count() != self.count() {
            return;
        }
        if self.strip_jump {
            self.strip_jump = false;
            return;
        }
        let at_end = handle.offset().y.as_f32() <= -handle.max_offset().y.as_f32() + 1.0
            && handle.max_offset().y.as_f32() > 0.0;
        let page = if at_end {
            self.count() - 1
        } else {
            handle.top_item()
        };
        if page != self.page {
            self.page = page;
            self.page_changed(cx);
        }
    }

    /// Starts a dock resize at pointer `x`.
    fn start_resize(&mut self, x: f32) {
        self.resizing = Some((x, self.dock_width));
    }

    /// Moves the pointer during a dock resize or a card drag.
    fn pointer_moved(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if let Some((start, width)) = self.resizing {
            // The panel sits on the right: moving left widens it.
            self.dock_width = clamp_dock(width + start - x);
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

    /// Ends a dock resize or a card drag; a dragged card snaps to the
    /// nearest corner.
    fn pointer_released(&mut self, cx: &mut Context<Self>) {
        self.resizing = None;
        if let Some(drag) = self.drag.take()
            && drag.moved
        {
            let area = self.mini_area.1;
            let card = render::MINI_CARD;
            self.corner = nearest_corner(drag.at.0, drag.at.1, card, area);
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
            _ => corner_origin(self.corner, render::MINI_CARD, area),
        }
    }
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
