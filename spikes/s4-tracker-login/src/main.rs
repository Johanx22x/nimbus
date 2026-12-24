// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S4: log in to the list tracker from a native Linux app and keep
//! the session safely. See docs/spikes/s4.md.
//!
//! Usage:
//!   s4-tracker-login login [--client-id ID] [--allow-missing-state]
//!       Browser login; the redirect comes back through the URI scheme
//!       handler. The client id comes from --client-id or `TENO_S4_CLIENT_ID`.
//!   s4-tracker-login login --pin [--client-id ID]
//!       Copy-and-paste login, for a client registered with the PIN page.
//!   Both take --no-browser: print the URL instead of opening it.
//!   s4-tracker-login handle-uri URI
//!       What the desktop file runs: hands URI to the running instance.
//!   s4-tracker-login fake-login [--timeout SECONDS] [--allow-missing-state]
//!       Waits for a redirect like `login`, but opens no browser, makes no
//!       network call and stores nothing. For testing the handler.
//!   s4-tracker-login whoami | list [anime|manga] | logout
//!       Uses the stored token.
//!   s4-tracker-login store-check [--oo7]
//!       Saves, reads back and deletes a fictional secret (with --oo7:
//!       through oo7 instead of keyring-core).
//!
//! Tokens are never printed or logged.

mod browser;
mod handoff;
mod limiter;
mod redirect;
mod secret;
mod token;
mod tracker;

use std::{
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
    time::{Duration, Instant, SystemTime},
};

use redirect::{PendingLogin, RedirectTarget, StatePolicy};
use secret::{StoreError, TokenSlot};
use token::AccessToken;
use tracker::active as adapter;

/// App id for the runtime directory and the secret store service.
const APP_ID: &str = "teno-s4-spike";
/// The custom URI scheme registered by the desktop file.
const REDIRECT: RedirectTarget = RedirectTarget {
    scheme: "teno",
    host: "auth",
};
const CLIENT_ID_ENV: &str = "TENO_S4_CLIENT_ID";
/// Warn this long before the token expires.
const EXPIRY_WARNING: Duration = Duration::from_hours(14 * 24);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let policy = if flag("--allow-missing-state") {
        StatePolicy::AllowMissing
    } else {
        StatePolicy::Required
    };
    let result = match args.first().map(String::as_str) {
        Some("login") => client_id(value("--client-id")).and_then(|id| {
            let open = !flag("--no-browser");
            if flag("--pin") {
                login_pin(&id, open)
            } else {
                login_browser(&id, policy, open)
            }
        }),
        Some("handle-uri") => match args.get(1) {
            Some(uri) => handle_uri(uri),
            None => Err("handle-uri needs a URI".into()),
        },
        Some("fake-login") => {
            let secs = value("--timeout")
                .and_then(|s| s.parse().ok())
                .unwrap_or(120);
            fake_login(Duration::from_secs(secs), policy)
        }
        Some("whoami") => whoami().map(|_| ()),
        Some("list") => list(args.get(1).map(String::as_str)),
        Some("logout") => logout(),
        Some("store-check") if flag("--oo7") => store_check_oo7(),
        Some("store-check") => store_check(),
        _ => Err("usage: see the top of src/main.rs".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

type Res<T = ()> = Result<T, String>;

fn client_id(flag: Option<String>) -> Res<String> {
    let id = flag
        .or_else(|| std::env::var(CLIENT_ID_ENV).ok())
        .ok_or_else(|| format!("no client id: pass --client-id or set {CLIENT_ID_ENV}"))?;
    if !adapter::valid_client_id(&id) {
        return Err("the client id has an unexpected format".into());
    }
    Ok(id)
}

fn primary() -> Res<handoff::Primary> {
    let dir = handoff::runtime_dir(APP_ID).map_err(|e| e.to_string())?;
    match handoff::claim(&dir).map_err(|e| e.to_string())? {
        handoff::Role::Primary(p) => Ok(p),
        handoff::Role::Secondary(_) => Err("another instance is already running".into()),
    }
}

/// Waits for the redirect of `pending` and returns its token, and whether
/// the redirect carried a state.
fn wait_for_redirect(
    p: &handoff::Primary,
    mut pending: PendingLogin,
    policy: StatePolicy,
    timeout: Duration,
) -> Res<(AccessToken, bool)> {
    let got = p
        .serve(Instant::now() + timeout, |uri| {
            let r = redirect::parse(uri, REDIRECT).map_err(|e| e.to_string())?;
            pending
                .accept(&r, policy, Instant::now())
                .map_err(|e| e.to_string())?;
            if let Some(s) = r.expires_in {
                println!("The redirect says the token lasts {} days.", s / 86_400);
            }
            if r.state.is_none() {
                eprintln!("warning: the redirect carried no state (accepted by policy)");
            }
            Ok((r.access_token, r.state.is_some()))
        })
        .map_err(|e| e.to_string())?;
    got.ok_or_else(|| "timed out waiting for the browser".into())
}

fn login_browser(client_id: &str, policy: StatePolicy, open: bool) -> Res {
    let p = primary()?;
    let pending = PendingLogin::start(Instant::now()).map_err(|e| e.to_string())?;
    let url = adapter::authorize_url(client_id, pending.state());
    println!("Opening the browser to log in. If it does not open, visit:\n  {url}");
    if open && let Err(e) = browser::open(&url) {
        eprintln!("could not open the browser: {e}");
    }
    let (token, had_state) = wait_for_redirect(&p, pending, policy, redirect::LOGIN_TTL)?;
    drop(p);
    // Without a state, any page could have sent this redirect: only the
    // user can tell whether the account is theirs (login CSRF).
    finish_login(&token, !had_state)
}

fn login_pin(client_id: &str, open: bool) -> Res {
    // The state cannot protect a paste, but the URL still carries one.
    let mut pending = PendingLogin::start(Instant::now()).map_err(|e| e.to_string())?;
    let url = adapter::authorize_url(client_id, pending.state());
    println!(
        "Log in in the browser, then paste the token shown there (or the\n\
         whole {}:// address from the browser). For the token, the client\n\
         must have {} as its redirect URL.\n  {url}",
        REDIRECT.scheme,
        adapter::PIN_REDIRECT
    );
    if open && let Err(e) = browser::open(&url) {
        eprintln!("could not open the browser: {e}");
    }
    print!("Token (not echoed): ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let raw = zeroize::Zeroizing::new(read_hidden_line().map_err(|e| e.to_string())?);
    println!();
    let token = if raw.trim_start().contains("://") {
        // A pasted redirect: same checks as the handler, state included.
        let r = redirect::parse(raw.trim(), REDIRECT).map_err(|e| e.to_string())?;
        pending
            .accept(&r, StatePolicy::Required, Instant::now())
            .map_err(|e| e.to_string())?;
        r.access_token
    } else {
        AccessToken::parse(&raw).map_err(|e| e.to_string())?
    };
    finish_login(&token, false)
}

/// Reads one line from stdin with terminal echo off, when it is a terminal.
fn read_hidden_line() -> io::Result<String> {
    use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
    let stdin = io::stdin();
    let saved = if stdin.is_terminal() {
        let saved = tcgetattr(&stdin)?;
        let mut quiet = saved.clone();
        quiet.local_modes.remove(LocalModes::ECHO);
        tcsetattr(&stdin, OptionalActions::Now, &quiet)?;
        Some(saved)
    } else {
        None
    };
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if let Some(saved) = saved {
        tcsetattr(&stdin, OptionalActions::Now, &saved)?;
    }
    read.map(|_| line)
}

/// Checks the token against the API before keeping it, then stores it.
/// With `confirm`, the user must accept the account name first.
fn finish_login(token: &AccessToken, confirm: bool) -> Res {
    let client = adapter::Client::new();
    let viewer = client.viewer(token).map_err(|e| e.to_string())?;
    if confirm {
        print!("Log in as {} (id {})? [y/N] ", viewer.name, viewer.id);
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            return Err("login not confirmed; nothing was saved".into());
        }
    }
    println!("Logged in as {} (id {}).", viewer.name, viewer.id);
    if let Some(sub) = adapter::claims(token).and_then(|c| c.sub)
        && sub != viewer.id.to_string()
    {
        println!("Note: the token's subject differs from the account id.");
    }
    print_expiry(token);
    match slot().and_then(|s| s.save(token)) {
        Ok(()) => println!("Token saved in the secret store."),
        Err(StoreError::Unavailable(why)) => println!(
            "Not saved: {why}. The session lasts until the app quits; \
             unlock or start a secret service to stay logged in."
        ),
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}

fn print_expiry(token: &AccessToken) {
    let Some(claims) = adapter::claims(token) else {
        println!("Token expiry: unknown (not a readable JWT).");
        return;
    };
    match adapter::seconds_left(&claims, SystemTime::now()) {
        Some(s) if s <= 0 => println!("Token expired {} days ago.", -s / 86_400),
        Some(s) => {
            println!("Token expires in {} days.", s / 86_400);
            if u64::try_from(s).is_ok_and(|s| s < EXPIRY_WARNING.as_secs()) {
                println!("It expires soon: log in again to renew it.");
            }
        }
        None => println!("Token expiry: not stated."),
    }
}

fn handle_uri(uri: &str) -> Res {
    let dir = handoff::runtime_dir(APP_ID).map_err(|e| e.to_string())?;
    match handoff::claim(&dir).map_err(|e| e.to_string())? {
        handoff::Role::Primary(_p) => {
            Err("no login is in progress; start the login from the app and try again".into())
        }
        handoff::Role::Secondary(socket) => {
            let answer = handoff::send(&socket, uri).map_err(|e| e.to_string())?;
            if answer == "ok" {
                println!("Login handed to the running instance.");
                Ok(())
            } else {
                Err(format!("the running instance refused it: {answer}"))
            }
        }
    }
}

fn fake_login(timeout: Duration, policy: StatePolicy) -> Res {
    let p = primary()?;
    let pending = PendingLogin::start(Instant::now()).map_err(|e| e.to_string())?;
    println!("Waiting {} s. Trigger the handler with:", timeout.as_secs());
    println!(
        "  xdg-open '{}://{}#access_token=FAKE.FICTIONAL.token-0000&token_type=Bearer&state={}'",
        REDIRECT.scheme,
        REDIRECT.host,
        pending.state()
    );
    io::stdout().flush().map_err(|e| e.to_string())?;
    let started = Instant::now();
    let token = wait_for_redirect(&p, pending, policy, timeout)?;
    println!(
        "Received {token:?} after {:.1} s; state matched. Nothing stored.",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn slot() -> Result<TokenSlot, StoreError> {
    secret::init()?;
    TokenSlot::new(APP_ID, adapter::STORE_ACCOUNT)
}

fn stored_token() -> Res<AccessToken> {
    slot()
        .and_then(|s| s.load())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "not logged in; run `login`".into())
}

fn whoami() -> Res<(adapter::Client, AccessToken, adapter::Viewer)> {
    let token = stored_token()?;
    print_expiry(&token);
    let client = adapter::Client::new();
    match client.viewer(&token) {
        Ok(v) => {
            println!("Logged in as {} (id {}).", v.name, v.id);
            Ok((client, token, v))
        }
        // Keep the stored token: a new login replaces it. Deleting it here
        // would lose nothing, but would hide why the user was logged out.
        Err(adapter::ApiError::Unauthorized) => {
            Err("the session expired or was revoked; run `login` again".into())
        }
        Err(e) => Err(e.to_string()),
    }
}

fn list(kind: Option<&str>) -> Res {
    let kind = match kind.unwrap_or("anime") {
        "anime" => adapter::MediaKind::Anime,
        "manga" => adapter::MediaKind::Manga,
        other => return Err(format!("unknown list type {other}")),
    };
    let (client, token, viewer) = whoami()?;
    let started = Instant::now();
    let groups = client
        .list(Some(&token), viewer.id, kind)
        .map_err(|e| e.to_string())?;
    let total: usize = groups.iter().map(|g| g.entries.len()).sum();
    println!(
        "{} groups, {total} entries, in {:.2} s:",
        groups.len(),
        started.elapsed().as_secs_f64()
    );
    for g in &groups {
        let custom = if g.is_custom_list == Some(true) {
            " (custom)"
        } else {
            ""
        };
        println!("  {}{custom}: {}", g.name, g.entries.len());
    }
    Ok(())
}

fn logout() -> Res {
    slot().and_then(|s| s.delete()).map_err(|e| e.to_string())?;
    println!("Logged out: the token was removed from the secret store.");
    Ok(())
}

fn store_check() -> Res {
    let started = Instant::now();
    secret::init().map_err(|e| e.to_string())?;
    let s = TokenSlot::new(APP_ID, "store-check").map_err(|e| e.to_string())?;
    let fake = AccessToken::parse("FICTIONAL.store-check.0123456789").map_err(|e| e.to_string())?;
    s.save(&fake).map_err(|e| e.to_string())?;
    let back = s.load().map_err(|e| e.to_string())?;
    let same = back.as_ref().map(AccessToken::expose) == Some(fake.expose());
    s.delete().map_err(|e| e.to_string())?;
    let gone = s.load().map_err(|e| e.to_string())?.is_none();
    println!(
        "secret store: save, load ({}), delete ({}) in {:.0} ms",
        if same { "matches" } else { "MISMATCH" },
        if gone { "gone" } else { "STILL THERE" },
        started.elapsed().as_secs_f64() * 1000.0
    );
    if same && gone {
        Ok(())
    } else {
        Err("store check failed".into())
    }
}

fn store_check_oo7() -> Res {
    let started = Instant::now();
    let fake = AccessToken::parse("FICTIONAL.store-check.0123456789").map_err(|e| e.to_string())?;
    let same = secret::oo7_check(APP_ID, "store-check-oo7", &fake)?;
    println!(
        "secret store via oo7: save, load ({}), delete in {:.0} ms",
        if same { "matches" } else { "MISMATCH" },
        started.elapsed().as_secs_f64() * 1000.0
    );
    if same {
        Ok(())
    } else {
        Err("store check failed".into())
    }
}
