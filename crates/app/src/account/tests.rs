// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sign-in against fakes only: the fake tracker, a fake secret store
//! and links handed in as the instance handoff would. No test reaches a
//! real account, and GPUI's test platform only records opened URLs.

use std::time::Duration;

use domain::product;
use gpui::{AppContext as _, TestAppContext};
use tracker::Error;

use super::*;
use crate::{
    desktop::uri::AppUri,
    services::{
        Config, Services,
        session::{FakeSecrets, SessionState},
        sync::tests::{Fixture, fixture},
        worker::Inline,
    },
};

const TOKEN: &str = "fictional-session-token-0042";

struct Harness {
    f: Fixture,
    secrets: FakeSecrets,
    services: Entity<Services>,
    worker: Inline,
    inbox: Entity<LinkInbox>,
    account: Entity<Account>,
}

fn harness(cx: &mut TestAppContext) -> Harness {
    let f = fixture();
    let secrets = FakeSecrets::default();
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(secrets.clone()),
        folders: Vec::new(),
        backup_dir: f.backups.clone(),
        debounce: Duration::ZERO,
    };
    let mut worker = None;
    let services = cx.new(|cx| {
        let (s, w) = Services::start_inline(config, cx);
        worker = w;
        s
    });
    let inbox = cx.new(|_| LinkInbox::default());
    let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
    let mut worker = worker.expect("a tracker is configured");
    // The start-up pass: signed out, nothing stored yet.
    worker.pump();
    worker.pass();
    cx.run_until_parked();
    Harness {
        f,
        secrets,
        services,
        worker,
        inbox,
        account,
    }
}

/// The state the opened authorize URL carries.
fn opened_state(cx: &TestAppContext) -> String {
    let url = cx.opened_url().expect("the browser was opened");
    assert!(url.starts_with("https://tracker.invalid/"), "{url}");
    url.rsplit_once("state=").unwrap().1.to_owned()
}

fn link(state: &str) -> String {
    format!(
        "{}://auth#access_token={TOKEN}&token_type=Bearer&state={state}",
        product::URI_SCHEME
    )
}

/// Delivers `uri` the way the instance handoff does.
fn deliver(h: &Harness, uri: &str, cx: &mut TestAppContext) {
    let uri = AppUri::parse(uri).unwrap();
    h.inbox
        .update(cx, |inbox, cx| inbox.receive(vec![uri], &[], cx));
    cx.run_until_parked();
}

fn phase(h: &Harness, cx: &TestAppContext) -> Phase {
    h.account.read_with(cx, |a, _| a.phase().clone())
}

fn problem(h: &Harness, cx: &TestAppContext) -> Option<Problem> {
    h.account.read_with(cx, |a, _| a.problem().cloned())
}

fn connect(h: &Harness, flow: LoginFlow, cx: &mut TestAppContext) -> String {
    h.account.update(cx, |a, cx| a.connect(flow, cx));
    cx.run_until_parked();
    assert_eq!(phase(h, cx), Phase::Waiting(flow));
    opened_state(cx)
}

/// Runs what the sign-in queued on the worker, then a pass.
fn settle(h: &mut Harness, cx: &mut TestAppContext) {
    cx.run_until_parked();
    h.worker.pump();
    cx.run_until_parked();
    h.worker.pump();
    h.worker.pass();
    cx.run_until_parked();
}

#[gpui::test]
fn the_link_with_the_login_state_signs_in_and_syncs(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
    let state = connect(&h, LoginFlow::Redirect, cx);
    assert!(cx.opened_url().unwrap().contains("flow=redirect"));
    assert!(h.secrets.state().token.is_none(), "nothing is kept yet");

    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert_eq!(
        phase(&h, cx),
        Phase::Done {
            name: "example-reader".into(),
            persistent: true
        }
    );
    assert_eq!(
        h.secrets.state().token.as_ref().map(AccessToken::expose),
        Some(TOKEN),
        "the token went to the secret store"
    );
    assert!(
        matches!(
            h.services.read_with(cx, |s, _| s.status().session.clone()),
            SessionState::SignedIn { .. }
        ),
        "the sync pass after it used the new token"
    );
    assert!(
        h.inbox
            .read_with(cx, |inbox, _| !inbox.has(UriTarget::Auth)),
        "the link was taken"
    );
}

#[gpui::test]
fn a_link_with_another_state_is_refused_and_the_login_keeps_waiting(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Redirect, cx);
    deliver(&h, &link("forged-state"), cx);
    assert_eq!(phase(&h, cx), Phase::Waiting(LoginFlow::Redirect));
    assert_eq!(
        problem(&h, cx),
        Some(Problem::Link(LoginError::StateMismatch))
    );
    deliver(&h, &link_without_state(), cx);
    assert_eq!(
        problem(&h, cx),
        Some(Problem::Link(LoginError::MissingState))
    );
    assert_eq!(h.secrets.state().saves, 0);

    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert!(matches!(phase(&h, cx), Phase::Done { .. }));
    assert_eq!(problem(&h, cx), None);
}

fn link_without_state() -> String {
    format!("{}://auth#access_token={TOKEN}", product::URI_SCHEME)
}

#[gpui::test]
fn a_link_with_no_login_started_is_refused(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    deliver(&h, &link("anything"), cx);
    settle(&mut h, cx);
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert_eq!(problem(&h, cx), Some(Problem::NotPending));
    assert_eq!(h.secrets.state().saves, 0);
}

#[gpui::test]
fn cancel_ends_the_login_and_a_late_link_is_refused(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Redirect, cx);
    h.account.update(cx, super::Account::cancel);
    assert_eq!(phase(&h, cx), Phase::Idle);
    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::NotPending));
    assert_eq!(h.secrets.state().saves, 0);
}

#[gpui::test]
fn the_login_times_out(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Redirect, cx);
    cx.executor()
        .advance_clock(LOGIN_TTL.checked_sub(Duration::from_secs(1)).unwrap());
    cx.run_until_parked();
    assert_eq!(phase(&h, cx), Phase::Waiting(LoginFlow::Redirect));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert_eq!(problem(&h, cx), Some(Problem::TimedOut));
    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert_eq!(h.secrets.state().saves, 0, "a late link signs nothing in");
}

#[gpui::test]
fn the_tracker_refusing_its_own_link_ends_the_login(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Redirect, cx);
    let denied = format!(
        "{}://auth#error=access_denied&state={state}",
        product::URI_SCHEME
    );
    deliver(&h, &denied, cx);
    settle(&mut h, cx);
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert!(matches!(
        problem(&h, cx),
        Some(Problem::Link(LoginError::Denied(_)))
    ));
}

#[gpui::test]
fn a_pasted_code_shows_its_account_before_it_is_kept(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    connect(&h, LoginFlow::Pin, cx);
    assert!(cx.opened_url().unwrap().contains("flow=pin"));
    h.account
        .update(cx, |a, cx| a.paste(&format!("  {TOKEN}\n"), cx));
    settle(&mut h, cx);
    assert_eq!(
        phase(&h, cx),
        Phase::Confirm {
            name: "example-reader".into()
        }
    );
    assert_eq!(h.secrets.state().saves, 0, "nothing is kept before confirm");

    h.account.update(cx, super::Account::confirm);
    settle(&mut h, cx);
    assert!(matches!(phase(&h, cx), Phase::Done { .. }));
    assert_eq!(h.secrets.state().saves, 1);
}

#[gpui::test]
fn a_pasted_link_is_checked_like_a_received_one(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Pin, cx);
    h.account.update(cx, |a, cx| a.paste(&link("forged"), cx));
    settle(&mut h, cx);
    assert_eq!(
        problem(&h, cx),
        Some(Problem::Link(LoginError::StateMismatch))
    );
    h.account.update(cx, |a, cx| a.paste(&link(&state), cx));
    settle(&mut h, cx);
    assert!(
        matches!(phase(&h, cx), Phase::Done { .. }),
        "a link carries the state, so it needs no confirmation"
    );
}

#[gpui::test]
fn a_bad_code_or_a_refused_token_signs_nothing_in(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    connect(&h, LoginFlow::Pin, cx);
    h.account.update(cx, |a, cx| a.paste("short", cx));
    assert!(matches!(
        problem(&h, cx),
        Some(Problem::Link(LoginError::BadToken(_)))
    ));
    assert_eq!(phase(&h, cx), Phase::Waiting(LoginFlow::Pin));

    h.f.fake.fail_next(Error::Unauthorized);
    h.account.update(cx, |a, cx| a.paste(TOKEN, cx));
    settle(&mut h, cx);
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert_eq!(problem(&h, cx), Some(Problem::Refused));

    connect(&h, LoginFlow::Pin, cx);
    h.f.fake.set_offline(true);
    h.account.update(cx, |a, cx| a.paste(TOKEN, cx));
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::Offline));
    assert_eq!(h.secrets.state().saves, 0);
}

#[gpui::test]
fn without_a_secret_service_the_user_is_told(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    h.secrets.state().memory_only = true;
    let state = connect(&h, LoginFlow::Redirect, cx);
    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert!(matches!(
        phase(&h, cx),
        Phase::Done {
            persistent: false,
            ..
        }
    ));
}

#[gpui::test]
fn sign_out_removes_the_token_from_the_secret_store(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Redirect, cx);
    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert!(h.secrets.state().token.is_some());

    h.account.update(cx, super::Account::sign_out);
    assert_eq!(phase(&h, cx), Phase::SigningOut);
    settle(&mut h, cx);
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert_eq!(problem(&h, cx), None);
    assert!(h.secrets.state().token.is_none());
    assert_eq!(h.secrets.state().deletes, 1);
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
}

#[gpui::test]
fn a_sign_out_the_store_could_not_finish_is_reported(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    let state = connect(&h, LoginFlow::Redirect, cx);
    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    h.secrets.state().fail_delete = true;
    h.account.update(cx, super::Account::sign_out);
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::SignOutIncomplete));
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut,
        "this session ends anyway"
    );
}

#[gpui::test]
fn without_a_tracker_sign_in_is_unavailable(cx: &mut TestAppContext) {
    let services = cx.new(|_| Services::detached());
    let inbox = cx.new(|_| LinkInbox::default());
    let account = cx.new(|cx| Account::new(services, &inbox, cx));
    account.update(cx, |a, cx| a.connect(LoginFlow::Redirect, cx));
    assert_eq!(cx.opened_url(), None);
    account.read_with(cx, |a, _| {
        assert_eq!(a.phase(), &Phase::Idle);
        assert_eq!(a.problem(), Some(&Problem::Unavailable));
    });
}
