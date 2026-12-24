// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Now playing bar: what plays in mpv, under the screen.
//!
//! It sits at the bottom of the content column, centred and at most
//! [`MAX_WIDTH`] wide, on the raised surface with the hero shadow the
//! theme keeps for it. It takes its own room in the column rather than
//! floating over the page, so it never covers what a page shows.
//! While video plays in the window it floats over the video's foot
//! instead ([`NowPlayingBar::set_overlay`]), and the root fades it out
//! when the video plays undisturbed (`video_controls`).
//!
//! - Wide: the episode on the left; play or pause and the next episode in
//!   the centre; the audio and subtitle tracks, the volume, Stop, the
//!   small window and, over the video, fullscreen on the right; the seek
//!   bar and the times across the bar below.
//! - Narrow (the bar under [`NARROW_BELOW`]): the episode, play or pause
//!   and next on top, the seek bar, then the tracks and the rest.
//!
//! A seek keeps the thumb at its target until mpv gets there
//! ([`seek::PendingSeek`]), and the volume slider keeps the value set
//! until mpv reports it, so neither jumps back for a moment.
//!
//! A stream picked from a release list says which release it is, on a
//! pick line under the title ("[Example Subs] · 1080p · Sub EN · 12
//! seeders"), from the moment it loads. Change opens the release list of
//! the episode shown, by hand, whatever started it, when its work and
//! episode are known ([`change`]); the release chosen there replaces it.
//!
//! When Play or Keep fails it says why in a word, with Dismiss, and
//! Change when it was a stream Change knows.
//!
//! It shows while mpv has a file loaded, and goes when the file ends.

use domain::episode::EpisodeNumber;
use gpui::{
    AnimationExt as _, App, AppContext as _, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use player::ipc::{MediaTime, SeekPrecision, TrackKind, TrackList, TrackSelection};
use player::{Control, LoadId, SeekTo, Snapshot};
use std::sync::Arc;
use std::time::{Duration, Instant};
use torrent::{StreamPhase, StreamStatus, streaming::READY_AHEAD};

use super::{
    icons::{Icon, icon_button},
    select::{Select, SelectEvent},
    slider::{Phase, Slider, SliderState},
};
use crate::{
    i18n::Translate,
    services::{
        PlayerState, Services,
        downloads::DownloadError,
        playback::{Loading, NextSource, NowPlaying, PlaybackError, Release},
    },
    theme::Theme,
};

/// The widest the bar gets: it never spans a wide window.
pub const MAX_WIDTH: f32 = 1040.0;
/// Least room the title keeps beside the tools, wide.
const TITLE_MIN: f32 = 160.0;
/// Widest a track menu gets in the bar.
const TRACK_MAX: f32 = 220.0;
/// Below this width the bar stacks its rows.
pub const NARROW_BELOW: f32 = 700.0;
/// The transport's icon buttons, a side.
const BUTTON: f32 = 40.0;
/// How long Start over is offered after an automatic resume.
const START_OVER_FOR: Duration = Duration::from_secs(10);
/// How often a running countdown redraws.
const TICK: Duration = Duration::from_millis(250);

pub mod change;
pub mod next;
pub mod seek;

use change::Target;
use next::{NEXT_IN, NextPick, PlayButton};
use seek::PendingSeek;

use super::video_controls::{MAX_VOLUME, step_volume};

/// The volume slider's width.
const VOLUME_WIDTH: f32 = 88.0;

/// What the bar asks of the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NowPlayingEvent {
    /// Change: open the release list of the episode shown, to play
    /// another release in its place.
    Change(Target),
    /// Change while one-click Play picks: show its list instead.
    ChooseInstead,
    /// Cancel while one-click Play picks: stop picking.
    CancelFind,
    /// Fullscreen, over the video: the window fullscreen with only the
    /// video, or back.
    ToggleFullscreen,
    /// The mini player's button, while video plays in the window: to the
    /// box, or back to the full view.
    MiniPlayer,
    /// The next episode is wanted now, and it is one-click Play's to
    /// pick: what it picked ahead plays, else it picks now.
    PlayNext,
    /// The next-episode card showed for an episode one-click Play picks:
    /// ask it ahead, holding what it picks.
    LookAhead,
    /// Find episodes for the next episode, by hand: one-click Play found
    /// no release it is sure of.
    FindNext,
    /// The card went without playing: drop what was asked ahead.
    DropAhead,
}

/// One-click Play picking a release, as the root tells the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The work's title, as its page shows it.
    pub title: String,
    /// The episode wanted, when known.
    pub episode: Option<EpisodeNumber>,
}

/// The bar. The root view owns one.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent states of one bar, each set from its own place"
)]
pub struct NowPlayingBar {
    services: Entity<Services>,
    seek: SliderState,
    audio: Entity<Select>,
    subtitles: Entity<Select>,
    /// The tracks each select lists, by option: what a pick selects.
    audio_ids: Vec<TrackSelection>,
    subtitle_ids: Vec<TrackSelection>,
    small_window: bool,
    /// While video plays in the window, whether it is in the mini player;
    /// `None` while it plays in mpv's window, which has the small window.
    mini: Option<bool>,
    /// The width of the content column it sits in, as the root last
    /// laid it out.
    column: Pixels,
    /// The load last seen: a new one starts the bar's own state again.
    seen_load: Option<LoadId>,
    /// Until when Start over is offered, after an automatic resume.
    start_over_until: Option<Instant>,
    /// When the next episode starts, while the countdown at the end runs.
    next_at: Option<Instant>,
    /// The countdown was cancelled, or ran, for this load.
    next_done: bool,
    /// The next-episode card shows.
    card: bool,
    /// One-click Play was asked ahead for this card.
    asked_ahead: bool,
    /// Where one-click Play stands for the next episode, as the root
    /// says; `None` when it cannot pick one (no list for it).
    next_pick: Option<NextPick>,
    /// When the countdown last ticked: it waits while paused.
    ticked_at: Option<Instant>,
    /// The question at the end of a cached episode was answered.
    keep_answered: bool,
    /// Redraws the countdowns while one runs.
    ticker: Option<Task<()>>,
    /// What the root can open the release list of: Change shows while
    /// one of them plays, loads or failed.
    change: Vec<Target>,
    /// One-click Play picking a release, while it does.
    finding: Option<Finding>,
    /// The last play failure dismissed: the next one shows again.
    dismissed_play: Option<Arc<PlaybackError>>,
    /// The last Keep failure dismissed.
    dismissed_keep: Option<Arc<DownloadError>>,
    /// A seek sent and not yet reported done: the thumb stays there.
    pending_seek: Option<PendingSeek>,
    /// Looks again when the pending seek would let go unprompted.
    seek_timer: Option<Task<()>>,
    /// The volume slider.
    volume: SliderState,
    /// The volume last set here, until mpv reports it.
    volume_set: Option<u8>,
    /// Mute as last set here, until mpv reports it.
    muted_set: Option<bool>,
    /// The bar floats over the video in the window.
    overlay: bool,
    /// The window is fullscreen for the video.
    fullscreen: bool,
    /// The pointer is over the bar.
    hovered: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NowPlayingEvent> for NowPlayingBar {}

impl NowPlayingBar {
    /// The bar over what `services` reports.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        let audio = cx.new(|cx| {
            Select::new(
                "now-playing-audio",
                Vec::new(),
                None,
                cx.t("now-playing-audio"),
                cx,
            )
            .compact()
            .over_video()
        });
        let subtitles = cx.new(|cx| {
            Select::new(
                "now-playing-subtitles",
                Vec::new(),
                None,
                cx.t("now-playing-subtitles"),
                cx,
            )
            .compact()
            .over_video()
        });
        let subscriptions = vec![
            cx.observe(&services, |this, _, cx| {
                this.refresh_tracks(cx);
                this.follow_load(cx);
                this.follow_controls(cx);
                cx.notify();
            }),
            cx.subscribe(&audio, |this, _, event: &SelectEvent, cx| {
                let SelectEvent::Picked(ix) = event;
                if let Some(&track) = this.audio_ids.get(*ix) {
                    this.send(Control::AudioTrack(track), cx);
                }
            }),
            cx.subscribe(&subtitles, |this, _, event: &SelectEvent, cx| {
                let SelectEvent::Picked(ix) = event;
                if let Some(&track) = this.subtitle_ids.get(*ix) {
                    this.send(Control::SubtitleTrack(track), cx);
                }
            }),
        ];
        Self {
            services,
            seek: SliderState::new(),
            audio,
            subtitles,
            audio_ids: Vec::new(),
            subtitle_ids: Vec::new(),
            small_window: false,
            mini: None,
            column: px(MAX_WIDTH),
            seen_load: None,
            start_over_until: None,
            next_at: None,
            next_done: false,
            card: false,
            asked_ahead: false,
            next_pick: None,
            ticked_at: None,
            keep_answered: false,
            ticker: None,
            change: Vec::new(),
            finding: None,
            dismissed_play: None,
            dismissed_keep: None,
            pending_seek: None,
            seek_timer: None,
            volume: SliderState::new(),
            volume_set: None,
            muted_set: None,
            overlay: false,
            fullscreen: false,
            hovered: false,
            _subscriptions: subscriptions,
        }
    }

    /// Starts or ends Start over and the next-episode countdown as what
    /// plays changes.
    fn follow_load(&mut self, cx: &mut Context<Self>) {
        let now = self.services.read(cx).now_playing().cloned();
        let at = cx.background_executor().now();
        let playing = now.filter(|n| n.episode.is_some() && n.snapshot.loaded);
        let load = playing.as_ref().and_then(|n| n.snapshot.load);
        if load != self.seen_load {
            self.seen_load = load;
            self.pending_seek = None;
            self.volume_set = None;
            self.muted_set = None;
            // Each file starts at the volume last set.
            if let Some(n) = &playing
                && let Some(saved) = crate::prefs::Prefs::settings(cx).player.volume
                && (n.snapshot.volume - f64::from(saved)).abs() > 0.5
            {
                self.send(Control::Volume(f64::from(saved)), cx);
            }
            self.start_over_until = playing
                .as_ref()
                .filter(|n| n.resumed)
                .map(|_| at + START_OVER_FOR);
            self.next_at = None;
            self.next_done = false;
            self.keep_answered = false;
            self.end_card(cx);
        }
        let next = playing
            .as_ref()
            .and_then(|n| n.next.as_ref())
            .filter(|next| next::offered(next, self.next_pick));
        let due = next.is_some() && playing.as_ref().is_some_and(|n| next::due(&n.snapshot));
        if !due {
            // Seeking back out of the credits ends the card, and a later
            // arrival shows it again.
            self.next_done = false;
            self.end_card(cx);
        } else if !self.next_done {
            let find = next.is_some_and(|n| matches!(n.source, NextSource::Find));
            if !self.card {
                self.card = true;
                if find && self.next_pick == Some(NextPick::Unasked) {
                    self.asked_ahead = true;
                    cx.emit(NowPlayingEvent::LookAhead);
                }
            }
            let auto = playing.as_ref().is_some_and(|n| n.auto_next);
            let unsure = find && self.next_pick == Some(NextPick::Unsure);
            if !auto || unsure {
                self.next_at = None;
            } else if self.next_at.is_none() {
                self.next_at = Some(at + NEXT_IN);
                self.ticked_at = Some(at);
            }
        }
        self.tick(cx);
    }

    /// The card goes, without playing: what was asked ahead is dropped.
    fn end_card(&mut self, cx: &mut Context<Self>) {
        self.card = false;
        self.next_at = None;
        if std::mem::take(&mut self.asked_ahead) {
            cx.emit(NowPlayingEvent::DropAhead);
        }
    }

    /// Where one-click Play stands for the next episode, as the root
    /// knows it; `None` when it cannot pick one.
    pub fn set_next_pick(&mut self, pick: Option<NextPick>, cx: &mut Context<Self>) {
        if self.next_pick != pick {
            self.next_pick = pick;
            self.follow_load(cx);
        }
    }

    /// Whether the next-episode card shows.
    #[must_use]
    pub fn card_shown(&self) -> bool {
        self.card
    }

    /// Redraws while a countdown runs; at its end, plays the next
    /// episode.
    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.ticker.is_some() || (self.start_over_until.is_none() && self.next_at.is_none()) {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let more = this.update(cx, |bar, cx| {
                    let at = cx.background_executor().now();
                    if bar.start_over_until.is_some_and(|until| at >= until) {
                        bar.start_over_until = None;
                    }
                    // Paused before the end, the countdown waits.
                    let waits = bar
                        .services
                        .read(cx)
                        .now_playing()
                        .is_some_and(|n| n.snapshot.paused && !n.snapshot.eof);
                    if let (Some(when), Some(last)) = (bar.next_at, bar.ticked_at)
                        && waits
                    {
                        bar.next_at = Some(when + at.saturating_duration_since(last));
                    }
                    bar.ticked_at = Some(at);
                    if bar.next_at.is_some_and(|when| at >= when) {
                        bar.next_at = None;
                        bar.next_done = true;
                        bar.card = false;
                        bar.play_next(cx);
                    }
                    cx.notify();
                    let more = bar.start_over_until.is_some() || bar.next_at.is_some();
                    if !more {
                        bar.ticker = None;
                    }
                    more
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// The seconds left on the countdown to the next episode, while it
    /// runs.
    #[must_use]
    pub fn next_in(&self, cx: &App) -> Option<u64> {
        self.next_at.map(|when| Self::left(when, cx))
    }

    /// The seconds left to Start over, while it is offered.
    #[must_use]
    pub fn start_over_in(&self, cx: &App) -> Option<u64> {
        self.start_over_until.map(|until| Self::left(until, cx))
    }

    /// Whole seconds left until `until`, rounded up.
    fn left(until: Instant, cx: &App) -> u64 {
        let left = until.saturating_duration_since(cx.background_executor().now());
        left.as_millis()
            .div_ceil(1000)
            .try_into()
            .unwrap_or(u64::MAX)
    }

    /// The content column is `width` wide: the bar is that, less its
    /// margins, up to [`MAX_WIDTH`].
    pub fn set_column(&mut self, width: Pixels) {
        self.column = width;
    }

    /// Video plays in the window, in the mini player or not; or `None`.
    pub fn set_mini(&mut self, mini: Option<bool>) {
        self.mini = mini;
    }

    /// The root can open the release list of each of `targets`.
    pub fn set_change(&mut self, targets: Vec<Target>) {
        self.change = targets;
    }

    /// One-click Play is picking a release, or no longer.
    pub fn set_finding(&mut self, finding: Option<Finding>) {
        self.finding = finding;
    }

    /// Whether the bar floats over video in the window, and whether the
    /// window is fullscreen for it.
    pub fn set_overlay(&mut self, overlay: bool, fullscreen: bool) {
        self.overlay = overlay;
        self.fullscreen = fullscreen;
        if !overlay {
            self.hovered = false;
        }
    }

    /// Whether something on the bar keeps it shown over the video: the
    /// pointer on it, a menu open, a slider held.
    #[must_use]
    pub fn pinned(&self, cx: &App) -> bool {
        self.hovered
            || self.card
            || self.audio.read(cx).is_open()
            || self.subtitles.read(cx).is_open()
            || self.seek.dragging().is_some()
            || self.volume.dragging().is_some()
    }

    /// What plays, while a file is loaded.
    fn loaded(&self, cx: &App) -> Option<Snapshot> {
        self.services
            .read(cx)
            .now_playing()
            .map(|n| &n.snapshot)
            .filter(|s| s.loaded)
            .cloned()
    }

    /// Play or pause.
    pub fn toggle_play(&self, cx: &App) {
        if self.loaded(cx).is_some() {
            self.send(Control::TogglePause, cx);
        }
    }

    /// Seeks `by` seconds from where the thumb is: from a seek still on
    /// its way, its target, so that keys pressed in a row add up.
    pub fn seek_by(&mut self, by: f64, cx: &mut Context<Self>) {
        let Some(snapshot) = self.loaded(cx) else {
            return;
        };
        let from = self
            .pending_seek
            .map(|p| p.target())
            .or_else(|| snapshot.position.map(MediaTime::as_secs))
            .unwrap_or(0.0);
        let mut to = (from + by).max(0.0);
        if let Some(duration) = snapshot.duration {
            to = to.min(duration.as_secs());
        }
        self.seek_to(to, cx);
    }

    /// Seeks to `secs`, and keeps the thumb there until mpv gets there.
    pub fn seek_to(&mut self, secs: f64, cx: &mut Context<Self>) {
        let Some(to) = MediaTime::from_secs(secs) else {
            return;
        };
        self.pending_seek = Some(PendingSeek::new(secs, cx.background_executor().now()));
        self.send(
            Control::Seek {
                to: SeekTo::Absolute(to),
                // As hr-seek says: keyframes while a stream is still
                // coming.
                precision: SeekPrecision::Default,
            },
            cx,
        );
        self.watch_seek(cx);
        cx.notify();
    }

    /// Where the seek bar's thumb is, seconds, by `snapshot`: a seek on
    /// its way shows where it goes, not where mpv still is.
    #[must_use]
    pub fn thumb_at(&self, snapshot: &Snapshot) -> Option<f64> {
        self.pending_seek
            .map(|p| p.target())
            .or_else(|| snapshot.position.map(MediaTime::as_secs))
    }

    /// Where the seek bar's thumb shows a seek on its way, seconds.
    #[must_use]
    pub fn seek_target(&self) -> Option<f64> {
        self.pending_seek.map(|p| p.target())
    }

    /// Looks again when the pending seek would let go with no report.
    fn watch_seek(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_seek else {
            self.seek_timer = None;
            return;
        };
        let wait = pending
            .deadline()
            .saturating_duration_since(cx.background_executor().now());
        self.seek_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |bar, cx| {
                bar.follow_controls(cx);
                cx.notify();
            });
        }));
    }

    /// Ends a pending seek, and a volume set here, once mpv reports
    /// them.
    fn follow_controls(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.services.read(cx).now_playing().map(|n| {
            (
                n.snapshot.position.map(MediaTime::as_secs),
                n.snapshot.seeking,
                n.snapshot.volume,
                n.snapshot.muted,
            )
        });
        let (position, seeking, volume, muted) = snapshot.unwrap_or((None, false, 0.0, false));
        if let Some(pending) = &mut self.pending_seek {
            let now = cx.background_executor().now();
            if pending.report(position, seeking, now) {
                self.watch_seek(cx);
            } else {
                self.pending_seek = None;
                self.seek_timer = None;
            }
        }
        if self
            .volume_set
            .is_some_and(|v| (volume - f64::from(v)).abs() < 0.5)
        {
            self.volume_set = None;
        }
        if self.muted_set == Some(muted) {
            self.muted_set = None;
        }
    }

    /// The volume as the slider shows it: the one set here, until mpv
    /// reports it.
    #[must_use]
    pub fn volume_shown(&self, cx: &App) -> u8 {
        self.volume_set.unwrap_or_else(|| {
            let volume = self
                .services
                .read(cx)
                .now_playing()
                .map_or(100.0, |n| n.snapshot.volume);
            step_volume(volume, 0)
        })
    }

    /// Whether the sound is muted, as the bar shows it.
    #[must_use]
    pub fn muted_shown(&self, cx: &App) -> bool {
        self.muted_set.unwrap_or_else(|| {
            self.services
                .read(cx)
                .now_playing()
                .is_some_and(|n| n.snapshot.muted)
        })
    }

    /// The volume `steps` volume steps up, or down when negative; saved.
    pub fn volume_by(&mut self, steps: i32, cx: &mut Context<Self>) {
        if self.loaded(cx).is_none() {
            return;
        }
        let to = step_volume(f64::from(self.volume_shown(cx)), steps);
        self.set_volume(to, true, cx);
    }

    /// The volume to `to`, saved for the next files when `keep`. A
    /// volume set unmutes.
    fn set_volume(&mut self, to: u8, keep: bool, cx: &mut Context<Self>) {
        let to = to.min(MAX_VOLUME);
        self.volume_set = Some(to);
        self.send(Control::Volume(f64::from(to)), cx);
        if to > 0 && self.muted_shown(cx) {
            self.muted_set = Some(false);
            self.send(Control::Mute(false), cx);
        }
        if keep {
            crate::prefs::Prefs::record(cx, |s| s.player.volume = Some(to));
        }
        cx.notify();
    }

    /// Mutes or unmutes.
    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if self.loaded(cx).is_none() {
            return;
        }
        let muted = !self.muted_shown(cx);
        self.muted_set = Some(muted);
        self.send(Control::Mute(muted), cx);
        cx.notify();
    }

    /// Change, while `target` plays, loads or failed and the root can
    /// open its release list.
    fn change_button(
        &self,
        target: Option<Target>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let target = target.filter(|t| self.change.contains(t))?;
        Some(
            super::ghost_button(
                "now-playing-change",
                cx.t("now-playing-change"),
                cx,
                cx.listener(move |_, _, _, cx| cx.emit(NowPlayingEvent::Change(target))),
            )
            .into_any_element(),
        )
    }

    /// The next-episode card ([`next`]): the episode, the countdown while
    /// it runs, Cancel and Play now; with no release one-click Play is
    /// sure of, Cancel and Find episodes.
    fn next_card(&self, now: &NowPlaying, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let next_episode = now.next.as_ref().filter(|_| self.card)?;
        let unsure = matches!(next_episode.source, NextSource::Find)
            && self.next_pick == Some(NextPick::Unsure);
        let cancel = super::ghost_button(
            "now-playing-next-cancel",
            cx.t("now-playing-cancel"),
            cx,
            cx.listener(|this, _, _, cx| {
                this.next_done = true;
                this.end_card(cx);
                cx.notify();
            }),
        )
        .into_any_element();
        let go = if unsure {
            super::primary_button(
                "now-playing-next-find",
                cx.t("find-ep-title"),
                cx,
                cx.listener(|this, _, _, cx| {
                    this.next_done = true;
                    this.card = false;
                    this.asked_ahead = false;
                    cx.emit(NowPlayingEvent::FindNext);
                    cx.notify();
                }),
            )
            .into_any_element()
        } else {
            super::primary_button(
                "now-playing-next-now",
                cx.t("now-playing-play-now"),
                cx,
                cx.listener(|this, _, _, cx| this.play_next(cx)),
            )
            .into_any_element()
        };
        let line = if unsure {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set(
                "number",
                next_episode
                    .number
                    .map_or_else(String::new, |n| n.to_string()),
            );
            cx.t_args("now-playing-next-no-release", &args)
        } else {
            next::label(next_episode, cx)
        };
        let card = next::Card {
            line,
            left: self.next_at.map(|when| Self::left(when, cx)),
            unsure,
        };
        Some(next::card(card, vec![cancel, go], cx))
    }

    /// Whether the end of `now` asks to keep it: a cached episode at its
    /// end, with "Ask when it ends" chosen, not answered yet.
    fn asks_keep(&self, now: &NowPlaying) -> bool {
        now.keeps == crate::settings::PlayKeeps::Ask
            && now.cached
            && now.snapshot.eof
            && !self.keep_answered
    }

    /// "Keep this episode?" with Keep and No.
    fn ask_keep(cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let no = super::ghost_button(
            "now-playing-keep-no",
            cx.t("now-playing-keep-no"),
            cx,
            cx.listener(|this, _, _, cx| {
                this.keep_answered = true;
                cx.notify();
            }),
        );
        let keep = super::primary_button(
            "now-playing-keep-yes",
            cx.t("now-playing-keep"),
            cx,
            cx.listener(|this, _, _, cx| {
                this.keep_answered = true;
                this.services.read(cx).keep_playing(cx);
                cx.notify();
            }),
        );
        div()
            .debug_selector(|| "now-playing".into())
            .w_full()
            .max_w(px(MAX_WIDTH))
            .p(theme.spacing.md)
            .rounded(theme.radii.xl)
            .bg(c.surface_raised)
            .shadow(theme.shadows.hero.clone())
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.md)
            .child(
                div()
                    .debug_selector(|| "now-playing-keep-ask".into())
                    .flex_1()
                    .min_w_0()
                    .text_size(theme.text.body)
                    .font_weight(theme.weights.semibold)
                    .text_color(c.text)
                    .truncate()
                    .child(cx.t("now-playing-keep-ask")),
            )
            .child(div().flex().gap(theme.spacing.sm).child(no).child(keep))
    }

    /// A stream on its way to mpv: its title, its pick line, where the
    /// wait stands, Change and Cancel.
    fn loading(&self, loading: &Loading, cx: &mut Context<Self>) -> gpui::Div {
        let change = self.change_button(Some(Target::stream(loading.download)), cx);
        let pick = loading.release.as_ref().and_then(|r| pick_line(r, cx));
        let cancel = super::ghost_button(
            "now-playing-cancel",
            cx.t("now-playing-cancel"),
            cx,
            cx.listener(|this, _, _, cx| this.services.read(cx).cancel_loading()),
        )
        .into_any_element();
        let phase = phase_row(phase_words(loading.status.as_ref(), cx), cx);
        status_bar(
            spinner(cx),
            loading.title.clone().into(),
            pick,
            Some(phase),
            change.into_iter().chain([cancel]).collect(),
            cx,
        )
    }

    /// What failed and was not dismissed: Play, then Keep. A cancel is
    /// no failure, and a Play with no player opens its own dialog.
    fn problem(&self, cx: &App) -> Option<Problem> {
        let s = self.services.read(cx);
        let ready = matches!(s.player_state(), PlayerState::Ready { .. });
        let play = s.play_failure().filter(|(e, _)| {
            ready
                && !e.is_cancel()
                && !self
                    .dismissed_play
                    .as_ref()
                    .is_some_and(|d| Arc::ptr_eq(d, e))
        });
        if let Some((error, asked)) = play {
            return Some(Problem::Play {
                error: Arc::clone(error),
                title: asked.and_then(|a| a.title.clone()),
                stream: asked.and_then(|a| a.stream),
            });
        }
        let keep = s.keep_failed().filter(|e| {
            !self
                .dismissed_keep
                .as_ref()
                .is_some_and(|d| Arc::ptr_eq(d, e))
        })?;
        let title = s
            .now_playing()
            .and_then(|n| n.snapshot.title.clone())
            .filter(|t| !t.trim().is_empty());
        Some(Problem::Keep {
            error: Arc::clone(keep),
            title,
        })
    }

    /// What failed, in a word: the episode's title, why, Change for a
    /// stream from a release list, and Dismiss.
    fn failed(&self, problem: &Problem, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (words, title, stream) = match problem {
            Problem::Play {
                error,
                title,
                stream,
            } => (play_error_words(error, cx), title.clone(), *stream),
            Problem::Keep { error, title } => (keep_error_words(error, cx), title.clone(), None),
        };
        let change = self.change_button(stream.map(Target::stream), cx);
        let dismissed = problem.clone();
        let dismiss = icon_button(
            "now-playing-dismiss",
            Icon::Close,
            cx.t("now-playing-dismiss"),
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-dismiss".into())
        .on_click(cx.listener(move |this, _, _, cx| {
            match &dismissed {
                Problem::Play { error, .. } => this.dismissed_play = Some(Arc::clone(error)),
                Problem::Keep { error, .. } => this.dismissed_keep = Some(Arc::clone(error)),
            }
            cx.notify();
        }))
        .into_any_element();
        let error = div()
            .debug_selector(|| "now-playing-error".into())
            .text_size(theme.text.small)
            .text_color(c.error)
            .truncate()
            .child(words.clone());
        let lead = super::icons::icon(Icon::Alert, 22.0, c.error).into_any_element();
        match title {
            Some(title) => status_bar(
                lead,
                title.into(),
                None,
                Some(error),
                change.into_iter().chain([dismiss]).collect(),
                cx,
            ),
            None => status_bar(
                lead,
                words,
                None,
                None,
                change.into_iter().chain([dismiss]).collect(),
                cx,
            ),
        }
    }

    /// One-click Play picking a release: the work, "Finding a release
    /// for Episode 5", Change (the list instead) and Cancel.
    fn finding(finding: &Finding, cx: &mut Context<Self>) -> gpui::Div {
        let words = finding_words(finding.episode, cx);
        let change = super::ghost_button(
            "now-playing-change",
            cx.t("now-playing-change"),
            cx,
            cx.listener(|_, _, _, cx| cx.emit(NowPlayingEvent::ChooseInstead)),
        )
        .into_any_element();
        let cancel = super::ghost_button(
            "now-playing-cancel",
            cx.t("now-playing-cancel"),
            cx,
            cx.listener(|_, _, _, cx| cx.emit(NowPlayingEvent::CancelFind)),
        )
        .into_any_element();
        status_bar(
            spinner(cx),
            finding.title.clone().into(),
            None,
            Some(phase_row(words, cx)),
            vec![change, cancel],
            cx,
        )
    }

    fn send(&self, control: Control, cx: &App) {
        self.services.read(cx).player_control(control);
    }

    /// Fills the track selects from the tracks the player lists.
    fn refresh_tracks(&mut self, cx: &mut Context<Self>) {
        let Some(tracks) = self
            .services
            .read(cx)
            .now_playing()
            .map(|n| n.snapshot.tracks.clone())
        else {
            return;
        };
        let audio = track_options(&tracks, TrackKind::Audio, None, cx);
        let off = cx.t("now-playing-subtitles-off");
        let subtitles = track_options(&tracks, TrackKind::Sub, Some(off), cx);
        if audio.ids != self.audio_ids {
            self.audio_ids = audio.ids;
            self.audio
                .update(cx, |s, cx| s.set_options(audio.labels, cx));
        }
        self.audio
            .update(cx, |s, cx| s.set_selected(audio.selected, cx));
        if subtitles.ids != self.subtitle_ids {
            self.subtitle_ids = subtitles.ids;
            self.subtitles
                .update(cx, |s, cx| s.set_options(subtitles.labels, cx));
        }
        self.subtitles
            .update(cx, |s, cx| s.set_selected(subtitles.selected, cx));
    }

    #[allow(clippy::too_many_lines)] // The parts of one bar, in both layouts.
    fn bar(&self, now: &NowPlaying, width: Pixels, cx: &mut Context<Self>) -> gpui::Div {
        let snapshot = &now.snapshot;
        let stream = now.stream.as_ref();
        let next = now
            .next
            .as_ref()
            .is_some_and(|n| next::offered(n, self.next_pick));
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let narrow = width < px(NARROW_BELOW);
        let title: SharedString = snapshot.title.clone().unwrap_or_default().into();
        let pick = now.release.as_ref().and_then(|r| pick_line(r, cx));
        let info = div()
            .flex_1()
            .min_w(px(TITLE_MIN))
            .flex()
            .flex_col()
            .child(
                div()
                    .debug_selector(|| "now-playing-title".into())
                    .text_size(theme.text.body)
                    .font_weight(theme.weights.semibold)
                    .text_color(c.text)
                    .line_height(relative(theme.line.control))
                    .truncate()
                    .child(title),
            )
            .children(pick.map(|p| pick_row(p, cx)));
        let change = self.change_button(now.episode.map(Target::of), cx);
        let button = next::play_button(snapshot);
        let play = icon_button(
            "now-playing-play",
            match button {
                PlayButton::Play => Icon::Play,
                PlayButton::Pause | PlayButton::Buffering => Icon::Pause,
            },
            match button {
                PlayButton::Play => cx.t("now-playing-play"),
                PlayButton::Pause => cx.t("now-playing-pause"),
                PlayButton::Buffering => cx.t("now-playing-buffering"),
            },
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-play".into())
        .on_click(cx.listener(|this, _, _, cx| this.send(Control::TogglePause, cx)));
        // The wait for data: a spinner in place of the icon, over the
        // button, which still pauses.
        let buffering = button == PlayButton::Buffering;
        let play = div()
            .debug_selector(move || {
                match button {
                    PlayButton::Play => "now-playing-shows-play",
                    PlayButton::Pause => "now-playing-shows-pause",
                    PlayButton::Buffering => "now-playing-shows-buffering",
                }
                .into()
            })
            .relative()
            .flex_none()
            .size(px(BUTTON))
            .child(play.when(buffering, |b| b.opacity(0.0)))
            .when(buffering, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(spinner(cx)),
                )
            });
        let next_button = next.then(|| {
            icon_button(
                "now-playing-next",
                Icon::Next,
                cx.t("now-playing-next"),
                BUTTON,
                cx,
            )
            .debug_selector(|| "now-playing-next".into())
            .on_click(cx.listener(|this, _, _, cx| this.play_next(cx)))
        });
        let transport = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.xs)
            .child(play)
            .children(next_button);
        let small = self.mini.unwrap_or(self.small_window);
        let small_window = icon_button(
            "now-playing-small",
            Icon::Mini,
            cx.t(if self.mini.is_some() {
                "mini-player"
            } else {
                "now-playing-small-window"
            }),
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-small".into())
        .when(small, |b| b.text_color(c.accent))
        .on_click(cx.listener(|this, _, _, cx| {
            if this.mini.is_some() {
                cx.emit(NowPlayingEvent::MiniPlayer);
                return;
            }
            this.small_window = !this.small_window;
            this.send(Control::SmallWindow(this.small_window), cx);
            cx.notify();
        }));
        let stop = icon_button(
            "now-playing-stop",
            Icon::Stop,
            cx.t("now-playing-stop"),
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-stop".into())
        .on_click(cx.listener(|this, _, _, cx| this.services.read(cx).stop_playing()));
        let start_over = self.start_over_until.map(|until| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("seconds", Self::left(until, cx));
            super::ghost_button(
                "now-playing-start-over",
                cx.t_args("now-playing-start-over", &args),
                cx,
                cx.listener(|this, _, _, cx| {
                    this.start_over_until = None;
                    this.send(
                        Control::Seek {
                            to: SeekTo::Absolute(MediaTime::ZERO),
                            precision: SeekPrecision::Default,
                        },
                        cx,
                    );
                    cx.notify();
                }),
            )
        });
        let keep = now.cached.then(|| {
            super::ghost_button(
                "now-playing-keep",
                cx.t("now-playing-keep"),
                cx,
                cx.listener(|this, _, _, cx| this.services.read(cx).keep_playing(cx)),
            )
        });
        let tools = div()
            .flex()
            // The tools wrap within the room they have, narrow or wide,
            // rather than spill over the title.
            .w_full()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap(theme.spacing.sm)
            .children(start_over)
            .children(change)
            .children(keep)
            // A track menu takes at most TRACK_MAX and cuts its label:
            // track titles can be long.
            .when(!self.audio_ids.is_empty(), |d| {
                d.child(
                    div()
                        .max_w(px(TRACK_MAX))
                        .min_w_0()
                        .child(self.audio.clone()),
                )
            })
            .when(self.subtitle_ids.len() > 1, |d| {
                d.child(
                    div()
                        .max_w(px(TRACK_MAX))
                        .min_w_0()
                        .child(self.subtitles.clone()),
                )
            })
            .child(self.volume_control(cx))
            .child(stop)
            // The small window, then fullscreen at the very end.
            .child(small_window)
            .children(self.fullscreen_button(cx));
        let seek = self.seek_row(snapshot, stream, cx);
        let body = div().flex().flex_col().gap(theme.spacing.sm);
        let body = if narrow {
            body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(info)
                    .child(transport),
            )
            .child(seek)
            .child(div().flex().justify_end().child(tools))
        } else {
            body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.lg)
                    .child(info)
                    .child(transport)
                    // As wide as the tools want, less when the title
                    // needs its least: then they wrap.
                    .child(div().min_w_0().flex().justify_end().child(tools)),
            )
            .child(seek)
        };
        div()
            .debug_selector(|| "now-playing".into())
            .w_full()
            .max_w(px(MAX_WIDTH))
            .p(theme.spacing.md)
            .rounded(theme.radii.xl)
            .bg(c.surface_raised)
            .shadow(theme.shadows.hero.clone())
            .child(body)
    }

    /// Mute, and the volume's slider.
    fn volume_control(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let muted = self.muted_shown(cx);
        let volume = self.volume_shown(cx);
        let silent = muted || volume == 0;
        let mute = icon_button(
            "now-playing-mute",
            if silent { Icon::Muted } else { Icon::Volume },
            if muted {
                cx.t("now-playing-unmute")
            } else {
                cx.t("now-playing-mute")
            },
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-mute".into())
        .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx)));
        let bar = cx.entity().downgrade();
        let slider = Slider {
            id: "now-playing-volume".into(),
            names: &["thumb"],
            max: u32::from(MAX_VOLUME),
            values: vec![u32::from(volume)],
            big_step: 10,
            enabled: true,
            on: !muted,
            keyboard: true,
            label: Some(cx.t("now-playing-volume")),
            state: self.volume.clone(),
            on_slide: std::rc::Rc::new(move |_, value, phase, _, cx| {
                // Heard while it moves, saved when let go.
                let to = u8::try_from(value).unwrap_or(MAX_VOLUME);
                let _ = bar.update(cx, |b, cx| b.set_volume(to, phase != Phase::Live, cx));
            }),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.xs)
            .child(mute)
            .child(div().w(px(VOLUME_WIDTH)).child(slider.render(cx)))
    }

    /// Fullscreen, while video plays in the window: over the video, or
    /// with it in the mini player's box, which expands first.
    fn fullscreen_button(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        (self.overlay || self.mini == Some(true)).then(|| {
            let full = self.fullscreen;
            icon_button(
                "now-playing-fullscreen",
                if full { Icon::Minimize } else { Icon::Maximize },
                if full {
                    cx.t("now-playing-leave-fullscreen")
                } else {
                    cx.t("now-playing-fullscreen")
                },
                BUTTON,
                cx,
            )
            .debug_selector(|| "now-playing-fullscreen".into())
            .on_click(cx.listener(|_, _, _, cx| cx.emit(NowPlayingEvent::ToggleFullscreen)))
        })
    }

    /// The times either side of the seek bar.
    fn seek_row(
        &self,
        snapshot: &Snapshot,
        stream: Option<&StreamStatus>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let duration = snapshot.duration.map(secs_of);
        let max = duration.unwrap_or(0);
        let at = self
            .thumb_at(snapshot)
            .and_then(MediaTime::from_secs)
            .map_or(0, secs_of)
            .min(max);
        let shown = self.seek.shown(&[at])[0];
        let time = |text: String, id: &'static str| {
            div()
                .debug_selector(move || id.into())
                .flex_none()
                .text_size(theme.text.small)
                .text_color(c.text_sub)
                .child(text)
        };
        let bar = cx.entity().downgrade();
        let slider = Slider {
            id: "now-playing-seek".into(),
            names: &["thumb"],
            max: max.max(1),
            values: vec![at],
            big_step: 30,
            // Not turned off while mpv seeks: the thumb would dim and
            // brighten again at each seek, and a seek after a seek is
            // fine.
            enabled: duration.is_some(),
            on: true,
            keyboard: true,
            label: Some(cx.t("now-playing-seek")),
            state: self.seek.clone(),
            // A drag only moves the thumb; the release seeks.
            on_slide: std::rc::Rc::new(move |_, value, phase, _, cx| {
                if phase == Phase::Commit {
                    let _ = bar.update(cx, |b, cx| b.seek_to(f64::from(value), cx));
                }
            }),
        };
        div()
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .child(time(clock(shown), "now-playing-at"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(slider.render(cx))
                    .when_some(
                        stream.filter(|s| s.phase != StreamPhase::Complete),
                        |d, s| d.child(downloaded_strip(s, cx)),
                    ),
            )
            .child(time(
                duration.map_or_else(|| "--:--".to_owned(), clock),
                "now-playing-duration",
            ))
    }

    /// Plays the next episode now: the countdown's end, Play now, Next
    /// and Shift+N. One-click Play's pick is the root's to play.
    pub fn play_next(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self
            .services
            .read(cx)
            .now_playing()
            .and_then(|n| n.next.clone())
            .filter(|n| next::offered(n, self.next_pick))
        else {
            return;
        };
        self.next_done = true;
        self.card = false;
        self.next_at = None;
        if matches!(next.source, NextSource::Find) {
            self.asked_ahead = false;
            cx.emit(NowPlayingEvent::PlayNext);
        } else {
            self.services.update(cx, |s, cx| s.play_next(cx));
        }
        cx.notify();
    }
}

impl Render for NowPlayingBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = self.services.read(cx).now_playing().cloned();
        let theme = Theme::get(cx).clone();
        let width = (self.column - theme.spacing.lg * 2.0).min(px(MAX_WIDTH));
        let finding = self.finding.clone();
        let problem = self.problem(cx);
        let bar = match (finding, problem, now) {
            // What one-click Play picks comes next: it shows over all;
            // then what failed, until dismissed.
            (Some(finding), _, _) => Self::finding(&finding, cx),
            (None, Some(problem), _) => self.failed(&problem, cx),
            // A stream on its way shows over what still plays: the
            // release chosen replaces it once it loads.
            (
                None,
                None,
                Some(NowPlaying {
                    loading: Some(loading),
                    ..
                }),
            ) => self.loading(&loading, cx),
            (None, None, Some(now)) if now.episode.is_some() && now.snapshot.loaded => {
                let card = self.next_card(&now, cx);
                let bar = if self.asks_keep(&now) {
                    Self::ask_keep(cx)
                } else {
                    self.bar(&now, width, cx)
                };
                match card {
                    // The card over the bar, centred: neither stretches.
                    Some(card) => div()
                        .w_full()
                        .max_w(px(MAX_WIDTH))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(theme.spacing.sm)
                        .child(card)
                        .child(bar),
                    None => bar,
                }
            }
            _ => return div().into_any_element(),
        };
        // Over the video, the bar takes the pointer from the video under
        // it, and says when the pointer is on it: it stays shown then.
        let bar = bar.id("now-playing-surface").when(self.overlay, |b| {
            b.occlude()
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if this.hovered != *hovered {
                        this.hovered = *hovered;
                        cx.notify();
                    }
                }))
        });
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(theme.spacing.lg)
            .pb(theme.spacing.lg)
            .child(bar)
            .into_any_element()
    }
}

/// The file's downloaded ranges, as a strip under the seek bar: what
/// can be played without waiting.
fn downloaded_strip(stream: &StreamStatus, cx: &App) -> gpui::Div {
    let c = Theme::get(cx).colors;
    #[allow(clippy::cast_precision_loss)] // A fraction to draw.
    let fraction = |at: u64| (at as f32 / stream.len.max(1) as f32).clamp(0.0, 1.0);
    div()
        .debug_selector(|| "now-playing-downloaded".into())
        .relative()
        .w_full()
        .h(px(3.0))
        .rounded_full()
        .bg(c.surface_low)
        .children(downloaded_spans(stream).into_iter().map(|(left, width)| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(fraction(left)))
                .w(relative(fraction(width)))
                .rounded_full()
                .bg(c.download)
        }))
}

/// The most downloaded spans drawn.
const MAX_SPANS: usize = 200;

/// The downloaded ranges as (start, length), at most [`MAX_SPANS`]:
/// ranges closer than a thousandth of the file are drawn joined.
fn downloaded_spans(stream: &StreamStatus) -> Vec<(u64, u64)> {
    let gap = stream.len / 1000;
    let mut out: Vec<(u64, u64)> = Vec::new();
    for r in &stream.downloaded {
        let end = r.end.min(stream.len);
        if r.start >= end {
            continue;
        }
        match out.last_mut() {
            Some((start, len)) if r.start <= *start + *len + gap => {
                *len = (end - *start).max(*len);
            }
            _ => {
                if out.len() == MAX_SPANS {
                    break;
                }
                out.push((r.start, end - r.start));
            }
        }
    }
    out
}

/// The pick line of `release`: "[Example Subs] · 1080p · Sub EN · 12
/// seeders", with what its name and feed say; `None` when they say
/// nothing.
fn pick_line(release: &Release, cx: &App) -> Option<SharedString> {
    use crate::feeds::find::anime::Tag;
    let mut parts: Vec<SharedString> = Vec::new();
    parts.extend(release.group.as_ref().map(|g| format!("[{g}]").into()));
    parts.extend(
        release
            .resolution
            .map(|r| super::find_episodes::tag_text(Tag::Resolution(r), cx)),
    );
    parts.extend(
        release
            .subtitles
            .map(|l| super::find_episodes::tag_text(Tag::Subtitles(l), cx)),
    );
    parts.extend(release.seeders.map(|n| {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", n);
        cx.t_args("find-seeders", &args)
    }));
    (!parts.is_empty()).then(|| parts.join(" · ").into())
}

/// A bar that waits or tells: `lead` (a spinner, a tag), the title,
/// the pick line, `line` under them, and `buttons` on the right.
fn status_bar(
    lead: gpui::AnyElement,
    title: SharedString,
    pick: Option<SharedString>,
    line: Option<gpui::Div>,
    buttons: Vec<gpui::AnyElement>,
    cx: &App,
) -> gpui::Div {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    div()
        .debug_selector(|| "now-playing".into())
        .w_full()
        .max_w(px(MAX_WIDTH))
        .p(theme.spacing.md)
        .rounded(theme.radii.xl)
        .bg(c.surface_raised)
        .shadow(theme.shadows.hero.clone())
        .flex()
        .items_center()
        .gap(theme.spacing.md)
        .child(lead)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .debug_selector(|| "now-playing-title".into())
                        .text_size(theme.text.body)
                        .font_weight(theme.weights.semibold)
                        .text_color(c.text)
                        .truncate()
                        .child(title),
                )
                .children(pick.map(|p| pick_row(p, cx)))
                .children(line),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .gap(theme.spacing.sm)
                .children(buttons),
        )
}

/// What failed, as the bar shows it.
#[derive(Debug, Clone)]
enum Problem {
    /// Play failed: of the episode titled `title`, from download
    /// `stream` if it was one.
    Play {
        error: Arc<PlaybackError>,
        title: Option<String>,
        stream: Option<domain::ids::DownloadId>,
    },
    /// Keep failed, of the episode titled `title`.
    Keep {
        error: Arc<DownloadError>,
        title: Option<String>,
    },
}

/// Why Play failed, in words: never the error's own text.
fn play_error_words(error: &PlaybackError, cx: &App) -> SharedString {
    use torrent::EngineError;
    cx.t(match error {
        PlaybackError::NotFound => "now-playing-failed-not-found",
        PlaybackError::NotPlayable
        | PlaybackError::Stream(DownloadError::Engine(EngineError::NotPlayable)) => {
            "now-playing-failed-not-playable"
        }
        PlaybackError::Player => "now-playing-failed-player",
        PlaybackError::Store => "now-playing-failed-store",
        PlaybackError::Stream(DownloadError::Engine(
            EngineError::StreamTimeout | EngineError::MetadataTimeout,
        )) => "now-playing-failed-slow",
        PlaybackError::Stream(
            DownloadError::NoSpace { .. } | DownloadError::Engine(EngineError::NoSpace { .. }),
        ) => "now-playing-failed-no-space",
        PlaybackError::Stream(_) | PlaybackError::Replaced => "now-playing-failed-stream",
    })
}

/// Why Keep failed, in words.
fn keep_error_words(error: &DownloadError, cx: &App) -> SharedString {
    cx.t(match error {
        DownloadError::NoSpace { .. }
        | DownloadError::Engine(torrent::EngineError::NoSpace { .. }) => {
            "now-playing-failed-no-space"
        }
        _ => "now-playing-keep-failed",
    })
}

/// What one-click Play does while it picks: "Finding a release for
/// Episode 5".
fn finding_words(episode: Option<EpisodeNumber>, cx: &App) -> SharedString {
    match episode {
        Some(n) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("number", n.to_string());
            cx.t_args("now-playing-finding", &args)
        }
        None => cx.t("now-playing-finding-any"),
    }
}

/// Where a wait stands, under the title.
fn phase_row(words: SharedString, cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    div()
        .debug_selector(|| "now-playing-phase".into())
        .text_size(theme.text.small)
        .text_color(theme.colors.text_sub)
        .truncate()
        .child(words)
}

/// The pick line as drawn: muted, on one line.
fn pick_row(line: SharedString, cx: &App) -> gpui::Div {
    let theme = Theme::get(cx);
    div()
        .debug_selector(|| "now-playing-pick".into())
        .text_size(theme.text.small)
        .text_color(theme.colors.text_sub)
        .truncate()
        .child(line)
}

/// Where a stream's wait stands, as the loading line says it.
fn phase_words(status: Option<&StreamStatus>, cx: &App) -> SharedString {
    let Some(status) = status else {
        return cx.t("now-playing-phase-starting");
    };
    match status.phase {
        StreamPhase::Metadata => cx.t("now-playing-phase-metadata"),
        StreamPhase::Checking => cx.t("now-playing-phase-checking"),
        StreamPhase::Paused => cx.t("now-playing-phase-paused"),
        StreamPhase::Connecting => cx.t("now-playing-phase-connecting"),
        // The wait ends on these: the failure shows as the play's.
        StreamPhase::Failed(_) | StreamPhase::Closed => cx.t("now-playing-phase-starting"),
        StreamPhase::Buffering | StreamPhase::Ready | StreamPhase::Complete => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("peers", status.peers);
            args.set("buffered", mib(status.ahead.min(READY_AHEAD), 1));
            args.set("needed", mib(READY_AHEAD, 0));
            cx.t_args("now-playing-phase-buffering", &args)
        }
    }
}

/// `bytes` in MiB with `places` decimals.
fn mib(bytes: u64, places: usize) -> String {
    #[allow(clippy::cast_precision_loss)] // A size to read.
    let mib = bytes as f64 / 1_048_576.0;
    format!("{mib:.places$}")
}

/// A turning ring while a stream loads; still under reduced motion.
fn spinner(cx: &App) -> gpui::AnyElement {
    let ring = super::icons::icon(Icon::Loading, 22.0, Theme::get(cx).colors.accent);
    if cx.reduce_motion() {
        ring.into_any_element()
    } else {
        ring.with_animation(
            "now-playing-spinner",
            gpui::Animation::new(std::time::Duration::from_millis(1000)).repeat(),
            |svg, t| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(t))),
        )
        .into_any_element()
    }
}

/// The options of a track select: their labels, what each selects, and
/// the one playing.
struct TrackOptions {
    labels: Vec<SharedString>,
    ids: Vec<TrackSelection>,
    selected: Option<usize>,
}

/// The tracks of `kind` as options, after `off` when it is given (for
/// subtitles, which can be turned off).
fn track_options(
    tracks: &TrackList,
    kind: TrackKind,
    off: Option<SharedString>,
    cx: &App,
) -> TrackOptions {
    let mut out = TrackOptions {
        labels: Vec::new(),
        ids: Vec::new(),
        selected: None,
    };
    if let Some(off) = off {
        out.labels.push(off);
        out.ids.push(TrackSelection::Off);
        out.selected = Some(0);
    }
    for t in tracks.of_kind(kind) {
        if t.selected {
            out.selected = Some(out.labels.len());
        }
        out.labels.push(track_label(
            t.lang.as_deref(),
            t.title.as_deref(),
            t.id.get(),
            cx,
        ));
        out.ids.push(TrackSelection::Id(t.id));
    }
    out
}

/// A track as the menus name it: its language and title, else its number.
fn track_label(lang: Option<&str>, title: Option<&str>, id: u16, cx: &App) -> SharedString {
    match (lang, title) {
        (Some(l), Some(t)) => format!("{} · {t}", l.to_uppercase()).into(),
        (Some(l), None) => l.to_uppercase().into(),
        (None, Some(t)) => t.to_owned().into(),
        (None, None) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("number", id);
            cx.t_args("now-playing-track", &args)
        }
    }
}

/// Whole seconds of `t`, rounded down.
fn secs_of(t: MediaTime) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // At most 48 h, never negative.
    let secs = t.as_secs().max(0.0).floor() as u32;
    secs
}

/// `secs` as a clock: `m:ss`, or `h:mm:ss` from an hour on.
fn clock(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests;
