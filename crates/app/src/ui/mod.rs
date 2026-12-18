// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Views. The library, work, settings, login and first-run screens follow
//! the approved design; the reader is a placeholder. Shared controls live here, drawn
//! from the theme tokens only.

pub mod activity;
pub mod cover;
pub mod discover;
pub mod first_run;
pub mod folders;
pub mod home;
pub mod icons;
pub mod input;
pub mod library;
pub mod lists;
pub mod login;
pub mod palette;
pub mod reading;
pub mod remote_work;
pub mod root;
pub mod schedule;
pub mod settings;
pub mod sidebar;
pub mod work;

use gpui::{
    App, ClickEvent, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _,
};

use crate::{i18n::Translate, nav::MediaKind, nav::Route, theme::Theme};

/// Asks the root view to show another screen. Screens emit it; the root
/// subscribes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Navigate(pub Route);

/// Asks the root to open one chapter of a local work in the reader, as a
/// chapter row of the work page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadChapter {
    /// The work.
    pub work: domain::ids::WorkId,
    /// The chapter.
    pub chapter: domain::ids::ChapterId,
}

/// Asks the root to go back one screen, as the back button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Back;

/// A plain text button styled from the theme tokens.
pub fn button(
    id: impl Into<ElementId>,
    label: SharedString,
    selected: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let (bg, fg) = if selected {
        (theme.colors.accent, theme.colors.on_accent)
    } else {
        (theme.colors.surface, theme.colors.text)
    };
    let hover = theme.colors.surface_hover;
    div()
        .id(id.into())
        .px(theme.spacing.md)
        .py(theme.spacing.xs)
        .rounded(theme.radii.sm)
        .border_1()
        .border_color(theme.colors.border_strong)
        .bg(bg)
        .text_color(fg)
        .text_size(theme.text.body)
        .when(!selected, |this| this.hover(move |style| style.bg(hover)))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

/// A screen heading.
pub fn headline(text: SharedString, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.headline)
        .text_color(theme.colors.text)
        .child(text)
}

/// Secondary text.
pub fn muted(text: SharedString, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.small)
        .text_color(theme.colors.text_muted)
        .child(text)
}

/// The main action of a screen or dialog.
pub fn primary_button(
    id: &'static str,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let hover = theme.colors.accent_hover;
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .h(theme.layout.control)
        .px(theme.spacing.lg)
        .flex()
        .items_center()
        .gap(theme.spacing.sm)
        .rounded(theme.radii.lg)
        .bg(theme.colors.accent)
        .text_color(theme.colors.on_accent)
        .text_size(theme.text.body)
        .font_weight(FontWeight::SEMIBOLD)
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

/// A secondary action: an outlined button.
pub fn ghost_button(
    id: &'static str,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let hover = theme.colors.surface_raised;
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .h(theme.layout.control)
        .px(theme.spacing.lg)
        .flex()
        .items_center()
        .gap(theme.spacing.sm)
        .rounded(theme.radii.lg)
        .border_1()
        .border_color(theme.colors.border_strong)
        .text_color(theme.colors.text)
        .text_size(theme.text.body)
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

/// A filter chip.
pub fn chip(
    id: &'static str,
    label: SharedString,
    on: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .h(gpui::px(34.0))
        .px(theme.spacing.md)
        .flex()
        .items_center()
        .rounded(theme.radii.sm)
        .border_1()
        .border_color(c.border_strong)
        .text_size(theme.text.small)
        .when(on, |d| d.bg(c.border_strong).text_color(c.text))
        .when(!on, move |d| {
            d.text_color(c.text_sub)
                .hover(move |s| s.bg(c.surface_raised))
        })
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

/// The anime / manga badge.
pub fn kind_badge(tab: MediaKind, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    let (fg, bg, id) = match tab {
        MediaKind::Anime => (theme.colors.anime.0, theme.colors.anime.1, "kind-anime"),
        MediaKind::Manga => (theme.colors.manga.0, theme.colors.manga.1, "kind-manga"),
    };
    div()
        .px(gpui::px(7.0))
        .py(gpui::px(2.0))
        .rounded(theme.radii.sm)
        .bg(bg)
        .text_color(fg)
        .text_size(gpui::px(11.0))
        .font_weight(FontWeight::BOLD)
        .child(cx.t(id))
}

/// The media switch: one tab per [`MediaKind::ALL`], anime first.
pub fn media_switch(
    current: MediaKind,
    cx: &App,
    on_pick: impl Fn(MediaKind, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .flex()
        .gap(gpui::px(3.0))
        .p(theme.spacing.xs)
        .rounded(theme.radii.lg)
        .bg(c.surface)
        .children(MediaKind::ALL.map(|tab| {
            let on = tab == current;
            let pick = on_pick.clone();
            let (id, label) = match tab {
                MediaKind::Anime => ("media-anime", "media-anime"),
                MediaKind::Manga => ("media-manga", "media-manga"),
            };
            div()
                .id(id)
                .h(gpui::px(34.0))
                .px(gpui::px(15.0))
                .flex()
                .items_center()
                .rounded(gpui::px(7.0))
                .text_size(theme.text.small)
                .font_weight(FontWeight::SEMIBOLD)
                .when(on, |d| d.bg(c.border_strong).text_color(c.text))
                .when(!on, |d| d.text_color(c.text_muted))
                .cursor_pointer()
                .on_click(move |_, _, cx| pick(tab, cx))
                .child(cx.t(label))
        }))
}
