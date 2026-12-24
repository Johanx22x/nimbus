// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks on a feed's URL template, made when the feed is loaded or saved
//! (ADR 0018). Local and cheap: nothing is resolved or fetched here.
//!
//! A template is an absolute `https://` URL, or a plain `http://` URL to
//! this machine or a private network address, with placeholders in its
//! path, query or fragment only. `{{` and `}}` stand for literal braces,
//! as in the feed fetcher's templates (`sources::template`). A host may
//! be an internationalised name; it is checked in its punycode form. Filling the placeholders in, with
//! percent-encoding, is the feed fetcher's job; the fetcher must also
//! check the address it connects to, since a check on the text alone
//! cannot see where a redirect leads.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Longest template accepted, in bytes.
pub const MAX_LEN: usize = 2048;

/// Query parameter names that carry a key: a template that gives one a
/// literal value holds the key itself, which belongs in the keyring.
const KEY_PARAMS: [&str; 4] = ["apikey", "api_key", "api-key", "passkey"];

/// A placeholder a template may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Placeholder {
    /// The search text.
    Query,
    /// A season number.
    Season,
    /// An episode number.
    Episode,
    /// Torznab category ids, comma separated.
    Category,
    /// The feed's API key, from the keyring.
    ApiKey,
}

impl Placeholder {
    /// Every placeholder.
    pub const ALL: [Self; 5] = [
        Self::Query,
        Self::Season,
        Self::Episode,
        Self::Category,
        Self::ApiKey,
    ];

    /// The name written between braces.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Season => "season",
            Self::Episode => "episode",
            Self::Category => "category",
            Self::ApiKey => "apikey",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }
}

/// How a template reaches its feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// HTTPS.
    Https,
    /// Plain HTTP to this machine or the local network
    /// (`domain::net::is_local_host`), a carrier-grade NAT address
    /// (`100.64.0.0/10`, as Tailscale uses) included. Anyone on that network can read the request, key
    /// included: the feed editor shows a warning.
    LocalHttp,
}

/// Why a template is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    /// Empty.
    Empty,
    /// Longer than [`MAX_LEN`] bytes.
    TooLong,
    /// Holds whitespace or control characters.
    BadCharacter,
    /// Not an absolute `scheme://host` URL.
    NotAbsolute,
    /// A scheme other than `https` and `http`.
    Scheme,
    /// A placeholder, or a brace, in the scheme, host or port.
    PlaceholderInHost,
    /// A user name or password before the host.
    Credentials,
    /// No host, or a host or port that does not parse.
    BadHost,
    /// Plain HTTP to an address that is not this machine's or a private
    /// network's.
    PlainHttpToPublicHost,
    /// A placeholder this version does not know.
    UnknownPlaceholder(String),
    /// A brace without its pair, or braces inside braces.
    UnbalancedBrace,
    /// A key parameter with a literal value instead of `{apikey}`.
    KeyInTemplate,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the address is empty"),
            Self::TooLong => write!(f, "the address is longer than {MAX_LEN} bytes"),
            Self::BadCharacter => f.write_str("the address has spaces or control characters"),
            Self::NotAbsolute => f.write_str("the address must start with https://"),
            Self::Scheme => f.write_str("only https:// addresses are accepted"),
            Self::PlaceholderInHost => {
                f.write_str("placeholders are not allowed in the scheme, host or port")
            }
            Self::Credentials => f.write_str(
                "a user name or password in the address is not accepted; \
                 put a key in the key field and write {apikey}",
            ),
            Self::BadHost => f.write_str("the host or port is not valid"),
            Self::PlainHttpToPublicHost => f.write_str(
                "plain http:// is only accepted for this computer (localhost, 127.0.0.1, ::1) \
                 or a private network address; use https://",
            ),
            Self::UnknownPlaceholder(name) => {
                // Bounded: the name comes from the user's file.
                let name: String = name.chars().take(32).collect();
                write!(f, "unknown placeholder {{{name}}}")
            }
            Self::UnbalancedBrace => f.write_str("a brace in the address has no pair"),
            Self::KeyInTemplate => f.write_str(
                "the address holds a key; put it in the key field and write {apikey} instead",
            ),
        }
    }
}

impl std::error::Error for TemplateError {}

/// A checked URL template. Holds no secret: a key is only ever the
/// `{apikey}` placeholder, so the template is safe to show and store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlTemplate {
    raw: String,
    transport: Transport,
    used: Vec<Placeholder>,
}

impl UrlTemplate {
    /// Checks `raw`.
    ///
    /// # Errors
    ///
    /// The first [`TemplateError`] found.
    pub fn parse(raw: &str) -> Result<Self, TemplateError> {
        if raw.is_empty() {
            return Err(TemplateError::Empty);
        }
        if raw.len() > MAX_LEN {
            return Err(TemplateError::TooLong);
        }
        if raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || tracker::text::is_invisible(c))
        {
            return Err(TemplateError::BadCharacter);
        }
        let (scheme, rest) = raw.split_once("://").ok_or(TemplateError::NotAbsolute)?;
        if scheme.contains(['{', '}']) {
            return Err(TemplateError::PlaceholderInHost);
        }
        let plain = if scheme.eq_ignore_ascii_case("https") {
            false
        } else if scheme.eq_ignore_ascii_case("http") {
            true
        } else {
            return Err(TemplateError::Scheme);
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if authority.contains(['{', '}']) {
            return Err(TemplateError::PlaceholderInHost);
        }
        if authority.contains('@') {
            return Err(TemplateError::Credentials);
        }
        let host = parse_host(authority)?;
        let transport = if !plain {
            Transport::Https
        } else if host.is_local() {
            Transport::LocalHttp
        } else {
            return Err(TemplateError::PlainHttpToPublicHost);
        };
        let used = placeholders(tail)?;
        if holds_a_key(tail) {
            return Err(TemplateError::KeyInTemplate);
        }
        Ok(Self {
            raw: raw.to_owned(),
            transport,
            used,
        })
    }

    /// The template as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// How it reaches the feed.
    #[must_use]
    pub fn transport(&self) -> Transport {
        self.transport
    }

    /// Whether the template uses `placeholder`.
    #[must_use]
    pub fn uses(&self, placeholder: Placeholder) -> bool {
        self.used.contains(&placeholder)
    }
}

impl fmt::Display for UrlTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// The host part of an authority.
enum Host<'a> {
    Name(&'a str),
    Ip(IpAddr),
}

impl Host<'_> {
    /// This machine or the local network, as `domain::net` decides for
    /// every crate: loopback, private, shared (`100.64.0.0/10`, where
    /// Tailscale puts its nodes), link-local and unique local addresses,
    /// `localhost`, single-label names and local zones such as `.local`
    /// and `.lan`. Other names are never local here, as their address is
    /// not known until they resolve.
    fn is_local(&self) -> bool {
        match self {
            Self::Name(name) => domain::net::is_local_host(name),
            Self::Ip(ip) => domain::net::is_local_ip(*ip),
        }
    }
}

fn parse_host(authority: &str) -> Result<Host<'_>, TemplateError> {
    let bad = || TemplateError::BadHost;
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (ip, after) = inner.split_once(']').ok_or_else(bad)?;
        let ip: Ipv6Addr = ip.parse().map_err(|_| bad())?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or_else(bad)?),
        };
        (Host::Ip(IpAddr::V6(ip)), port)
    } else {
        let (name, port) = match authority.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (authority, None),
        };
        if name.is_empty() || name.contains([':', '[', ']']) {
            return Err(bad());
        }
        let host = if let Ok(ip) = name.parse::<Ipv4Addr>() {
            Host::Ip(IpAddr::V4(ip))
        } else if !name.is_ascii() {
            // An internationalised name: valid if it maps to punycode
            // (UTS 46). Percent-escapes are refused as for ASCII names.
            if name.contains('%') {
                return Err(bad());
            }
            match url::Host::parse(name) {
                Ok(url::Host::Domain(_)) => Host::Name(name),
                _ => return Err(bad()),
            }
        } else {
            let valid = name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
            // `127.1`, `0x7f.0.0.1`: URL parsers read these as IPv4
            // addresses, so they are neither names nor plain addresses.
            if !valid || domain::net::is_ambiguous_ipv4(name) {
                return Err(bad());
            }
            Host::Name(name)
        };
        (host, port)
    };
    if let Some(port) = port {
        let ok = !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p > 0);
        if !ok {
            return Err(bad());
        }
    }
    Ok(host)
}

/// The placeholders in the path, query and fragment. `{{` and `}}` are
/// literal braces, read left to right as the fetcher does.
fn placeholders(tail: &str) -> Result<Vec<Placeholder>, TemplateError> {
    let mut used = Vec::new();
    let mut rest = tail;
    while let Some(at) = rest.find(['{', '}']) {
        let brace = rest.as_bytes()[at];
        let after = &rest[at + 1..];
        if after.as_bytes().first() == Some(&brace) {
            // An escaped brace.
            rest = &after[1..];
            continue;
        }
        if brace == b'}' {
            return Err(TemplateError::UnbalancedBrace);
        }
        let close = after
            .find(['{', '}'])
            .ok_or(TemplateError::UnbalancedBrace)?;
        if after.as_bytes()[close] == b'{' {
            return Err(TemplateError::UnbalancedBrace);
        }
        let name = &after[..close];
        let p = Placeholder::from_name(name)
            .ok_or_else(|| TemplateError::UnknownPlaceholder(name.to_owned()))?;
        if !used.contains(&p) {
            used.push(p);
        }
        rest = &after[close + 1..];
    }
    Ok(used)
}

/// Whether a key parameter in the query has a literal value.
fn holds_a_key(tail: &str) -> bool {
    let Some((_, query)) = tail.split_once('?') else {
        return false;
    };
    let query = query.split('#').next().unwrap_or("");
    query.split('&').any(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        KEY_PARAMS.iter().any(|k| name.eq_ignore_ascii_case(k))
            && !value.is_empty()
            && value != "{apikey}"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(raw: &str) -> TemplateError {
        UrlTemplate::parse(raw).unwrap_err()
    }

    #[test]
    fn an_https_template_with_known_placeholders_is_accepted() {
        let t = UrlTemplate::parse(
            "https://indexer.example/api?t=book&q={query}&cat={category}&apikey={apikey}",
        )
        .unwrap();
        assert_eq!(t.transport(), Transport::Https);
        assert!(t.uses(Placeholder::Query));
        assert!(t.uses(Placeholder::Category));
        assert!(t.uses(Placeholder::ApiKey));
        assert!(!t.uses(Placeholder::Season));
        // A plain feed has no placeholder at all.
        let plain = UrlTemplate::parse("https://feeds.example:8443/rss").unwrap();
        assert!(Placeholder::ALL.iter().all(|p| !plain.uses(*p)));
    }

    #[test]
    fn placeholders_outside_the_path_and_query_are_refused() {
        for raw in [
            "https://{query}.example/rss",
            "https://feeds.example:{season}/rss",
            "{apikey}://feeds.example/rss",
            "https://feeds.{x/rss",
        ] {
            assert_eq!(err(raw), TemplateError::PlaceholderInHost, "{raw}");
        }
    }

    #[test]
    fn unknown_and_broken_placeholders_are_refused() {
        assert_eq!(
            err("https://feeds.example/?q={title}"),
            TemplateError::UnknownPlaceholder("title".into())
        );
        assert_eq!(
            err("https://feeds.example/?q={Query}"),
            TemplateError::UnknownPlaceholder("Query".into())
        );
        for raw in [
            "https://feeds.example/?q={query",
            "https://feeds.example/?q=query}",
            "https://feeds.example/?q={qu{ery}",
            "https://feeds.example/?q={{query}",
            "https://feeds.example/?q={query}}}}",
        ] {
            assert_eq!(err(raw), TemplateError::UnbalancedBrace, "{raw}");
        }
    }

    #[test]
    fn doubled_braces_are_literal_as_in_the_fetcher() {
        let t = UrlTemplate::parse("https://feeds.example/{{x}}?q={{query}}").unwrap();
        assert!(
            Placeholder::ALL.iter().all(|p| !t.uses(*p)),
            "no placeholder"
        );
        let t = UrlTemplate::parse("https://feeds.example/?a={{{query}}}").unwrap();
        assert!(
            t.uses(Placeholder::Query),
            "a placeholder between literal braces"
        );
        // Not in the host, even escaped.
        assert_eq!(
            err("https://feeds{{x}}.example/rss"),
            TemplateError::PlaceholderInHost
        );
    }

    #[test]
    fn internationalised_hosts_are_accepted_over_https() {
        for raw in [
            "https://bücher.example/rss?q={query}",
            "https://インデックス.example/api",
            "https://xn--bcher-kva.example/rss",
        ] {
            let t = UrlTemplate::parse(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(t.transport(), Transport::Https, "{raw}");
        }
        // Never local, so never over plain http.
        assert_eq!(
            err("http://bücher.example/rss"),
            TemplateError::PlainHttpToPublicHost
        );
        for raw in [
            "https://bü%63her.example/rss",
            "https://b\u{fffd}ü.example/rss",
        ] {
            assert!(UrlTemplate::parse(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn plain_http_only_reaches_this_machine_or_a_private_network() {
        for raw in [
            "http://localhost:9117/api?q={query}",
            "http://LOCALHOST/rss",
            "http://127.0.0.1:9696/api",
            "http://127.8.9.10/api",
            "http://10.0.0.5/api",
            "http://172.16.0.1/api",
            "http://172.31.255.255/api",
            "http://192.168.1.20:8080/api",
            "http://[::1]:9117/api",
            "http://[fd12:3456::1]/api",
            "http://[fc00::1]/api",
            "http://[::ffff:192.168.0.1]/api",
            // Carrier-grade NAT space, where Tailscale puts its nodes.
            "http://100.64.0.1:9696/api",
            "http://100.101.102.103/api",
            "http://100.127.255.255/api",
            // Link-local, single-label names and local zones.
            "http://169.254.0.1/api",
            "http://[fe80::1]/api",
            "http://nas:9117/api",
            "http://indexer.local/api",
            "http://indexer.lan./api",
        ] {
            let t = UrlTemplate::parse(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(t.transport(), Transport::LocalHttp, "{raw}");
        }
        for raw in [
            "http://feeds.example/rss",
            "http://indexer.localhost.example/rss",
            "http://172.32.0.1/api",
            "http://192.0.2.1/api",
            "http://[2001:db8::1]/api",
            "http://[::ffff:192.0.2.1]/api",
            "http://0x7f.1/api",
            "http://127.1/api",
            "http://2130706433/api",
            "http://100.63.255.255/api",
            "http://100.128.0.1/api",
        ] {
            assert!(
                matches!(
                    err(raw),
                    TemplateError::PlainHttpToPublicHost | TemplateError::BadHost
                ),
                "{raw}"
            );
        }
    }

    #[test]
    fn other_schemes_and_shapes_are_refused() {
        assert_eq!(err(""), TemplateError::Empty);
        assert_eq!(err("feeds.example/rss"), TemplateError::NotAbsolute);
        for raw in [
            "file:///etc/passwd",
            "ftp://feeds.example/",
            "data://x",
            "magnet://x",
        ] {
            assert_eq!(err(raw), TemplateError::Scheme, "{raw}");
        }
        assert_eq!(
            err("https://user:secret@feeds.example/rss"),
            TemplateError::Credentials
        );
        for raw in [
            "https:///rss",
            "https://feeds.example:/rss",
            "https://feeds.example:0/rss",
            "https://feeds.example:70000/rss",
            "https://[::1/rss",
            "https://[::1]x/rss",
            "https://fe%65ds.example/rss",
        ] {
            assert_eq!(err(raw), TemplateError::BadHost, "{raw}");
        }
        assert_eq!(
            err("https://feeds.example/a b"),
            TemplateError::BadCharacter
        );
        assert_eq!(
            err("https://feeds.example/\u{202e}"),
            TemplateError::BadCharacter
        );
        let long = format!("https://feeds.example/{}", "a".repeat(MAX_LEN));
        assert_eq!(err(&long), TemplateError::TooLong);
    }

    #[test]
    fn a_literal_key_in_the_template_is_refused() {
        for raw in [
            "https://indexer.example/api?q={query}&apikey=FICTIONAL0123",
            "https://indexer.example/api?API_KEY=FICTIONAL0123",
            "https://indexer.example/api?passkey=FICTIONAL0123#top",
        ] {
            assert_eq!(err(raw), TemplateError::KeyInTemplate, "{raw}");
        }
        // The placeholder, and an empty value, are fine.
        UrlTemplate::parse("https://indexer.example/api?apikey={apikey}").unwrap();
        UrlTemplate::parse("https://indexer.example/api?apikey=").unwrap();
        // Only the query counts.
        UrlTemplate::parse("https://indexer.example/apikey=x/rss").unwrap();
    }

    #[test]
    fn error_messages_are_bounded_and_name_no_key() {
        let raw = format!("https://feeds.example/?q={{{}}}", "x".repeat(500));
        let shown = err(&raw).to_string();
        assert!(shown.len() < 80, "{shown}");
        let shown = err("https://indexer.example/api?apikey=FICTIONAL0123").to_string();
        assert!(!shown.contains("FICTIONAL"), "{shown}");
    }
}
