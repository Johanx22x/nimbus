// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings screen (placeholder layout, working controls). Scrolling has
//! no setting on purpose: it follows the system's reduce-motion preference.

use gpui::{App, IntoElement, ParentElement, SharedString, Styled, div};

use super::{button, headline};
use crate::{i18n::Translate, prefs::Prefs, theme::Theme};

/// Renders the settings screen.
pub fn render(cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    let language = Prefs::settings(cx).language.clone();
    let language_choice = |code: Option<&'static str>, text: &str| {
        button(
            SharedString::from(format!("language-{}", code.unwrap_or("system"))),
            cx.t(text),
            language.as_deref() == code,
            cx,
            move |_, _, cx| Prefs::update(cx, |s| s.language = code.map(str::to_owned)),
        )
    };
    div()
        .p(theme.spacing.xl)
        .flex()
        .flex_col()
        .gap(theme.spacing.lg)
        .child(headline(cx.t("settings-title"), cx))
        .child(
            div()
                .text_size(theme.text.title)
                .text_color(theme.colors.text)
                .child(cx.t("settings-language")),
        )
        .child(
            div()
                .flex()
                .gap(theme.spacing.sm)
                .child(language_choice(None, "choice-system"))
                .child(language_choice(Some("en"), "language-en"))
                .child(language_choice(Some("es"), "language-es")),
        )
}
