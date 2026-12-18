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
    restart(fixture(), FakeSecrets::default(), cx)
}

/// Starts the services over `f` and `secrets`, as an app start does.
fn restart(f: Fixture, secrets: FakeSecrets, cx: &mut TestAppContext) -> Harness {
    restart_with(f, secrets, false, cx)
}

/// As [`restart`], with an old settings file's sign-out note to carry.
fn restart_with(
    f: Fixture,
    secrets: FakeSecrets,
    carry_signed_out: bool,
    cx: &mut TestAppContext,
) -> Harness {
    restart_hooked(f, secrets, carry_signed_out, |_| {}, cx)
}

/// As [`restart_with`], running `before_pass` once the services are up
/// and before their first pass.
fn restart_hooked(
    f: Fixture,
    secrets: FakeSecrets,
    carry_signed_out: bool,
    before_pass: impl FnOnce(&Fixture),
    cx: &mut TestAppContext,
) -> Harness {
    let config = Config {
        store: Some(f.store.clone()),
        tracker: Some(f.fake.clone()),
        tokens: Box::new(secrets.clone()),
        folders: Vec::new(),
        backup_dir: f.backups.clone(),
        debounce: Duration::ZERO,
        carry_signed_out,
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
    before_pass(&f);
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

/// Whether the library database notes an unfinished sign-out.
fn noted(f: &Fixture) -> bool {
    let key = crate::services::sync::tracker_key(f.fake.as_ref());
    f.store.signed_out(&key).unwrap()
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
    assert!(noted(&h.f), "the database notes it");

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
    assert!(noted(&h.f), "still not removed: still noted");

    // The keyring works again: the next pass removes it and the note goes.
    h.secrets.state().fail_delete = false;
    h.worker.pass();
    cx.run_until_parked();
    assert!(h.secrets.state().token.is_none());
    assert!(!noted(&h.f));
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
    assert!(noted(&h.f));
    signed_in(&mut h, cx);
    assert!(!noted(&h.f));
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
    assert!(noted(&h.f), "the note survives the stale status");
    // The same report, applied only after the sign-out ended.
    h.services.update(cx, |s, cx| {
        s.apply(crate::services::worker::Event::Status(late), cx);
    });
    cx.run_until_parked();
    assert!(noted(&h.f), "only a finished removal clears it");
}

#[gpui::test]
fn without_a_secret_service_the_sign_out_stays_noted(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    // The service stops: deletes answer without asking anything.
    h.secrets.state().no_service = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::NothingStored));
    assert!(noted(&h.f));

    let Harness { f, secrets, .. } = h;
    let mut h = restart(f, secrets, cx);
    assert!(noted(&h.f), "a retry with no service is no removal");
    // The service is back, with the old token in it.
    h.secrets.state().no_service = false;
    h.worker.pass();
    cx.run_until_parked();
    assert!(h.secrets.state().token.is_none());
    assert!(!noted(&h.f));
    assert_eq!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedOut
    );
}

#[gpui::test]
fn a_sign_out_the_database_cannot_note_says_it_will_sign_in_again(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(crate::i18n::I18n::new("en")));
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    // The note cannot be written: its table is gone.
    rusqlite::Connection::open(h.f.dir.path().join("db.sqlite3"))
        .unwrap()
        .execute_batch("DROP TABLE tracker_state")
        .unwrap();
    h.secrets.state().fail_delete = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::SignOutForgotten));
    let text = cx.update(|cx| problem_text(&Problem::SignOutForgotten, cx));
    assert!(text.contains("sign in again at the next start"), "{text}");
}

fn settings_at(path: &std::path::Path) -> crate::settings::SettingsStore {
    crate::settings::SettingsStore::load(path.to_owned())
}

/// Signs in, then out with a keyring that cannot remove the token.
fn a_failed_sign_out(cx: &mut TestAppContext) -> (Fixture, FakeSecrets) {
    let mut h = harness(cx);
    signed_in(&mut h, cx);
    h.secrets.state().fail_delete = true;
    h.account.update(cx, Account::sign_out);
    settle(&mut h, cx);
    assert!(h.secrets.state().token.is_some());
    let Harness { f, secrets, .. } = h;
    (f, secrets)
}

/// Starts again as the app does, with the settings file at `path`.
fn start_at(
    f: Fixture,
    secrets: FakeSecrets,
    path: &std::path::Path,
    cx: &mut TestAppContext,
) -> Harness {
    let carry = settings_at(path).get().tracker.signed_out;
    restart_with(f, secrets, carry, cx)
}

/// Whether the start loaded a token.
fn loaded(h: &Harness, cx: &mut TestAppContext) -> bool {
    matches!(
        h.services.read_with(cx, |s, _| s.status().session.clone()),
        SessionState::SignedIn { .. }
    )
}

#[gpui::test]
fn an_unparseable_settings_file_does_not_load_a_signed_out_token(cx: &mut TestAppContext) {
    let (f, secrets) = a_failed_sign_out(cx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    // A newer build's file, with a value this one does not know.
    std::fs::write(&path, "[reader]\nmode = \"hologram\"\n").unwrap();
    let h = start_at(f, secrets, &path, cx);
    assert!(!loaded(&h, cx));
}

#[gpui::test]
fn a_deleted_settings_file_does_not_load_a_signed_out_token(cx: &mut TestAppContext) {
    let (f, secrets) = a_failed_sign_out(cx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    assert!(!path.exists());
    let h = start_at(f, secrets, &path, cx);
    assert!(!loaded(&h, cx));
}

#[gpui::test]
fn the_note_outlives_another_instances_settings_and_store_handle(cx: &mut TestAppContext) {
    let (f, secrets) = a_failed_sign_out(cx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    // A second instance saves its own copy of the settings over ours.
    settings_at(&path).save().unwrap();
    settings_at(&path).save().unwrap();
    // And the database is opened again, by a new handle.
    let db = f.dir.path().join("db.sqlite3");
    let store = storage::Store::open(&db).unwrap();
    let key = crate::services::sync::tracker_key(f.fake.as_ref());
    assert!(
        store.signed_out(&key).unwrap(),
        "a second handle sees the note"
    );
    drop(store);
    let h = start_at(f, secrets, &path, cx);
    assert!(!loaded(&h, cx));
}

#[gpui::test]
fn an_old_settings_note_is_carried_into_the_database_once(cx: &mut TestAppContext) {
    let f = fixture();
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(crate::services::sync::tests::token());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(&path, "[tracker]\nsigned_out = true\n").unwrap();
    let h = start_at(f, secrets, &path, cx);
    assert!(h.services.read_with(cx, |s, _| s.carried_sign_out()));
    assert!(!loaded(&h, cx), "the old note still keeps the token out");
    assert!(
        h.secrets.state().token.is_none(),
        "and the removal it stood for is retried, and done"
    );
    assert!(!noted(&h.f), "done, so the note goes");
    // Any save keeps it until the start drops it, as the shell does
    // once it was carried.
    settings_at(&path).save().unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("signed_out")
    );
    let mut settings = settings_at(&path);
    settings.update(|s| s.tracker = crate::settings::TrackerSettings::default());
    settings.save().unwrap();
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("signed_out")
    );
}

/// Runs `sql` on the fixture's database through a second connection.
fn break_db(f: &Fixture, sql: &str) {
    rusqlite::Connection::open(f.dir.path().join("db.sqlite3"))
        .unwrap()
        .execute_batch(sql)
        .unwrap();
}

const REFUSE_NOTES: &str = "CREATE TRIGGER refuse_notes BEFORE INSERT ON tracker_state
     BEGIN SELECT RAISE(ABORT, 'refused'); END;";

#[gpui::test]
fn a_failed_carry_over_still_keeps_the_token_out_and_the_file_keeps_its_note(
    cx: &mut TestAppContext,
) {
    let f = fixture();
    break_db(&f, REFUSE_NOTES);
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(crate::services::sync::tests::token());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(&path, "[tracker]\nsigned_out = true\n").unwrap();
    let h = start_at(f, secrets, &path, cx);
    assert!(!h.services.read_with(cx, |s, _| s.carried_sign_out()));
    assert!(!loaded(&h, cx), "the token does not load in this run");
    // Something else saves the settings: the note stays in the file.
    settings_at(&path).save().unwrap();
    assert!(settings_at(&path).get().tracker.signed_out);
}

#[gpui::test]
fn an_unreadable_note_loads_nothing_and_removes_nothing(cx: &mut TestAppContext) {
    let f = fixture();
    break_db(&f, "DROP TABLE tracker_state");
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(crate::services::sync::tests::token());
    let mut h = restart(f, secrets, cx);
    assert!(!loaded(&h, cx), "nothing loads while the note is unknown");
    assert!(h.secrets.state().token.is_some(), "and nothing is removed");
    assert_eq!(h.secrets.state().deletes, 0);
    // The note can be read again, and says nothing: the token loads.
    break_db(
        &h.f,
        "CREATE TABLE tracker_state (tracker TEXT PRIMARY KEY, signed_out INTEGER NOT NULL) STRICT",
    );
    h.worker.pass();
    cx.run_until_parked();
    assert!(loaded(&h, cx));
}

#[gpui::test]
fn a_sign_in_the_database_cannot_record_says_so_and_holds_for_this_run(cx: &mut TestAppContext) {
    let mut h = harness(cx);
    // An earlier sign-out's note, which the database will not let go.
    let key = crate::services::sync::tracker_key(h.f.fake.as_ref());
    h.f.store.set_signed_out(&key, true).unwrap();
    break_db(
        &h.f,
        "CREATE TRIGGER keep_notes BEFORE UPDATE ON tracker_state
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    signed_in(&mut h, cx);
    assert_eq!(problem(&h, cx), Some(Problem::SignInNotKept));
    // Later passes, even one that loads the token again, do not take
    // this run's own leftover for a sign-out.
    h.services.read_with(cx, |s, _| s.sync_now());
    settle(&mut h, cx);
    assert!(loaded(&h, cx));
    assert!(h.secrets.state().token.is_some());
}

#[gpui::test]
fn a_sign_out_in_another_instance_keeps_the_token_out_here(cx: &mut TestAppContext) {
    let f = fixture();
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(crate::services::sync::tests::token());
    let h = restart_hooked(
        f,
        secrets,
        false,
        |f| {
            // The other instance signs out after this one started.
            let db = f.dir.path().join("db.sqlite3");
            let other = storage::Store::open(&db).unwrap();
            let key = crate::services::sync::tracker_key(f.fake.as_ref());
            other.set_signed_out(&key, true).unwrap();
        },
        cx,
    );
    assert!(!loaded(&h, cx));
    assert!(
        h.secrets.state().token.is_none(),
        "and its removal is done here"
    );
}
