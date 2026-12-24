// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One feed request: where it may go, how long it may take, how much it
//! may bring back.
//!
//! The client is the same stack as the tracker and the cover fetcher:
//! blocking ureq over rustls with the platform verifier and the aws-lc-rs
//! provider, no cookies, no decompression, and no proxy from the
//! environment (a proxy would resolve the name itself, out of reach of
//! the address check). On top of it:
//!
//! - `https` only, unless the feed is [`Network::Local`] with plain HTTP
//!   allowed;
//! - a [`Network::Public`] feed reaches only internet addresses, a
//!   [`Network::Local`] one only this machine and the local network
//!   (`domain::net::is_local_ip`). The host is checked as written, and
//!   then every address it resolves to, in the resolver ureq connects
//!   with: the connection goes to the very addresses that were checked,
//!   so a name that resolves once to a public address and then to a local
//!   one (DNS rebinding) cannot slip through. One address of the wrong
//!   kind refuses the whole answer;
//! - redirects are followed by hand, at most [`MAX_REDIRECTS`], each
//!   under the same rules and none to another scheme; for a local feed's
//!   torrent link, a redirect off the feed's origin follows the public
//!   rules instead ([`Client::get_or_elsewhere`]);
//! - connect, per-read and total timeouts, the total covering every
//!   redirect and the body;
//! - the body capped while it streams, whatever `Content-Length` says;
//! - a `Content-Type` that is plainly not a feed (HTML, JSON, images) is
//!   refused before the body is read; a .torrent must come as
//!   `application/x-bittorrent` or `application/octet-stream`, and a
//!   redirect to a `magnet:` link is taken as the torrent.
//!
//! Errors carry no URL and no text from the server's transport layer, so
//! none can carry the key.

use std::fmt;
use std::io::{self, ErrorKind};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use domain::net::{is_ambiguous_ipv4, is_local_host, is_local_ip};
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use url::{Host, Url};

use crate::search::{FetchLimits, RedirectError, SearchError};

/// Redirects followed in one request, at most.
pub const MAX_REDIRECTS: u32 = 3;

/// ureq adds its timeouts to an `Instant`, which panics on overflow; no
/// timeout needs to be longer than this.
const MAX_TIMEOUT: Duration = Duration::from_hours(24 * 365);

/// Which addresses a feed may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    /// Internet addresses only, over `https`.
    Public,
    /// This machine and the local network only (`domain::net`): an
    /// indexer proxy on the user's own machine or LAN. The user marks a
    /// feed local by giving it such a host (ADR 0018).
    Local {
        /// Plain `http` is allowed too: the user wrote an `http://`
        /// template. Anyone on that network can read the requests, key
        /// included.
        plain_http: bool,
    },
}

impl Network {
    /// The network a template's own host implies: [`Network::Local`]
    /// (with plain HTTP when its scheme is `http`) for a host
    /// `domain::net::is_local_host` calls local, else
    /// [`Network::Public`].
    ///
    /// # Errors
    ///
    /// [`SearchError::PlainHttp`] for an `http` template to any other
    /// host, and [`SearchError::LocalAddress`] for a numeric host that is
    /// not a plain address (`127.1`).
    pub fn of(template: &crate::template::UrlTemplate) -> Result<Self, SearchError> {
        let origin = Url::parse(template.origin()).map_err(|_| SearchError::LocalAddress)?;
        let local = match origin.host() {
            Some(Host::Ipv4(ip)) => is_local_ip(ip.into()),
            Some(Host::Ipv6(ip)) => is_local_ip(ip.into()),
            Some(Host::Domain(name)) => {
                if is_ambiguous_ipv4(name) {
                    return Err(SearchError::LocalAddress);
                }
                is_local_host(name)
            }
            None => return Err(SearchError::LocalAddress),
        };
        let http = origin.scheme() == "http";
        match (local, http) {
            (true, plain_http) => Ok(Self::Local { plain_http }),
            (false, false) => Ok(Self::Public),
            (false, true) => Err(SearchError::PlainHttp),
        }
    }

    fn allows_http(self) -> bool {
        matches!(self, Self::Local { plain_http: true })
    }
}

/// Test-only widening of the rules, so the suite can play a public feed
/// against a server on 127.0.0.1. Never built outside `cfg(test)`.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct TestNet {
    /// Plain `http` on any feed.
    pub plain_http: bool,
    /// Loopback addresses count as public.
    pub loopback_is_public: bool,
    /// Names answered without DNS, with these addresses.
    pub hosts: Vec<(String, Vec<IpAddr>)>,
}

/// The rules one feed's requests follow.
#[derive(Clone, Debug)]
struct Rules {
    network: Network,
    #[cfg(test)]
    test: TestNet,
}

impl Rules {
    fn allows_http(&self) -> bool {
        #[cfg(test)]
        if self.test.plain_http {
            return true;
        }
        self.network.allows_http()
    }

    /// Whether this feed may connect to `ip`; the error to give if not.
    fn check_ip(&self, ip: IpAddr) -> Result<(), SearchError> {
        #[cfg(test)]
        if self.test.loopback_is_public && ip.is_loopback() {
            return match self.network {
                Network::Public => Ok(()),
                Network::Local { .. } => Err(SearchError::NotLocal),
            };
        }
        match (self.network, is_local_ip(ip)) {
            (Network::Public, true) => Err(SearchError::LocalAddress),
            (Network::Local { .. }, false) => Err(SearchError::NotLocal),
            _ => Ok(()),
        }
    }

    /// The checks on a URL before anything is resolved: its scheme, no
    /// credentials, and its host as written.
    fn check_url(&self, url: &Url) -> Result<(), SearchError> {
        match url.scheme() {
            "https" => {}
            "http" if self.allows_http() => {}
            "http" => return Err(SearchError::PlainHttp),
            _ => return Err(SearchError::BadUrl),
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(SearchError::BadUrl);
        }
        match url.host() {
            Some(Host::Ipv4(ip)) => self.check_ip(ip.into()),
            Some(Host::Ipv6(ip)) => self.check_ip(ip.into()),
            Some(Host::Domain(name)) => {
                // The url crate already turns `127.1` and `0x7f.0.0.1`
                // into addresses; this catches what it leaves as a name.
                if is_ambiguous_ipv4(name) {
                    return Err(SearchError::LocalAddress);
                }
                #[cfg(test)]
                if self.test.hosts.iter().any(|(h, _)| h == name) {
                    return Ok(());
                }
                if self.network == Network::Public && is_local_host(name) {
                    return Err(SearchError::LocalAddress);
                }
                // A local feed's name is judged by the addresses it
                // resolves to.
                Ok(())
            }
            None => Err(SearchError::BadUrl),
        }
    }
}

/// The resolver ureq connects with: it resolves as usual, then refuses
/// the whole answer if any address is one the feed may not reach.
struct Guard {
    rules: Arc<Rules>,
    inner: DefaultResolver,
}

impl fmt::Debug for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guard")
            .field("network", &self.rules.network)
            .finish_non_exhaustive()
    }
}

/// The resolver's refusal, carried through ureq as [`ureq::Error::Other`].
#[derive(Debug)]
struct Refused(SearchError);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Refused {}

impl Resolver for Guard {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.lookup(uri, config, timeout)?;
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        for addr in &addrs {
            self.rules
                .check_ip(addr.ip())
                .map_err(|e| ureq::Error::Other(Box::new(Refused(e))))?;
        }
        Ok(addrs)
    }
}

impl Guard {
    fn lookup(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        #[cfg(test)]
        if let Some(host) = uri.host() {
            let port = uri
                .port_u16()
                .unwrap_or(if uri.scheme_str() == Some("http") {
                    80
                } else {
                    443
                });
            if let Some((_, ips)) = self.rules.test.hosts.iter().find(|(h, _)| h == host) {
                let mut out = self.empty();
                for ip in ips.iter().take(16) {
                    out.push(std::net::SocketAddr::new(*ip, port));
                }
                return Ok(out);
            }
        }
        self.inner.resolve(uri, config, timeout)
    }
}

/// A feed's HTTP client.
pub(crate) struct Client {
    agent: ureq::Agent,
    rules: Arc<Rules>,
    limits: FetchLimits,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("network", &self.rules.network)
            .finish_non_exhaustive()
    }
}

/// The value the server sees; no personal data, no URL.
fn user_agent() -> String {
    format!("{}/{}", domain::product::NAME, env!("CARGO_PKG_VERSION"))
}

fn cap(d: Duration) -> Duration {
    d.min(MAX_TIMEOUT)
}

impl Client {
    pub fn new(network: Network, limits: FetchLimits) -> Self {
        Self::build(
            Rules {
                network,
                #[cfg(test)]
                test: TestNet::default(),
            },
            limits,
        )
    }

    #[cfg(test)]
    pub fn with_test_net(network: Network, limits: FetchLimits, test: TestNet) -> Self {
        Self::build(Rules { network, test }, limits)
    }

    fn build(rules: Rules, limits: FetchLimits) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(!rules.allows_http())
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_resolve(Some(cap(limits.connect_timeout)))
            .timeout_connect(Some(cap(limits.connect_timeout)))
            .timeout_per_read(Some(cap(limits.read_timeout)))
            .timeout_per_write(Some(cap(limits.read_timeout)))
            .timeout_global(Some(cap(limits.total_timeout)))
            .max_response_header_size(64 * 1024)
            .user_agent(user_agent())
            .build();
        let rules = Arc::new(rules);
        let guard = Guard {
            rules: Arc::clone(&rules),
            inner: DefaultResolver::default(),
        };
        Self {
            agent: ureq::Agent::with_parts(config, DefaultConnector::new(), guard),
            rules,
            limits,
        }
    }

    /// Checks `url` without connecting: what a request would refuse
    /// before resolving anything.
    pub fn precheck(&self, url: &Url) -> Result<(), SearchError> {
        self.rules.check_url(url)
    }

    /// GETs `url`, following redirects under the rules, and returns the
    /// body, or for [`Expect::Torrent`] the magnet link a redirect led to.
    pub fn get(&self, url: &Url, expect: Expect) -> Result<Fetched, SearchError> {
        self.get_or_elsewhere(url, expect, None)
    }

    /// As [`Client::get`], but a redirect off `url`'s origin is followed
    /// by `elsewhere` (with its rules) instead, sharing the redirect count
    /// and the total timeout. A local feed's torrent links take this
    /// path: its own origin is the user's, while where a download
    /// redirects to is whatever the remote item said.
    pub fn get_or_elsewhere(
        &self,
        url: &Url,
        expect: Expect,
        elsewhere: Option<&Self>,
    ) -> Result<Fetched, SearchError> {
        let deadline = Instant::now().checked_add(cap(self.limits.total_timeout));
        self.follow(url.clone(), expect, deadline, 0, elsewhere)
    }

    fn follow(
        &self,
        mut current: Url,
        expect: Expect,
        deadline: Option<Instant>,
        mut redirects: u32,
        elsewhere: Option<&Self>,
    ) -> Result<Fetched, SearchError> {
        let origin = current.origin();
        loop {
            self.rules.check_url(&current)?;
            let left =
                deadline.map_or(MAX_TIMEOUT, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(SearchError::Timeout);
            }
            let resp = self
                .agent
                .get(current.as_str())
                .config()
                .timeout_global(Some(left))
                .build()
                .header("Accept", expect.accept())
                .call()
                .map_err(map_error)?;
            let status = resp.status().as_u16();
            let header = |name: &str| {
                resp.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let location = header("location").ok_or(SearchError::Status(status))?;
                let location = location.trim();
                if expect == Expect::Torrent
                    && location
                        .get(..7)
                        .is_some_and(|s| s.eq_ignore_ascii_case("magnet:"))
                {
                    return Ok(Fetched::Magnet(location.to_owned()));
                }
                if redirects == MAX_REDIRECTS {
                    return Err(SearchError::Redirect(RedirectError::TooMany));
                }
                redirects += 1;
                let next = current
                    .join(location)
                    .map_err(|_| SearchError::Redirect(RedirectError::Invalid))?;
                if next.scheme() != current.scheme() {
                    return Err(SearchError::Redirect(RedirectError::SchemeChanged));
                }
                if let Some(other) = elsewhere
                    && next.origin() != origin
                {
                    return other.follow(next, expect, deadline, redirects, None);
                }
                current = next;
                continue;
            }
            match status {
                200..=299 => {}
                401 | 403 => return Err(SearchError::Unauthorized(status)),
                429 => return Err(SearchError::RateLimited),
                _ => return Err(SearchError::Status(status)),
            }
            expect.check_content_type(header("content-type").as_deref())?;
            let limit = match expect {
                Expect::Feed => self.limits.parse.max_document_bytes,
                Expect::Torrent => self.limits.max_torrent_bytes,
            };
            let max = u64::try_from(limit).unwrap_or(u64::MAX);
            let length = header("content-length").and_then(|v| v.trim().parse::<u64>().ok());
            if length.is_some_and(|n| n > max) {
                return Err(SearchError::TooLarge { limit });
            }
            return resp
                .into_body()
                .into_with_config()
                .limit(max)
                .read_to_vec()
                .map(Fetched::Body)
                .map_err(map_error);
        }
    }
}

/// What a request is for: it decides the `Accept` header, the types
/// accepted and the size cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Expect {
    /// A feed or capabilities document, capped at the parser's limit.
    Feed,
    /// A .torrent file, capped at [`FetchLimits::max_torrent_bytes`]; a
    /// redirect to a `magnet:` link ends the request with that link.
    Torrent,
}

impl Expect {
    fn accept(self) -> &'static str {
        match self {
            Self::Feed => {
                "application/rss+xml, application/atom+xml, application/xml;q=0.9, \
                 text/xml;q=0.9, */*;q=0.1"
            }
            Self::Torrent => "application/x-bittorrent, application/octet-stream;q=0.5",
        }
    }

    fn check_content_type(self, value: Option<&str>) -> Result<(), SearchError> {
        match self {
            Self::Feed => check_content_type(value),
            Self::Torrent => check_torrent_type(value),
        }
    }
}

/// What a request brought back.
#[derive(Debug)]
pub(crate) enum Fetched {
    /// The body.
    Body(Vec<u8>),
    /// A redirect to this `magnet:` link (only for [`Expect::Torrent`]).
    Magnet(String),
}

/// Refuses a .torrent answer whose `Content-Type` is not
/// `application/x-bittorrent` or `application/octet-stream`; no header
/// passes.
fn check_torrent_type(value: Option<&str>) -> Result<(), SearchError> {
    let essence = essence(value);
    if essence.is_empty()
        || essence == "application/x-bittorrent"
        || essence == "application/octet-stream"
    {
        Ok(())
    } else {
        Err(SearchError::ContentType(shown_type(&essence)))
    }
}

fn essence(value: Option<&str>) -> String {
    value
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// A type as shown to the user: only token characters, and bounded.
fn shown_type(essence: &str) -> String {
    essence
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "/+-.".contains(*c))
        .take(64)
        .collect()
}

/// Refuses a `Content-Type` that is plainly not a feed. No header, XML of
/// any kind (`*/xml`, `*/*+xml`), `text/plain` and
/// `application/octet-stream` pass: servers label feeds loosely, and the
/// parser decides.
fn check_content_type(value: Option<&str>) -> Result<(), SearchError> {
    let essence = essence(value);
    let ok = essence.is_empty()
        || essence.ends_with("/xml")
        || essence.ends_with("+xml")
        || essence == "text/plain"
        || essence == "application/octet-stream";
    if ok {
        Ok(())
    } else {
        Err(SearchError::ContentType(shown_type(&essence)))
    }
}

fn map_error(e: ureq::Error) -> SearchError {
    use ureq::{Error as U, Timeout as T};
    match e {
        U::Other(inner) => match inner.downcast::<Refused>() {
            Ok(refused) => refused.0,
            Err(_) => SearchError::Connection,
        },
        U::HostNotFound | U::ConnectionFailed | U::Timeout(T::Resolve | T::Connect) => {
            SearchError::Unreachable
        }
        U::Timeout(_) => SearchError::Timeout,
        U::RequireHttpsOnly(_) => SearchError::PlainHttp,
        U::BodyExceedsLimit(limit) => SearchError::TooLarge {
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
        },
        U::Tls(_) | U::Rustls(_) | U::Pem(_) => SearchError::Tls,
        U::Io(io) => io_error(io),
        _ => SearchError::Connection,
    }
}

fn io_error(e: io::Error) -> SearchError {
    // A body read wraps ureq's own errors in an io::Error.
    if e.get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<ureq::Error>)
    {
        return map_error(ureq::Error::from(e));
    }
    match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => SearchError::Timeout,
        ErrorKind::ConnectionRefused
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkDown
        | ErrorKind::AddrNotAvailable => SearchError::Unreachable,
        _ => SearchError::Connection,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::UrlTemplate;

    #[test]
    fn content_types() {
        for ok in [
            None,
            Some(""),
            Some("application/rss+xml; charset=utf-8"),
            Some("application/atom+xml"),
            Some("Application/XML"),
            Some("text/xml"),
            Some("text/plain"),
            Some("application/octet-stream"),
        ] {
            assert_eq!(check_content_type(ok), Ok(()), "{ok:?}");
        }
        for bad in ["text/html", "application/json", "image/png", "video/mp4"] {
            assert!(
                matches!(
                    check_content_type(Some(bad)),
                    Err(SearchError::ContentType(_))
                ),
                "{bad}"
            );
        }
        let Err(SearchError::ContentType(shown)) =
            check_content_type(Some(&format!("text/<b>{}", "x".repeat(200))))
        else {
            panic!()
        };
        assert_eq!(shown.len(), 64);
        assert!(!shown.contains('<'));
    }

    #[test]
    fn torrent_content_types() {
        for ok in [
            None,
            Some("application/x-bittorrent"),
            Some("Application/Octet-Stream; x=1"),
        ] {
            assert_eq!(check_torrent_type(ok), Ok(()), "{ok:?}");
        }
        for bad in ["text/html", "application/rss+xml", "text/plain"] {
            assert!(
                matches!(
                    check_torrent_type(Some(bad)),
                    Err(SearchError::ContentType(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_network_follows_the_templates_host() {
        let of = |t: &str| Network::of(&UrlTemplate::parse(t).unwrap());
        assert_eq!(of("https://feed.example.test/rss"), Ok(Network::Public));
        assert_eq!(
            of("http://192.168.1.20:9117/api?q={query}"),
            Ok(Network::Local { plain_http: true })
        );
        assert_eq!(
            of("https://nas.lan/api"),
            Ok(Network::Local { plain_http: false })
        );
        assert_eq!(
            of("http://localhost:9117/api"),
            Ok(Network::Local { plain_http: true })
        );
        assert_eq!(
            of("http://feed.example.test/rss"),
            Err(SearchError::PlainHttp)
        );
    }

    #[test]
    fn urls_are_checked_before_resolving() {
        let public = Client::new(Network::Public, FetchLimits::default());
        let local = Client::new(Network::Local { plain_http: false }, FetchLimits::default());
        let check = |c: &Client, u: &str| c.precheck(&Url::parse(u).unwrap());
        assert_eq!(check(&public, "https://feed.example.test/"), Ok(()));
        for (url, err) in [
            ("http://feed.example.test/", SearchError::PlainHttp),
            ("ftp://feed.example.test/", SearchError::BadUrl),
            ("https://u:p@feed.example.test/", SearchError::BadUrl),
            ("https://127.0.0.1/", SearchError::LocalAddress),
            ("https://127.1/", SearchError::LocalAddress),
            ("https://0x7f.0.0.1/", SearchError::LocalAddress),
            ("https://[::1]/", SearchError::LocalAddress),
            ("https://[::ffff:10.0.0.1]/", SearchError::LocalAddress),
            ("https://localhost/", SearchError::LocalAddress),
            ("https://router/", SearchError::LocalAddress),
            ("https://box.home.arpa/", SearchError::LocalAddress),
        ] {
            assert_eq!(check(&public, url), Err(err), "{url}");
        }
        assert_eq!(check(&local, "https://192.168.1.20/"), Ok(()));
        assert_eq!(check(&local, "https://nas.lan/"), Ok(()));
        assert_eq!(
            check(&local, "http://192.168.1.20/"),
            Err(SearchError::PlainHttp)
        );
        assert_eq!(
            check(&local, "https://203.0.113.7/"),
            Err(SearchError::NotLocal)
        );
    }
}
