// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The HTTP side shared by adapters: one JSON POST endpoint behind the
//! rate limiter.
//!
//! - TLS through rustls with the platform verifier (the system CA store)
//!   and the aws-lc-rs provider; no bundled root certificates.
//! - HTTPS only, and redirects are never followed, so the bearer token
//!   cannot reach another host.
//! - Every response body is bounded, and every call has timeouts.
//! - A 429 is retried at most [`MAX_RETRIES`] times, after the wait the
//!   server asked for, unless that wait is longer than
//!   [`MAX_BLOCKING_WAIT`]: then the call returns
//!   [`Error::RateLimited`] at once and the caller decides.

use std::{
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    error::Error,
    limiter::{Limiter, Observed},
    token::AccessToken,
};

/// A 429 is retried at most this many times.
pub(crate) const MAX_RETRIES: u32 = 2;
/// Responses larger than this are refused. A whole list of 1,447 entries
/// was well below it (docs/spikes/s4.md).
pub(crate) const MAX_BODY: u64 = 16 * 1024 * 1024;
/// The longest a single call sleeps for the limiter before giving up with
/// [`Error::RateLimited`]. Just over the tracker's one-minute window.
pub(crate) const MAX_BLOCKING_WAIT: Duration = Duration::from_secs(65);
/// Whole call, from connect to the last body byte.
const TIMEOUT_GLOBAL: Duration = Duration::from_secs(30);
/// Connecting, TLS included.
const TIMEOUT_CONNECT: Duration = Duration::from_secs(10);

/// Time, injectable so tests do not sleep.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn wall(&self) -> SystemTime;
    fn sleep(&self, d: Duration);
}

struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }
    fn sleep(&self, d: Duration) {
        thread::sleep(d);
    }
}

/// Settings that tests change; production uses [`Settings::default`].
pub(crate) struct Settings {
    pub https_only: bool,
    pub timeout_global: Duration,
    pub max_body: u64,
    pub clock: Arc<dyn Clock>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            https_only: true,
            timeout_global: TIMEOUT_GLOBAL,
            max_body: MAX_BODY,
            clock: Arc::new(RealClock),
        }
    }
}

/// What came back: the status, and the body if it was JSON.
pub(crate) struct Response {
    pub status: u16,
    /// The body as JSON, or why it could not be read as JSON.
    pub body: Result<Value, String>,
}

pub(crate) struct Http {
    agent: ureq::Agent,
    endpoint: String,
    max_body: u64,
    limiter: Mutex<Limiter>,
    clock: Arc<dyn Clock>,
    /// Fuzzing only: the response every call gets, with no network.
    #[cfg(fuzzing)]
    canned: Mutex<Option<(u16, Result<Value, String>)>>,
}

impl Http {
    /// A client for one endpoint, with the limiter starting at
    /// `per_minute`.
    pub fn new(endpoint: &str, per_minute: u32, settings: Settings) -> Self {
        debug_assert!(
            !settings.https_only || endpoint.starts_with("https://"),
            "API endpoints are HTTPS only"
        );
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(settings.https_only)
            // ureq reads a proxy from the environment by default
            // (`HTTPS_PROXY`, `ALL_PROXY`, ...): the token would then go
            // through a host the user's shell chose, not the tracker's.
            .proxy(None)
            .http_status_as_error(false)
            // The bearer token must never follow a redirect anywhere. With
            // 0, ureq returns the 3xx response as is.
            .max_redirects(0)
            .timeout_global(Some(settings.timeout_global))
            .timeout_connect(Some(TIMEOUT_CONNECT))
            .max_response_header_size(64 * 1024)
            .user_agent(user_agent())
            .build();
        let now = settings.clock.now();
        Self {
            agent: ureq::Agent::new_with_config(config),
            endpoint: endpoint.to_owned(),
            max_body: settings.max_body,
            limiter: Mutex::new(Limiter::new(per_minute, now)),
            clock: settings.clock,
            #[cfg(fuzzing)]
            canned: Mutex::new(None),
        }
    }

    /// Fuzzing only: every later call answers `status` with `body`, read
    /// as JSON as a real response is, and the network is never used.
    #[cfg(fuzzing)]
    pub fn set_canned(&self, status: u16, body: &[u8]) {
        let body = serde_json::from_slice::<Value>(body).map_err(|e| e.to_string());
        *self.canned.lock().unwrap_or_else(PoisonError::into_inner) = Some((status, body));
    }

    /// Waits for the limiter, or fails if the wait is too long.
    fn acquire(&self) -> Result<(), Error> {
        loop {
            let wait = self
                .limiter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .wait_time(self.clock.now());
            if wait.is_zero() {
                return Ok(());
            }
            if wait > MAX_BLOCKING_WAIT {
                return Err(Error::RateLimited {
                    retry_in: Some(wait),
                });
            }
            self.clock.sleep(wait);
        }
    }

    /// POSTs `body` as JSON, with the token as a bearer header if given.
    pub fn post_json(&self, body: &Value, token: Option<&AccessToken>) -> Result<Response, Error> {
        #[cfg(fuzzing)]
        if let Some((status, body)) = self
            .canned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Ok(Response { status, body });
        }
        for _attempt in 0..=MAX_RETRIES {
            self.acquire()?;
            let mut req = self
                .agent
                .post(&self.endpoint)
                .header("Accept", "application/json");
            if let Some(t) = token {
                let bearer = Zeroizing::new(format!("Bearer {}", t.expose()));
                req = req.header("Authorization", bearer.as_str());
            }
            let mut resp = req
                .send_json(body)
                .map_err(|e| Error::Transport(crate::error::clean(&e.to_string())))?;
            let status = resp.status().as_u16();
            let observed = observe(resp.headers(), status);
            self.limiter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .observe(observed, self.clock.now(), self.clock.wall());
            if status == 429 {
                continue;
            }
            let body = resp
                .body_mut()
                .with_config()
                .limit(self.max_body)
                .read_json::<Value>()
                .map_err(|e| e.to_string());
            return Ok(Response { status, body });
        }
        // Still limited: report the wait the server asked for last.
        let retry_in = self
            .limiter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .blocked_for(self.clock.now());
        Err(Error::RateLimited { retry_in })
    }
}

fn user_agent() -> String {
    format!(
        "{}/{} (+{})",
        domain::product::BINARY,
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_REPOSITORY")
    )
}

fn header_u64(h: &ureq::http::HeaderMap, name: &str) -> Option<u64> {
    h.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn observe(h: &ureq::http::HeaderMap, status: u16) -> Observed {
    Observed {
        limit: header_u64(h, "x-ratelimit-limit").and_then(|v| u32::try_from(v).ok()),
        remaining: header_u64(h, "x-ratelimit-remaining").and_then(|v| u32::try_from(v).ok()),
        retry_after: header_u64(h, "retry-after"),
        reset_at: header_u64(h, "x-ratelimit-reset"),
        too_many: status == 429,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::UNIX_EPOCH;

    use serde_json::json;

    use super::*;
    use crate::test_server::{Canned, FakeServer};

    /// A clock that only moves when slept on.
    pub(crate) struct FakeClock {
        start: Instant,
        offset: Mutex<Duration>,
        pub slept: Mutex<Vec<Duration>>,
    }

    impl FakeClock {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                start: Instant::now(),
                offset: Mutex::new(Duration::ZERO),
                slept: Mutex::new(Vec::new()),
            })
        }
        pub fn total_slept(&self) -> Duration {
            self.slept.lock().unwrap().iter().sum()
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.start + *self.offset.lock().unwrap()
        }
        fn wall(&self) -> SystemTime {
            UNIX_EPOCH + Duration::from_secs(1_000_000) + *self.offset.lock().unwrap()
        }
        fn sleep(&self, d: Duration) {
            *self.offset.lock().unwrap() += d;
            self.slept.lock().unwrap().push(d);
        }
    }

    pub(crate) fn test_settings(clock: Arc<FakeClock>) -> Settings {
        Settings {
            https_only: false,
            timeout_global: Duration::from_secs(5),
            max_body: MAX_BODY,
            clock,
        }
    }

    fn token() -> AccessToken {
        AccessToken::parse("FICTIONAL-token-for-tests-only").unwrap()
    }

    #[test]
    fn sends_json_with_the_bearer_and_reads_json() {
        let server = FakeServer::start(vec![Canned::json(200, r#"{"data":{"ok":1}}"#)]);
        let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
        let r = http
            .post_json(&json!({"query": "q"}), Some(&token()))
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body.unwrap(), json!({"data":{"ok":1}}));
        let req = &server.requests()[0];
        assert_eq!(req.method, "POST");
        assert_eq!(
            req.header("authorization").as_deref(),
            Some("Bearer FICTIONAL-token-for-tests-only")
        );
        assert!(
            req.header("user-agent")
                .unwrap()
                .starts_with(&format!("{}/", domain::product::BINARY))
        );
        assert_eq!(
            serde_json::from_str::<Value>(&req.body).unwrap(),
            json!({"query": "q"})
        );
    }

    #[test]
    fn no_token_no_authorization_header() {
        let server = FakeServer::start(vec![Canned::json(200, "{}")]);
        let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
        http.post_json(&json!({}), None).unwrap();
        assert_eq!(server.requests()[0].header("authorization"), None);
    }

    #[test]
    fn a_429_is_retried_after_the_servers_wait() {
        let server = FakeServer::start(vec![
            Canned::json(429, "{}").with_header("Retry-After", "7"),
            Canned::json(200, r#"{"data":1}"#),
        ]);
        let clock = FakeClock::new();
        let http = Http::new(&server.url(), 30, test_settings(clock.clone()));
        let r = http.post_json(&json!({}), None).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(server.requests().len(), 2);
        // 7 s blocked, then the emptied bucket refills one token (2 s at
        // 30 per minute).
        let slept = clock.total_slept();
        assert!(slept >= Duration::from_secs(7), "{slept:?}");
        assert!(slept <= Duration::from_secs(10), "{slept:?}");
    }

    #[test]
    fn gives_up_after_the_retries() {
        let server = FakeServer::start(vec![
            Canned::json(429, "{}").with_header("Retry-After", "1"),
            Canned::json(429, "{}").with_header("Retry-After", "1"),
            Canned::json(429, "{}").with_header("Retry-After", "1"),
            Canned::json(200, "{}"),
        ]);
        let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
        let e = http.post_json(&json!({}), None).err().unwrap();
        assert_eq!(
            e,
            Error::RateLimited {
                retry_in: Some(Duration::from_secs(1))
            }
        );
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn a_long_server_wait_returns_instead_of_blocking() {
        let server = FakeServer::start(vec![
            Canned::json(429, "{}").with_header("Retry-After", "600"),
            Canned::json(200, "{}"),
        ]);
        let clock = FakeClock::new();
        let http = Http::new(&server.url(), 30, test_settings(clock.clone()));
        let e = http.post_json(&json!({}), None).err().unwrap();
        assert_eq!(
            e,
            Error::RateLimited {
                retry_in: Some(Duration::from_secs(600))
            }
        );
        assert_eq!(clock.total_slept(), Duration::ZERO);
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn requests_are_paced_by_the_server_limit() {
        let mut canned = Vec::new();
        for _ in 0..5 {
            canned.push(Canned::json(200, "{}").with_header("X-RateLimit-Limit", "60"));
        }
        let server = FakeServer::start(canned);
        let clock = FakeClock::new();
        let http = Http::new(&server.url(), 30, test_settings(clock.clone()));
        for _ in 0..5 {
            http.post_json(&json!({}), None).unwrap();
        }
        // A burst of 3, then one per second at 60 per minute.
        let slept = clock.total_slept();
        assert!(
            (slept.as_secs_f64() - 2.0).abs() < 0.01,
            "{slept:?} slept for 5 requests"
        );
    }

    #[test]
    fn redirects_are_not_followed() {
        let server = FakeServer::start(vec![
            Canned::json(302, "{}").with_header("Location", "http://127.0.0.1:9/elsewhere"),
        ]);
        let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
        let r = http.post_json(&json!({}), Some(&token())).unwrap();
        assert_eq!(r.status, 302);
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn bodies_are_bounded() {
        let big = format!(r#"{{"data":"{}"}}"#, "x".repeat(4096));
        let server = FakeServer::start(vec![Canned::json(200, &big)]);
        let mut settings = test_settings(FakeClock::new());
        settings.max_body = 1024;
        let http = Http::new(&server.url(), 30, settings);
        let r = http.post_json(&json!({}), None).unwrap();
        assert!(r.body.is_err(), "a 4 KiB body passed a 1 KiB limit");
    }

    #[test]
    fn a_silent_server_times_out() {
        let server = FakeServer::start(vec![
            Canned::json(200, "{}").delayed(Duration::from_secs(3)),
        ]);
        let mut settings = test_settings(FakeClock::new());
        settings.timeout_global = Duration::from_millis(300);
        let http = Http::new(&server.url(), 30, settings);
        let started = Instant::now();
        let e = http.post_json(&json!({}), None).err().unwrap();
        assert!(matches!(e, Error::Transport(_)), "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn plain_http_is_refused_in_production() {
        let server = FakeServer::start(vec![Canned::json(200, "{}")]);
        let mut settings = test_settings(FakeClock::new());
        settings.https_only = true;
        // Bypass the debug assertion: build with the test URL directly.
        let http = Http {
            endpoint: server.url(),
            ..Http::new("https://example.invalid/", 30, settings)
        };
        let e = http.post_json(&json!({}), Some(&token())).err().unwrap();
        assert!(matches!(e, Error::Transport(_)), "{e:?}");
        assert!(server.requests().is_empty());
    }
}
