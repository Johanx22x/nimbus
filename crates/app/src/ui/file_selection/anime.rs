// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The rows of an anime torrent in the file selection (flows G3 and G4):
//! each video with its subtitles and audio nested under it and following
//! its choice, the fonts as one row, and the files that are not playable,
//! listed dimmed and never chosen. To download, videos are ticked; to
//! play, one is chosen as a radio button, outlined.

use domain::library::CompanionRole;
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _, px,
};
use parser::{anime::Kind, episode_match::Status};

use super::{AnimeRow, FileSelection, ROW, ROW_GAP, check_box};
use crate::{
    i18n::Translate as _,
    services::{
        downloads::size_text,
        selection::anime::{AnimeChoice, Companion, Mode, Video},
    },
    theme::Theme,
    ui::{
        feeds::tag,
        find_episodes::{coverage_text, lang_text},
    },
};

/// How far a companion row sits in from its video.
const NESTED: f32 = 30.0;

impl FileSelection {
    /// The summary and the button's label below an anime list: "2
    /// episodes · 3.1 GB" and "Download 2 episodes", or "Episode 5 · 1.4
    /// GB" and "Play episode 5"; `None` for manga.
    pub(super) fn footer_text(
        &self,
        count: usize,
        bytes: u64,
        cx: &App,
    ) -> (Option<SharedString>, Option<SharedString>) {
        let (Some(open), Some(choice)) = (&self.open.anime, &self.anime) else {
            return (None, None);
        };
        let mut a = FluentArgs::new();
        a.set("count", count);
        a.set("size", size_text(bytes));
        match open.mode {
            Mode::Download => (
                Some(cx.t_args("files-ep-selected", &a)),
                Some(cx.t_args("files-ep-download", &a)),
            ),
            Mode::Play => {
                let episode = choice
                    .chosen_video()
                    .and_then(|v| v.episode_of(open.episodes.target.id));
                match episode {
                    Some(e) => {
                        a.set("number", e.to_string());
                        (
                            Some(cx.t_args("files-ep-chosen", &a)),
                            Some(cx.t_args("files-ep-play", &a)),
                        )
                    }
                    None => (
                        Some(size_text(bytes).into()),
                        Some(cx.t("files-ep-play-plain")),
                    ),
                }
            }
        }
    }

    /// The row at `ix` of an anime torrent, as tall as every other.
    pub(super) fn anime_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let shell = div().h(px(ROW)).pb(px(ROW_GAP)).flex().flex_col();
        let (Some(choice), Some(&row)) = (&self.anime, self.anime_rows.get(ix)) else {
            return shell.into_any_element();
        };
        let Cells {
            name,
            facts,
            mark,
            badge,
            nested,
            enabled,
            outline,
        } = self.cells(choice, row, cx);
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(theme.text.caption)
                    .text_color(if enabled || nested {
                        c.text
                    } else {
                        c.text_muted
                    })
                    .truncate()
                    .child(SharedString::from(name)),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .truncate()
                    .child(facts),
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
            .border_1()
            .border_color(if outline { c.accent } else { c.surface_raised })
            .when(!enabled && !nested, |d| d.opacity(0.6))
            .child(mark.element(&theme))
            .child(text)
            .when_some(badge, |d, (text, color)| {
                d.child(
                    div()
                        .debug_selector(move || format!("files-badge-{ix}"))
                        .child(tag(text, color, cx)),
                )
            });
        if enabled {
            let focus = self.handle(ix, cx);
            let ring = crate::ui::focus_ring(&theme);
            card = card
                .track_focus(&focus)
                .focus_visible(move |s| s.shadow(ring))
                .cursor_pointer()
                .hover(move |s| s.bg(c.border))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)));
        }
        shell
            .when(nested, |d| d.pl(px(NESTED)))
            .child(card)
            .into_any_element()
    }

    /// What row `row` of `choice` shows.
    fn cells(&self, choice: &AnimeChoice, row: AnimeRow, cx: &App) -> Cells {
        let c = Theme::get(cx).colors;
        let play = choice.mode() == Mode::Play;
        let (name, facts, mark, badge, nested, enabled, outline) = match row {
            AnimeRow::Video(v) => {
                let video = &choice.videos()[v];
                let on = choice.is_chosen(v);
                (
                    video.name.clone(),
                    self.video_facts(video, cx),
                    Mark::of(play, on, true),
                    video_badge(video, cx),
                    false,
                    true,
                    play && on,
                )
            }
            AnimeRow::Companion(v, k) => {
                let on = choice.is_chosen(v);
                let companion = &choice.videos()[v].companions[k];
                (
                    companion.name.clone(),
                    companion_facts(companion, cx),
                    Mark::Check { on, enabled: false },
                    None,
                    true,
                    false,
                    false,
                )
            }
            AnimeRow::Fonts => {
                let fonts = choice.fonts().cloned().unwrap_or_default();
                let mut a = FluentArgs::new();
                a.set("count", fonts.files.len());
                let facts = format!(
                    "{} · {}",
                    cx.t_args("files-ep-font-files", &a),
                    size_text(fonts.size)
                );
                (
                    cx.t("files-ep-fonts").to_string(),
                    facts,
                    Mark::Check {
                        on: choice.fonts_chosen(),
                        enabled: false,
                    },
                    None,
                    play,
                    false,
                    false,
                )
            }
            AnimeRow::Unplayable(u) => {
                let file = &choice.unplayable()[u];
                let mut parts: Vec<String> = Vec::new();
                if let Some(kind) = file.kind.and_then(|k| kind_text(k, cx)) {
                    parts.push(kind.to_string());
                }
                parts.push(size_text(file.size));
                (
                    file.name.clone(),
                    parts.join(" · "),
                    Mark::of(play, false, false),
                    Some((cx.t("files-ep-not-playable"), c.error)),
                    false,
                    false,
                    false,
                )
            }
        };
        Cells {
            name,
            facts,
            mark,
            badge,
            nested,
            enabled,
            outline,
        }
    }

    /// What a video holds and its size: "Episode 5 · 1.4 GB",
    /// "Creditless opening · 90 MB".
    fn video_facts(&self, video: &Video, cx: &App) -> String {
        let mut parts: Vec<String> = Vec::new();
        let regular = matches!(video.kind, Kind::Regular);
        match (&video.reading, &self.open.anime) {
            (Some(reading), Some(open)) if regular => {
                parts.push(coverage_text(reading, &open.episodes, cx).to_string());
            }
            _ => parts.extend(kind_text(video.kind, cx).map(|k| k.to_string())),
        }
        parts.push(size_text(video.size));
        parts.join(" · ")
    }
}

/// What one row shows.
struct Cells {
    /// The file's name, or "Fonts".
    name: String,
    /// The line under it.
    facts: String,
    /// Its check box or radio button.
    mark: Mark,
    /// Its badge, if any.
    badge: Option<(SharedString, gpui::Rgba)>,
    /// Indented under a video.
    nested: bool,
    /// Chosen by a click.
    enabled: bool,
    /// Outlined: the video chosen to play.
    outline: bool,
}

/// How a row is ticked.
#[derive(Debug, Clone, Copy)]
enum Mark {
    /// A check box.
    Check { on: bool, enabled: bool },
    /// A radio button: one video to play.
    Radio { on: bool, enabled: bool },
}

impl Mark {
    fn of(play: bool, on: bool, enabled: bool) -> Self {
        if play {
            Self::Radio { on, enabled }
        } else {
            Self::Check { on, enabled }
        }
    }

    fn element(self, theme: &Theme) -> AnyElement {
        match self {
            Self::Check { on, enabled } => check_box(on, enabled, theme).into_any_element(),
            Self::Radio { on, enabled } => radio(on, enabled, theme).into_any_element(),
        }
    }
}

/// A radio button: a ring, with a dot in the accent when chosen.
fn radio(on: bool, enabled: bool, theme: &Theme) -> impl IntoElement {
    let c = theme.colors;
    div()
        .size(px(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(if on { c.accent } else { c.border_strong })
        .when(!enabled, |d| d.opacity(0.4))
        .when(on, |d| {
            d.child(div().size(px(8.0)).rounded_full().bg(c.accent))
        })
}

/// The badge of a video: Watched, On disk, or Next.
fn video_badge(video: &Video, cx: &App) -> Option<(SharedString, gpui::Rgba)> {
    let c = Theme::get(cx).colors;
    match video.status {
        Status::Watched => Some((cx.t("find-ep-watched"), c.success)),
        Status::Owned => Some((cx.t("find-owned"), c.text_muted)),
        _ if video.next => Some((cx.t("files-ep-next"), c.accent)),
        _ => None,
    }
}

/// What a companion is: "Subtitles · ES Latino · Signs · 52 KB".
fn companion_facts(companion: &Companion, cx: &App) -> String {
    let mut parts: Vec<String> = vec![
        cx.t(match companion.role {
            CompanionRole::Subtitle => "files-ep-subtitles",
            CompanionRole::Audio => "files-ep-audio",
        })
        .to_string(),
    ];
    match (companion.language, &companion.tag) {
        (Some(l), _) => parts.push(lang_text(l, cx).to_string()),
        (None, Some(t)) => parts.push(domain::text::single_line(t)),
        (None, None) => {}
    }
    if let Some(label) = &companion.label {
        parts.push(domain::text::single_line(label));
    }
    parts.push(size_text(companion.size));
    parts.join(" · ")
}

/// What a video that is not a regular episode holds, in words.
fn kind_text(kind: Kind, cx: &App) -> Option<SharedString> {
    let key = match kind {
        Kind::Regular => return None,
        Kind::Special => "find-ep-special",
        Kind::Ova | Kind::Oad | Kind::Ona => "find-ep-ova",
        Kind::Movie => "find-ep-movie",
        Kind::Recap => "find-ep-recap",
        Kind::CreditlessOpening => "files-ep-creditless-opening",
        Kind::CreditlessEnding => "files-ep-creditless-ending",
        Kind::Preview => "files-ep-preview",
    };
    Some(cx.t(key))
}
