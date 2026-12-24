// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading sessions: the reader ([`crate::reader_view`]) wired to the
//! library. [`Reading`] opens a local manga where it was left, saves the
//! progress the reader reports through [`Services`], offers the next
//! chapter, and keeps the reader alive docked or mini while the app is
//! browsed (issue #18).
//!
//! The root view hosts it: it asks [`Reading::layer`] for the reader's
//! element and puts it where the presentation says, and it ends a full
//! reader when the user navigates away.
//!
//! Progress is debounced by the reader ([`crate::reader_view::PROGRESS_DEBOUNCE`])
//! and written by the sync worker, which also queues the tracker update.
//! A session that ends saves what the debounce still held; as the app
//! quits, the last page is written on the UI thread instead, as the worker
//! may not get to it.

#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use domain::{
    ids::{ChapterId, WorkId},
    progress::ChapterProgress,
    time::Timestamp,
};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Task, actions, div, px,
};
use reader::{Direction, PageSource};

use super::work::{chapter_label, read_on_tracker};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::WorkKey,
    prefs::Prefs,
    reader_view::{
        Book, Corner, DOCK_DEFAULT, Fit, Layout, MiniSize, Mode, Presentation, ReaderEvent,
        ReaderView,
    },
    services::{
        Services, library,
        model::{self, ChapterRow},
    },
    settings::{PageFit, ReadMode, ReaderLayout, ReadingMode},
    theme::Theme,
};

actions!(
    reading,
    [
        /// Close the full reader, or the docked one when nothing else on
        /// screen wants the key.
        CloseReading,
    ]
);

/// What the host hears from [`Reading`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingEvent {
    /// A chapter opened in the full reader, or the reader went back to
    /// full: it should take focus.
    Focus,
    /// The session ended, or the reader moved beside the app: focus goes
    /// back to the app until the reader is clicked.
    Release,
}

/// Where reading a work resumes: the index into `rows` and the page.
///
/// A chapter asked for opens where it was left, or from the start once
/// read. Otherwise reading resumes in the chapter touched last, or, when
/// that one was finished, in the first chapter after it read neither here
/// nor on the tracker ([`read_on_tracker`]): a chapter read again does not
/// send Continue back to its neighbour. A work never opened here starts at
/// its first chapter when the tracker counts none, and otherwise at the
/// first chapter numbered past the tracker's count, so a prologue or an
/// unnumbered extra does not hold it back.
#[must_use]
pub fn resume(
    rows: &[ChapterRow],
    tracker_progress: u32,
    asked: Option<ChapterId>,
) -> Option<(usize, usize)> {
    let start_of = |row: &ChapterRow| match row.progress {
        Some(p) if !p.completed => usize::try_from(p.page).unwrap_or(0),
        _ => 0,
    };
    if let Some(asked) = asked {
        let i = rows.iter().position(|r| r.chapter.id == asked)?;
        return Some((i, start_of(&rows[i])));
    }
    let latest = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.progress?)))
        .max_by_key(|(i, p)| (p.updated_at, *i));
    match latest {
        Some((i, p)) if !p.completed => Some((i, start_of(&rows[i]))),
        Some((i, _)) => {
            let unread = rows.iter().enumerate().skip(i + 1).find(|(_, r)| {
                !r.progress.is_some_and(|p| p.completed)
                    && !read_on_tracker(r.chapter.number, tracker_progress)
            });
            Some(unread.map_or((rows.len() - 1, 0), |(j, r)| (j, start_of(r))))
        }
        None if tracker_progress == 0 => (!rows.is_empty()).then_some((0, 0)),
        None => {
            let next = rows.iter().position(|r| {
                r.chapter
                    .number
                    .is_some_and(|n| n.floor() > tracker_progress)
            });
            Some((next.unwrap_or(rows.len().checked_sub(1)?), 0))
        }
    }
}

/// The reader's mode for a stored one.
#[must_use]
pub fn mode_of(mode: ReadingMode) -> Mode {
    match mode {
        ReadingMode::Single => Mode::Single,
        ReadingMode::Spread => Mode::Spread,
        ReadingMode::Webtoon => Mode::Webtoon,
    }
}

/// The reader's mode for the default the settings screen edits.
#[must_use]
pub fn default_mode(mode: ReadMode) -> Mode {
    match mode {
        ReadMode::Single => Mode::Single,
        ReadMode::Spread => Mode::Spread,
        ReadMode::Webtoon => Mode::Webtoon,
    }
}

/// How the reader scales pages for the default the settings screen edits.
/// The whole page in view is the reader's page-tall fit.
#[must_use]
pub fn fit_of(fit: PageFit) -> Fit {
    match fit {
        PageFit::Page => Fit::Page,
        PageFit::Height => Fit::Height,
        PageFit::Width => Fit::Width,
    }
}

/// The names the settings file gives the mini card's corners.
const CORNER_KEYS: [(Corner, &str); 4] = [
    (Corner::TopLeft, "top-left"),
    (Corner::TopRight, "top-right"),
    (Corner::BottomLeft, "bottom-left"),
    (Corner::BottomRight, "bottom-right"),
];

/// The names the settings file gives fits.
const FIT_KEYS: [(Fit, &str); 4] = [
    (Fit::Page, "page"),
    (Fit::Width, "width"),
    (Fit::Height, "height"),
    (Fit::Original, "original"),
];

/// The reader's layout as the settings file kept it, with `default` the
/// fit of modes it does not name. The strip scrolls pages as wide as the
/// stage unless they were left at their own size.
#[must_use]
pub fn layout_of(stored: &ReaderLayout, default: Fit) -> Layout {
    let fits = [Mode::Single, Mode::Spread, Mode::Webtoon].map(|mode| {
        let stored = stored
            .fits
            .get(stored_mode(mode).key())
            .and_then(|key| FIT_KEYS.iter().find(|(_, k)| k == key))
            .map(|(fit, _)| *fit);
        let fit = stored.unwrap_or(default);
        if mode == Mode::Webtoon && fit != Fit::Original {
            Fit::Width
        } else {
            fit
        }
    });
    Layout {
        fits,
        immersive: stored.immersive,
        dock_width: stored.dock_width.unwrap_or(DOCK_DEFAULT),
        mini_width: stored.mini_width.unwrap_or(MiniSize::Small.width()),
        corner: stored
            .mini_corner
            .as_deref()
            .and_then(|key| CORNER_KEYS.iter().find(|(_, k)| *k == key))
            .map_or_else(Corner::default, |(corner, _)| *corner),
    }
}

/// Writes the reader's layout into what the settings file keeps. Only
/// fits that differ from what `default` would give are written.
pub fn store_layout(layout: Layout, default: Fit, stored: &mut ReaderLayout) {
    let unset = layout_of(&ReaderLayout::default(), default);
    for mode in [Mode::Single, Mode::Spread, Mode::Webtoon] {
        let ix = crate::reader_view::mode_index(mode);
        let key = stored_mode(mode).key().to_owned();
        if layout.fits[ix] == unset.fits[ix] {
            stored.fits.remove(&key);
        } else if let Some((_, name)) = FIT_KEYS.iter().find(|(f, _)| *f == layout.fits[ix]) {
            stored.fits.insert(key, (*name).to_owned());
        }
    }
    stored.immersive = layout.immersive;
    #[allow(clippy::float_cmp)]
    let width = (layout.dock_width != DOCK_DEFAULT).then_some(layout.dock_width);
    stored.dock_width = width;
    #[allow(clippy::float_cmp)]
    let mini = (layout.mini_width != MiniSize::Small.width()).then_some(layout.mini_width);
    stored.mini_width = mini;
    stored.mini_corner = (layout.corner != Corner::default())
        .then(|| CORNER_KEYS.iter().find(|(c, _)| *c == layout.corner))
        .flatten()
        .map(|(_, key)| (*key).to_owned());
}

/// The stored mode for the reader's.
#[must_use]
pub fn stored_mode(mode: Mode) -> ReadingMode {
    match mode {
        Mode::Single => ReadingMode::Single,
        Mode::Spread => ReadingMode::Spread,
        Mode::Webtoon => ReadingMode::Webtoon,
    }
}

/// A work's chapters as read off disk, with its folder.
struct Loaded {
    rows: Vec<ChapterRow>,
    folder: Option<PathBuf>,
    title: Option<String>,
}

/// Reads a work's chapters and its folder. Blocking.
fn load(store: &storage::Store, work: WorkId) -> storage::Result<Loaded> {
    let rows = model::load_chapters(store, work)?;
    let stored = store.work(work)?;
    let folder = match &stored {
        Some(w) => store
            .folders()?
            .into_iter()
            .find(|f| f.id == w.folder)
            .map(|f| f.path),
        None => None,
    };
    Ok(Loaded {
        rows,
        folder,
        title: stored.map(|w| w.title),
    })
}

/// Opens a chapter file. Blocking.
fn open_book(folder: &Path, row: &ChapterRow) -> Result<Box<dyn PageSource>, reader::ReaderError> {
    reader::open(
        &folder.join(&row.chapter.file.path),
        reader::BookLimits::default(),
    )
}

/// One open reader and what it reads.
struct Session {
    view: Entity<ReaderView>,
    work: WorkId,
    title: SharedString,
    folder: PathBuf,
    rows: Vec<ChapterRow>,
    /// The chapter open, in `rows`.
    index: usize,
    /// The chapter was finished in this view: the next one is offered,
    /// and its progress is saved as completed. A chapter finished before
    /// stays completed through the store's sticky write, but is not
    /// finished again by opening it: that would count it as read now,
    /// for whichever account is signed in (ADR 0007).
    finished: bool,
    /// The mode last remembered for the work.
    mode: Mode,
    /// The settings' default fit the reader's fits were last read with.
    default_fit: PageFit,
    _subscriptions: [Subscription; 2],
}

impl Session {
    fn chapter(&self) -> ChapterId {
        self.rows[self.index].chapter.id
    }
}

/// The reading session, if one is open.
pub struct Reading {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    session: Option<Session>,
    /// A chapter being read off disk, and whether it opens full.
    opening: Option<(Task<()>, bool)>,
    /// The last chapter asked for could not be opened.
    failed: bool,
}

impl EventEmitter<ReadingEvent> for Reading {}

impl Reading {
    /// No session yet.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_app_quit(|this, cx| {
            this.save_now(cx);
            async {}
        })
        .detach();
        // A window closed without quitting drops the session here.
        cx.on_release(Self::save_now).detach();
        // A new default fit in Settings reaches the reader open now.
        cx.observe_global::<Prefs>(Self::prefs_changed).detach();
        Self {
            services,
            images,
            session: None,
            opening: None,
            failed: false,
        }
    }

    /// The reader, while a session is open.
    #[must_use]
    pub fn view(&self) -> Option<&Entity<ReaderView>> {
        self.session.as_ref().map(|s| &s.view)
    }

    /// Where the reader is drawn, while a session is open.
    #[must_use]
    pub fn presentation(&self, cx: &App) -> Option<Presentation> {
        self.view().map(|v| v.read(cx).presentation())
    }

    /// The chapter open, while a session is.
    #[must_use]
    pub fn chapter(&self) -> Option<ChapterId> {
        self.session.as_ref().map(Session::chapter)
    }

    /// Whether the reader covers the window, or is about to: a chapter
    /// opening full counts, so that leaving it before it arrives cancels it.
    #[must_use]
    pub fn covers(&self, cx: &App) -> bool {
        self.presentation(cx) == Some(Presentation::Full)
            || self.opening.as_ref().is_some_and(|(_, full)| *full)
    }

    /// Whether the chapter was finished here and another one follows it.
    #[must_use]
    pub fn offers_next(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.finished && s.index + 1 < s.rows.len())
    }

    /// Whether the last chapter asked for could not be opened.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Opens `chapter` of `key`, or where reading the work resumes. A work
    /// with nothing on disk has nothing to open. Asking again for what is
    /// open brings it back to the full reader.
    pub fn open(&mut self, key: WorkKey, chapter: Option<ChapterId>, cx: &mut Context<Self>) {
        let WorkKey::Local(work) = key else {
            return;
        };
        self.failed = false;
        if let Some(s) = &self.session
            && s.work == work
            && chapter.is_none_or(|c| c == s.chapter())
        {
            self.opening = None;
            let view = s.view.clone();
            if view.read(cx).presentation() == Presentation::Full {
                cx.emit(ReadingEvent::Focus);
            } else {
                // Expand comes back as an event, which asks for focus.
                view.update(cx, |v, cx| v.set_presentation(Presentation::Full, cx));
            }
            return;
        }
        let services = self.services.read(cx);
        let Some(store) = services.store().cloned() else {
            return;
        };
        let item = library::find(services.local(), services.remote(), key);
        let tracker_progress = item.as_ref().map_or(0, |i| i.progress);
        let title = item.map(|i| SharedString::from(i.title));
        let read = cx.background_executor().spawn(async move {
            let loaded = load(&store, work)?;
            let Some((index, start)) = resume(&loaded.rows, tracker_progress, chapter) else {
                return Ok(None);
            };
            let Some(folder) = loaded.folder.clone() else {
                return Ok(None);
            };
            let book = open_book(&folder, &loaded.rows[index]);
            Ok::<_, storage::Error>(Some((loaded, folder, index, start, book)))
        });
        let task = cx.spawn(async move |this, cx| {
            let opened = read.await;
            let _ = this.update(cx, |this, cx| {
                this.opening = None;
                match opened {
                    Ok(Some((loaded, folder, index, start, Ok(source)))) => {
                        let title = title
                            .or_else(|| loaded.title.clone().map(SharedString::from))
                            .unwrap_or_default();
                        this.install(
                            Install {
                                work,
                                title,
                                folder,
                                rows: loaded.rows,
                                index,
                                start,
                                source,
                            },
                            false,
                            cx,
                        );
                    }
                    Ok(Some((.., Err(e)))) => this.fail(&e, cx),
                    Ok(None) => this.fail(&"no chapter on disk", cx),
                    Err(e) => this.fail(&e, cx),
                }
            });
        });
        self.opening = Some((task, true));
    }

    /// Opens the chapter after the one open, in the same presentation.
    pub fn next_chapter(&mut self, cx: &mut Context<Self>) {
        let Some(s) = &self.session else {
            return;
        };
        let index = s.index + 1;
        let Some(row) = s.rows.get(index).cloned() else {
            return;
        };
        let (work, title, folder, rows) =
            (s.work, s.title.clone(), s.folder.clone(), s.rows.clone());
        let path = folder.clone();
        let read = cx
            .background_executor()
            .spawn(async move { open_book(&path, &row) });
        let full = s.view.read(cx).presentation() == Presentation::Full;
        let task = cx.spawn(async move |this, cx| {
            let opened = read.await;
            let _ = this.update(cx, |this, cx| {
                this.opening = None;
                match opened {
                    Ok(source) => {
                        let start = match rows[index].progress {
                            Some(p) if !p.completed => usize::try_from(p.page).unwrap_or(0),
                            _ => 0,
                        };
                        this.install(
                            Install {
                                work,
                                title,
                                folder,
                                rows,
                                index,
                                start,
                                source,
                            },
                            true,
                            cx,
                        );
                    }
                    Err(e) => this.fail(&e, cx),
                }
            });
        });
        self.opening = Some((task, full));
    }

    fn fail(&mut self, error: &dyn std::fmt::Display, cx: &mut Context<Self>) {
        tracing::warn!("cannot open the chapter: {error}");
        self.failed = true;
        cx.notify();
    }

    /// Forgets that a chapter could not be opened.
    pub fn dismiss_failure(&mut self, cx: &mut Context<Self>) {
        self.failed = false;
        cx.notify();
    }

    /// Puts a new reader on screen, ending the session before it. With
    /// `carry`, the new reader takes the old one's presentation, dock width
    /// and corner: the next chapter of the same session.
    fn install(&mut self, open: Install, carry: bool, cx: &mut Context<Self>) {
        let kept = self.view().filter(|_| carry).map(|v| {
            let v = v.read(cx);
            (v.presentation(), v.dock_width(), v.corner())
        });
        self.end_quietly(cx);
        let row = &open.rows[open.index];
        let settings = Prefs::settings(cx);
        let defaults = settings.reader;
        let layout = layout_of(&settings.reader_layout, fit_of(defaults.fit));
        let mode = settings
            .reading
            .mode(open.work)
            .map_or_else(|| default_mode(defaults.mode), mode_of);
        let book = Book {
            source: Arc::from(open.source),
            chapter: row.chapter.id,
            key: row.chapter.file.hash.to_string().into(),
            title: open.title.clone(),
            chapter_label: chapter_label(row, cx),
        };
        let images = self.images.clone();
        let view = cx.new(|cx| {
            let mut view = ReaderView::new(book, open.start, mode, images, cx);
            let direction = if defaults.rtl {
                Direction::RightToLeft
            } else {
                Direction::LeftToRight
            };
            view.set_default_direction(direction, cx);
            view.set_layout(layout, cx);
            view
        });
        // In the update that made the reader: one opened on its last page
        // reports the chapter finished right after.
        let events = cx.subscribe(&view, Self::reader_event);
        let changes = cx.observe(&view, |this, view, cx| this.reader_changed(&view, cx));
        if let Some((presentation, width, corner)) = kept {
            view.update(cx, |v, cx| {
                v.set_dock_width(width, cx);
                v.set_corner(corner, cx);
                v.set_presentation(presentation, cx);
            });
        }
        let full = view.read(cx).presentation() == Presentation::Full;
        self.session = Some(Session {
            view,
            work: open.work,
            title: open.title,
            folder: open.folder,
            rows: open.rows,
            index: open.index,
            finished: false,
            mode,
            default_fit: defaults.fit,
            _subscriptions: [events, changes],
        });
        if full {
            cx.emit(ReadingEvent::Focus);
        }
        cx.notify();
    }

    fn reader_event(&mut self, _: Entity<ReaderView>, event: &ReaderEvent, cx: &mut Context<Self>) {
        match *event {
            ReaderEvent::Close => {
                // The reader reported its progress before this.
                self.session = None;
                cx.emit(ReadingEvent::Release);
            }
            ReaderEvent::Expand => cx.emit(ReadingEvent::Focus),
            ReaderEvent::Dock | ReaderEvent::Mini => cx.emit(ReadingEvent::Release),
            ReaderEvent::ProgressChanged { chapter, page } => self.save(chapter, page, cx),
            ReaderEvent::LayoutChanged => {
                let Some(layout) = self.view().map(|v| v.read(cx).layout()) else {
                    return;
                };
                Prefs::record(cx, |settings| {
                    let default = fit_of(settings.reader.fit);
                    store_layout(layout, default, &mut settings.reader_layout);
                });
            }
            ReaderEvent::ChapterFinished { chapter } => {
                let Some(s) = self.session.as_mut().filter(|s| s.chapter() == chapter) else {
                    return;
                };
                s.finished = true;
                let last = s.view.read(cx).count().saturating_sub(1);
                let page = u32::try_from(last).unwrap_or(u32::MAX);
                self.save(chapter, page, cx);
            }
        }
        cx.notify();
    }

    /// The settings changed: a new default fit gives the open reader the
    /// fits a new session would open with.
    fn prefs_changed(&mut self, cx: &mut Context<Self>) {
        let settings = Prefs::settings(cx);
        let fit = settings.reader.fit;
        let Some(s) = self.session.as_mut().filter(|s| s.default_fit != fit) else {
            return;
        };
        s.default_fit = fit;
        let fits = layout_of(&settings.reader_layout, fit_of(fit)).fits;
        s.view.update(cx, |v, cx| v.set_fits(fits, cx));
    }

    /// Remembers the mode the reader is in for the work, once it changes.
    fn reader_changed(&mut self, view: &Entity<ReaderView>, cx: &mut Context<Self>) {
        let mode = view.read(cx).mode();
        let Some(s) = self.session.as_mut().filter(|s| s.mode != mode) else {
            return;
        };
        s.mode = mode;
        let work = s.work;
        Prefs::record(cx, |settings| {
            settings.reading.set_mode(work, stored_mode(mode));
        });
    }

    fn progress_of(&self, page: u32) -> ChapterProgress {
        ChapterProgress {
            page,
            completed: self.session.as_ref().is_some_and(|s| s.finished),
            updated_at: Timestamp::from_system_time(SystemTime::now()),
        }
    }

    /// Saves `page` of `chapter` at once, off the UI thread, if it is the
    /// chapter open. A finished chapter stays finished.
    fn save(&mut self, chapter: ChapterId, page: u32, cx: &mut Context<Self>) {
        if self.chapter() != Some(chapter) {
            return;
        }
        let progress = self.progress_of(page);
        self.services
            .read(cx)
            .record_progress(chapter, progress, cx);
    }

    /// Ends the session, saving what the reader's debounce still held, and
    /// drops a chapter still opening. The root calls it when the user
    /// leaves the full reader for a screen.
    pub fn end(&mut self, cx: &mut Context<Self>) {
        self.opening = None;
        if self.end_quietly(cx) {
            cx.emit(ReadingEvent::Release);
            cx.notify();
        }
    }

    /// [`Self::end`] without telling the host. Returns whether a session
    /// ended.
    fn end_quietly(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(s) = &self.session else {
            return false;
        };
        let chapter = s.chapter();
        if let Some(page) = s.view.read(cx).pending_progress() {
            self.save(chapter, page, cx);
        }
        self.session = None;
        true
    }

    /// Writes on this thread what is not on disk yet: the writes handed to
    /// background threads, then the page the reader's debounce still held.
    /// The app is quitting, or the window closed, and neither may run again.
    fn save_now(&mut self, cx: &mut App) {
        self.services.read(cx).finish_writes();
        let Some(s) = &self.session else {
            return;
        };
        let Some(page) = s.view.read(cx).pending_progress() else {
            return;
        };
        let chapter = s.chapter();
        let progress = self.progress_of(page);
        self.services.read(cx).save_progress_now(chapter, progress);
    }

    /// The reader's element and where it goes: the full reader covers the
    /// window, the docked one is a column beside the screen, and the mini
    /// card floats over the screens, beside the sidebar, so that it never
    /// covers the sidebar's foot and the activity indicator there;
    /// `sidebar` is the sidebar's width on screen, mid-slide included
    /// (see [`super::sidebar::Sidebar::shown_width`]). `None` without a session.
    pub fn layer(
        &mut self,
        sidebar: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<(Presentation, AnyElement)> {
        let view = self.view()?.clone();
        let presentation = view.read(cx).presentation();
        let next = (self.offers_next() && presentation != Presentation::Mini)
            .then(|| Self::next_button(presentation, cx));
        let element = match presentation {
            Presentation::Full => div()
                .id("reader-layer")
                .absolute()
                .inset_0()
                .occlude()
                .child(view)
                .children(next)
                .into_any_element(),
            Presentation::Docked => div()
                .relative()
                .flex_none()
                .h_full()
                .child(view)
                .children(next)
                .into_any_element(),
            Presentation::Mini => div()
                .debug_selector(|| "reader-mini-area".into())
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .left(sidebar)
                .child(view)
                .into_any_element(),
        };
        Some((presentation, element))
    }

    /// "Next chapter", above the bottom bar of the full reader or the
    /// footer of the docked one.
    fn next_button(presentation: Presentation, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let above = match presentation {
            Presentation::Docked => px(56.0),
            _ => px(82.0),
        };
        div()
            .id("reader-next-chapter")
            .debug_selector(|| "reader-next-chapter".into())
            .absolute()
            .right(theme.spacing.lg)
            .bottom(above + theme.spacing.lg)
            .h(theme.layout.control)
            .px(theme.spacing.lg)
            .flex()
            .items_center()
            .rounded(theme.radii.lg)
            .bg(c.accent)
            .text_color(c.on_accent)
            .text_size(theme.text.body)
            .font_weight(FontWeight::SEMIBOLD)
            .shadow(theme.shadows.hero.clone())
            .hover(move |s| s.bg(c.accent_hover))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.next_chapter(cx)))
            .child(cx.t("reader-next-chapter"))
            .into_any_element()
    }

    /// The notice shown when a chapter could not be opened, if one was.
    pub fn notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.failed {
            return None;
        }
        let theme = Theme::get(cx).clone();
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(theme.spacing.lg)
                .py(theme.spacing.sm)
                .bg(theme.colors.surface_raised)
                .text_color(theme.colors.text)
                .child(cx.t("reader-open-failed"))
                .child(
                    div()
                        .debug_selector(|| "reader-open-failed-dismiss".into())
                        .child(super::button(
                            "reader-open-failed-dismiss",
                            cx.t("notice-dismiss"),
                            false,
                            cx,
                            cx.listener(|this, _, _, cx| this.dismiss_failure(cx)),
                        )),
                )
                .into_any_element(),
        )
    }
}

/// What [`Reading::install`] puts on screen.
struct Install {
    work: WorkId,
    title: SharedString,
    folder: PathBuf,
    rows: Vec<ChapterRow>,
    index: usize,
    start: usize,
    source: Box<dyn PageSource>,
}
