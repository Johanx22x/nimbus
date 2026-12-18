// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker account panel: connect, the paste fallback, the account
//! check, sign out. The login screen shows it, and so do the settings
//! screen's Tracker section and the first run. The flow itself is
//! [`Account`].

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, prelude::FluentBuilder as _,
};
use tracker::{
    LoginFlow, TitleLanguage,
    login::MAX_URI_LEN,
    secret::{StoreStatus, Unavailable},
};

use super::{
    ghost_button,
    input::{FieldEvent, TextField},
    muted, primary_button,
};
use crate::{
    account::{Account, Phase, problem_text},
    i18n::Translate,
    prefs::Prefs,
    services::{Services, session::SessionState},
    theme::Theme,
};

/// The account panel.
pub struct LoginView {
    account: Entity<Account>,
    services: Entity<Services>,
    field: Entity<TextField>,
    last_phase: Phase,
}

impl LoginView {
    /// A panel for `account`.
    pub fn new(
        account: Entity<Account>,
        services: Entity<Services>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&account, |this: &mut Self, account, cx| {
            // Whatever the sign-in did, a pasted code is not kept around.
            let phase = account.read(cx).phase().clone();
            if phase != this.last_phase {
                this.field.update(cx, TextField::clear);
                this.last_phase = phase;
            }
            cx.notify();
        })
        .detach();
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        // The first run ending changes what the panel shows.
        cx.observe_global::<Prefs>(|_, cx| cx.notify()).detach();
        let field =
            cx.new(|cx| TextField::new(cx.t("login-paste-placeholder"), MAX_URI_LEN, cx).masked());
        cx.subscribe(&field, |this, _, event, cx| match event {
            FieldEvent::Submit => this.submit(cx),
            FieldEvent::Cancel => {
                this.field.update(cx, TextField::clear);
                this.account.update(cx, Account::cancel);
            }
            FieldEvent::Changed => {}
        })
        .detach();
        Self {
            account,
            services,
            field,
            last_phase: Phase::Idle,
        }
    }

    /// The paste field, for tests.
    #[must_use]
    pub fn field(&self) -> &Entity<TextField> {
        &self.field
    }

    /// Hands the pasted text to the account flow and wipes the field.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let pasted = zeroize::Zeroizing::new(self.field.read(cx).text().to_owned());
        if pasted.trim().is_empty() {
            return;
        }
        self.account.update(cx, |a, cx| a.paste(&pasted, cx));
        self.field.update(cx, TextField::clear);
    }

    fn connect_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let (a, b) = (self.account.clone(), self.account.clone());
        div()
            .flex()
            .gap(theme.spacing.sm)
            .child(primary_button(
                "login-connect",
                cx.t("login-connect"),
                cx,
                move |_, _, cx| a.update(cx, |a, cx| a.connect(LoginFlow::Redirect, cx)),
            ))
            .child(ghost_button(
                "login-use-code",
                cx.t("login-use-code"),
                cx,
                move |_, _, cx| b.update(cx, |a, cx| a.connect(LoginFlow::Pin, cx)),
            ))
    }

    fn waiting(&self, flow: LoginFlow, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let (cancel, other, submit) = (
            self.account.clone(),
            self.account.clone(),
            cx.entity().downgrade(),
        );
        let (note, other_id, other_label, other_flow) = match flow {
            LoginFlow::Redirect => (
                "login-waiting",
                "login-use-code",
                "login-use-code",
                LoginFlow::Pin,
            ),
            LoginFlow::Pin => (
                "login-waiting-code",
                "login-open-again",
                "login-open-again",
                LoginFlow::Pin,
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(muted(cx.t(note), cx))
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(div().flex_1().child(self.field.clone()))
                    .child(primary_button(
                        "login-paste-submit",
                        cx.t("login-paste-submit"),
                        cx,
                        move |_, _, cx| {
                            let _ = submit.update(cx, LoginView::submit);
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(ghost_button(
                        other_id,
                        cx.t(other_label),
                        cx,
                        move |_, _, cx| other.update(cx, |a, cx| a.connect(other_flow, cx)),
                    ))
                    .child(ghost_button(
                        "login-cancel",
                        cx.t("dialog-cancel"),
                        cx,
                        move |_, _, cx| cancel.update(cx, Account::cancel),
                    )),
            )
    }

    fn signed_in(
        &self,
        name: &str,
        note: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let account = self.account.clone();
        let mut args = FluentArgs::new();
        args.set("name", name.to_owned());
        // Read-only: the app follows the account's own setting. Not on
        // the first-run step, where the panel only connects.
        let titles = self
            .services
            .read(cx)
            .account_title_language()
            .filter(|_| Prefs::settings(cx).first_run.is_none())
            .map(|language| {
                let mut args = FluentArgs::new();
                args.set("language", cx.t(title_language_label(language)).to_string());
                cx.t_args("login-title-language", &args)
            });
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(
                div()
                    .text_color(theme.colors.text)
                    .child(cx.t_args("login-signed-in", &args)),
            )
            .when_some(titles, |d, titles| {
                d.child(
                    div()
                        .debug_selector(|| "login-title-language".into())
                        .child(muted(titles, cx)),
                )
            })
            .when_some(note, |d, note| {
                d.child(
                    div()
                        .debug_selector(|| "login-store-note".into())
                        .child(muted(cx.t(note), cx)),
                )
            })
            .child(div().flex().child(ghost_button(
                "login-sign-out",
                cx.t("login-sign-out"),
                cx,
                move |_, _, cx| account.update(cx, Account::sign_out),
            )))
    }

    fn body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let phase = self.account.read(cx).phase().clone();
        let session = self.services.read(cx).status().session.clone();
        match phase {
            Phase::Waiting(flow) => self.waiting(flow, cx).into_any_element(),
            Phase::Checking => muted(cx.t("login-checking"), cx).into_any_element(),
            Phase::Saving => muted(cx.t("login-saving"), cx).into_any_element(),
            Phase::SigningOut => muted(cx.t("login-signing-out"), cx).into_any_element(),
            Phase::Confirm { name } => {
                let theme = Theme::get(cx);
                let (yes, no) = (self.account.clone(), self.account.clone());
                let mut args = FluentArgs::new();
                args.set("name", name);
                div()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.md)
                    .child(cx.t_args("login-confirm-question", &args))
                    .child(
                        div()
                            .flex()
                            .gap(theme.spacing.sm)
                            .child(primary_button(
                                "login-confirm",
                                cx.t("list-confirm"),
                                cx,
                                move |_, _, cx| {
                                    yes.update(cx, Account::confirm);
                                },
                            ))
                            .child(ghost_button(
                                "login-cancel",
                                cx.t("dialog-cancel"),
                                cx,
                                move |_, _, cx| {
                                    no.update(cx, Account::cancel);
                                },
                            )),
                    )
                    .into_any_element()
            }
            Phase::Idle | Phase::Done { .. } => {
                let note = match &phase {
                    Phase::Done { stored, .. } => store_note(stored),
                    _ => None,
                };
                // The session decides; a finished sign-in only fills in
                // the name until its first pass has run.
                match (session, phase) {
                    (SessionState::SignedIn { name }, _)
                    | (SessionState::Unknown, Phase::Done { name, .. }) => {
                        self.signed_in(&name, note, cx).into_any_element()
                    }
                    (SessionState::Unverified, _) => {
                        let theme = Theme::get(cx);
                        let account = self.account.clone();
                        div()
                            .flex()
                            .flex_col()
                            .gap(theme.spacing.md)
                            .child(muted(cx.t("login-unverified"), cx))
                            .child(div().flex().child(ghost_button(
                                "login-sign-out",
                                cx.t("login-sign-out"),
                                cx,
                                move |_, _, cx| {
                                    account.update(cx, Account::sign_out);
                                },
                            )))
                            .into_any_element()
                    }
                    (session, _) => {
                        let theme = Theme::get(cx);
                        let note = if session == SessionState::Expired {
                            "login-expired"
                        } else {
                            "login-signed-out"
                        };
                        div()
                            .flex()
                            .flex_col()
                            .gap(theme.spacing.md)
                            .child(muted(cx.t(note), cx))
                            .child(self.connect_buttons(cx))
                            .into_any_element()
                    }
                }
            }
        }
    }
}

/// The message id naming `language`.
fn title_language_label(language: TitleLanguage) -> &'static str {
    match language {
        TitleLanguage::English => "title-language-english",
        TitleLanguage::Romaji => "title-language-romaji",
        TitleLanguage::Native => "title-language-native",
    }
}

/// What to say about where a new token went: nothing when it is in the
/// secret store.
fn store_note(stored: &StoreStatus) -> Option<&'static str> {
    match stored {
        StoreStatus::Persistent => None,
        StoreStatus::MemoryOnly(Unavailable::NoService) => Some("login-memory-only"),
        // The store is there but refused: an older token may still be in
        // it, and would load at the next start.
        StoreStatus::MemoryOnly(Unavailable::Locked | Unavailable::Failed(_)) => {
            Some("login-not-saved")
        }
    }
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let problem: Option<SharedString> =
            self.account.read(cx).problem().map(|p| problem_text(p, cx));
        let account = self.account.clone();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(self.body(cx))
            .when_some(problem, |d, text| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme.spacing.md)
                        .child(
                            div()
                                .debug_selector(|| "login-problem".into())
                                .text_size(theme.text.small)
                                .text_color(theme.colors.accent)
                                .child(text),
                        )
                        .child(ghost_button(
                            "login-dismiss",
                            cx.t("notice-dismiss"),
                            cx,
                            move |_, _, cx| {
                                account.update(cx, Account::dismiss);
                            },
                        )),
                )
            })
    }
}

use gpui::InteractiveElement as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_save_is_told_apart_from_no_store() {
        assert_eq!(store_note(&StoreStatus::Persistent), None);
        assert_eq!(
            store_note(&StoreStatus::MemoryOnly(Unavailable::NoService)),
            Some("login-memory-only")
        );
        assert_eq!(
            store_note(&StoreStatus::MemoryOnly(Unavailable::Locked)),
            Some("login-not-saved")
        );
        assert_eq!(
            store_note(&StoreStatus::MemoryOnly(Unavailable::Failed(
                "broken".into()
            ))),
            Some("login-not-saved")
        );
    }
}
