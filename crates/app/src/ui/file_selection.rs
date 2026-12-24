// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a picked release, chosen before the download starts (the
//! end of flow F3), and the notice before the first download (flow F5).
//! The dialog opens centred, in place of "Find volumes", and goes back
//! to it when closed.
//!
//! The torrent is read off the UI thread, as every call of the dialog
//! runs: a .torrent link is fetched
//! through the feed that returned it, and a magnet link's metadata comes
//! from peers, with a spinner and Cancel while it waits
//! ([`DownloadService::inspect`]). Its files are then listed as the
//! library would hold them ([`Choice`]): numbers read from each name,
//! size, and whether the reader opens it. Unreadable files are listed
//! and cannot be chosen (ADR 0020). The readable ones the library lacks
//! start chosen. Below the list: what is chosen, the free space on the
//! downloads disk, and why the download cannot start when it cannot.
//!
//! The list is virtual, as in "Find volumes": a torrent of thousands of
//! files draws only the rows in view, and Tab walks every readable row,
//! the list scrolling to each.
//!
//! "Download" starts it ([`DownloadService::start`]); the dialog then
//! closes ([`FilesEvent::Started`]), and the download shows in the
//! activity indicator. An anime torrent that is a download already, as
//! a batch with an episode played from it, is joined rather than started
//! again: Play streams from that download, and Download keeps it. The first time, a notice comes first: the facts
//! that matter, one line each, with the network settings one click away.

mod anime;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use domain::download::DownloadPurpose;
use domain::episode::EpisodeNumber;
use domain::ids::{DownloadId, WorkId};
use fluent_bundle::FluentArgs;
use gpui::{
    AnimationExt as _, AnyElement, App, AppContext as _, Context, EventEmitter, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled, Task, UniformListScrollHandle, Window,
    div, prelude::FluentBuilder as _, px, relative, uniform_list,
};
use parser::{episode_match::Coverage, matching::Holdings};
use sources::link::ReleaseLink;
use torrent::{Cancel, EngineError, FREE_SPACE_MARGIN, SeedLimits, Source, metainfo::Metainfo};
use tracker::RemoteId;

use super::{
    ButtonKind, FocusNext, FocusPrevious, action_button, button,
    entry::dialog::dialog_width,
    feeds::{search_problem, tag},
    find_volumes::{coverage_text, failure_text},
    icons::{Icon, icon, icon_button},
    scrollbar,
};
use crate::{
    feeds::{
        find::{FeedFailure, Picked},
        service::{FeedsService, OpenError},
    },
    i18n::{I18n, Translate as _},
    prefs::Prefs,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        anime::{AnimeHoldings, Episodes},
        downloads::{DownloadError, DownloadService, Pick, StartRequest, fetch_source, size_text},
        selection::{
            Choice, Kind,
            anime::{self as sel, AnimeChoice, Mode, StreamFiles},
        },
    },
    theme::Theme,
};

/// The widest the dialog gets.
pub const DIALOG_MAX: f32 = 640.0;

/// A row of the list, its gap below included.
pub const ROW: f32 = 58.0;

/// Room between two rows.
const ROW_GAP: f32 = 6.0;

/// Room on each side of the dialog's content.
const SIDE: f32 = 22.0;

/// What the dialog is for: a release picked in "Find volumes".
#[derive(Debug, Clone, PartialEq)]
pub struct OpenFiles {
    /// The release and the feed it came from.
    pub picked: Picked,
    /// What the library has of the work.
    pub have: Holdings,
    /// The work's entry on the tracker, if any.
    pub work: Option<tracker::sync::WorkKey>,
    /// The work in the library, if any.
    pub local: Option<WorkId>,
    /// The work's title as its page shows it: placement names the work's
    /// folder after it.
    pub title: Option<String>,
    /// For a release picked in "Find episodes": its files are videos with
    /// their companions, to download or to play one of.
    pub anime: Option<Box<AnimeFiles>>,
}

/// What a release picked in "Find episodes" brings to the dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimeFiles {
    /// Download any number of videos, or play one.
    pub mode: Mode,
    /// The page's entry and its chain, the videos are placed on.
    pub episodes: Episodes,
    /// What the user has of the chain.
    pub have: AnimeHoldings,
    /// The reading the user chose for the release, if it was placed.
    pub reading: Option<Coverage<RemoteId>>,
    /// The episode wanted, chosen first to play.
    pub wanted: Option<EpisodeNumber>,
    /// One-click Play picked the release: when the wanted episode is
    /// found among its videos it starts at once, and the dialog shows
    /// only when it needs the user (the notice, a failure, no such
    /// episode).
    pub auto: bool,
}

/// An episode started to play: the download, fetched into the stream
/// cache, and the files of it to give the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayStarted {
    /// The cached download.
    pub download: DownloadId,
    /// Its video to stream, with the companions and fonts beside it.
    pub files: StreamFiles,
    /// The work's title as its page shows it.
    pub work_title: Option<String>,
    /// The release's title, as its feed gave it.
    pub release_title: String,
    /// What the Now playing bar's pick line says of the release.
    pub release: crate::services::playback::Release,
}

impl PlayStarted {
    /// What the player shows it as: the work and the episode
    /// ("Example Anime · Episode 4"), else either alone. Never the
    /// release's or the torrent's name (ADR 0022): with neither, a
    /// plain "Video".
    #[must_use]
    pub fn title(&self, cx: &App) -> String {
        let episode = self.files.episode.map(|n| {
            let mut a = fluent_bundle::FluentArgs::new();
            a.set("number", n.to_string());
            cx.t_args("find-ep-episode", &a).to_string()
        });
        let work = self
            .work_title
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty());
        match (work, episode) {
            (Some(work), Some(episode)) => format!("{work} · {episode}"),
            (Some(work), None) => work.to_owned(),
            (None, Some(episode)) => episode,
            (None, None) => cx.t("play-untitled").to_string(),
        }
    }

    /// Its companions as the player takes them.
    #[must_use]
    pub fn companions(&self) -> Vec<crate::services::playback::StreamedCompanion> {
        self.files
            .companions
            .iter()
            .map(|c| crate::services::playback::StreamedCompanion {
                file: c.file,
                role: c.role,
                language: c.tag.clone(),
                label: c.label.clone(),
            })
            .collect()
    }
}

/// A row of an anime torrent's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimeRow {
    /// The video at this index of [`AnimeChoice::videos`].
    Video(usize),
    /// Companion `.1` of video `.0`, nested under it.
    Companion(usize, usize),
    /// The fonts, as one row.
    Fonts,
    /// The file at this index of [`AnimeChoice::unplayable`].
    Unplayable(usize),
}

/// The rows of `choice` in order: each video with its companions nested
/// under it, the fonts (under the chosen video, to play; after the
/// videos, to download), then what is not playable.
#[must_use]
pub fn anime_rows(choice: &AnimeChoice) -> Vec<AnimeRow> {
    let mut rows = Vec::new();
    let play = choice.mode() == Mode::Play;
    let fonts = choice.fonts().is_some();
    for (i, v) in choice.videos().iter().enumerate() {
        rows.push(AnimeRow::Video(i));
        rows.extend((0..v.companions.len()).map(|c| AnimeRow::Companion(i, c)));
        if play && fonts && choice.is_chosen(i) {
            rows.push(AnimeRow::Fonts);
        }
    }
    if !play && fonts {
        rows.push(AnimeRow::Fonts);
    }
    rows.extend((0..choice.unplayable().len()).map(AnimeRow::Unplayable));
    rows
}

/// What the dialog works with.
#[derive(Clone)]
pub struct Backend {
    /// The feeds: a .torrent link is fetched through its own.
    pub feeds: FeedsService,
    /// The download service; `None` without a library database.
    pub downloads: Option<Arc<DownloadService>>,
    /// The managed downloads folder (ADR 0020).
    pub folder: Option<PathBuf>,
    /// Reads the free space on a folder's disk; blocks.
    pub free_space: fn(&Path) -> Option<u64>,
    /// Whether RAR, 7z and tar archives can be repacked, as the system
    /// has `bsdtar` (ADR 0028); blocks.
    pub repacks: fn() -> bool,
}

impl Backend {
    /// The real one: free space from the file system.
    #[must_use]
    pub fn new(
        feeds: FeedsService,
        downloads: Option<Arc<DownloadService>>,
        folder: Option<PathBuf>,
    ) -> Self {
        Self {
            feeds,
            downloads,
            folder,
            free_space: crate::services::downloads::free_space,
            repacks: crate::services::repack::Repacker::available,
        }
    }
}

/// What the dialog tells its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesEvent {
    /// Close it, back to "Find volumes".
    Close,
    /// The download started.
    Started(DownloadId),
    /// An episode started into the stream cache, to play.
    Play(Box<PlayStarted>),
    /// Open the network settings, from the first download's notice.
    NetworkSettings,
}

/// Where the dialog is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Fetching the torrent, or waiting for a magnet link's metadata.
    Reading,
    /// It could not be read, for this reason.
    Failed(SharedString),
    /// The files, to choose from.
    Choosing,
    /// The notice before the first download, the choice kept behind it.
    Notice,
}

/// Why the torrent could not be read.
enum ReadError {
    /// No download service.
    Unavailable,
    /// The feed could not be opened.
    Feed(OpenError),
    /// The fetch or the metadata wait failed.
    Download(DownloadError),
}

/// The dialog.
pub struct FileSelection {
    open: OpenFiles,
    backend: Backend,
    step: Step,
    source: Option<Source>,
    metainfo: Option<Metainfo>,
    choice: Option<Choice>,
    /// The files of an anime torrent, once read.
    anime: Option<AnimeChoice>,
    /// Their rows, as listed.
    anime_rows: Vec<AnimeRow>,
    /// Play on a torrent of one video: it starts as soon as it is read.
    auto_play: bool,
    /// Bytes free on the downloads disk, once read.
    free: Option<u64>,
    /// Why the last start failed.
    error: Option<SharedString>,
    starting: bool,
    /// The download started: the dialog only waits to be closed.
    started: bool,
    /// Raised when the dialog goes: the metadata wait ends.
    cancel: Cancel,
    read_task: Option<Task<()>>,
    space_task: Option<Task<()>>,
    start_task: Option<Task<()>>,
    list: UniformListScrollHandle,
    smooth: SmoothScrollHandle,
    /// The focus handles of the rows, made when one is first drawn or
    /// reached.
    focus: HashMap<usize, FocusHandle>,
    /// The row that had focus when the list was last drawn.
    shown: Option<usize>,
    /// Where focus goes at the next frame.
    pending_focus: Option<FocusHandle>,
    trap: FocusHandle,
    /// "Download", where focus goes back from the notice.
    download_focus: FocusHandle,
    /// Frames drawn, for tests.
    frames: usize,
    /// Rows drawn, for tests.
    rows_drawn: usize,
    /// Starts asked of the service, for tests.
    starts: usize,
}

impl EventEmitter<FilesEvent> for FileSelection {}

impl Drop for FileSelection {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl FileSelection {
    /// The dialog for `open`, reading the torrent at once.
    pub fn new(
        open: OpenFiles,
        backend: Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let trap = cx.focus_handle();
        super::hold_focus(&trap, cx);
        window.focus(&trap, cx);
        let list = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(list.0.borrow().base_handle.clone());
        let mut this = Self {
            open,
            backend,
            step: Step::Reading,
            source: None,
            metainfo: None,
            choice: None,
            anime: None,
            anime_rows: Vec::new(),
            auto_play: false,
            free: None,
            error: None,
            starting: false,
            started: false,
            cancel: Cancel::new(),
            read_task: None,
            space_task: None,
            start_task: None,
            list,
            smooth,
            focus: HashMap::new(),
            shown: None,
            pending_focus: None,
            trap,
            download_focus: cx.focus_handle().tab_stop(true),
            frames: 0,
            rows_drawn: 0,
            starts: 0,
        };
        this.read(cx);
        this.read_space(cx);
        this
    }

    /// Fetches the torrent and reads its files, off the UI thread.
    fn read(&mut self, cx: &mut Context<Self>) {
        let feeds = self.backend.feeds.clone();
        let downloads = self.backend.downloads.clone();
        let picked = self.open.picked.clone();
        let cancel = self.cancel.clone();
        let repacks = self.backend.repacks;
        let read = cx.background_spawn(async move {
            read(&feeds, downloads.as_deref(), &picked, &cancel)
                .map(|(source, metainfo)| (source, metainfo, repacks()))
        });
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| this.loaded(result, cx));
        }));
    }

    fn read_space(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.backend.folder.clone() else {
            return;
        };
        let free_space = self.backend.free_space;
        let read = cx.background_spawn(async move { free_space(&folder) });
        self.space_task = Some(cx.spawn(async move |this, cx| {
            let free = read.await;
            let _ = this.update(cx, |this, cx| {
                this.free = free;
                cx.notify();
            });
        }));
    }

    fn loaded(
        &mut self,
        result: Result<(Source, Metainfo, bool), ReadError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((source, metainfo, repacks)) => {
                if let Some(a) = &self.open.anime {
                    let context = sel::Context {
                        episodes: &a.episodes,
                        have: &a.have,
                        release: a.reading.as_ref(),
                    };
                    let choice = match a.mode {
                        Mode::Download => AnimeChoice::download(&metainfo, context),
                        Mode::Play => AnimeChoice::play(&metainfo, context, a.wanted),
                    };
                    // One video to play, or the one-click pick's episode:
                    // nothing to choose.
                    let wanted = a.wanted.filter(|_| a.auto).is_some_and(|w| {
                        choice
                            .chosen_video()
                            .is_some_and(|v| v.episode_of(a.episodes.target.id) == Some(w))
                    });
                    self.auto_play = a.mode == Mode::Play && (choice.videos().len() == 1 || wanted);
                    self.anime_rows = anime_rows(&choice);
                    self.anime = Some(choice);
                } else {
                    self.choice = Some(Choice::new(&metainfo, &self.open.have, repacks));
                }
                self.source = Some(source);
                self.metainfo = Some(metainfo);
                self.step = Step::Choosing;
                // Focus to the first readable row, for the keyboard.
                if let Some(first) = self.readable_rows().first().copied() {
                    let handle = self.handle(first, cx);
                    self.shown = None;
                    self.pending_focus = Some(handle);
                }
            }
            // Cancelled by the user: the dialog is already going.
            Err(ReadError::Download(DownloadError::Engine(EngineError::Cancelled))) => return,
            Err(e) => self.step = Step::Failed(read_problem(&e, cx)),
        }
        if std::mem::take(&mut self.auto_play) {
            self.begin(cx);
        }
        cx.notify();
    }

    /// One-click Play runs on its own: the dialog is not shown while its
    /// files are read and the episode starts, nor once it started.
    #[must_use]
    pub fn unattended(&self) -> bool {
        let auto = self.open.anime.as_ref().is_some_and(|a| a.auto);
        let silent = match self.step {
            Step::Reading => true,
            Step::Choosing => self.error.is_none() && (self.starting || self.started),
            _ => false,
        };
        auto && silent
    }

    /// Where the dialog is, for tests.
    #[must_use]
    pub fn step(&self) -> &Step {
        &self.step
    }

    /// The files and which are chosen, once read.
    #[must_use]
    pub fn choice(&self) -> Option<&Choice> {
        self.choice.as_ref()
    }

    /// The files of an anime torrent and which videos are chosen, once
    /// read.
    #[must_use]
    pub fn anime_choice(&self) -> Option<&AnimeChoice> {
        self.anime.as_ref()
    }

    /// What an anime pick brought to the dialog, if it is one.
    #[must_use]
    pub fn anime_files(&self) -> Option<&AnimeFiles> {
        self.open.anime.as_deref()
    }

    /// The rows of an anime torrent, as listed.
    #[must_use]
    pub fn anime_rows(&self) -> &[AnimeRow] {
        &self.anime_rows
    }

    /// Whether it plays one episode rather than downloading.
    fn playing(&self) -> bool {
        self.open
            .anime
            .as_ref()
            .is_some_and(|a| a.mode == Mode::Play)
    }

    /// How many rows the list has.
    fn row_count(&self) -> usize {
        if self.open.anime.is_some() {
            self.anime_rows.len()
        } else {
            self.choice.as_ref().map_or(0, |c| c.entries().len())
        }
    }

    /// What is chosen: how many files or videos, and their bytes.
    fn chosen(&self) -> (usize, u64) {
        match (&self.anime, &self.choice) {
            (Some(a), _) => (a.count(), a.bytes()),
            (None, Some(c)) => (c.count(), c.bytes()),
            (None, None) => (0, 0),
        }
    }

    /// Frames drawn, for tests.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Rows drawn, for tests.
    #[must_use]
    pub fn rows_drawn(&self) -> usize {
        self.rows_drawn
    }

    /// Starts asked of the service, for tests.
    #[must_use]
    pub fn starts(&self) -> usize {
        self.starts
    }

    /// Flips the row at `ix`: a file, or an anime video with what goes
    /// with it.
    pub fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(choice) = &mut self.anime {
            if let Some(AnimeRow::Video(v)) = self.anime_rows.get(ix).copied()
                && choice.toggle(v)
            {
                self.anime_rows = anime_rows(choice);
                // To play, the fonts row follows the chosen video, so the
                // video's row can move: focus, kept by row, goes with it.
                if let Some(now) = self
                    .anime_rows
                    .iter()
                    .position(|r| *r == AnimeRow::Video(v))
                    && now != ix
                {
                    let handle = self.handle(now, cx);
                    self.pending_focus = Some(handle);
                }
                self.error = None;
                cx.notify();
            }
            return;
        }
        if let Some(choice) = &mut self.choice
            && choice.toggle(ix)
        {
            self.error = None;
            cx.notify();
        }
    }

    /// Chooses every readable file, or none.
    pub fn choose_all(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(choice) = &mut self.anime {
            if on {
                choice.all();
            } else {
                choice.none();
            }
            self.anime_rows = anime_rows(choice);
            self.error = None;
            cx.notify();
            return;
        }
        if let Some(choice) = &mut self.choice {
            if on {
                choice.all();
            } else {
                choice.none();
            }
            self.error = None;
            cx.notify();
        }
    }

    /// Why the download cannot start as chosen, if it cannot: not enough
    /// free space for the files and the margin.
    fn no_space(&self) -> Option<DownloadError> {
        if self.choice.is_none() && self.anime.is_none() {
            return None;
        }
        let needed = self.chosen().1;
        let available = self.free?;
        (needed.saturating_add(FREE_SPACE_MARGIN) > available)
            .then_some(DownloadError::NoSpace { needed, available })
    }

    /// Whether "Download" does something now.
    fn can_start(&self) -> bool {
        !self.starting
            && !self.started
            && self.step == Step::Choosing
            && self.chosen().0 > 0
            && self.no_space().is_none()
    }

    /// "Download", or "Play episode N": the notice first, the first
    /// time; then the start.
    pub fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.begin(cx) {
            window.focus(&self.trap, cx);
        }
    }

    /// The notice the first time, else the start; whether the notice is
    /// shown.
    fn begin(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_start() {
            return false;
        }
        if !Prefs::settings(cx).download_notice_seen {
            self.step = Step::Notice;
            self.pending_focus = Some(self.trap.clone());
            cx.notify();
            return true;
        }
        self.start(cx);
        false
    }

    /// The notice answered: it is not shown again.
    fn notice_seen(cx: &mut App) {
        Prefs::update(cx, |s| s.download_notice_seen = true);
    }

    /// "Continue" on the notice.
    pub fn continue_notice(&mut self, cx: &mut Context<Self>) {
        if self.step != Step::Notice {
            return;
        }
        Self::notice_seen(cx);
        self.step = Step::Choosing;
        // Continue goes with the notice: focus to Download, which says
        // why when the start fails.
        self.pending_focus = Some(self.download_focus.clone());
        self.start(cx);
    }

    /// "Network settings" on the notice.
    pub fn open_network(&mut self, cx: &mut Context<Self>) {
        Self::notice_seen(cx);
        cx.emit(FilesEvent::NetworkSettings);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let (Some(service), Some(source), Some(metainfo)) = (
            self.backend.downloads.clone(),
            self.source.clone(),
            self.metainfo.clone(),
        ) else {
            return;
        };
        let (selected, (anime, entries), purpose, stream) =
            match (&self.anime, &self.choice, &self.open.anime) {
                (Some(a), _, Some(open)) => {
                    let play = open.mode == Mode::Play;
                    (
                        a.files(),
                        (a.records(), a.entries()),
                        if play {
                            DownloadPurpose::Cache
                        } else {
                            DownloadPurpose::Download
                        },
                        a.stream_files(open.episodes.target.id).filter(|_| play),
                    )
                }
                (None, Some(c), _) => (
                    c.files(),
                    (BTreeMap::new(), BTreeMap::new()),
                    DownloadPurpose::Download,
                    None,
                ),
                _ => return,
            };
        let request = StartRequest {
            source,
            metainfo,
            selected,
            work: self.open.work,
            local_work: self.open.local,
            work_title: self.open.title.clone(),
            feed: Some(self.open.picked.feed.as_str().to_owned()),
            release_title: self.open.picked.release.item.title.clone(),
            purpose,
            anime,
            entries,
        };
        let work_title = self.open.title.clone();
        let release_title = request.release_title.clone();
        let release = crate::services::playback::Release::from_name(
            &release_title,
            self.open.picked.release.item.seeders,
        );
        self.starting = true;
        self.error = None;
        self.starts += 1;
        let start = cx.background_spawn(async move { service.start(request) });
        self.start_task = Some(cx.spawn(async move |this, cx| {
            let result = start.await;
            let _ = this.update(cx, |this, cx| {
                this.starting = false;
                match result {
                    Ok(id) => {
                        this.started = true;
                        match stream {
                            Some(files) => cx.emit(FilesEvent::Play(Box::new(PlayStarted {
                                download: id,
                                files,
                                work_title,
                                release_title,
                                release,
                            }))),
                            None => cx.emit(FilesEvent::Started(id)),
                        }
                    }
                    Err(e) => this.error = Some(download_problem(&e, cx)),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.read_task = None;
        cx.emit(FilesEvent::Close);
    }

    fn key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
            if self.step == Step::Notice {
                self.step = Step::Choosing;
                // Back on the Download that brought the notice.
                window.focus(&self.download_focus, cx);
                cx.notify();
            } else {
                self.close(cx);
            }
            cx.stop_propagation();
        }
    }

    /// The rows that take focus, in order: the readable ones, or an
    /// anime torrent's videos.
    fn readable_rows(&self) -> Vec<usize> {
        if self.open.anime.is_some() {
            return self
                .anime_rows
                .iter()
                .enumerate()
                .filter(|(_, r)| matches!(r, AnimeRow::Video(_)))
                .map(|(i, _)| i)
                .collect();
        }
        self.choice.as_ref().map_or_else(Vec::new, |c| {
            c.entries()
                .iter()
                .enumerate()
                .filter(|(_, e)| e.readable())
                .map(|(i, _)| i)
                .collect()
        })
    }

    fn handle(&mut self, ix: usize, cx: &mut App) -> FocusHandle {
        self.focus
            .entry(ix)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn focused(&self, window: &Window) -> Option<usize> {
        self.focus
            .iter()
            .find(|(_, h)| h.is_focused(window))
            .map(|(ix, _)| *ix)
    }

    /// Tab or Shift+Tab on a row: on to the next or previous readable
    /// row, drawn or not, scrolling it into view. Past the list's ends,
    /// focus moves on as everywhere else.
    fn step_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.readable_rows();
        let at = self
            .focused(window)
            .and_then(|f| order.binary_search(&f).ok());
        let next = at.and_then(|i| {
            if forward {
                order.get(i + 1)
            } else {
                i.checked_sub(1).and_then(|j| order.get(j))
            }
        });
        let Some(&row) = next else {
            cx.propagate();
            return;
        };
        let handle = self.handle(row, cx);
        self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        self.shown = Some(row);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// When focus came to a row since the last frame, scrolls it into
    /// view.
    fn follow(&mut self, window: &Window) {
        let now = self.focused(window);
        if let Some(row) = now
            && now != self.shown
        {
            self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.shown = now;
    }

    /// How many parts of the magnet link the magnet rules left out
    /// (web seeds, peer addresses, refused trackers…); 0 for a .torrent
    /// file. A .torrent link that redirected to a magnet counts once
    /// read.
    #[must_use]
    pub fn ignored_parts(&self) -> usize {
        match (&self.source, &self.open.picked.link) {
            (Some(Source::Magnet(m)), _) | (None, ReleaseLink::Magnet(m)) => m.dropped(),
            _ => 0,
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let ignored = self.ignored_parts();
        let ignored = (ignored > 0).then(|| {
            let mut a = FluentArgs::new();
            a.set("count", ignored);
            div()
                .debug_selector(|| "files-ignored".into())
                .text_size(theme.text.caption)
                .text_color(c.text_muted)
                .child(cx.t_args("files-ignored", &a))
        });
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .items_start()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .debug_selector(|| "files-title".into())
                            .text_size(theme.text.title)
                            .font_weight(theme.weights.bold)
                            .child(cx.t(if self.step == Step::Notice {
                                "notice-download-title"
                            } else if self.playing() {
                                "files-ep-title"
                            } else {
                                "files-title"
                            })),
                    )
                    .child(
                        div()
                            .text_size(theme.text.caption)
                            .text_color(c.text_muted)
                            .truncate()
                            .child(SharedString::from(
                                self.open.picked.release.item.title.clone(),
                            )),
                    )
                    .children(ignored),
            )
            .child(
                icon_button("files-close", Icon::Close, cx.t("files-close"), 34.0, cx)
                    .debug_selector(|| "files-close".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
    }

    /// The wait for the torrent: a spinner, and Cancel.
    fn reading(cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        div()
            .debug_selector(|| "files-reading".into())
            .px(px(SIDE))
            .py(theme.spacing.lg)
            .flex()
            .flex_col()
            .items_center()
            .gap(theme.spacing.md)
            .child(spinner(cx))
            .child(
                div()
                    .text_size(theme.text.body)
                    .text_color(theme.colors.text_sub)
                    .child(cx.t("files-reading")),
            )
            .child(
                action_button(
                    "files-cancel",
                    cx.t("files-cancel"),
                    ButtonKind::Secondary,
                    cx,
                )
                .debug_selector(|| "files-cancel".into())
                .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
    }

    fn failed(why: &SharedString, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .px(px(SIDE))
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(
                div()
                    .debug_selector(|| "files-failed".into())
                    .flex()
                    .items_start()
                    .gap(theme.spacing.sm)
                    .text_size(theme.text.body)
                    .text_color(c.error)
                    .child(icon(Icon::Alert, 16.0, c.error))
                    .child(div().flex_1().min_w_0().child(why.clone())),
            )
            .child(
                div().flex().justify_end().child(
                    action_button("files-back", cx.t("files-back"), ButtonKind::Secondary, cx)
                        .debug_selector(|| "files-back".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                ),
            )
    }

    /// The notice before the first download: one line per fact.
    fn notice(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let seeding = self
            .backend
            .downloads
            .as_ref()
            .map_or(SeedLimits::DEFAULT, |d| d.network().seeding);
        let mut lines = vec![cx.t("notice-download-ip"), seeding_text(seeding, cx)];
        if let Some(folder) = &self.backend.folder {
            let mut a = FluentArgs::new();
            a.set("folder", folder.display().to_string());
            lines.push(cx.t_args("notice-download-folder", &a));
        }
        div()
            .debug_selector(|| "files-notice".into())
            .px(px(SIDE))
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(div().flex().flex_col().gap(theme.spacing.sm).children(
                lines.into_iter().enumerate().map(|(i, line)| {
                    div()
                        .debug_selector(move || format!("files-notice-{i}"))
                        .flex()
                        .items_start()
                        .gap(theme.spacing.sm)
                        .text_size(theme.text.body)
                        .line_height(relative(theme.line.base))
                        .text_color(c.text_sub)
                        .child(div().pt(px(3.0)).child(icon(Icon::Info, 14.0, c.accent)))
                        .child(div().flex_1().min_w_0().child(line))
                }),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme.spacing.sm)
                    .child(
                        action_button(
                            "files-network",
                            cx.t("notice-download-network"),
                            ButtonKind::Secondary,
                            cx,
                        )
                        .debug_selector(|| "files-network".into())
                        .on_click(cx.listener(|this, _, _, cx| this.open_network(cx))),
                    )
                    .child(
                        action_button(
                            "files-continue",
                            cx.t("notice-download-continue"),
                            ButtonKind::Primary,
                            cx,
                        )
                        .debug_selector(|| "files-continue".into())
                        .on_click(cx.listener(|this, _, _, cx| this.continue_notice(cx))),
                    ),
            )
    }

    /// Above the list: choose all or none, and the free space.
    fn toolbar(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let me = cx.entity().downgrade();
        let me2 = me.clone();
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(div().debug_selector(|| "files-all".into()).child(button(
                "files-all",
                cx.t("files-all"),
                false,
                cx,
                move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.choose_all(true, cx));
                },
            )))
            .child(div().debug_selector(|| "files-none".into()).child(button(
                "files-none",
                cx.t("files-none"),
                false,
                cx,
                move |_, _, cx| {
                    let _ = me2.update(cx, |this, cx| this.choose_all(false, cx));
                },
            )))
            .child(div().flex_1())
            .when_some(self.free, |d, free| {
                let mut a = FluentArgs::new();
                a.set("size", size_text(free));
                d.child(
                    div()
                        .debug_selector(|| "files-free".into())
                        .text_size(theme.text.small)
                        .text_color(theme.colors.text_muted)
                        .child(cx.t_args("files-free", &a)),
                )
            })
    }

    /// The row at `ix`, as tall as every other.
    fn row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        self.rows_drawn += 1;
        if self.open.anime.is_some() {
            return self.anime_row(ix, cx);
        }
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let shell = div().h(px(ROW)).pb(px(ROW_GAP)).flex().flex_col();
        let Some(choice) = &self.choice else {
            return shell.into_any_element();
        };
        let Some(entry) = choice.entries().get(ix) else {
            return shell.into_any_element();
        };
        let on = choice.is_chosen(ix);
        let readable = entry.readable();
        let mut facts: Vec<String> = Vec::new();
        if readable && !entry.coverage.is_unknown() {
            facts.push(coverage_text(&entry.coverage, entry.comparison.unit, cx).to_string());
        }
        facts.push(size_text(entry.size));
        let badge = if entry.kind == Kind::NeedsBsdtar {
            Some((cx.t("files-needs-bsdtar"), c.error))
        } else if !readable {
            Some((cx.t("files-not-readable"), c.error))
        } else if entry.owned() {
            Some((cx.t("find-owned"), c.text_muted))
        } else {
            None
        };
        let name = SharedString::from(entry.name.clone());
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(theme.text.caption)
                    .text_color(if readable { c.text } else { c.text_muted })
                    .truncate()
                    .child(name),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .truncate()
                    .child(facts.join(" · ")),
            );
        let mut card = div()
            .id(("files-row", ix))
            .debug_selector(move || format!("files-row-{ix}"))
            .flex_1()
            .min_h_0()
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .gap(px(12.0))
            .rounded(theme.radii.lg)
            .bg(c.surface_raised)
            .child(check_box(on, readable, &theme))
            .child(text)
            .when_some(badge, |d, (text, color)| {
                d.child(
                    div()
                        .debug_selector(move || format!("files-badge-{ix}"))
                        .child(tag(text, color, cx)),
                )
            });
        if readable {
            let focus = self.handle(ix, cx);
            let ring = super::focus_ring(&theme);
            card = card
                .track_focus(&focus)
                .focus_visible(move |s| s.shadow(ring))
                .cursor_pointer()
                .hover(move |s| s.bg(c.border))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)));
        }
        shell.child(card).into_any_element()
    }

    /// Below the list: what is chosen, why the download cannot start,
    /// and "Download".
    fn footer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (count, bytes) = self.chosen();
        let mut a = FluentArgs::new();
        a.set("count", count);
        a.set("size", size_text(bytes));
        let (summary, label) = self.footer_text(count, bytes, cx);
        let problem = self
            .no_space()
            .map(|e| e.message(cx.global::<I18n>()).into())
            .or_else(|| self.error.clone());
        let can = self.can_start();
        let download = action_button(
            "files-download",
            label.unwrap_or_else(|| cx.t("files-download")),
            ButtonKind::Primary,
            cx,
        )
        .debug_selector(|| "files-download".into())
        .track_focus(&self.download_focus)
        .when(!can, |b| b.opacity(0.5).cursor_default())
        .on_click(cx.listener(|this, _, window, cx| this.download(window, cx)));
        div()
            .flex_none()
            .px(px(SIDE))
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .when_some(problem, |d, why| {
                d.child(
                    div()
                        .debug_selector(|| "files-problem".into())
                        .flex()
                        .items_start()
                        .gap(theme.spacing.sm)
                        .text_size(theme.text.caption)
                        .text_color(c.error)
                        .child(div().pt(px(2.0)).child(icon(Icon::Alert, 14.0, c.error)))
                        .child(div().flex_1().min_w_0().child(why)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(
                        div()
                            .debug_selector(|| "files-summary".into())
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.text.body)
                            .text_color(c.text_sub)
                            .child(summary.unwrap_or_else(|| cx.t_args("files-selected", &a))),
                    )
                    .child(download),
            )
    }

    fn choosing(&mut self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.follow(window);
        let count = self.row_count();
        let list = uniform_list(
            "files-rows",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.row(ix, cx)).collect()
            }),
        )
        .track_scroll(&self.list)
        .size_full();
        // As tall as its rows, and less when the window is short: the
        // dialog never stretches past what it holds.
        #[expect(clippy::cast_precision_loss, reason = "a height in pixels")]
        let full = px(ROW * count as f32);
        let body = div()
            .id("files-body")
            .debug_selector(|| "files-body".into())
            .flex_shrink_1()
            .min_h_0()
            .h(full)
            .px(px(SIDE))
            .flex()
            .flex_col()
            .on_action(
                cx.listener(|this, _: &FocusNext, window, cx| this.step_focus(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FocusPrevious, window, cx| {
                this.step_focus(false, window, cx);
            }))
            .child(scrollbar::scrollbar(
                "files-rows",
                self.smooth.handle(),
                smooth_scroll(&self.smooth, list),
            ));
        // One video to play: no choosing all or none.
        let toolbar = (!self.playing()).then(|| self.toolbar(cx).into_any_element());
        toolbar
            .into_iter()
            .chain([body.into_any_element(), self.footer(cx).into_any_element()])
            .collect()
    }
}

/// Reads the torrent of `picked`: its .torrent through its own feed, or
/// its magnet link's metadata from peers. Blocks.
fn read(
    feeds: &FeedsService,
    downloads: Option<&DownloadService>,
    picked: &Picked,
    cancel: &Cancel,
) -> Result<(Source, Metainfo), ReadError> {
    let service = downloads.ok_or(ReadError::Unavailable)?;
    let pick = Pick {
        feed: picked.feed.as_str().to_owned(),
        link: picked.link.clone(),
    };
    let opened = match &picked.link {
        ReleaseLink::Magnet(_) => Vec::new(),
        ReleaseLink::Torrent(_) => match feeds.open_one(&picked.feed) {
            Some(Ok(feed)) => vec![feed],
            Some(Err(e)) => return Err(ReadError::Feed(e)),
            None => return Err(ReadError::Download(DownloadError::FeedGone)),
        },
    };
    let source = fetch_source(&pick, &opened).map_err(ReadError::Download)?;
    if cancel.is_cancelled() {
        return Err(ReadError::Download(DownloadError::Engine(
            EngineError::Cancelled,
        )));
    }
    let metainfo = service
        .inspect(source.clone(), cancel)
        .map_err(ReadError::Download)?;
    Ok((source, metainfo))
}

fn read_problem(e: &ReadError, cx: &App) -> SharedString {
    match e {
        ReadError::Unavailable => cx.t("files-unavailable"),
        ReadError::Feed(e) => failure_text(&FeedFailure::Open(e.clone()), cx),
        ReadError::Download(e) => download_problem(e, cx),
    }
}

/// A download error in our words; a feed's, as "Find volumes" says it.
fn download_problem(e: &DownloadError, cx: &App) -> SharedString {
    match e {
        DownloadError::Feed(s) => search_problem(s).text(cx),
        other => other.message(cx.global::<I18n>()).into(),
    }
}

/// How long a download is shared, as the seeding limits say.
fn seeding_text(limits: SeedLimits, cx: &App) -> SharedString {
    let hours = limits.time.map(|t| t.as_secs() / 3600);
    let ratio = limits.ratio.map(torrent::Ratio::hundredths);
    if ratio == Some(0) || hours == Some(0) {
        return cx.t("notice-download-seed-none");
    }
    let mut a = FluentArgs::new();
    if let Some(r) = ratio {
        a.set("ratio", ratio_text(r));
    }
    if let Some(h) = hours {
        a.set("hours", h);
    }
    let id = match (ratio, hours) {
        (Some(_), Some(_)) => "notice-download-seed-both",
        (Some(_), None) => "notice-download-seed-ratio",
        (None, Some(_)) => "notice-download-seed-time",
        (None, None) => "notice-download-seed-unlimited",
    };
    cx.t_args(id, &a)
}

/// A ratio in hundredths as people write it: "1.0", "1.5", "1.25".
fn ratio_text(hundredths: u32) -> String {
    let (whole, part) = (hundredths / 100, hundredths % 100);
    if part % 10 == 0 {
        format!("{whole}.{}", part / 10)
    } else {
        format!("{whole}.{part:02}")
    }
}

/// A row's check box: a tick in the accent when chosen, a dimmed empty
/// box when the file cannot be chosen.
fn check_box(on: bool, enabled: bool, theme: &Theme) -> impl IntoElement {
    let c = theme.colors;
    div()
        .size(px(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(if on { c.accent } else { c.border_strong })
        .when(!enabled, |d| d.opacity(0.4))
        .when(on, |d| {
            d.bg(c.accent).child(icon(Icon::Check, 13.0, c.on_accent))
        })
}

/// A turning ring while the torrent is read; still under reduced motion.
fn spinner(cx: &App) -> AnyElement {
    let ring = icon(Icon::Refresh, 24.0, Theme::get(cx).colors.accent);
    if cx.reduce_motion() {
        ring.into_any_element()
    } else {
        ring.with_animation(
            "files-spinner",
            gpui::Animation::new(std::time::Duration::from_millis(1200)).repeat(),
            |svg, t| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(t))),
        )
        .into_any_element()
    }
}

impl Render for FileSelection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        if let Some(handle) = self.pending_focus.take() {
            window.focus(&handle, cx);
        }
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let viewport = window.viewport_size();
        let pad = theme.layout.page_pad.0;
        let width = dialog_width(viewport.width, pad, DIALOG_MAX);
        let tall = (viewport.height - pad * 2.0).max(px(240.0));
        let step = self.step.clone();
        let body: Vec<AnyElement> = match &step {
            Step::Reading => vec![Self::reading(cx).into_any_element()],
            Step::Failed(why) => vec![Self::failed(why, cx).into_any_element()],
            Step::Choosing => self.choosing(window, cx),
            Step::Notice => vec![self.notice(cx).into_any_element()],
        };
        super::focus_trap(div().id("file-selection"), &self.trap)
            .debug_selector(|| "file-selection".into())
            .key_context("FileSelection")
            .on_key_down(cx.listener(Self::key_down))
            .w(width)
            .max_h(tall)
            .flex()
            .flex_col()
            .gap(px(16.0))
            .py(px(SIDE))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .occlude()
            .child(self.header(cx))
            .children(body)
    }
}
