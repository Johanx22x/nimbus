// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The first run: welcome, library folders, the tracker (optional), done.
//! It shows only when there was no settings file at start, and the step
//! is saved, so a restart resumes where the user left off.

use gpui::{
    Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px, relative,
};

use super::{folders::FoldersView, ghost_button, login::LoginView, primary_button};

/// The width of the first run's column.
const COLUMN: Pixels = px(640.0);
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
    /// The screen's scroll, when the window is too short for a step.
    scroll: gpui::ScrollHandle,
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
            scroll: gpui::ScrollHandle::new(),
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
        // The step's text: 15 px on 1.5 lines, a comfortable measure.
        let lead = |key: &str, cx: &Context<Self>| {
            div()
                .max_w(px(520.0))
                .text_size(theme.text.base)
                .line_height(relative(theme.line.base))
                .text_color(theme.colors.text_sub)
                .child(cx.t(key))
        };
        match step {
            FirstRunStep::Welcome => column()
                .child(lead("first-run-welcome-body", cx))
                .into_any_element(),
            FirstRunStep::Folders => column()
                .child(lead("first-run-folders-body", cx))
                .child(self.folders.clone())
                .into_any_element(),
            FirstRunStep::Tracker => column()
                .child(lead("first-run-tracker-body", cx))
                .child(self.login.clone())
                .into_any_element(),
            FirstRunStep::Done => column()
                .child(lead("first-run-done-body", cx))
                .into_any_element(),
        }
    }
}

impl Render for FirstRunView {
    #[allow(clippy::too_many_lines)] // The step, then its footer.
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
        let brand = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(26.0))
                    .rounded(px(8.0))
                    .bg(gpui::linear_gradient(
                        135.0,
                        gpui::linear_color_stop(c.accent_hover, 0.0),
                        gpui::linear_color_stop(c.accent, 1.0),
                    )),
            )
            .child(
                div()
                    .text_size(px(20.0))
                    .font_weight(theme.weights.heavy)
                    .text_color(c.text)
                    .child(cx.t("first-run-brand")),
            );
        let step_body = div()
            .debug_selector(|| "first-run-step".into())
            .w_full()
            .max_w(COLUMN)
            .flex()
            .flex_col()
            .gap(theme.spacing.xl)
            .child(brand)
            .child(div().flex().gap(px(6.0)).children(dots))
            .child(
                div()
                    .font_family(theme.display_family.clone())
                    .text_size(theme.text.display)
                    .font_weight(theme.weights.heavy)
                    .line_height(relative(theme.line.tight))
                    .child(title),
            )
            .child(self.body(step, cx));
        // The actions stay at the bottom of the window, so Continue is
        // in reach however long the step is: Back on the left, the main
        // action on the right.
        let footer = div()
            .flex_none()
            .w_full()
            .px(theme.spacing.xl)
            .py(theme.spacing.lg)
            .border_t_1()
            .border_color(c.border)
            .bg(c.background)
            .flex()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "first-run-actions".into())
                    .w_full()
                    .max_w(COLUMN)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme.spacing.sm)
                    .child(div().when(step != FirstRunStep::Welcome, |d| {
                        d.child(ghost_button(
                            "first-run-back",
                            cx.t("dialog-back"),
                            cx,
                            move |_, _, cx| {
                                let _ = back.update(cx, FirstRunView::back);
                            },
                        ))
                    }))
                    .child(primary_button(
                        "first-run-next",
                        cx.t(next),
                        cx,
                        move |_, _, cx| {
                            let _ = entity.update(cx, FirstRunView::next);
                        },
                    )),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c.background)
            .text_color(c.text)
            .font_family(theme.font_family.clone())
            .text_size(theme.text.body)
            .child(super::scrollbar::scrollbar(
                "first-run-scroll",
                &self.scroll,
                div()
                    .id("first-run-scroll")
                    .debug_selector(|| "first-run-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .min_h_full()
                            .w_full()
                            .px(theme.spacing.xl)
                            .py(px(48.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .child(step_body),
                    ),
            ))
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Bounds, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::{links::LinkInbox, services::Services};

    fn open(step: FirstRunStep, cx: &mut TestAppContext) -> &mut VisualTestContext {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| Prefs::update(cx, |s| s.first_run = Some(step)));
        let services = cx.new(|_| Services::detached());
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let inbox = cx.new(|_| LinkInbox::default());
            let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
            let login = cx.new(|cx| LoginView::new(account.clone(), services.clone(), cx));
            let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
            FirstRunView::new(services, account, folders, login, cx)
        });
        cx
    }

    fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    #[gpui::test]
    fn on_a_wide_window_the_step_is_centred(cx: &mut TestAppContext) {
        let cx = open(FirstRunStep::Tracker, cx);
        cx.simulate_resize(size(px(2560.0), px(1440.0)));
        for selector in ["first-run-step", "first-run-actions"] {
            let b = drawn(cx, selector);
            assert!(b.size.width <= COLUMN + px(0.5), "{selector} {b:?}");
            let (left, right) = (b.left(), px(2560.0) - b.right());
            assert!(
                (left - right).abs() <= px(1.0),
                "{selector} {left:?} {right:?}"
            );
        }
        let step = drawn(cx, "first-run-step");
        let (top, bottom) = (
            step.top(),
            drawn(cx, "first-run-actions").top() - step.bottom(),
        );
        assert!(
            top > px(100.0) && bottom > px(100.0),
            "centred down the window too"
        );
    }

    #[gpui::test]
    fn at_the_smallest_window_continue_stays_in_reach(cx: &mut TestAppContext) {
        let cx = open(FirstRunStep::Tracker, cx);
        cx.simulate_resize(size(px(880.0), px(600.0)));
        let next = drawn(cx, "first-run-next");
        assert!(
            next.bottom() <= px(600.0) && next.top() >= px(0.0),
            "{next:?}"
        );
        assert!(next.right() <= px(880.0));
        let step = drawn(cx, "first-run-step");
        assert!(
            step.left() >= px(0.0) && step.right() <= px(880.0),
            "{step:?}"
        );
        // Even on the step with the most in it, at the least height.
        cx.update(|_, cx| Prefs::update(cx, |s| s.first_run = Some(FirstRunStep::Folders)));
        cx.simulate_resize(size(px(880.0), px(400.0)));
        let next = drawn(cx, "first-run-next");
        assert!(next.bottom() <= px(400.0), "{next:?}");
    }
}
