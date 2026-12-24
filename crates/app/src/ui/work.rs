// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The work page: banner, cover, title and metadata; Continue, status and
//! score; the lists it is in, with "Add to list"; and the chapters (by
//! volume, under their headings) or the episodes in one list, each read,
//! current or unread ([`super::episode_list`]). The back button
//! names the screen it returns to; alt+left and the mouse's back button
//! do the same through the root.
//!
//! A work with an entry on the tracker also gets what the tracker's own
//! work page shows ([`work_details`](super::work_details)), once its page
//! there arrived: the tabs, the side panel and the Overview, Characters
//! and Staff tabs. Its Episodes (or Chapters) tab is this page's list,
//! with the tracker's states: an anime's episodes that are not out yet,
//! their titles and dates; the chapters on disk stay as they are. A work
//! only on disk keeps the page as it was.

use std::{collections::BTreeMap, rc::Rc};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use tracker::MediaKind as RemoteKind;

use super::{
    Back, BadgeOn, ButtonKind, Navigate, ReadChapter, action_button, cover,
    entry::{
        header::EntryHeader,
        host::{self as entry_host, OpenEntryDialog},
    },
    episode_list::{self, Item as ListItem, Play, Row as ListRow, State},
    episode_rows::{self, InCache, Live, Note, OnDisk},
    icons::{Icon, icon},
    kind_badge,
    layout::{self, ContentBox, page_row},
    library::progress_line,
    remote_work, status_badge,
    tracked::{Tracked, TrackedHost},
    work_details::{self as details, Load, Main, Part, Sections, Tab},
    work_header::{self, Header},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::{MediaKind, Route, WorkKey},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, PlayerState, Services,
        library::{self, Item},
        model::{self, CachedEpisode, ChapterRow},
        playback::{Episode as Playing, PlaybackError},
    },
    theme::{Theme, with_alpha},
};

/// Most episode rows drawn for a work with nothing on disk.
const MAX_EPISODE_ROWS: u32 = 500;

/// Skeleton rows shown while the chapters load.
const SKELETON_ROWS: usize = 4;

/// "Chapter 12", "Volume 3", or the file's name: how a chapter on disk is
/// named on the work page and in the reader.
pub fn chapter_label(r: &ChapterRow, cx: &gpui::App) -> SharedString {
    let mut args = FluentArgs::new();
    match (r.chapter.number, r.volume) {
        (Some(n), _) => {
            args.set("number", n.to_string());
            cx.t_args("work-chapter", &args)
        }
        (None, Some(v)) => {
            args.set("number", v.to_string());
            cx.t_args("work-volume", &args)
        }
        (None, None) => r
            .chapter
            .file
            .path
            .file_name()
            .map_or_else(SharedString::default, |n| {
                n.to_string_lossy().into_owned().into()
            }),
    }
}

/// "Episode 12", or the file's name: how an episode on disk is named in
/// its own row.
pub fn episode_label(r: &ChapterRow, cx: &gpui::App) -> SharedString {
    match r.chapter.number {
        Some(n) => {
            let mut args = FluentArgs::new();
            args.set("number", n.to_string());
            cx.t_args("work-episode", &args)
        }
        None => chapter_label(r, cx),
    }
}

/// What the header's Play names: the episode, and the time it resumes at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderPlay {
    /// The episode's number.
    pub number: u32,
    /// Where it resumes, in seconds, when partly watched.
    pub resume: Option<u64>,
}

/// The header's Play: the next row's, when it has one and a number.
#[must_use]
pub fn header_play(rows: &[ListItem]) -> Option<(Play, HeaderPlay)> {
    let row = episode_list::next_index(rows).and_then(|ix| rows[ix].row())?;
    let play = row.watch.play?;
    let number = row.number?;
    let resume = row.watch.resume.and(row.watch.at_secs);
    Some((play, HeaderPlay { number, resume }))
}

/// A row's note in words.
fn note_text(note: Note, cx: &gpui::App) -> SharedString {
    let mut args = FluentArgs::new();
    match note {
        Note::Next { secs } => {
            args.set("time", clock(secs));
            cx.t_args("work-row-next-at", &args)
        }
        Note::Cached => cx.t("work-row-cached"),
        Note::Streaming { received: None } => cx.t("work-row-streaming"),
        Note::Streaming {
            received: Some(pct),
        } => {
            args.set("percent", pct);
            cx.t_args("work-row-streaming-at", &args)
        }
    }
}

/// Whether the tracker's count, `tracker_progress`, covers a chapter
/// numbered `number`. Chapter 0 and unnumbered ones are never covered:
/// the count says how many were read from chapter 1.
#[must_use]
pub fn read_on_tracker(number: Option<domain::library::Number>, tracker_progress: u32) -> bool {
    number.is_some_and(|n| n.floor() > 0 && n.floor() <= tracker_progress)
}

/// The chapters on disk, in reading order: by volume under each
/// volume's heading, or, without `by_volume` or when none has a volume,
/// one after the other. A chapter counts as read when it was read to the
/// end here, or its number is within `tracker_progress`; the one being
/// read is next, with its page.
pub fn chapter_items(
    rows: &[ChapterRow],
    tracker_progress: u32,
    by_volume: bool,
    cx: &gpui::App,
) -> Vec<ListItem> {
    let current = rows
        .iter()
        .filter(|r| r.progress.is_some_and(|p| !p.completed))
        .max_by_key(|r| r.progress.map(|p| p.updated_at))
        .map(|r| r.chapter.id);
    let row_of = |r: &ChapterRow| {
        let number = r.chapter.number;
        let done =
            r.progress.is_some_and(|p| p.completed) || read_on_tracker(number, tracker_progress);
        let (state, note) = if Some(r.chapter.id) == current {
            let mut a = FluentArgs::new();
            a.set("page", r.progress.map_or(0, |p| p.page) + 1);
            (State::Next, Some(cx.t_args("work-page", &a)))
        } else if done {
            (State::Done, None)
        } else {
            (State::Open, Some(cx.t("work-row-on-disk")))
        };
        ListItem::Row(ListRow {
            number: number.map(domain::library::Number::floor),
            shown: number.map_or_else(SharedString::default, |n| n.to_string().into()),
            title: chapter_label(r, cx),
            date: None,
            state,
            note,
            chapter: Some(r.chapter.id),
            watch: episode_list::Watch::default(),
        })
    };
    if !by_volume || rows.iter().all(|r| r.volume.is_none()) {
        return rows.iter().map(row_of).collect();
    }
    let mut volumes: BTreeMap<Option<u32>, Vec<ListItem>> = BTreeMap::new();
    for r in rows {
        volumes
            .entry(r.volume.map(domain::library::Number::thousandths))
            .or_default()
            .push(row_of(r));
    }
    // Chapters without a volume come last.
    let mut ordered: Vec<_> = volumes.into_iter().collect();
    ordered.sort_by_key(|(v, _)| v.unwrap_or(u32::MAX));
    let mut items = Vec::with_capacity(rows.len() + ordered.len());
    for (volume, rows) in ordered {
        let title = match volume {
            Some(v) => {
                let mut args = FluentArgs::new();
                args.set(
                    "number",
                    domain::library::Number::from_thousandths(v).to_string(),
                );
                cx.t_args("work-volume", &args)
            }
            None => cx.t("work-no-volume"),
        };
        items.push(ListItem::Heading(title));
        items.extend(rows);
    }
    items
}

/// Whether any of `rows` has a volume: then the page offers both ways of
/// ordering them.
#[must_use]
pub fn has_volumes(rows: &[ChapterRow]) -> bool {
    rows.iter().any(|r| r.volume.is_some())
}

/// What the list says when it has no rows, for a work of `kind` with
/// (`on_disk`) or without a local work: a manga's list is of chapters
/// and volumes, an anime's of episodes.
#[must_use]
pub fn empty_list_key(kind: MediaKind, on_disk: bool) -> &'static str {
    match (kind, on_disk) {
        (MediaKind::Anime, _) => "work-no-episodes",
        (MediaKind::Manga, false) => "work-nothing-on-disk",
        (MediaKind::Manga, true) => "work-no-chapters",
    }
}

/// Episodes 1 to `total`, the first `watched` done and the one after
/// them next.
pub fn episode_items(total: u32, watched: u32, cx: &gpui::App) -> Vec<ListItem> {
    (1..=total.min(MAX_EPISODE_ROWS))
        .map(|n| {
            let mut args = FluentArgs::new();
            args.set("number", n);
            let state = if n <= watched {
                State::Done
            } else if n == watched + 1 && watched > 0 {
                State::Next
            } else {
                State::Open
            };
            ListItem::Row(ListRow {
                number: Some(n),
                shown: n.to_string().into(),
                title: cx.t_args("work-episode", &args),
                date: None,
                state,
                note: None,
                chapter: None,
                watch: episode_list::Watch::default(),
            })
        })
        .collect()
}

/// The tracker's rows for a work with nothing on disk: each episode's
/// title when it has one, and its date.
pub fn tracker_items(rows: &[details::Row], kind: MediaKind, cx: &gpui::App) -> Vec<ListItem> {
    let kind = match kind {
        MediaKind::Anime => RemoteKind::Anime,
        MediaKind::Manga => RemoteKind::Manga,
    };
    rows.iter()
        .map(|r| details::list_item(r, kind, cx))
        .collect()
}

/// A work's chapters on disk, with where playback of each episode
/// stopped.
type ChaptersRead = (
    Vec<ChapterRow>,
    BTreeMap<domain::ids::ChapterId, domain::playback::EpisodeProgress>,
);

/// The page.
pub struct WorkView {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    key: Option<WorkKey>,
    back_label: SharedString,
    chapters: Vec<ChapterRow>,
    /// The local work `chapters` were read for: a page on a tracker entry
    /// whose link moves to another work, or goes, drops them at once
    /// rather than list the old work's until the new read lands.
    chapters_of: Option<domain::ids::WorkId>,
    /// The chapters of a local work are being read: the list shows a
    /// skeleton, not "nothing to show".
    loading: bool,
    /// Chapters by volume (the default), or all in order.
    by_volume: bool,
    /// The work open, from the library: worked out when it changes, not
    /// on every frame.
    item: Option<Item>,
    /// Its rows, and the language they were written in; `None` when the
    /// work or its chapters changed since.
    rows: Option<(&'static str, Rc<Vec<ListItem>>)>,
    /// How many times the rows were built, and the page drawn, for tests.
    regrouped: usize,
    frames: usize,
    scroll: SmoothScrollHandle,
    load: Option<Task<()>>,
    /// The tracker's page of the work and its sections, when it has an
    /// entry there.
    tracked: Tracked,
    /// Chapters are read at once, for tests: the read lands before the
    /// next frame, as it may in the app.
    #[cfg(test)]
    inline_reads: bool,
    /// The entry's controls, for a work the tracker knows.
    entry_header: Entity<EntryHeader>,
    /// "Find volumes", which takes focus back when its panel closes.
    find_focus: gpui::FocusHandle,
    /// Where playback of each episode on disk stopped.
    playback: BTreeMap<domain::ids::ChapterId, domain::playback::EpisodeProgress>,
    /// The work's episodes in the stream cache, and the downloads they
    /// were read from.
    cached: Vec<CachedEpisode>,
    cached_from: Option<Vec<u64>>,
    cache_load: Option<Task<()>>,
    /// What plays now, as the rows last showed it.
    live: Option<Live>,
    /// Whether Play was asked for on this page, and how it went: the list
    /// says why it failed.
    asked: Asked,
}

/// Play asked for on a work page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
    /// Not since the page opened.
    Not,
    /// It was, of the player.
    Played,
    /// There was no mpv to play with.
    NoMpv,
}

/// Play on a work page found no usable mpv: the root shows what to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MpvNeeded;

/// Play on a work page plays a file on disk or a cached stream: a
/// one-click Play still picking on its own gives way to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayingHere;

/// What "Find episodes" searches for, for an anime with an entry on
/// the tracker: its titles there, and the entry its releases are placed
/// on; by hand, for no episode yet, and from no control. A download of
/// anime goes to a tracker entry, so a work only on disk has none.
pub(crate) fn find_episodes_request(
    item: &Item,
    services: &crate::services::Services,
) -> Option<super::find_episodes::OpenFindEpisodes> {
    use crate::services::match_titles::MatchTitles;
    if item.tab != MediaKind::Anime {
        return None;
    }
    let remote = item.remote?;
    let titles = item
        .entry
        .as_ref()
        .map(|e| MatchTitles::of(&e.media))
        .filter(|t| !t.is_empty())
        .or_else(|| services.match_titles(remote))
        .filter(|t| !t.is_empty())?;
    Some(super::find_episodes::OpenFindEpisodes {
        title: item.title.clone(),
        titles,
        local: item.local.as_ref().map(|w| w.work.id),
        remote: Some(remote),
        format: None,
        episodes: item.entry.as_ref().and_then(|e| e.media.episodes),
        episode: None,
        unsure: None,
        auto: None,
        from: None,
    })
}

/// How one-click Play picks a release: what Settings → Player keeps,
/// its subtitle languages following the UI language until set.
fn play_prefs(cx: &gpui::App) -> crate::feeds::find::anime::play::PlayPrefs {
    crate::prefs::Prefs::play_prefs(cx)
}

/// "12:40", or "1:02:05" past the hour: a saved position, `secs` in.
#[must_use]
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// What the player plays now, as a row shows it: its file or cached
/// stream, how far it got and, for a stream, how much has arrived.
#[must_use]
pub fn live_of(
    now: Option<&crate::services::playback::NowPlaying>,
    downloads: &[crate::services::activity::Download],
) -> Option<Live> {
    let now = now?;
    let play = match now.episode? {
        Playing::Chapter(id) => Play::Chapter(id),
        Playing::Streamed { download, file } => Play::Cached { download, file },
    };
    let at = match (now.snapshot.position, now.snapshot.duration) {
        (Some(p), Some(d)) if d.as_secs() > 0.0 => {
            let t = (p.as_secs() / d.as_secs()).clamp(0.0, 1.0) * 1000.0;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to 0..=1000 first"
            )]
            let t = t as u16;
            Some(t)
        }
        _ => None,
    };
    let received = match play {
        Play::Cached { download, .. } => downloads
            .iter()
            .find(|d| i64::try_from(d.id).ok() == Some(download.raw()))
            .map(|d| {
                let pct = (d.progress.clamp(0.0, 1.0) * 100.0).floor();
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to 0..=100 first"
                )]
                let pct = pct as u8;
                pct
            }),
        _ => None,
    };
    Some(Live { play, at, received })
}

/// The downloads among `downloads` that the page of the tracker's entry
/// `remote` shows episodes of, by id: those picked for it, and those
/// its cached episodes are in (`cached`), as a batch picked for another
/// season with this season's episodes in it. When they change, its
/// cached episodes are read again.
#[must_use]
pub fn downloads_of(
    downloads: &[crate::services::activity::Download],
    remote: tracker::sync::WorkKey,
    cached: &[CachedEpisode],
) -> Vec<u64> {
    downloads
        .iter()
        .filter(|d| {
            d.remote == Some(remote)
                || cached
                    .iter()
                    .any(|c| u64::try_from(c.download.raw()).ok() == Some(d.id))
        })
        .map(|d| d.id)
        .collect()
}

impl TrackedHost for WorkView {
    fn tracked(&mut self) -> &mut Tracked {
        &mut self.tracked
    }

    fn tracked_changed(&mut self, part: Option<Part>, cx: &mut Context<Self>) {
        // The page or its schedule: the list's rows may change.
        if matches!(part, None | Some(Part::Episodes)) {
            self.rows = None;
        }
        // Its cover, for the screens that have no list entry to take it
        // from, as a download's row.
        if part.is_none()
            && let remote_work::PageState::Ready(d) = self.tracked.state()
        {
            let key = tracker::sync::WorkKey {
                kind: d.card.media.kind,
                id: d.card.media.id,
            };
            let cover = crate::services::covers::best(&d.card.cover);
            self.services
                .update(cx, |s, cx| s.note_cover(key, cover, cx));
        }
    }
}

impl EventEmitter<Navigate> for WorkView {}
impl EventEmitter<super::discover::OpenDiscover> for WorkView {}
impl EventEmitter<OpenEntryDialog> for WorkView {}
impl EventEmitter<Back> for WorkView {}
impl EventEmitter<ReadChapter> for WorkView {}
impl EventEmitter<super::find_volumes::OpenFindVolumes> for WorkView {}
impl EventEmitter<super::find_episodes::OpenFindEpisodes> for WorkView {}
impl EventEmitter<MpvNeeded> for WorkView {}
impl EventEmitter<PlayingHere> for WorkView {}

impl WorkView {
    /// A page with nothing open.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        // An image arrived: redrawn only while on screen; shown again, the
        // page redraws anyway.
        cx.observe(&images, |this, _, cx| {
            if this.tracked.visible() {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Library {
                this.refresh_item(cx);
                this.reload(cx);
                this.sync_tracked(false, cx);
                this.read_cached(true, cx);
            }
            // What plays, the downloads or why Play failed: the rows may
            // change.
            if *changed == Changed::Status {
                this.follow_playback(cx);
            }
            // A sign-in, sign-out or another account may change what the
            // tracker's part may show: read it again under the new session.
            if *changed == Changed::Status {
                this.tracked.reload_if_stale(cx);
            }
            cx.notify();
        })
        .detach();
        let scroll = SmoothScrollHandle::new();
        let tracked = Tracked::new(services.clone(), scroll.clone(), cx);
        let entry_header = cx.new(EntryHeader::new);
        entry_host::wire(
            &entry_header,
            services.clone(),
            |this: &Self, _| this.entry_target(),
            cx,
        );
        Self {
            entry_header,
            services,
            images,
            key: None,
            back_label: SharedString::default(),
            chapters: Vec::new(),
            chapters_of: None,
            loading: false,
            by_volume: true,
            item: None,
            rows: None,
            regrouped: 0,
            frames: 0,
            scroll,
            load: None,
            tracked,
            #[cfg(test)]
            inline_reads: false,
            find_focus: cx.focus_handle().tab_stop(true),
            playback: BTreeMap::new(),
            cached: Vec::new(),
            cached_from: None,
            cache_load: None,
            live: None,
            asked: Asked::Not,
        }
    }

    /// Follows the player: the row of what plays shows how far it got,
    /// and when another episode plays or playback ends, the positions
    /// saved and the watched episodes are read again (G6, G8).
    fn follow_playback(&mut self, cx: &mut Context<Self>) {
        let s = self.services.read(cx);
        let live = live_of(s.now_playing(), s.downloads());
        if live != self.live {
            let moved = live.map(|l| l.play) != self.live.map(|l| l.play);
            self.live = live;
            self.rows = None;
            if moved {
                self.reload(cx);
                self.read_cached(true, cx);
            }
        }
        self.read_cached(false, cx);
    }

    /// Reads the work's episodes in the stream cache off the UI thread:
    /// when its cached downloads changed, or `again`.
    fn read_cached(&mut self, again: bool, cx: &mut Context<Self>) {
        let remote = self
            .item
            .as_ref()
            .filter(|i| i.tab == MediaKind::Anime)
            .and_then(|i| i.remote);
        let s = self.services.read(cx);
        let (Some(remote), Some(store)) = (remote, s.store().cloned()) else {
            self.cached.clear();
            self.cached_from = None;
            return;
        };
        let ids = downloads_of(s.downloads(), remote, &self.cached);
        if !again && self.cached_from.as_ref() == Some(&ids) {
            return;
        }
        self.cached_from = Some(ids);
        let id = remote.id;
        #[cfg(test)]
        if self.inline_reads {
            self.cached = model::load_cached(&store, id);
            self.rows = None;
            return;
        }
        let read = cx
            .background_executor()
            .spawn(async move { model::load_cached(&store, id) });
        self.cache_load = Some(cx.spawn(async move |this, cx| {
            let cached = read.await;
            let _ = this.update(cx, |this, cx| {
                this.cached = cached;
                this.rows = None;
                cx.notify();
            });
        }));
    }

    /// The focus handle of "Find volumes", for tests.
    #[cfg(test)]
    pub(crate) fn find_focus(&self) -> &gpui::FocusHandle {
        &self.find_focus
    }

    /// Opens `key`. `back_label` names where the back button returns.
    pub fn open(&mut self, key: WorkKey, back_label: SharedString, cx: &mut Context<Self>) {
        if self.key != Some(key) {
            self.key = Some(key);
            self.chapters.clear();
            self.playback.clear();
            self.cached_from = None;
            self.asked = Asked::Not;
            self.by_volume = true;
            self.scroll.handle().set_offset(gpui::Point::default());
            self.tracked.nav().reset();
        }
        self.back_label = back_label;
        self.refresh_item(cx);
        self.reload(cx);
        self.sync_tracked(true, cx);
        self.read_cached(false, cx);
        self.follow_playback(cx);
        cx.notify();
    }

    /// Opens the tracker's page of the work, when it has an entry there:
    /// as the user does when `navigated`, else as the lists or the library
    /// changed, which never asks again for a page that failed.
    fn sync_tracked(&mut self, navigated: bool, cx: &mut Context<Self>) {
        // On disk, a manga's Chapters tab is the files: no schedule to
        // read. An anime's lists every episode, on disk or not.
        let on_disk = self.item.as_ref().is_some_and(|i| i.local.is_some());
        let anime = self
            .item
            .as_ref()
            .is_some_and(|i| i.tab == MediaKind::Anime);
        self.tracked.want_episodes(!on_disk || anime);
        // A work on disk opens on its own chapters.
        self.tracked.set_first_tab(if on_disk {
            Tab::Episodes
        } else {
            Tab::Overview
        });
        match self.item.as_ref().and_then(|i| i.remote) {
            Some(remote) if navigated => {
                self.tracked.open(remote, cx);
            }
            Some(remote) => self.tracked.follow(remote, cx),
            None => self.tracked.close(),
        }
    }

    /// Tells the page whether it is on screen: the tracker's sections are
    /// read only then.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.tracked.set_visible(visible, cx);
    }

    /// The tracker's part, for tests.
    #[cfg(test)]
    pub(crate) fn tracked_part(&mut self) -> &mut Tracked {
        &mut self.tracked
    }

    /// Whether the page counts itself on screen, for tests.
    #[cfg(test)]
    pub(crate) fn tracked_visible(&self) -> bool {
        self.tracked.visible()
    }

    /// Whether the tracker's tabs show: the work has an entry there and
    /// a tracker to read it from. They show while its page loads, with
    /// grey blocks, so nothing jumps when it arrives or is read again.
    fn tabbed(&self) -> bool {
        self.item.as_ref().is_some_and(|i| i.remote.is_some())
            && !matches!(
                self.tracked.state(),
                remote_work::PageState::Idle
                    | remote_work::PageState::Failed(remote_work::Failure::Unavailable)
            )
    }

    /// What the back button says.
    #[must_use]
    pub fn back_label(&self) -> &SharedString {
        &self.back_label
    }

    /// The chapters loaded, for tests.
    #[must_use]
    pub fn chapters(&self) -> &[ChapterRow] {
        &self.chapters
    }

    /// Whether the chapters are being read, for tests.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Puts the chapters by volume, or all in order.
    pub fn set_by_volume(&mut self, by_volume: bool, cx: &mut Context<Self>) {
        if self.by_volume != by_volume {
            self.by_volume = by_volume;
            self.rows = None;
            cx.notify();
        }
    }

    /// The local work whose chapters the page lists: the one opened, or,
    /// for an entry opened from the tracker's lists, the local work linked
    /// to it, which a download placed for it may have just made.
    fn local_id(&self) -> Option<domain::ids::WorkId> {
        match self.key? {
            WorkKey::Local(id) => Some(id),
            WorkKey::Remote(_) => self.item.as_ref()?.local.as_ref().map(|l| l.work.id),
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let local = self.local_id();
        if local != self.chapters_of {
            self.chapters_of = local;
            self.chapters.clear();
            self.playback.clear();
            self.rows = None;
            self.load = None;
        }
        let (Some(id), Some(store)) = (local, self.services.read(cx).store().cloned()) else {
            self.loading = false;
            return;
        };
        self.loading = true;
        let anime = self
            .item
            .as_ref()
            .is_some_and(|i| i.tab == MediaKind::Anime);
        let read_all = move || {
            let rows = model::load_chapters(&store, id)?;
            let playback = if anime {
                model::load_episode_progress(&store, &rows)?
            } else {
                BTreeMap::new()
            };
            Ok((rows, playback))
        };
        #[cfg(test)]
        if self.inline_reads {
            self.load = None;
            let rows = read_all();
            self.chapters_read(id, rows, cx);
            return;
        }
        let read = cx.background_executor().spawn(async move { read_all() });
        self.load = Some(cx.spawn(async move |this, cx| {
            let rows = read.await;
            let _ = this.update(cx, |this, cx| this.chapters_read(id, rows, cx));
        }));
    }

    /// The chapters of `id` were read: listed, unless the page moved on
    /// to another work meanwhile.
    fn chapters_read(
        &mut self,
        id: domain::ids::WorkId,
        rows: storage::Result<ChaptersRead>,
        cx: &mut Context<Self>,
    ) {
        if self.local_id() != Some(id) {
            return;
        }
        self.loading = false;
        match rows {
            Ok((rows, playback)) => {
                self.chapters = rows;
                self.playback = playback;
                self.rows = None;
            }
            Err(e) => tracing::warn!("cannot read the chapters: {e}"),
        }
        cx.notify();
    }

    /// The work open, as the "Edit entry" dialog names it.
    fn entry_target(&self) -> Option<OpenEntryDialog> {
        let item = self.item.as_ref()?;
        Some(OpenEntryDialog {
            key: item.remote?,
            title: item.title.clone(),
            cover: item.entry.as_ref().and_then(|e| e.cover.clone()),
        })
    }

    /// The entry's controls, for tests.
    #[must_use]
    pub fn entry_header(&self) -> &Entity<EntryHeader> {
        &self.entry_header
    }

    /// Looks the work up again in the library.
    fn refresh_item(&mut self, cx: &gpui::App) {
        let s = self.services.read(cx);
        self.item = self
            .key
            .and_then(|key| library::find(s.local(), s.remote(), key));
        self.rows = None;
    }

    /// The rows of `item`; built again only when the work, its chapters,
    /// their order or the language changed.
    fn list_rows(&mut self, item: &Item, cx: &gpui::App) -> Rc<Vec<ListItem>> {
        let language = cx.global::<crate::i18n::I18n>().language();
        if let Some((built_in, rows)) = &self.rows
            && *built_in == language
        {
            return Rc::clone(rows);
        }
        let anime = item.tab == MediaKind::Anime;
        let tracker_rows = self
            .tracked
            .details()
            .filter(|_| (item.local.is_none() || anime) && item.remote.is_some())
            .and_then(|d| {
                let episodes = self.tracked.sections().map(|s| &s.episodes);
                match (item.tab, episodes) {
                    (MediaKind::Anime, Some(Load::Ready(e))) => Some(details::rows_at(
                        d,
                        Some(e),
                        item.progress,
                        self.tracked.now(),
                    )),
                    (MediaKind::Manga, _) => {
                        Some(details::rows_at(d, None, item.progress, self.tracked.now()))
                    }
                    _ => None,
                }
            })
            .filter(|rows| !rows.is_empty());
        let rows = Rc::new(if anime {
            self.anime_items(item, tracker_rows.as_deref(), cx)
        } else if item.local.is_some() {
            chapter_items(&self.chapters, item.progress, self.by_volume, cx)
        } else if let Some(rows) = tracker_rows {
            tracker_items(&rows, item.tab, cx)
        } else if item.tab == MediaKind::Anime {
            item.total
                .map_or_default(|t| episode_items(t, item.progress, cx))
        } else {
            Vec::new()
        });
        self.rows = Some((language, Rc::clone(&rows)));
        self.regrouped += 1;
        rows
    }

    /// An anime's rows: the tracker's (else 1 to its count) with the
    /// files on disk, the episodes in the stream cache and what plays
    /// ([`episode_rows`]).
    fn anime_items(
        &self,
        item: &Item,
        tracker_rows: Option<&[details::Row]>,
        cx: &gpui::App,
    ) -> Vec<ListItem> {
        let base = match tracker_rows {
            Some(rows) => tracker_items(rows, item.tab, cx),
            None => item
                .total
                .map_or_default(|t| episode_items(t, item.progress, cx)),
        };
        let base = base
            .into_iter()
            .filter_map(|i| match i {
                ListItem::Row(r) => Some(r),
                ListItem::Heading(_) => None,
            })
            .collect();
        let disk: Vec<OnDisk> = self
            .chapters
            .iter()
            .map(|r| {
                let played = self.playback.get(&r.chapter.id);
                // A whole episode only: 5.5, a recap, is not episode 5,
                // and gets a row of its own.
                let number = r
                    .chapter
                    .number
                    .map(domain::library::Number::floor)
                    .filter(|&n| domain::library::Number::whole(n) == r.chapter.number);
                OnDisk {
                    chapter: r.chapter.id,
                    number,
                    shown: r
                        .chapter
                        .number
                        .map_or_else(SharedString::default, |n| n.to_string().into()),
                    title: episode_label(r, cx),
                    watched: r.progress.is_some_and(|p| p.completed)
                        || played.is_some_and(|p| p.watched.is_some()),
                    position: played.and_then(|p| p.position),
                }
            })
            .collect();
        let cache: Vec<InCache> = self
            .cached
            .iter()
            .map(|c| InCache {
                download: c.download,
                file: c.file,
                number: c.number,
                watched: c.playback.is_some_and(|p| p.watched.is_some()),
                position: c.playback.and_then(|p| p.position),
            })
            .collect();
        let facts = episode_rows::Facts {
            base,
            disk: &disk,
            cache: &cache,
            live: self.live,
            remote: self.find_episodes_request(item, cx).is_some(),
        };
        episode_rows::episode_rows(facts, &|note| note_text(note, cx))
    }

    fn meta(item: &Item, cx: &gpui::App) -> SharedString {
        let mut parts: Vec<String> = Vec::new();
        let media = item.entry.as_ref().map(|e| &e.media);
        let mut args = FluentArgs::new();
        match item.tab {
            MediaKind::Anime => {
                if let Some(n) = media.and_then(|m| m.episodes) {
                    args.set("count", n);
                    parts.push(cx.t_args("meta-episodes", &args).to_string());
                }
            }
            MediaKind::Manga => {
                if let Some(n) = media.and_then(|m| m.volumes) {
                    args.set("count", n);
                    parts.push(cx.t_args("meta-volumes", &args).to_string());
                }
                if let Some(n) = media.and_then(|m| m.chapters) {
                    let mut args = FluentArgs::new();
                    args.set("count", n);
                    parts.push(cx.t_args("meta-chapters", &args).to_string());
                }
            }
        }
        if let Some(y) = media.and_then(|m| m.start_year) {
            parts.push(y.to_string());
        }
        parts.join(" · ").into()
    }

    /// A figure of the stats line: `value` in bold ink, then `label`.
    fn stat(value: SharedString, label: SharedString, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .flex()
            .flex_none()
            .gap(theme.spacing.xs)
            .child(
                div()
                    .font_weight(theme.weights.bold)
                    .text_color(theme.colors.text)
                    .child(value),
            )
            .child(label)
    }

    fn stats(item: &Item, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let anime = item.tab == MediaKind::Anime;
        let total = item.total.map_or_else(|| "?".to_owned(), |t| t.to_string());
        let read = Self::stat(
            format!("{} / {total}", item.progress).into(),
            cx.t(if anime {
                "work-stat-watched"
            } else {
                "work-stat-read"
            }),
            cx,
        );
        let disk = item.local.as_ref().map(|w| {
            let mut a = FluentArgs::new();
            a.set("count", w.progress.chapters_total);
            Self::stat(
                w.progress.chapters_total.to_string().into(),
                cx.t_args("work-stat-on-disk", &a),
                cx,
            )
        });
        let folder: Option<SharedString> = item
            .local
            .as_ref()
            .map(|w| w.work.path.display().to_string().into());
        div()
            .debug_selector(|| "work-stats".into())
            .flex()
            .flex_wrap()
            .gap_x(theme.spacing.xl)
            .gap_y(theme.spacing.xs)
            .pt(px(14.0))
            .border_t_1()
            .border_color(c.border)
            .text_size(theme.text.caption)
            .text_color(c.text_muted)
            .child(read)
            .children(disk)
            .when_some(folder, |d, path| {
                d.child(
                    div()
                        .id("work-folder")
                        .min_w_0()
                        .max_w(px(360.0))
                        .truncate()
                        .tooltip(super::activity::tooltip(path.clone()))
                        .child(path),
                )
            })
    }

    /// The header's "Play episode N" or "Continue episode N", for an
    /// anime with a next episode to play.
    fn header_play_button(
        item: &Item,
        rows: &[ListItem],
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let theme = Theme::get(cx).clone();
        (item.tab == MediaKind::Anime)
            .then(|| header_play(rows))
            .flatten()
            .map(|(play, label)| {
                let mut a = FluentArgs::new();
                a.set("number", label.number);
                let text = cx.t_args(
                    if label.resume.is_some() {
                        "work-continue-episode"
                    } else {
                        "work-play-episode"
                    },
                    &a,
                );
                action_button(
                    "work-play",
                    div()
                        .flex()
                        .items_center()
                        .gap(theme.spacing.sm)
                        .child(icon(Icon::Play, 16.0, theme.colors.on_accent))
                        .child(text)
                        .children(label.resume.map(|secs| {
                            div()
                                .text_color(with_alpha(theme.colors.on_accent, 0.75))
                                .child(clock(secs))
                        })),
                    ButtonKind::Primary,
                    cx,
                )
                .debug_selector(|| "work-play".into())
                .on_click(cx.listener(move |this, _, _, cx| this.play(play, cx)))
            })
    }

    /// "Find episodes", for an anime with an entry on the tracker; the
    /// `primary` button when there is no episode left to play.
    fn find_episodes_button(
        &self,
        item: &Item,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let find_kind = if primary {
            ButtonKind::Primary
        } else {
            ButtonKind::Secondary
        };
        self.find_episodes_request(item, cx).map(|open| {
            action_button(
                "work-find-episodes",
                cx.t("work-find-episodes"),
                find_kind,
                cx,
            )
            .debug_selector(|| "work-find-episodes".into())
            .track_focus(&self.find_focus)
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(open.clone())))
        })
    }

    /// The header's details; `synopsis` goes under the title.
    fn info(
        &self,
        item: &Item,
        header: Header,
        width: Pixels,
        synopsis: Option<AnyElement>,
        rows: &[ListItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let key = item.key;
        let play_button = Self::header_play_button(item, rows, cx);
        let can_continue = item.local.is_some() && item.tab == MediaKind::Manga;
        // A work the tracker knows has its entry's controls; one only on
        // disk, its status alone.
        let controls = item.remote.map(|key| {
            let data = entry_host::header_data(
                self.services.read(cx),
                key,
                item.entry.as_ref().map(|e| &e.media),
                item.entry.as_ref(),
                self.tracked.details().and_then(|d| d.favourite),
                width,
            );
            self.entry_header.update(cx, |h, cx| h.set(data, cx));
            div()
                .debug_selector(|| "work-status".into())
                .w_full()
                .child(self.entry_header.clone())
                .children(entry_host::refusal_line(&self.services, key, cx))
        });
        let status = item.entry.as_ref().filter(|_| controls.is_none()).map(|_| {
            status_badge(item.status, item.tab, BadgeOn::Surface, cx)
                .debug_selector(|| "work-status".into())
        });
        let continue_button = can_continue.then(|| {
            let mut a = FluentArgs::new();
            a.set("line", progress_line(item, cx).to_string());
            action_button(
                "work-continue",
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(icon(Icon::Play, 16.0, theme.colors.on_accent))
                    .child(cx.t_args("work-continue", &a)),
                ButtonKind::Primary,
                cx,
            )
            .debug_selector(|| "work-continue".into())
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(Navigate(Route::Reader(key)));
            }))
        });
        let find_button = self.find_request(item, cx).map(|open| {
            action_button(
                "work-find-volumes",
                cx.t("work-find-volumes"),
                ButtonKind::Secondary,
                cx,
            )
            .debug_selector(|| "work-find-volumes".into())
            .track_focus(&self.find_focus)
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(open.clone())))
        });
        let primary = play_button.is_none() && item.tab == MediaKind::Anime;
        let find_episodes = self.find_episodes_button(item, primary, cx);
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::kind_line(
                kind_badge(item.tab, cx),
                Self::meta(item, cx),
                cx,
            ))
            .child({
                // The title as drawn, for the title-language tests.
                let title = item.title.clone();
                div()
                    .debug_selector(move || format!("work-title:{title}"))
                    .child(
                        work_header::title(item.title.clone().into(), header.title, cx)
                            .debug_selector(|| "work-title".into()),
                    )
            })
            .children(synopsis)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.md)
                    .mt(theme.spacing.xs)
                    .children(continue_button)
                    .children(play_button)
                    .children(find_button)
                    .children(find_episodes)
                    .children(status),
            )
            .children(controls)
            .child(Self::stats(item, cx))
            .into_any_element()
    }

    /// What "Find volumes" searches for, for a manga: the tracker's
    /// titles when the work has an entry there, else its title on disk.
    fn find_request(
        &self,
        item: &Item,
        cx: &gpui::App,
    ) -> Option<super::find_volumes::OpenFindVolumes> {
        use crate::services::match_titles::MatchTitles;
        if item.tab != MediaKind::Manga {
            return None;
        }
        // The entry the page shows, else the work's page kept on disk.
        let tracker = item
            .entry
            .as_ref()
            .map(|e| MatchTitles::of(&e.media))
            .filter(|t| !t.is_empty())
            .or_else(|| {
                item.remote
                    .and_then(|key| self.services.read(cx).match_titles(key))
            });
        let titles = tracker
            .or_else(|| {
                item.local
                    .as_ref()
                    .map(|w| MatchTitles::local(&w.work.title))
            })
            .filter(|t| !t.is_empty())?;
        Some(super::find_volumes::OpenFindVolumes {
            title: item.title.clone(),
            titles,
            local: item.local.as_ref().map(|w| w.work.id),
            remote: item.remote,
            from: Some(self.find_focus.clone()),
        })
    }

    /// What "Find episodes" searches for, for an anime with an entry on
    /// the tracker: its titles there, and the entry its releases are
    /// placed on. A download of anime goes to a tracker entry, so a work
    /// only on disk has none.
    fn find_episodes_request(
        &self,
        item: &Item,
        cx: &gpui::App,
    ) -> Option<super::find_episodes::OpenFindEpisodes> {
        let mut open = find_episodes_request(item, self.services.read(cx))?;
        open.from = Some(self.find_focus.clone());
        Some(open)
    }

    /// The section's heading row, then its list with the list's tools;
    /// under the tracker's tabs, the Episodes tab. `view_h` is the page's
    /// viewport height.
    fn chapters_section(
        &self,
        item: &Item,
        width: Pixels,
        rows: &Rc<Vec<ListItem>>,
        view_h: Pixels,
        cx: &mut Context<Self>,
    ) -> [AnyElement; 2] {
        let theme = Theme::get(cx).clone();
        let switch = item.local.is_some() && has_volumes(&self.chapters);
        let by_volume = self.by_volume;
        let anime = item.tab == MediaKind::Anime;
        let summary = Self::summary(rows, anime, cx);
        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                work_header::section_heading(
                    cx.t(if anime {
                        "work-episodes"
                    } else {
                        "work-chapters"
                    }),
                    cx,
                )
                .flex_1(),
            )
            .when(switch, |d| {
                d.child(super::chip(
                    "work-by-volume",
                    cx.t("work-by-volume"),
                    by_volume,
                    cx,
                    cx.listener(|this, _, _, cx| this.set_by_volume(true, cx)),
                ))
                .child(super::chip(
                    "work-all-chapters",
                    cx.t("work-all-chapters"),
                    !by_volume,
                    cx,
                    cx.listener(|this, _, _, cx| this.set_by_volume(false, cx)),
                ))
            })
            .children(summary)
            .into_any_element();
        let body = div()
            .debug_selector(|| "work-groups".into())
            .flex()
            .flex_col()
            .gap(px(14.0));
        let body = if rows.is_empty() && (self.loading || self.tracker_rows_pending(item)) {
            body.child(Self::skeleton(width, cx))
        } else if rows.is_empty() {
            body.child(super::muted(
                cx.t(empty_list_key(item.tab, item.local.is_some())),
                cx,
            ))
        } else {
            let open = Self::chapter_opener(item, cx);
            let (play, find) = if anime {
                (Some(Self::row_player(cx)), Some(Self::row_finder(cx)))
            } else {
                (None, None)
            };
            // Brought into view once the header is settled: the tracker's
            // synopsis, still to come, would push the list down after it.
            let settling = matches!(self.tracked.state(), remote_work::PageState::Loading);
            let parts = episode_list::draw(
                &episode_list::List {
                    items: Rc::clone(rows),
                    kind: if anime {
                        RemoteKind::Anime
                    } else {
                        RemoteKind::Manga
                    },
                    width,
                    view_h,
                    reveal: self.tracked.reveal(),
                    settling,
                    open,
                    play,
                    find,
                },
                self.tracked.nav(),
                cx,
            );
            body.children(self.play_notice(cx))
                .children(parts.tools)
                .child(parts.list)
        };
        [heading, body.into_any_element()]
    }

    /// Why Play asked for on this page could not play, as a line over
    /// the list: no mpv, or what failed.
    fn play_notice(&self, cx: &gpui::App) -> Option<AnyElement> {
        let key = if self.asked == Asked::NoMpv {
            "work-mpv-needed"
        } else {
            match self
                .services
                .read(cx)
                .play_failed()
                .filter(|_| self.asked == Asked::Played)?
            {
                PlaybackError::NotFound => "work-play-failed-not-found",
                PlaybackError::NotPlayable => "work-play-failed-not-playable",
                PlaybackError::Player => "work-play-failed-player",
                PlaybackError::Store => "work-play-failed-store",
                PlaybackError::Stream(_) | PlaybackError::Replaced => "work-play-failed-stream",
            }
        };
        let theme = Theme::get(cx);
        Some(
            div()
                .debug_selector(|| "work-play-notice".into())
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .text_size(theme.text.caption)
                .text_color(theme.colors.error)
                .child(icon(Icon::Alert, 16.0, theme.colors.error))
                .child(cx.t(key))
                .into_any_element(),
        )
    }

    /// Plays from a row.
    fn row_player(cx: &Context<Self>) -> episode_list::PlayRow {
        let view = cx.weak_entity();
        Rc::new(move |play, cx| {
            let _ = view.update(cx, |this, cx| this.play(play, cx));
        })
    }

    /// Finds releases from a row.
    fn row_finder(cx: &Context<Self>) -> episode_list::FindRow {
        let view = cx.weak_entity();
        Rc::new(move |n, cx| {
            let _ = view.update(cx, |this, cx| this.find_episode(n, false, cx));
        })
    }

    /// The number of the row that plays `play`, in the rows last built.
    fn number_of(&self, play: Play) -> Option<u32> {
        let (_, rows) = self.rows.as_ref()?;
        rows.iter()
            .find_map(|i| i.row().filter(|r| r.watch.play == Some(play)))
            .and_then(|r| r.number)
    }

    /// What the player names an episode: "Example Anime · Episode 4".
    fn play_title(&self, play: Play, cx: &gpui::App) -> String {
        let work = self.item.as_ref().map_or_default(|i| i.title.clone());
        match self.number_of(play) {
            Some(n) => {
                let mut args = FluentArgs::new();
                args.set("number", n);
                format!("{work} · {}", cx.t_args("work-episode", &args))
            }
            None => work,
        }
    }

    /// Play, from a row or the header: the file on disk or the cached
    /// stream plays; an episode not on disk gets a release picked and
    /// streamed (one-click Play), or the release list when "Always let me
    /// choose" is on. With no mpv ready, mpv is looked for again and the
    /// play goes ahead once it is found; when it is not, it says so.
    pub fn play(&mut self, play: Play, cx: &mut Context<Self>) {
        let ready = matches!(
            self.services.read(cx).player_state(),
            PlayerState::Ready { .. }
        );
        if !ready {
            let page = cx.weak_entity();
            let waits = self.services.update(cx, |s, cx| {
                s.check_player_for_play(
                    move |found, cx| {
                        let _ = page.update(cx, |this, cx| {
                            if found {
                                this.play(play, cx);
                            } else {
                                this.no_mpv(cx);
                            }
                        });
                    },
                    cx,
                )
            });
            if !waits {
                self.no_mpv(cx);
            }
            return;
        }
        self.asked = Asked::Played;
        let title = self.play_title(play, cx);
        if !matches!(play, Play::Episode(_)) {
            cx.emit(PlayingHere);
        }
        match play {
            Play::Chapter(chapter) => {
                self.services
                    .update(cx, |s, cx| s.play_chapter(chapter, title, cx));
            }
            Play::Cached { download, file } => {
                let companions = self
                    .cached
                    .iter()
                    .find(|c| c.download == download && c.file == file)
                    .map_or_default(|c| c.companions.clone());
                let file = usize::try_from(file).unwrap_or(usize::MAX);
                self.services.update(cx, |s, cx| {
                    s.play_stream(download, file, companions, title, None, cx);
                });
            }
            Play::Episode(n) => self.find_episode(n, true, cx),
        }
        cx.notify();
    }

    /// Play found no mpv to start: the dialog says what to do.
    fn no_mpv(&mut self, cx: &mut Context<Self>) {
        self.asked = Asked::NoMpv;
        cx.emit(MpvNeeded);
        cx.notify();
    }

    /// Opens "Find episodes" narrowed to episode `n`; to `play` it, as
    /// one-click Play, which picks on its own unless the user always
    /// chooses.
    fn find_episode(&mut self, n: u32, play: bool, cx: &mut Context<Self>) {
        let Some(item) = self.item.clone() else {
            return;
        };
        let Some(mut open) = self.find_episodes_request(&item, cx) else {
            return;
        };
        open.episode = domain::episode::EpisodeNumber::whole(n);
        let prefs = play_prefs(cx);
        open.auto = (play && !prefs.always_choose).then_some(prefs);
        cx.emit(open);
    }

    /// "N of M watched" (or read) beside the heading, when there are rows.
    fn summary(rows: &[ListItem], anime: bool, cx: &Context<Self>) -> Option<gpui::Div> {
        let theme = Theme::get(cx);
        let done = rows
            .iter()
            .filter(|i| i.row().is_some_and(|r| r.state == State::Done))
            .count();
        let total = rows.iter().filter(|i| i.row().is_some()).count();
        (total > 0).then(|| {
            let mut args = FluentArgs::new();
            args.set("done", done);
            args.set("total", total);
            div()
                .flex_none()
                .text_size(theme.text.caption)
                .text_color(theme.colors.text_muted)
                .child(cx.t_args(
                    if anime {
                        "remote-work-watched-of"
                    } else {
                        "remote-work-read-of"
                    },
                    &args,
                ))
        })
    }

    /// Opens a manga's chapters on disk in the reader, from their rows.
    fn chapter_opener(item: &Item, cx: &Context<Self>) -> Option<episode_list::OpenChapter> {
        match item.key {
            WorkKey::Local(work) if item.tab == MediaKind::Manga => {
                let view = cx.weak_entity();
                Some(Rc::new(move |chapter, cx| {
                    let _ = view.update(cx, |_, cx| {
                        cx.emit(ReadChapter { work, chapter });
                    });
                }))
            }
            _ => None,
        }
    }

    /// Rows of grey bars where the chapters will be, while they load.
    fn skeleton(width: Pixels, cx: &gpui::App) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        div()
            .debug_selector(|| "work-skeleton".into())
            .w(width.min(px(episode_list::LIST_MAX)))
            .flex()
            .flex_col()
            .children((0..SKELETON_ROWS).map(|i| {
                div()
                    .h(px(episode_list::ROW_H))
                    .px(px(16.0))
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .when(i > 0, |d| d.border_t_1().border_color(c.border))
                    .child(work_header::skeleton_bar(px(28.0), px(12.0), cx).bg(c.surface_raised))
                    .child(
                        work_header::skeleton_bar(
                            px(if i % 2 == 0 { 220.0 } else { 160.0 }),
                            px(12.0),
                            cx,
                        )
                        .bg(c.surface_raised),
                    )
            }))
    }

    fn back_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let on_click = cx.listener(|_, _, _, cx| cx.emit(Back));
        work_header::back_button(
            "work-back",
            work_header::short_label(&self.back_label),
            &self.back_label,
            cx,
            on_click,
        )
        .into_any_element()
    }

    /// The banner's wash and the cover of `item`. The page draws its own
    /// cover beside the banner: the wash alone. A linked work whose list
    /// entry is not held still gets the tracker's cover, from the page
    /// read for it.
    fn art(&self, item: &Item, theme: &Theme, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let page_cover = self
            .tracked
            .details()
            .and_then(|d| crate::services::covers::best(&d.card.cover));
        let banner = cover::item_banner_wash_or(
            item,
            page_cover.as_ref(),
            &self.images,
            work_header::banner_corners(),
            cx,
        );
        let cover = cover::item_cover_or(
            item,
            page_cover.as_ref(),
            &self.images,
            true,
            theme.radii.md,
            cx,
        );
        [banner, cover]
    }

    /// The page laid out in `area`, the width the screen really has.
    fn page(&mut self, area: Pixels, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        let header = Header::at(cb.width, &theme);
        let page = div()
            .id("work-page")
            .debug_selector(|| "work-page".into())
            .size_full()
            .overflow_y_scroll()
            // Only up and down: a sideways swipe over a row of cards
            // scrolls the row, never the page.
            .restrict_scroll_to_axis()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            // No top padding: the banner starts at the top of the screen.
            .pb(theme.layout.page_bottom);
        let Some(item) = self.item.clone() else {
            // Nothing to show, but the frame and the way back are there.
            let back = self.back_button(cx);
            let page = page
                .child(work_header::banner_band(
                    div().into_any_element(),
                    back,
                    cb,
                    cx,
                ))
                .child(page_row(
                    cb,
                    div()
                        .debug_selector(|| "work-missing".into())
                        .pt(theme.spacing.xl)
                        .flex()
                        .justify_center()
                        .child(super::muted(cx.t("work-missing"), cx)),
                ));
            return div()
                .size_full()
                .child(
                    self.tracked
                        .nav()
                        .page_bar(smooth_scroll(&self.scroll, page)),
                )
                .into_any_element();
        };
        let [banner_art, cover_art] = self.art(&item, &theme, cx);

        let tabbed = self.tabbed();
        let tab = self.tracked.tab();
        // The list is the Episodes tab, or the whole page without tabs.
        let list_shown = !tabbed || tab == Tab::Episodes;
        let list_width = if tabbed {
            details::main_width(cb.width, &theme)
        } else {
            cb.width
        };
        self.frames += 1;
        let rows = if list_shown || item.tab == MediaKind::Anime {
            self.list_rows(&item, cx)
        } else {
            Rc::new(Vec::new())
        };
        let view_h = match self.scroll.handle().bounds().size.height {
            h if h > px(0.0) => h,
            _ => window.viewport_size().height,
        };
        let back = self.back_button(cx);
        // The tracker's synopsis, for a work with an entry there.
        let synopsis = self
            .tracked
            .details()
            .filter(|_| item.remote.is_some())
            .and_then(|d| d.synopsis.as_deref())
            .map(|text| {
                let width = details::synopsis_width(cb.width, header);
                details::synopsis(text, width, &self.tracked, window, cx)
            });
        let info = self.info(
            &item,
            header,
            header.info_width(cb.width),
            synopsis,
            &rows,
            cx,
        );
        let page = page
            .child(work_header::banner_band(banner_art, back, cb, cx))
            .child(page_row(cb, work_header::top(header, cover_art, info, cx)));
        let [heading, list] = self.chapters_section(&item, list_width, &rows, view_h, cx);
        let page = match item.remote.filter(|_| tabbed) {
            Some(remote) => {
                let [tabs, body] = self.tracker_rows(remote.kind, &item, cb, [heading, list], cx);
                page.child(tabs).child(body)
            }
            None => page
                .child(page_row(cb, heading).mt(theme.layout.section_gap))
                .child(page_row(cb, list).mt(px(14.0))),
        };
        div()
            .size_full()
            .child(
                self.tracked
                    .nav()
                    .page_bar(smooth_scroll(&self.scroll, page)),
            )
            .into_any_element()
    }

    /// The tracker's tabs and, under them, the side panel beside the open
    /// tab's sections, two rows of the page in `cb`; the Episodes tab is
    /// `list`, this page's heading and cards.
    fn tracker_rows(
        &self,
        kind: RemoteKind,
        item: &Item,
        cb: ContentBox,
        list: [AnyElement; 2],
        cx: &mut Context<Self>,
    ) -> [gpui::Div; 2] {
        let theme = Theme::get(cx).clone();
        let t = &self.tracked;
        let tab = t.tab();
        let tabs = details::tabs(tab, kind, cx);
        let width = details::main_width(cb.width, &theme);
        let Some(d) = t.details() else {
            // Loading, or failed: the list stays; the rest waits, or says
            // why it cannot come.
            let failed = match t.state() {
                remote_work::PageState::Failed(why) => Some(*why),
                _ => None,
            };
            let main = match (tab, failed) {
                (Tab::Episodes, _) => list.into_iter().collect(),
                (_, Some(_)) => Vec::new(),
                (_, None) => vec![details::main_skeleton(width, cx)],
            };
            let side = match failed {
                Some(why) => details::page_failed(why, cx),
                None => details::side_skeleton(cx),
            };
            return [
                page_row(cb, tabs),
                page_row(cb, remote_work::body(cb.width, main, Some(side), cx)),
            ];
        };
        let none = Sections::default();
        let sections = t.sections().unwrap_or(&none);
        let m = Main {
            details: d,
            sections,
            width,
            now: t.now(),
            images: &self.images,
            scroll: self.scroll.handle(),
            reveal: t.reveal(),
            language: self.services.read(cx).title_language(),
            tracked: t,
        };
        let main: Vec<AnyElement> = match tab {
            Tab::Overview => details::overview(&m, cx),
            Tab::Episodes => {
                let failed = if let Load::Failed(why) = &sections.episodes
                    && item.tab == MediaKind::Anime
                    && item.local.is_none()
                {
                    Some(details::failed(Part::Episodes, *why, cx))
                } else {
                    None
                };
                failed.into_iter().chain(list).collect()
            }
            Tab::Characters | Tab::Staff => vec![details::credits_tab(&m, tab, cx)],
        };
        let side = details::side_panel(d, sections, t.spoilers(), cx);
        [
            page_row(cb, tabs),
            page_row(cb, remote_work::body(cb.width, main, Some(side), cx)),
        ]
    }

    /// Whether the tracker's rows for the list are still on their way.
    fn tracker_rows_pending(&self, item: &Item) -> bool {
        (item.local.is_none() || self.chapters.is_empty())
            && item.tab == MediaKind::Anime
            && self.tabbed()
            && self
                .tracked
                .sections()
                .is_none_or(|s| matches!(s.episodes, Load::Idle | Load::Loading))
    }
}

impl Render for WorkView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Laid out in the width the screen really has: the window less the
        // sidebar and any docked reader.
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.page(size.width, window, cx))
        })
    }
}

#[cfg(test)]
#[path = "work_tracked_tests.rs"]
mod tracked_tests;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use domain::{
        ids::{ChapterId, WorkId},
        library::{Chapter, ChapterFile, ContentHash, Number},
        progress::ChapterProgress,
        time::Timestamp,
    };
    use gpui::TestAppContext;

    use super::*;

    pub(super) fn row(
        id: i64,
        volume: Option<u32>,
        number: u32,
        progress: Option<(bool, i64)>,
    ) -> ChapterRow {
        ChapterRow {
            chapter: Chapter {
                id: ChapterId::from_raw(id),
                work: WorkId::from_raw(1),
                volume: None,
                number: Number::whole(number),
                title: None,
                file: ChapterFile {
                    path: PathBuf::from(format!("c{number}.cbz")),
                    size: 1,
                    modified: Timestamp::EPOCH,
                    hash: ContentHash::from_bytes([0; 32]),
                },
                missing_since: None,
            },
            volume: volume.and_then(Number::whole),
            progress: progress.map(|(completed, at)| ChapterProgress {
                page: 11,
                completed,
                updated_at: Timestamp::from_millis(at),
            }),
        }
    }

    /// What `items` hold: headings as `# title`, rows as their state.
    fn shape(items: &[ListItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                ListItem::Heading(t) => format!("# {t}"),
                ListItem::Row(r) => format!("{}:{:?}", r.shown, r.state),
            })
            .collect()
    }

    #[gpui::test]
    fn chapters_go_by_volume_with_read_current_and_unread(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let rows = [
            row(1, Some(1), 1, Some((true, 1))),
            row(2, Some(1), 2, None),
            row(3, Some(2), 3, Some((false, 5))),
            row(4, Some(2), 4, None),
            row(5, None, 5, None),
        ];
        let items = cx.update(|cx| chapter_items(&rows, 2, true, cx));
        // Chapter 2 is read on the tracker; chapter 3 was left on page 12.
        assert_eq!(
            shape(&items),
            [
                "# Volume 1",
                "1:Done",
                "2:Done",
                "# Volume 2",
                "3:Next",
                "4:Open",
                "# Without a volume",
                "5:Open"
            ]
        );
        let current = items[4].row().unwrap();
        assert_eq!(current.note.as_deref(), Some("Page 12"));
        assert_eq!(items[1].row().unwrap().title, "Chapter 1");
        assert_eq!(items[5].row().unwrap().note.as_deref(), Some("On disk"));
    }

    /// The stored work titled `title`.
    fn titled(store: &storage::Store, title: &str) -> domain::ids::WorkId {
        store
            .works(None)
            .unwrap()
            .into_iter()
            .find(|w| w.title == title)
            .unwrap()
            .id
    }

    /// Links `work` to the tracker's entry 10, as placement does.
    fn link(
        store: &storage::Store,
        tracker: &domain::tracker::TrackerKey,
        work: domain::ids::WorkId,
    ) {
        store
            .set_link(domain::tracker::TrackerLink {
                work,
                tracker: tracker.clone(),
                remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(10)),
                status: None,
                score: None,
                remote_progress: None,
                synced_at: None,
            })
            .unwrap();
    }

    /// A page open on a tracker entry with nothing on disk lists the
    /// chapters of the local work a placed download linked to it, as soon
    /// as the library says it changed: no navigation.
    #[gpui::test]
    fn a_tracker_entrys_page_lists_the_chapters_placed_for_it(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::services::{
            Config,
            model::{self, RemoteSnapshot},
            session::Fixed,
            sync::{self, tests as fixtures},
            worker::Event,
        };
        crate::ui::library::tests::init(cx);
        let f = fixtures::fixture();
        let key = sync::tracker_key(f.fake.as_ref());
        let config = Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Manga,
                10,
                "Lantern Atlas",
                ListStatus::Current,
                0,
            )],
            ..RemoteSnapshot::default()
        };
        let local = |store: &storage::Store| {
            Event::Local(Arc::new(model::load_local(store, Some(&key)).unwrap()))
        };
        services.update(cx, |s, cx| {
            s.apply(Event::Remote(Arc::new(remote)), cx);
            s.apply(local(&f.store), cx);
        });
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(services.clone(), images, cx));
        let entry = WorkKey::Remote(RemoteKey {
            kind: RKind::Manga,
            id: tracker::RemoteId(10),
        });
        view.update(cx, |v, cx| v.open(entry, "Library".into(), cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.chapters().is_empty()));

        // Placement links the work on disk to the entry, then reports the
        // library read again.
        let work = titled(&f.store, "Lantern Atlas");
        link(&f.store, &key, work);
        services.update(cx, |s, cx| s.apply(local(&f.store), cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.chapters().len()), 4);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let rows = items(&view, cx);
        assert_eq!(rows.iter().filter(|i| i.row().is_some()).count(), 4);

        // The link moves to another work: the old work's chapters go at
        // once, and the new one's take their place.
        let other = titled(&f.store, "Salt Road");
        assert!(f.store.remove_link(work, &key).unwrap());
        link(&f.store, &key, other);
        services.update(cx, |s, cx| s.apply(local(&f.store), cx));
        assert!(
            view.read_with(cx, |v, _| v.chapters().is_empty()),
            "the old work's chapters are not listed under the new one"
        );
        cx.run_until_parked();
        let works: Vec<_> = view.read_with(cx, |v, _| {
            v.chapters().iter().map(|r| r.chapter.work).collect()
        });
        assert_eq!(works, vec![other; 4]);

        // Unlinked: nothing on disk for the entry any more.
        assert!(f.store.remove_link(other, &key).unwrap());
        services.update(cx, |s, cx| s.apply(local(&f.store), cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.chapters().is_empty()));
    }

    #[gpui::test]
    fn an_empty_list_names_chapters_for_manga_and_episodes_for_anime(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let said = |kind, on_disk| cx.update(|cx| cx.t(empty_list_key(kind, on_disk)));
        assert_eq!(
            said(MediaKind::Manga, true),
            "No chapters or volumes to show."
        );
        assert_eq!(
            said(MediaKind::Manga, false),
            "No chapters on disk. Add the folder that holds them in Settings."
        );
        assert_eq!(said(MediaKind::Anime, true), "No episodes to show.");
        assert_eq!(said(MediaKind::Anime, false), "No episodes to show.");
    }

    #[gpui::test]
    fn episodes_mark_the_next_one(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let items = cx.update(|cx| episode_items(4, 2, cx));
        assert_eq!(shape(&items), ["1:Done", "2:Done", "3:Next", "4:Open"]);
    }

    #[gpui::test]
    fn episodes_come_in_one_list_without_runs(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let items = cx.update(|cx| episode_items(26, 0, cx));
        assert_eq!(items.len(), 26);
        assert!(items.iter().all(|i| i.row().is_some()), "no headings");
    }

    #[gpui::test]
    fn all_chapters_drops_the_headings_and_volumes_alone_keep_them(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let rows: Vec<_> = (1..=14)
            .map(|n| row(i64::from(n), Some(1 + (n - 1) / 7), n, None))
            .collect();
        let by_volume = cx.update(|cx| chapter_items(&rows, 0, true, cx));
        let headings: Vec<_> = by_volume.iter().filter(|i| i.row().is_none()).collect();
        assert_eq!(headings.len(), 2);
        let all = cx.update(|cx| chapter_items(&rows, 0, false, cx));
        assert_eq!(all.len(), 14);
        assert!(all.iter().all(|i| i.row().is_some()));
        // Without any volume, no headings either way.
        let loose: Vec<_> = (1..=3).map(|n| row(i64::from(n), None, n, None)).collect();
        let items = cx.update(|cx| chapter_items(&loose, 0, true, cx));
        assert_eq!(shape(&items), ["1:Open", "2:Open", "3:Open"]);
        assert!(!has_volumes(&loose) && has_volumes(&rows));
    }

    #[gpui::test]
    fn the_page_of_a_listed_work_shows_its_list_cover_and_banner(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::{
            services::{model::RemoteSnapshot, worker::Event},
            ui::cover::testing::{Recorder, url, with_art},
        };
        crate::ui::library::tests::init(cx);
        let recorder = Recorder::install(cx);
        let services = cx.new(|_| Services::detached());
        let remote = RemoteSnapshot {
            entries: vec![with_art(fake::entry(
                RKind::Anime,
                4,
                "Kite Season",
                ListStatus::Current,
                1,
            ))],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(services, images, cx));
        let key = WorkKey::Remote(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(4),
        });
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        cx.run_until_parked();
        assert!(recorder.asked(&url("list-cover/4.png")));
        assert!(recorder.asked(&url("list-banner/4.png")));
    }

    #[gpui::test]
    fn a_listed_manga_offers_find_volumes_with_its_tracker_titles(cx: &mut TestAppContext) {
        use std::{cell::RefCell, rc::Rc, sync::Arc};

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::{
            services::{model::RemoteSnapshot, worker::Event},
            ui::find_volumes::OpenFindVolumes,
        };
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let mut manga = fake::entry(RKind::Manga, 6, "Example Manga", ListStatus::Current, 1);
        manga.media.synonyms = vec!["Sample Synonym".into()];
        let remote = RemoteSnapshot {
            entries: vec![
                manga,
                fake::entry(RKind::Anime, 7, "Kite Season", ListStatus::Current, 1),
            ],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(services, images, cx));
        cx.simulate_resize(gpui::size(px(1280.0), px(900.0)));
        let asked: Rc<RefCell<Vec<OpenFindVolumes>>> = Rc::default();
        let seen = asked.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, open: &OpenFindVolumes, _| {
                seen.borrow_mut().push(open.clone());
            })
            .detach();
        });
        let key = |kind, id| {
            WorkKey::Remote(RemoteKey {
                kind,
                id: tracker::RemoteId(id),
            })
        };
        view.update(cx, |v, cx| v.open(key(RKind::Anime, 7), "Home".into(), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("work-find-volumes").is_none(), "manga only");

        view.update(cx, |v, cx| v.open(key(RKind::Manga, 6), "Home".into(), cx));
        cx.run_until_parked();
        let at = cx.debug_bounds("work-find-volumes").expect("the button");
        cx.simulate_click(at.center(), gpui::Modifiers::none());
        let asked = asked.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].titles.main(), Some("Example Manga"));
        assert_eq!(asked[0].titles.synonyms, ["Sample Synonym"]);
        assert_eq!(asked[0].local, None);
    }

    /// A window over a listed anime with `episodes` episodes, open.
    fn long_page(
        cx: &mut TestAppContext,
        episodes: u32,
    ) -> (
        Entity<WorkView>,
        Entity<Services>,
        &mut gpui::VisualTestContext,
    ) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::services::{model::RemoteSnapshot, worker::Event};
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        // Two works of that length: 4 is opened, 5 is there to open next.
        let entries = [(4, "Kite Season"), (5, "Quiet Station")]
            .map(|(id, title)| {
                let mut entry = fake::entry(RKind::Anime, id, title, ListStatus::Current, 1);
                entry.media.episodes = Some(episodes);
                entry
            })
            .into();
        let remote = RemoteSnapshot {
            entries,
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        let (view, cx) = cx.add_window_view(|_, cx| WorkView::new(s, images, cx));
        let key = WorkKey::Remote(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(4),
        });
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        draw(cx);
        (view, services, cx)
    }

    fn draw(cx: &mut gpui::VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// The rows the page holds, as built last.
    pub(super) fn items(
        view: &Entity<WorkView>,
        cx: &mut gpui::VisualTestContext,
    ) -> Rc<Vec<ListItem>> {
        view.read_with(cx, |v, _| Rc::clone(&v.rows.as_ref().expect("built").1))
    }

    /// The rows the frame just drawn should hold: those the page shows,
    /// and a viewport more each way, from where it put the page and the
    /// rows.
    pub(super) fn expected_drawn(cx: &mut gpui::VisualTestContext, len: usize) -> (usize, usize) {
        let page = cx.debug_bounds("work-page").expect("the page is drawn");
        let rows = cx
            .debug_bounds("work-list-rows")
            .expect("the rows are drawn");
        let h = page.size.height.as_f32();
        let per = (h / episode_list::ROW_H).ceil();
        let first = ((page.top() - rows.top()).as_f32() / episode_list::ROW_H).floor() - per;
        let last = ((page.bottom() - rows.top()).as_f32() / episode_list::ROW_H).ceil() + per;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "clamped to the row count first"
        )]
        let clamp = |v: f32| v.clamp(0.0, len as f32) as usize;
        (clamp(first), clamp(last))
    }

    pub(super) fn assert_drawn(view: &Entity<WorkView>, cx: &mut gpui::VisualTestContext) {
        let len = items(view, cx).len();
        let drawn = view.read_with(cx, |v, _| v.tracked.nav().drawn());
        assert_eq!(drawn, expected_drawn(cx, len));
    }

    #[gpui::test]
    fn a_long_episode_list_draws_only_what_is_near_the_viewport(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 500);
        let (from, to) = view.read_with(cx, |v, _| v.tracked.nav().drawn());
        assert_eq!(from, 0);
        assert!(to > 0 && to < 200, "drew {from}..{to} of 500");
        // The list is as tall as with every row drawn.
        let rows = bounds(cx, "work-list-rows");
        assert_eq!(rows.size.height, px(500.0 * episode_list::ROW_H));
        // At the bottom, the last rows are drawn and the first are not.
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        let max = scroll.handle().max_offset().y;
        scroll.handle().set_offset(gpui::point(px(0.0), -max));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        let (from, to) = view.read_with(cx, |v, _| v.tracked.nav().drawn());
        assert_eq!(to, 500);
        assert!(from > 300, "{from}");
        assert!(cx.debug_bounds("work-row-500").is_some());
    }

    #[gpui::test]
    fn the_rows_drawn_cover_the_viewport_and_one_more_each_way(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 500);
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        for y in [0.0, -3000.0, -9000.0] {
            scroll.handle().set_offset(gpui::point(px(0.0), px(y)));
            view.update(cx, |_, cx| cx.notify());
            draw(cx);
            assert_drawn(&view, cx);
        }
    }

    #[gpui::test]
    fn a_new_work_does_not_use_the_last_ones_layout(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 500);
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        scroll
            .handle()
            .set_offset(gpui::point(px(0.0), px(-9000.0)));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert!(view.read_with(cx, |v, _| v.tracked.nav().drawn().0) > 100);
        let other = WorkKey::Remote(tracker::sync::WorkKey {
            kind: tracker::MediaKind::Anime,
            id: tracker::RemoteId(5),
        });
        view.update(cx, |v, cx| v.open(other, "Home".into(), cx));
        draw(cx);
        // From the top, where the new page opens, and laid out afresh.
        assert_eq!(view.read_with(cx, |v, _| v.tracked.nav().drawn().0), 0);
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert_drawn(&view, cx);
    }

    #[gpui::test]
    fn the_rows_follow_a_change_of_language(cx: &mut TestAppContext) {
        let (view, _, cx) = long_page(cx, 3);
        let title = |view: &Entity<WorkView>, cx: &mut gpui::VisualTestContext| {
            items(view, cx)[0].row().unwrap().title.to_string()
        };
        assert_eq!(title(&view, cx), "Episode 1");
        cx.update(|_, cx| cx.set_global(crate::i18n::I18n::new("es")));
        view.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert_eq!(title(&view, cx), "Episodio 1");
    }

    #[gpui::test]
    fn frames_do_not_look_the_work_up_again(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use tracker::{ListStatus, MediaKind as RKind, fake};

        use crate::services::{library::calls, model::RemoteSnapshot, worker::Event};
        let (view, services, cx) = long_page(cx, 12);
        let before = calls::get().find;
        for _ in 0..3 {
            view.update(cx, |_, cx| cx.notify());
            draw(cx);
        }
        assert_eq!(calls::get().find, before, "no lookup per frame");
        // A library change is picked up.
        let entry = fake::entry(RKind::Anime, 4, "Kite Season", ListStatus::Current, 7);
        let remote = RemoteSnapshot {
            entries: vec![entry],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        draw(cx);
        assert_eq!(
            view.read_with(cx, |v, _| v.item.as_ref().map(|i| i.progress)),
            Some(7)
        );
        let items = items(&view, cx);
        assert_eq!(items[6].row().unwrap().state, State::Done);
        assert_eq!(items[7].row().unwrap().state, State::Next);
    }

    /// A listed anime of `episodes` episodes open beside a sidebar, in a
    /// window `w` × `h`. Returns the screen's left and right edges.
    fn framed(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
        episodes: u32,
    ) -> (
        Entity<WorkView>,
        gpui::Pixels,
        gpui::Pixels,
        &mut gpui::VisualTestContext,
    ) {
        framed_beside(cx, w, h, episodes, px(0.0))
    }

    /// [`framed`] with a panel `dock` wide on the right, as the docked
    /// reader.
    fn framed_beside(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
        episodes: u32,
        dock: gpui::Pixels,
    ) -> (
        Entity<WorkView>,
        gpui::Pixels,
        gpui::Pixels,
        &mut gpui::VisualTestContext,
    ) {
        use std::sync::Arc;

        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake, sync::WorkKey as RemoteKey};

        use crate::{
            services::{model::RemoteSnapshot, worker::Event},
            ui::layout::testing::Beside,
        };
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let mut entry = fake::entry(
            RKind::Anime,
            4,
            "A title long enough to wrap over two lines of the header",
            ListStatus::Planning,
            0,
        );
        entry.media.episodes = Some(episodes);
        let remote = RemoteSnapshot {
            entries: vec![entry],
            ..RemoteSnapshot::default()
        };
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote)), cx));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let view = cx.new(|cx| WorkView::new(services, images, cx));
        let theme = Theme::shelf_dark("sans-serif".into());
        let left = crate::ui::sidebar::width_at(px(w), &theme);
        let screen = view.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Beside {
            left,
            right: dock,
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(w), px(h)));
        let key = WorkKey::Remote(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(4),
        });
        view.update(cx, |v, cx| v.open(key, "Library · Planning".into(), cx));
        draw(cx);
        draw(cx);
        (view, left, px(w) - dock, cx)
    }

    fn bounds(cx: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Bounds<Pixels> {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    #[gpui::test]
    fn on_a_wide_window_the_page_is_centred_in_the_content_box(cx: &mut TestAppContext) {
        let (_, left, right, cx) = framed(cx, 2560.0, 1440.0, 24);
        // The banner runs edge to edge of the screen, from its top.
        let banner = bounds(cx, "work-banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?} {left:?}..{right:?}"
        );
        assert_eq!(banner.top(), bounds(cx, "work-page").top());
        assert_eq!(
            bounds(cx, "work-banner-scrim"),
            bounds(cx, "work-banner-art")
        );
        // The box: 1500 wide, the same margin each side of it.
        let page = bounds(cx, "work-top");
        assert!((page.size.width - px(1500.0)).abs() < px(1.0), "{page:?}");
        let margins = (page.left() - left, right - page.right());
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
        // The way back sits over the banner, at the box's left edge.
        let back = bounds(cx, "work-back");
        assert!((back.left() - page.left()).abs() <= px(0.5), "{back:?}");
        assert!(banner.contains(&back.origin), "{back:?}");
        for selector in ["work-groups", "work-info", "work-list"] {
            let b = bounds(cx, selector);
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{selector}: {b:?} outside {page:?}"
            );
        }
        // The list keeps the prototype's width instead of filling the box.
        let list = bounds(cx, "work-list");
        assert!(list.size.width <= px(episode_list::LIST_MAX), "{list:?}");
        let info = bounds(cx, "work-info");
        assert!(
            info.size.width <= px(work_header::INFO_MAX) + px(0.5),
            "{info:?}"
        );
        // The status is the coloured badge, and there is one heading.
        assert!(cx.debug_bounds("work-status").is_some());
    }

    #[gpui::test]
    fn at_the_minimum_window_nothing_runs_past_the_screen(cx: &mut TestAppContext) {
        let (_, left, right, cx) = framed(cx, 880.0, 600.0, 24);
        let banner = bounds(cx, "work-banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?}"
        );
        let page = bounds(cx, "work-top");
        assert!(page.left() >= left && page.right() <= right, "{page:?}");
        for selector in [
            "work-top",
            "work-cover",
            "work-info",
            "work-title",
            "work-stats",
            "work-groups",
            "work-list",
            "work-back",
        ] {
            let b = bounds(cx, selector);
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{selector}: {b:?} outside {page:?}"
            );
        }
        // The cover shrinks, and the details stay beside it.
        let cover = bounds(cx, "work-cover");
        assert_eq!(cover.size.width, px(work_header::NARROW_COVER));
        let info = bounds(cx, "work-info");
        assert!(info.left() > cover.right(), "{info:?} {cover:?}");
    }

    #[gpui::test]
    fn beside_the_dock_at_the_minimum_window_the_page_still_fits(cx: &mut TestAppContext) {
        let (_, dock) = crate::ui::layout::testing::docked(880.0);
        let (_, left, right, cx) = framed_beside(cx, 880.0, 600.0, 24, dock);
        let banner = bounds(cx, "work-banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?}"
        );
        let page = bounds(cx, "work-top");
        assert!(page.left() >= left && page.right() <= right, "{page:?}");
        for selector in [
            "work-top",
            "work-info",
            "work-title",
            "work-list",
            "work-back",
        ] {
            let b = bounds(cx, selector);
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{selector}: {b:?} outside {page:?}"
            );
        }
    }
}
