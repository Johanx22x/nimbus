// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One GET, without following redirects. The policy (redirects, sizes,
//! types) lives in the fetcher; the transport only moves bytes.
//!
//! The real transport is ureq over rustls with the platform verifier and
//! the aws-lc-rs provider, the same stack as the tracker:
//!
//! - HTTPS only, enforced by ureq as well as by the URL checks;
//! - redirects are returned as is, so the fetcher decides;
//! - no cookie store (ureq's `cookies` feature is off) and no
//!   decompression (no `gzip` feature), so a compressed bomb cannot grow;
//! - connect and per-read timeouts.

use std::{
    io::{self, Read},
    sync::Arc,
};

use crate::{Limits, error::Error};

/// What the fetcher asks for.
pub(crate) struct Request<'a> {
    pub url: &'a str,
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

impl Ureq {
    pub fn new(limits: &Limits) -> Self {
        Self::build(limits, true)
    }

    /// `https_only` is off only in tests, against the plain local server.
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
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_resolve(Some(limits.connect_timeout))
            .timeout_connect(Some(limits.connect_timeout))
            .timeout_per_read(Some(limits.read_timeout))
            .timeout_per_write(Some(limits.read_timeout))
            .max_response_header_size(64 * 1024)
            .user_agent(user_agent())
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Transport for Ureq {
    fn get(&self, req: &Request<'_>) -> Result<Response, Error> {
        let mut r = self
            .agent
            .get(req.url)
            .header("Accept", "image/jpeg, image/png, image/webp, image/gif");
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
fn timeouts(t: &Ureq) -> (Option<std::time::Duration>, Option<std::time::Duration>) {
    let c = t.agent.config();
    (c.timeouts().connect, c.timeout_per_read())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        sync::Mutex,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    /// One scripted connection: what to write after reading the request.
    type Script = Box<dyn FnOnce(&mut TcpStream) + Send>;

    /// A plain HTTP server on 127.0.0.1 that runs one script per
    /// connection and records each request head.
    struct Server {
        port: u16,
        heads: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn start(scripts: Vec<Script>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let heads = Arc::new(Mutex::new(Vec::new()));
            let recorded = heads.clone();
            thread::spawn(move || {
                for script in scripts {
                    let Ok((mut stream, _)) = listener.accept() else {
                        return;
                    };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        head.push_str(&line.to_ascii_lowercase());
                    }
                    recorded.lock().unwrap().push(head);
                    script(&mut stream);
                }
            });
            Self { port, heads }
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}/cover.png", self.port)
        }

        fn heads(&self) -> Vec<String> {
            self.heads.lock().unwrap().clone()
        }
    }

    fn reply(raw: &'static str) -> Script {
        Box::new(move |s| {
            let _ = s.write_all(raw.as_bytes());
        })
    }

    fn plain(limits: &Limits) -> Ureq {
        Ureq::build(limits, false)
    }

    fn get(t: &Ureq, url: &str) -> Result<Response, Error> {
        t.get(&Request {
            url,
            if_none_match: None,
            if_modified_since: None,
        })
    }

    #[test]
    fn the_user_agent_is_generic() {
        let server = Server::start(vec![reply(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )]);
        get(&plain(&Limits::default()), &server.url()).unwrap();
        let head = &server.heads()[0];
        let ua = head
            .lines()
            .find_map(|l| l.strip_prefix("user-agent: "))
            .unwrap()
            .trim();
        assert_eq!(ua, format!("teno/{}", env!("CARGO_PKG_VERSION")));
        assert_eq!(user_agent(), format!("Teno/{}", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn cookies_are_never_sent_back() {
        let set = "HTTP/1.1 200 OK\r\nSet-Cookie: id=FICTIONAL; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let server = Server::start(vec![reply(set), reply(set)]);
        let t = plain(&Limits::default());
        get(&t, &server.url()).unwrap();
        get(&t, &server.url()).unwrap();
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
                url: &server.url(),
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
        let server = Server::start(vec![reply("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")]);
        let e = get(&Ureq::new(&Limits::default()), &server.url())
            .err()
            .unwrap();
        assert!(matches!(e, Error::NotHttps), "{e:?}");
        assert_eq!(server.heads().len(), 0);
    }

    #[test]
    fn redirects_are_returned_not_followed() {
        let server = Server::start(vec![reply(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/elsewhere.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )]);
        let r = get(&plain(&Limits::default()), &server.url()).unwrap();
        assert_eq!(r.status, 302);
        assert_eq!(
            r.location.as_deref(),
            Some("http://127.0.0.1:9/elsewhere.png")
        );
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
        let e = get(&plain(&limits), &server.url()).err().unwrap();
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
        let mut r = get(&plain(&limits), &server.url()).unwrap();
        let started = Instant::now();
        let mut buf = Vec::new();
        let e = r.body.read_to_end(&mut buf).unwrap_err();
        assert!(matches!(io_error(&e), Error::Timeout), "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn the_connect_timeout_is_set() {
        // A connect that hangs cannot be produced reliably on a test
        // machine; check that the agent carries the limit instead.
        let limits = Limits {
            connect_timeout: Duration::from_millis(1234),
            read_timeout: Duration::from_millis(567),
            ..Limits::default()
        };
        assert_eq!(
            timeouts(&Ureq::new(&limits)),
            (
                Some(Duration::from_millis(1234)),
                Some(Duration::from_millis(567))
            )
        );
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

    #[test]
    fn content_length_is_reported_but_not_trusted_by_the_reader() {
        // Chunked, no Content-Length: the body is as long as the server
        // likes, and only the fetcher's counter stops it.
        let server = Server::start(vec![Box::new(|s: &mut TcpStream| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..4 {
                let _ = write!(s, "{:x}\r\n", chunk.len());
                let _ = s.write_all(&chunk);
                let _ = s.write_all(b"\r\n");
            }
            let _ = s.write_all(b"0\r\n\r\n");
        })]);
        let mut r = get(&plain(&Limits::default()), &server.url()).unwrap();
        assert_eq!(r.content_length, None);
        let mut buf = Vec::new();
        r.body.read_to_end(&mut buf).unwrap();
        assert_eq!(buf.len(), 256 * 1024);
    }
}
