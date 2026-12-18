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
    cx.update(|cx| {
        if cx.try_global::<Prefs>().is_none() {
            cx.set_global(Prefs::new(crate::settings::SettingsStore::memory()));
        }
    });
    restart(fixture(), FakeSecrets::default(), cx)
}

/// Starts the services over `f` and `secrets`, as an app start does: the
/// sign-out note comes from the settings.
fn restart(f: Fixture, secrets: FakeSecrets, cx: &mut TestAppContext) -> Harness {
    let signed_out = cx.update(|cx| Prefs::settings(cx).tracker.signed_out);
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(secrets.clone()),
        folders: Vec::new(),
        backup_dir: f.backups.clone(),
        debounce: Duration::ZERO,
        signed_out,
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
            stored: StoreStatus::Persistent,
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
            stored: StoreStatus::MemoryOnly(_),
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

fn signed_out_noted(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| Prefs::settings(cx).tracker.signed_out)
}

fn signed_in(h: &mut Harness, cx: &mut TestAppContext) {
    let state = connect(h, LoginFlow::Redirect, cx);
    deliver(h, &link(&state), cx);
    settle(h, cx);
    assert!(matches!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedIn { .. }
    ));
}

#[gpui::test]
fn a_restart_after_a_failed_sign_out_stays_signed_out_until_the_token_is_gone(
    cx: &mut TestAppContext,
) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    h.secrets.state().fail_delete = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert!(h.secrets.state().token.is_some(), "the store kept it");
    assert!(signed_out_noted(cx), "the settings note it");

    // The next start: the token is still stored, and must not load.
    let Harness { f, secrets, .. } = h;
    let deletes = secrets.state().deletes;
    let mut h = restart(f, secrets, cx);
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
    assert!(
        h.secrets.state().deletes > deletes,
        "the removal was retried"
    );
    assert!(signed_out_noted(cx), "still not removed: still noted");

    // The keyring works again: the next pass removes it and the note goes.
    h.secrets.state().fail_delete = false;
    h.worker.pass();
    cx.run_until_parked();
    assert!(h.secrets.state().token.is_none());
    assert!(!signed_out_noted(cx));
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
}

#[gpui::test]
fn a_new_sign_in_clears_the_sign_out_note(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    h.secrets.state().fail_delete = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert!(signed_out_noted(cx));
    signed_in(&mut h, cx);
    assert!(!signed_out_noted(cx));
}

#[gpui::test]
fn cancel_or_sign_out_while_checking_keeps_nothing(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    connect(&h, LoginFlow::Pin, cx);
    h.account.update(cx, |a, cx| a.paste(TOKEN, cx));
    assert_eq!(phase(&h, cx), Phase::Checking);
    h.account.update(cx, Account::cancel);
    settle(&mut h, cx);
    assert_eq!(phase(&h, cx), Phase::Idle, "the answer was dropped");

    let state = connect(&h, LoginFlow::Redirect, cx);
    h.account
        .update(cx, |a, cx| a.receive_link(&link(&state), cx));
    assert_eq!(phase(&h, cx), Phase::Checking);
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert_eq!(h.secrets.state().saves, 0, "the checked token was not kept");
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
}

#[gpui::test]
fn a_finished_sign_in_gives_way_when_the_session_expires(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    assert!(matches!(phase(&h, cx), Phase::Done { .. }));
    // The tracker stops taking the token.
    h.f.fake.fail_next(Error::Unauthorized);
    h.services.read_with(cx, |s, _| s.sync_now());
    settle(&mut h, cx);
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::Expired
    );
    assert_eq!(phase(&h, cx), Phase::Idle);
}

#[gpui::test]
fn a_locked_keyring_is_reported_as_not_saved(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    h.secrets.state().locked = true;
    let state = connect(&h, LoginFlow::Redirect, cx);
    deliver(&h, &link(&state), cx);
    settle(&mut h, cx);
    assert!(matches!(
        phase(&h, cx),
        Phase::Done {
            stored: StoreStatus::MemoryOnly(tracker::secret::Unavailable::Locked),
            ..
        }
    ));
}

#[gpui::test]
fn a_code_waiting_for_confirmation_times_out(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    connect(&h, LoginFlow::Pin, cx);
    h.account.update(cx, |a, cx| a.paste(TOKEN, cx));
    settle(&mut h, cx);
    assert!(matches!(phase(&h, cx), Phase::Confirm { .. }));
    cx.executor()
        .advance_clock(LOGIN_TTL + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(phase(&h, cx), Phase::Idle);
    assert_eq!(problem(&h, cx), Some(Problem::TimedOut));
    assert!(
        h.account.read_with(cx, |a, _| a.held.is_none()),
        "the code is gone"
    );
    h.account.update(cx, Account::confirm);
    settle(&mut h, cx);
    assert_eq!(h.secrets.state().saves, 0);
}

#[gpui::test]
fn abandon_cancels_only_a_sign_in_in_progress(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    connect(&h, LoginFlow::Redirect, cx);
    h.account.update(cx, Account::abandon);
    assert_eq!(phase(&h, cx), Phase::Idle);
    signed_in(&mut h, cx);
    h.account.update(cx, Account::abandon);
    assert!(matches!(phase(&h, cx), Phase::Done { .. }));
}

#[gpui::test]
fn the_paste_field_is_wiped_when_the_sign_in_moves_on(cx: &mut TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        cx.set_global(crate::i18n::I18n::new("en"));
        cx.set_global(crate::theme::Theme::shelf_dark("sans-serif".into()));
    });
    let (account, services) = (h.account.clone(), h.services.clone());
    let view = cx.new(|cx| crate::ui::login::LoginView::new(account, services, cx));
    let field = view.read_with(cx, |v, _| v.field().clone());
    let typed = |cx: &mut TestAppContext| field.read_with(cx, |f, _| f.text().to_owned());

    connect(&h, LoginFlow::Pin, cx);
    field.update(cx, |f, cx| f.insert("half-typed-code", cx));
    h.account.update(cx, Account::cancel);
    cx.run_until_parked();
    assert_eq!(typed(cx), "", "cancelled");

    connect(&h, LoginFlow::Pin, cx);
    field.update(cx, |f, cx| f.insert("half-typed-code", cx));
    cx.executor()
        .advance_clock(LOGIN_TTL + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(typed(cx), "", "timed out");
}

#[gpui::test]
fn a_status_from_a_running_pass_does_not_lose_the_sign_out_note(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    // What a pass that was running before the sign-out reports.
    let before = h.services.read_with(cx, |s, _| s.status().clone());
    let late = before.clone();
    assert!(!before.sign_out_pending);
    h.secrets.state().fail_delete = true;
    h.account.update(cx, Account::sign_out);
    h.services.update(cx, |s, cx| {
        s.apply(crate::services::worker::Event::Status(before), cx);
    });
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::SignOutIncomplete));
    assert!(h.secrets.state().token.is_some(), "the store kept it");
    assert!(signed_out_noted(cx), "the note survives the stale status");
    // The same report, applied only after the sign-out ended.
    h.services.update(cx, |s, cx| {
        s.apply(crate::services::worker::Event::Status(late), cx);
    });
    cx.run_until_parked();
    assert!(signed_out_noted(cx), "only a finished removal clears it");
}

#[gpui::test]
fn without_a_secret_service_the_sign_out_stays_noted(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    // The service stops: deletes answer without asking anything.
    h.secrets.state().no_service = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::SignOutIncomplete));
    assert!(signed_out_noted(cx));

    let Harness { f, secrets, .. } = h;
    let mut h = restart(f, secrets, cx);
    assert!(
        signed_out_noted(cx),
        "a retry with no service is no removal"
    );
    // The service is back, with the old token in it.
    h.secrets.state().no_service = false;
    h.worker.pass();
    cx.run_until_parked();
    assert!(h.secrets.state().token.is_none());
    assert!(!signed_out_noted(cx));
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
}

#[gpui::test]
fn a_sign_out_the_settings_cannot_note_says_it_will_sign_in_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(&path, "this is = not [valid toml").unwrap();
    cx.update(|cx| {
        cx.set_global(Prefs::new(crate::settings::SettingsStore::load(path)));
        cx.set_global(crate::i18n::I18n::new("en"));
    });
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    h.secrets.state().fail_delete = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::SignOutForgotten));
    let text = cx.update(|cx| problem_text(&Problem::SignOutForgotten, cx));
    assert!(text.contains("sign in again at the next start"), "{text}");
}
