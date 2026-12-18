// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Signing in to the tracker and out again (ADR 0006).
//!
//! 1. [`Account::connect`] starts a [`PendingLogin`], whose one-shot state
//!    goes into the tracker's authorize URL, and opens that URL in the
//!    browser. GPUI opens it with `xdg-open`, or the `OpenURI` portal when
//!    that fails.
//! 2. The browser hands the `teno://auth` link to the running instance,
//!    which puts it in the [`LinkInbox`]. The account takes it from there
//!    and checks it against the pending login: shape, deadline and state.
//!    The PIN fallback takes a pasted code, or the whole link, instead.
//! 3. The tracker is asked whose token it is. A pasted bare code carries
//!    no state, so its account name is shown for the user to confirm.
//! 4. The sync worker keeps the token in the secret store, never in a
//!    file, and [`Services::sync_now`] starts a pass with it.
//!
//! A login waits [`LOGIN_TTL`] at most. A link that arrives with no login
//! pending, or with another login's state, is refused and the pending
//! login, if any, keeps waiting: a forged link cannot cancel it.

use std::time::Instant;

use gpui::{App, Context, Entity, Task};
use tracker::{
    AccessToken, LoginFlow,
    login::{LOGIN_TTL, LoginError, PendingLogin, RedirectTarget},
    secret::StoreStatus,
};

use crate::{
    desktop::uri::UriTarget,
    links::{LinkEvent, LinkInbox},
    prefs::Prefs,
    services::{Services, session::SessionState},
};

/// Where the sign-in stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Nothing in progress.
    Idle,
    /// The browser was opened; waiting for the link or a pasted code.
    Waiting(LoginFlow),
    /// Asking the tracker whose token it is.
    Checking,
    /// A pasted code belongs to this account: sign in as it?
    Confirm {
        /// The account name.
        name: String,
    },
    /// The token is being stored.
    Saving,
    /// Signed in, until the session says otherwise: the account panel
    /// follows the session state, and this phase only adds where the
    /// token went. It ends when the session expires or signs out.
    Done {
        /// The account name.
        name: String,
        /// Where the token went.
        stored: StoreStatus,
    },
    /// The token is being removed.
    SigningOut,
}

/// What went wrong, for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// No tracker, or no library database to keep the session with.
    Unavailable,
    /// This build has no registered client for the flow.
    NoClient,
    /// The system's random source failed.
    Random,
    /// The login waited longer than [`LOGIN_TTL`].
    TimedOut,
    /// A link arrived, but no sign-in was started here.
    NotPending,
    /// The link or code was refused.
    Link(LoginError),
    /// The tracker does not accept the token.
    Refused,
    /// The tracker cannot be reached.
    Offline,
    /// Another tracker error, as text. Never carries the token.
    Tracker(String),
    /// The secret store could not be reached, so a stored token may
    /// remain. This session is signed out anyway.
    SignOutIncomplete,
    /// As [`Problem::SignOutIncomplete`], and the settings could not note
    /// it either: the next start will load the token again.
    SignOutForgotten,
}

/// The sign-in flow. One per window; the login screen, the settings
/// screen and the first run all show it.
pub struct Account {
    services: Entity<Services>,
    phase: Phase,
    problem: Option<Problem>,
    pending: Option<PendingLogin>,
    /// A pasted code waiting for the user's confirmation.
    held: Option<AccessToken>,
    timeout: Option<Task<()>>,
    task: Option<Task<()>>,
}

impl Account {
    /// An account flow that takes its links from `inbox`.
    pub fn new(
        services: Entity<Services>,
        inbox: &Entity<LinkInbox>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&services, |this, services, cx| {
            let status = services.read(cx).status();
            let session = status.session.clone();
            // A later pass, or a restart, finished the sign-out. Only a
            // signed-out status the worker sent after it handled the
            // sign-out says so: one from a pass still running before it
            // says nothing about the removal.
            if this.phase != Phase::SigningOut
                && session == SessionState::SignedOut
                && !status.sign_out_pending
            {
                remember_sign_out(false, cx);
            }
            if matches!(this.phase, Phase::Done { .. })
                && matches!(session, SessionState::Expired | SessionState::SignedOut)
            {
                this.set(Phase::Idle, this.problem.clone(), cx);
            }
        })
        .detach();
        cx.subscribe(inbox, |this, inbox, event: &LinkEvent, cx| {
            if *event == LinkEvent::Arrived(UriTarget::Auth)
                && let Some(link) = inbox.update(cx, |inbox, cx| inbox.take(UriTarget::Auth, cx))
            {
                this.receive_link(link.expose(), cx);
            }
        })
        .detach();
        Self {
            services,
            phase: Phase::Idle,
            problem: None,
            pending: None,
            held: None,
            timeout: None,
            task: None,
        }
    }

    /// Where the sign-in stands.
    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The problem to show, if any.
    #[must_use]
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    fn set(&mut self, phase: Phase, problem: Option<Problem>, cx: &mut Context<Self>) {
        self.phase = phase;
        self.problem = problem;
        cx.notify();
    }

    /// Drops whatever is in progress.
    fn reset(&mut self) {
        self.pending = None;
        self.held = None;
        self.timeout = None;
        self.task = None;
    }

    /// Starts a sign-in and opens the tracker's page in the browser.
    /// [`LoginFlow::Pin`] opens the page that shows a code to paste.
    pub fn connect(&mut self, flow: LoginFlow, cx: &mut Context<Self>) {
        self.reset();
        let Some(tracker) = self.services.read(cx).tracker().cloned() else {
            return self.set(Phase::Idle, Some(Problem::Unavailable), cx);
        };
        let Ok(pending) = PendingLogin::start(Instant::now()) else {
            return self.set(Phase::Idle, Some(Problem::Random), cx);
        };
        let Some(url) = tracker.authorize_url(flow, pending.state()) else {
            return self.set(Phase::Idle, Some(Problem::NoClient), cx);
        };
        cx.open_url(&url);
        self.pending = Some(pending);
        self.arm_timeout(cx);
        self.set(Phase::Waiting(flow), None, cx);
    }

    /// Ends the login after [`LOGIN_TTL`]: a pending login, or a pasted
    /// code waiting for confirmation, never waits for ever.
    fn arm_timeout(&mut self, cx: &mut Context<Self>) {
        self.timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOGIN_TTL).await;
            let _ = this.update(cx, Account::time_out);
        }));
    }

    /// Cancels a sign-in that is in progress, and leaves a finished one
    /// alone: for leaving the first run's tracker step.
    pub fn abandon(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.phase,
            Phase::Waiting(_) | Phase::Checking | Phase::Confirm { .. }
        ) {
            self.cancel(cx);
        }
    }

    /// Stops the sign-in in progress. A link arriving later is refused.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.reset();
        self.set(Phase::Idle, None, cx);
    }

    fn time_out(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.held.is_some() {
            self.reset();
            self.set(Phase::Idle, Some(Problem::TimedOut), cx);
        }
    }

    /// Handles a `teno://auth` link from the instance handoff.
    pub fn receive_link(&mut self, uri: &str, cx: &mut Context<Self>) {
        let Some(pending) = &mut self.pending else {
            self.problem = Some(Problem::NotPending);
            cx.notify();
            return;
        };
        let result = pending
            .finish(uri, RedirectTarget::app(), Instant::now())
            .map(|r| r.access_token);
        self.finished(result, false, cx);
    }

    /// Takes what the user pasted: the code from the tracker's page, or
    /// the whole sign-in link copied from the browser.
    pub fn paste(&mut self, pasted: &str, cx: &mut Context<Self>) {
        let Some(pending) = &mut self.pending else {
            self.problem = Some(Problem::NotPending);
            cx.notify();
            return;
        };
        // A whole link carries the state; a bare code does not, so its
        // account is confirmed before it is kept (ADR 0006).
        let bare = !pasted.contains("://");
        let result = pending.finish_paste(pasted, RedirectTarget::app(), Instant::now());
        self.finished(result, bare, cx);
    }

    fn finished(
        &mut self,
        result: Result<AccessToken, LoginError>,
        confirm: bool,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(token) => self.check(token, confirm, cx),
            // The login is over: the tracker said no, or time ran out.
            Err(e @ LoginError::Denied(_)) => {
                self.reset();
                self.set(Phase::Idle, Some(Problem::Link(e)), cx);
            }
            Err(LoginError::LoginExpired) => {
                self.reset();
                self.set(Phase::Idle, Some(Problem::TimedOut), cx);
            }
            Err(LoginError::NoLoginPending) => {
                self.problem = Some(Problem::NotPending);
                cx.notify();
            }
            // Anything else leaves the login waiting for the real link.
            Err(e) => {
                self.problem = Some(Problem::Link(e));
                cx.notify();
            }
        }
    }

    /// Asks the tracker whose token it is, off the UI thread.
    fn check(&mut self, token: AccessToken, confirm: bool, cx: &mut Context<Self>) {
        self.reset();
        let Some(tracker) = self.services.read(cx).tracker().cloned() else {
            return self.set(Phase::Idle, Some(Problem::Unavailable), cx);
        };
        let asked = cx
            .background_executor()
            .spawn(async move { tracker.viewer(&token).map(|v| (v.name, token)) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let answer = asked.await;
            let _ = this.update(cx, |this, cx| match answer {
                Ok((name, token)) if confirm => {
                    this.held = Some(token);
                    this.arm_timeout(cx);
                    this.set(Phase::Confirm { name }, None, cx);
                }
                Ok((name, token)) => this.save(token, name, cx),
                Err(e) => {
                    let problem = if e.needs_login() {
                        Problem::Refused
                    } else if e.is_transient() {
                        Problem::Offline
                    } else {
                        Problem::Tracker(e.to_string())
                    };
                    this.set(Phase::Idle, Some(problem), cx);
                }
            });
        }));
        self.set(Phase::Checking, None, cx);
    }

    /// Signs in with the pasted code after its account was shown.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        let (Phase::Confirm { name }, Some(token)) = (&self.phase, self.held.take()) else {
            return;
        };
        let name = name.clone();
        self.timeout = None;
        self.save(token, name, cx);
    }

    fn save(&mut self, token: AccessToken, name: String, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let Some(reply) = services.read(cx).sign_in(token) else {
            return self.set(Phase::Idle, Some(Problem::Unavailable), cx);
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let stored = reply.recv().await;
            let _ = this.update(cx, |this, cx| match stored {
                Ok(stored) => {
                    remember_sign_out(false, cx);
                    services.read(cx).sync_now();
                    this.set(Phase::Done { name, stored }, None, cx);
                }
                Err(_) => this.set(Phase::Idle, Some(Problem::Unavailable), cx),
            });
        }));
        self.set(Phase::Saving, None, cx);
    }

    /// Removes the token from the secret store and ends the session.
    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.reset();
        // Noted before the attempt: if the store cannot remove the token,
        // the next start must not load it.
        let noted = remember_sign_out(true, cx);
        let Some(reply) = self.services.read(cx).sign_out() else {
            return self.set(Phase::Idle, Some(Problem::Unavailable), cx);
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let removed = reply.recv().await;
            let _ = this.update(cx, |this, cx| {
                let problem = match removed {
                    Ok(Ok(())) => {
                        remember_sign_out(false, cx);
                        None
                    }
                    // Noted again: anything that cleared it meanwhile
                    // did not know the removal would fail.
                    Ok(Err(_)) if noted && remember_sign_out(true, cx) => {
                        Some(Problem::SignOutIncomplete)
                    }
                    Ok(Err(_)) => Some(Problem::SignOutForgotten),
                    Err(_) => Some(Problem::Unavailable),
                };
                this.set(Phase::Idle, problem, cx);
            });
        }));
        self.set(Phase::SigningOut, None, cx);
    }

    /// Clears the problem line.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        cx.notify();
    }
}

/// Notes in the settings, which never hold the token, that a sign-out is
/// not finished, and says whether the note was saved. Does nothing
/// without the settings global (some tests).
fn remember_sign_out(pending: bool, cx: &mut App) -> bool {
    if cx.try_global::<Prefs>().is_none() {
        return true;
    }
    if Prefs::settings(cx).tracker.signed_out == pending && !pending {
        return true;
    }
    Prefs::record_required(cx, |s| s.tracker.signed_out = pending)
}

/// The text of a problem.
#[must_use]
pub fn problem_text(problem: &Problem, cx: &App) -> gpui::SharedString {
    use crate::i18n::Translate as _;
    let id = match problem {
        Problem::Unavailable => "login-error-unavailable",
        Problem::NoClient => "login-error-no-client",
        Problem::Random => "login-error-random",
        Problem::TimedOut | Problem::Link(LoginError::LoginExpired) => "login-error-timeout",
        Problem::NotPending | Problem::Link(LoginError::NoLoginPending) => {
            "login-error-not-pending"
        }
        Problem::Link(LoginError::Denied(_)) => "login-error-denied",
        Problem::Link(LoginError::StateMismatch | LoginError::MissingState) => "login-error-state",
        Problem::Link(
            LoginError::BadToken(_)
            | LoginError::MissingToken
            | LoginError::WrongTokenType
            | LoginError::BadExpiresIn,
        ) => "login-error-bad-code",
        Problem::Link(_) => "login-error-bad-link",
        Problem::Refused => "login-error-refused",
        Problem::Offline => "login-error-offline",
        Problem::Tracker(detail) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("detail", detail.clone());
            return cx.t_args("login-error-other", &args);
        }
        Problem::SignOutIncomplete => "login-error-sign-out",
        Problem::SignOutForgotten => {
            return format!(
                "{} {}",
                cx.t("login-error-sign-out"),
                cx.t("login-error-sign-out-forgotten")
            )
            .into();
        }
    };
    cx.t(id)
}

#[cfg(test)]
mod tests;
