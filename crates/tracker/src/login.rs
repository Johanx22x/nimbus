// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The pieces of an OAuth implicit-grant login (ADR 0006), as functions.
//!
//! Tracker-agnostic. The app owns the window, the URI scheme registration
//! and the D-Bus handoff; this module only decides what is accepted:
//!
//! 1. [`PendingLogin::start`] makes a one-shot 256-bit `state`, which goes
//!    into the tracker's authorize URL ([`crate::Tracker::authorize_url`]).
//! 2. The redirect, `<scheme>://auth#access_token=...&state=...`
//!    (RFC 6749 section 4.2.2), goes through [`PendingLogin::finish`].
//!    A paste from the PIN page, either the bare token or the whole
//!    redirect address, goes through [`PendingLogin::finish_paste`].
//! 3. The app checks the token with [`crate::Tracker::viewer`] before it
//!    saves it.
//!
//! Anything that does not match is refused, and no error carries the token.

use std::{
    fmt,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use zeroize::Zeroizing;

use crate::token::{AccessToken, TokenError};

/// Longest redirect URI read at all.
pub const MAX_URI_LEN: usize = 16 * 1024;
/// How long a started login waits for its redirect or paste.
pub const LOGIN_TTL: Duration = Duration::from_mins(10);
/// The host of the redirect URL registered with the tracker.
pub const REDIRECT_HOST: &str = "auth";

/// The scheme and host a redirect must use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RedirectTarget {
    /// The URI scheme, without `://`.
    pub scheme: &'static str,
    /// The host, e.g. `auth`.
    pub host: &'static str,
}

impl RedirectTarget {
    /// The app's own redirect: [`domain::product::URI_SCHEME`] and
    /// [`REDIRECT_HOST`].
    #[must_use]
    pub const fn app() -> Self {
        Self {
            scheme: domain::product::URI_SCHEME,
            host: REDIRECT_HOST,
        }
    }

    /// The redirect URL to register with the tracker, e.g. `nimbus://auth`.
    #[must_use]
    pub fn url(self) -> String {
        format!("{}://{}", self.scheme, self.host)
    }
}

/// What a valid redirect carried. The token's `Debug` is redacted.
#[derive(Debug)]
pub struct Redirect {
    /// The bearer token.
    pub access_token: AccessToken,
    /// `None` when the redirect did not echo a state.
    pub state: Option<String>,
    /// Lifetime stated by the redirect, in seconds.
    pub expires_in: Option<u64>,
}

/// Why a redirect or paste was refused. Never carries the token.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum LoginError {
    /// Longer than [`MAX_URI_LEN`].
    TooLong,
    /// Not the expected scheme.
    WrongScheme,
    /// Not the expected host.
    WrongHost,
    /// A path other than empty or `/`, a query, a port or user info.
    UnexpectedParts,
    /// No `#fragment`.
    NoFragment,
    /// A parameter appears twice.
    DuplicateKey(&'static str),
    /// No `access_token`.
    MissingToken,
    /// The token has the wrong shape.
    BadToken(TokenError),
    /// `token_type` is not `Bearer`.
    WrongTokenType,
    /// `expires_in` is not a number.
    BadExpiresIn,
    /// The tracker reported an error, e.g. the user denied access. Holds a
    /// short code made of letters, digits and `_` only.
    Denied(String),
    /// The redirect carries no `state`.
    MissingState,
    /// The `state` is not the one of this login.
    StateMismatch,
    /// This login already finished.
    NoLoginPending,
    /// The login took longer than [`LOGIN_TTL`].
    LoginExpired,
}

impl fmt::Display for LoginError {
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
            Self::BadToken(e) => write!(f, "token refused: {e}"),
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

impl std::error::Error for LoginError {}

/// Parses and validates a redirect URI. Does not check the state against
/// a login: [`PendingLogin::finish`] does both.
///
/// # Errors
///
/// [`LoginError`] for anything but the exact expected shape.
pub fn parse_redirect(uri: &str, target: RedirectTarget) -> Result<Redirect, LoginError> {
    parse_fields(uri, target)?.into_redirect()
}

/// The fragment's parameters, before they are judged.
struct Fields {
    token: Option<Zeroizing<String>>,
    state: Option<String>,
    token_type: Option<String>,
    expires_in: Option<String>,
    error: Option<String>,
}

/// Checks the URI's shape and reads the fragment's parameters.
fn parse_fields(uri: &str, target: RedirectTarget) -> Result<Fields, LoginError> {
    if uri.len() > MAX_URI_LEN {
        return Err(LoginError::TooLong);
    }
    let (scheme, rest) = uri.split_once("://").ok_or(LoginError::WrongScheme)?;
    if !scheme.eq_ignore_ascii_case(target.scheme) {
        return Err(LoginError::WrongScheme);
    }
    let (before_fragment, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (host, path) = match before_fragment.find('/') {
        Some(i) => before_fragment.split_at(i),
        None => (before_fragment, ""),
    };
    if host.contains(['@', ':', '?']) || path.contains('?') {
        return Err(LoginError::UnexpectedParts);
    }
    if !host.eq_ignore_ascii_case(target.host) {
        return Err(LoginError::WrongHost);
    }
    if !(path.is_empty() || path == "/") {
        return Err(LoginError::UnexpectedParts);
    }
    if fragment.is_empty() {
        return Err(LoginError::NoFragment);
    }

    let mut token: Option<Zeroizing<String>> = None;
    let mut state = None;
    let mut token_type = None;
    let mut expires_in = None;
    let mut error = None;
    for (key, value) in form_urlencoded::parse(fragment.as_bytes()) {
        let (slot, name) = match key.as_ref() {
            "access_token" => {
                if token.is_some() {
                    return Err(LoginError::DuplicateKey("access_token"));
                }
                token = Some(Zeroizing::new(value.into_owned()));
                continue;
            }
            "state" => (&mut state, "state"),
            "token_type" => (&mut token_type, "token_type"),
            "expires_in" => (&mut expires_in, "expires_in"),
            "error" => (&mut error, "error"),
            // Extensions are allowed by RFC 6749; ignore them.
            _ => continue,
        };
        if slot.is_some() {
            return Err(LoginError::DuplicateKey(name));
        }
        *slot = Some(value.into_owned());
    }
    Ok(Fields {
        token,
        state,
        token_type,
        expires_in,
        error,
    })
}

impl Fields {
    fn into_redirect(self) -> Result<Redirect, LoginError> {
        let Self {
            token,
            state,
            token_type,
            expires_in,
            error,
        } = self;
        if let Some(code) = error {
            // Only show a short, printable code.
            let code: String = code
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(64)
                .collect();
            return Err(LoginError::Denied(code));
        }
        let raw = token.ok_or(LoginError::MissingToken)?;
        let access_token = AccessToken::parse(&raw).map_err(LoginError::BadToken)?;
        if let Some(t) = token_type
            && !t.eq_ignore_ascii_case("bearer")
        {
            return Err(LoginError::WrongTokenType);
        }
        let expires_in = expires_in
            .map(|s| s.parse::<u64>().map_err(|_| LoginError::BadExpiresIn))
            .transpose()?;
        Ok(Redirect {
            access_token,
            state,
            expires_in,
        })
    }
}

/// A login this process started: a random state and a deadline. Single
/// use: once a redirect or paste is accepted, every later one is refused.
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
    /// Starts a login with 256 bits of state from the OS random source.
    ///
    /// # Errors
    ///
    /// When the OS random source fails.
    pub fn start(now: Instant) -> Result<Self, getrandom::Error> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(bytes.as_mut())?;
        Ok(Self {
            state: URL_SAFE_NO_PAD.encode(bytes.as_ref()),
            deadline: now + LOGIN_TTL,
            used: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_state(state: &str, now: Instant) -> Self {
        Self {
            state: state.to_owned(),
            deadline: now + LOGIN_TTL,
            used: false,
        }
    }

    /// The state to send in the authorization request.
    #[must_use]
    pub fn state(&self) -> &str {
        &self.state
    }

    /// Whether this login can still accept a redirect or paste at `now`.
    #[must_use]
    pub fn is_open(&self, now: Instant) -> bool {
        !self.used && now <= self.deadline
    }

    fn check_open(&self, now: Instant) -> Result<(), LoginError> {
        if self.used {
            return Err(LoginError::NoLoginPending);
        }
        if now > self.deadline {
            return Err(LoginError::LoginExpired);
        }
        Ok(())
    }

    /// Checks a redirect URI against this login: shape, deadline and
    /// state. The state is required; the first tracker echoes it
    /// (docs/spikes/s4.md, real login test).
    ///
    /// # Errors
    ///
    /// [`LoginError`]; the login stays pending after an error, so a
    /// forged redirect cannot cancel the real one.
    pub fn finish(
        &mut self,
        uri: &str,
        target: RedirectTarget,
        now: Instant,
    ) -> Result<Redirect, LoginError> {
        self.check_open(now)?;
        let fields = parse_fields(uri, target)?;
        // The state is judged before anything the redirect says, so a
        // forged `#error=...` cannot cancel the real login.
        match &fields.state {
            Some(s) if constant_time_eq(s.as_bytes(), self.state.as_bytes()) => {}
            Some(_) => return Err(LoginError::StateMismatch),
            None => return Err(LoginError::MissingState),
        }
        match fields.into_redirect() {
            Ok(r) => {
                self.used = true;
                Ok(r)
            }
            // A refusal that carries our state is the tracker's answer:
            // the login is over.
            Err(e @ LoginError::Denied(_)) => {
                self.used = true;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// Accepts what the user pasted in the login dialog: either the token
    /// shown on the tracker's PIN page, or the whole redirect address
    /// copied from the browser, which is then checked like
    /// [`finish`](Self::finish). A bare token carries no state, so the
    /// app must show the account name from [`crate::Tracker::viewer`]
    /// before saving it.
    ///
    /// # Errors
    ///
    /// [`LoginError`]; the login stays pending after an error.
    pub fn finish_paste(
        &mut self,
        pasted: &str,
        target: RedirectTarget,
        now: Instant,
    ) -> Result<AccessToken, LoginError> {
        self.check_open(now)?;
        let pasted = pasted.trim();
        if pasted.contains("://") {
            return self.finish(pasted, target, now).map(|r| r.access_token);
        }
        let token = AccessToken::parse(pasted).map_err(LoginError::BadToken)?;
        self.used = true;
        Ok(token)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The product's scheme: the tests follow a rename (ADR 0003).
    const S: &str = domain::product::URI_SCHEME;
    const T: RedirectTarget = RedirectTarget {
        scheme: S,
        host: "auth",
    };
    const TOK: &str = "eyJ0eXAiOi.FICTIONAL_payload.signature";

    fn ok(uri: &str) -> Redirect {
        parse_redirect(uri, T).unwrap()
    }
    fn err(uri: &str) -> LoginError {
        parse_redirect(uri, T).unwrap_err()
    }

    #[test]
    fn the_app_target_follows_the_product() {
        assert_eq!(RedirectTarget::app(), T);
        assert_eq!(RedirectTarget::app().url(), format!("{S}://auth"));
    }

    #[test]
    fn accepts_the_expected_shape() {
        let r = ok(&format!(
            "{S}://auth#access_token={TOK}&token_type=Bearer&expires_in=31536000&state=abc"
        ));
        assert_eq!(r.access_token.expose(), TOK);
        assert_eq!(r.state.as_deref(), Some("abc"));
        assert_eq!(r.expires_in, Some(31_536_000));
        // Trailing slash and upper-case scheme are the same URI.
        ok(&format!("{}://auth/#access_token={TOK}", S.to_uppercase()));
        // Unknown extension parameters are ignored.
        ok(&format!("{S}://auth#access_token={TOK}&x_ext=1"));
    }

    #[test]
    fn refuses_everything_else() {
        let cases: &[(&str, LoginError)] = &[
            ("http://auth#access_token={T}", LoginError::WrongScheme),
            ("{S}x://auth#access_token={T}", LoginError::WrongScheme),
            ("{S}:auth#access_token={T}", LoginError::WrongScheme),
            ("{S}://evil#access_token={T}", LoginError::WrongHost),
            ("{S}://auth.evil#access_token={T}", LoginError::WrongHost),
            ("{S}://x@auth#access_token={T}", LoginError::UnexpectedParts),
            (
                "{S}://auth:80#access_token={T}",
                LoginError::UnexpectedParts,
            ),
            ("{S}://auth?access_token={T}", LoginError::UnexpectedParts),
            (
                "{S}://auth/?a=1#access_token={T}",
                LoginError::UnexpectedParts,
            ),
            (
                "{S}://auth/other#access_token={T}",
                LoginError::UnexpectedParts,
            ),
            ("{S}://auth", LoginError::NoFragment),
            ("{S}://auth#", LoginError::NoFragment),
            ("{S}://auth#state=x", LoginError::MissingToken),
            (
                "{S}://auth#access_token={T}&access_token={T}",
                LoginError::DuplicateKey("access_token"),
            ),
            (
                "{S}://auth#access_token={T}&state=a&state=b",
                LoginError::DuplicateKey("state"),
            ),
            (
                "{S}://auth#access_token={T}&token_type=mac",
                LoginError::WrongTokenType,
            ),
            (
                "{S}://auth#access_token={T}&expires_in=soon",
                LoginError::BadExpiresIn,
            ),
            (
                "{S}://auth#access_token=has%20a%20space%20in%20the%20middle",
                LoginError::BadToken(TokenError::Charset),
            ),
            (
                "{S}://auth#error=access_denied%3Cscript%3E&error_description=x",
                LoginError::Denied("access_deniedscript".into()),
            ),
        ];
        for (uri, want) in cases {
            let uri = uri.replace("{T}", TOK).replace("{S}", S);
            assert_eq!(&err(&uri), want, "{uri}");
        }
        assert_eq!(err(&"x".repeat(MAX_URI_LEN + 1)), LoginError::TooLong);
    }

    #[test]
    fn errors_never_show_the_token() {
        let e = err(&format!("{S}://auth#access_token={TOK}&access_token=x"));
        assert!(!format!("{e} {e:?}").contains("FICTIONAL"));
        let mut p = PendingLogin::with_state("s", Instant::now());
        let e = p
            .finish(
                &format!("{S}://auth#access_token={TOK}&state=other"),
                T,
                Instant::now(),
            )
            .unwrap_err();
        assert!(!format!("{e} {e:?} {p:?}").contains("FICTIONAL"));
    }

    #[test]
    fn state_is_checked_once_and_in_time() {
        let now = Instant::now();
        let good = format!("{S}://auth#access_token={TOK}&state=good");
        let mut p = PendingLogin::with_state("bad", now);
        assert_eq!(
            p.finish(&good, T, now).unwrap_err(),
            LoginError::StateMismatch
        );
        // A refused redirect leaves the login pending.
        assert!(p.is_open(now));

        let mut p = PendingLogin::with_state("good", now);
        let late = now + LOGIN_TTL + Duration::from_secs(1);
        assert_eq!(
            p.finish(&good, T, late).unwrap_err(),
            LoginError::LoginExpired
        );
        assert!(!p.is_open(late));
        assert_eq!(p.finish(&good, T, now).unwrap().access_token.expose(), TOK);
        assert_eq!(
            p.finish(&good, T, now).unwrap_err(),
            LoginError::NoLoginPending
        );
        assert!(!p.is_open(now));
    }

    #[test]
    fn a_forged_error_cannot_cancel_a_login() {
        let now = Instant::now();
        let mut p = PendingLogin::with_state("good", now);
        for forged in [
            format!("{S}://auth#error=access_denied"),
            format!("{S}://auth#error=access_denied&state=bad"),
        ] {
            let e = p.finish(&forged, T, now).unwrap_err();
            assert!(
                matches!(e, LoginError::MissingState | LoginError::StateMismatch),
                "{e:?}"
            );
            assert!(p.is_open(now));
        }
        // The real denial, with our state, ends it.
        assert_eq!(
            p.finish(
                &format!("{S}://auth#error=access_denied&state=good"),
                T,
                now
            )
            .unwrap_err(),
            LoginError::Denied("access_denied".into())
        );
        assert!(!p.is_open(now));
    }

    #[test]
    fn a_missing_state_is_refused() {
        let now = Instant::now();
        let mut p = PendingLogin::with_state("s", now);
        let uri = format!("{S}://auth#access_token={TOK}");
        assert_eq!(
            p.finish(&uri, T, now).unwrap_err(),
            LoginError::MissingState
        );
        // A prefix of the state is not the state.
        let uri = format!("{S}://auth#access_token={TOK}&state=");
        assert_eq!(
            p.finish(&uri, T, now).unwrap_err(),
            LoginError::StateMismatch
        );
    }

    #[test]
    fn a_paste_is_a_token_or_a_redirect() {
        let now = Instant::now();
        let mut p = PendingLogin::with_state("s", now);
        assert_eq!(
            p.finish_paste(&format!("  {TOK}\n"), T, now)
                .unwrap()
                .expose(),
            TOK
        );
        assert_eq!(
            p.finish_paste(TOK, T, now).unwrap_err(),
            LoginError::NoLoginPending
        );

        let mut p = PendingLogin::with_state("s", now);
        assert_eq!(
            p.finish_paste(&format!("{S}://auth#access_token={TOK}&state=x"), T, now)
                .unwrap_err(),
            LoginError::StateMismatch
        );
        assert_eq!(
            p.finish_paste("not a token", T, now).unwrap_err(),
            LoginError::BadToken(TokenError::Length(11))
        );
        let pasted = format!(" {S}://auth#access_token={TOK}&state=s ");
        assert_eq!(p.finish_paste(&pasted, T, now).unwrap().expose(), TOK);

        let mut p = PendingLogin::with_state("s", now);
        assert_eq!(
            p.finish_paste(TOK, T, now + LOGIN_TTL * 2).unwrap_err(),
            LoginError::LoginExpired
        );
    }

    #[test]
    fn real_state_is_long_and_unique() {
        let now = Instant::now();
        let a = PendingLogin::start(now).unwrap();
        let b = PendingLogin::start(now).unwrap();
        // 32 bytes in unpadded base64url.
        assert_eq!(a.state().len(), 43);
        assert!(
            a.state()
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert_ne!(a.state(), b.state());
    }
}
