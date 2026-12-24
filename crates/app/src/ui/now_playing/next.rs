// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The next episode, as the Now playing bar offers it (ADR 0038).
//!
//! - **When.** At the end of an episode, or in its last [`CREDITS`] once
//!   past half of it, a card over the bar names the next episode, with a
//!   countdown of [`NEXT_IN`] that plays it, Cancel and Play now. Without
//!   "Play the next episode" (Settings → Player) the card has no
//!   countdown. Seeking back out of the credits takes the card away; a
//!   later arrival shows it again. While paused before the end the
//!   countdown waits.
//! - **What.** The services say where the next episode plays from
//!   ([`NextSource`]): a library file, a stream already in the cache, or
//!   a release one-click Play picks. For the last, the root asks
//!   one-click Play ahead when the card shows and tells the bar how that
//!   stands ([`NextPick`]): with no release it is sure of, the card says
//!   so and offers Find episodes instead of a countdown.
//! - **The button.** Next in the bar, and Shift+N over the video, play
//!   it at once whenever there is one.
//!
//! Only [`due`] and [`play_button`] decide; they are pure.

use std::time::Duration;

use gpui::{
    App, Context, InteractiveElement as _, ParentElement as _, SharedString, Styled as _, div, px,
};
use player::Snapshot;

use crate::i18n::Translate as _;
use crate::services::playback::{NextEpisode, NextSource};
use crate::theme::Theme;

/// The end of an episode where its credits are taken to run.
pub const CREDITS: Duration = Duration::from_secs(90);
/// How long the countdown on the card runs.
pub const NEXT_IN: Duration = Duration::from_secs(10);
/// The widest the card gets.
pub const CARD_MAX: f32 = 520.0;

/// Where one-click Play, asked ahead for the next episode, stands: the
/// root tells the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextPick {
    /// Not asked yet, or never (the user always chooses).
    Unasked,
    /// The search is under way.
    Looking,
    /// A release is picked.
    Sure,
    /// No release it is sure of: Find episodes instead.
    Unsure,
}

/// Whether the card is due for `snapshot`: at the end, or in the last
/// [`CREDITS`] once past half of the episode.
#[must_use]
pub fn due(snapshot: &Snapshot) -> bool {
    if !snapshot.loaded {
        return false;
    }
    if snapshot.eof {
        return true;
    }
    match (snapshot.position, snapshot.duration) {
        (Some(at), Some(of)) => {
            let (at, of) = (at.as_secs(), of.as_secs());
            of > 0.0 && at >= of / 2.0 && of - at <= CREDITS.as_secs_f64()
        }
        _ => false,
    }
}

/// What the play button shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayButton {
    /// mpv is paused: the button plays.
    Play,
    /// mpv plays: the button pauses.
    Pause,
    /// mpv is not paused but waits for data (`paused-for-cache`, or a
    /// seek not done: a seek past what a stream has received waits with
    /// only `seeking` set): a spinner; the button still pauses.
    Buffering,
}

/// The play button for `snapshot`: mpv's own `pause`, and its wait for
/// data or for a seek when not paused. A seek in a local file shows the
/// spinner only as long as it takes.
#[must_use]
pub fn play_button(snapshot: &Snapshot) -> PlayButton {
    if snapshot.paused {
        PlayButton::Play
    } else if snapshot.buffering || snapshot.seeking {
        PlayButton::Buffering
    } else {
        PlayButton::Pause
    }
}

/// Whether `next` can be offered: a file or a cached stream always,
/// one-click Play's pick only when the root found a list for it.
#[must_use]
pub fn offered(next: &NextEpisode, pick: Option<NextPick>) -> bool {
    !matches!(next.source, NextSource::Find) || pick.is_some()
}

/// The card's line: "Episode 5 · Title", "Episode 5", or "Next episode".
#[must_use]
pub fn label(next: &NextEpisode, cx: &App) -> SharedString {
    match (next.number, next.title.as_deref()) {
        (Some(n), Some(title)) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("number", n.to_string());
            args.set("title", title.to_owned());
            cx.t_args("now-playing-episode-titled", &args)
        }
        (Some(n), None) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("number", n.to_string());
            cx.t_args("now-playing-episode", &args)
        }
        (None, _) => cx.t("now-playing-next"),
    }
}

/// What the card holds besides its buttons.
pub struct Card {
    /// The episode's line.
    pub line: SharedString,
    /// Seconds left on the countdown, while it runs.
    pub left: Option<u64>,
    /// One-click Play found no release it is sure of.
    pub unsure: bool,
}

/// The card: "Next episode" over the episode's line, the countdown's
/// seconds, and `buttons`. Centred, at most [`CARD_MAX`] wide.
pub fn card<V: 'static>(
    card: Card,
    buttons: Vec<gpui::AnyElement>,
    cx: &mut Context<V>,
) -> gpui::Div {
    let theme = Theme::get(cx).clone();
    let c = theme.colors;
    let lead = card.left.map(|left| {
        div()
            .debug_selector(|| "now-playing-next-left".into())
            .flex_none()
            .size(px(40.0))
            .rounded_full()
            .border_2()
            .border_color(c.accent)
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme.text.body)
            .font_weight(theme.weights.semibold)
            .text_color(c.text)
            .child(left.to_string())
    });
    div()
        .debug_selector(|| "now-playing-next-card".into())
        .w_full()
        .max_w(px(CARD_MAX))
        .p(theme.spacing.md)
        .rounded(theme.radii.xl)
        .bg(c.surface_raised)
        .shadow(theme.shadows.hero.clone())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme.spacing.md)
        .children(lead)
        .child(
            div()
                .flex_1()
                .min_w(px(140.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(if card.unsure { c.text_sub } else { c.accent })
                        .truncate()
                        .child(cx.t("now-playing-next")),
                )
                .child(
                    div()
                        .debug_selector(|| "now-playing-next-title".into())
                        .text_size(theme.text.body)
                        .font_weight(theme.weights.semibold)
                        .text_color(c.text)
                        .truncate()
                        .child(card.line),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .ml_auto()
                .gap(theme.spacing.sm)
                .children(buttons),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use player::ipc::MediaTime;

    fn at(position: f64, duration: f64) -> Snapshot {
        let mut s = Snapshot::default();
        s.loaded = true;
        s.position = MediaTime::from_secs(position);
        s.duration = MediaTime::from_secs(duration);
        s
    }

    #[test]
    fn the_card_is_due_in_the_credits_and_at_the_end() {
        assert!(!due(&at(100.0, 1440.0)));
        assert!(!due(&at(1349.0, 1440.0)), "before the credits");
        assert!(due(&at(1350.0, 1440.0)), "90 s before the end");
        assert!(due(&at(1439.0, 1440.0)));
        // A short clip: only past half of it.
        assert!(!due(&at(20.0, 60.0)));
        assert!(due(&at(30.0, 60.0)));
        let mut end = at(5.0, 1440.0);
        end.eof = true;
        assert!(due(&end), "the end, wherever mpv says it is");
        end.loaded = false;
        assert!(!due(&end));
        let mut unknown = at(1439.0, 1440.0);
        unknown.duration = None;
        assert!(!due(&unknown));
    }

    #[test]
    fn the_play_button_follows_pause_then_the_wait_for_data() {
        let s = |paused, buffering| {
            let mut s = Snapshot::default();
            s.loaded = true;
            s.paused = paused;
            s.buffering = buffering;
            s
        };
        let mut seeking = s(false, false);
        seeking.seeking = true;
        assert_eq!(play_button(&seeking), PlayButton::Buffering, "a seek waits");
        seeking.paused = true;
        assert_eq!(play_button(&seeking), PlayButton::Play);
        assert_eq!(play_button(&s(false, false)), PlayButton::Pause);
        assert_eq!(play_button(&s(true, false)), PlayButton::Play);
        assert_eq!(play_button(&s(false, true)), PlayButton::Buffering);
        assert_eq!(play_button(&s(true, true)), PlayButton::Play, "paused");
    }
}
