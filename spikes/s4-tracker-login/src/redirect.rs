// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Strict parsing of an OAuth implicit-grant redirect to our URI scheme,
//! and the one-shot `state` that ties it to a login we started.
//!
//! Tracker-agnostic. The redirect looks like
//! `<scheme>://<host>#access_token=...&token_type=Bearer&state=...`
//! (RFC 6749 section 4.2.2). Anything else is refused.

use std::{
    fmt,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

use crate::token::{AccessToken, TokenError};

/// Longest redirect URI we read at all.
pub const MAX_URI_LEN: usize = 16 * 1024;
/// How long a started login waits for its redirect.
pub const LOGIN_TTL: Duration = Duration::from_mins(10);

/// The scheme and host a redirect must use, e.g. `teno` and `auth`.
#[derive(Clone, Copy, Debug)]
pub struct RedirectTarget {
    pub scheme: &'static str,
    pub host: &'static str,
}

/// What a valid redirect carried. The token's `Debug` is redacted.
#[derive(Debug)]
pub struct Redirect {
    pub access_token: AccessToken,
    /// `None` when the tracker did not echo a state.
    pub state: Option<String>,
    pub expires_in: Option<u64>,
}

/// Why a redirect was refused. Never carries the token.
#[derive(Debug, PartialEq, Eq)]
pub enum RedirectError {
    TooLong,
    WrongScheme,
    WrongHost,
    /// A path other than empty or `/`, a query, a port or user info.
    UnexpectedParts,
    NoFragment,
    DuplicateKey(&'static str),
    MissingToken,
    BadToken(TokenError),
    WrongTokenType,
    BadExpiresIn,
    /// The tracker reported an error (e.g. the user denied access).
    Denied(String),
    MissingState,
    StateMismatch,
    NoLoginPending,
    LoginExpired,
}

impl fmt::Display for RedirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => f.write_str("redirect URI is too long"),
            Self::WrongScheme => f.write_str("redirect URI has the wrong scheme"),
            Self::WrongHost => f.write_str("redirect URI has the wrong host"),
            Self::UnexpectedParts => {
                f.write_str("redirect URI has a path, query, port or user info")
            }
            Self::NoFragment => f.write_str("redirect URI has no fragment"),
            Self::DuplicateKey(k) => write!(f, "redirect repeats the parameter {k}"),
            Self::MissingToken => f.write_str("redirect carries no access token"),
            Self::BadToken(e) => write!(f, "redirect token refused: {e}"),
            Self::WrongTokenType => f.write_str("token_type is not Bearer"),
            Self::BadExpiresIn => f.write_str("expires_in is not a number"),
            Self::Denied(code) => write!(f, "the tracker refused the login: {code}"),
            Self::MissingState => f.write_str("redirect carries no state"),
            Self::StateMismatch => f.write_str("redirect state does not match this login"),
            Self::NoLoginPending => f.write_str("no login is in progress"),
            Self::LoginExpired => f.write_str("the login took too long; start it again"),
        }
    }
}

impl std::error::Error for RedirectError {}

/// Parses and validates a redirect URI. Does not check the state against
/// a pending login: that is [`PendingLogin::accept`].
pub fn parse(uri: &str, target: RedirectTarget) -> Result<Redirect, RedirectError> {
    if uri.len() > MAX_URI_LEN {
        return Err(RedirectError::TooLong);
    }
    let (scheme, rest) = uri.split_once("://").ok_or(RedirectError::WrongScheme)?;
    if !scheme.eq_ignore_ascii_case(target.scheme) {
        return Err(RedirectError::WrongScheme);
    }
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((b, f)) => (b, f),
        None => (rest, ""),
    };
    let (host, path) = match before_fragment.find('/') {
        Some(i) => before_fragment.split_at(i),
        None => (before_fragment, ""),
    };
    if host.contains(['@', ':', '?']) || path.contains('?') {
        return Err(RedirectError::UnexpectedParts);
    }
    if !host.eq_ignore_ascii_case(target.host) {
        return Err(RedirectError::WrongHost);
    }
    if !(path.is_empty() || path == "/") {
        return Err(RedirectError::UnexpectedParts);
    }
    if fragment.is_empty() {
        return Err(RedirectError::NoFragment);
    }

    let mut token = None;
    let mut state = None;
    let mut token_type = None;
    let mut expires_in = None;
    let mut error = None;
    for (key, value) in form_urlencoded::parse(fragment.as_bytes()) {
        let slot = match key.as_ref() {
            "access_token" => (&mut token, "access_token"),
            "state" => (&mut state, "state"),
            "token_type" => (&mut token_type, "token_type"),
            "expires_in" => (&mut expires_in, "expires_in"),
            "error" => (&mut error, "error"),
            // Extensions are allowed by RFC 6749; ignore them.
            _ => continue,
        };
        if slot.0.is_some() {
            return Err(RedirectError::DuplicateKey(slot.1));
        }
        *slot.0 = Some(value.into_owned());
    }

    if let Some(code) = error {
        // Only show a short, printable code.
        let code: String = code
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(64)
            .collect();
        return Err(RedirectError::Denied(code));
    }
    let raw = zeroize::Zeroizing::new(token.ok_or(RedirectError::MissingToken)?);
    let access_token = AccessToken::parse(&raw).map_err(RedirectError::BadToken)?;
    if let Some(t) = token_type
        && !t.eq_ignore_ascii_case("bearer")
    {
        return Err(RedirectError::WrongTokenType);
    }
    let expires_in = expires_in
        .map(|s| s.parse::<u64>().map_err(|_| RedirectError::BadExpiresIn))
        .transpose()?;
    Ok(Redirect {
        access_token,
        state,
        expires_in,
    })
}

/// Whether a redirect without a `state` is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatePolicy {
    /// The redirect must echo our state (the default).
    Required,
    /// Accept a redirect with no state, only while a login is pending.
    /// For trackers that do not echo it; weaker against login CSRF.
    AllowMissing,
}

/// A login this process started: a random state and a deadline.
pub struct PendingLogin {
    state: String,
    deadline: Instant,
    used: bool,
}

impl fmt::Debug for PendingLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The state is not a credential, but there is no reason to log it.
        f.debug_struct("PendingLogin")
            .field("used", &self.used)
            .finish_non_exhaustive()
    }
}

impl PendingLogin {
    /// Starts a login with 256 bits of state from the OS RNG.
    pub fn start(now: Instant) -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)?;
        Ok(Self {
            state: URL_SAFE_NO_PAD.encode(bytes),
            deadline: now + LOGIN_TTL,
            used: false,
        })
    }

    #[cfg(test)]
    fn with_state(state: &str, now: Instant) -> Self {
        Self {
            state: state.to_owned(),
            deadline: now + LOGIN_TTL,
            used: false,
        }
    }

    /// The state to send in the authorization request.
    pub fn state(&self) -> &str {
        &self.state
    }

    /// Checks a parsed redirect against this login. Single use: a second
    /// redirect is refused even if it carries the same state.
    pub fn accept(
        &mut self,
        redirect: &Redirect,
        policy: StatePolicy,
        now: Instant,
    ) -> Result<(), RedirectError> {
        if self.used {
            return Err(RedirectError::NoLoginPending);
        }
        if now > self.deadline {
            return Err(RedirectError::LoginExpired);
        }
        match (&redirect.state, policy) {
            (Some(s), _) if constant_time_eq(s.as_bytes(), self.state.as_bytes()) => {}
            (Some(_), _) => return Err(RedirectError::StateMismatch),
            (None, StatePolicy::AllowMissing) => {}
            (None, StatePolicy::Required) => return Err(RedirectError::MissingState),
        }
        self.used = true;
        Ok(())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: RedirectTarget = RedirectTarget {
        scheme: "teno",
        host: "auth",
    };
    const TOK: &str = "eyJ0eXAiOi.FICTIONAL_payload.signature";

    fn ok(uri: &str) -> Redirect {
        parse(uri, T).unwrap()
    }
    fn err(uri: &str) -> RedirectError {
        parse(uri, T).unwrap_err()
    }

    #[test]
    fn accepts_the_expected_shape() {
        let r = ok(&format!(
            "teno://auth#access_token={TOK}&token_type=Bearer&expires_in=31536000&state=abc"
        ));
        assert_eq!(r.access_token.expose(), TOK);
        assert_eq!(r.state.as_deref(), Some("abc"));
        assert_eq!(r.expires_in, Some(31_536_000));
        // Trailing slash and upper-case scheme are the same URI.
        ok(&format!("TENO://auth/#access_token={TOK}"));
    }

    #[test]
    fn refuses_everything_else() {
        assert_eq!(
            err(&format!("http://auth#access_token={TOK}")),
            RedirectError::WrongScheme
        );
        assert_eq!(
            err(&format!("tenox://auth#access_token={TOK}")),
            RedirectError::WrongScheme
        );
        assert_eq!(
            err(&format!("teno://evil#access_token={TOK}")),
            RedirectError::WrongHost
        );
        assert_eq!(
            err(&format!("teno://auth.evil#access_token={TOK}")),
            RedirectError::WrongHost
        );
        assert_eq!(
            err(&format!("teno://x@auth#access_token={TOK}")),
            RedirectError::UnexpectedParts
        );
        assert_eq!(
            err(&format!("teno://auth:80#access_token={TOK}")),
            RedirectError::UnexpectedParts
        );
        assert_eq!(
            err(&format!("teno://auth?access_token={TOK}")),
            RedirectError::UnexpectedParts
        );
        assert_eq!(
            err(&format!("teno://auth/other#access_token={TOK}")),
            RedirectError::UnexpectedParts
        );
        assert_eq!(err("teno://auth"), RedirectError::NoFragment);
        assert_eq!(err("teno://auth#state=x"), RedirectError::MissingToken);
        assert_eq!(
            err(&format!(
                "teno://auth#access_token={TOK}&access_token={TOK}"
            )),
            RedirectError::DuplicateKey("access_token")
        );
        assert_eq!(
            err(&format!("teno://auth#access_token={TOK}&token_type=mac")),
            RedirectError::WrongTokenType
        );
        assert_eq!(
            err(&format!("teno://auth#access_token={TOK}&expires_in=soon")),
            RedirectError::BadExpiresIn
        );
        assert!(matches!(
            err("teno://auth#access_token=has%20a%20space%20in%20the%20middle"),
            RedirectError::BadToken(TokenError::Charset)
        ));
        assert_eq!(
            err("teno://auth#error=access_denied&error_description=x"),
            RedirectError::Denied("access_denied".into())
        );
        assert_eq!(err(&"x".repeat(MAX_URI_LEN + 1)), RedirectError::TooLong);
    }

    #[test]
    fn errors_never_show_the_token() {
        let e = err(&format!("teno://auth#access_token={TOK}&access_token=x"));
        assert!(!format!("{e} {e:?}").contains("FICTIONAL"));
    }

    #[test]
    fn state_is_checked_once_and_in_time() {
        let now = Instant::now();
        let r = ok(&format!("teno://auth#access_token={TOK}&state=good"));
        let mut p = PendingLogin::with_state("bad", now);
        assert_eq!(
            p.accept(&r, StatePolicy::Required, now),
            Err(RedirectError::StateMismatch)
        );
        let mut p = PendingLogin::with_state("good", now);
        assert_eq!(
            p.accept(
                &r,
                StatePolicy::Required,
                now + LOGIN_TTL + Duration::from_secs(1)
            ),
            Err(RedirectError::LoginExpired)
        );
        assert_eq!(p.accept(&r, StatePolicy::Required, now), Ok(()));
        assert_eq!(
            p.accept(&r, StatePolicy::Required, now),
            Err(RedirectError::NoLoginPending)
        );
    }

    #[test]
    fn missing_state_follows_the_policy() {
        let now = Instant::now();
        let r = ok(&format!("teno://auth#access_token={TOK}"));
        let mut p = PendingLogin::with_state("s", now);
        assert_eq!(
            p.accept(&r, StatePolicy::Required, now),
            Err(RedirectError::MissingState)
        );
        assert_eq!(p.accept(&r, StatePolicy::AllowMissing, now), Ok(()));
    }

    #[test]
    fn real_state_is_long_and_unique() {
        let now = Instant::now();
        let a = PendingLogin::start(now).unwrap();
        let b = PendingLogin::start(now).unwrap();
        assert_eq!(a.state().len(), 43);
        assert_ne!(a.state(), b.state());
    }
}
