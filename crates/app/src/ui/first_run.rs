// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The first run: welcome, library folders, the tracker (optional), done.
//! It shows only when there was no settings file at start, and the step
//! is saved, so a restart resumes where the user left off.

use gpui::{
    Context, Entity, EventEmitter, FontWeight, IntoElement, ParentElement, Render, SharedString,
    Styled, Window, div, prelude::FluentBuilder as _, px,
};

use super::{folders::FoldersView, ghost_button, login::LoginView, muted, primary_button};
use crate::{
    account::Account,
    i18n::Translate,
    prefs::Prefs,
    services::{Services, session::SessionState},
    settings::FirstRunStep,
    theme::Theme,
};

/// The first run has finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished;

/// The first-run screen.
pub struct FirstRunView {
    services: Entity<Services>,
    account: Entity<Account>,
    folders: Entity<FoldersView>,
    login: Entity<LoginView>,
}

impl EventEmitter<Finished> for FirstRunView {}

impl FirstRunView {
    /// The screen, with the shared folder editor and account panel.
    pub fn new(
        services: Entity<Services>,
        account: Entity<Account>,
        folders: Entity<FoldersView>,
        login: Entity<LoginView>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        Self {
            services,
            account,
            folders,
            login,
        }
    }

    /// The step on screen; `None` when the first run is over.
    #[must_use]
    pub fn step(cx: &gpui::App) -> Option<FirstRunStep> {
        Prefs::settings(cx).first_run
    }

    /// Saves `step` as the one to show.
    pub fn go(&mut self, step: FirstRunStep, cx: &mut Context<Self>) {
        let from = Self::step(cx);
        if from == Some(FirstRunStep::Tracker) && step != FirstRunStep::Tracker {
            // Back or Skip: a sign-in left half-done must not finish later.
            self.account.update(cx, Account::abandon);
        }
        if step == FirstRunStep::Tracker && from != Some(step) {
            self.account.update(cx, Account::dismiss);
        }
        Prefs::update(cx, |s| s.first_run = Some(step));
        cx.notify();
    }

    /// Ends the first run for good.
    pub fn finish(&mut self, cx: &mut Context<Self>) {
        Prefs::update(cx, |s| s.first_run = None);
        cx.emit(Finished);
        cx.notify();
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        match Self::step(cx).and_then(FirstRunStep::next) {
            Some(step) => self.go(step, cx),
            None => self.finish(cx),
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if let Some(step) = Self::step(cx).and_then(FirstRunStep::previous) {
            self.go(step, cx);
        }
    }

    fn body(&self, step: FirstRunStep, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let column = || div().flex().flex_col().gap(theme.spacing.lg);
        match step {
            FirstRunStep::Welcome => column()
                .child(muted(cx.t("first-run-welcome-body"), cx))
                .into_any_element(),
            FirstRunStep::Folders => column()
                .child(muted(cx.t("first-run-folders-body"), cx))
                .child(self.folders.clone())
                .into_any_element(),
            FirstRunStep::Tracker => column()
                .child(muted(cx.t("first-run-tracker-body"), cx))
                .child(self.login.clone())
                .into_any_element(),
            FirstRunStep::Done => column()
                .child(muted(cx.t("first-run-done-body"), cx))
                .into_any_element(),
        }
    }
}

impl Render for FirstRunView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let step = Self::step(cx).unwrap_or(FirstRunStep::Done);
        let (title, next): (&str, &str) = match step {
            FirstRunStep::Welcome => ("first-run-welcome", "first-run-start"),
            FirstRunStep::Folders => ("first-run-folders", "first-run-continue"),
            FirstRunStep::Tracker => {
                let signed_in = matches!(
                    self.services.read(cx).status().session,
                    SessionState::SignedIn { .. }
                );
                (
                    "first-run-tracker",
                    if signed_in {
                        "first-run-continue"
                    } else {
                        "first-run-skip"
                    },
                )
            }
            FirstRunStep::Done => ("first-run-done", "first-run-finish"),
        };
        let index = match step {
            FirstRunStep::Welcome => 0,
            FirstRunStep::Folders => 1,
            FirstRunStep::Tracker => 2,
            FirstRunStep::Done => 3,
        };
        let dots = (0..4).map(|i| {
            div()
                .h(px(4.0))
                .w(px(if i == index { 28.0 } else { 12.0 }))
                .rounded_full()
                .bg(if i <= index {
                    c.accent
                } else {
                    c.border_strong
                })
        });
        let entity = cx.entity().downgrade();
        let back = cx.entity().downgrade();
        let title: SharedString = cx.t(title);
        div()
            .size_full()
            .flex()
            .justify_center()
            .bg(c.background)
            .text_color(c.text)
            .font_family(theme.font_family.clone())
            .text_size(theme.text.body)
            .child(
                div()
                    .w(px(640.0))
                    .pt(px(72.0))
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.xl)
                    .child(div().flex().gap(px(6.0)).children(dots))
                    .child(
                        div()
                            .text_size(theme.text.display)
                            .font_weight(FontWeight::BOLD)
                            .child(title),
                    )
                    .child(self.body(step, cx))
                    .child(
                        div()
                            .flex()
                            .gap(theme.spacing.sm)
                            .child(primary_button(
                                "first-run-next",
                                cx.t(next),
                                cx,
                                move |_, _, cx| {
                                    let _ = entity.update(cx, FirstRunView::next);
                                },
                            ))
                            .when(step != FirstRunStep::Welcome, |d| {
                                d.child(ghost_button(
                                    "first-run-back",
                                    cx.t("dialog-back"),
                                    cx,
                                    move |_, _, cx| {
                                        let _ = back.update(cx, FirstRunView::back);
                                    },
                                ))
                            }),
                    ),
            )
    }
}
