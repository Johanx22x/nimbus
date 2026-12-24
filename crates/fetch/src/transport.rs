// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One GET, without following redirects. The policy (redirects, sizes,
//! types) lives in the fetcher; the transport only moves bytes.
//!
//! The real transport is ureq over rustls with the platform verifier and
//! the aws-lc-rs provider, the same stack as the tracker:
//!
//! - HTTPS only, enforced by ureq as well as by the URL checks;
//! - redirects are returned as is, so the fetcher decides;
//! - no proxy from the environment;
//! - no cookie store (ureq's `cookies` feature is off) and no
//!   decompression (no `gzip` feature), so a compressed bomb cannot grow;
//! - connect and per-read timeouts, and a total deadline per fetch that
//!   covers every redirect and the body.

use std::{
    io::{self, Read},
    sync::Arc,
    time::Instant,
};

use crate::{Limits, error::Error};

/// What the fetcher asks for.
pub(crate) struct Request<'a> {
    pub url: &'a str,
    /// The whole call, body included, must end by then; `None` when the
    /// total timeout is too large to be a point in time.
    pub deadline: Option<Instant>,
    pub if_none_match: Option<&'a str>,
    pub if_modified_since: Option<&'a str>,
}

/// What came back. Header values are only those the fetcher reads.
pub(crate) struct Response {
    pub status: u16,
    pub location: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Only a hint: the body is counted as it streams.
    pub content_length: Option<u64>,
    pub body: Box<dyn Read + Send>,
}

pub(crate) trait Transport: Send + Sync {
    fn get(&self, req: &Request<'_>) -> Result<Response, Error>;
}

/// The value the server sees; no personal data, no URL.
pub(crate) fn user_agent() -> String {
    format!("{}/{}", domain::product::NAME, env!("CARGO_PKG_VERSION"))
}

/// The ureq transport.
pub(crate) struct Ureq {
    agent: ureq::Agent,
}

/// Idle connections kept per host, matching the app's download lane.
pub(crate) const MAX_IDLE_PER_HOST: usize = 6;

impl Ureq {
    pub fn new(limits: &Limits) -> Self {
        Self::build(limits, true)
    }

    /// Plain HTTP, for tests against the local server only.
    #[cfg(test)]
    pub fn plain(limits: &Limits) -> Self {
        Self::build(limits, false)
    }

    fn build(limits: &Limits, https_only: bool) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(https_only)
            // ureq reads a proxy from the environment by default
            // (`HTTPS_PROXY`, `ALL_PROXY`, ...); the proxy would then
            // resolve and connect, and the host checks would apply to a
            // host nobody vetted.
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_resolve(Some(cap(limits.connect_timeout)))
            .timeout_connect(Some(cap(limits.connect_timeout)))
            .timeout_per_read(Some(cap(limits.read_timeout)))
            .timeout_per_write(Some(cap(limits.read_timeout)))
            // Each call also gets what is left of the fetch's deadline.
            .timeout_global(Some(cap(limits.total_timeout)))
            .max_response_header_size(64 * 1024)
            // The app downloads up to six images at once from one host;
            // keep that many connections for reuse instead of three.
            .max_idle_connections_per_host(MAX_IDLE_PER_HOST)
            .user_agent(user_agent())
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Transport for Ureq {
    fn get(&self, req: &Request<'_>) -> Result<Response, Error> {
        let mut r = self.agent.get(req.url);
        if let Some(deadline) = req.deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout);
            }
            r = r.config().timeout_global(Some(left)).build();
        }
        let mut r = r.header("Accept", "image/jpeg, image/png, image/webp, image/gif");
        if let Some(v) = req.if_none_match {
            r = r.header("If-None-Match", v);
        }
        if let Some(v) = req.if_modified_since {
            r = r.header("If-Modified-Since", v);
        }
        let resp = r.call().map_err(map_error)?;
        let h = resp.headers();
        let text = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let status = resp.status().as_u16();
        let location = text("location");
        let etag = text("etag");
        let last_modified = text("last-modified");
        let content_length = text("content-length").and_then(|v| v.trim().parse().ok());
        Ok(Response {
            status,
            location,
            etag,
            last_modified,
            content_length,
            body: Box::new(TimeoutReader(resp.into_body().into_reader())),
        })
    }
}

/// ureq adds its timeouts to an `Instant`, which panics on overflow; no
/// timeout needs to be longer than this.
const MAX_TIMEOUT: std::time::Duration = std::time::Duration::from_hours(24 * 365);

fn cap(d: std::time::Duration) -> std::time::Duration {
    d.min(MAX_TIMEOUT)
}

/// Body read errors come back as `Other` wrapping a ureq timeout; this
/// turns them into `TimedOut`, which the fetcher maps to
/// [`Error::Timeout`].
struct TimeoutReader<R>(R);

impl<R: Read> Read for TimeoutReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|e| {
            let timed_out = e
                .get_ref()
                .and_then(|i| i.downcast_ref::<ureq::Error>())
                .is_some_and(|u| matches!(u, ureq::Error::Timeout(_)));
            if timed_out {
                io::Error::new(io::ErrorKind::TimedOut, "read timed out")
            } else {
                e
            }
        })
    }
}

fn map_error(e: ureq::Error) -> Error {
    use ureq::{Error as U, Timeout as T};
    match e {
        U::HostNotFound | U::ConnectionFailed | U::Timeout(T::Resolve | T::Connect) => {
            Error::Offline
        }
        U::Timeout(_) => Error::Timeout,
        U::RequireHttpsOnly(_) => Error::NotHttps,
        U::Io(io) => io_error(&io),
        other => Error::Transport(other.to_string()),
    }
}

/// Network-level I/O errors during a call or a body read.
pub(crate) fn io_error(e: &io::Error) -> Error {
    use io::ErrorKind as K;
    match e.kind() {
        K::TimedOut | K::WouldBlock => Error::Timeout,
        K::ConnectionRefused
        | K::NetworkUnreachable
        | K::HostUnreachable
        | K::NetworkDown
        | K::AddrNotAvailable => Error::Offline,
        _ => Error::Transport(e.to_string()),
    }
}

/// The timeouts the agent was built with, for the tests.
#[cfg(test)]
fn timeouts(
    t: &Ureq,
) -> (
    Option<std::time::Duration>,
    Option<std::time::Duration>,
    Option<std::time::Duration>,
) {
    let c = t.agent.config();
    (
        c.timeouts().connect,
        c.timeout_per_read(),
        c.timeouts().global,
    )
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        net::{TcpListener, TcpStream},
        thread,
        time::{Duration, Instant},
    };

    use super::*;
    use crate::test_support::{Server, reply};

    fn plain(limits: &Limits) -> Ureq {
        Ureq::plain(limits)
    }

    fn get(t: &Ureq, url: &str) -> Result<Response, Error> {
        t.get(&Request {
            url,
            deadline: Some(Instant::now() + Duration::from_secs(30)),
            if_none_match: None,
            if_modified_since: None,
        })
    }

    #[test]
    fn the_user_agent_is_generic_and_nothing_asks_for_compression() {
        let server = Server::start(vec![reply(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )]);
        get(&plain(&Limits::default()), &server.url("/a.png")).unwrap();
        let head = &server.heads()[0];
        let ua = head
            .lines()
            .find_map(|l| l.strip_prefix("user-agent: "))
            .unwrap()
            .trim();
        // The test server's head is lower-cased.
        let name = domain::product::NAME;
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(ua, format!("{}/{version}", name.to_lowercase()));
        assert_eq!(user_agent(), format!("{name}/{version}"));
        assert!(!head.contains("accept-encoding"), "{head}");
    }

    #[test]
    fn cookies_are_never_sent_back() {
        let set = "HTTP/1.1 200 OK\r\nSet-Cookie: id=FICTIONAL; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let server = Server::start(vec![reply(set), reply(set)]);
        let t = plain(&Limits::default());
        get(&t, &server.url("/a.png")).unwrap();
        get(&t, &server.url("/a.png")).unwrap();
        let heads = server.heads();
        assert_eq!(heads.len(), 2);
        assert!(!heads[1].contains("cookie"), "{}", heads[1]);
    }

    #[test]
    fn conditional_headers_are_sent() {
        let server = Server::start(vec![reply(
            "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n",
        )]);
        let r = plain(&Limits::default())
            .get(&Request {
                url: &server.url("/a.png"),
                deadline: Some(Instant::now() + Duration::from_secs(30)),
                if_none_match: Some("\"v1\""),
                if_modified_since: Some("Tue, 01 Dec 2026 00:00:00 GMT"),
            })
            .unwrap();
        assert_eq!(r.status, 304);
        let head = &server.heads()[0];
        assert!(head.contains("if-none-match: \"v1\""), "{head}");
        assert!(
            head.contains("if-modified-since: tue, 01 dec 2026 00:00:00 gmt"),
            "{head}"
        );
    }

    #[test]
    fn plain_http_is_refused_before_connecting() {
        // Nobody accepts: a connect would still complete into the backlog,
        // where a non-blocking accept finds it.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let e = get(
            &Ureq::new(&Limits::default()),
            &format!("http://127.0.0.1:{port}/a.png"),
        )
        .err()
        .unwrap();
        assert!(matches!(e, Error::NotHttps), "{e:?}");
        listener.set_nonblocking(true).unwrap();
        let accepted = listener.accept();
        assert!(
            matches!(&accepted, Err(e) if e.kind() == io::ErrorKind::WouldBlock),
            "the client connected: {accepted:?}"
        );
    }

    #[test]
    fn redirects_are_returned_not_followed() {
        // The redirect points back at the same server, which would answer
        // 200 if ureq followed it.
        let server = Server::start(vec![]);
        let location = server.url("/elsewhere.png");
        server.push(vec![
            reply(format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )),
            reply("HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        ]);
        let r = get(&plain(&Limits::default()), &server.url("/a.png")).unwrap();
        assert_eq!(r.status, 302);
        assert_eq!(r.location.as_deref(), Some(location.as_str()));
        assert_eq!(server.heads().len(), 1);
    }

    #[test]
    fn a_silent_server_times_out() {
        let server = Server::start(vec![Box::new(|_s: &mut TcpStream| {
            thread::sleep(Duration::from_secs(3));
        })]);
        let limits = Limits {
            read_timeout: Duration::from_millis(300),
            ..Limits::default()
        };
        let started = Instant::now();
        let e = get(&plain(&limits), &server.url("/a.png")).err().unwrap();
        assert!(matches!(e, Error::Timeout), "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_body_that_stalls_times_out() {
        let server = Server::start(vec![Box::new(|s: &mut TcpStream| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n\x89PNG");
            let _ = s.flush();
            thread::sleep(Duration::from_secs(3));
        })]);
        let limits = Limits {
            read_timeout: Duration::from_millis(300),
            ..Limits::default()
        };
        let mut r = get(&plain(&limits), &server.url("/a.png")).unwrap();
        let started = Instant::now();
        let mut buf = Vec::new();
        let e = r.body.read_to_end(&mut buf).unwrap_err();
        assert!(matches!(io_error(&e), Error::Timeout), "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_dripping_body_hits_the_deadline() {
        // One byte every 100 ms never trips the 20 s read timeout.
        let server = Server::start(vec![Box::new(|s: &mut TcpStream| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n");
            for _ in 0..30 {
                if s.write_all(b"x").and_then(|()| s.flush()).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        })]);
        let t = plain(&Limits::default());
        let started = Instant::now();
        let mut r = t
            .get(&Request {
                url: &server.url("/a.png"),
                deadline: Some(started + Duration::from_millis(500)),
                if_none_match: None,
                if_modified_since: None,
            })
            .unwrap();
        let mut buf = Vec::new();
        let e = r.body.read_to_end(&mut buf).unwrap_err();
        assert!(matches!(io_error(&e), Error::Timeout), "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_spent_deadline_does_not_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let e = plain(&Limits::default())
            .get(&Request {
                url: &format!("http://127.0.0.1:{port}/a.png"),
                deadline: Some(Instant::now()),
                if_none_match: None,
                if_modified_since: None,
            })
            .err()
            .unwrap();
        assert!(matches!(e, Error::Timeout), "{e:?}");
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }

    #[test]
    fn the_timeouts_are_set() {
        // A connect that hangs cannot be produced reliably on a test
        // machine; check that the agent carries the limits instead.
        let limits = Limits {
            connect_timeout: Duration::from_millis(1234),
            read_timeout: Duration::from_millis(567),
            total_timeout: Duration::from_millis(8910),
            ..Limits::default()
        };
        assert_eq!(
            timeouts(&Ureq::new(&limits)),
            (
                Some(Duration::from_millis(1234)),
                Some(Duration::from_millis(567)),
                Some(Duration::from_millis(8910)),
            )
        );
    }

    #[test]
    fn huge_timeouts_do_not_overflow() {
        let server = Server::start(vec![reply(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )]);
        let limits = Limits {
            connect_timeout: Duration::MAX,
            read_timeout: Duration::MAX,
            total_timeout: Duration::MAX,
            ..Limits::default()
        };
        let r = plain(&limits)
            .get(&Request {
                url: &server.url("/a.png"),
                deadline: None,
                if_none_match: None,
                if_modified_since: None,
            })
            .unwrap();
        assert_eq!(r.status, 200);
    }

    #[test]
    fn a_closed_port_is_offline() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let e = get(
            &plain(&Limits::default()),
            &format!("http://127.0.0.1:{port}/a.png"),
        )
        .err()
        .unwrap();
        assert!(matches!(e, Error::Offline), "{e:?}");
    }
}
