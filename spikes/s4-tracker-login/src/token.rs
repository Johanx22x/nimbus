// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An access token that never shows up in logs.
//!
//! Tracker-agnostic: any bearer token goes through this type. It has no
//! `Display`, its `Debug` is redacted, and its memory is zeroed on drop.

use std::fmt;

use zeroize::Zeroizing;

/// Longest token accepted from a redirect, a paste or the secret store.
pub const MAX_TOKEN_LEN: usize = 8192;
/// Shortest token accepted; anything shorter is a typo or a test string.
pub const MIN_TOKEN_LEN: usize = 16;

/// A bearer token held only in memory and in the secret store.
pub struct AccessToken(Zeroizing<String>);

/// Why a string was refused as a token. Never carries the string itself.
#[derive(Debug, PartialEq, Eq)]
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
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AccessToken(<redacted, {} bytes>)", self.0.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn trims_a_paste() {
        let t = AccessToken::parse("  abcdefghijklmnopq\n").unwrap();
        assert_eq!(t.expose(), "abcdefghijklmnopq");
    }
}
