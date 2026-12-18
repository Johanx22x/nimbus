// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Schedule screen (placeholder). The Week and Month views come with the
//! tracker's airing times; until then the screen says so, so the links to
//! it from Home and the palette never lead nowhere.

use gpui::{App, IntoElement, ParentElement, Styled, div};

use super::{headline, muted};
use crate::{i18n::Translate, theme::Theme};

/// Renders the schedule screen.
pub fn render(cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .p(theme.spacing.xl)
        .flex()
        .flex_col()
        .gap(theme.spacing.lg)
        .child(headline(cx.t("schedule-title"), cx))
        .child(muted(cx.t("schedule-placeholder"), cx))
}
