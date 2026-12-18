// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Login state (placeholder). It shows whether a sign-in link is waiting in
//! the [`LinkInbox`]; the tracker milestone replaces the body with the
//! real flow (ADR 0006) and consumes the link with `LinkInbox::take`.

use gpui::{Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div};

use super::{button, headline, muted};
use crate::{desktop::uri::UriTarget, i18n::Translate, links::LinkInbox, theme::Theme};

/// The login screen.
pub struct LoginView {
    inbox: Entity<LinkInbox>,
}

impl LoginView {
    /// A login screen fed by `inbox`.
    pub fn new(inbox: Entity<LinkInbox>, cx: &mut Context<Self>) -> Self {
        cx.observe(&inbox, |_, _, cx| cx.notify()).detach();
        Self { inbox }
    }
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let waiting = self.inbox.read(cx).has(UriTarget::Auth);
        let inbox = self.inbox.clone();
        div()
            .p(theme.spacing.xl)
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(headline(cx.t("login-title"), cx))
            .child(muted(
                cx.t(if waiting {
                    "login-link-received"
                } else {
                    "login-idle"
                }),
                cx,
            ))
            .when(waiting, |this| {
                this.child(div().flex().child(button(
                    "login-discard",
                    cx.t("login-discard"),
                    false,
                    cx,
                    move |_, _, cx| {
                        // Dropping the link wipes it (`AppUri` zeroizes).
                        inbox.update(cx, |inbox, cx| drop(inbox.take(UriTarget::Auth, cx)));
                    },
                )))
            })
    }
}

use gpui::prelude::FluentBuilder as _;
