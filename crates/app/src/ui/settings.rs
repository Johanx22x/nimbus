// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings screen (placeholder layout, working controls).

use gpui::{App, IntoElement, ParentElement, SharedString, Styled, div};

use super::{button, headline, muted};
use crate::{desktop::portal::MotionPreference, i18n::Translate, prefs::Prefs, theme::Theme};

/// A three-way choice: follow the system, on, off.
fn tristate(
    id: &'static str,
    label: SharedString,
    value: Option<bool>,
    cx: &App,
    set: fn(&mut crate::settings::Settings, Option<bool>),
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let choice = |suffix: &'static str, text: &str, this: Option<bool>| {
        button(
            SharedString::from(format!("{id}-{suffix}")),
            cx.t(text),
            value == this,
            cx,
            move |_, _, cx| Prefs::update(cx, |s| set(s, this)),
        )
    };
    div()
        .flex()
        .flex_col()
        .gap(theme.spacing.xs)
        .child(div().text_color(theme.colors.text).child(label))
        .child(
            div()
                .flex()
                .gap(theme.spacing.sm)
                .child(choice("system", "choice-system", None))
                .child(choice("on", "choice-on", Some(true)))
                .child(choice("off", "choice-off", Some(false))),
        )
}

/// Renders the settings screen.
pub fn render(cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    let settings = Prefs::settings(cx);
    let system = match Prefs::system_motion(cx) {
        MotionPreference::Reduced => cx.t("settings-system-motion-reduced"),
        MotionPreference::NoPreference => cx.t("settings-system-motion-none"),
    };
    let language = settings.language.clone();
    let language_choice = |code: Option<&'static str>, text: &str| {
        button(
            SharedString::from(format!("language-{}", code.unwrap_or("system"))),
            cx.t(text),
            language.as_deref() == code,
            cx,
            move |_, _, cx| Prefs::update(cx, |s| s.language = code.map(str::to_owned)),
        )
    };
    let touchpad = settings.scrolling.smooth_touchpad;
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
                .child(cx.t("settings-scrolling")),
        )
        .child(tristate(
            "smooth-wheel",
            cx.t("settings-smooth-wheel"),
            settings.scrolling.smooth_wheel,
            cx,
            |s, v| s.scrolling.smooth_wheel = v,
        ))
        .child(muted(system, cx))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.xs)
                .child(
                    div()
                        .text_color(theme.colors.text)
                        .child(cx.t("settings-smooth-touchpad")),
                )
                .child(
                    div()
                        .flex()
                        .gap(theme.spacing.sm)
                        .child(button(
                            "touchpad-on",
                            cx.t("choice-on"),
                            touchpad,
                            cx,
                            |_, _, cx| {
                                Prefs::update(cx, |s| s.scrolling.smooth_touchpad = true);
                            },
                        ))
                        .child(button(
                            "touchpad-off",
                            cx.t("choice-off"),
                            !touchpad,
                            cx,
                            |_, _, cx| {
                                Prefs::update(cx, |s| s.scrolling.smooth_touchpad = false);
                            },
                        )),
                ),
        )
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
