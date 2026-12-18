// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Views. Every screen is a placeholder until its design is approved; the
//! structure (navigation, scrolling, strings, theme tokens) is final.

pub mod library;
pub mod login;
pub mod reader;
pub mod root;
pub mod settings;
pub mod work;

use gpui::{
    App, ClickEvent, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _,
};

use crate::{nav::Route, theme::Theme};

/// Asks the root view to show another screen. Screens emit it; the root
/// subscribes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Navigate(pub Route);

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
