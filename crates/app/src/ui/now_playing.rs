// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Now playing bar: what plays in mpv, under the screen.
//!
//! It sits at the bottom of the content column, centred and at most
//! [`MAX_WIDTH`] wide, on the raised surface with the hero shadow the
//! theme keeps for it. It takes its own room in the column rather than
//! floating over the page, so it never covers what a page shows.
//!
//! - Wide: the episode on the left; play or pause and the next episode in
//!   the centre; the audio and subtitle tracks, the small window and Stop
//!   on the right; the seek bar and the times across the bar below.
//! - Narrow (the bar under [`NARROW_BELOW`]): the episode, play or pause
//!   and next on top, the seek bar, then the tracks, the small window and
//!   Stop.
//!
//! It shows while mpv has a file loaded, and goes when the file ends.

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Window,
    div, prelude::FluentBuilder as _, px, relative,
};
use player::ipc::{MediaTime, SeekPrecision, TrackKind, TrackList, TrackSelection};
use player::{Control, SeekTo, Snapshot};

use super::{
    icons::{Icon, icon_button},
    select::{Select, SelectEvent},
    slider::{Phase, Slider, SliderState},
};
use crate::{
    i18n::Translate,
    services::{Services, playback::Episode},
    theme::Theme,
};

/// The widest the bar gets: it never spans a wide window.
pub const MAX_WIDTH: f32 = 1040.0;
/// Below this width the bar stacks its rows.
pub const NARROW_BELOW: f32 = 700.0;
/// The transport's icon buttons, a side.
const BUTTON: f32 = 40.0;

/// The bar. The root view owns one.
pub struct NowPlayingBar {
    services: Entity<Services>,
    seek: SliderState,
    audio: Entity<Select>,
    subtitles: Entity<Select>,
    /// The tracks each select lists, by option: what a pick selects.
    audio_ids: Vec<TrackSelection>,
    subtitle_ids: Vec<TrackSelection>,
    small_window: bool,
    /// The width of the content column it sits in, as the root last
    /// laid it out.
    column: Pixels,
    _subscriptions: Vec<Subscription>,
}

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
        });
        let subscriptions = vec![
            cx.observe(&services, |this, _, cx| {
                this.refresh_tracks(cx);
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
            column: px(MAX_WIDTH),
            _subscriptions: subscriptions,
        }
    }

    /// The content column is `width` wide: the bar is that, less its
    /// margins, up to [`MAX_WIDTH`].
    pub fn set_column(&mut self, width: Pixels) {
        self.column = width;
    }

    /// Whether the bar shows: mpv has a file loaded.
    #[must_use]
    pub fn shown(&self, cx: &App) -> bool {
        self.services
            .read(cx)
            .now_playing()
            .is_some_and(|n| n.episode.is_some() && n.snapshot.loaded)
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
    fn bar(
        &self,
        snapshot: &Snapshot,
        next: bool,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let narrow = width < px(NARROW_BELOW);
        let title: SharedString = snapshot.title.clone().unwrap_or_default().into();
        let info = div().flex_1().min_w_0().flex().flex_col().child(
            div()
                .debug_selector(|| "now-playing-title".into())
                .text_size(theme.text.body)
                .font_weight(theme.weights.semibold)
                .text_color(c.text)
                .line_height(relative(theme.line.control))
                .truncate()
                .child(title),
        );
        let paused = snapshot.paused;
        let play = icon_button(
            "now-playing-play",
            if paused { Icon::Play } else { Icon::Pause },
            if paused {
                cx.t("now-playing-play")
            } else {
                cx.t("now-playing-pause")
            },
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-play".into())
        .on_click(cx.listener(|this, _, _, cx| this.send(Control::TogglePause, cx)));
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
        let small = self.small_window;
        let small_window = icon_button(
            "now-playing-small",
            Icon::Mini,
            cx.t("now-playing-small-window"),
            BUTTON,
            cx,
        )
        .debug_selector(|| "now-playing-small".into())
        .when(small, |b| b.text_color(c.accent))
        .on_click(cx.listener(|this, _, _, cx| {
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
        let tools = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.sm)
            .when(!self.audio_ids.is_empty(), |d| d.child(self.audio.clone()))
            .when(self.subtitle_ids.len() > 1, |d| {
                d.child(self.subtitles.clone())
            })
            .child(small_window)
            .child(stop);
        let seek = self.seek_row(snapshot, cx);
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
                    .child(div().flex_1().flex().justify_end().child(tools)),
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

    /// The times either side of the seek bar.
    fn seek_row(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let duration = snapshot.duration.map(secs_of);
        let max = duration.unwrap_or(0);
        let at = snapshot.position.map_or(0, secs_of).min(max);
        let shown = self.seek.shown(&[at])[0];
        let time = |text: String, id: &'static str| {
            div()
                .debug_selector(move || id.into())
                .flex_none()
                .text_size(theme.text.small)
                .text_color(c.text_sub)
                .child(text)
        };
        let services = self.services.clone();
        let slider = Slider {
            id: "now-playing-seek".into(),
            names: &["thumb"],
            max: max.max(1),
            values: vec![at],
            big_step: 30,
            enabled: duration.is_some() && !snapshot.seeking,
            on: true,
            keyboard: true,
            state: self.seek.clone(),
            on_slide: std::rc::Rc::new(move |_, value, phase, _, cx| {
                if phase == Phase::Commit
                    && let Some(to) = MediaTime::from_secs(f64::from(value))
                {
                    services.read(cx).player_control(Control::Seek {
                        to: SeekTo::Absolute(to),
                        // As hr-seek says: keyframes while a stream is
                        // still coming.
                        precision: SeekPrecision::Default,
                    });
                }
            }),
        };
        div()
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .child(time(clock(shown), "now-playing-at"))
            .child(div().flex_1().min_w_0().child(slider.render(cx)))
            .child(time(
                duration.map_or_else(|| "--:--".to_owned(), clock),
                "now-playing-duration",
            ))
    }

    fn play_next(&self, cx: &mut Context<Self>) {
        self.services.update(cx, |s, cx| s.play_next(cx));
    }
}

impl Render for NowPlayingBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = self.services.read(cx).now_playing().cloned();
        let Some(now) = now.filter(|n| n.episode.is_some() && n.snapshot.loaded) else {
            return div().into_any_element();
        };
        let theme = Theme::get(cx).clone();
        let next = matches!(now.episode, Some(Episode::Chapter(_))) && now.next.is_some();
        let width = (self.column - theme.spacing.lg * 2.0).min(px(MAX_WIDTH));
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(theme.spacing.lg)
            .pb(theme.spacing.lg)
            .child(self.bar(&now.snapshot, next, width, cx))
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
