// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! URL checks: HTTPS only, hosts on the allowlist, and redirects that stay
//! on the host they started from. Checked URLs are normalised (scheme and
//! host in lower case, no default port, no fragment), so spelling variants
//! of one URL share one cache entry.

use ureq::http::Uri;

use crate::error::{Error, Result};

/// The scheme every URL must have. Only the transport tests, which run a
/// plain local server, use another.
pub(crate) const HTTPS: &str = "https";

/// A URL that passed the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// Normalised: what is requested, and what the cache key hashes.
    pub url: String,
    /// Lower case, without a port.
    pub host: String,
    pub port: u16,
}

fn default_port(scheme: &str) -> u16 {
    if scheme == "http" { 80 } else { 443 }
}

/// Parses `url` and checks it against the rules and the allowlist.
///
/// Hosts are compared exactly, in lower case: `img.example.test` does not
/// allow `cdn.img.example.test`, and a trailing dot is a different host.
pub(crate) fn check(url: &str, allowed_hosts: &[String], scheme: &str) -> Result<Target> {
    let url = url.split_once('#').map_or(url, |(u, _)| u);
    let uri: Uri = url.parse().map_err(|_| Error::InvalidUrl)?;
    let got = uri.scheme_str().ok_or(Error::InvalidUrl)?;
    if !got.eq_ignore_ascii_case(scheme) {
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
    let port = authority.port_u16().unwrap_or(default_port(scheme));
    let port_part = if port == default_port(scheme) {
        String::new()
    } else {
        format!(":{port}")
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    let path = if path.is_empty() { "/" } else { path };
    Ok(Target {
        url: format!("{scheme}://{host}{port_part}{path}"),
        host,
        port,
    })
}

/// The normalised form of `url` for the cache key, without the allowlist;
/// a URL that does not parse is used as given.
pub(crate) fn normalise(url: &str, scheme: &str) -> String {
    let host = url
        .parse::<Uri>()
        .ok()
        .and_then(|u| u.host().map(str::to_owned))
        .unwrap_or_default();
    check(url, &[host], scheme).map_or_else(|_| url.to_owned(), |t| t.url)
}

/// Resolves a `Location` header against the URL that returned it
/// (RFC 3986, section 5.2), and checks that it stays on `origin`'s host and
/// port.
pub(crate) fn follow(
    location: &str,
    current: &Target,
    origin: &Target,
    allowed_hosts: &[String],
    scheme: &str,
) -> Result<Target> {
    let location = location.trim();
    if location.is_empty() {
        return Err(Error::BadRedirect);
    }
    let absolute = resolve(&current.url, location).ok_or(Error::BadRedirect)?;
    let next = check(&absolute, allowed_hosts, scheme).map_err(|e| match e {
        Error::HostNotAllowed(_) => Error::RedirectToOtherHost,
        Error::InvalidUrl => Error::BadRedirect,
        other => other,
    })?;
    if next.host != origin.host || next.port != origin.port {
        return Err(Error::RedirectToOtherHost);
    }
    Ok(next)
}

/// The components of a URI reference (RFC 3986, appendix B), without the
/// fragment.
struct Parts<'a> {
    scheme: Option<&'a str>,
    authority: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
}

fn split(s: &str) -> Parts<'_> {
    let s = s.split_once('#').map_or(s, |(u, _)| u);
    let (scheme, rest) = match s.find([':', '/', '?']) {
        Some(i) if s.as_bytes()[i] == b':' && i > 0 => (Some(&s[..i]), &s[i + 1..]),
        _ => (None, s),
    };
    let (authority, rest) = match rest.strip_prefix("//") {
        Some(r) => {
            let end = r.find(['/', '?']).unwrap_or(r.len());
            (Some(&r[..end]), &r[end..])
        }
        None => (None, rest),
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    Parts {
        scheme,
        authority,
        path,
        query,
    }
}

/// RFC 3986, section 5.2.2, for an absolute `base`. `None` when the result
/// has no authority but a path starting with `//`, which would read back
/// as an authority (section 5.2.4 leaves this case to the caller).
fn resolve(base: &str, reference: &str) -> Option<String> {
    let b = split(base);
    let r = split(reference);
    let (scheme, authority, path, query);
    if let Some(s) = r.scheme {
        scheme = s;
        authority = r.authority;
        path = remove_dot_segments(r.path);
        query = r.query;
    } else {
        scheme = b.scheme.unwrap_or_default();
        if r.authority.is_some() {
            authority = r.authority;
            path = remove_dot_segments(r.path);
            query = r.query;
        } else {
            authority = b.authority;
            if r.path.is_empty() {
                path = b.path.to_owned();
                query = r.query.or(b.query);
            } else {
                path = if r.path.starts_with('/') {
                    remove_dot_segments(r.path)
                } else {
                    remove_dot_segments(&merge(&b, r.path))
                };
                query = r.query;
            }
        }
    }
    if authority.is_none() && path.starts_with("//") {
        return None;
    }
    let mut out = format!("{scheme}:");
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    }
    out.push_str(&path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    Some(out)
}

/// RFC 3986, section 5.2.3.
fn merge(base: &Parts<'_>, path: &str) -> String {
    if base.authority.is_some() && base.path.is_empty() {
        format!("/{path}")
    } else {
        let dir = base.path.rfind('/').map_or("", |i| &base.path[..=i]);
        format!("{dir}{path}")
    }
}

/// RFC 3986, section 5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut input = path;
    let mut out: Vec<&str> = Vec::new();
    while !input.is_empty() {
        if let Some(r) = input.strip_prefix("../") {
            input = r;
        } else if let Some(r) = input.strip_prefix("./") {
            input = r;
        } else if input.starts_with("/./") {
            input = &input[2..];
        } else if input == "/." {
            input = "/";
        } else if input.starts_with("/../") || input == "/.." {
            input = if input == "/.." { "/" } else { &input[3..] };
            out.pop();
        } else if input == "." || input == ".." {
            input = "";
        } else {
            let start = usize::from(input.starts_with('/'));
            let end = input[start..].find('/').map_or(input.len(), |i| i + start);
            out.push(&input[..end]);
            input = &input[end..];
        }
    }
    out.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["img.example.test".into(), "cdn.example.test".into()]
    }

    fn ok(url: &str) -> Target {
        check(url, &hosts(), HTTPS).unwrap()
    }

    fn err(url: &str) -> Error {
        check(url, &hosts(), HTTPS).unwrap_err()
    }

    #[test]
    fn https_on_an_allowed_host_passes() {
        let t = ok("https://img.example.test/a/b.png");
        assert_eq!(t.host, "img.example.test");
        assert_eq!(t.port, 443);
        assert_eq!(t.url, "https://img.example.test/a/b.png");
    }

    #[test]
    fn urls_are_normalised() {
        for url in [
            "HTTPS://IMG.example.TEST/a/B.png?x=1",
            "https://img.example.test:443/a/B.png?x=1",
            "https://img.example.test/a/B.png?x=1#frag",
        ] {
            assert_eq!(ok(url).url, "https://img.example.test/a/B.png?x=1", "{url}");
        }
        assert_eq!(
            ok("https://img.example.test:8443/a.png").url,
            "https://img.example.test:8443/a.png"
        );
        assert_eq!(
            ok("https://img.example.test").url,
            "https://img.example.test/"
        );
        assert_eq!(
            normalise("https://Other.Example.Test:443/a.png", HTTPS),
            "https://other.example.test/a.png"
        );
        assert_eq!(normalise("not a url", HTTPS), "not a url");
    }

    #[test]
    fn plain_http_is_refused() {
        assert!(matches!(
            err("http://img.example.test/a.png"),
            Error::NotHttps
        ));
    }

    #[test]
    fn other_schemes_are_refused() {
        for url in ["file:///etc/passwd", "ftp://img.example.test/a.png"] {
            let e = err(url);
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
            let e = err(url);
            assert!(matches!(e, Error::HostNotAllowed(_)), "{url}: {e:?}");
        }
    }

    #[test]
    fn an_empty_allowlist_allows_nothing() {
        let e = check("https://img.example.test/a.png", &[], HTTPS).unwrap_err();
        assert!(matches!(e, Error::HostNotAllowed(_)), "{e:?}");
    }

    #[test]
    fn user_info_is_refused() {
        let e = err("https://img.example.test@other.example.test/a.png");
        assert!(matches!(e, Error::InvalidUrl), "{e:?}");
    }

    #[test]
    fn garbage_is_invalid() {
        for url in ["", "not a url", "/relative.png", "https://"] {
            assert!(check(url, &hosts(), HTTPS).is_err(), "{url}");
        }
    }

    fn follow_ok(base: &str, loc: &str) -> String {
        let o = ok(base);
        follow(loc, &o, &o, &hosts(), HTTPS).unwrap().url
    }

    #[test]
    fn redirects_resolve_relative_references() {
        let base = "https://img.example.test/a/b/c.png?q=1";
        for (loc, want) in [
            ("/x.png", "https://img.example.test/x.png"),
            ("x.png", "https://img.example.test/a/b/x.png"),
            ("./x.png", "https://img.example.test/a/b/x.png"),
            ("../x.png", "https://img.example.test/a/x.png"),
            ("../../x.png", "https://img.example.test/x.png"),
            ("../../../../x.png", "https://img.example.test/x.png"),
            ("/a/./b/../x.png", "https://img.example.test/a/x.png"),
            ("..", "https://img.example.test/a/"),
            (".", "https://img.example.test/a/b/"),
            ("?v=2", "https://img.example.test/a/b/c.png?v=2"),
            ("x.png?v=2", "https://img.example.test/a/b/x.png?v=2"),
            ("#top", "https://img.example.test/a/b/c.png?q=1"),
            ("x.png#top", "https://img.example.test/a/b/x.png"),
            ("//img.example.test/d.png", "https://img.example.test/d.png"),
            (
                "https://img.example.test/e/../f.png",
                "https://img.example.test/f.png",
            ),
            (
                "HTTPS://IMG.EXAMPLE.TEST:443/g.png",
                "https://img.example.test/g.png",
            ),
        ] {
            assert_eq!(follow_ok(base, loc), want, "{loc}");
        }
    }

    #[test]
    fn the_rfc_examples_resolve() {
        // RFC 3986, section 5.4.1, on an HTTPS base.
        let base = "https://a/b/c/d;p?q";
        for (r, want) in [
            ("g", "https://a/b/c/g"),
            ("./g", "https://a/b/c/g"),
            ("g/", "https://a/b/c/g/"),
            ("/g", "https://a/g"),
            ("?y", "https://a/b/c/d;p?y"),
            ("g?y", "https://a/b/c/g?y"),
            (";x", "https://a/b/c/;x"),
            ("", "https://a/b/c/d;p?q"),
            ("../", "https://a/b/"),
            ("../g", "https://a/b/g"),
            ("../..", "https://a/"),
            ("../../g", "https://a/g"),
            ("../../../g", "https://a/g"),
            ("/./g", "https://a/g"),
            ("/../g", "https://a/g"),
            ("g.", "https://a/b/c/g."),
            ("..g", "https://a/b/c/..g"),
            ("./../g", "https://a/b/g"),
            ("g/./h", "https://a/b/c/g/h"),
            ("g/../h", "https://a/b/c/h"),
        ] {
            assert_eq!(resolve(base, r).as_deref(), Some(want), "{r:?}");
        }
    }

    #[test]
    fn redirects_to_another_host_are_refused_even_if_allowed() {
        let o = ok("https://img.example.test/a.png");
        for loc in [
            "https://cdn.example.test/a.png",
            "https://other.example.test/a.png",
            "//cdn.example.test/a.png",
            "https://img.example.test:8443/a.png",
        ] {
            let e = follow(loc, &o, &o, &hosts(), HTTPS).unwrap_err();
            assert!(matches!(e, Error::RedirectToOtherHost), "{loc}: {e:?}");
        }
    }

    #[test]
    fn redirects_to_plain_http_are_refused() {
        let o = ok("https://img.example.test/a.png");
        let e = follow("http://img.example.test/a.png", &o, &o, &hosts(), HTTPS).unwrap_err();
        assert!(matches!(e, Error::NotHttps), "{e:?}");
    }

    #[test]
    fn a_path_that_would_read_as_an_authority_is_a_bad_redirect() {
        let o = ok("https://img.example.test/a.png");
        for loc in [
            "https:/..//img.example.test/x.png",
            "https:/.//img.example.test/x.png",
        ] {
            let e = follow(loc, &o, &o, &hosts(), HTTPS).unwrap_err();
            assert!(matches!(e, Error::BadRedirect), "{loc}: {e:?}");
        }
    }

    #[test]
    fn an_empty_location_is_a_bad_redirect() {
        let o = ok("https://img.example.test/a.png");
        let e = follow("  ", &o, &o, &hosts(), HTTPS).unwrap_err();
        assert!(matches!(e, Error::BadRedirect), "{e:?}");
    }
}
