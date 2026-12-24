// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings → Player (M3 plan, scope 18; the approved design): the mpv
//! found and its version, how it runs, how one-click Play picks a release
//! (ADR 0030), the track languages and when an episode counts as
//! watched. Everything is saved to `settings.toml` (`[player]`,
//! `stream_cache.play`) on the change:
//!
//! - a switch, a segment, a chip or a menu choice saves on the click;
//! - a typed number saves as soon as it is valid; one that is not says
//!   why under its field and nothing is saved;
//! - the mpv row shows the one the services found
//!   ([`Services::player_state`]), looked for again when the page is
//!   shown and with "Check again" while it cannot be used; a new one is
//!   checked off the UI thread, and saved only when it can be started; a
//!   refused one is said under the row, and the one before stays;
//! - "Video" says where video plays: in the window, or mpv's own
//!   window; while the in-window player is not available
//!   (`PlayerView::in_window_available`) only the separate window can
//!   be picked, and is shown picked;
//! - where video plays, the mpv, hardware decoding, its own configuration and the
//!   screenshot folder apply without a restart: the services make the
//!   player again from them once nothing plays;
//! - without a system file picker, the path is typed instead.
//!
//! Checking a chosen mpv goes through the [`MpvProbe`] global: without
//! it, as in tests that set none, nothing is checked and no program
//! starts.

use std::path::{Path, PathBuf};

use domain::episode::WatchedThreshold;
use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _, Styled, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use parser::{
    anime::Resolution,
    languages::{Lang, Variant},
    release::Language,
};
use player::process::FindError;

use super::{
    network::{FolderProblem, Volatile, block, check_folder, with_line},
    panel, row,
};
use crate::{
    i18n::{I18n, Translate},
    prefs::Prefs,
    services::{
        Recheck, Services,
        mpv::{MpvProbe, MpvState},
    },
    settings::{
        PlayKeeps,
        player::{
            LangEdit, MAX_MIN_SEEDERS, QUALITIES, VideoPlace, addable, edit_langs, mpv_takes_folder,
        },
    },
    theme::Theme,
    ui::{
        ButtonKind, action_button, button,
        entry::controls::switch_row,
        feeds::tag,
        icons::{Icon, icon},
        input::{FieldEvent, TextField},
        segmented, segmented_gated,
        select::{Select, SelectEvent},
    },
};

#[cfg(test)]
mod tests;

/// The longest number a field takes.
const NUMBER_CHARS: usize = 6;
/// Longest typed path.
const MAX_PATH_CHARS: usize = 4096;

/// The choices of "When I play an episode that isn't downloaded", in
/// menu order.
const KEEPS: [(PlayKeeps, &str); 3] = [
    (PlayKeeps::Cache, "player-keeps-cache"),
    (PlayKeeps::Library, "player-keeps-library"),
    (PlayKeeps::Ask, "player-keeps-ask"),
];

/// A language list on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LangList {
    /// Subtitles: rank releases for Play and pick the track.
    Subtitles,
    /// Audio.
    Audio,
}

impl LangList {
    fn key(self) -> &'static str {
        match self {
            Self::Subtitles => "player-sub",
            Self::Audio => "player-audio",
        }
    }
}

/// A typed number on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerNumber {
    /// "Minimum seeders".
    Seeders,
    /// "Counts as watched at", in percent.
    Watched,
}

/// What a picker or a typed path chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathChoice {
    /// The mpv binary.
    Mpv,
    /// The screenshot folder.
    Screenshots,
}

/// "Minimum seeders" as typed: a whole number up to
/// [`MAX_MIN_SEEDERS`].
///
/// # Errors
///
/// The message id of what is wrong.
pub fn parse_seeders(text: &str) -> Result<u32, &'static str> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n <= MAX_MIN_SEEDERS)
        .ok_or("player-error-seeders")
}

/// "Counts as watched at" as typed: a whole percent from 50 to 100.
///
/// # Errors
///
/// The message id of what is wrong.
pub fn parse_watched(text: &str) -> Result<WatchedThreshold, &'static str> {
    text.trim()
        .parse::<u16>()
        .ok()
        .and_then(|percent| percent.checked_mul(10))
        .and_then(WatchedThreshold::from_permille)
        .ok_or("player-error-watched")
}

/// The threshold as the field shows it, in whole percent.
#[must_use]
pub fn watched_text(threshold: WatchedThreshold) -> String {
    (threshold.permille().div_ceil(10)).to_string()
}

/// The message id of a language's name, as the chips show it.
#[must_use]
pub fn lang_label(lang: Lang) -> &'static str {
    match (lang.language, lang.variant) {
        (Language::Spanish, Some(Variant::Castellano)) => "player-lang-es-castellano",
        (Language::Spanish, Some(Variant::Latino)) => "player-lang-es-latino",
        (Language::Portuguese, Some(Variant::Brazilian)) => "player-lang-pt-br",
        (Language::English, _) => "player-lang-en",
        (Language::Japanese, _) => "player-lang-ja",
        (Language::Raw, _) => "player-lang-raw",
        (Language::Spanish, _) => "player-lang-es",
        (Language::French, _) => "player-lang-fr",
        (Language::German, _) => "player-lang-de",
        (Language::Italian, _) => "player-lang-it",
        (Language::Portuguese, _) => "player-lang-pt",
        (Language::Chinese, _) => "player-lang-zh",
        (Language::Korean, _) => "player-lang-ko",
    }
}

/// The message id of why a chosen mpv was refused.
#[must_use]
pub fn mpv_problem(state: &MpvState) -> Option<&'static str> {
    Some(match state {
        MpvState::Missing => "player-mpv-error-not-found",
        MpvState::TooOld { .. } => "player-mpv-error-too-old",
        MpvState::NoSandbox { .. } => "player-mpv-error-no-sandbox",
        MpvState::Refused { problem, .. } => match problem {
            FindError::NotFound => "player-mpv-error-not-found",
            FindError::NotAbsolute => "folders-error-not-absolute",
            FindError::NotAFile | FindError::NotExecutable => "player-mpv-error-not-a-program",
            FindError::Writable(_) | FindError::Owner(_) => "player-mpv-error-others-can-change",
            FindError::SetId => "player-mpv-error-set-id",
            _ => "player-mpv-error-no-version",
        },
        MpvState::Unchecked
        | MpvState::Checking
        | MpvState::Ready { .. }
        | MpvState::Failed { .. } => {
            return None;
        }
    })
}

/// The section.
pub struct PlayerView {
    services: Entity<Services>,
    /// A newer mpv chosen here and checked: it is saved, and is the one
    /// shown; `None` shows the one the services found.
    chosen: Option<MpvState>,
    checking: Option<Task<()>>,
    /// A chosen mpv that was refused: why, for the line under the row.
    mpv_error: Option<MpvState>,
    picking: Option<Task<()>>,
    /// A screenshot folder that was refused.
    folder_error: Option<FolderProblem>,
    /// The picker turned out to be missing: this path is typed instead.
    typing: Option<PathChoice>,
    path_field: Entity<TextField>,
    seeders: Entity<TextField>,
    watched: Entity<TextField>,
    seeders_error: Option<&'static str>,
    watched_error: Option<&'static str>,
    sub_add: Entity<Select>,
    audio_add: Entity<Select>,
    keeps: Entity<Select>,
    /// Set by tests: where files do not last, instead of this system's.
    volatile: Option<Volatile>,
    /// Whether the in-window player can play here; while it cannot,
    /// "Video" offers only the separate window.
    in_window_available: bool,
}

impl PlayerView {
    /// The section, on the saved settings.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        let player = Prefs::settings(cx).player.clone();
        let number = |which: PlayerNumber, text: String, cx: &mut Context<Self>| {
            let field = cx.new(|cx| {
                let mut f = TextField::new(SharedString::default(), NUMBER_CHARS, cx).centered();
                f.insert(&text, cx);
                f
            });
            cx.subscribe(&field, move |this, _, event, cx| match event {
                FieldEvent::Changed | FieldEvent::Submit => this.typed(which, cx),
                FieldEvent::Cancel => {}
            })
            .detach();
            field
        };
        let seeders = number(PlayerNumber::Seeders, player.min_seeders.to_string(), cx);
        let watched = number(PlayerNumber::Watched, watched_text(player.watched_at), cx);
        let path_field =
            cx.new(|cx| TextField::new(cx.t("folders-path-placeholder"), MAX_PATH_CHARS, cx));
        cx.subscribe(&path_field, |this, _, event, cx| match event {
            FieldEvent::Submit => this.use_typed(cx),
            FieldEvent::Changed | FieldEvent::Cancel => {}
        })
        .detach();
        let add = |list: LangList, cx: &mut Context<Self>| {
            let select = cx.new(|cx| {
                Select::new(
                    list.key().to_owned() + "-add",
                    Vec::new(),
                    None,
                    cx.t("player-add"),
                    cx,
                )
                .height(px(34.0))
            });
            cx.subscribe(&select, move |this, select, SelectEvent::Picked(ix), cx| {
                select.update(cx, |s, cx| s.set_selected(None, cx));
                let current = Self::langs(list, cx);
                if let Some(lang) = addable(&current).get(*ix).copied() {
                    this.edit(list, LangEdit::Add(lang), cx);
                }
            })
            .detach();
            select
        };
        let sub_add = add(LangList::Subtitles, cx);
        let audio_add = add(LangList::Audio, cx);
        let keeps_now = Prefs::settings(cx).stream_cache.play;
        let keeps = cx.new(|cx| {
            Select::new(
                "player-keeps",
                KEEPS.iter().map(|(_, id)| cx.t(id)).collect(),
                KEEPS.iter().position(|(k, _)| *k == keeps_now),
                SharedString::default(),
                cx,
            )
        });
        cx.subscribe(&keeps, |_, _, SelectEvent::Picked(ix), cx| {
            if let Some((keep, _)) = KEEPS.get(*ix).copied() {
                Prefs::update(cx, |s| s.stream_cache.play = keep);
            }
        })
        .detach();
        Self {
            services,
            chosen: None,
            checking: None,
            mpv_error: None,
            picking: None,
            folder_error: None,
            typing: None,
            path_field,
            seeders,
            watched,
            seeders_error: None,
            watched_error: None,
            sub_add,
            audio_add,
            keeps,
            volatile: None,
            // Known once the main window is open (`InWindowGlobal`);
            // without the global, as in tests, it counts as available.
            in_window_available: cx
                .try_global::<crate::in_window::InWindowGlobal>()
                .is_none_or(|g| g.0.is_some()),
        }
    }

    /// Whether the in-window player can play here.
    #[must_use]
    pub(crate) fn in_window_available(&self) -> bool {
        self.in_window_available
    }

    /// Says whether the in-window player can play here.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the window sets it at start; tests change it")
    )]
    pub(crate) fn set_in_window_available(&mut self, available: bool, cx: &mut Context<Self>) {
        if self.in_window_available != available {
            self.in_window_available = available;
            cx.notify();
        }
    }

    /// Takes `volatile` as where files do not last, instead of reading
    /// this system's mounts.
    pub fn set_volatile(&mut self, volatile: Volatile) {
        self.volatile = Some(volatile);
    }

    /// The mpv shown: one chosen here, else the one the services found
    /// ([`Services::player_state`]).
    #[must_use]
    pub fn mpv(&self, cx: &gpui::App) -> MpvState {
        self.chosen.clone().unwrap_or_else(|| {
            let services = self.services.read(cx);
            MpvState::from_player(
                services.player_state(),
                services.mpv_candidate().map(Path::to_path_buf),
            )
        })
    }

    /// The page came on screen: an mpv that could not be used is looked
    /// for again, as it may have been installed since.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        self.services
            .update(cx, |s, cx| s.recheck_player(Recheck::Auto, cx));
    }

    /// "Check again": looks for the mpv that could not be used again.
    pub fn check_again(&mut self, cx: &mut Context<Self>) {
        self.services
            .update(cx, |s, cx| s.recheck_player(Recheck::Asked, cx));
    }

    /// Why the last chosen mpv was refused, if it was.
    #[must_use]
    pub fn mpv_error(&self) -> Option<&MpvState> {
        self.mpv_error.as_ref()
    }

    /// Why the last screenshot folder was refused, if it was.
    #[must_use]
    pub fn folder_error(&self) -> Option<FolderProblem> {
        self.folder_error
    }

    /// The path typed instead of picked, if the picker is missing.
    #[must_use]
    pub fn typing(&self) -> Option<PathChoice> {
        self.typing
    }

    /// The typed-path field.
    #[must_use]
    pub fn path_field(&self) -> &Entity<TextField> {
        &self.path_field
    }

    /// The field of `which`.
    #[must_use]
    pub fn field(&self, which: PlayerNumber) -> &Entity<TextField> {
        match which {
            PlayerNumber::Seeders => &self.seeders,
            PlayerNumber::Watched => &self.watched,
        }
    }

    /// What is wrong with `which`, if anything.
    #[must_use]
    pub fn error(&self, which: PlayerNumber) -> Option<&'static str> {
        match which {
            PlayerNumber::Seeders => self.seeders_error,
            PlayerNumber::Watched => self.watched_error,
        }
    }

    /// The Add menu of `list`.
    #[must_use]
    pub fn add_menu(&self, list: LangList) -> &Entity<Select> {
        match list {
            LangList::Subtitles => &self.sub_add,
            LangList::Audio => &self.audio_add,
        }
    }

    /// Checks `path` as the new mpv, off the UI thread; it is saved only
    /// if it can be started.
    pub fn use_mpv(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(probe) = cx.try_global::<MpvProbe>().cloned() else {
            return;
        };
        let path = path.to_path_buf();
        let answer = cx.background_spawn({
            let path = path.clone();
            async move { probe.check(Some(&path)) }
        });
        self.checking = Some(cx.spawn(async move |this, cx| {
            let state = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.checking = None;
                if state.is_ready() {
                    Prefs::update(cx, |s| s.player.mpv = Some(path));
                    this.chosen = Some(state);
                    this.mpv_error = None;
                    this.done_typing(PathChoice::Mpv, cx);
                } else {
                    this.mpv_error = Some(state);
                }
                cx.notify();
            });
        }));
    }

    /// Makes `path` the screenshot folder, if it can be one.
    pub fn use_screenshots(&mut self, path: &Path, cx: &mut Context<Self>) {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let volatile = self.volatile.clone().unwrap_or_else(Volatile::system);
        let checked = check_folder(path, None, home.as_deref(), &volatile).and_then(|folder| {
            // Characters mpv is never started with.
            if mpv_takes_folder(&folder) {
                Ok(folder)
            } else {
                Err(FolderProblem::NotUtf8)
            }
        });
        match checked {
            Ok(folder) => {
                Prefs::update(cx, |s| s.player.screenshots = Some(folder));
                self.folder_error = None;
                self.done_typing(PathChoice::Screenshots, cx);
            }
            Err(e) => self.folder_error = Some(e),
        }
        cx.notify();
    }

    fn done_typing(&mut self, choice: PathChoice, cx: &mut Context<Self>) {
        if self.typing == Some(choice) {
            self.typing = None;
            self.path_field.update(cx, TextField::clear);
        }
    }

    /// Opens the system picker: a file for mpv, a folder for
    /// screenshots.
    pub fn pick(&mut self, choice: PathChoice, cx: &mut Context<Self>) {
        let folder = choice == PathChoice::Screenshots;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(cx.t("network-folder-picker-accept")),
        });
        self.picking = Some(cx.spawn(async move |this, cx| {
            let answer = chosen.await;
            let _ = this.update(cx, |this, cx| {
                this.picking = None;
                match answer {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            this.use_path(choice, &path, cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        tracing::info!("no file picker: {e:#}");
                        this.no_picker(choice, cx);
                    }
                    Err(_) => this.no_picker(choice, cx),
                }
            });
        }));
    }

    fn use_path(&mut self, choice: PathChoice, path: &Path, cx: &mut Context<Self>) {
        match choice {
            PathChoice::Mpv => self.use_mpv(path, cx),
            PathChoice::Screenshots => self.use_screenshots(path, cx),
        }
    }

    /// The system has no picker: the path is typed instead.
    pub fn no_picker(&mut self, choice: PathChoice, cx: &mut Context<Self>) {
        self.typing = Some(choice);
        self.path_field.update(cx, TextField::clear);
        cx.notify();
    }

    fn use_typed(&mut self, cx: &mut Context<Self>) {
        let Some(choice) = self.typing else {
            return;
        };
        let typed = self.path_field.read(cx).text().to_owned();
        if typed.trim().is_empty() {
            return;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let path = crate::ui::folders::expand_typed(&typed, home.as_deref());
        self.use_path(choice, &path, cx);
    }

    /// A number changed: said at once if it is wrong, saved if it is
    /// valid.
    fn typed(&mut self, which: PlayerNumber, cx: &mut Context<Self>) {
        let text = self.field(which).read(cx).text().to_owned();
        let error = match which {
            PlayerNumber::Seeders => parse_seeders(&text).map(|n| {
                if Prefs::settings(cx).player.min_seeders != n {
                    Prefs::update(cx, |s| s.player.min_seeders = n);
                }
            }),
            PlayerNumber::Watched => parse_watched(&text).map(|t| {
                if Prefs::settings(cx).player.watched_at != t {
                    Prefs::update(cx, |s| s.player.watched_at = t);
                }
            }),
        }
        .err();
        let slot = match which {
            PlayerNumber::Seeders => &mut self.seeders_error,
            PlayerNumber::Watched => &mut self.watched_error,
        };
        if *slot != error {
            *slot = error;
            cx.notify();
        }
    }

    /// The languages of `list` in force.
    fn langs(list: LangList, cx: &gpui::App) -> Vec<Lang> {
        let player = &Prefs::settings(cx).player;
        match list {
            LangList::Subtitles => {
                let ui = cx.try_global::<I18n>().map_or("en", I18n::language);
                player.subtitle_languages(ui)
            }
            LangList::Audio => player.audio_languages(),
        }
    }

    /// Changes `list` and saves it.
    pub fn edit(&mut self, list: LangList, edit: LangEdit, cx: &mut Context<Self>) {
        let next = edit_langs(&Self::langs(list, cx), edit);
        Prefs::update(cx, |s| match list {
            LangList::Subtitles => s.player.subtitle_languages = Some(next),
            LangList::Audio => s.player.audio_languages = Some(next),
        });
        cx.notify();
    }

    /// A switch row of the player settings.
    fn switch(
        id: &'static str,
        on: bool,
        cx: &Context<Self>,
        flip: fn(&mut crate::settings::PlayerSettings, bool),
    ) -> gpui::AnyElement {
        div()
            .px(px(12.0))
            .py(px(13.0))
            .child(switch_row(id, cx.t(id), on, true, cx, move |_, _, cx| {
                Prefs::update(cx, |s| flip(&mut s.player, !on));
            }))
            .into_any_element()
    }

    /// A path, and the button that changes it.
    fn path_control(
        selector: &'static str,
        path: Option<SharedString>,
        change: gpui::AnyElement,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.md)
            .when_some(path, |d, path| {
                d.child(
                    div()
                        .debug_selector(move || selector.to_owned())
                        .min_w_0()
                        .text_size(theme.text.caption)
                        .text_color(theme.colors.text_sub)
                        .child(path),
                )
            })
            .child(change)
    }

    /// The mpv row: its tag, its path and Change…, or Choose… when none
    /// is found; why a chosen one was refused under it.
    fn mpv_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let mpv = self.mpv(cx);
        let (badge, color) = match &mpv {
            MpvState::Unchecked | MpvState::Checking => (cx.t("player-mpv-checking"), c.text_muted),
            MpvState::Ready { version, .. } => (SharedString::from(version.to_string()), c.success),
            MpvState::Missing => (cx.t("player-mpv-not-found"), c.error),
            MpvState::TooOld { version, .. } => {
                let mut args = FluentArgs::new();
                args.set("version", version.to_string());
                (cx.t_args("player-mpv-too-old", &args), c.error)
            }
            MpvState::Refused { .. } | MpvState::Failed { .. } => {
                (cx.t("player-mpv-refused"), c.error)
            }
            MpvState::NoSandbox { .. } => (cx.t("player-mpv-no-sandbox"), c.error),
        };
        let label = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(cx.t("player-mpv"))
            .child(
                div()
                    .debug_selector(|| "player-mpv-tag".into())
                    .child(tag(badge, color, cx)),
            );
        let missing = mpv == MpvState::Missing;
        let me = cx.entity().downgrade();
        let (id, text, kind) = if missing {
            (
                "player-mpv-choose",
                "player-mpv-choose",
                ButtonKind::Primary,
            )
        } else {
            (
                "player-mpv-change",
                "player-mpv-change",
                ButtonKind::Secondary,
            )
        };
        let change = action_button(id, cx.t(text), kind, cx)
            .debug_selector(move || id.to_owned())
            .on_click({
                let me = me.clone();
                move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.pick(PathChoice::Mpv, cx));
                }
            })
            .into_any_element();
        let again = mpv.blocks_play().then(|| {
            action_button(
                "player-mpv-check-again",
                cx.t("player-mpv-check-again"),
                ButtonKind::Secondary,
                cx,
            )
            .debug_selector(|| "player-mpv-check-again".into())
            .on_click(move |_, _, cx| {
                let _ = me.update(cx, Self::check_again);
            })
            .into_any_element()
        });
        let path = mpv
            .path()
            .map(|p| SharedString::from(p.display().to_string()));
        // A chosen mpv that was refused, else no sandbox for the one
        // found.
        let no_sandbox = matches!(mpv, MpvState::NoSandbox { .. }).then_some(&mpv);
        let error = self.mpv_error.as_ref().or(no_sandbox).and_then(|state| {
            let id = mpv_problem(state)?;
            let mut args = FluentArgs::new();
            if let MpvState::TooOld { version, .. } = state {
                args.set("found", version.to_string());
                args.set("needed", MpvState::needed().to_string());
            }
            Some(("player-mpv-error", cx.t_args(id, &args), true))
        });
        let typed = self.typed_row(PathChoice::Mpv, cx);
        div()
            .flex()
            .flex_col()
            .child(with_line(
                row(
                    label,
                    Some(Self::path_control("player-mpv-path", path, change, cx).children(again)),
                    cx,
                ),
                error,
                cx,
            ))
            .children(typed)
            .into_any_element()
    }

    /// The screenshot folder row.
    fn screenshots_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let folder = Prefs::settings(cx)
            .player
            .screenshot_folder()
            .map(|p| SharedString::from(p.display().to_string()));
        let me = cx.entity().downgrade();
        let change = button(
            "player-screenshots-change",
            cx.t("player-mpv-change"),
            false,
            cx,
            move |_, _, cx| {
                let _ = me.update(cx, |this, cx| this.pick(PathChoice::Screenshots, cx));
            },
        )
        .debug_selector(|| "player-screenshots-change".into())
        .into_any_element();
        let error = self
            .folder_error
            .map(|e| ("player-screenshots-error", cx.t(e.id()), true));
        let typed = self.typed_row(PathChoice::Screenshots, cx);
        div()
            .flex()
            .flex_col()
            .child(with_line(
                row(
                    div().child(cx.t("player-screenshots")),
                    Some(Self::path_control(
                        "player-screenshots-path",
                        folder,
                        change,
                        cx,
                    )),
                    cx,
                ),
                error,
                cx,
            ))
            .children(typed)
            .into_any_element()
    }

    /// The typed path under the row of `choice`, once the picker turned
    /// out to be missing.
    fn typed_row(&self, choice: PathChoice, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.typing != Some(choice) {
            return None;
        }
        let theme = Theme::get(cx).clone();
        let me = cx.entity().downgrade();
        Some(
            div()
                .debug_selector(|| "player-typed".into())
                .px(px(18.0))
                .pb(px(12.0))
                .flex()
                .flex_col()
                .gap(theme.spacing.sm)
                .child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(theme.colors.accent)
                        .child(cx.t("folders-error-no-picker")),
                )
                .child(
                    div()
                        .flex()
                        .gap(theme.spacing.sm)
                        .child(div().flex_1().child(self.path_field.clone()))
                        .child(
                            button(
                                "player-typed-use",
                                cx.t("network-folder-use"),
                                false,
                                cx,
                                move |_, _, cx| {
                                    let _ = me.update(cx, Self::use_typed);
                                },
                            )
                            .debug_selector(|| "player-typed-use".into()),
                        ),
                )
                .into_any_element(),
        )
    }

    /// An ordered language list: numbered chips, each with "earlier"
    /// (but the first) and "remove", then Add.
    fn lang_row(&self, list: LangList, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let langs = Self::langs(list, cx);
        let key = list.key();
        let options: Vec<SharedString> = addable(&langs)
            .into_iter()
            .map(|l| cx.t(lang_label(l)))
            .collect();
        let menu = self.add_menu(list).clone();
        if menu.read(cx).options() != options.as_slice() {
            menu.update(cx, |m, cx| m.set_options(options.clone(), cx));
        }
        let me = cx.entity().downgrade();
        let small = |id: String, which: Icon, edit: LangEdit, cx: &Context<Self>| {
            let me = me.clone();
            let selector = id.clone();
            div()
                .id(SharedString::from(id))
                .debug_selector(move || selector.clone())
                .size(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_raised))
                .on_click(move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.edit(list, edit, cx));
                })
                .child(icon(which, 14.0, Theme::get(cx).colors.text_sub))
        };
        let chips = langs.iter().enumerate().map(|(ix, lang)| {
            let mut args = FluentArgs::new();
            args.set("position", ix + 1);
            args.set("language", cx.t(lang_label(*lang)).to_string());
            div()
                .debug_selector(move || format!("{key}-chip-{ix}"))
                .h(theme.layout.chip)
                .pl(theme.spacing.md)
                .pr(px(5.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .rounded(theme.radii.chip)
                .border_1()
                .border_color(c.border_strong)
                .bg(c.border_strong)
                .text_size(theme.text.caption)
                .text_color(c.text)
                .whitespace_nowrap()
                .child(cx.t_args("player-lang-chip", &args))
                .when(ix > 0, |d| {
                    d.child(small(
                        format!("{key}-earlier-{ix}"),
                        Icon::ChevronLeft,
                        LangEdit::Earlier(ix),
                        cx,
                    ))
                })
                .child(small(
                    format!("{key}-remove-{ix}"),
                    Icon::Close,
                    LangEdit::Remove(ix),
                    cx,
                ))
                .into_any_element()
        });
        let chips: Vec<gpui::AnyElement> = chips.collect();
        let control = div()
            .debug_selector(move || key.to_owned())
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .children(chips)
            .when(!options.is_empty(), |d| {
                d.child(div().w(px(120.0)).child(menu))
            });
        let label = match list {
            LangList::Subtitles => "player-subtitles",
            LangList::Audio => "player-audio",
        };
        row(div().child(cx.t(label)), Some(control), cx).into_any_element()
    }

    /// A row with a number, its unit, and its error under it.
    fn number_row(
        &self,
        label: &'static str,
        which: PlayerNumber,
        unit: Option<&'static str>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let theme = Theme::get(cx);
        let selector = match which {
            PlayerNumber::Seeders => "player-min-seeders",
            PlayerNumber::Watched => "player-watched-at",
        };
        let control = div()
            .debug_selector(move || selector.to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.sm)
            .child(div().w(px(96.0)).child(self.field(which).clone()))
            .when_some(unit, |d, unit| {
                d.child(
                    div()
                        .text_size(theme.text.caption)
                        .text_color(theme.colors.text_muted)
                        .child(cx.t(unit)),
                )
            });
        let error_selector = match which {
            PlayerNumber::Seeders => "player-min-seeders-error",
            PlayerNumber::Watched => "player-watched-at-error",
        };
        with_line(
            row(div().child(cx.t(label)), Some(control), cx),
            self.error(which).map(|id| (error_selector, cx.t(id), true)),
            cx,
        )
    }

    /// "Video": in the window, or mpv's own window. Not chosen shows in
    /// the window, unless it is not available here.
    fn video_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        const PLACES: [VideoPlace; 2] = [VideoPlace::InWindow, VideoPlace::Separate];
        let available = self.in_window_available();
        let shown = video_shown(Prefs::settings(cx).player.video, available);
        let options: Vec<(&'static str, SharedString)> =
            ["player-video-in-window", "player-video-separate"]
                .iter()
                .map(|id| (*id, cx.t(id)))
                .collect();
        let picked = PLACES.iter().position(|p| *p == shown).unwrap_or(1);
        let usable = move |ix: usize| available || PLACES.get(ix) != Some(&VideoPlace::InWindow);
        let control = segmented_gated(&options, picked, usable, cx, move |ix, cx| {
            if let Some(place) = PLACES.get(ix).copied() {
                Prefs::update(cx, |s| s.player.video = Some(place));
            }
        });
        row(div().child(cx.t("player-video")), Some(control), cx).into_any_element()
    }

    fn quality_row(cx: &mut Context<Self>) -> gpui::AnyElement {
        let current = Prefs::settings(cx).player.quality;
        let ids: [&'static str; 3] = [
            "player-quality-2160",
            "player-quality-1080",
            "player-quality-720",
        ];
        let options: Vec<(&'static str, SharedString)> =
            ids.iter().map(|id| (*id, cx.t(id))).collect();
        let picked = QUALITIES
            .iter()
            .position(|q| *q == current)
            .unwrap_or_else(|| nearest(current));
        let control = segmented(&options, picked, cx, |ix, cx| {
            if let Some(q) = QUALITIES.get(ix).copied() {
                Prefs::update(cx, |s| s.player.quality = q);
            }
        });
        row(div().child(cx.t("player-quality")), Some(control), cx).into_any_element()
    }
}

/// The place "Video" shows picked for the saved `video`: none chosen
/// is in the window, and while the in-window player is not `available`
/// it is the separate window, whatever was saved.
#[must_use]
pub fn video_shown(video: Option<VideoPlace>, available: bool) -> VideoPlace {
    match video {
        _ if !available => VideoPlace::Separate,
        Some(place) => place,
        None => VideoPlace::InWindow,
    }
}

/// The offered quality nearest `quality`, for one a hand edit saved.
fn nearest(quality: Resolution) -> usize {
    let h = i32::from(quality.height());
    QUALITIES
        .iter()
        .enumerate()
        .min_by_key(|(_, q)| (i32::from(q.height()) - h).abs())
        .map_or(1, |(ix, _)| ix)
}

impl Render for PlayerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let player = Prefs::settings(cx).player.clone();
        let video = self.video_row(cx);
        let mpv = self.mpv_row(cx);
        let screenshots = self.screenshots_row(cx);
        let first = panel(
            vec![
                video,
                mpv,
                Self::switch("player-hwdec", player.hwdec, cx, |p, on| p.hwdec = on),
                Self::switch("player-own-config", player.own_config, cx, |p, on| {
                    p.own_config = on;
                }),
                screenshots,
            ],
            cx,
        )
        .into_any_element();
        let choosing = vec![
            self.lang_row(LangList::Subtitles, cx),
            Self::quality_row(cx),
            self.number_row("player-min-seeders", PlayerNumber::Seeders, None, cx),
            Self::switch("player-always-choose", player.always_choose, cx, |p, on| {
                p.always_choose = on;
            }),
        ];
        let tracks = vec![
            self.lang_row(LangList::Audio, cx),
            Self::switch("player-show-subtitles", player.subtitles, cx, |p, on| {
                p.subtitles = on;
            }),
        ];
        let keeps = row(
            div().child(cx.t("player-keeps")),
            Some(div().w(px(240.0)).child(self.keeps.clone())),
            cx,
        )
        .into_any_element();
        let watching = vec![
            self.number_row(
                "player-watched-at",
                PlayerNumber::Watched,
                Some("player-unit-percent"),
                cx,
            ),
            Self::switch("player-auto-next", player.auto_next, cx, |p, on| {
                p.auto_next = on;
            }),
            keeps,
        ];
        div()
            .debug_selector(|| "player".into())
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(first)
            .child(block(
                "player-choosing",
                cx.t("player-choosing"),
                choosing,
                cx,
            ))
            .child(block("player-tracks", cx.t("player-tracks"), tracks, cx))
            .child(block(
                "player-watching",
                cx.t("player-watching"),
                watching,
                cx,
            ))
    }
}

/// What the "mpv is needed" dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MpvNeededEvent {
    /// Close it.
    Close,
    /// Close it and open Settings → Player.
    OpenSettings,
    /// Look for mpv again; it stays open until mpv is found.
    CheckAgain,
}

/// The small centred dialog Play opens when no mpv can be started (G9):
/// a title only, the version found and the one needed as tags when it is
/// too old, Close, "Check again", and "Open player settings". Put it over
/// the screen with a backdrop; it holds focus and Escape closes it.
pub struct MpvNeeded {
    state: MpvState,
    trap: gpui::FocusHandle,
    settings: gpui::FocusHandle,
}

impl gpui::EventEmitter<MpvNeededEvent> for MpvNeeded {}

impl MpvNeeded {
    /// The dialog for `state`, focus on "Open player settings".
    pub fn new(state: MpvState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let trap = cx.focus_handle();
        crate::ui::hold_focus(&trap, cx);
        let settings = cx.focus_handle().tab_stop(true);
        window.focus(&settings, cx);
        Self {
            state,
            trap,
            settings,
        }
    }

    /// Shows `state`, as a new look for mpv found it.
    pub fn set_state(&mut self, state: MpvState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }

    /// The state it shows.
    #[must_use]
    pub fn state(&self) -> &MpvState {
        &self.state
    }

    /// The message id of its title.
    #[must_use]
    pub fn title(&self) -> &'static str {
        match self.state {
            MpvState::TooOld { .. } => "mpv-needed-newer",
            MpvState::NoSandbox { .. } => "mpv-needed-sandbox",
            _ => "mpv-needed",
        }
    }
}

impl Render for MpvNeeded {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let tags = if let MpvState::TooOld { version, .. } = &self.state {
            let mut found = FluentArgs::new();
            found.set("version", version.to_string());
            let mut needs = FluentArgs::new();
            needs.set("version", MpvState::needed().to_string());
            Some(
                div()
                    .debug_selector(|| "mpv-needed-tags".into())
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(theme.spacing.sm)
                    .child(tag(cx.t_args("mpv-needed-found", &found), c.error, cx))
                    .child(tag(cx.t_args("mpv-needed-needs", &needs), c.text_sub, cx)),
            )
        } else {
            None
        };
        let close = action_button(
            "mpv-needed-close",
            cx.t("mpv-needed-close"),
            ButtonKind::Secondary,
            cx,
        )
        .debug_selector(|| "mpv-needed-close".into())
        .on_click(cx.listener(|_, _, _, cx| cx.emit(MpvNeededEvent::Close)));
        let checking = self.state == MpvState::Checking;
        let again = action_button(
            "mpv-needed-check-again",
            cx.t(if checking {
                "player-mpv-checking"
            } else {
                "player-mpv-check-again"
            }),
            ButtonKind::Secondary,
            cx,
        )
        .debug_selector(|| "mpv-needed-check-again".into())
        .when(!checking, |b| {
            b.on_click(cx.listener(|_, _, _, cx| cx.emit(MpvNeededEvent::CheckAgain)))
        });
        let settings = action_button(
            "mpv-needed-settings",
            cx.t("mpv-needed-settings"),
            ButtonKind::Primary,
            cx,
        )
        .debug_selector(|| "mpv-needed-settings".into())
        .track_focus(&self.settings)
        .on_click(cx.listener(|_, _, _, cx| cx.emit(MpvNeededEvent::OpenSettings)));
        crate::ui::focus_trap(div().id("mpv-needed"), &self.trap)
            .debug_selector(|| "mpv-needed".into())
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.emit(MpvNeededEvent::Close);
                    cx.stop_propagation();
                }
            }))
            .w_full()
            .max_w(px(400.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(theme.spacing.md)
            .px(px(16.0))
            .py(px(28.0))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .occlude()
            .text_center()
            .child(icon(Icon::Play, 28.0, c.text_muted))
            .child(
                div()
                    .debug_selector(|| "mpv-needed-title".into())
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .text_color(c.text)
                    .child(cx.t(self.title())),
            )
            .children(tags)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(theme.spacing.sm)
                    .child(close)
                    .child(again)
                    .child(settings),
            )
    }
}
