// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window's root view: the navigation bar, the current screen and
//! notices. It owns the [`History`] and handles the navigation actions.

use fluent_bundle::FluentArgs;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement,
    IntoElement, MouseButton, NavigationDirection, ParentElement, Render, SharedString,
    StyleRefinement, Styled, Window, div, prelude::FluentBuilder as _,
};

use super::{
    Back, Navigate, ReadChapter,
    activity::{ActivityEvent, ActivityIndicator},
    button,
    conflicts::{ConflictDialog, ConflictEvent},
    discover::{DiscoverView, OpenDiscover},
    downloads::DownloadsView,
    entry::{
        dialog::{EditRequest, EntryDialog, EntryDialogEvent},
        header as entry_header,
        host::{self as entry_host, OpenEntryDialog, deleted_text},
        model as entry_model,
        undo::{UndoBar, UndoEvent},
    },
    feeds::FeedsView,
    file_selection::{AnimeFiles, Backend, FileSelection, FilesEvent, OpenFiles, PlayStarted},
    find_episodes::{
        EpisodePick, EpisodesBackend, FindEpisodes, FindEpisodesEvent, OpenFindEpisodes,
    },
    find_volumes::{FindEvent, FindVolumes, OpenFindVolumes},
    first_run::{Finished, FirstRunView},
    folders::FoldersView,
    home::{HomeView, OpenInProgress, OpenTrending},
    library::LibraryView,
    lists::{DialogEvent, ListDialog, OpenListDialog},
    login::LoginView,
    now_playing::change::Target as ChangeTarget,
    palette::{Palette, PaletteEvent, TogglePalette},
    reading::{CloseReading, Reading, ReadingEvent},
    remote_work::RemoteWorkView,
    schedule::ScheduleView,
    settings::SettingsView,
    sidebar::{OpenPalette, Sidebar, ToggleSidebar},
    work::WorkView,
};
use crate::{
    account::Account,
    desktop::{
        instance::InstanceEvent,
        uri::{AppUri, UriError, UriTarget},
    },
    feeds::{FeedsService, find::Picked},
    i18n::Translate,
    images::ImageCache,
    links::{LinkEvent, LinkInbox},
    nav::{History, Route, WorkKey},
    prefs::Prefs,
    reader_view::Presentation,
    services::{
        Services, convert,
        library::{self as lib, ListSel},
        selection::anime::Mode,
        trending::Trending,
    },
    shell::{GoBack, GoForward, ShowAccount, ShowLibrary, ShowSettings},
    theme::Theme,
};

mod video_mode;

/// The root view.
pub struct AppRoot {
    /// Where the video's hole is this frame, if it plays in the window.
    video_hole: super::video_area::Hole,
    /// The bar over the video, fullscreen and the video's keys.
    chrome: video_mode::VideoChrome,
    /// Whether that video fills the content column or sits in the mini
    /// player's box.
    mini: super::mini_player::MiniPlayer,
    history: History,
    focus: FocusHandle,
    services: Entity<Services>,
    home: Entity<HomeView>,
    /// The shared trending list, for every screen that shows it.
    trending: Entity<Trending>,
    schedule: Entity<ScheduleView>,
    library: Entity<LibraryView>,
    discover: Entity<DiscoverView>,
    downloads: Entity<DownloadsView>,
    work: Entity<WorkView>,
    /// The page of a work outside the user's lists.
    remote_work: Entity<RemoteWorkView>,
    reading: Entity<Reading>,
    login: Entity<LoginView>,
    account: Entity<Account>,
    settings: Entity<SettingsView>,
    first_run: Entity<FirstRunView>,
    inbox: Entity<LinkInbox>,
    dialog: Option<Entity<ListDialog>>,
    /// The dialog of changes made on both sides, when open.
    conflicts: Option<Entity<ConflictDialog>>,
    /// The "mpv needed" dialog Play opens when no mpv can be started.
    mpv_needed: Option<Entity<super::settings::player::MpvNeeded>>,
    /// The services' count of Plays without mpv, as last seen.
    mpv_needed_seen: u64,
    /// The "Edit entry" dialog, when open, and the work it edits.
    entry_dialog: Option<(Entity<EntryDialog>, tracker::sync::WorkKey)>,
    /// "Find volumes" or "Find episodes", when open, and the screen it
    /// was opened on.
    find: Option<(Finder, Route)>,
    /// The control that opened "Find volumes", to take focus back.
    find_from: Option<FocusHandle>,
    /// The files of the release picked in "Find volumes", chosen in its
    /// place, when open, and the control that picked it, to take focus
    /// back.
    files: Option<(Entity<FileSelection>, Option<FocusHandle>)>,
    /// The user's feeds, which "Find volumes" searches.
    feed_service: FeedsService,
    /// The last episode started to play from "Find episodes", for the
    /// playback service to stream.
    play_started: Option<PlayStarted>,
    /// The release list a release to play was picked from, until it
    /// starts: "Find episodes" for that episode, asked for by hand.
    picked_from: Option<OpenFindEpisodes>,
    /// The download playing from "Find episodes", and the release list
    /// Change opens again for it.
    picked: Option<(domain::ids::DownloadId, OpenFindEpisodes)>,
    /// What the bar may show Change for, each with the release list its
    /// records give, if any: worked out once for each.
    changes: Vec<(ChangeTarget, Option<OpenFindEpisodes>)>,
    /// The release list of the episode after the one playing, by the
    /// episode playing and the next one's number, when one-click Play
    /// picks it.
    #[allow(clippy::type_complexity)]
    next_list: Option<(
        (
            crate::services::playback::Episode,
            Option<domain::library::Number>,
        ),
        Option<OpenFindEpisodes>,
    )>,
    /// The way back from the last removal, while it can be taken back.
    undo: Option<Entity<UndoBar>>,
    palette: Option<Entity<Palette>>,
    /// The covers, for the palette's results.
    images: Entity<ImageCache>,
    /// Where focus goes back to when the palette closes.
    palette_return: Option<FocusHandle>,
    /// Focus the root at the next frame.
    focus_root: bool,
    /// Focus the reader at the next frame, after `focus_root`.
    focus_reader: bool,
    notice: Option<UriError>,
    /// The sync, connection and download indicator, in the sidebar.
    activity: Entity<ActivityIndicator>,
    sidebar: Entity<Sidebar>,
    /// What plays in mpv, under the screen.
    now_playing: Entity<super::now_playing::NowPlayingBar>,
}

/// The finder open over a work page.
#[derive(Clone)]
enum Finder {
    /// "Find volumes", for a manga.
    Volumes(Entity<FindVolumes>),
    /// "Find episodes", for an anime.
    Episodes(Entity<FindEpisodes>),
}

impl Finder {
    /// Stops its search, as leaving the page does.
    fn stop(&self, cx: &mut App) {
        match self {
            Self::Volumes(p) => p.update(cx, |p, _| p.stop()),
            Self::Episodes(p) => p.update(cx, |p, _| p.stop()),
        }
    }

    /// Its query field's focus.
    fn query_focus(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Volumes(p) => p.read(cx).query_focus(cx),
            Self::Episodes(p) => p.read(cx).query_focus(cx),
        }
    }
}

impl AppRoot {
    /// Goes where `screen` asks.
    fn follow_navigation<V: gpui::EventEmitter<Navigate>>(
        screen: &Entity<V>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(screen, |this, _, Navigate(route), cx| {
            this.navigate(*route, cx);
        })
        .detach();
    }

    /// Shows Discover narrowed as a work page's season, genre or tag asks;
    /// back returns to the page.
    fn follow_discover_links<V: gpui::EventEmitter<OpenDiscover>>(
        screen: &Entity<V>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(screen, |this, _, open: &OpenDiscover, cx| {
            this.discover
                .update(cx, |d, cx| d.show_filtered(open.tab, &open.link, cx));
            this.navigate(Route::Discover, cx);
        })
        .detach();
    }

    /// Opens "Find volumes" when a work page asks.
    fn follow_find<V: gpui::EventEmitter<OpenFindVolumes>>(
        screen: &Entity<V>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            screen,
            window,
            |this, _, open: &OpenFindVolumes, window, cx| {
                this.open_find(open.clone(), window, cx);
            },
        )
        .detach();
    }

    /// Opens "Find volumes" over the work page, searching at once.
    pub fn open_find(
        &mut self,
        open: OpenFindVolumes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.find.is_some() {
            return;
        }
        let service = self.feed_service.clone();
        let s = self.services.read(cx);
        let (store, tracker) = (s.store().cloned(), s.tracker_key().cloned());
        self.find_from.clone_from(&open.from);
        let panel = cx.new(|cx| FindVolumes::new(open, service, store, tracker, window, cx));
        cx.subscribe_in(
            &panel,
            window,
            move |this, _, event: &FindEvent, window, cx| match event {
                FindEvent::Pick(picked) => this.open_files((**picked).clone(), window, cx),
                FindEvent::AddFeed => {
                    this.settings
                        .update(cx, |s, cx| s.show(super::settings::Section::Feeds, cx));
                    this.navigate(Route::Settings, cx);
                    this.leave_find(true, window, cx);
                }
                FindEvent::Close => this.leave_find(false, window, cx),
            },
        )
        .detach();
        self.find = Some((Finder::Volumes(panel), self.history.current()));
        cx.notify();
    }

    /// Opens "Find episodes" when an anime's page asks.
    fn follow_find_episodes<V: gpui::EventEmitter<OpenFindEpisodes>>(
        screen: &Entity<V>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            screen,
            window,
            |this, _, open: &OpenFindEpisodes, window, cx| {
                this.open_find_episodes(open.clone(), window, cx);
            },
        )
        .detach();
    }

    /// Opens "Find episodes" over the work page: the entry's season chain
    /// is read, then the feeds are searched.
    pub fn open_find_episodes(
        &mut self,
        open: OpenFindEpisodes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A one-click Play still picking on its own gives way to what the
        // user asks for now.
        if self.find.is_some() && !self.unattended(cx) {
            return;
        }
        self.close_find(cx);
        let auto = open.auto.is_some();
        let s = self.services.read(cx);
        let chain = s.catalog().cloned().map(|catalog| {
            let read: super::find_episodes::ChainReader = Arc::new(move |id| {
                catalog
                    .season_chain(id)
                    .inspect_err(|e| tracing::debug!("no season chain: {e}"))
                    .ok()
            });
            read
        });
        let backend = EpisodesBackend {
            feeds: self.feed_service.clone(),
            store: s.store().cloned(),
            tracker: s.tracker_key().cloned(),
            chain,
            progress: s.anime_progress(),
        };
        self.find_from.clone_from(&open.from);
        let back = open.from.clone().filter(|_| auto);
        let panel = cx.new(|cx| FindEpisodes::new(open, backend, window, cx));
        // Picking on its own, it is not shown: focus stays where it was.
        if let Some(back) = back {
            window.focus(&back, cx);
        }
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &panel,
            window,
            move |this, _, event: &FindEpisodesEvent, window, cx| match event {
                FindEpisodesEvent::Download(pick) => {
                    this.open_anime_files((**pick).clone(), Mode::Download, window, cx);
                }
                FindEpisodesEvent::Play(pick) => {
                    this.open_anime_files((**pick).clone(), Mode::Play, window, cx);
                }
                FindEpisodesEvent::AddFeed => {
                    this.settings
                        .update(cx, |s, cx| s.show(super::settings::Section::Feeds, cx));
                    this.navigate(Route::Settings, cx);
                    this.leave_find(true, window, cx);
                }
                FindEpisodesEvent::Choose => {
                    if let Some((Finder::Episodes(panel), _)) = &this.find {
                        let focus = panel.read(cx).query_focus(cx);
                        window.focus(&focus, cx);
                    }
                    cx.notify();
                }
                FindEpisodesEvent::Close => this.leave_find(false, window, cx),
            },
        )
        .detach();
        self.find = Some((Finder::Episodes(panel), self.history.current()));
        cx.notify();
    }

    /// Opens the files of a release picked in "Find episodes" in its
    /// place, to download or to play one, as `mode` says.
    fn open_anime_files(
        &mut self,
        pick: EpisodePick,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((Finder::Episodes(panel), _)) = &self.find else {
            return;
        };
        let (request, episodes, have) = {
            let p = panel.read(cx);
            (
                p.request().clone(),
                p.episodes().clone(),
                p.holdings().clone(),
            )
        };
        if mode == Mode::Play {
            // Change opens this list again, by hand, for the episode.
            self.picked_from = Some(OpenFindEpisodes {
                episode: pick.episode.or(request.episode),
                unsure: None,
                auto: None,
                ..request.clone()
            });
        }
        let folder = match mode {
            Mode::Download => Prefs::settings(cx).library.anime_downloads_folder(),
            Mode::Play => crate::settings::stream_cache_root(),
        };
        let backend = Backend::new(
            self.feed_service.clone(),
            self.services.read(cx).download_service().cloned(),
            folder,
        );
        let open = OpenFiles {
            picked: pick.picked,
            have: parser::matching::Holdings::default(),
            work: request.remote,
            local: request.local,
            title: Some(request.title.clone()).filter(|t| !t.trim().is_empty()),
            anime: Some(Box::new(AnimeFiles {
                mode,
                episodes,
                have,
                reading: pick.reading,
                wanted: pick.episode,
                auto: pick.auto && mode == Mode::Play,
            })),
        };
        self.show_files(open, backend, window, cx);
    }

    /// An episode started into the stream cache from "Find episodes":
    /// the dialogs close, and the playback service streams it.
    pub fn play_started(
        &mut self,
        started: PlayStarted,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_find(false, window, cx);
        self.picked = self.picked_from.take().map(|open| (started.download, open));
        let (companions, title) = (started.companions(), started.title(cx));
        let (download, file) = (started.download, started.files.video);
        let release = Some(started.release.clone());
        self.services.update(cx, |s, cx| {
            s.play_stream(download, file, companions, title, release, cx);
        });
        self.play_started = Some(started);
        cx.notify();
    }

    /// Change in the Now playing bar for `target`: the release list it
    /// was picked from opens again, else the one its records give; by
    /// hand.
    fn change_release(
        &mut self,
        target: ChangeTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.change_list(target).cloned() {
            self.open_find_episodes(open, window, cx);
        }
    }

    /// The release list Change opens for `target`, if any.
    fn change_list(&self, target: ChangeTarget) -> Option<&OpenFindEpisodes> {
        let picked = self
            .picked
            .as_ref()
            .filter(|(d, _)| target.download() == Some(*d))
            .map(|(_, open)| open);
        picked.or_else(|| {
            self.changes
                .iter()
                .find(|(t, _)| *t == target)
                .and_then(|(_, open)| open.as_ref())
        })
    }

    /// Works out what the bar may show Change for now: what was worked
    /// out before is kept, the rest read once.
    fn follow_changes(&mut self, cx: &App) -> Vec<ChangeTarget> {
        let s = self.services.read(cx);
        let shown = super::now_playing::change::shown(s);
        let mut before = std::mem::take(&mut self.changes);
        self.changes = shown
            .into_iter()
            .map(|t| match before.iter().position(|(b, _)| *b == t) {
                Some(i) => before.swap_remove(i),
                None => (t, super::now_playing::change::release_list(t, s)),
            })
            .collect();
        self.changes
            .iter()
            .map(|(t, _)| *t)
            .filter(|t| self.change_list(*t).is_some())
            .collect()
    }

    /// Change opens `open` for `download`, as if it were played from it.
    #[cfg(test)]
    pub(crate) fn offer_change(
        &mut self,
        download: domain::ids::DownloadId,
        open: OpenFindEpisodes,
    ) {
        self.picked = Some((download, open));
    }

    /// The last episode started to play from "Find episodes".
    #[must_use]
    pub fn last_play_started(&self) -> Option<&PlayStarted> {
        self.play_started.as_ref()
    }

    /// Ends "Find volumes": focus goes back on the button that opened it
    /// while its page is shown, or to the root when the user `left` it.
    fn leave_find(&mut self, left: bool, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.find_from.take();
        self.close_find(cx);
        match from.filter(|_| !left) {
            Some(button) => window.focus(&button, cx),
            None => window.focus(&self.focus, cx),
        }
    }

    /// Opens the file selection of `picked` in place of "Find volumes",
    /// which comes back when it closes.
    fn open_files(&mut self, picked: Picked, window: &mut Window, cx: &mut Context<Self>) {
        let Some((Finder::Volumes(panel), _)) = &self.find else {
            return;
        };
        let (have, request) = {
            let p = panel.read(cx);
            (p.holdings().clone(), p.request().clone())
        };
        let backend = Backend::new(
            self.feed_service.clone(),
            self.services.read(cx).download_service().cloned(),
            Prefs::settings(cx).library.downloads_folder(),
        );
        let open = OpenFiles {
            picked,
            have,
            work: request.remote,
            local: request.local,
            title: Some(request.title.clone()).filter(|t| !t.trim().is_empty()),
            anime: None,
        };
        self.show_files(open, backend, window, cx);
    }

    /// Shows the file selection of `open` in place of the finder, which
    /// comes back when it closes.
    fn show_files(
        &mut self,
        open: OpenFiles,
        backend: Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button pressed in the finder, before the dialog takes focus.
        let pressed = window.focused(cx);
        let view = cx.new(|cx| FileSelection::new(open, backend, window, cx));
        // One-click Play reads the files unseen: focus stays where it was.
        if view.read(cx).unattended()
            && let Some(back) = &pressed
        {
            window.focus(back, cx);
        }
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &view,
            window,
            |this, _, event: &FilesEvent, window, cx| match event {
                FilesEvent::Close => {
                    let pressed = this.files.take().and_then(|(_, pressed)| pressed);
                    if let Some((panel, _)) = &this.find {
                        let focus = pressed.unwrap_or_else(|| panel.query_focus(cx));
                        window.focus(&focus, cx);
                    }
                    cx.notify();
                }
                FilesEvent::Started(_) => this.leave_find(false, window, cx),
                FilesEvent::Play(started) => {
                    this.play_started((**started).clone(), window, cx);
                }
                FilesEvent::NetworkSettings => {
                    this.settings
                        .update(cx, |s, cx| s.show(super::settings::Section::Network, cx));
                    this.navigate(Route::Settings, cx);
                    this.leave_find(true, window, cx);
                }
            },
        )
        .detach();
        self.files = Some((view, pressed));
        cx.notify();
    }

    /// Closes "Find volumes", stopping its search, and the file selection
    /// over it.
    fn close_find(&mut self, cx: &mut Context<Self>) {
        self.files = None;
        if let Some((panel, _)) = self.find.take() {
            panel.stop(cx);
            cx.notify();
        }
    }

    /// What one-click Play is picking, while it is: the bar says so.
    /// Not what it is asked ahead for the next episode: the card says
    /// that.
    fn finding(&self, cx: &App) -> Option<super::now_playing::Finding> {
        let Some((Finder::Episodes(panel), _)) = &self.find else {
            return None;
        };
        if panel.read(cx).held().is_some() {
            return None;
        }
        self.unattended(cx).then(|| {
            let asked = panel.read(cx).request();
            super::now_playing::Finding {
                title: asked.title.clone(),
                episode: asked.episode,
            }
        })
    }

    /// The release list of the episode after the one playing, when it is
    /// one-click Play's to pick ([`playback::NextSource::Find`]): the list
    /// of the episode playing ([`super::now_playing::change`]), at the
    /// number after it, while the entry's known count has it. Worked
    /// out once per episode.
    fn next_list(&mut self, cx: &App) -> Option<OpenFindEpisodes> {
        use crate::services::playback::NextSource;
        let s = self.services.read(cx);
        let now = s.now_playing()?;
        let episode = now.episode?;
        let next = now.next.as_ref()?;
        if !matches!(next.source, NextSource::Find) {
            return None;
        }
        let key = (episode, next.number);
        if self.next_list.as_ref().is_none_or(|(k, _)| *k != key) {
            let number = next.number.and_then(|n| {
                (domain::library::Number::whole(n.floor()) == Some(n)).then(|| n.floor())
            });
            let list = super::now_playing::change::release_list(ChangeTarget::of(episode), s)
                .and_then(|mut open| {
                    let n = number?;
                    if open.episodes.is_some_and(|total| total > 0 && n > total) {
                        return None;
                    }
                    open.episode = domain::episode::EpisodeNumber::whole(n);
                    Some(open)
                });
            self.next_list = Some((key, list));
        }
        self.next_list.as_ref().and_then(|(_, l)| l.clone())
    }

    /// What one-click Play holds for the next episode, if it was asked
    /// ahead and is still open.
    fn held_ahead(&self, cx: &App) -> Option<super::find_episodes::HeldPick> {
        match &self.find {
            Some((Finder::Episodes(panel), _)) => panel.read(cx).held(),
            _ => None,
        }
    }

    /// Where one-click Play stands for the next episode, for the card.
    fn next_pick(&mut self, cx: &App) -> Option<super::now_playing::next::NextPick> {
        use super::find_episodes::HeldPick;
        use super::now_playing::next::NextPick;
        self.next_list(cx)?;
        Some(match self.held_ahead(cx) {
            None => NextPick::Unasked,
            Some(HeldPick::Looking) => NextPick::Looking,
            Some(HeldPick::Sure) => NextPick::Sure,
            Some(HeldPick::Unsure) => NextPick::Unsure,
        })
    }

    /// The card showed for an episode one-click Play picks: it is asked
    /// now, and holds what it picks. Not while another list or dialog is
    /// open, nor when the user always chooses.
    fn look_ahead(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_some() || self.files.is_some() {
            return;
        }
        let Some(mut open) = self.next_list(cx) else {
            return;
        };
        let prefs = Prefs::play_prefs(cx);
        if prefs.always_choose {
            return;
        }
        open.auto = Some(prefs);
        self.open_find_episodes(open, window, cx);
        if let Some((Finder::Episodes(panel), _)) = &self.find {
            panel.update(cx, |p, _| p.hold());
        }
        cx.notify();
    }

    /// The next episode, one-click Play's to pick, is wanted now: to
    /// `play` it, what was picked ahead plays (or plays once found), else
    /// one-click Play picks now; or, not to play it, its release list
    /// opens by hand.
    fn find_next(&mut self, play: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.held_ahead(cx).is_some()
            && let Some((Finder::Episodes(panel), _)) = &self.find
        {
            if play {
                panel.update(cx, super::find_episodes::FindEpisodes::let_go);
            } else {
                panel.update(cx, FindEpisodes::choose_by_hand);
            }
            cx.notify();
            return;
        }
        let Some(mut open) = self.next_list(cx) else {
            return;
        };
        let prefs = Prefs::play_prefs(cx);
        open.auto = (play && !prefs.always_choose).then_some(prefs);
        self.open_find_episodes(open, window, cx);
    }

    /// One-click Play is picking a release or reading its files on its
    /// own: neither dialog is shown.
    #[must_use]
    pub fn unattended(&self, cx: &App) -> bool {
        match (&self.files, &self.find) {
            (Some((files, _)), _) => files.read(cx).unattended(),
            (None, Some((Finder::Episodes(panel), _))) => panel.read(cx).picking(),
            _ => false,
        }
    }

    /// The open file selection, for tests.
    #[must_use]
    pub fn file_selection(&self) -> Option<&Entity<FileSelection>> {
        self.files.as_ref().map(|(view, _)| view)
    }

    /// The open "Find volumes", for tests.
    #[must_use]
    pub fn find_volumes(&self) -> Option<&Entity<FindVolumes>> {
        match &self.find {
            Some((Finder::Volumes(p), _)) => Some(p),
            _ => None,
        }
    }

    /// The open "Find episodes", for tests.
    #[must_use]
    pub fn find_episodes(&self) -> Option<&Entity<FindEpisodes>> {
        match &self.find {
            Some((Finder::Episodes(p), _)) => Some(p),
            _ => None,
        }
    }

    /// Builds the screens and focuses the root, so shortcuts work at once.
    #[allow(clippy::too_many_lines)] // One screen after another, then the wiring.
    pub fn new(
        images: Entity<ImageCache>,
        services: Entity<Services>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inbox = cx.new(|_| LinkInbox::default());
        // What is trending, read once and shared by the screens showing it.
        let trending = cx.new(|cx| Trending::new(services.clone(), cx));
        let home = cx.new(|cx| {
            HomeView::with_trending(
                services.clone(),
                images.clone(),
                trending.clone(),
                window,
                cx,
            )
        });
        let library = cx.new(|cx| LibraryView::new(services.clone(), images.clone(), cx));
        let schedule = cx.new(|cx| ScheduleView::new(services.clone(), images.clone(), cx));
        let discover = cx.new(|cx| {
            let mut d = DiscoverView::new(services.clone(), images.clone(), cx);
            d.share_trending(trending.clone(), cx);
            d
        });
        let downloads = cx.new(|cx| DownloadsView::new(services.clone(), cx));
        Self::follow_navigation(&downloads, cx);
        let remote_work = cx.new(|cx| RemoteWorkView::new(services.clone(), images.clone(), cx));
        cx.subscribe(&remote_work, |this, _, _: &Back, cx| this.back(cx))
            .detach();
        cx.subscribe_in(
            &remote_work,
            window,
            |this, _, open: &OpenEntryDialog, window, cx| {
                this.open_entry_dialog(open.clone(), window, cx);
            },
        )
        .detach();
        Self::follow_navigation(&remote_work, cx);
        Self::follow_discover_links(&remote_work, cx);
        Self::follow_find(&remote_work, window, cx);
        Self::follow_find_episodes(&remote_work, window, cx);
        let work = cx.new(|cx| WorkView::new(services.clone(), images.clone(), cx));
        let activity = cx.new(|cx| ActivityIndicator::new(services.clone(), images.clone(), cx));
        Self::follow_navigation(&activity, cx);
        cx.subscribe_in(
            &activity,
            window,
            |this, _, event: &ActivityEvent, window, cx| {
                if *event == ActivityEvent::ReviewConflicts {
                    this.open_conflicts(window, cx);
                }
                if let ActivityEvent::ToggleDownload(id) = *event {
                    this.toggle_download(id, cx);
                }
                if *event == ActivityEvent::SeeChanges {
                    // Waiting and refused changes are listed with the sync.
                    this.settings
                        .update(cx, |s, cx| s.show(super::settings::Section::Tracker, cx));
                    this.navigate(Route::Settings, cx);
                }
            },
        )
        .detach();
        let sidebar = cx.new(|cx| Sidebar::new(activity.clone(), cx));
        Self::follow_navigation(&sidebar, cx);
        let now_playing = cx.new(|cx| super::now_playing::NowPlayingBar::new(services.clone(), cx));
        cx.subscribe_in(
            &now_playing,
            window,
            |this, _, event: &super::now_playing::NowPlayingEvent, window, cx| match event {
                super::now_playing::NowPlayingEvent::Change(target) => {
                    this.change_release(*target, window, cx);
                }
                // The bar showed one-click Play picking: what it picks
                // is given up, or its list shown, even if it has just
                // ended. Cancel goes with the bar's look: focus goes
                // back as when the dialog closes.
                super::now_playing::NowPlayingEvent::CancelFind => {
                    if let Some((Finder::Episodes(_), _)) = &this.find {
                        this.leave_find(false, window, cx);
                    }
                }
                super::now_playing::NowPlayingEvent::MiniPlayer => {
                    this.mini.toggle();
                    cx.notify();
                }
                super::now_playing::NowPlayingEvent::ChooseInstead => {
                    if let Some((Finder::Episodes(panel), _)) = &this.find {
                        this.files = None;
                        panel.update(cx, FindEpisodes::choose_by_hand);
                    }
                }
                super::now_playing::NowPlayingEvent::ToggleFullscreen => {
                    this.toggle_video_fullscreen(window, cx);
                }
                super::now_playing::NowPlayingEvent::LookAhead => this.look_ahead(window, cx),
                super::now_playing::NowPlayingEvent::PlayNext => this.find_next(true, window, cx),
                super::now_playing::NowPlayingEvent::FindNext => this.find_next(false, window, cx),
                super::now_playing::NowPlayingEvent::DropAhead => {
                    if this.held_ahead(cx).is_some() {
                        this.close_find(cx);
                    }
                }
            },
        )
        .detach();
        // Whether the bar may hide over the video follows its hover and
        // its menus.
        cx.observe(&now_playing, |_, _, cx| cx.notify()).detach();
        // The mini reader sits beside the sidebar's edge, which moves
        // while the sidebar folds or opens.
        cx.observe(&sidebar, |this, _, cx| {
            if this.reading.read(cx).presentation(cx) == Some(Presentation::Mini) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(&sidebar, window, |this, _, _: &OpenPalette, window, cx| {
            this.toggle_palette(window, cx);
        })
        .detach();
        let reading = cx.new(|cx| Reading::new(services.clone(), images.clone(), cx));
        let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
        let login = cx.new(|cx| {
            LoginView::new(account.clone(), services.clone(), cx).with_images(images.clone(), cx)
        });
        let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let feed_service = cx
            .try_global::<FeedsService>()
            .cloned()
            .unwrap_or_else(FeedsService::detached);
        let feeds = cx.new(|cx| FeedsView::new(feed_service.clone(), cx));
        let settings = cx.new(|cx| {
            SettingsView::new(services.clone(), login.clone(), folders.clone(), feeds, cx)
        });
        let first_run = cx.new(|cx| {
            FirstRunView::new(
                services.clone(),
                account.clone(),
                folders,
                login.clone(),
                cx,
            )
        });
        cx.subscribe_in(&first_run, window, |this, _, _: &Finished, window, cx| {
            this.history = History::default();
            this.sync_screen(cx);
            window.focus(&this.focus, cx);
            cx.notify();
        })
        .detach();
        cx.observe_in(&services, window, |this, services, window, cx| {
            let needed = services.read(cx).mpv_needed();
            if needed != this.mpv_needed_seen {
                this.mpv_needed_seen = needed;
                this.open_mpv_needed(window, cx);
            }
            this.follow_mpv_needed(window, cx);
            cx.notify();
        })
        .detach();
        Self::follow_navigation(&home, cx);
        // "View all" of Home's "Trending now": Discover's trending list,
        // nothing narrowing it, on the tab it shows. The Navigate the
        // screen sends next shows it.
        cx.subscribe(&home, |this, _, _: &OpenTrending, cx| {
            this.discover.update(cx, DiscoverView::show_trending);
        })
        .detach();
        // "Show all" of Home's "Anime in progress" and "Manga in progress":
        // the Library on that tab's list being watched or read. The
        // Navigate the screen sends next shows it.
        cx.subscribe(&home, |this, _, OpenInProgress(tab), cx| {
            let tab = *tab;
            this.library.update(cx, |library, cx| {
                library.select_list(tab, ListSel::Status(tracker::ListStatus::Current), cx);
            });
        })
        .detach();
        Self::follow_navigation(&library, cx);
        Self::follow_navigation(&schedule, cx);
        Self::follow_navigation(&discover, cx);
        cx.subscribe_in(
            &library,
            window,
            |this, _, request: &OpenListDialog, window, cx| {
                this.open_dialog(request.clone(), window, cx);
            },
        )
        .detach();
        Self::follow_navigation(&work, cx);
        Self::follow_discover_links(&work, cx);
        Self::follow_find(&work, window, cx);
        Self::follow_find_episodes(&work, window, cx);
        cx.subscribe(&work, |this, _, _: &Back, cx| this.back(cx))
            .detach();
        // What the page plays now wins over a one-click Play still
        // picking on its own, whose pick would replace it.
        cx.subscribe(&work, |this, _, _: &super::work::PlayingHere, cx| {
            if this.unattended(cx) {
                this.close_find(cx);
            }
        })
        .detach();
        // Play on the page with no usable mpv: the dialog says what to do.
        cx.subscribe_in(
            &work,
            window,
            |this, _, _: &super::work::MpvNeeded, window, cx| {
                this.open_mpv_needed(window, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &work,
            window,
            |this, _, open: &OpenEntryDialog, window, cx| {
                this.open_entry_dialog(open.clone(), window, cx);
            },
        )
        .detach();
        Self::wire_reading(&reading, &work, cx);
        cx.subscribe(&inbox, |this, _, event: &LinkEvent, cx| match *event {
            // The first run shows the account panel itself.
            LinkEvent::Arrived(UriTarget::Auth) if Prefs::settings(cx).first_run.is_none() => {
                this.navigate(Route::Login, cx);
            }
            LinkEvent::Arrived(_) => {}
            LinkEvent::Rejected(err) => {
                this.notice = Some(err);
                cx.notify();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // A control that had focus can leave the screen (a cover card that
        // opened its work); the root takes focus back, so the window's keys
        // keep working.
        // Inside a modal, its own box takes it.
        cx.on_focus_lost(window, |this, window, cx| {
            let target = window
                .focus_lost_restore_target(cx)
                .unwrap_or_else(|| this.focus.clone());
            window.focus(&target, cx);
        })
        .detach();
        let mut this = Self {
            history: History::default(),
            focus,
            services,
            home,
            schedule,
            library,
            discover,
            downloads,
            work,
            remote_work,
            reading,
            login,
            account,
            settings,
            first_run,
            trending,
            inbox,
            dialog: None,
            conflicts: None,
            mpv_needed: None,
            mpv_needed_seen: 0,
            entry_dialog: None,
            find: None,
            find_from: None,
            files: None,
            feed_service,
            play_started: None,
            picked_from: None,
            picked: None,
            changes: Vec::new(),
            next_list: None,
            undo: None,
            palette: None,
            images,
            palette_return: None,
            focus_root: false,
            focus_reader: false,
            notice: None,
            activity,
            sidebar,
            now_playing,
            video_hole: super::video_area::Hole::default(),
            chrome: video_mode::VideoChrome::new(cx.background_executor().now()),
            mini: super::mini_player::MiniPlayer::default(),
        };
        // Home starts hidden behind the first run.
        this.sync_screen(cx);
        this
    }

    /// Opens chapters the work page asks for, and follows the reading
    /// session: focus, Home's autoplay, redraws.
    fn wire_reading(reading: &Entity<Reading>, work: &Entity<WorkView>, cx: &mut Context<Self>) {
        cx.subscribe(work, |this, _, read: &ReadChapter, cx| {
            this.dismiss_palette(cx);
            let key = WorkKey::Local(read.work);
            this.reading
                .update(cx, |r, cx| r.open(key, Some(read.chapter), cx));
        })
        .detach();
        cx.observe(reading, |_, _, cx| cx.notify()).detach();
        cx.subscribe(reading, |this, _, event: &ReadingEvent, cx| {
            match event {
                ReadingEvent::Focus => this.focus_reader = true,
                ReadingEvent::Release => this.focus_root = true,
            }
            this.sync_seen(cx);
            cx.notify();
        })
        .detach();
    }

    /// The history, for tests and the window title.
    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// The sign-in flow, for tests.
    #[must_use]
    pub fn account(&self) -> &Entity<Account> {
        &self.account
    }

    /// The open dialog, for tests.
    #[must_use]
    pub fn dialog(&self) -> Option<&Entity<ListDialog>> {
        self.dialog.as_ref()
    }

    /// The open command palette, for tests.
    #[must_use]
    pub fn palette(&self) -> Option<&Entity<Palette>> {
        self.palette.as_ref()
    }

    /// The Now playing bar.
    #[must_use]
    pub fn now_playing(&self) -> &Entity<super::now_playing::NowPlayingBar> {
        &self.now_playing
    }

    /// The activity indicator.
    #[must_use]
    pub fn activity(&self) -> &Entity<ActivityIndicator> {
        &self.activity
    }

    /// The reading session, for tests.
    #[must_use]
    pub fn reading(&self) -> &Entity<Reading> {
        &self.reading
    }

    /// The sidebar, for tests.
    #[cfg(test)]
    pub(crate) fn sidebar(&self) -> &Entity<Sidebar> {
        &self.sidebar
    }

    /// Opens a list dialog as a screen would ask, for tests.
    #[cfg(test)]
    pub(crate) fn open_list_dialog(
        &mut self,
        request: OpenListDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_dialog(request, window, cx);
    }

    /// The library screen, for tests.
    #[cfg(test)]
    pub(crate) fn library_view(&self) -> &Entity<LibraryView> {
        &self.library
    }

    /// Home, for tests.
    #[cfg(test)]
    pub(crate) fn home_view(&self) -> &Entity<HomeView> {
        &self.home
    }

    /// The work page, for tests.
    #[must_use]
    pub fn work_view(&self) -> &Entity<WorkView> {
        &self.work
    }

    /// The schedule screen, for tests.
    #[must_use]
    pub fn schedule_view(&self) -> &Entity<ScheduleView> {
        &self.schedule
    }

    /// The settings screen, for tests.
    #[must_use]
    pub fn settings_view(&self) -> &Entity<SettingsView> {
        &self.settings
    }

    /// The shared trending list, for the screens that show it: Home's
    /// row, and Discover's trending views start from it.
    #[must_use]
    pub fn trending(&self) -> &Entity<Trending> {
        &self.trending
    }

    /// The Discover screen, for tests.
    #[must_use]
    pub fn discover_view(&self) -> &Entity<DiscoverView> {
        &self.discover
    }

    fn open_dialog(
        &mut self,
        request: OpenListDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let services = self.services.clone();
        let dialog = cx.new(|cx| ListDialog::new(services, request, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &DialogEvent, window, cx| {
                if let DialogEvent::Created { kind, name } = event {
                    let tab = convert::remote_tab(*kind);
                    let list = ListSel::Custom(name.clone());
                    this.library
                        .update(cx, |l, cx| l.select_list(tab, list, cx));
                }
                this.dialog = None;
                window.focus(&this.focus, cx);
                cx.notify();
            },
        )
        .detach();
        self.dialog = Some(dialog);
        cx.notify();
    }

    /// Opens the "mpv needed" dialog, for the player's state now.
    fn open_mpv_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use super::settings::player::{MpvNeeded, MpvNeededEvent};
        if self.mpv_needed.is_some() {
            return;
        }
        let state = crate::services::mpv::MpvState::from_player(
            self.services.read(cx).player_state(),
            None,
        );
        let dialog = cx.new(|cx| MpvNeeded::new(state, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &MpvNeededEvent, window, cx| {
                if *event == MpvNeededEvent::CheckAgain {
                    this.services.update(cx, |s, cx| {
                        s.recheck_player(crate::services::Recheck::Asked, cx)
                    });
                    this.follow_mpv_needed(window, cx);
                    return;
                }
                this.mpv_needed = None;
                if *event == MpvNeededEvent::OpenSettings {
                    this.settings
                        .update(cx, |s, cx| s.show(super::settings::Section::Player, cx));
                    this.navigate(Route::Settings, cx);
                }
                window.focus(&this.focus, cx);
                cx.notify();
            },
        )
        .detach();
        self.mpv_needed = Some(dialog);
        cx.notify();
    }

    /// The "mpv needed" dialog follows a new look for mpv: it closes once
    /// mpv is found, else shows what the look found.
    fn follow_mpv_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.mpv_needed.clone() else {
            return;
        };
        let state = crate::services::mpv::MpvState::from_player(
            self.services.read(cx).player_state(),
            None,
        );
        if state.is_ready() {
            self.mpv_needed = None;
            window.focus(&self.focus, cx);
            cx.notify();
        } else {
            dialog.update(cx, |d, cx| d.set_state(state, cx));
        }
    }

    /// Opens the dialog of changes made on both sides.
    pub fn open_conflicts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.conflicts.is_some() {
            return;
        }
        let services = self.services.clone();
        let dialog = cx.new(|cx| ConflictDialog::new(services, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, ConflictEvent::Close, window, cx| {
                this.conflicts = None;
                // Back where the dialog was opened from.
                let chip = this.activity.read(cx).focus_handle().clone();
                window.focus(&chip, cx);
                cx.notify();
            },
        )
        .detach();
        self.conflicts = Some(dialog);
        cx.notify();
    }

    /// Opens the "Edit entry" dialog of the work `open` names, when its
    /// entry can be edited now.
    pub fn open_entry_dialog(
        &mut self,
        open: OpenEntryDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = open.key;
        let s = self.services.read(cx);
        if self.entry_dialog.is_some() || s.can_edit(key).is_err() {
            return;
        }
        let Some(view) = s.entry_view(key).filter(|v| v.listed) else {
            return;
        };
        let request = EditRequest {
            title: open.title.clone(),
            tab: convert::remote_tab(key.kind),
            cover: open.cover,
            values: view.values,
            facts: view.facts,
            format: view.format,
            available: view.lists,
        };
        let images = self.images.clone();
        let dialog = cx.new(|cx| EntryDialog::new(request, images, window, cx));
        let title = open.title;
        cx.subscribe_in(
            &dialog,
            window,
            move |this, dialog, event: &EntryDialogEvent, window, cx| {
                match event {
                    EntryDialogEvent::Close => {}
                    EntryDialogEvent::Save(draft) => {
                        if let Err(why) = this.save_entry(key, dialog, draft, cx) {
                            if let Some(why) = why {
                                dialog.update(cx, |d, cx| d.refuse(why, cx));
                            }
                            return;
                        }
                    }
                    EntryDialogEvent::Delete => {
                        let deleted = this.services.update(cx, |s, cx| s.delete_entry(key, cx));
                        if let Ok(until) = deleted {
                            let left = until
                                .duration_since(std::time::SystemTime::now())
                                .unwrap_or_default();
                            this.show_undo(key, deleted_text(&title, cx), left, window, cx);
                        }
                    }
                }
                this.entry_dialog = None;
                if this.undo.is_none() {
                    window.focus(&this.focus, cx);
                }
                cx.notify();
            },
        )
        .detach();
        self.entry_dialog = Some((dialog, key));
        cx.notify();
    }

    /// Sends what it takes to leave `key` as `draft`, the dialog's final
    /// state. `Err` keeps the dialog open: with the reason to show, or
    /// `None` when the dialog now asks which progress to keep.
    fn save_entry(
        &mut self,
        key: tracker::sync::WorkKey,
        dialog: &Entity<EntryDialog>,
        draft: &domain::entry::EntryValues,
        cx: &mut Context<Self>,
    ) -> Result<(), Option<&'static str>> {
        let s = self.services.read(cx);
        if let Err(blocked) = s.can_edit(key) {
            return Err(Some(
                entry_header::Blocked::of(blocked)
                    .map_or("entry-blocked-not-listed", entry_header::Blocked::reason),
            ));
        }
        let Some(view) = s
            .entry_view(key)
            .filter(|v| v.listed && v.deleting.is_none())
        else {
            return Err(Some("entry-blocked-not-listed"));
        };
        let base = dialog.read(cx).base().clone();
        let fresh = view.values;
        // Both moved the progress, to different counts: the user picks.
        if draft.progress != base.progress
            && fresh.progress != base.progress
            && fresh.progress != draft.progress
        {
            dialog.update(cx, |d, cx| d.ask_progress(fresh.progress, cx));
            return Err(None);
        }
        let goal = entry_model::target(&fresh, &base, draft);
        let plan = match entry_model::today() {
            Some(today) => entry_model::plan(&fresh, &goal, view.facts, today),
            None => entry_model::changes(&fresh, &goal),
        };
        self.services.update(cx, |s, cx| {
            for change in &plan {
                s.edit_entry(key, change, cx)
                    .map_err(|why| Some(entry_host::refusal_message(&why)))?;
            }
            Ok(())
        })
    }

    /// Offers to take back the removal of `key` for `left`.
    fn show_undo(
        &mut self,
        key: tracker::sync::WorkKey,
        text: SharedString,
        left: std::time::Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bar = cx.new(|cx| UndoBar::new(key, text, left, cx));
        cx.subscribe_in(
            &bar,
            window,
            |this, bar, event: &UndoEvent, window, cx| match *event {
                UndoEvent::Undo(key) => {
                    this.services.update(cx, |s, cx| s.undo_delete(key, cx));
                }
                UndoEvent::Gone => {
                    if this.undo.as_ref() == Some(bar) {
                        // Focus on Undo goes back to the screen with it.
                        if bar.read(cx).focused(window) {
                            window.focus(&this.focus, cx);
                        }
                        this.undo = None;
                        cx.notify();
                    }
                }
            },
        )
        .detach();
        bar.update(cx, |b, cx| b.focus(window, cx));
        self.undo = Some(bar);
        cx.notify();
    }

    /// The open "Edit entry" dialog, for tests.
    #[must_use]
    pub fn entry_dialog(&self) -> Option<&Entity<EntryDialog>> {
        self.entry_dialog.as_ref().map(|(d, _)| d)
    }

    /// The undo line of the last removal, for tests.
    #[must_use]
    pub fn undo_bar(&self) -> Option<&Entity<UndoBar>> {
        self.undo.as_ref()
    }

    /// The open conflicts dialog, for tests.
    #[must_use]
    pub fn conflict_dialog(&self) -> Option<&Entity<ConflictDialog>> {
        self.conflicts.as_ref()
    }

    /// Opens the command palette over whatever is on screen, or closes it.
    pub fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        self.palette_return = window.focused(cx);
        let services = self.services.clone();
        let images = self.images.clone();
        let palette = cx.new(|cx| Palette::new(&services, images, window, cx));
        cx.subscribe_in(
            &palette,
            window,
            |this, _, event: &PaletteEvent, window, cx| match *event {
                // A new screen takes focus; the old one's control is gone.
                PaletteEvent::Open(route) if route != this.history.current() => {
                    this.navigate(route, cx);
                }
                _ => this.close_palette(window, cx),
            },
        )
        .detach();
        self.palette = Some(palette);
        cx.notify();
    }

    /// Closes the palette and puts focus back where it was.
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.take() else {
            return;
        };
        palette.update(cx, |p, _| p.release());
        let back = self
            .palette_return
            .take()
            .unwrap_or_else(|| self.focus.clone());
        window.focus(&back, cx);
        cx.notify();
    }

    /// Closes the palette because the screen changes under it: focus goes
    /// to the root, as the screen it came from is gone. The focus moves at
    /// the next frame, which has the window.
    fn dismiss_palette(&mut self, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.take() else {
            return;
        };
        palette.update(cx, |p, _| p.release());
        self.palette_return = None;
        self.focus_root = true;
        cx.notify();
    }

    /// What the work page's back button says: the screen behind it.
    fn back_label(&self, cx: &mut Context<Self>) -> SharedString {
        match self.history.previous() {
            Some(Route::Library) | None => self.library.read(cx).back_label(cx),
            Some(Route::Home) => cx.t("nav-home"),
            Some(Route::Discover) => cx.t("nav-discover"),
            Some(Route::Schedule) => cx.t("nav-schedule"),
            Some(Route::Downloads) => cx.t("nav-downloads"),
            Some(Route::Settings) => cx.t("nav-settings"),
            Some(Route::Login) => cx.t("nav-account"),
            Some(Route::Work(_) | Route::Reader(_)) => cx.t("nav-back"),
        }
    }

    /// Tells Home, the Schedule, Discover and the tracker's work page
    /// whether they are seen: on top, with neither the first run nor the
    /// full reader over them.
    fn sync_seen(&mut self, cx: &mut Context<Self>) {
        let uncovered = Prefs::settings(cx).first_run.is_none() && !self.reader_full(cx);
        let home = self.history.current() == Route::Home && uncovered;
        self.home.update(cx, |h, cx| h.set_visible(home, cx));
        let schedule = self.history.current() == Route::Schedule && uncovered;
        self.schedule
            .update(cx, |s, cx| s.set_visible(schedule, cx));
        let discover = self.history.current() == Route::Discover && uncovered;
        self.discover
            .update(cx, |d, cx| d.set_visible(discover, cx));
        let downloads = self.history.current() == Route::Downloads && uncovered;
        self.downloads
            .update(cx, |d, cx| d.set_visible(downloads, cx));
        let (remote, work) = match self.history.current() {
            Route::Work(key) => {
                let remote = self.remote_only(key, cx).is_some();
                (remote && uncovered, !remote && uncovered)
            }
            _ => (false, false),
        };
        self.remote_work
            .update(cx, |w, cx| w.set_visible(remote, cx));
        self.work.update(cx, |w, cx| w.set_visible(work, cx));
    }

    /// Tells the screen now on top what it shows.
    fn sync_screen(&mut self, cx: &mut Context<Self>) {
        // The library's covers are loaded ahead only while it is shown.
        if self.history.current() != Route::Library {
            self.images.update(cx, |images, _| images.cancel_prefetch());
        }
        // "Find volumes" belongs to the page it was opened on: leaving it
        // stops the search.
        if self
            .find
            .as_ref()
            .is_some_and(|(_, on)| *on != self.history.current())
        {
            self.close_find(cx);
        }
        // The feed editor is a modal of the settings screen: left open on
        // another screen, it would hold Tab where nothing is drawn.
        if self.history.current() == Route::Settings {
            self.settings.update(cx, SettingsView::shown);
        } else {
            let feeds = self.settings.read(cx).feeds().clone();
            feeds.update(cx, FeedsView::close_editor);
        }
        // Opened first, then told it is shown: shown first, a page would
        // start again the reads of the work it had open before.
        if let Route::Work(work) = self.history.current() {
            let label = self.back_label(cx);
            if let Some(remote) = self.remote_only(work, cx) {
                let label = label.clone();
                self.remote_work
                    .update(cx, |w, cx| w.open(remote, label, cx));
            }
            self.work.update(cx, |w, cx| w.open(work, label, cx));
        }
        self.sync_seen(cx);
    }

    /// The tracker work behind `key` when it is not in the library or the
    /// lists: it gets the read-only page.
    fn remote_only(&self, key: WorkKey, cx: &gpui::App) -> Option<tracker::sync::WorkKey> {
        let WorkKey::Remote(remote) = key else {
            return None;
        };
        let s = self.services.read(cx);
        lib::find(s.local(), s.remote(), key)
            .is_none()
            .then_some(remote)
    }

    /// Shows `route`. The reader is not a screen of the history: it opens
    /// over the screen, and a full one ends when another screen is asked
    /// for. Docked or mini, it stays while the user browses.
    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.dismiss_palette(cx);
        if let Route::Reader(work) = route {
            self.reading.update(cx, |r, cx| r.open(work, None, cx));
            return;
        }
        self.leave_full_reader(cx);
        self.video_to_mini(cx);
        if self.history.navigate(route) {
            self.sync_screen(cx);
            cx.notify();
        }
    }

    /// A page was asked for while the video fills the content column:
    /// the video goes to the mini player, so the page shows. Asked for
    /// again, the page it covered shows too.
    fn video_to_mini(&mut self, cx: &mut Context<Self>) {
        if self.mini.mode() == super::mini_player::Mode::Full && self.video(cx).is_some() {
            self.mini.navigated();
            cx.notify();
        }
    }

    /// Whether the reader covers the window.
    fn reader_full(&self, cx: &gpui::App) -> bool {
        self.reading.read(cx).covers(cx)
    }

    /// Ends a full reader, saving its progress: the user asked for a screen
    /// it would cover.
    fn leave_full_reader(&mut self, cx: &mut Context<Self>) {
        if self.reader_full(cx) {
            self.reading.update(cx, Reading::end);
        }
    }

    /// Esc: closes the full reader, or the docked one while the app itself
    /// has focus. The palette, a dialog and fields keep the key.
    fn close_reading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let docked = self.reading.read(cx).presentation(cx) == Some(Presentation::Docked);
        let app_focused = window.focused(cx).is_none_or(|f| f == self.focus);
        if self.palette.is_none()
            && self.dialog.is_none()
            && (self.reader_full(cx) || (docked && app_focused))
        {
            self.reading.update(cx, Reading::end);
        } else {
            cx.propagate();
        }
    }

    /// Ctrl B: folds or opens the sidebar, unless the palette, a dialog
    /// or the full reader covers it; then the key goes on.
    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() && self.dialog.is_none() && !self.reader_full(cx) {
            self.sidebar.update(cx, |s, cx| s.toggle(window, cx));
        } else {
            cx.propagate();
        }
    }

    pub(crate) fn back(&mut self, cx: &mut Context<Self>) {
        self.dismiss_palette(cx);
        if self.reader_full(cx) {
            // Back from the full reader is the screen under it.
            self.reading.update(cx, Reading::end);
            return;
        }
        if self.history.back() {
            self.video_to_mini(cx);
            self.sync_screen(cx);
            cx.notify();
        }
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        self.dismiss_palette(cx);
        self.leave_full_reader(cx);
        if self.history.forward() {
            self.video_to_mini(cx);
            self.sync_screen(cx);
            cx.notify();
        }
    }

    /// Handles what the instance handoff delivers.
    pub fn handle_instance_event(
        &mut self,
        event: InstanceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InstanceEvent::Activate { activation_token } => {
                raise(window, activation_token.as_deref());
            }
            InstanceEvent::Open {
                uris,
                rejected,
                activation_token,
            } => {
                // Targets only: the links themselves may carry a token.
                let targets: Vec<_> = uris.iter().map(AppUri::target).collect();
                tracing::info!(?targets, refused = rejected.len(), "links received");
                raise(window, activation_token.as_deref());
                self.inbox
                    .update(cx, |inbox, cx| inbox.receive(uris, &rejected, cx));
            }
            InstanceEvent::Action { name } => {
                tracing::info!("ignored desktop action {name:?}: none are exported");
            }
        }
    }

    fn notice_bar(err: UriError, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let reason = cx.t(match err {
            UriError::TooLong => "link-error-too-long",
            UriError::BadCharacter => "link-error-bad-character",
            UriError::WrongScheme => "link-error-wrong-scheme",
            UriError::UnknownHost => "link-error-unknown-host",
            UriError::UnexpectedPath => "link-error-unexpected-path",
        });
        let mut args = FluentArgs::new();
        args.set("reason", reason.to_string());
        div()
            .flex()
            .items_center()
            .justify_between()
            .px(theme.spacing.lg)
            .py(theme.spacing.sm)
            .bg(theme.colors.surface_raised)
            .text_color(theme.colors.text)
            .child(cx.t_args("notice-link-rejected", &args))
            .child(button(
                "notice-dismiss",
                cx.t("notice-dismiss"),
                false,
                cx,
                cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                }),
            ))
    }

    /// The undo line, the "Edit entry" dialog and the conflicts dialog,
    /// over the screen.
    fn dialog_layers(
        &self,
        d: gpui::Stateful<gpui::Div>,
        theme: &Theme,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let files = self.files.as_ref().map(|(view, _)| view.clone());
        let shown = self.find.clone().filter(|_| !self.unattended(cx));
        d.when_some(shown, |d, (panel, _)| {
            let backdrop = div()
                .id("find-backdrop")
                .debug_selector(|| "find-backdrop".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(theme.layout.page_pad.0)
                .bg(theme.colors.backdrop)
                .occlude();
            // The file selection takes the panel's place.
            d.child(match (files, panel) {
                (Some(files), _) => backdrop.child(files),
                (None, Finder::Volumes(panel)) => backdrop.child(panel),
                (None, Finder::Episodes(panel)) => backdrop.child(panel),
            })
        })
        .when_some(self.entry_dialog.clone(), |d, (dialog, _)| {
            d.child(
                div()
                    .id("entry-dialog-backdrop")
                    .debug_selector(|| "entry-dialog-backdrop".into())
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.layout.page_pad.0)
                    .bg(theme.colors.backdrop)
                    .occlude()
                    .child(dialog),
            )
        })
        .when_some(self.mpv_needed.clone(), |d, dialog| {
            d.child(
                div()
                    .id("mpv-needed-backdrop")
                    .debug_selector(|| "mpv-needed-backdrop".into())
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.layout.page_pad.0)
                    .bg(theme.colors.backdrop)
                    .occlude()
                    .child(dialog),
            )
        })
        .when_some(self.conflicts.clone(), |d, dialog| {
            d.child(
                div()
                    .id("conflict-backdrop")
                    .debug_selector(|| "conflict-backdrop".into())
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.layout.page_pad.0)
                    .bg(theme.colors.backdrop)
                    .occlude()
                    .child(dialog),
            )
        })
    }

    /// The undo line, over the screen it belongs to: centred at its foot,
    /// or at its top while the mini reader rests in a bottom corner or
    /// the mini player shows, so it never covers the card, the video, the
    /// sidebar or its activity. Dialogs and the reader draw over it.
    fn undo_layer(&self, theme: &Theme, cx: &gpui::App) -> Option<gpui::Div> {
        let bar = self.undo.clone()?;
        let video_low =
            self.mini.mode() == super::mini_player::Mode::Mini && self.video(cx).is_some();
        let mini_low = video_low
            || self.reading.read(cx).view().is_some_and(|v| {
                let v = v.read(cx);
                v.presentation() == crate::reader_view::Presentation::Mini
                    && matches!(
                        v.corner(),
                        crate::reader_view::Corner::BottomLeft
                            | crate::reader_view::Corner::BottomRight
                    )
            });
        let layer = div()
            .debug_selector(|| "entry-undo-layer".into())
            .absolute()
            .left_0()
            .right_0()
            .px(theme.layout.page_pad.0)
            .flex()
            .justify_center()
            .child(bar);
        Some(if mini_low {
            layer.top(theme.spacing.xl)
        } else {
            layer.bottom(theme.spacing.xl)
        })
    }

    /// The command palette over its backdrop.
    fn palette_overlay(
        palette: Entity<Palette>,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("palette-backdrop")
            .debug_selector(|| "palette-backdrop".into())
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(super::palette::palette_top(window))
            .px(theme.layout.page_pad.0)
            .bg(theme.colors.backdrop)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
            )
            // The backdrop hides the root's own listeners.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| this.back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| this.forward(cx)),
            )
            .child(palette)
    }
}

impl AppRoot {
    /// Pauses or resumes the download the activity popover's button is
    /// on, off the UI thread.
    fn toggle_download(&mut self, id: u64, cx: &mut Context<Self>) {
        let s = self.services.read(cx);
        let (Some(service), Some(download)) = (
            s.download_service().cloned(),
            s.downloads().iter().find(|d| d.id == id).cloned(),
        ) else {
            return;
        };
        let Ok(raw) = i64::try_from(id) else {
            return;
        };
        let id = domain::ids::DownloadId::from_raw(raw);
        cx.background_spawn(async move {
            let result = if download.paused {
                service.resume(id)
            } else {
                service.pause(id)
            };
            if let Err(e) = result {
                tracing::info!("cannot pause or resume {id}: {e}");
            }
        })
        .detach();
    }

    /// The downloads screen, for tests.
    #[cfg(test)]
    pub(crate) fn downloads_view(&self) -> &Entity<DownloadsView> {
        &self.downloads
    }

    /// The screen on top, cached so that the sidebar's hover does not
    /// draw it again.
    fn screen(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.history.current() {
            Route::Home => cached(&self.home),
            Route::Schedule => cached(&self.schedule),
            Route::Library => cached(&self.library),
            Route::Discover => cached(&self.discover),
            Route::Downloads => cached(&self.downloads),
            Route::Work(key) if self.remote_only(key, cx).is_some() => cached(&self.remote_work),
            Route::Work(_) => cached(&self.work),
            // Never in the history: the reader opens over the screen.
            Route::Reader(_) => gpui::Empty.into_any_element(),
            Route::Settings => cached(&self.settings),
            Route::Login => super::login::screen(&self.login, cx),
        }
    }

    /// Moves focus as the last updates asked: to the root, then to the
    /// reader.
    fn move_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.focus_root) {
            window.focus(&self.focus, cx);
        }
        if std::mem::take(&mut self.focus_reader)
            && let Some(reader) = self.reading.read(cx).view()
        {
            let handle = gpui::Focusable::focus_handle(reader.read(cx), cx);
            window.focus(&handle, cx);
        }
    }
}

impl Render for AppRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::mini_player::new_frame(cx);
        self.move_focus(window, cx);
        let theme = Theme::get(cx).clone();
        if Prefs::settings(cx).first_run.is_some() {
            return div()
                .id("root")
                .track_focus(&self.focus)
                .size_full()
                .child(self.first_run.clone())
                .into_any_element();
        }
        let route = self.history.current();
        let active = self
            .services
            .read(cx)
            .downloads()
            .iter()
            .filter(|d| !d.paused)
            .count();
        self.sidebar.update(cx, |s, _| {
            s.set_route(route);
            s.set_active_downloads(active);
        });
        let reading_notice = self.reading.update(cx, |r, cx| r.notice(cx));
        // Fullscreen for the video: only the video and its bar. The bar
        // floats over the video and hides only in the full view, not in
        // the mini player's box.
        let playing = self.video(cx).is_some();
        let full_view = playing && self.mini.mode() == super::mini_player::Mode::Full;
        let fullscreen = self.follow_video(full_view, window, cx);
        // Docked, a column after the screen; full or mini, over everything
        // but dialogs and the palette.
        let sidebar = self.lay_out_column(fullscreen, window, cx);
        let reader = self.reading.update(cx, |r, cx| r.layer(sidebar, cx));
        let (screen, mini, in_window) = self.screen_or_video(window, cx);
        let undo = self.undo_layer(&theme, cx);
        // The video's keys, in the full view and the box alike, while
        // nothing is open over it.
        let video_keys = playing && !self.open_over_screen();
        let root = div()
            .id("root")
            .track_focus(&self.focus)
            .key_context(if video_keys { "shell video" } else { "shell" });
        Self::video_actions(root, cx)
            .when(in_window, |d| Self::video_activity(d, cx))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.back(cx)))
            .on_action(cx.listener(|this, _: &GoForward, _, cx| this.forward(cx)))
            .on_action(
                cx.listener(|this, _: &ShowLibrary, _, cx| this.navigate(Route::Library, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowSettings, _, cx| this.navigate(Route::Settings, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowAccount, _, cx| this.navigate(Route::Login, cx)))
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                this.toggle_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseReading, window, cx| {
                this.close_reading(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| this.back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| this.forward(cx)),
            )
            .map(|d| crate::ui::window_root(d, &theme))
            .when(in_window, |d| {
                d.bg(gpui::transparent_black())
                    .child(self.background_around_video(&theme))
            })
            .relative()
            .size_full()
            .flex()
            .when(!fullscreen, |d| d.child(self.sidebar.clone()))
            .child(
                div()
                    .debug_selector(|| "screen".into())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when_some(self.notice, |this, err| {
                        this.child(Self::notice_bar(err, cx))
                    })
                    .children(reading_notice)
                    .child(self.screen_area(screen, mini, in_window, cx))
                    .when(!in_window, |d| d.child(self.now_playing.clone()))
                    .children(undo),
            )
            .when_some(reader, |d, (_, reader)| d.child(reader))
            .when_some(self.dialog.clone(), |d, dialog| {
                d.child(Self::dialog_backdrop(dialog, &theme))
            })
            .map(|d| self.dialog_layers(d, &theme, cx))
            .when_some(self.palette.clone(), |d, palette| {
                d.child(Self::palette_overlay(palette, &theme, window, cx))
            })
            .into_any_element()
    }
}

impl AppRoot {
    /// The screen, or the video area while a file plays in the window;
    /// in the mini player, the screen and the mini player's box over it;
    /// and whether the video is in the full view's hole. The window is
    /// transparent only while a frame shows in that hole (ADR 0035). In
    /// the box the video is above GPUI's surface: no hole, an opaque
    /// window (ADR 0037).
    fn screen_or_video(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, Option<AnyElement>, bool) {
        let video = self.video(cx);
        let in_window = video.is_some();
        self.video_hole.clear();
        if !in_window {
            self.mini.ended();
            if let Some(surface) = Self::surface(cx) {
                super::video_area::not_drawn(&surface, window.scale_factor());
            }
        }
        let mini = self.mini.mode() == super::mini_player::Mode::Mini;
        let showing = !mini
            && video
                .as_ref()
                .is_some_and(crate::in_window::Surface::showing);
        window.set_background_appearance(if showing {
            gpui::WindowBackgroundAppearance::Transparent
        } else {
            gpui::WindowBackgroundAppearance::Opaque
        });
        match video {
            Some(surface) if mini => {
                let card = self.mini_card(surface, window, cx);
                (self.screen(cx), Some(card), false)
            }
            Some(surface) => (
                super::video_area::video_area(surface, self.video_hole.clone()).into_any_element(),
                None,
                true,
            ),
            None => (self.screen(cx), None, false),
        }
    }

    /// The screen's area: the screen, or in the full view the video with
    /// the bar floating on it, taking no room of its own; and the mini
    /// player's box, floating over the page.
    fn screen_area(
        &self,
        screen: AnyElement,
        mini: Option<AnyElement>,
        full_view: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .debug_selector(|| "screen-area".into())
            .flex_1()
            .min_h_0()
            .relative()
            .child(if full_view {
                self.video_column(screen, cx)
            } else {
                screen
            })
            .children(mini)
    }

    /// The mini player's box, over the screen.
    fn mini_card(
        &self,
        surface: crate::in_window::Surface,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewport = window.viewport_size();
        let column = viewport.width - self.sidebar.read(cx).shown_width(window, cx);
        let at = super::mini_player::placement(
            f32::from(column),
            f32::from(viewport.width),
            f32::from(viewport.height),
        );
        let paused = self
            .services
            .read(cx)
            .now_playing()
            .is_some_and(|n| n.snapshot.paused);
        let expand = cx.entity().downgrade();
        let services = self.services.clone();
        let pausing = self.services.clone();
        let actions = super::mini_player::Actions {
            expand: std::rc::Rc::new(move |_, cx| {
                let _ = expand.update(cx, |this, cx| {
                    this.mini.expand();
                    cx.notify();
                });
            }),
            close: std::rc::Rc::new(move |_, cx| services.read(cx).stop_playing()),
            toggle_pause: std::rc::Rc::new(move |_, cx| {
                pausing
                    .read(cx)
                    .player_control(player::Control::TogglePause);
            }),
        };
        super::mini_player::card(at, surface, paused, actions, cx).into_any_element()
    }

    /// A dialog over its backdrop.
    fn dialog_backdrop(dialog: Entity<ListDialog>, theme: &Theme) -> impl IntoElement {
        div()
            .id("dialog-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(theme.layout.page_pad.0)
            .bg(theme.colors.backdrop)
            .occlude()
            .child(dialog)
    }

    /// The root's background, around the video's hole and never under
    /// it (ADR 0035): painted after the area has said where the hole is.
    fn background_around_video(&self, theme: &Theme) -> impl IntoElement {
        let hole = self.video_hole.clone();
        let colour = theme.colors.background;
        gpui::canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                super::video_area::paint_around(bounds, hole.get(), colour, window);
            },
        )
        .absolute()
        .inset_0()
    }

    /// The subsurface the video area shows, while a file plays in the
    /// window: a helper session is on and a file is loaded.
    /// The window's video subsurface, if it has one.
    fn surface(cx: &App) -> Option<crate::in_window::Surface> {
        #[cfg(test)]
        if let Some(surface) = cx.try_global::<crate::in_window::TestSurface>() {
            return Some(surface.0.clone());
        }
        Some(
            cx.try_global::<crate::in_window::InWindowGlobal>()?
                .0
                .as_ref()?
                .surface()
                .clone(),
        )
    }

    fn video(&self, cx: &App) -> Option<crate::in_window::Surface> {
        let surface = Self::surface(cx)?;
        let loaded = self
            .services
            .read(cx)
            .now_playing()
            .is_some_and(|n| n.snapshot.load.is_some());
        (loaded && surface.live()).then_some(surface)
    }

    /// Whether a dialog, a finder or the palette is open over the
    /// screen: the video's keys are theirs then.
    fn open_over_screen(&self) -> bool {
        self.dialog.is_some()
            || self.conflicts.is_some()
            || self.mpv_needed.is_some()
            || self.entry_dialog.is_some()
            || self.find.is_some()
            || self.files.is_some()
            || self.palette.is_some()
    }

    /// The sidebar's width this frame, none when the video is
    /// fullscreen; the content column beside it is what the Now playing
    /// bar is sized to.
    fn lay_out_column(
        &mut self,
        fullscreen: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Pixels {
        let sidebar = if fullscreen {
            gpui::px(0.0)
        } else {
            self.sidebar.read(cx).shown_width(window, cx)
        };
        let column = window.viewport_size().width - sidebar;
        let change = self.follow_changes(cx);
        let finding = self.finding(cx);
        let next_pick = self.next_pick(cx);
        let mini = self
            .video(cx)
            .map(|_| self.mini.mode() == super::mini_player::Mode::Mini);
        self.now_playing.update(cx, |b, cx| {
            b.set_column(column);
            b.set_mini(mini);
            b.set_change(change);
            b.set_finding(finding);
            b.set_next_pick(next_pick, cx);
        });
        sidebar
    }
}

/// A screen as a cached view: it draws again only when it, or something
/// it read, changes, so a hover in the sidebar does not redraw a grid of
/// covers.
fn cached<V: Render>(screen: &Entity<V>) -> AnyElement {
    let mut style = StyleRefinement::default();
    style = style.size_full();
    screen.clone().cached(style).into_any_element()
}

/// Brings the window forward for another launch.
///
/// The launcher's activation token would let the compositor focus the
/// window, but GPUI 0.3.0 has no way to hand one over: `activate_window`
/// asks the compositor for a fresh token without a recent input event,
/// which focus-stealing prevention may refuse. The window then at least
/// asks for attention: urgency on X11. On Wayland `request_attention` does
/// nothing, but some compositors mark the window from the activation
/// request alone.
fn raise(window: &Window, activation_token: Option<&str>) {
    if activation_token.is_some() {
        tracing::debug!("the launcher's activation token is unused: GPUI cannot pass it on");
    }
    window.activate_window();
    window.request_attention();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use domain::product;
    use gpui::TestAppContext;
    use tracker::{
        ListStatus, MediaKind as RKind,
        fake::{self, FakeWrite},
    };

    use super::*;
    use crate::{
        i18n::I18n,
        prefs::Prefs,
        services::{
            model::RemoteSnapshot,
            session::{Fixed, SessionState},
            sync::SyncStatus,
            worker::Event,
        },
        settings::SettingsStore,
        theme::Theme,
    };
    use gpui::px;

    fn services(cx: &mut gpui::App) -> Entity<Services> {
        cx.new(|_| Services::detached())
    }

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.set_global(I18n::new("en"));
            cx.set_global(Theme::shelf_dark("sans-serif".into()));
            cx.bind_keys(crate::shell::key_bindings());
        });
    }

    #[gpui::test]
    fn a_login_link_opens_the_login_screen(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        let uri = AppUri::parse(&format!("{}://auth#x", product::URI_SCHEME)).unwrap();
        cx.update(|window, cx| {
            root.update(cx, |root, cx| {
                root.handle_instance_event(
                    InstanceEvent::Open {
                        uris: vec![uri],
                        rejected: vec![UriError::UnknownHost],
                        activation_token: None,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        root.read_with(cx, |root, cx| {
            assert_eq!(root.history().current(), Route::Login);
            assert!(
                !root.inbox.read(cx).has(UriTarget::Auth),
                "the account flow took the link"
            );
            assert_eq!(root.notice, Some(UriError::UnknownHost));
        });
        assert!(
            cx.debug_bounds("login-problem").is_some(),
            "no sign-in was started, so the link is refused on screen"
        );
    }

    #[gpui::test]
    fn leaving_settings_closes_the_feed_editor_and_lets_go_of_tab(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        cx.run_until_parked();
        root.update(cx, |r, cx| r.navigate(Route::Settings, cx));
        let settings = root.read_with(cx, |r, _| r.settings_view().clone());
        settings.update(cx, |s, cx| {
            s.show(super::super::settings::Section::Feeds, cx);
        });
        cx.run_until_parked();
        let feeds = settings.read_with(cx, |s, _| s.feeds().clone());
        let before = cx.update(|_, cx| crate::ui::open_modals(cx));
        cx.update(|window, cx| feeds.update(cx, |f, cx| f.open_editor(None, window, cx)));
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| crate::ui::open_modals(cx)), before + 1);

        root.update(cx, |r, cx| r.navigate(Route::Library, cx));
        cx.run_until_parked();
        assert!(feeds.read_with(cx, |f, _| f.editor().is_none()));
        assert_eq!(
            cx.update(|_, cx| crate::ui::open_modals(cx)),
            before,
            "no trap is left on a screen not drawn"
        );
    }

    /// "Find volumes" open on a work page of a root over `feeds`.
    fn root_with_find<'a>(
        feeds: &crate::feeds::find::tests::Feeds,
        cx: &'a mut TestAppContext,
    ) -> (Entity<AppRoot>, &'a mut gpui::VisualTestContext) {
        init(cx);
        cx.update(|cx| cx.set_global(feeds.service.clone()));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        cx.run_until_parked();
        let page = Route::Work(WorkKey::Remote(tracker::sync::WorkKey {
            kind: RKind::Manga,
            id: tracker::RemoteId(2),
        }));
        root.update(cx, |r, cx| r.navigate(page, cx));
        cx.run_until_parked();
        let open = OpenFindVolumes {
            title: "Example Manga".into(),
            titles: crate::feeds::find::tests::titles("Example Manga"),
            local: None,
            remote: None,
            from: None,
        };
        cx.update(|window, cx| root.update(cx, |r, cx| r.open_find(open, window, cx)));
        (root, cx)
    }

    #[gpui::test]
    fn leaving_the_page_stops_find_volumes(cx: &mut TestAppContext) {
        use crate::feeds::find::tests::{Feeds, PLAIN};
        let feeds = Feeds::new();
        let (_, a) = feeds.add("Feed A", PLAIN);
        a.put([sources::fake::release("x", "Example Manga v01", 1)]);
        let (root, cx) = root_with_find(&feeds, cx);
        assert!(root.read_with(cx, |r, _| r.find_volumes().is_some()));
        // Left before the search ran: it never reaches the feeds.
        root.update(cx, |r, cx| r.navigate(Route::Library, cx));
        cx.run_until_parked();
        assert!(root.read_with(cx, |r, _| r.find_volumes().is_none()));
        assert_eq!(a.queries().len(), 0);
        assert!(cx.debug_bounds("find-backdrop").is_none());
    }

    #[gpui::test]
    fn closing_find_volumes_gives_focus_back_to_its_button(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use tracker::{ListStatus, fake};

        use crate::services::{model::RemoteSnapshot, worker::Event};
        init(cx);
        let feeds = crate::feeds::find::tests::Feeds::new();
        cx.update(|cx| cx.set_global(feeds.service.clone()));
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Manga,
                6,
                "Example Manga",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.simulate_resize(gpui::size(px(1280.0), px(900.0)));
        let page = Route::Work(WorkKey::Remote(tracker::sync::WorkKey {
            kind: RKind::Manga,
            id: tracker::RemoteId(6),
        }));
        root.update(cx, |r, cx| r.navigate(page, cx));
        cx.run_until_parked();
        let at = cx.debug_bounds("work-find-volumes").expect("the button");
        cx.simulate_click(at.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(root.read_with(cx, |r, _| r.find_volumes().is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(root.read_with(cx, |r, _| r.find_volumes().is_none()));
        let button = root.read_with(cx, |r, cx| r.work_view().read(cx).find_focus().clone());
        cx.update(|window, _| assert!(button.is_focused(window), "focus is back on the button"));
    }

    #[gpui::test]
    fn a_pick_opens_its_files_in_place_of_find_volumes(cx: &mut TestAppContext) {
        use crate::{
            feeds::find::tests::{Feeds, PLAIN},
            ui::file_selection::FilesEvent,
        };
        let feeds = Feeds::new();
        let (_, a) = feeds.add("Feed A", PLAIN);
        a.put([sources::fake::release("x", "Example Manga v01", 1)]);
        let (root, cx) = root_with_find(&feeds, cx);
        cx.run_until_parked();
        let pick = |cx: &mut gpui::VisualTestContext| {
            let at = cx.debug_bounds("find-pick-0").expect("a release to pick");
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            root.read_with(cx, |r, _| r.file_selection().cloned())
                .expect("the file selection opened")
        };
        pick(cx);
        assert!(cx.debug_bounds("file-selection").is_some());
        assert!(cx.debug_bounds("find-volumes").is_none(), "in its place");
        // This root has no library database: the dialog says so, and
        // Back leads to "Find volumes" again, its results kept.
        let back = cx.debug_bounds("files-back").expect("why it cannot go on");
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |r, _| {
            assert!(r.file_selection().is_none());
            assert!(r.find_volumes().is_some());
        });
        assert!(cx.debug_bounds("find-volumes").is_some());

        // A download that started closes both.
        let files = pick(cx);
        files.update(cx, |_, cx| {
            cx.emit(FilesEvent::Started(domain::ids::DownloadId::from_raw(1)));
        });
        cx.run_until_parked();
        root.read_with(cx, |r, _| {
            assert!(r.file_selection().is_none() && r.find_volumes().is_none());
        });

        // The first download's notice leads to Settings.
        cx.update(|window, cx| {
            let open = OpenFindVolumes {
                title: "Example Manga".into(),
                titles: crate::feeds::find::tests::titles("Example Manga"),
                local: None,
                remote: None,
                from: None,
            };
            root.update(cx, |r, cx| r.open_find(open, window, cx));
        });
        cx.run_until_parked();
        let files = pick(cx);
        files.update(cx, |_, cx| cx.emit(FilesEvent::NetworkSettings));
        cx.run_until_parked();
        root.read_with(cx, |r, cx| {
            assert!(r.file_selection().is_none() && r.find_volumes().is_none());
            assert_eq!(r.history().current(), Route::Settings);
            assert_eq!(
                r.settings_view().read(cx).section(),
                super::super::settings::Section::Network
            );
        });
    }

    #[gpui::test]
    fn leaving_the_files_gives_focus_back_to_the_pressed_download(cx: &mut TestAppContext) {
        use crate::feeds::find::tests::{Feeds, PLAIN};
        let feeds = Feeds::new();
        let (_, a) = feeds.add("Feed A", PLAIN);
        a.put([
            sources::fake::release("x", "Example Manga v01", 1),
            sources::fake::release("y", "Example Manga v02", 1),
        ]);
        let (root, cx) = root_with_find(&feeds, cx);
        cx.run_until_parked();
        let at = cx.debug_bounds("find-pick-1").expect("a second release");
        cx.simulate_click(at.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(root.read_with(cx, |r, _| r.file_selection().is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        root.read_with(cx, |r, _| {
            assert!(r.file_selection().is_none() && r.find_volumes().is_some());
        });
        // Focus is on the button that was pressed: Enter presses it again.
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(
            root.read_with(cx, |r, _| r.file_selection().is_some()),
            "focus went back to the pressed Download"
        );
    }

    #[gpui::test]
    fn find_volumes_with_no_feed_leads_to_settings_feeds(cx: &mut TestAppContext) {
        let feeds = crate::feeds::find::tests::Feeds::new();
        let (root, cx) = root_with_find(&feeds, cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("find-backdrop").is_some());
        let at = cx.debug_bounds("find-add-feed").unwrap();
        cx.simulate_click(at.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |r, cx| {
            assert!(r.find_volumes().is_none());
            assert_eq!(r.history().current(), Route::Settings);
            assert_eq!(
                r.settings_view().read(cx).section(),
                super::super::settings::Section::Feeds
            );
        });
    }

    /// The root on an anime's page with "Find episodes" open over it.
    fn root_with_find_episodes<'a>(
        feeds: &crate::feeds::find::tests::Feeds,
        cx: &'a mut TestAppContext,
    ) -> (Entity<AppRoot>, &'a mut gpui::VisualTestContext) {
        let (root, cx) = root_with_find_episodes_for(feeds, cx, |_| {});
        cx.run_until_parked();
        (root, cx)
    }

    /// [`root_with_find_episodes`] with the request as `asked` changes it.
    fn root_with_find_episodes_for<'a>(
        feeds: &crate::feeds::find::tests::Feeds,
        cx: &'a mut TestAppContext,
        asked: impl FnOnce(&mut OpenFindEpisodes),
    ) -> (Entity<AppRoot>, &'a mut gpui::VisualTestContext) {
        root_with_find_episodes_at(feeds, None, cx, asked)
    }

    /// [`root_with_find_episodes_for`] in a window `width` wide.
    fn root_with_find_episodes_at<'a>(
        feeds: &crate::feeds::find::tests::Feeds,
        width: Option<f32>,
        cx: &'a mut TestAppContext,
        asked: impl FnOnce(&mut OpenFindEpisodes),
    ) -> (Entity<AppRoot>, &'a mut gpui::VisualTestContext) {
        init(cx);
        cx.update(|cx| cx.set_global(feeds.service.clone()));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        if let Some(width) = width {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(800.0)));
        }
        cx.run_until_parked();
        let key = tracker::sync::WorkKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(3),
        };
        root.update(cx, |r, cx| {
            r.navigate(Route::Work(WorkKey::Remote(key)), cx);
        });
        cx.run_until_parked();
        let open = OpenFindEpisodes {
            title: "Example Anime".into(),
            titles: crate::feeds::find::tests::titles("Example Anime"),
            local: None,
            remote: Some(key),
            format: None,
            episodes: Some(12),
            episode: None,
            unsure: None,
            auto: None,
            from: None,
        };
        let mut open = open;
        asked(&mut open);
        cx.update(|window, cx| root.update(cx, |r, cx| r.open_find_episodes(open, window, cx)));
        (root, cx)
    }

    /// Draws until `done` holds of the root: the feeds answer on threads
    /// of their own.
    fn draw_until(
        root: &Entity<AppRoot>,
        cx: &mut gpui::VisualTestContext,
        done: impl Fn(&AppRoot, &App) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            if root.read_with(cx, |r, cx| done(r, cx)) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never came");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// One-click Play for episode 4 over a feed holding `release` with
    /// `seeders`.
    fn one_click<'a>(
        release: &str,
        seeders: u8,
        cx: &'a mut TestAppContext,
    ) -> (Entity<AppRoot>, &'a mut gpui::VisualTestContext) {
        one_click_at(release, seeders, None, cx)
    }

    /// [`one_click`] in a window `width` wide. It is picking until the
    /// test lets the executor run.
    fn one_click_at<'a>(
        release: &str,
        seeders: u8,
        width: Option<f32>,
        cx: &'a mut TestAppContext,
    ) -> (Entity<AppRoot>, &'a mut gpui::VisualTestContext) {
        use crate::feeds::{
            FeedMedia,
            find::tests::{Feeds, PLAIN},
        };
        let feeds = Feeds::new();
        let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
        a.put([sources::fake::release("x", release, seeders)]);
        let (root, cx) = root_with_find_episodes_at(&feeds, width, cx, |open| {
            open.episode = domain::episode::EpisodeNumber::whole(4);
            open.format = Some(tracker::MediaFormat::Tv);
            open.auto = Some(crate::feeds::find::anime::play::PlayPrefs::default());
        });
        // Picking: nothing is shown.
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(root.read_with(cx, AppRoot::unattended));
        assert!(cx.debug_bounds("find-backdrop").is_none());
        (root, cx)
    }

    #[gpui::test]
    fn one_click_play_shows_nothing_until_it_needs_the_user(cx: &mut TestAppContext) {
        use crate::ui::find_episodes::{EpisodePick, FindEpisodesEvent};
        let (root, cx) = one_click("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 30, cx);
        // With no season chain to read here the match is only likely, so
        // the dialog picks nothing; it hands on a pick as it would.
        draw_until(&root, cx, |r, cx| !r.unattended(cx));
        let panel = root.read_with(cx, |r, _| r.find_episodes().cloned().unwrap());
        panel.update(cx, |p, cx| {
            let pick = EpisodePick {
                picked: p.results().found[0].picked(),
                reading: None,
                episode: domain::episode::EpisodeNumber::whole(4),
                auto: true,
            };
            cx.emit(FindEpisodesEvent::Play(Box::new(pick)));
        });
        // Picked: its files are read unseen; this root has no download
        // service, so the reading fails and the dialog shows why.
        draw_until(&root, cx, |r, _| r.file_selection().is_some());
        let auto = root.read_with(cx, |r, cx| {
            r.file_selection()
                .unwrap()
                .read(cx)
                .anime_files()
                .map(|a| (a.auto, a.wanted))
        });
        assert_eq!(auto, Some((true, domain::episode::EpisodeNumber::whole(4))));
        draw_until(&root, cx, |r, cx| !r.unattended(cx));
        assert!(cx.debug_bounds("find-backdrop").is_some());
    }

    /// One-click Play for episode 4, picking, in a window `width` wide.
    fn one_click_picking(
        width: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<AppRoot>, &mut gpui::VisualTestContext) {
        one_click_at(
            "[Example Subs] Example Anime - 04 [1080p][Sub EN]",
            30,
            Some(width),
            cx,
        )
    }

    /// While one-click Play picks, the bar says what for, with a
    /// spinner; its Cancel stops the pick. The bar's events go straight
    /// to the root here: a click lets the executor run, and the search
    /// would end first.
    #[gpui::test]
    fn the_bar_says_one_click_play_is_finding(cx: &mut TestAppContext) {
        use super::super::now_playing::{Finding, NowPlayingEvent};
        let (root, cx) = one_click_picking(1440.0, cx);
        let finding = root.read_with(cx, AppRoot::finding);
        assert_eq!(
            finding,
            Some(Finding {
                title: "Example Anime".into(),
                episode: domain::episode::EpisodeNumber::whole(4),
            })
        );
        assert!(cx.debug_bounds("now-playing-phase").is_some());
        assert!(cx.debug_bounds("now-playing-change").is_some());
        assert!(cx.debug_bounds("now-playing-cancel").is_some());
        let bar = root.read_with(cx, |r, _| r.now_playing().clone());
        bar.update(cx, |_, cx| cx.emit(NowPlayingEvent::CancelFind));
        assert!(root.read_with(cx, |r, _| r.find_episodes().is_none()));
        cx.run_until_parked();
        assert!(root.read_with(cx, |r, cx| r.finding(cx).is_none()));
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(cx.debug_bounds("now-playing").is_none(), "nothing plays");
    }

    /// Cancel while one-click Play picks puts focus back as the dialog's
    /// close does: on the control that started it, `from`, or on the
    /// window when nothing did. Focus was elsewhere, as on the bar.
    fn cancel_while_finding_focuses(started: bool, cx: &mut TestAppContext) {
        use super::super::now_playing::NowPlayingEvent;
        let (root, cx) = one_click_picking(1440.0, cx);
        let bar = root.read_with(cx, |r, _| r.now_playing().clone());
        let own = root.read_with(cx, |r, _| r.focus.clone());
        let from = root.read_with(cx, |r, cx| r.activity().read(cx).focus_handle().clone());
        let (before, after) = if started {
            root.update(cx, |r, _| r.find_from = Some(from.clone()));
            (own, from)
        } else {
            (from, own)
        };
        cx.update(|window, cx| window.focus(&before, cx));
        bar.update(cx, |_, cx| cx.emit(NowPlayingEvent::CancelFind));
        assert!(root.read_with(cx, |r, _| r.find_episodes().is_none()));
        assert!(cx.update(|window, _| after.is_focused(window)));
    }

    #[gpui::test]
    fn cancel_while_finding_goes_back_to_where_it_started(cx: &mut TestAppContext) {
        cancel_while_finding_focuses(true, cx);
    }

    #[gpui::test]
    fn cancel_while_finding_with_no_start_focuses_the_window(cx: &mut TestAppContext) {
        cancel_while_finding_focuses(false, cx);
    }

    /// The bar that says one-click Play is finding fits its column at
    /// `width`, centred and capped, with its buttons in it.
    fn finding_fits_at(width: f32, cx: &mut TestAppContext) {
        // Picking until the executor runs: the frame drawn shows it.
        let (_root, cx) = one_click_picking(width, cx);
        let bar = cx.debug_bounds("now-playing").expect("the bar");
        let screen = cx.debug_bounds("screen").expect("the screen");
        let inside = |b: gpui::Bounds<gpui::Pixels>, o: gpui::Bounds<gpui::Pixels>| {
            let e = gpui::px(0.5);
            b.left() >= o.left() - e
                && b.right() <= o.right() + e
                && b.top() >= o.top() - e
                && b.bottom() <= o.bottom() + e
        };
        assert!(inside(bar, screen), "{width}: {bar:?} {screen:?}");
        assert!(bar.size.width <= gpui::px(super::super::now_playing::MAX_WIDTH + 0.5));
        let (left, right) = (bar.left() - screen.left(), screen.right() - bar.right());
        assert!((left - right).abs() < gpui::px(2.0), "{left:?} {right:?}");
        for id in [
            "now-playing-title",
            "now-playing-phase",
            "now-playing-change",
            "now-playing-cancel",
        ] {
            let b = cx.debug_bounds(id).expect(id);
            assert!(inside(b, bar), "{width}: {id} {b:?} out of {bar:?}");
        }
    }

    #[gpui::test]
    fn finding_fits_at_360(cx: &mut TestAppContext) {
        finding_fits_at(360.0, cx);
    }

    #[gpui::test]
    fn finding_fits_at_2560(cx: &mut TestAppContext) {
        finding_fits_at(2560.0, cx);
    }

    /// Change while one-click Play picks shows its list instead: the
    /// same search, and nothing picked on its own.
    #[gpui::test]
    fn change_while_finding_shows_the_list(cx: &mut TestAppContext) {
        use super::super::now_playing::NowPlayingEvent;
        let (root, cx) = one_click_picking(1440.0, cx);
        let first = root.read_with(cx, |r, _| r.find_episodes().cloned().unwrap());
        assert!(first.read_with(cx, |p, _| p.picking()));
        let bar = root.read_with(cx, |r, _| r.now_playing().clone());
        bar.update(cx, |_, cx| cx.emit(NowPlayingEvent::ChooseInstead));
        assert!(!first.read_with(cx, |p, _| p.picking()), "by hand now");
        assert!(!root.read_with(cx, AppRoot::unattended));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let now = root.read_with(cx, |r, _| r.find_episodes().cloned().unwrap());
        assert_eq!(now.entity_id(), first.entity_id(), "the same search");
        assert!(now.read_with(cx, |p, _| p.request().auto.is_none()));
        assert!(cx.debug_bounds("find-backdrop").is_some());
        assert!(cx.debug_bounds("find-ep-unsure").is_none(), "asked for");
        assert!(cx.debug_bounds("now-playing").is_none());
    }

    #[gpui::test]
    fn one_click_play_with_nothing_sure_shows_the_list(cx: &mut TestAppContext) {
        let (root, cx) = one_click("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 1, cx);
        draw_until(&root, cx, |r, cx| !r.unattended(cx));
        assert!(root.read_with(cx, |r, _| r.file_selection().is_none()));
        assert!(cx.debug_bounds("find-backdrop").is_some());
        assert!(cx.debug_bounds("find-ep-unsure").is_some());
    }

    #[gpui::test]
    fn playing_from_the_page_ends_a_one_click_still_picking(cx: &mut TestAppContext) {
        let (root, cx) = one_click("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 30, cx);
        let work = root.read_with(cx, |r, _| r.work.clone());
        work.update(cx, |_, cx| cx.emit(crate::ui::work::PlayingHere));
        cx.run_until_parked();
        // Its pick would replace the episode the user just started.
        assert!(root.read_with(cx, |r, _| r.find_episodes().is_none()));
        assert!(root.read_with(cx, |r, _| r.file_selection().is_none()));
    }

    #[gpui::test]
    fn play_on_the_page_with_no_mpv_opens_the_mpv_dialog(cx: &mut TestAppContext) {
        let (root, cx) = one_click("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 30, cx);
        assert!(cx.debug_bounds("mpv-needed-backdrop").is_none());
        let work = root.read_with(cx, |r, _| r.work.clone());
        work.update(cx, |_, cx| cx.emit(crate::ui::work::MpvNeeded));
        cx.run_until_parked();
        assert!(cx.debug_bounds("mpv-needed-backdrop").is_some());
    }

    #[gpui::test]
    fn find_episodes_asked_for_replaces_a_one_click_still_picking(cx: &mut TestAppContext) {
        let (root, cx) = one_click("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 30, cx);
        let first = root.read_with(cx, |r, _| r.find_episodes().cloned().unwrap());
        let key = first.read_with(cx, |p, _| p.request().clone());
        let mut open = key;
        open.auto = None;
        cx.update(|window, cx| root.update(cx, |r, cx| r.open_find_episodes(open, window, cx)));
        let now = root.read_with(cx, |r, _| r.find_episodes().cloned().unwrap());
        assert_ne!(now.entity_id(), first.entity_id());
        assert!(!root.read_with(cx, AppRoot::unattended));
    }

    #[gpui::test]
    fn find_episodes_with_no_anime_feed_leads_to_settings_feeds(cx: &mut TestAppContext) {
        let feeds = crate::feeds::find::tests::Feeds::new();
        let (root, cx) = root_with_find_episodes(&feeds, cx);
        assert!(root.read_with(cx, |r, _| r.find_episodes().is_some()));
        assert!(cx.debug_bounds("find-backdrop").is_some());
        let at = cx
            .debug_bounds("find-ep-add-feed")
            .expect("the way to the feeds");
        cx.simulate_click(at.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |r, cx| {
            assert!(r.find_episodes().is_none());
            assert_eq!(r.history().current(), Route::Settings);
            assert_eq!(
                r.settings_view().read(cx).section(),
                super::super::settings::Section::Feeds
            );
        });
    }

    #[gpui::test]
    fn play_and_download_in_find_episodes_open_the_files_in_its_place(cx: &mut TestAppContext) {
        use crate::{
            feeds::{
                FeedMedia,
                find::tests::{Feeds, PLAIN},
            },
            services::selection::anime::{Mode, StreamFiles},
            ui::file_selection::FilesEvent,
        };
        let feeds = Feeds::new();
        let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
        a.put([sources::fake::release(
            "x",
            "[Example Subs] Example Anime - 04 [1080p]",
            1,
        )]);
        // Opened as unsure, as a one-click with no sure pick does: Change
        // later opens it as asked for.
        let (root, cx) = root_with_find_episodes_for(&feeds, cx, |open| {
            open.unsure = Some(crate::feeds::find::anime::play::NeedsChoice::NotExact);
        });
        cx.run_until_parked();
        let press = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
            let at = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            root.read_with(cx, |r, _| r.file_selection().cloned())
                .expect("the file selection opened")
        };
        let files = press("find-ep-download-0", cx);
        let mode = files.read_with(cx, |f, _| f.anime_files().map(|a| a.mode));
        assert_eq!(mode, Some(Mode::Download));
        assert!(
            root.read_with(cx, |r, _| r.picked_from.is_none()),
            "a download offers no Change"
        );
        assert!(cx.debug_bounds("find-episodes").is_none(), "in its place");
        // This root has no library database: Back leads to the dialog.
        let back = cx.debug_bounds("files-back").expect("why it cannot go on");
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("find-episodes").is_some());

        let files = press("find-ep-play-0", cx);
        let (mode, wanted) = files.read_with(cx, |f, _| {
            let a = f.anime_files().unwrap();
            (a.mode, a.wanted)
        });
        assert_eq!(mode, Mode::Play);
        assert_eq!(wanted, domain::episode::EpisodeNumber::whole(4));
        // An episode started to play closes both, and waits for the
        // player.
        let started = PlayStarted {
            download: domain::ids::DownloadId::from_raw(1),
            files: StreamFiles {
                video: 0,
                episode: domain::episode::EpisodeNumber::whole(4),
                companions: Vec::new(),
                fonts: Vec::new(),
            },
            work_title: Some("Example Anime".into()),
            release_title: "[Example Subs] Example Anime - 04 [1080p]".into(),
            release: crate::services::playback::Release::from_name(
                "[Example Subs] Example Anime - 04 [1080p]",
                Some(12),
            ),
        };
        let sent = started.clone();
        files.update(cx, |_, cx| cx.emit(FilesEvent::Play(Box::new(sent))));
        cx.run_until_parked();
        root.read_with(cx, |r, _| {
            assert!(r.file_selection().is_none() && r.find_episodes().is_none());
            assert_eq!(r.last_play_started(), Some(&started));
        });
        // It went to the player: this root has none, so it says so.
        let failed = root.read_with(cx, |r, cx| r.services.read(cx).play_failed().is_some());
        assert!(failed, "the stream was handed to the playback service");
        // Change in the bar opens the list again, by hand, for episode 4.
        let offered = root.read_with(cx, |r, _| r.picked.as_ref().map(|(d, _)| *d));
        assert_eq!(offered, Some(domain::ids::DownloadId::from_raw(1)));
        let bar = root.read_with(cx, |r, _| r.now_playing().clone());
        bar.update(cx, |_, cx| {
            cx.emit(super::super::now_playing::NowPlayingEvent::Change(
                ChangeTarget::stream(domain::ids::DownloadId::from_raw(1)),
            ));
        });
        cx.run_until_parked();
        root.read_with(cx, |r, cx| {
            let panel = r.find_episodes().expect("the list opened again");
            let asked = panel.read(cx).request();
            assert!(asked.auto.is_none() && asked.unsure.is_none(), "by hand");
            assert_eq!(asked.episode, domain::episode::EpisodeNumber::whole(4));
            assert!(!r.unattended(cx));
        });
    }

    #[gpui::test]
    fn the_library_prefetches_its_covers_only_while_it_is_shown(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) = cx.add_window_view({
            let images = images.clone();
            |window, cx| AppRoot::new(images, services(cx), window, cx)
        });
        cx.run_until_parked();
        let epoch =
            |cx: &mut gpui::VisualTestContext| images.read_with(cx, |i, _| i.prefetch_epoch());
        let start = epoch(cx);
        root.update(cx, |r, cx| r.navigate(Route::Library, cx));
        cx.run_until_parked();
        let shown = epoch(cx);
        assert_ne!(shown, start, "the library asked for its covers");
        cx.run_until_parked();
        assert_eq!(epoch(cx), shown, "once");

        // Left, the prefetch is cancelled; back, it is asked for again.
        root.update(cx, |r, cx| r.navigate(Route::Settings, cx));
        cx.run_until_parked();
        let left = epoch(cx);
        assert_ne!(left, shown);
        images.read_with(cx, |i, _| assert_eq!(i.prefetch_waiting(), 0));
        root.update(cx, |r, cx| r.navigate(Route::Library, cx));
        cx.run_until_parked();
        assert_ne!(epoch(cx), left);
    }

    #[gpui::test]
    fn keyboard_shortcuts_navigate(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-,");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Settings);
        });
        cx.simulate_keystrokes("alt-left");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Home);
        });
        cx.simulate_keystrokes("alt-right");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Settings);
        });
    }

    fn status(session: SessionState, pending: usize) -> Event {
        Event::Status(SyncStatus {
            session,
            pending,
            refused: 0,
            last_error: None,
            sign_out_pending: false,
            held: 0,
            conflicts: Vec::new(),
        })
    }

    fn signed_in() -> SessionState {
        SessionState::SignedIn {
            name: "example-reader".into(),
            avatar: None,
        }
    }

    #[gpui::test]
    fn the_first_run_walks_its_steps_saves_each_and_ends_on_home(cx: &mut TestAppContext) {
        use crate::settings::FirstRunStep;
        init(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        cx.update(|cx| cx.set_global(Prefs::new(SettingsStore::load(path.clone()))));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("nav-library").is_none(), "no shell yet");
        let next = |cx: &mut gpui::VisualTestContext| {
            let at = cx.debug_bounds("first-run-next").expect("next is drawn");
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let saved = || SettingsStore::load(path.clone()).get().first_run;

        next(cx);
        assert_eq!(saved(), Some(FirstRunStep::Folders));
        assert!(cx.debug_bounds("folders-pick").is_some());
        next(cx);
        assert_eq!(saved(), Some(FirstRunStep::Tracker));
        assert!(
            cx.debug_bounds("login-connect").is_some(),
            "the tracker step offers to connect"
        );
        let back = cx.debug_bounds("first-run-back").unwrap();
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        assert_eq!(saved(), Some(FirstRunStep::Folders));
        next(cx);
        // Skip the tracker.
        next(cx);
        assert_eq!(saved(), Some(FirstRunStep::Done));
        next(cx);
        assert_eq!(saved(), None, "finished for good");
        assert!(cx.debug_bounds("nav-library").is_some());
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Home, "the start screen");
        });
    }

    fn remote() -> RemoteSnapshot {
        RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                1,
                "Kite Season",
                ListStatus::Current,
                3,
            )],
            custom_lists: std::collections::BTreeMap::default(),
            owner: None,
            title_language: None,
        }
    }

    #[gpui::test]
    fn opening_another_work_reads_only_that_work(cx: &mut TestAppContext) {
        use crate::{
            services::{
                catalog::{Catalog, tests::session},
                session::SharedSession,
            },
            ui::work_details::tests as fixtures,
        };
        init(cx);
        let fake = fixtures::fake();
        let (jobs, runner) = fixtures::held();
        let shared = SharedSession::default();
        shared.set(Some(session(None)));
        let catalog = Arc::new(Catalog::new(fake.clone(), shared, runner, Arc::new(|| {})));
        let services = cx.new(|_| Services::detached());
        let lists = RemoteSnapshot {
            entries: vec![
                fake::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 7),
                fake::entry(RKind::Manga, 2, "Ember Library", ListStatus::Current, 10),
            ],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| {
            s.set_catalog(catalog);
            s.apply(Event::Remote(Arc::new(lists)), cx);
        });
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.run_until_parked();
        let work = |kind, id| {
            Route::Work(WorkKey::Remote(tracker::sync::WorkKey {
                kind,
                id: tracker::RemoteId(id),
            }))
        };
        let take = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            std::mem::take(&mut *jobs.lock().unwrap())
        };
        drop(take(cx));
        root.update(cx, |r, cx| r.navigate(work(RKind::Anime, 1), cx));
        // The first work's page arrives; its sections are asked for, and
        // left unread when the page is hidden.
        for job in take(cx) {
            job();
        }
        assert_eq!(take(cx).len(), 3);
        root.update(cx, |r, cx| r.navigate(Route::Library, cx));
        drop(take(cx));
        root.update(cx, |r, cx| r.navigate(work(RKind::Manga, 2), cx));
        assert_eq!(
            take(cx).len(),
            1,
            "the second work's page, nothing of the first"
        );
    }

    #[gpui::test]
    fn the_work_page_reads_the_trackers_sections_only_while_shown(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.run_until_parked();
        let shown = |cx: &mut gpui::VisualTestContext| {
            root.read_with(cx, |root, cx| root.work_view().read(cx).tracked_visible())
        };
        cx.simulate_keystrokes("ctrl-1");
        let card = cx.debug_bounds("card-0").expect("the card is drawn");
        cx.simulate_click(card.center(), gpui::Modifiers::none());
        assert!(shown(cx));
        cx.simulate_keystrokes("ctrl-1");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });
        assert!(!shown(cx), "hidden behind another screen");
        // A work not in the lists: the tracker's page covers this one.
        cx.simulate_keystrokes("ctrl-1");
        let card = cx.debug_bounds("card-0").expect("the card is drawn");
        cx.simulate_click(card.center(), gpui::Modifiers::none());
        assert!(shown(cx));
        root.update(cx, |r, cx| {
            r.navigate(
                Route::Work(WorkKey::Remote(tracker::sync::WorkKey {
                    kind: RKind::Anime,
                    id: tracker::RemoteId(99),
                })),
                cx,
            );
        });
        assert!(!shown(cx), "under the tracker's page");
    }

    #[gpui::test]
    fn the_work_page_says_where_back_goes_and_every_back_returns(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-1");
        let open = |cx: &mut gpui::VisualTestContext| {
            let card = cx.debug_bounds("card-0").expect("the card is drawn");
            cx.simulate_click(card.center(), gpui::Modifiers::none());
            root.read_with(cx, |root, _| {
                assert!(matches!(root.history().current(), Route::Work(_)));
            });
        };

        open(cx);
        root.read_with(cx, |root, cx| {
            assert_eq!(root.work_view().read(cx).back_label(), "Library · Watching");
        });
        let back = cx
            .debug_bounds("work-back")
            .expect("the back button is drawn");
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });

        open(cx);
        cx.simulate_keystrokes("alt-left");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });

        open(cx);
        let at = cx.debug_bounds("work-back").unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Navigate(NavigationDirection::Back),
            position: at,
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });
    }

    #[gpui::test]
    fn a_new_list_is_created_only_after_its_dry_run_is_confirmed(cx: &mut TestAppContext) {
        init(cx);
        let f = crate::services::sync::tests::fixture();
        let fake = f.fake.clone();
        let tracker: Arc<dyn tracker::Tracker> = fake.clone();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(tracker),
            tokens: Box::new(Fixed(Some(crate::services::sync::tests::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::from_millis(50),
        };
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.expect("a tracker is configured");
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        // The startup scan asks for a pass; run it.
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-1");
        assert!(services.read_with(cx, |s, _| matches!(
            s.status().session,
            SessionState::SignedIn { .. }
        )));

        let new = cx
            .debug_bounds("list-new")
            .expect("signed in, so lists can be made");
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        assert!(root.read_with(cx, |root, _| root.dialog().is_some()));
        cx.simulate_input("Rainy days");
        cx.simulate_keystrokes("enter");
        assert_eq!(worker.pump(), 1, "the dry run is asked for");
        cx.run_until_parked();
        assert!(root.read_with(cx, |root, cx| {
            root.dialog()
                .is_some_and(|d| d.read(cx).reviewing().is_some())
        }));
        assert!(fake.writes().is_empty(), "the dry run sends nothing");
        assert!(!f.backups.exists(), "and backs nothing up");

        let confirm = cx.debug_bounds("dialog-confirm").expect("confirm is drawn");
        cx.simulate_click(confirm.center(), gpui::Modifiers::none());
        assert!(
            fake.writes().is_empty(),
            "nothing is sent before the worker runs it"
        );
        assert_eq!(worker.pump(), 1);
        cx.run_until_parked();
        assert!(root.read_with(cx, |root, _| root.dialog().is_none()));
        assert_eq!(
            fake.writes(),
            [FakeWrite::CreateList {
                kind: RKind::Anime,
                name: "Rainy days".into()
            }]
        );
        assert!(f.backups.exists(), "the lists were backed up first");
        root.read_with(cx, |root, cx| {
            assert_eq!(
                root.library.read(cx).list(),
                ListSel::Custom("Rainy days".into())
            );
        });
    }

    #[gpui::test]
    fn cancel_closes_the_dialog_without_sending(cx: &mut TestAppContext) {
        init(cx);
        let f = crate::services::sync::tests::fixture();
        let fake = f.fake.clone();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(fake.clone()),
            tokens: Box::new(Fixed(Some(crate::services::sync::tests::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
        };
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-1");
        let new = cx.debug_bounds("list-new").unwrap();
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        assert_eq!(cx.update(|_, cx| crate::ui::open_modals(cx)), 1);
        cx.simulate_input("Rainy days");
        cx.simulate_keystrokes("escape");
        assert!(root.read_with(cx, |root, _| root.dialog().is_none()));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| crate::ui::open_modals(cx)),
            0,
            "the closed dialog no longer holds Tab"
        );
        assert_eq!(worker.pump(), 0, "nothing was asked of the tracker");
        cx.run_until_parked();
        assert_eq!(fake.writes(), Vec::<FakeWrite>::new());
        assert!(!f.backups.exists());
    }

    /// Services over the fixture, with a fake secret store, run inline.
    fn signed_out_services(
        cx: &mut TestAppContext,
    ) -> (
        crate::services::sync::tests::Fixture,
        crate::services::session::FakeSecrets,
        Entity<Services>,
        crate::services::worker::Inline,
    ) {
        let f = crate::services::sync::tests::fixture();
        let secrets = crate::services::session::FakeSecrets::default();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(secrets.clone()),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        (f, secrets, services, worker)
    }

    fn open_link(root: &Entity<AppRoot>, uri: &str, cx: &mut gpui::VisualTestContext) {
        let uri = AppUri::parse(uri).unwrap();
        cx.update(|window, cx| {
            root.update(cx, |root, cx| {
                root.handle_instance_event(
                    InstanceEvent::Open {
                        uris: vec![uri],
                        rejected: Vec::new(),
                        activation_token: None,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    fn redirect(state: &str) -> String {
        format!(
            "{}://auth#access_token=fictional-session-token-0042&state={state}",
            product::URI_SCHEME
        )
    }

    #[gpui::test]
    fn a_replayed_link_signs_nothing_in_and_an_expired_session_offers_connect(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (f, secrets, services, mut worker) = signed_out_services(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        root.update(cx, |root, cx| root.navigate(Route::Login, cx));
        cx.run_until_parked();
        let connect = cx.debug_bounds("login-connect").expect("connect is drawn");
        cx.simulate_click(connect.center(), gpui::Modifiers::none());
        let url = cx.opened_url().unwrap();
        let state = url.rsplit_once("state=").unwrap().1.to_owned();

        open_link(&root, &redirect(&state), cx);
        worker.pump();
        cx.run_until_parked();
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert!(cx.debug_bounds("login-sign-out").is_some(), "signed in");
        assert_eq!(secrets.state().saves, 1);

        // The same link again, as a browser might replay it.
        open_link(&root, &redirect(&state), cx);
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(secrets.state().saves, 1, "nothing was kept again");
        assert_eq!(
            root.read_with(cx, |r, cx| r.account().read(cx).problem().cloned()),
            Some(crate::account::Problem::NotPending)
        );
        assert!(
            cx.debug_bounds("login-sign-out").is_some(),
            "still signed in"
        );

        // The tracker stops taking the token: the panel follows.
        f.fake.fail_next(tracker::Error::Unauthorized);
        services.read_with(cx, |s, _| s.sync_now());
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert!(cx.debug_bounds("login-sign-out").is_none());
        assert!(cx.debug_bounds("login-connect").is_some());
    }

    #[gpui::test]
    fn the_first_runs_tracker_step_starts_clean_and_back_cancels_the_sign_in(
        cx: &mut TestAppContext,
    ) {
        use crate::{account::Phase, settings::FirstRunStep};
        init(cx);
        cx.update(|cx| Prefs::update(cx, |s| s.first_run = Some(FirstRunStep::Folders)));
        let (_f, secrets, services, mut worker) = signed_out_services(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.run_until_parked();
        let account = root.read_with(cx, |r, _| r.account().clone());
        // A stray link on the folders step leaves a problem behind.
        open_link(&root, &redirect("stray"), cx);
        assert!(account.read_with(cx, |a, _| a.problem().is_some()));

        let next = cx.debug_bounds("first-run-next").unwrap();
        cx.simulate_click(next.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(account.read_with(cx, |a, _| a.problem().cloned()), None);

        let connect = cx.debug_bounds("login-connect").unwrap();
        cx.simulate_click(connect.center(), gpui::Modifiers::none());
        let url = cx.opened_url().unwrap();
        let state = url.rsplit_once("state=").unwrap().1.to_owned();
        let back = cx.debug_bounds("first-run-back").unwrap();
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(account.read_with(cx, |a, _| a.phase().clone()), Phase::Idle);
        open_link(&root, &redirect(&state), cx);
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(
            secrets.state().saves,
            0,
            "the abandoned sign-in cannot finish"
        );
    }

    /// A root over a library with two anime and a manga, and a tracker
    /// search that also knows a work outside it.
    fn palette_root(
        cx: &mut TestAppContext,
    ) -> (
        Entity<AppRoot>,
        Arc<crate::services::search::FixedSearch>,
        &mut gpui::VisualTestContext,
    ) {
        palette_root_from(None, cx)
    }

    /// As [`palette_root`], starting at `first_run`.
    fn palette_root_from(
        first_run: Option<crate::settings::FirstRunStep>,
        cx: &mut TestAppContext,
    ) -> (
        Entity<AppRoot>,
        Arc<crate::services::search::FixedSearch>,
        &mut gpui::VisualTestContext,
    ) {
        use crate::services::{home::NoAiring, search::FixedSearch, upstream::Upstream};
        init(cx);
        cx.update(|cx| Prefs::update(cx, |s| s.first_run = first_run));
        let mut orchard = fake::entry(RKind::Manga, 3, "Garasu no Kaju-en", ListStatus::Current, 2);
        orchard.media.synonyms = vec!["Glass Orchard".into()];
        let entries = vec![
            fake::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 3),
            fake::entry(RKind::Anime, 2, "Skies of Kites", ListStatus::Planning, 0),
            orchard,
            fake::entry(RKind::Manga, 4, "Sett Lake", ListStatus::Planning, 0),
        ];
        let catalogue = vec![
            entries[0].media.clone(),
            fake::entry(
                RKind::Anime,
                51,
                "Settlers of the Pass",
                ListStatus::Planning,
                0,
            )
            .media,
            fake::entry(
                RKind::Anime,
                50,
                "Kite Runner Days",
                ListStatus::Planning,
                0,
            )
            .media,
        ];
        let search = Arc::new(FixedSearch::new(catalogue));
        let upstream = Upstream {
            airing: Arc::new(NoAiring),
            search: search.clone(),
        };
        cx.update(|cx| cx.set_global(upstream));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let services = cx.new(|_| Services::detached());
        let snapshot = RemoteSnapshot {
            entries,
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(snapshot)), cx);
            s.apply(status(signed_in(), 0), cx);
        });
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.run_until_parked();
        (root, search, cx)
    }

    fn rows(root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
        use crate::ui::palette::Row;
        root.read_with(cx, |root, cx| {
            let palette = root.palette().expect("the palette is open").read(cx);
            palette
                .rows()
                .iter()
                .map(|r| match *r {
                    Row::Library(i) => format!("library {}", palette.item(i).unwrap().title),
                    Row::Tracker(h) => format!("tracker {}", palette.hit(h).unwrap().title),
                    Row::Go(route, _) => format!("go {route:?}"),
                })
                .collect()
        })
    }

    #[gpui::test]
    fn ctrl_k_opens_the_palette_and_its_keys_move_open_and_close(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        assert!(root.read_with(cx, |r, _| r.palette().is_some()));
        cx.simulate_input("kite");
        assert_eq!(
            rows(&root, cx),
            ["library Kite Season", "library Skies of Kites"],
            "the library is ranked at once"
        );
        let selected = |root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext| {
            root.read_with(cx, |r, cx| r.palette().unwrap().read(cx).selected())
        };
        cx.simulate_keystrokes("down");
        assert_eq!(selected(&root, cx), 1);
        cx.simulate_keystrokes("down");
        assert_eq!(selected(&root, cx), 1, "the last row stays selected");
        cx.simulate_keystrokes("up up");
        assert_eq!(selected(&root, cx), 0);
        cx.simulate_keystrokes("down enter");
        root.read_with(cx, |r, _| {
            assert!(r.palette().is_none(), "Enter closes it");
            assert!(matches!(r.history().current(), Route::Work(_)));
        });
        let opened = root.read_with(cx, |r, cx| r.work_view().read(cx).back_label().to_string());
        assert_eq!(opened, "Home", "and the second row opened, from Home");

        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| crate::ui::open_modals(cx)), 0);
        cx.simulate_keystrokes("ctrl-k");
        assert_eq!(cx.update(|_, cx| crate::ui::open_modals(cx)), 1);
        cx.simulate_keystrokes("escape");
        assert!(
            root.read_with(cx, |r, _| r.palette().is_none()),
            "Esc closes it"
        );
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| crate::ui::open_modals(cx)),
            0,
            "the closed palette no longer holds Tab"
        );

        cx.simulate_keystrokes("ctrl-k");
        let panel = cx.debug_bounds("palette").expect("the palette is drawn");
        cx.simulate_click(
            panel.origin + gpui::point(px(4.0), px(4.0)),
            gpui::Modifiers::none(),
        );
        assert!(
            root.read_with(cx, |r, _| r.palette().is_some()),
            "a click inside keeps it"
        );
        let outside = panel.bottom_right() + gpui::point(px(20.0), px(20.0));
        cx.simulate_click(outside, gpui::Modifiers::none());
        assert!(
            root.read_with(cx, |r, _| r.palette().is_none()),
            "a click outside closes it"
        );

        let button = cx
            .debug_bounds("nav-search")
            .expect("the sidebar search is drawn");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(
            root.read_with(cx, |r, _| r.palette().is_some()),
            "the sidebar opens it"
        );
        cx.simulate_input("settings");
        cx.simulate_keystrokes("enter");
        root.read_with(cx, |r, _| {
            assert_eq!(r.history().current(), Route::Settings);
        });
    }

    #[gpui::test]
    fn the_palette_is_centred_and_fits_any_window(cx: &mut TestAppContext) {
        let (_, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        for (w, h) in [(2560.0, 1440.0), (1280.0, 700.0), (880.0, 600.0)] {
            cx.simulate_resize(gpui::size(px(w), px(h)));
            cx.run_until_parked();
            let panel = cx.debug_bounds("palette").expect("drawn");
            assert!(panel.size.width <= super::super::palette::PALETTE_MAX + px(0.5));
            let (left, right) = (panel.left(), px(w) - panel.right());
            assert!((left - right).abs() <= px(1.0), "{w}: {left:?} {right:?}");
            assert!(
                (panel.top() - px(h * 0.12)).abs() <= px(1.0),
                "{h}: {panel:?}"
            );
            assert!(panel.bottom() <= px(h), "{w}x{h}: {panel:?}");
        }
    }

    #[gpui::test]
    fn a_control_that_leaves_a_dialog_gives_focus_to_the_dialog(cx: &mut TestAppContext) {
        init(cx);
        let f = crate::services::sync::tests::fixture();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(Fixed(Some(crate::services::sync::tests::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
        };
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-1");
        let new = cx.debug_bounds("list-new").unwrap();
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        cx.simulate_input("Rainy days");
        // Enter asks for the dry run: the name field goes from the
        // dialog while it waits, and focus with it.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let dialog = root.read_with(cx, |r, _| r.dialog().cloned().expect("still open"));
        let trap = dialog.read_with(cx, |d, _| d.trap().clone());
        // And the dialog is centred and fits whatever the window.
        for (w, h) in [(2560.0, 1440.0), (880.0, 600.0), (500.0, 400.0)] {
            cx.simulate_resize(gpui::size(px(w), px(h)));
            cx.run_until_parked();
            let b = cx.debug_bounds("list-dialog").expect("drawn");
            assert!(b.size.width <= super::super::lists::DIALOG_MAX + px(0.5));
            let (left, right) = (b.left(), px(w) - b.right());
            assert!((left - right).abs() <= px(1.0), "{w}: {left:?} {right:?}");
            let (top, bottom) = (b.top(), px(h) - b.bottom());
            assert!((top - bottom).abs() <= px(1.0), "{h}: {top:?} {bottom:?}");
            assert!(b.left() >= px(0.0) && b.bottom() <= px(h), "{w}x{h}: {b:?}");
        }
        let root_focus = root.read_with(cx, |r, _| r.focus.clone());
        assert!(
            cx.update(|window, cx| trap.contains_focused(window, cx)),
            "focus stays in the dialog"
        );
        assert!(!cx.update(|window, _| root_focus.is_focused(window)));
    }

    #[gpui::test]
    fn synonyms_rank_in_the_palette(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("orchard");
        assert_eq!(rows(&root, cx), ["library Garasu no Kaju-en"]);
    }

    #[gpui::test]
    fn the_tracker_is_asked_once_the_typing_pauses(cx: &mut TestAppContext) {
        use crate::ui::palette::DEBOUNCE;
        let (root, search, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("ki");
        cx.executor().advance_clock(DEBOUNCE / 2);
        cx.run_until_parked();
        cx.simulate_input("te");
        cx.executor().advance_clock(DEBOUNCE / 2);
        cx.run_until_parked();
        assert_eq!(search.calls(), 0, "not while typing");
        assert!(root.read_with(cx, |r, cx| r.palette().unwrap().read(cx).searching()));

        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(search.calls(), 1, "once, for the last query");
        assert_eq!(
            rows(&root, cx),
            [
                "library Kite Season",
                "library Skies of Kites",
                "tracker Kite Runner Days"
            ],
            "what is already in the library is not repeated"
        );
    }

    #[gpui::test]
    fn focus_stays_in_the_palette_and_returns_where_it_was(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        // Focus events reach only an active window.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-1");
        let new = cx
            .debug_bounds("list-new")
            .expect("signed in, so lists can be made");
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        let field_focused = |root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let dialog = root.read(cx).dialog().expect("the dialog is open").clone();
                let field = dialog.read(cx).field().unwrap().clone();
                gpui::Focusable::focus_handle(field.read(cx), cx).is_focused(window)
            })
        };
        assert!(field_focused(&root, cx));

        cx.simulate_keystrokes("ctrl-k");
        let in_palette = |root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let palette = root.read(cx).palette().unwrap().clone();
                gpui::Focusable::focus_handle(palette.read(cx), cx).is_focused(window)
            })
        };
        assert!(in_palette(&root, cx));
        // Something takes focus: it comes back.
        cx.update(|window, cx| {
            let focus = root.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        assert!(in_palette(&root, cx), "focus is trapped in the palette");

        cx.simulate_keystrokes("escape");
        assert!(root.read_with(cx, |r, _| r.palette().is_none()));
        assert!(
            root.read_with(cx, |r, _| r.dialog().is_some()),
            "the dialog stays"
        );
        assert!(
            field_focused(&root, cx),
            "focus is back in the dialog's field"
        );
    }

    fn root_focused(root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|window, cx| root.read(cx).focus.is_focused(window))
    }

    #[gpui::test]
    fn shortcuts_and_mouse_buttons_close_the_palette_before_moving(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        let open = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_keystrokes("ctrl-k");
            assert!(root.read_with(cx, |r, _| r.palette().is_some()));
        };
        let closed = |root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext| {
            root.read_with(cx, |r, _| r.palette().is_none())
        };
        open(cx);
        cx.simulate_keystrokes("ctrl-,");
        assert!(closed(&root, cx), "ctrl-, closes it");
        root.read_with(cx, |r, _| {
            assert_eq!(r.history().current(), Route::Settings);
        });
        assert!(root_focused(&root, cx), "the new screen has focus");

        open(cx);
        cx.simulate_keystrokes("alt-left");
        assert!(closed(&root, cx), "alt-left closes it");
        open(cx);
        cx.simulate_keystrokes("alt-right");
        assert!(closed(&root, cx), "alt-right closes it");
        open(cx);
        cx.simulate_keystrokes("ctrl-1");
        assert!(closed(&root, cx), "ctrl-1 closes it");

        open(cx);
        let at = cx.debug_bounds("palette").unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Navigate(NavigationDirection::Back),
            position: at,
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        assert!(closed(&root, cx), "the mouse back button closes it");
        root.read_with(cx, |r, _| {
            assert_eq!(r.history().current(), Route::Settings);
        });
    }

    #[gpui::test]
    fn a_result_that_opens_a_screen_leaves_focus_on_it(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("ctrl-1");
        let new = cx.debug_bounds("list-new").unwrap();
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("settings");
        cx.simulate_keystrokes("enter");
        root.read_with(cx, |r, _| {
            assert_eq!(r.history().current(), Route::Settings);
        });
        assert!(
            root_focused(&root, cx),
            "focus is on the new screen, not the dialog the palette opened over"
        );
    }

    #[gpui::test]
    fn the_selection_stays_put_when_tracker_results_arrive(cx: &mut TestAppContext) {
        use crate::ui::palette::DEBOUNCE;
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("sett");
        assert_eq!(rows(&root, cx), ["library Sett Lake", "go Settings"]);
        cx.simulate_keystrokes("down");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(
            rows(&root, cx),
            [
                "library Sett Lake",
                "tracker Settlers of the Pass",
                "go Settings"
            ],
            "the tracker's row came in above the selection"
        );
        cx.simulate_keystrokes("enter");
        root.read_with(cx, |r, _| {
            assert_eq!(r.history().current(), Route::Settings);
        });
    }

    #[gpui::test]
    fn tracker_hits_outside_the_library_open_their_page(cx: &mut TestAppContext) {
        use crate::ui::palette::DEBOUNCE;
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("kite");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(rows(&root, cx)[2], "tracker Kite Runner Days");
        cx.simulate_keystrokes("down down");
        assert_eq!(
            root.read_with(cx, |r, cx| r.palette().unwrap().read(cx).selected()),
            2,
            "the highlight reaches it"
        );
        let hit = cx.debug_bounds("palette-row-2").expect("the hit is drawn");
        cx.simulate_click(hit.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        let remote = crate::nav::WorkKey::Remote(tracker::sync::WorkKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(50),
        });
        root.read_with(cx, |r, _| {
            assert!(r.palette().is_none(), "the click opened it");
            assert_eq!(r.history().current(), Route::Work(remote));
        });
        assert!(
            cx.debug_bounds("remote-work").is_some(),
            "the tracker's page shows, not the library's"
        );
    }

    /// A search that runs its calls only when the test says.
    struct Queued {
        inner: crate::services::search::FixedSearch,
        jobs: std::sync::Mutex<Vec<crate::services::catalog::Job>>,
    }

    impl crate::services::search::SearchSource for Queued {
        fn search(&self, query: &str) -> Vec<crate::services::search::RemoteHit> {
            self.inner.search(query)
        }

        fn run(&self, job: crate::services::catalog::Job) {
            self.jobs.lock().unwrap().push(job);
        }
    }

    #[gpui::test]
    fn the_tracker_search_runs_on_the_sources_runner(cx: &mut TestAppContext) {
        use crate::{
            services::{home::NoAiring, search::FixedSearch, upstream::Upstream},
            ui::palette::DEBOUNCE,
        };
        let (root, _, cx) = palette_root(cx);
        let catalogue = vec![
            fake::entry(
                RKind::Anime,
                50,
                "Kite Runner Days",
                ListStatus::Planning,
                0,
            )
            .media,
        ];
        let queued = Arc::new(Queued {
            inner: FixedSearch::new(catalogue),
            jobs: std::sync::Mutex::default(),
        });
        let source = queued.clone();
        cx.update(|_, cx| {
            cx.set_global(Upstream {
                airing: Arc::new(NoAiring),
                search: source,
            });
        });
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("kite");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        let palette = root.read_with(cx, |r, _| r.palette().unwrap().clone());
        assert!(palette.read_with(cx, |p, _| p.searching()), "still waiting");
        assert_eq!(queued.inner.calls(), 0, "nothing ran on GPUI's pool");
        let jobs = std::mem::take(&mut *queued.jobs.lock().unwrap());
        assert_eq!(jobs.len(), 1);
        for job in jobs {
            job();
        }
        cx.run_until_parked();
        assert!(
            rows(&root, cx)
                .iter()
                .any(|r| r == "tracker Kite Runner Days")
        );
    }

    /// A search read under a session that the test can change.
    struct Tagged {
        inner: Queued,
        tag: std::sync::Mutex<crate::services::catalog::ReadTag>,
    }

    impl crate::services::search::SearchSource for Tagged {
        fn search(&self, query: &str) -> Vec<crate::services::search::RemoteHit> {
            self.inner.search(query)
        }

        fn run(&self, job: crate::services::catalog::Job) {
            self.inner.run(job);
        }

        fn search_tagged(
            &self,
            query: &str,
        ) -> (
            Vec<crate::services::search::RemoteHit>,
            Option<crate::services::catalog::ReadTag>,
        ) {
            (self.search(query), self.tag())
        }

        fn tag(&self) -> Option<crate::services::catalog::ReadTag> {
            Some(*self.tag.lock().unwrap())
        }
    }

    #[gpui::test]
    fn tracker_hits_read_before_a_sign_out_are_dropped(cx: &mut TestAppContext) {
        use crate::{
            services::{catalog::ReadTag, home::NoAiring, search::FixedSearch, upstream::Upstream},
            ui::palette::DEBOUNCE,
        };
        let (root, _, cx) = palette_root(cx);
        let catalogue = vec![
            fake::entry(
                RKind::Anime,
                50,
                "Kite Runner Days",
                ListStatus::Planning,
                0,
            )
            .media,
        ];
        let signed_in = ReadTag {
            adult: tracker::AdultContent::Include,
            viewer: Some(tracker::UserId(7)),
        };
        let source = Arc::new(Tagged {
            inner: Queued {
                inner: FixedSearch::new(catalogue),
                jobs: std::sync::Mutex::default(),
            },
            tag: std::sync::Mutex::new(signed_in),
        });
        let global = source.clone();
        cx.update(|_, cx| {
            cx.set_global(Upstream {
                airing: Arc::new(NoAiring),
                search: global,
            });
        });
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("kite");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        let jobs = std::mem::take(&mut *source.inner.jobs.lock().unwrap());
        assert_eq!(jobs.len(), 1);
        for job in jobs {
            job();
        }
        // The account signs out while the answer is on its way.
        *source.tag.lock().unwrap() = ReadTag::anonymous();
        cx.run_until_parked();
        let palette = root.read_with(cx, |r, _| r.palette().unwrap().clone());
        assert!(!palette.read_with(cx, |p, _| p.searching()), "done");
        assert!(
            !rows(&root, cx).iter().any(|r| r.starts_with("tracker ")),
            "{:?}",
            rows(&root, cx)
        );
    }

    /// A search whose runner drops every job.
    struct Dropping;

    impl crate::services::search::SearchSource for Dropping {
        fn search(&self, _: &str) -> Vec<crate::services::search::RemoteHit> {
            Vec::new()
        }

        fn run(&self, job: crate::services::catalog::Job) {
            drop(job);
        }
    }

    #[gpui::test]
    fn a_search_the_runner_drops_stops_searching(cx: &mut TestAppContext) {
        use crate::{
            services::{home::NoAiring, upstream::Upstream},
            ui::palette::DEBOUNCE,
        };
        let (root, _, cx) = palette_root(cx);
        cx.update(|_, cx| {
            cx.set_global(Upstream {
                airing: Arc::new(NoAiring),
                search: Arc::new(Dropping),
            });
        });
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("kite");
        cx.executor().advance_clock(DEBOUNCE);
        cx.run_until_parked();
        let palette = root.read_with(cx, |r, _| r.palette().unwrap().clone());
        assert!(!palette.read_with(cx, |p, _| p.searching()));
    }

    #[gpui::test]
    fn an_answer_to_an_older_query_is_dropped(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("ki");
        let palette = root.read_with(cx, |r, _| r.palette().unwrap().clone());
        let old = palette.read_with(cx, |p, _| p.generation());
        cx.simulate_input("te");
        let stale = vec![crate::services::search::RemoteHit {
            key: tracker::sync::WorkKey {
                kind: RKind::Anime,
                id: tracker::RemoteId(77),
            },
            title: "Kingdom of Old".into(),
            year: None,
            titles: tracker::Title::default(),
            cover: None,
        }];
        palette.update(cx, |p, cx| p.apply_hits(old, stale, cx));
        assert!(
            !rows(&root, cx).iter().any(|r| r.contains("Kingdom of Old")),
            "the slow answer for \"ki\" does not replace \"kite\""
        );
    }

    #[gpui::test]
    fn a_work_that_cannot_be_shown_still_has_its_back_button(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        let missing = crate::nav::WorkKey::Remote(tracker::sync::WorkKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(404),
        });
        root.update(cx, |r, cx| r.navigate(Route::Work(missing), cx));
        cx.run_until_parked();
        let back = cx
            .debug_bounds("work-back")
            .expect("the back button is drawn");
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        root.read_with(cx, |r, _| assert_eq!(r.history().current(), Route::Home));
    }

    #[gpui::test]
    fn discover_reads_only_while_it_is_on_top(cx: &mut TestAppContext) {
        use crate::services::{catalog::tests as catalogs, discover::MIN_SHARED, fake_catalog};
        init(cx);
        let fake = fake_catalog::shared();
        // Enough anime for Discover's anime tab to start from Home's
        // read, too few manga for its manga tab.
        for id in 1..=(MIN_SHARED as u64 + 6) {
            fake.put_work(RKind::Anime, id, &format!("Anime {id}"), false);
        }
        fake.put_work(RKind::Manga, 900, "Paper Kites", false);
        let services = cx.new(|_| Services::detached());
        let catalog = catalogs::catalog(&fake, None);
        services.update(cx, |s, _| s.set_catalog(catalog));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.run_until_parked();
        // Home's "Trending now", anime and manga in one read: Discover,
        // behind Home, read nothing.
        assert_eq!(fake.count("browse"), 1, "only Home's mixed trending row");
        assert_eq!(fake.browses()[0].kind, None, "one mixed read");
        let entry = cx
            .debug_bounds("nav-discover")
            .expect("the sidebar links Discover");
        cx.simulate_click(entry.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |r, _| {
            assert_eq!(r.history().current(), Route::Discover);
        });
        assert!(cx.debug_bounds("discover-card-0").is_some());
        assert_eq!(
            fake.count("browse"),
            1,
            "Discover's anime trending view started from Home's read"
        );
        root.update(cx, |r, cx| {
            r.discover
                .update(cx, |d, cx| d.set_tab(crate::nav::MediaKind::Manga, cx));
        });
        cx.executor().advance_clock(crate::ui::discover::DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(
            fake.count("browse"),
            2,
            "one manga in Home's read is too few: the manga tab reads its own"
        );
        assert_eq!(
            fake.browses()[1].kind,
            Some(RKind::Manga),
            "the manga tab's own list"
        );
        cx.simulate_keystrokes("ctrl-1");
        root.update(cx, |r, cx| {
            r.discover.update(cx, |d, cx| {
                d.set_sort(tracker::DiscoverSort::Score, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(fake.count("browse"), 2, "no read behind the library");
    }

    #[gpui::test]
    fn home_reads_no_trending_under_the_first_run(cx: &mut TestAppContext) {
        use crate::{
            services::{catalog::tests as catalogs, fake_catalog},
            settings::FirstRunStep,
        };
        init(cx);
        cx.update(|cx| Prefs::update(cx, |s| s.first_run = Some(FirstRunStep::Folders)));
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "Kite Season", false);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(catalogs::catalog(&fake, None)));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (_root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.run_until_parked();
        assert_eq!(fake.count("browse"), 0, "Home is covered");
    }

    #[gpui::test]
    #[allow(clippy::too_many_lines)] // One link after another, on both pages.
    fn a_works_season_genres_and_tags_open_discover_narrowed_by_them(cx: &mut TestAppContext) {
        use crate::{
            nav::MediaKind as Tab,
            services::{catalog::tests as catalogs, discover::Filters},
            ui::{discover::DEBOUNCE, work_details::tests as fixtures},
        };
        use tracker::{DiscoverSort, Season};
        init(cx);
        let fake = fixtures::fake();
        fake.set_genres(&[("Drama", false), ("Slice of Life", false)]);
        fake.set_tags(&[("Coming of Age", false), ("Kites", false)]);
        let catalog = catalogs::catalog(&fake, Some(catalogs::session(None)));
        // The anime is in the lists (its own page); the manga is not (the
        // tracker's page).
        let lists = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                1,
                "Kite Season",
                ListStatus::Current,
                7,
            )],
            ..RemoteSnapshot::default()
        };
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| {
            s.set_catalog(catalog);
            s.apply(Event::Remote(Arc::new(lists)), cx);
        });
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.simulate_resize(gpui::size(px(1600.0), px(3200.0)));
        cx.run_until_parked();
        let work = |kind, id| {
            Route::Work(WorkKey::Remote(tracker::sync::WorkKey {
                kind,
                id: tracker::RemoteId(id),
            }))
        };
        let open = |cx: &mut gpui::VisualTestContext, route: Route, link: &'static str| {
            root.update(cx, |r, cx| r.navigate(route, cx));
            cx.run_until_parked();
            let at = cx
                .debug_bounds(link)
                .unwrap_or_else(|| panic!("{link} is drawn"));
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            cx.executor().advance_clock(DEBOUNCE);
            cx.run_until_parked();
            root.read_with(cx, |r, cx| {
                assert_eq!(r.history().current(), Route::Discover, "{link}");
                let d = r.discover_view().read(cx);
                (d.tab(), d.filters(), d.drawn_filters(cx))
            })
        };
        let sent = || fake.browses().pop().unwrap();
        let back = |cx: &mut gpui::VisualTestContext, to: Route| {
            cx.simulate_keystrokes("alt-left");
            root.read_with(cx, |r, _| assert_eq!(r.history().current(), to));
        };
        let anime = work(RKind::Anime, 1);
        let only = |f: Filters| Filters {
            sort: DiscoverSort::Popularity,
            ..f
        };

        // The season: that season and its year, far ahead of the clock.
        let (tab, filters, drawn) = open(cx, anime, "work-fact-season-0");
        assert_eq!(tab, Tab::Anime);
        assert_eq!(
            filters,
            only(Filters {
                season: Some(Season::Spring),
                year: Some(2031),
                ..Filters::default()
            })
        );
        assert_eq!(drawn, ["2031", "Spring", "", "Most popular · Spring 2031"]);
        let q = sent();
        assert_eq!(
            (q.filters.season, q.filters.year, q.filters.sort),
            (
                Some(Season::Spring),
                Some(2031),
                Some(DiscoverSort::Popularity)
            )
        );
        assert!(q.filters.genres.is_empty() && q.filters.tags.is_empty());
        back(cx, anime);
        let own_page = |cx: &mut gpui::VisualTestContext| {
            root.read_with(cx, |r, cx| r.work_view().read(cx).tracked_visible())
        };
        assert!(own_page(cx), "the work's own page, as it was");

        // A genre, and nothing else: the season picked before is gone.
        let (tab, filters, drawn) = open(cx, anime, "work-fact-genres-1");
        assert_eq!(tab, Tab::Anime);
        assert_eq!(
            filters,
            only(Filters {
                genres: vec!["Slice of Life".into()],
                ..Filters::default()
            })
        );
        assert_eq!(drawn[..3], ["Any", "Any", "Slice of Life"]);
        let q = sent();
        assert_eq!(q.filters.genres, ["Slice of Life"]);
        assert_eq!((q.filters.season, q.filters.year), (None, None));
        back(cx, anime);

        // A tag.
        let (_, filters, drawn) = open(cx, anime, "work-tag-link-1");
        assert_eq!(
            filters,
            only(Filters {
                tags: vec!["Kites".into()],
                ..Filters::default()
            })
        );
        assert_eq!(drawn[2], "Kites");
        let q = sent();
        assert_eq!(
            (q.filters.tags.as_slice(), q.filters.genres.len()),
            (&["Kites".to_owned()][..], 0)
        );
        back(cx, anime);

        // A studio: its works, newest first, and nothing else.
        fake.put_studio(tracker::StudioId(41), vec![vec![1]]);
        let (_, filters, drawn) = open(cx, anime, "work-fact-studio-0");
        assert_eq!(
            filters,
            Filters {
                sort: DiscoverSort::Newest,
                studio: Some(crate::services::discover::StudioPick {
                    id: tracker::StudioId(41),
                    name: "Hillside Works".into(),
                }),
                ..Filters::default()
            }
        );
        assert!(drawn[3].starts_with("Works by Hillside Works"), "{drawn:?}");
        let q = sent();
        assert_eq!(q.filters.ids, Some(vec![tracker::RemoteId(1)]));
        back(cx, anime);

        // The tracker's page of a manga opens the manga tab.
        let manga = work(RKind::Manga, 2);
        let (tab, filters, drawn) = open(cx, manga, "work-fact-genres-0");
        assert_eq!(tab, Tab::Manga);
        assert_eq!(
            filters,
            only(Filters {
                genres: vec!["Drama".into()],
                ..Filters::default()
            })
        );
        assert_eq!(drawn[2], "Drama");
        let q = sent();
        assert_eq!(
            (q.kind, q.filters.genres.as_slice()),
            (Some(RKind::Manga), &["Drama".to_owned()][..])
        );
        back(cx, manga);
        assert!(!own_page(cx), "the tracker's page");
    }

    #[gpui::test]
    fn view_all_of_trending_opens_discover_on_its_trending_list(cx: &mut TestAppContext) {
        use crate::services::{catalog::tests as catalogs, discover::Filters, fake_catalog};
        use tracker::DiscoverSort;
        init(cx);
        let fake = fake_catalog::shared();
        fake.put_work(RKind::Anime, 1, "Kite Season", false);
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, _| s.set_catalog(catalogs::catalog(&fake, None)));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.run_until_parked();
        root.update(cx, |r, cx| {
            r.discover.update(cx, |d, cx| {
                d.set_tab(crate::nav::MediaKind::Manga, cx);
                d.set_sort(DiscoverSort::Score, cx);
                d.update_filters(|f| f.toggle_genre("Drama"), cx);
            });
        });
        let link = cx
            .debug_bounds("home-trending-open")
            .expect("Home shows trending");
        cx.simulate_click(link.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |r, cx| {
            assert_eq!(r.history().current(), Route::Discover);
            let d = r.discover.read(cx);
            assert_eq!(
                d.tab(),
                crate::nav::MediaKind::Manga,
                "the tab shown is kept"
            );
            assert_eq!(d.filters(), Filters::default(), "nothing narrows it");
            assert_eq!(d.filters().sort, DiscoverSort::Trending);
        });
    }

    #[gpui::test]
    fn show_all_in_progress_opens_the_library_on_that_tabs_list(cx: &mut TestAppContext) {
        use crate::{nav::MediaKind, ui::home::OpenInProgress};
        init(cx);
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
        cx.run_until_parked();
        let watching = ListSel::Status(tracker::ListStatus::Current);
        for tab in [MediaKind::Manga, MediaKind::Anime, MediaKind::Manga] {
            // Left on another list of the other tab first.
            root.update(cx, |r, cx| {
                let other = match tab {
                    MediaKind::Anime => MediaKind::Manga,
                    MediaKind::Manga => MediaKind::Anime,
                };
                r.library.update(cx, |l, cx| {
                    l.select_list(other, ListSel::Status(tracker::ListStatus::Planning), cx);
                });
                r.home.update(cx, |_, cx| {
                    cx.emit(OpenInProgress(tab));
                    cx.emit(Navigate(Route::Library));
                });
            });
            cx.run_until_parked();
            root.read_with(cx, |r, cx| {
                assert_eq!(r.history().current(), Route::Library);
                let l = r.library.read(cx);
                assert_eq!(l.tab(), tab);
                assert_eq!(l.list(), watching, "{tab:?}");
            });
        }
    }

    #[gpui::test]
    fn home_holds_still_while_another_screen_is_on_top(cx: &mut TestAppContext) {
        use crate::ui::home::INTERVAL;
        let (root, _, cx) = palette_root(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let index = |root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext| {
            root.read_with(cx, |r, cx| r.home.read(cx).index())
        };
        // Leave Home with the pointer over the Spotlight: no unhover comes.
        let spot = cx
            .debug_bounds("spotlight")
            .expect("the spotlight is drawn");
        cx.simulate_mouse_move(spot.center(), None, gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-1");
        cx.executor().advance_clock(INTERVAL * 3);
        cx.run_until_parked();
        assert_eq!(index(&root, cx), 0, "no autoplay behind the library");
        cx.simulate_keystrokes("alt-left");
        cx.executor().advance_clock(INTERVAL);
        cx.run_until_parked();
        assert_eq!(index(&root, cx), 1, "back on Home it plays again");
    }

    #[gpui::test]
    fn the_palette_follows_library_changes_while_open(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_input("ember");
        assert!(rows(&root, cx).iter().all(|r| !r.starts_with("library")));
        let services = root.read_with(cx, |r, _| r.services.clone());
        let snapshot = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Manga,
                9,
                "Ember Library",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(snapshot)), cx));
        cx.run_until_parked();
        assert_eq!(rows(&root, cx)[0], "library Ember Library");
    }

    #[gpui::test]
    fn typing_starts_on_the_best_match(cx: &mut TestAppContext) {
        let (root, _, cx) = palette_root(cx);
        cx.simulate_keystrokes("ctrl-k");
        cx.simulate_keystrokes("down");
        cx.simulate_input("s");
        assert_eq!(
            root.read_with(cx, |r, cx| r.palette().unwrap().read(cx).selected()),
            0
        );
    }

    #[gpui::test]
    fn the_first_run_keeps_home_still_and_takes_no_shell_shortcuts(cx: &mut TestAppContext) {
        use crate::{settings::FirstRunStep, ui::home::INTERVAL};
        let (root, _, cx) = palette_root_from(Some(FirstRunStep::Done), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let index = |root: &Entity<AppRoot>, cx: &mut gpui::VisualTestContext| {
            root.read_with(cx, |r, cx| r.home.read(cx).index())
        };
        cx.executor().advance_clock(INTERVAL * 3);
        cx.run_until_parked();
        assert_eq!(index(&root, cx), 0, "no autoplay behind the first run");
        cx.simulate_keystrokes("ctrl-k");
        assert!(
            root.read_with(cx, |r, _| r.palette().is_none()),
            "no palette over the first run"
        );
        cx.simulate_keystrokes("ctrl-,");
        assert_eq!(
            root.read_with(cx, |r, _| r.history().current()),
            Route::Home
        );

        let next = cx.debug_bounds("first-run-next").expect("next is drawn");
        cx.simulate_click(next.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|_, cx| Prefs::settings(cx).first_run.is_none()));
        // The pointer leaves the Spotlight that is now under it.
        let aside = cx.debug_bounds("nav-library").expect("the shell is drawn");
        cx.simulate_mouse_move(aside.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.executor().advance_clock(INTERVAL);
        cx.run_until_parked();
        assert_eq!(index(&root, cx), 1, "Home plays once the first run ends");
        cx.simulate_keystrokes("ctrl-k");
        assert!(root.read_with(cx, |r, _| r.palette().is_some()));
        cx.simulate_keystrokes("ctrl-,");
        root.read_with(cx, |r, _| {
            assert!(
                r.palette().is_none(),
                "the shortcut closes the palette first"
            );
            assert_eq!(r.history().current(), Route::Settings);
        });
    }

    #[gpui::test]
    fn a_cached_screen_redraws_for_its_data_and_not_for_the_sidebar(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let services = cx.new(|_| Services::detached());
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        // Not by a key: the first mouse move after a key switches the input
        // mode, and that redraws the whole window on purpose.
        root.update(cx, |r, cx| r.navigate(Route::Library, cx));
        cx.run_until_parked();
        let library = root.read_with(cx, |r, _| r.library.clone());
        let sidebar = root.read_with(cx, |r, _| r.sidebar.clone());
        let renders = |cx: &mut gpui::VisualTestContext| {
            (
                library.read_with(cx, |l, _| l.renders),
                sidebar.read_with(cx, |s, _| s.renders),
            )
        };
        assert!(cx.debug_bounds("card-0").is_none(), "the library is empty");

        // New data from the services: the screen notifies itself, so its
        // cached frame is dropped and the new work is drawn.
        let before = renders(cx);
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        cx.run_until_parked();
        assert!(renders(cx).0 > before.0, "the library drew again");
        assert!(
            cx.debug_bounds("card-0").is_some(),
            "the new work is on screen"
        );

        // A hover in the sidebar redraws the sidebar and the window, but
        // the library keeps its cached frame.
        let before = renders(cx);
        let home = cx.debug_bounds("nav-home").expect("the entry is drawn");
        cx.simulate_mouse_move(home.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        let after = renders(cx);
        assert!(after.1 > before.1, "the sidebar drew the hover");
        assert_eq!(after.0, before.0, "the library was not drawn again");
        assert!(cx.debug_bounds("card-0").is_some(), "its frame is reused");
    }
}
