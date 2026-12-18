// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! URL checks: HTTPS only, hosts on the allowlist, and redirects that stay
//! on the host they started from.

use ureq::http::Uri;

use crate::error::{Error, Result};

/// A URL that passed the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// What is sent to the transport.
    pub url: String,
    /// Lower case, without a port.
    pub host: String,
    pub port: u16,
}

/// Parses `url` and checks it against the rules and the allowlist.
///
/// Hosts are compared exactly, in lower case: `img.example.test` does not
/// allow `cdn.img.example.test`, and a trailing dot is a different host.
pub(crate) fn check(url: &str, allowed_hosts: &[String]) -> Result<Target> {
    let uri: Uri = url.parse().map_err(|_| Error::InvalidUrl)?;
    let scheme = uri.scheme_str().ok_or(Error::InvalidUrl)?;
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(Error::NotHttps);
    }
    let authority = uri.authority().ok_or(Error::InvalidUrl)?;
    // `user:password@host` is never a legitimate image URL, and it is a
    // classic way to make a URL look like it points somewhere else.
    if authority.as_str().contains('@') {
        return Err(Error::InvalidUrl);
    }
    let host = authority.host().to_ascii_lowercase();
    if host.is_empty() {
        return Err(Error::InvalidUrl);
    }
    if !allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
        return Err(Error::HostNotAllowed(host));
    }
    Ok(Target {
        url: url.to_owned(),
        host,
        port: authority.port_u16().unwrap_or(443),
    })
}

/// Resolves a `Location` header against the URL that returned it, and
/// checks that it stays on `origin`'s host and port.
pub(crate) fn follow(
    location: &str,
    current: &Target,
    origin: &Target,
    allowed_hosts: &[String],
) -> Result<Target> {
    let location = location.trim();
    if location.is_empty() {
        return Err(Error::BadRedirect);
    }
    let absolute = if has_scheme(location) {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        let base: Uri = current.url.parse().map_err(|_| Error::BadRedirect)?;
        let authority = base.authority().ok_or(Error::BadRedirect)?;
        let scheme = base.scheme_str().ok_or(Error::BadRedirect)?;
        if location.starts_with('/') {
            format!("{scheme}://{authority}{location}")
        } else {
            let path = base.path();
            let dir = &path[..=path.rfind('/').unwrap_or(0)];
            let dir = if dir.is_empty() { "/" } else { dir };
            format!("{scheme}://{authority}{dir}{location}")
        }
    };
    let next = check(&absolute, allowed_hosts).map_err(|e| match e {
        Error::HostNotAllowed(_) => Error::RedirectToOtherHost,
        Error::InvalidUrl => Error::BadRedirect,
        other => other,
    })?;
    if next.host != origin.host || next.port != origin.port {
        return Err(Error::RedirectToOtherHost);
    }
    Ok(next)
}

fn has_scheme(s: &str) -> bool {
    // RFC 3986: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":"
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["img.example.test".into(), "cdn.example.test".into()]
    }

    #[test]
    fn https_on_an_allowed_host_passes() {
        let t = check("https://IMG.example.test/a/b.png", &hosts()).unwrap();
        assert_eq!(t.host, "img.example.test");
        assert_eq!(t.port, 443);
    }

    #[test]
    fn plain_http_is_refused() {
        let e = check("http://img.example.test/a.png", &hosts()).unwrap_err();
        assert!(matches!(e, Error::NotHttps), "{e:?}");
    }

    #[test]
    fn other_schemes_are_refused() {
        for url in ["file:///etc/passwd", "ftp://img.example.test/a.png"] {
            let e = check(url, &hosts()).unwrap_err();
            assert!(
                matches!(e, Error::NotHttps | Error::InvalidUrl),
                "{url}: {e:?}"
            );
        }
    }

    #[test]
    fn hosts_off_the_allowlist_are_refused() {
        for url in [
            "https://other.example.test/a.png",
            "https://sub.img.example.test/a.png",
            "https://img.example.test.evil.example/a.png",
            "https://127.0.0.1/a.png",
        ] {
            let e = check(url, &hosts()).unwrap_err();
            assert!(matches!(e, Error::HostNotAllowed(_)), "{url}: {e:?}");
        }
    }

    #[test]
    fn an_empty_allowlist_allows_nothing() {
        let e = check("https://img.example.test/a.png", &[]).unwrap_err();
        assert!(matches!(e, Error::HostNotAllowed(_)), "{e:?}");
    }

    #[test]
    fn user_info_is_refused() {
        let e = check(
            "https://img.example.test@other.example.test/a.png",
            &hosts(),
        )
        .unwrap_err();
        assert!(matches!(e, Error::InvalidUrl), "{e:?}");
    }

    #[test]
    fn garbage_is_invalid() {
        for url in ["", "not a url", "/relative.png", "https://"] {
            assert!(check(url, &hosts()).is_err(), "{url}");
        }
    }

    #[test]
    fn redirects_resolve_relative_locations() {
        let o = check("https://img.example.test/a/b.png", &hosts()).unwrap();
        let f = |loc| follow(loc, &o, &o, &hosts()).unwrap().url;
        assert_eq!(f("/c.png"), "https://img.example.test/c.png");
        assert_eq!(f("c.png"), "https://img.example.test/a/c.png");
        assert_eq!(
            f("//img.example.test/d.png"),
            "https://img.example.test/d.png"
        );
        assert_eq!(
            f("https://img.example.test/e.png"),
            "https://img.example.test/e.png"
        );
    }

    #[test]
    fn redirects_to_another_host_are_refused_even_if_allowed() {
        let o = check("https://img.example.test/a.png", &hosts()).unwrap();
        for loc in [
            "https://cdn.example.test/a.png",
            "https://other.example.test/a.png",
            "//cdn.example.test/a.png",
            "https://img.example.test:8443/a.png",
        ] {
            let e = follow(loc, &o, &o, &hosts()).unwrap_err();
            assert!(matches!(e, Error::RedirectToOtherHost), "{loc}: {e:?}");
        }
    }

    #[test]
    fn redirects_to_plain_http_are_refused() {
        let o = check("https://img.example.test/a.png", &hosts()).unwrap();
        let e = follow("http://img.example.test/a.png", &o, &o, &hosts()).unwrap_err();
        assert!(matches!(e, Error::NotHttps), "{e:?}");
    }

    #[test]
    fn an_empty_location_is_a_bad_redirect() {
        let o = check("https://img.example.test/a.png", &hosts()).unwrap();
        let e = follow("  ", &o, &o, &hosts()).unwrap_err();
        assert!(matches!(e, Error::BadRedirect), "{e:?}");
    }
}
