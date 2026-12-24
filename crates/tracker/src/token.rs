// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An access token that never shows up in logs, and its expiry.
//!
//! Tracker-agnostic: any bearer token goes through [`AccessToken`]. It has
//! no `Display`, its `Debug` is redacted, and its memory is zeroed on drop.

use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use zeroize::Zeroizing;

/// Longest token accepted from a redirect, a paste or the secret store.
pub const MAX_TOKEN_LEN: usize = 8192;
/// Shortest token accepted; anything shorter is a typo or a test string.
pub const MIN_TOKEN_LEN: usize = 16;
/// How long before the expiry the user is told to log in again (ADR 0006).
pub const RENEW_WARNING: Duration = Duration::from_hours(14 * 24);

/// A bearer token held only in memory and in the secret store. Every copy
/// is zeroed on drop.
#[derive(Clone)]
pub struct AccessToken(Zeroizing<String>);

/// Why a string was refused as a token. Never carries the string itself.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TokenError {
    /// Shorter than [`MIN_TOKEN_LEN`] or longer than [`MAX_TOKEN_LEN`].
    Length(usize),
    /// A character outside the base64url / JWT alphabet.
    Charset,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(n) => write!(
                f,
                "token length {n} is outside {MIN_TOKEN_LEN}..={MAX_TOKEN_LEN}"
            ),
            Self::Charset => f.write_str("token contains characters a bearer token cannot have"),
        }
    }
}

impl std::error::Error for TokenError {}

impl AccessToken {
    /// Validates the shape of a bearer token (RFC 6750 `b64token`), after
    /// trimming surrounding whitespace from a paste.
    ///
    /// # Errors
    ///
    /// [`TokenError`] when the length or the alphabet is wrong.
    pub fn parse(raw: &str) -> Result<Self, TokenError> {
        let s = raw.trim();
        if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&s.len()) {
            return Err(TokenError::Length(s.len()));
        }
        let ok = s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b));
        if !ok {
            return Err(TokenError::Charset);
        }
        Ok(Self(Zeroizing::new(s.to_owned())))
    }

    /// The raw token, for the `Authorization` header and the secret store
    /// only. Callers must not log or print it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The claims of a JWT token, read **without** verifying its signature.
    /// Only for showing and warning about the expiry; the server stays the
    /// judge of validity. `None` when the token is not a readable JWT.
    #[must_use]
    pub fn claims(&self) -> Option<Claims> {
        let payload = self.expose().split('.').nth(1)?;
        let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?);
        serde_json::from_slice(&bytes).ok()
    }

    /// Where this token stands against its expiry at `now`.
    #[must_use]
    pub fn expiry(&self, now: SystemTime) -> Expiry {
        let Some(exp) = self.claims().and_then(|c| c.exp) else {
            return Expiry::Unknown;
        };
        // A huge `exp` would overflow `SystemTime` and panic.
        let Some(at) = UNIX_EPOCH.checked_add(Duration::from_secs(exp)) else {
            return Expiry::Unknown;
        };
        match at.duration_since(now) {
            Err(_) | Ok(Duration::ZERO) => Expiry::Expired { at },
            Ok(left) if left <= RENEW_WARNING => Expiry::EndsSoon { at, left },
            Ok(_) => Expiry::Valid { at },
        }
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AccessToken(<redacted, {} bytes>)", self.0.len())
    }
}

/// Claims read from a JWT token. Unverified: see [`AccessToken::claims`].
#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Claims {
    /// Expiry, in seconds since the epoch. Read as a number of any kind:
    /// some JWT libraries write it with a fraction.
    #[serde(default, deserialize_with = "epoch_secs")]
    pub exp: Option<u64>,
    /// The subject; on the first tracker, the user id.
    #[serde(default)]
    pub sub: Option<String>,
}

fn epoch_secs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let n: Option<serde_json::Number> = Option::deserialize(d)?;
    Ok(n.and_then(|n| {
        n.as_u64().or_else(|| {
            let f = n.as_f64()?;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the range is checked first"
            )]
            (0.0..1e15).contains(&f).then(|| f.trunc() as u64)
        })
    }))
}

/// A token's expiry, for the "log in again" notice (ADR 0006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    /// The token states no expiry we can read.
    Unknown,
    /// More than [`RENEW_WARNING`] left.
    Valid {
        /// When it ends.
        at: SystemTime,
    },
    /// Within [`RENEW_WARNING`]: show a non-blocking notice.
    EndsSoon {
        /// When it ends.
        at: SystemTime,
        /// Time left.
        left: Duration,
    },
    /// Past its expiry: log in again.
    Expired {
        /// When it ended.
        at: SystemTime,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(payload: &str) -> AccessToken {
        let p = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        AccessToken::parse(&format!("eyJhbGciOiJSUzI1NiJ9.{p}.c2ln")).unwrap()
    }

    #[test]
    fn debug_is_redacted() {
        let t = AccessToken::parse("eyJhbGciOi.FICTIONAL-payload.sig_0").unwrap();
        let shown = format!("{t:?}");
        assert!(!shown.contains("FICTIONAL"), "{shown}");
        assert!(shown.contains("redacted"));
    }

    #[test]
    fn rejects_bad_shapes() {
        assert_eq!(
            AccessToken::parse("short").unwrap_err(),
            TokenError::Length(5)
        );
        assert_eq!(
            AccessToken::parse("abcdefghijklmnop qrs").unwrap_err(),
            TokenError::Charset
        );
        assert_eq!(
            AccessToken::parse("abcdefghijklmnop&x=1").unwrap_err(),
            TokenError::Charset
        );
        assert!(AccessToken::parse(&"a".repeat(MAX_TOKEN_LEN + 1)).is_err());
        assert!(AccessToken::parse(&"a".repeat(MAX_TOKEN_LEN)).is_ok());
        assert!(AccessToken::parse(&"a".repeat(MIN_TOKEN_LEN)).is_ok());
    }

    #[test]
    fn trims_a_paste() {
        let t = AccessToken::parse("  abcdefghijklmnopq\n").unwrap();
        assert_eq!(t.expose(), "abcdefghijklmnopq");
    }

    #[test]
    fn reads_exp_and_sub_from_a_fictional_jwt() {
        let c = jwt(r#"{"sub":"42","exp":2000000000}"#).claims().unwrap();
        assert_eq!(c.exp, Some(2_000_000_000));
        assert_eq!(c.sub.as_deref(), Some("42"));
        assert_eq!(
            jwt(r#"{"exp":2000000000.75}"#).claims().unwrap().exp,
            Some(2_000_000_000)
        );
        assert_eq!(jwt(r#"{"exp":-5}"#).claims().unwrap().exp, None);
        assert!(
            AccessToken::parse("not-a-jwt-at-all-x")
                .unwrap()
                .claims()
                .is_none()
        );
    }

    #[test]
    fn warns_fourteen_days_ahead() {
        let t = jwt(r#"{"exp":2000000000}"#);
        let exp = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        let day = Duration::from_hours(24);
        assert_eq!(t.expiry(exp - 15 * day), Expiry::Valid { at: exp });
        assert_eq!(
            t.expiry(exp - 14 * day),
            Expiry::EndsSoon {
                at: exp,
                left: 14 * day
            }
        );
        assert_eq!(t.expiry(exp), Expiry::Expired { at: exp });
        assert_eq!(t.expiry(exp + day), Expiry::Expired { at: exp });
        assert_eq!(jwt(r#"{"sub":"1"}"#).expiry(exp), Expiry::Unknown);
        // Integers too large for a time are unknown, not a panic.
        let huge = jwt(&format!(r#"{{"exp":{}}}"#, u64::MAX));
        assert_eq!(huge.claims().unwrap().exp, Some(u64::MAX));
        assert_eq!(huge.expiry(exp), Expiry::Unknown);
    }
}
