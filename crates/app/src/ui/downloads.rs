// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Downloads screen (M2 plan, flows F4, F6 and F7): every download
//! with its work, its release, where it is in its life and what can be
//! done with it.
//!
//! - **Rows** are the download service's ([`DownloadControl::rows`]):
//!   the stored download and, while the engine runs, its numbers. They
//!   are read off the UI thread when the services say something changed
//!   ([`Changed::Status`], at most once a second for the downloads'
//!   numbers; for where the player is in the episode it plays, which it
//!   reports four times a second, only once that was saved, as the rows
//!   show it), and the screen draws again
//!   only when what it shows changed: no timer, no redraw per frame.
//! - **Filters**: all, active, seeding, done, and the ones that need the
//!   user (failed, waiting, a link left as it was), with their counts.
//!   The list is virtual: only the rows in view are drawn.
//! - **Words**: titles are the work's in the user's title form when the
//!   lists know it, else the title stored with the download; the
//!   release's title is shown on one line, cleaned. Failures and waits
//!   are said in our words ([`FailureReason::message`]).
//! - **Removing** asks first, in a dialog that says in one line what goes;
//!   deleting the library copy is off unless ticked.
//! - **Anime** (M3 plan, flow G10): a row names the episodes it covers,
//!   says whether it is in the stream cache, and is "Streaming" while
//!   one of its videos plays, "Moving to library" while Keep moves it.
//!   Play starts its next episode not watched, resumed where it stopped:
//!   its library chapter when it has one, else streamed from the engine
//!   with its subtitles and audio. Keep moves a cached one into the
//!   library.

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use domain::download::{DownloadPurpose, DownloadState};
use domain::episode::EpisodeRange;
use domain::ids::{ChapterId, DownloadId};
use domain::library::MediaKind;
use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, relative, uniform_list,
};

use super::{
    ButtonKind, FocusNext, FocusPrevious, Navigate, action_button, button,
    feeds::tag,
    focusable,
    icons::{Icon, icon},
    kind_badge,
    layout::{self, ContentBox},
    scrollbar, segmented, state_panel,
};
use crate::{
    i18n::{I18n, Translate},
    nav::{Route, WorkKey},
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Changed, Services, convert,
        downloads::{
            DownloadControl, DownloadRow, EpisodeFile, Episodes, FailureReason, LinkChoice,
            size_text,
        },
        playback::{Episode, StreamedCompanion},
    },
    theme::Theme,
    ui::activity,
};

/// The widest the list gets, centred in the page.
pub const LIST_MAX: Pixels = px(1180.0);
/// Under this list width the buttons go under the text.
pub const NARROW_BELOW: Pixels = px(640.0);
/// A row's height with the buttons beside the text.
pub const ROW_WIDE: Pixels = px(96.0);
/// A row's height with the buttons under the text: room for two lines
/// of them.
pub const ROW_NARROW: Pixels = px(184.0);

/// Which rows the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Every download.
    #[default]
    All,
    /// On its way: fetching, queued, downloading, checking, paused,
    /// being added to the library.
    Active,
    /// In the stream cache.
    Cache,
    /// Complete, and giving back to the swarm.
    Seeding,
    /// Finished.
    Done,
    /// Failed, waiting on something, or with a link left as it was.
    Attention,
}

impl Filter {
    const ALL: [Self; 6] = [
        Self::All,
        Self::Active,
        Self::Cache,
        Self::Seeding,
        Self::Done,
        Self::Attention,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::All => "downloads-filter-all",
            Self::Active => "downloads-filter-active",
            Self::Cache => "downloads-filter-cache",
            Self::Seeding => "downloads-filter-seeding",
            Self::Done => "downloads-filter-done",
            Self::Attention => "downloads-filter-attention",
        }
    }

    fn shows(self, item: &Item) -> bool {
        match self {
            Self::All => true,
            Self::Active => item.group == Group::Active,
            Self::Cache => item.cache,
            Self::Seeding => item.group == Group::Seeding,
            Self::Done => item.group == Group::Done,
            Self::Attention => item.group == Group::Attention,
        }
    }

    /// Whether its segment shows with no row in it.
    const fn always(self) -> bool {
        !matches!(self, Self::Cache | Self::Attention)
    }
}

/// Where a row sits; the list keeps this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    /// Failed, held, or with a link conflict.
    Attention,
    /// On its way.
    Active,
    /// Seeding.
    Seeding,
    /// Done.
    Done,
}

/// What a row says instead of its numbers.
#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    /// It failed.
    Failed(FailureReason),
    /// It waits, for this reason.
    Held(FailureReason),
    /// Its work is linked to another tracker entry, left as it was for
    /// the user to settle.
    Conflict {
        /// The title of the entry the work is linked to, when known.
        current: Option<SharedString>,
        /// The title of the entry the download was picked for, when known.
        picked: Option<SharedString>,
    },
}

impl Note {
    const fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict { .. })
    }
}

/// What a button of a row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    /// Play its next episode, resumed.
    Play,
    /// Keep a cached one: move it into the library.
    Keep,
    /// Pause a download on its way.
    Pause,
    /// Resume a paused one.
    Resume,
    /// Stop seeding now.
    StopSeeding,
    /// Run placement again.
    Retry,
    /// Open the work's folder in the library.
    OpenFolder,
    /// Open the work's page.
    OpenWork,
    /// Keep the work's link as it is.
    KeepLink,
    /// Link the work to the entry the download was picked for.
    LinkPicked,
    /// Link the work to no entry of the tracker.
    Unlink,
    /// Ask to remove it.
    Remove,
}

impl Act {
    const fn label(self) -> &'static str {
        match self {
            Self::Play => "downloads-play",
            Self::Keep => "downloads-keep",
            Self::Pause => "downloads-pause",
            Self::Resume => "downloads-resume",
            Self::StopSeeding => "downloads-stop-seeding",
            Self::Retry => "downloads-retry",
            Self::OpenFolder => "downloads-open-folder",
            Self::OpenWork => "downloads-open-work",
            Self::KeepLink => "downloads-keep-link",
            Self::LinkPicked => "downloads-link-picked",
            Self::Unlink => "downloads-unlink",
            Self::Remove => "downloads-remove",
        }
    }

    const fn selector(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Keep => "keep",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::StopSeeding => "stop-seeding",
            Self::Retry => "retry",
            Self::OpenFolder => "open-folder",
            Self::OpenWork => "open-work",
            Self::KeepLink => "keep-link",
            Self::LinkPicked => "link-picked",
            Self::Unlink => "unlink",
            Self::Remove => "remove",
        }
    }
}

/// A control of the list, for Tab through rows not drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    /// The work title, a link to its page.
    Title(DownloadId),
    /// A button.
    Button(DownloadId, Act),
}

/// One download as the screen shows it, worked out when the rows are
/// read, so that drawing reads nothing else.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "separate facts: placed, cached, streaming, moving"
)]
pub struct Item {
    /// The download.
    pub id: DownloadId,
    /// Its state.
    pub state: DownloadState,
    /// Where it sits.
    pub group: Group,
    /// The work's title.
    pub title: SharedString,
    /// The release's title, on one line.
    pub release: SharedString,
    /// Progress from 0 to 1.
    pub progress: f32,
    /// Bytes of the selected files received.
    pub have: u64,
    /// Bytes of the selected files.
    pub total: u64,
    /// Bytes sent, over its whole life.
    pub uploaded: u64,
    /// The engine's numbers, while it runs.
    pub live: Option<crate::services::downloads::Live>,
    /// What it says instead of its numbers.
    pub note: Option<Note>,
    /// The work's page.
    pub work: Option<Route>,
    /// Whether placement started, so files of it may be in the library
    /// ([`domain::download::Download::library_root`]).
    pub in_library: bool,
    /// Manga or anime.
    pub kind: MediaKind,
    /// Whether it is in the stream cache rather than a download.
    pub cache: bool,
    /// Whether one of its videos plays now, streamed.
    pub streaming: bool,
    /// Whether Keep is moving it into the library.
    pub moving: bool,
    /// Its playable videos; empty for manga.
    pub episodes: Episodes,
}

impl Item {
    fn of(row: &DownloadRow, episodes: Option<&Episodes>, services: &Services) -> Option<Self> {
        let d = &row.download;
        let failure = row.failure();
        let note = match (d.state, &failure, &row.held) {
            (DownloadState::Failed, Some(reason), _) => Some(Note::Failed(reason.clone())),
            (DownloadState::Failed, None, _) => {
                Some(Note::Failed(FailureReason::Engine(String::new())))
            }
            (_, _, Some(reason)) => Some(Note::Held(reason.clone())),
            _ if d.link_conflict => Some(conflict_note(d, services)),
            _ => None,
        };
        let group = match d.state {
            DownloadState::Removed => return None,
            _ if note.is_some() => Group::Attention,
            DownloadState::Seeding => Group::Seeding,
            DownloadState::Done => Group::Done,
            _ => Group::Active,
        };
        let remote = d.target.as_ref().and_then(|t| {
            convert::to_remote_id(&t.remote_id).map(|id| tracker::sync::WorkKey {
                kind: convert::to_remote_kind(d.kind),
                id,
            })
        });
        let title = remote
            .and_then(|key| services.work_title(key))
            .or_else(|| d.work_title.clone())
            .unwrap_or_else(|| d.name.clone());
        let work = d
            .work
            .map(WorkKey::Local)
            .or(remote.map(WorkKey::Remote))
            .map(Route::Work);
        Some(Self {
            id: d.id,
            state: d.state,
            group,
            title: domain::text::single_line(&title).into(),
            release: domain::text::single_line(&d.release_title).into(),
            progress: row.progress(),
            have: row.live.map_or(d.downloaded, |l| l.have_bytes),
            total: d.selected_bytes,
            uploaded: d.uploaded,
            live: row.live,
            note,
            work,
            in_library: d.library_root.is_some(),
            kind: d.kind,
            cache: d.purpose == DownloadPurpose::Cache,
            streaming: services
                .now_playing()
                .and_then(|now| now.episode)
                .is_some_and(
                    |e| matches!(e, Episode::Streamed { download, .. } if download == d.id),
                ),
            moving: row.moving,
            episodes: episodes.cloned().unwrap_or_default(),
        })
    }

    /// Whether the engine holds its files so that they can be streamed:
    /// while it fetches, places or seeds them; a cached one paused or
    /// queued, which playing resumes; and a cached one done seeding,
    /// which keeps its files to be played again.
    fn streams(&self) -> bool {
        match self.state {
            DownloadState::Downloading | DownloadState::Placing | DownloadState::Seeding => true,
            DownloadState::Paused | DownloadState::Queued | DownloadState::Done => self.cache,
            _ => false,
        }
    }

    /// The video Play starts, if it offers Play.
    #[must_use]
    pub fn to_play(&self) -> Option<&EpisodeFile> {
        if self.moving || self.streaming || self.note.is_some() {
            return None;
        }
        self.episodes.next(self.streams())
    }

    /// The buttons it offers, in order.
    #[must_use]
    pub fn acts(&self) -> Vec<Act> {
        let mut acts = Vec::with_capacity(4);
        if self.moving {
            // Every action is refused until it is in place.
            return acts;
        }
        if self.to_play().is_some() {
            acts.push(Act::Play);
        }
        if self.note.as_ref().is_some_and(Note::is_conflict) {
            acts.extend([Act::OpenWork, Act::KeepLink, Act::LinkPicked, Act::Unlink]);
        } else if self.cache {
            // Playing fetches and pauses it; it has no library folder.
            if self.state != DownloadState::Failed {
                acts.push(Act::Keep);
            }
        } else {
            match self.state {
                DownloadState::Metadata
                | DownloadState::Queued
                | DownloadState::Downloading
                | DownloadState::Verifying => acts.push(Act::Pause),
                DownloadState::Paused => acts.push(Act::Resume),
                DownloadState::Placing if matches!(self.note, Some(Note::Held(_))) => {
                    acts.push(Act::Retry);
                }
                DownloadState::Seeding => acts.extend([Act::StopSeeding, Act::OpenFolder]),
                DownloadState::Done => acts.push(Act::OpenFolder),
                _ => {}
            }
        }
        acts.push(Act::Remove);
        acts
    }
}

/// What Play asks the services for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayRequest {
    /// A chapter of the library.
    Chapter {
        /// The chapter.
        chapter: ChapterId,
        /// Its title for the player.
        title: String,
    },
    /// A video of a download, streamed from the engine.
    Stream {
        /// The download.
        download: DownloadId,
        /// The video's index in the torrent.
        file: usize,
        /// Its subtitles and audio.
        companions: Vec<StreamedCompanion>,
        /// Its title for the player.
        title: String,
    },
}

impl PlayRequest {
    /// The episode it plays, as playback names it.
    fn episode(&self) -> Option<Episode> {
        Some(match *self {
            Self::Chapter { chapter, .. } => Episode::Chapter(chapter),
            Self::Stream { download, file, .. } => Episode::Streamed {
                download,
                file: u32::try_from(file).ok()?,
            },
        })
    }

    /// What Play on `item` asks for, with its title as "Work · Episode N".
    fn of(item: &Item, cx: &gpui::App) -> Option<Self> {
        let video = item.to_play()?;
        let title = match video.episodes {
            Some(range) => format!("{} · {}", item.title, coverage_text(range, cx)),
            None => item.title.to_string(),
        };
        Some(match video.chapter {
            Some(chapter) => Self::Chapter { chapter, title },
            None => Self::Stream {
                download: item.id,
                file: usize::try_from(video.file).ok()?,
                companions: video.companions.clone(),
                title,
            },
        })
    }
}

/// "Episode 7", "Episodes 5–12".
fn coverage_text(range: EpisodeRange, cx: &gpui::App) -> SharedString {
    let mut args = FluentArgs::new();
    if range.is_single() {
        args.set("number", range.start().to_string());
        cx.t_args("downloads-episode", &args)
    } else {
        args.set("start", range.start().to_string());
        args.set("end", range.end().to_string());
        cx.t_args("downloads-episodes", &args)
    }
}

/// "08:15", "1:02:03".
fn clock_text(millis: u32) -> String {
    let secs = millis / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// The badges a cached row adds after its state: Cache, then Watched,
/// or where a single episode was left ("Watching · 08:15").
fn cache_tags(item: &Item, cx: &gpui::App) -> Vec<(&'static str, SharedString, Tone)> {
    if !item.cache {
        return Vec::new();
    }
    let mut out = vec![("cache", cx.t("downloads-cache"), Tone::Sub)];
    if item.episodes.watched() {
        out.push(("watched", cx.t("downloads-watched"), Tone::Success));
    } else if let [only] = item.episodes.files.as_slice()
        && let Some(at) = only.progress.and_then(|p| p.position)
    {
        let mut args = FluentArgs::new();
        args.set("time", clock_text(at.position_millis()));
        out.push((
            "watching",
            cx.t_args("downloads-watching", &args),
            Tone::Accent,
        ));
    }
    out
}

/// A badge's colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Sub,
    Success,
    Accent,
}

/// What a row with a link conflict says: the titles of the entry its
/// work is linked to and of the one it was picked for, as far as the
/// lists or pages read this session name them.
fn conflict_note(d: &domain::download::Download, services: &Services) -> Note {
    let title = |key| {
        services
            .work_title(key)
            .map(|t| domain::text::single_line(&t).into())
    };
    let kind = convert::to_remote_kind(d.kind);
    let key = |remote: &domain::tracker::RemoteId| {
        convert::to_remote_id(remote).map(|id| tracker::sync::WorkKey { kind, id })
    };
    let current = d
        .work
        .and_then(|work| services.local().works.iter().find(|w| w.work.id == work))
        .and_then(|w| w.link.as_ref())
        .and_then(|l| key(&l.remote_id))
        .and_then(title);
    let picked = d
        .target
        .as_ref()
        .and_then(|t| key(&t.remote_id))
        .and_then(title)
        .or_else(|| {
            d.work_title
                .as_deref()
                .map(|t| domain::text::single_line(t).into())
        });
    Note::Conflict { current, picked }
}

/// The one line a link conflict says: both titles when they are known.
fn conflict_text(
    current: Option<&SharedString>,
    picked: Option<&SharedString>,
    cx: &gpui::App,
) -> SharedString {
    match (current, picked) {
        (Some(current), Some(picked)) => {
            let mut args = FluentArgs::new();
            args.set("current", current.to_string());
            args.set("picked", picked.to_string());
            cx.t_args("downloads-conflict-titles", &args)
        }
        _ => cx.t("downloads-conflict"),
    }
}

/// The label of a row's state: Moving to library, Streaming, or the
/// download's own.
#[must_use]
pub const fn item_label(item: &Item) -> &'static str {
    if item.moving {
        "downloads-state-moving"
    } else if item.streaming {
        "downloads-state-streaming"
    } else {
        state_label(item.state)
    }
}

/// The state's label.
#[must_use]
pub const fn state_label(state: DownloadState) -> &'static str {
    match state {
        DownloadState::Metadata => "downloads-state-metadata",
        DownloadState::Queued => "downloads-state-queued",
        DownloadState::Downloading => "downloads-state-downloading",
        DownloadState::Verifying => "downloads-state-verifying",
        DownloadState::Placing => "downloads-state-placing",
        DownloadState::Seeding => "downloads-state-seeding",
        DownloadState::Done => "downloads-state-done",
        DownloadState::Paused => "downloads-state-paused",
        DownloadState::Failed => "downloads-state-failed",
        DownloadState::Removed => "downloads-state-removed",
    }
}

/// "12 min left", "3 h left".
fn eta_text(left: Duration, cx: &gpui::App) -> SharedString {
    let minutes = left.as_secs().div_ceil(60).max(1);
    let mut args = FluentArgs::new();
    if minutes < 90 {
        args.set("minutes", minutes);
        cx.t_args("downloads-eta-minutes", &args)
    } else {
        args.set("hours", minutes.div_ceil(60));
        cx.t_args("downloads-eta-hours", &args)
    }
}

/// The numbers a row shows, as short pieces of text.
fn numbers(item: &Item, cx: &gpui::App) -> Vec<SharedString> {
    let mut out = Vec::with_capacity(6);
    let of = |have: u64, total: u64| {
        let mut args = FluentArgs::new();
        args.set("have", size_text(have));
        args.set("total", size_text(total));
        cx.t_args("downloads-of", &args)
    };
    let rate = |id: &str, bytes: u64| {
        let mut args = FluentArgs::new();
        args.set("rate", activity::rate(bytes));
        cx.t_args(id, &args)
    };
    let peers = |n: u32| {
        let mut args = FluentArgs::new();
        args.set("count", n);
        cx.t_args("downloads-peers", &args)
    };
    let moving = matches!(
        item.state,
        DownloadState::Metadata
            | DownloadState::Queued
            | DownloadState::Downloading
            | DownloadState::Verifying
    );
    match item.state {
        DownloadState::Downloading
        | DownloadState::Verifying
        | DownloadState::Paused
        | DownloadState::Metadata
        | DownloadState::Queued => {
            let mut args = FluentArgs::new();
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a percentage from 0 to 100"
            )]
            let percent = (item.progress * 100.0).floor() as u32;
            args.set("percent", percent);
            out.push(cx.t_args("downloads-percent", &args));
            if item.total > 0 {
                out.push(of(item.have, item.total));
            }
            if let Some(live) = item.live.filter(|_| moving) {
                out.push(rate("downloads-down", live.download_rate));
                out.push(rate("downloads-up", live.upload_rate));
                out.push(peers(live.peers));
                if live.download_rate > 0 {
                    let left = item.total.saturating_sub(item.have);
                    let secs = left.div_ceil(live.download_rate);
                    out.push(eta_text(Duration::from_secs(secs), cx));
                }
            }
        }
        DownloadState::Seeding => {
            #[expect(clippy::cast_precision_loss, reason = "a ratio shown to two decimals")]
            let ratio = if item.total == 0 {
                0.0
            } else {
                item.uploaded as f64 / item.total as f64
            };
            let limits = item.live.map(|l| l.seed_limits);
            let mut args = FluentArgs::new();
            args.set("ratio", format!("{ratio:.2}"));
            let waived = item.live.is_some_and(|l| l.ratio_waived);
            match limits.and_then(|l| l.ratio) {
                Some(limit) => {
                    args.set("limit", format!("{:.2}", limit.as_f64()));
                    out.push(cx.t_args("downloads-ratio-limit", &args));
                }
                // Says why there is no limit when the private default took
                // it away (SeedLimits::waives_ratio); a torrent's own
                // limits without a ratio say only the ratio.
                None if waived => out.push(cx.t_args("downloads-ratio-private", &args)),
                None => out.push(cx.t_args("downloads-ratio", &args)),
            }
            if let Some(live) = item.live {
                let hours = |d: Duration| d.as_secs() / 3600;
                let mut args = FluentArgs::new();
                args.set("hours", hours(live.seeding_time));
                match live.seed_limits.time {
                    Some(limit) => {
                        args.set("limit", hours(limit));
                        out.push(cx.t_args("downloads-seeding-time-limit", &args));
                    }
                    None => out.push(cx.t_args("downloads-seeding-time", &args)),
                }
                out.push(rate("downloads-up", live.upload_rate));
                out.push(peers(live.peers));
            }
            out.push(SharedString::from(size_text(item.total)));
        }
        DownloadState::Placing | DownloadState::Done | DownloadState::Failed => {
            out.push(SharedString::from(size_text(item.total)));
        }
        DownloadState::Removed => {}
    }
    out
}

/// What the remove dialog says and sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoveEvent {
    /// Cancelled: nothing changes.
    Cancel,
    /// Remove, with the library copy or not.
    Confirm {
        /// The download.
        id: DownloadId,
        /// Whether its library copy goes too.
        delete_library_copy: bool,
    },
}

/// "Remove this download?", over the screen.
pub struct RemoveDialog {
    id: DownloadId,
    title: SharedString,
    release: SharedString,
    /// Whether files of it may be in the library: only then is there a
    /// library copy to ask about.
    placed: bool,
    /// Whether the engine still holds a copy: not once it is done.
    engine_copy: bool,
    delete: bool,
    trap: FocusHandle,
    check: FocusHandle,
    cancel: FocusHandle,
    confirm: FocusHandle,
}

impl EventEmitter<RemoveEvent> for RemoveDialog {}

impl RemoveDialog {
    fn new(item: &Item, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let trap = cx.focus_handle();
        super::hold_focus(&trap, cx);
        let cancel = cx.focus_handle().tab_stop(true);
        window.focus(&cancel, cx);
        Self {
            id: item.id,
            title: item.title.clone(),
            release: item.release.clone(),
            placed: item.in_library,
            engine_copy: item.state != DownloadState::Done,
            delete: false,
            trap,
            check: cx.focus_handle().tab_stop(true),
            cancel,
            confirm: cx.focus_handle().tab_stop(true),
        }
    }

    /// Whether the library copy goes too, as ticked.
    #[must_use]
    pub fn deletes_library_copy(&self) -> bool {
        self.delete
    }

    /// Whether the dialog asks about the library copy.
    #[must_use]
    pub fn asks_library_copy(&self) -> bool {
        self.placed
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.delete = !self.delete;
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        cx.emit(RemoveEvent::Confirm {
            id: self.id,
            delete_library_copy: self.placed && self.delete,
        });
    }

    /// What goes, in one line, as the download is now.
    fn facts(&self) -> &'static str {
        match (self.engine_copy, self.placed, self.delete) {
            (true, false, _) => "downloads-remove-facts",
            (true, true, false) => "downloads-remove-facts-keep",
            (true, true, true) => "downloads-remove-facts-delete",
            (false, _, false) => "downloads-remove-facts-done-keep",
            (false, _, true) => "downloads-remove-facts-done-delete",
        }
    }

    /// "Also delete the library copy", when there is one.
    fn checkbox(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        self.placed.then(|| {
            let on = self.delete;
            let mark = div()
                .size(px(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .border_1()
                .border_color(if on { c.accent } else { c.border_strong })
                .when(on, |d| d.bg(c.accent))
                .when(on, |d| d.child(icon(Icon::Check, 12.0, c.on_accent)));
            focusable(
                div()
                    .id("downloads-remove-library")
                    .debug_selector(|| "downloads-remove-library".into())
                    .track_focus(&self.check)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .rounded(theme.radii.sm)
                    .cursor_pointer()
                    // Without a role GPUI exposes no node; a checkbox
                    // says whether it is ticked.
                    .role(gpui::Role::CheckBox)
                    .aria_label(cx.t("downloads-remove-library"))
                    .aria_toggled(if on {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                &theme,
            )
            .child(mark)
            .child(
                div()
                    .text_size(theme.text.body)
                    .child(cx.t("downloads-remove-library")),
            )
            .into_any_element()
        })
    }
}

impl Render for RemoveDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let checkbox = self.checkbox(cx);
        let cancel = action_button(
            "downloads-remove-cancel",
            cx.t("downloads-cancel"),
            ButtonKind::Secondary,
            cx,
        )
        .debug_selector(|| "downloads-remove-cancel".into())
        .track_focus(&self.cancel)
        .on_click(cx.listener(|_, _, _, cx| cx.emit(RemoveEvent::Cancel)));
        let confirm = action_button(
            "downloads-remove-confirm",
            cx.t("downloads-remove-confirm"),
            ButtonKind::Primary,
            cx,
        )
        .debug_selector(|| "downloads-remove-confirm".into())
        .track_focus(&self.confirm)
        .on_click(cx.listener(|this, _, _, cx| this.confirm(cx)));
        super::focus_trap(div().id("downloads-remove-dialog"), &self.trap)
            .debug_selector(|| "downloads-remove-dialog".into())
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.emit(RemoveEvent::Cancel);
                    cx.stop_propagation();
                }
            }))
            .w_full()
            .max_w(px(460.0))
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .p(px(22.0))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .occlude()
            .child(
                div()
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .child(cx.t("downloads-remove-title")),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.text.body)
                            .font_weight(theme.weights.semibold)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.text.small)
                            .text_color(c.text_muted)
                            .child(self.release.clone()),
                    ),
            )
            .children(checkbox)
            .child(
                div()
                    .debug_selector(|| "downloads-remove-facts".into())
                    .text_size(theme.text.caption)
                    .line_height(relative(theme.line.base))
                    .text_color(if self.delete { c.error } else { c.text_muted })
                    .child(cx.t(self.facts())),
            )
            .child(
                div()
                    .pt(theme.spacing.xs)
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme.spacing.sm)
                    .child(cancel)
                    .child(confirm),
            )
    }
}

/// One read of the downloads, off the UI thread.
struct Read {
    rows: Vec<DownloadRow>,
    /// The episodes of the anime rows.
    episodes: HashMap<DownloadId, Episodes>,
    engine_failed: bool,
    strays: usize,
}

/// The Downloads screen.
#[expect(
    clippy::struct_excessive_bools,
    reason = "separate facts: read once, engine down, on top, read again, narrow"
)]
pub struct DownloadsView {
    services: Entity<Services>,
    /// The downloads, when a test gives its own.
    control: Option<Arc<dyn DownloadControl>>,
    items: Rc<Vec<Item>>,
    /// The rows the filter shows: indices into `items`.
    shown: Rc<Vec<usize>>,
    loaded: bool,
    engine_failed: bool,
    /// Torrents in the engine that no download names, kept paused.
    strays: usize,
    filter: Filter,
    visible: bool,
    /// A read is running; `again` asks for one more after it.
    loading: Option<Task<()>>,
    again: bool,
    /// The last action that failed, in the user's words.
    error: Option<SharedString>,
    /// Actions running, one per download at most.
    running: HashMap<DownloadId, Task<()>>,
    /// Reads started so far.
    reads: u64,
    /// The services' count of reports that kept the episode playing, as
    /// last seen ([`Services::same_episode_reports`]).
    reports_seen: u64,
    /// Downloads whose action was answered, with the reads started by
    /// then: their rows are stale until a later read is in, so their
    /// buttons wait for it.
    settling: HashMap<DownloadId, u64>,
    list: UniformListScrollHandle,
    smooth: SmoothScrollHandle,
    focus: FocusHandle,
    controls: HashMap<Control, FocusHandle>,
    /// The control focused when the list was last drawn, and its row.
    focused_at: Option<(Control, usize)>,
    /// Whether the buttons sit under the text, as last drawn.
    narrow: bool,
    dialog: Option<Entity<RemoveDialog>>,
    /// Where focus goes back to when the dialog closes.
    opener: Option<FocusHandle>,
    /// Frames drawn, for tests.
    frames: usize,
    /// What Play last asked for.
    played: Option<PlayRequest>,
    /// The download whose episode Play is starting, that episode, and
    /// [`Services::plays`] once it was asked for, until it plays, fails
    /// or another play replaces it: a stream may wait a minute for its
    /// first bytes, and a second start of it meanwhile would load it
    /// twice.
    starting: Option<(DownloadId, Episode, u64)>,
}

impl EventEmitter<Navigate> for DownloadsView {}

impl DownloadsView {
    /// The screen over the services' downloads.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        // Reports before the screen was opened are not its to skip.
        let reports_seen = services.read(cx).same_episode_reports();
        cx.subscribe(&services, |this, services, changed: &Changed, cx| {
            if *changed != Changed::Status {
                return;
            }
            // Where the player is in the same episode shows here only as
            // saved, and comes four times a second while it plays: only a
            // start waiting for its episode reads again for it.
            let reports = services.read(cx).same_episode_reports();
            let moved = std::mem::replace(&mut this.reports_seen, reports) != reports;
            if !moved || this.starting.is_some() {
                this.reload(cx);
            }
        })
        .detach();
        let list = UniformListScrollHandle::new();
        let smooth = SmoothScrollHandle::from_handle(list.0.borrow().base_handle.clone());
        Self {
            services,
            control: None,
            items: Rc::default(),
            shown: Rc::default(),
            loaded: false,
            engine_failed: false,
            strays: 0,
            filter: Filter::All,
            visible: false,
            loading: None,
            again: false,
            error: None,
            running: HashMap::new(),
            reads: 0,
            reports_seen,
            settling: HashMap::new(),
            list,
            smooth,
            focus: cx.focus_handle(),
            controls: HashMap::new(),
            focused_at: None,
            narrow: false,
            dialog: None,
            opener: None,
            frames: 0,
            played: None,
            starting: None,
        }
    }

    /// The screen over `control`'s downloads, for tests.
    #[cfg(test)]
    pub fn with_control(
        services: Entity<Services>,
        control: Arc<dyn DownloadControl>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(services, cx);
        view.control = Some(control);
        view
    }

    fn control(&self, cx: &gpui::App) -> Option<Arc<dyn DownloadControl>> {
        self.control.clone().or_else(|| {
            self.services
                .read(cx)
                .download_service()
                .map(|s| Arc::clone(s) as Arc<dyn DownloadControl>)
        })
    }

    /// Whether the screen is on top: it reads the downloads only then.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let was = self.visible;
        self.visible = visible;
        if visible && !was {
            self.reload(cx);
        }
    }

    /// The downloads as last read.
    #[must_use]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The rows the filter shows.
    #[must_use]
    pub fn shown(&self) -> Vec<&Item> {
        self.shown.iter().map(|&i| &self.items[i]).collect()
    }

    /// The open remove dialog.
    #[must_use]
    pub fn dialog(&self) -> Option<&Entity<RemoveDialog>> {
        self.dialog.as_ref()
    }

    /// The last action's error, if it failed.
    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Frames drawn, for tests.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// What Play last asked the services for.
    #[must_use]
    pub fn played(&self) -> Option<&PlayRequest> {
        self.played.as_ref()
    }

    /// Shows the rows of `filter`.
    pub fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.refilter();
            self.list.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn refilter(&mut self) {
        let filter = self.filter;
        self.shown = Rc::new(
            self.items
                .iter()
                .enumerate()
                .filter(|(_, item)| filter.shows(item))
                .map(|(i, _)| i)
                .collect(),
        );
    }

    /// Reads the downloads again, off the UI thread; while a read runs,
    /// one more follows it.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        if self.loading.is_some() {
            self.again = true;
            return;
        }
        let Some(control) = self.control(cx) else {
            if !self.loaded {
                self.loaded = true;
                cx.notify();
            }
            return;
        };
        self.reads += 1;
        let read_no = self.reads;
        let read = cx.background_spawn(async move {
            let rows = control.rows();
            let episodes = rows
                .iter()
                .filter(|r| r.download.kind == MediaKind::Anime)
                .filter_map(|r| {
                    let id = r.download.id;
                    control
                        .episodes(id)
                        .inspect_err(|e| tracing::debug!("cannot read the episodes of {id}: {e}"))
                        .ok()
                        .map(|e| (id, e))
                })
                .collect();
            Read {
                rows,
                episodes,
                engine_failed: control.engine_failed(),
                strays: control.strays(),
            }
        });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                this.settling.retain(|_, before| *before >= read_no);
                this.take(&read, cx);
                if std::mem::take(&mut this.again) {
                    this.reload(cx);
                }
            });
        }));
    }

    /// Takes rows as read; draws again only if what is shown changed.
    fn take(&mut self, read: &Read, cx: &mut Context<Self>) {
        let services = self.services.read(cx);
        if let Some((_, episode, asked)) = self.starting
            && (services.play_failed().is_some()
                || services.plays() != asked
                || services.now_playing().and_then(|n| n.episode) == Some(episode))
        {
            self.starting = None;
        }
        let mut items: Vec<Item> = read
            .rows
            .iter()
            .filter_map(|r| Item::of(r, read.episodes.get(&r.download.id), services))
            .collect();
        // Stable: the service's order (oldest first) within a group.
        items.sort_by_key(|i| i.group);
        if self.loaded
            && *self.items == items
            && self.engine_failed == read.engine_failed
            && self.strays == read.strays
        {
            return;
        }
        self.items = Rc::new(items);
        self.engine_failed = read.engine_failed;
        self.strays = read.strays;
        self.loaded = true;
        let ids: HashSet<DownloadId> = self.items.iter().map(|i| i.id).collect();
        self.controls.retain(|c, _| match c {
            Control::Title(id) | Control::Button(id, _) => ids.contains(id),
        });
        let filter = self.filter;
        if !filter.always() && !self.items.iter().any(|i| filter.shows(i)) {
            // Its segment went away with its last row.
            self.filter = Filter::All;
        }
        self.refilter();
        cx.notify();
    }

    /// Runs `act` on download `id`: an action of the service off the UI
    /// thread, a page to open, or the remove dialog.
    pub fn act(&mut self, id: DownloadId, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.iter().find(|i| i.id == id).cloned() else {
            return;
        };
        match act {
            Act::OpenWork => {
                if let Some(route) = item.work {
                    cx.emit(Navigate(route));
                }
                return;
            }
            Act::Remove => {
                self.open_remove(&item, window, cx);
                return;
            }
            Act::Play => {
                self.play(&item, cx);
                return;
            }
            _ => {}
        }
        self.run(id, act, false, cx);
    }

    /// Plays `item`'s next episode: the services start it off the UI
    /// thread, and what plays arrives as their news.
    fn play(&mut self, item: &Item, cx: &mut Context<Self>) {
        if self.starting.is_some_and(|(id, ..)| id == item.id) {
            return;
        }
        let Some(request) = PlayRequest::of(item, cx) else {
            return;
        };
        self.played = Some(request.clone());
        let episode = request.episode();
        self.services.update(cx, |services, cx| match request {
            PlayRequest::Chapter { chapter, title } => services.play_chapter(chapter, title, cx),
            PlayRequest::Stream {
                download,
                file,
                companions,
                title,
            } => services.play_stream(download, file, companions, title, None, cx),
        });
        // Refused at once (no player): nothing is starting.
        let services = self.services.read(cx);
        if services.play_failed().is_none() {
            let asked = services.plays();
            self.starting = episode.map(|e| (item.id, e, asked));
        }
    }

    /// Calls the service for `act`, once: a second press while it runs,
    /// or before its row is read again, does nothing.
    fn run(&mut self, id: DownloadId, act: Act, delete: bool, cx: &mut Context<Self>) {
        let Some(control) = self.control(cx) else {
            return;
        };
        if self.running.contains_key(&id) || self.settling.contains_key(&id) {
            return;
        }
        let call = cx.background_spawn(async move {
            match act {
                Act::Pause => control.pause(id).map(|()| None),
                Act::Resume => control.resume(id).map(|()| None),
                Act::StopSeeding => control.stop_seeding(id).map(|()| None),
                Act::Retry => control.retry_placement(id).map(|()| None),
                Act::KeepLink => control.keep_link(id).map(|()| None),
                Act::LinkPicked => control.settle_link(id, LinkChoice::Picked).map(|()| None),
                Act::Unlink => control.settle_link(id, LinkChoice::Unlink).map(|()| None),
                Act::Remove => control.remove(id, delete).map(|()| None),
                Act::Keep => control.promote(id).map(|()| None),
                Act::OpenFolder => control.library_folder(id),
                Act::OpenWork | Act::Play => Ok(None),
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let answer: Result<Option<PathBuf>, _> = call.await;
            let _ = this.update(cx, |this, cx| {
                this.running.remove(&id);
                this.settling.insert(id, this.reads);
                match answer {
                    Ok(folder) => {
                        this.error = None;
                        if let Some(folder) = folder {
                            cx.open_with_system(&folder);
                        }
                    }
                    Err(e) => {
                        tracing::info!("a download action failed: {e}");
                        this.error = Some(e.message(cx.global::<I18n>()).into());
                    }
                }
                cx.notify();
                this.reload(cx);
            });
        });
        self.running.insert(id, task);
    }

    fn open_remove(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.opener = window.focused(cx);
        let dialog = cx.new(|cx| RemoveDialog::new(item, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &RemoveEvent, window, cx| {
                this.dialog = None;
                let opener = this.opener.take();
                match *event {
                    RemoveEvent::Cancel => {
                        // Back to its button, wherever its row went; to
                        // the list if the row went away meanwhile.
                        let back = opener
                            .filter(|h| this.controls.values().any(|c| c == h))
                            .unwrap_or_else(|| this.focus.clone());
                        window.focus(&back, cx);
                    }
                    RemoveEvent::Confirm {
                        id,
                        delete_library_copy,
                    } => {
                        // Its row goes: focus stays on the list.
                        window.focus(&this.focus, cx);
                        this.run(id, Act::Remove, delete_library_copy, cx);
                    }
                }
                cx.notify();
            },
        )
        .detach();
        self.dialog = Some(dialog);
        cx.notify();
    }

    /// The focus handle of `control`.
    fn handle(&mut self, control: Control, cx: &mut gpui::App) -> FocusHandle {
        self.controls
            .entry(control)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn focused(&self, window: &Window) -> Option<Control> {
        self.controls
            .iter()
            .find(|(_, h)| h.is_focused(window))
            .map(|(c, _)| *c)
    }

    /// Every control of the shown rows in Tab order, with its row.
    fn order(&self) -> Vec<(Control, usize)> {
        let mut out = Vec::with_capacity(self.shown.len() * 3);
        for (row, &i) in self.shown.iter().enumerate() {
            let item = &self.items[i];
            if item.work.is_some() {
                out.push((Control::Title(item.id), row));
            }
            out.extend(
                item.acts()
                    .into_iter()
                    .map(|a| (Control::Button(item.id, a), row)),
            );
        }
        out
    }

    /// Tab or Shift+Tab inside the list: the next control, drawn or not,
    /// scrolled into view. Past the ends, focus moves on as elsewhere.
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.order();
        let at = self
            .focused(window)
            .and_then(|f| order.iter().position(|(c, _)| *c == f));
        let next = at.and_then(|i| {
            if forward {
                order.get(i + 1)
            } else {
                i.checked_sub(1).and_then(|j| order.get(j))
            }
        });
        let Some(&(control, row)) = next else {
            cx.propagate();
            return;
        };
        let handle = self.handle(control, cx);
        self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        self.focused_at = Some((control, row));
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Keeps the focused control's row in view when it came by a click
    /// or from outside.
    fn follow(&mut self, window: &Window) {
        let now = self
            .focused(window)
            .and_then(|control| self.order().into_iter().find(|(c, _)| *c == control));
        if let Some((_, row)) = now
            && now != self.focused_at
        {
            self.list.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.focused_at = now;
    }

    fn header(&self, cx: &Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let (down, up) = self
            .items
            .iter()
            .filter_map(|i| i.live)
            .fold((0, 0), |(d, u), l| (d + l.download_rate, u + l.upload_rate));
        let any_live = self.items.iter().any(|i| i.live.is_some());
        let rate = |id: &str, bytes: u64| {
            let mut args = FluentArgs::new();
            args.set("rate", activity::rate(bytes));
            cx.t_args(id, &args)
        };
        div()
            .flex()
            .flex_wrap()
            .items_end()
            .gap_x(theme.spacing.lg)
            .gap_y(theme.spacing.xs)
            .child(super::headline(cx.t("downloads-title"), cx))
            .when(any_live, |d| {
                d.child(
                    div()
                        .debug_selector(|| "downloads-totals".into())
                        .flex()
                        .gap(theme.spacing.md)
                        .pb(px(4.0))
                        .text_size(theme.text.caption)
                        .text_color(c.text_sub)
                        .child(rate("downloads-down", down))
                        .child(rate("downloads-up", up)),
                )
            })
    }

    fn filters(&self, cx: &mut Context<Self>) -> gpui::Div {
        let count = |f: Filter| self.items.iter().filter(|i| f.shows(i)).count();
        let options: Vec<(&'static str, SharedString)> = Filter::ALL
            .iter()
            .filter(|&&f| f.always() || count(f) > 0)
            .map(|&f| {
                let mut args = FluentArgs::new();
                args.set("count", count(f));
                (f.id(), cx.t_args(f.id(), &args))
            })
            .collect();
        let shown: Vec<Filter> = Filter::ALL
            .into_iter()
            .filter(|&f| f.always() || count(f) > 0)
            .collect();
        let selected = shown.iter().position(|&f| f == self.filter).unwrap_or(0);
        let me = cx.entity().downgrade();
        div()
            .flex()
            .child(segmented(&options, selected, cx, move |ix, cx| {
                if let Some(&filter) = shown.get(ix) {
                    let _ = me.update(cx, |this, cx| this.set_filter(filter, cx));
                }
            }))
    }

    fn notes(&self, cx: &Context<Self>) -> Vec<gpui::AnyElement> {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let line = |selector: &'static str, text: SharedString| {
            div()
                .debug_selector(move || selector.into())
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .text_size(theme.text.caption)
                .text_color(c.error)
                .child(icon(Icon::Alert, 16.0, c.error))
                .child(text)
                .into_any_element()
        };
        let mut out = Vec::new();
        if self.engine_failed {
            out.push(line(
                "downloads-engine-failed",
                cx.t("downloads-engine-failed"),
            ));
        }
        if self.strays > 0 {
            let mut args = FluentArgs::new();
            args.set("count", self.strays);
            out.push(line(
                "downloads-strays",
                cx.t_args("downloads-strays", &args),
            ));
        }
        if let Some(e) = &self.error {
            out.push(line("downloads-error", e.clone()));
        }
        out
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a row's text, bar, numbers and buttons"
    )]
    fn row(&mut self, ix: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(item) = self.shown.get(ix).map(|&i| self.items[i].clone()) else {
            return div().into_any_element();
        };
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let id = item.id;
        let raw = id.raw();
        let narrow = self.narrow;
        let me = cx.entity().downgrade();
        let state_color = match item.state {
            _ if item.moving || item.streaming => c.download,
            DownloadState::Downloading | DownloadState::Verifying => c.download,
            DownloadState::Seeding => c.success,
            DownloadState::Failed => c.error,
            DownloadState::Paused => c.text_muted,
            _ => c.text_sub,
        };
        let title_text = div()
            .min_w_0()
            .truncate()
            .text_size(theme.text.body)
            .font_weight(theme.weights.semibold)
            .text_color(c.text)
            .child(match item.episodes.coverage() {
                Some(range) => {
                    SharedString::from(format!("{} · {}", item.title, coverage_text(range, cx)))
                }
                None => item.title.clone(),
            });
        let title = match item.work {
            Some(route) => {
                let handle = self.handle(Control::Title(id), cx);
                focusable(
                    div()
                        .id(("download-title", u64::try_from(raw).unwrap_or_default()))
                        .debug_selector(move || format!("download-title-{raw}"))
                        .track_focus(&handle)
                        .min_w_0()
                        .rounded(theme.radii.sm)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(c.accent))
                        .on_click(move |_, _, cx| {
                            let _ = me.update(cx, |_, cx| cx.emit(Navigate(route)));
                        }),
                    &theme,
                )
                .child(title_text)
                .into_any_element()
            }
            None => title_text.into_any_element(),
        };
        let kind = match item.kind {
            MediaKind::Anime => crate::nav::MediaKind::Anime,
            MediaKind::Manga => crate::nav::MediaKind::Manga,
        };
        let tags: Vec<gpui::AnyElement> = cache_tags(&item, cx)
            .into_iter()
            .map(|(what, text, tone)| {
                let color = match tone {
                    Tone::Sub => c.text_sub,
                    Tone::Success => c.success,
                    Tone::Accent => c.accent,
                };
                div()
                    .debug_selector(move || format!("download-{what}-{raw}"))
                    .flex_none()
                    .child(tag(text, color, cx))
                    .into_any_element()
            })
            .collect();
        let head = div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .overflow_hidden()
            .child(
                div()
                    .debug_selector(move || format!("download-kind-{raw}"))
                    .flex_none()
                    .child(kind_badge(kind, cx)),
            )
            .child(title)
            .child(
                div()
                    .debug_selector(move || format!("download-state-{raw}"))
                    .flex_none()
                    .child(tag(cx.t(item_label(&item)), state_color, cx)),
            )
            .children(tags);
        let release = div()
            .debug_selector(move || format!("download-release-{raw}"))
            .min_w_0()
            .truncate()
            .text_size(theme.text.small)
            .text_color(c.text_muted)
            .child(item.release.clone());
        let bar_color = match item.state {
            DownloadState::Seeding | DownloadState::Done => c.success,
            DownloadState::Paused | DownloadState::Failed => c.text_muted,
            _ => c.download,
        };
        let bar = div()
            .debug_selector(move || format!("download-bar-{raw}"))
            .w_full()
            .h(px(4.0))
            .flex_none()
            .rounded(px(2.0))
            .bg(c.progress_track)
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .w(relative(item.progress.clamp(0.0, 1.0)))
                    .rounded(px(2.0))
                    .bg(bar_color),
            );
        let i18n = cx.global::<I18n>();
        let info = match &item.note {
            Some(Note::Failed(reason)) => div()
                .text_color(c.error)
                .child(SharedString::from(reason.message(i18n))),
            Some(Note::Held(reason)) => div()
                .text_color(c.accent)
                .child(SharedString::from(reason.message(i18n))),
            Some(Note::Conflict { current, picked }) => div()
                .text_color(c.accent)
                .child(conflict_text(current.as_ref(), picked.as_ref(), cx)),
            None => div()
                .flex()
                .gap(theme.spacing.md)
                .text_color(c.text_sub)
                .children(numbers(&item, cx)),
        }
        .debug_selector(move || format!("download-info-{raw}"))
        .min_w_0()
        .truncate()
        .text_size(theme.text.small);
        let text = div()
            .flex_1()
            .min_w_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(head)
            .child(release)
            .child(bar)
            .child(info);
        let mut buttons = Vec::new();
        for act in item.acts() {
            let handle = self.handle(Control::Button(id, act), cx);
            let me = cx.entity().downgrade();
            let selector = format!("download-{}-{raw}", act.selector());
            buttons.push(
                button(
                    SharedString::from(selector.clone()),
                    cx.t(act.label()),
                    false,
                    cx,
                    move |_, window, cx| {
                        let _ = me.update(cx, |this, cx| this.act(id, act, window, cx));
                    },
                )
                .debug_selector(move || selector.clone())
                .track_focus(&handle)
                .into_any_element(),
            );
        }
        let actions = div()
            .debug_selector(move || format!("download-actions-{raw}"))
            .flex()
            .flex_wrap()
            .gap(theme.spacing.sm)
            .when(!narrow, |d| d.flex_none().justify_end())
            .children(buttons);
        div()
            .id(("download-row", u64::try_from(raw).unwrap_or_default()))
            .debug_selector(move || format!("download-row-{raw}"))
            .h(if narrow { ROW_NARROW } else { ROW_WIDE })
            .w_full()
            .px(px(16.0))
            .py(px(10.0))
            .flex()
            .map(|d| {
                if narrow {
                    d.flex_col().gap(theme.spacing.sm)
                } else {
                    d.items_center().gap(theme.spacing.lg)
                }
            })
            .border_b_1()
            .border_color(c.border)
            .overflow_hidden()
            .child(text)
            .child(actions)
            .into_any_element()
    }

    fn page(&mut self, area: Pixels, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let cb = ContentBox::in_window(area, window, &theme);
        let width = cb.width.min(LIST_MAX);
        let cb = ContentBox { width, pad: cb.pad };
        self.narrow = width < NARROW_BELOW;
        self.follow(window);
        let top = div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(self.header(cx))
            .when(self.loaded && !self.items.is_empty(), |d| {
                d.child(self.filters(cx))
            })
            .children(self.notes(cx));
        let count = self.shown.len();
        let body = if !self.loaded {
            div().into_any_element()
        } else if count == 0 {
            layout::page_row(
                cb,
                state_panel(
                    "downloads-empty",
                    Some(Icon::Download),
                    cx.t("downloads-empty"),
                    None,
                    cx,
                ),
            )
            .into_any_element()
        } else {
            let list = uniform_list(
                "download-rows",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|ix| this.row(ix, cx)).collect()
                }),
            )
            .track_scroll(&self.list)
            .size_full();
            let row_h = if self.narrow { ROW_NARROW } else { ROW_WIDE };
            #[expect(clippy::cast_precision_loss, reason = "a height in pixels")]
            let full = row_h * count as f32;
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .justify_center()
                .px(cb.pad)
                .child(
                    div()
                        .id("downloads-list")
                        .debug_selector(|| "downloads-list".into())
                        .w(width)
                        .max_h(full)
                        .h_full()
                        .flex()
                        .flex_col()
                        .rounded(theme.radii.xl)
                        .bg(c.surface)
                        .overflow_hidden()
                        .on_action(cx.listener(|this, _: &FocusNext, window, cx| {
                            this.step(true, window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &FocusPrevious, window, cx| {
                            this.step(false, window, cx);
                        }))
                        .child(scrollbar::scrollbar(
                            "download-rows",
                            self.smooth.handle(),
                            smooth_scroll(&self.smooth, list),
                        )),
                )
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .pt(theme.layout.page_top)
            .pb(theme.spacing.xl)
            .child(layout::page_row(cb, top))
            .child(body)
    }
}

impl Render for DownloadsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        let view = cx.entity();
        let theme = Theme::get(cx).clone();
        let dialog = self.dialog.clone();
        div()
            .id("downloads")
            .debug_selector(|| "downloads".into())
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .child(
                layout::measured(move |size, window, cx| {
                    view.update(cx, |this, cx| this.page(size.width, window, cx))
                })
                .size_full(),
            )
            .when_some(dialog, |d, dialog| {
                d.child(
                    div()
                        .id("downloads-remove-backdrop")
                        .debug_selector(|| "downloads-remove-backdrop".into())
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
}
