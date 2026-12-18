// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Work detail screen (placeholder).

use fluent_bundle::FluentArgs;
use gpui::{App, IntoElement, ParentElement, Styled, div};

use super::{button, headline, muted};
use crate::{
    i18n::Translate,
    nav::{Route, WorkKey},
    theme::Theme,
};

/// Renders the detail page of `work`. `navigate` shows another screen.
pub fn render(
    work: WorkKey,
    cx: &App,
    navigate: impl Fn(Route, &mut App) + 'static,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let mut args = FluentArgs::new();
    args.set("number", work.0);
    div()
        .p(theme.spacing.xl)
        .flex()
        .flex_col()
        .gap(theme.spacing.md)
        .child(headline(cx.t_args("work-title", &args), cx))
        .child(muted(cx.t("work-placeholder"), cx))
        .child(div().flex().child(button(
            "work-read",
            cx.t("work-read"),
            true,
            cx,
            move |_, _, cx| navigate(Route::Reader(work), cx),
        )))
}
