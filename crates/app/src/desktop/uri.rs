// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Validation of the `URI_SCHEME` links the desktop hands to the app.
//!
//! Only the scheme, the host and the shape are checked here. What follows
//! the host (a login redirect's fragment, for example) is opaque: the
//! tracker crate parses it. Since that part may carry a token, an
//! [`AppUri`] never prints it and wipes it when dropped.

use std::fmt;

use domain::product;
use zeroize::Zeroizing;

/// The longest link accepted. A login redirect carries a token of about a
/// kilobyte; anything far longer is not ours.
pub const MAX_URI_LEN: usize = 8 * 1024;

/// What a link is for, from its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriTarget {
    /// `<scheme>://auth…`: a tracker login redirect (ADR 0006).
    Auth,
}

impl UriTarget {
    const ALL: [Self; 1] = [Self::Auth];

    /// The host that selects this target.
    #[must_use]
    pub fn host(self) -> &'static str {
        match self {
            Self::Auth => "auth",
        }
    }
}

/// Why a link was refused. The messages never quote the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriError {
    /// Longer than [`MAX_URI_LEN`].
    TooLong,
    /// Contains whitespace or a control character.
    BadCharacter,
    /// Not `<scheme>://…`, or another scheme.
    WrongScheme,
    /// A host this app does not handle, or user info or a port.
    UnknownHost,
    /// A path after the host.
    UnexpectedPath,
}

impl fmt::Display for UriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "the link is too long",
            Self::BadCharacter => "the link contains whitespace or control characters",
            Self::WrongScheme => "the link is not one of this app's links",
            Self::UnknownHost => "the link points to something this app does not handle",
            Self::UnexpectedPath => "the link has an unexpected path",
        })
    }
}

impl std::error::Error for UriError {}

/// A validated link for this app.
pub struct AppUri {
    target: UriTarget,
    raw: Zeroizing<String>,
}

impl AppUri {
    /// Checks `raw` and keeps it if it is one of this app's links.
    ///
    /// # Errors
    ///
    /// Returns why the link was refused.
    pub fn parse(raw: &str) -> Result<Self, UriError> {
        if raw.len() > MAX_URI_LEN {
            return Err(UriError::TooLong);
        }
        if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(UriError::BadCharacter);
        }
        let (scheme, rest) = raw.split_once("://").ok_or(UriError::WrongScheme)?;
        // RFC 3986: schemes are case-insensitive.
        if !scheme.eq_ignore_ascii_case(product::URI_SCHEME) {
            return Err(UriError::WrongScheme);
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        let target = UriTarget::ALL
            .into_iter()
            .find(|target| authority.eq_ignore_ascii_case(target.host()))
            .ok_or(UriError::UnknownHost)?;
        let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
        if !matches!(&tail[..path_end], "" | "/") {
            return Err(UriError::UnexpectedPath);
        }
        Ok(Self {
            target,
            raw: Zeroizing::new(raw.to_owned()),
        })
    }

    /// What the link is for.
    #[must_use]
    pub fn target(&self) -> UriTarget {
        self.target
    }

    /// The whole link, for the component that handles its target (the
    /// tracker crate parses login redirects). Never log it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.raw
    }
}

impl fmt::Debug for AppUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AppUri({}://{}…)",
            product::URI_SCHEME,
            self.target.host()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(rest: &str) -> String {
        format!("{}://{rest}", product::URI_SCHEME)
    }

    #[test]
    fn accepts_login_redirects() {
        for rest in [
            "auth",
            "auth/",
            "auth#access_token=abc&state=xyz",
            "AUTH#x",
            "auth/?a=b",
        ] {
            let parsed = AppUri::parse(&uri(rest)).unwrap_or_else(|e| panic!("{rest}: {e}"));
            assert_eq!(parsed.target(), UriTarget::Auth);
            assert_eq!(parsed.expose(), uri(rest));
        }
        let upper = format!("{}://auth", product::URI_SCHEME.to_uppercase());
        assert!(
            AppUri::parse(&upper).is_ok(),
            "schemes are case-insensitive"
        );
    }

    #[test]
    fn refuses_other_schemes_and_hosts() {
        let cases = [
            ("https://auth#x".to_owned(), UriError::WrongScheme),
            (
                format!("{}:auth", product::URI_SCHEME),
                UriError::WrongScheme,
            ),
            (
                format!("x{}://auth", product::URI_SCHEME),
                UriError::WrongScheme,
            ),
            (uri("evil#x"), UriError::UnknownHost),
            (uri("auth.evil#x"), UriError::UnknownHost),
            (uri("user@auth#x"), UriError::UnknownHost),
            (uri("auth:80#x"), UriError::UnknownHost),
            (uri(""), UriError::UnknownHost),
            (uri("auth/other#x"), UriError::UnexpectedPath),
            (uri("auth#a b"), UriError::BadCharacter),
            (uri("auth#a\nb"), UriError::BadCharacter),
            (uri("auth#\u{0}"), UriError::BadCharacter),
            (
                uri(&format!("auth#{}", "a".repeat(MAX_URI_LEN))),
                UriError::TooLong,
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(AppUri::parse(&raw).err(), Some(expected), "{raw:?}");
        }
    }

    #[test]
    fn debug_never_shows_what_follows_the_host() {
        let parsed = AppUri::parse(&uri("auth#access_token=SECRETVALUE")).unwrap();
        let shown = format!("{parsed:?}");
        assert!(!shown.contains("SECRETVALUE"), "{shown}");
        assert!(shown.contains("auth"));
    }
}
