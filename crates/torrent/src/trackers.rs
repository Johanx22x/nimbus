// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracker traffic under our rules (ADR 0029).
//!
//! librqbit 9.1.0 builds its HTTP client itself and offers no option to
//! replace it: no timeout, no size cap, redirects followed (into the LAN
//! too), proxy variables read from the environment, names resolved with
//! no check. Our patched copy of its tracker crate
//! (`vendor/librqbit-tracker-comms`) hands every HTTP announce, and every
//! UDP tracker address it resolves, to the hooks here instead. Each
//! session registers its rules under the peer id we give it, so sessions
//! with different settings can share the process; an announce from a
//! session that is not registered, or no longer alive, is refused.
//!
//! An HTTP announce:
//!
//! - is `http` or `https` only, through no proxy whatever the environment
//!   says, with the platform's certificate checks for `https`;
//! - goes only to public addresses, unless [`NetworkSettings::allow_lan`]:
//!   a numeric host is checked as written and a name in the resolver the
//!   client connects with, every address it returns, so the connection
//!   goes to a checked address ([`domain::net::is_local_ip`], the rule of
//!   the peer blocklist);
//! - follows no redirect: a `3xx` answer is a failed announce;
//! - takes at most [`TIMEOUT`], connecting included, and reads at most
//!   [`MAX_BODY`] bytes, refusing a longer declared length up front;
//! - says `User-Agent: rqbit 9.1.0`, librqbit's own name, which peers
//!   see in its handshake and the tracker in the peer id prefix of the
//!   same request, so it tells nobody anything new.
//!
//! The patch also makes an HTTP announce interval at least 60 s, so a
//! tracker answering 0 cannot make the engine loop. librqbit sends no
//! scrape requests. Errors name the step, never the URL, which holds the
//! info hash.
//!
//! [`NetworkSettings::allow_lan`]: crate::NetworkSettings::allow_lan

use std::any::Any;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use anyhow::{anyhow, bail};
use domain::net::is_local_ip;
use librqbit::dht::Id20;
use librqbit_tracker_comms::{AnnounceFuture, TrackerHooks, install_tracker_hooks};
use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// The whole of one announce, connecting and reading included.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// The connect part of [`TIMEOUT`].
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest announce response read. A response carries 6 bytes per
/// IPv4 peer and 18 per IPv6 one: 2 MiB is far beyond any real answer.
pub const MAX_BODY: usize = 2 << 20;

/// Limits of one announcer; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub timeout: Duration,
    pub max_body: usize,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        timeout: TIMEOUT,
        max_body: MAX_BODY,
    };
}

/// One session's HTTP client and address rule.
pub(crate) struct Announcer {
    client: reqwest::Client,
    allow_lan: bool,
    limits: Limits,
}

impl Announcer {
    pub fn new(allow_lan: bool, limits: Limits) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT.min(limits.timeout))
            .timeout(limits.timeout)
            .user_agent(librqbit::client_name_and_version())
            .dns_resolver(Arc::new(Resolver { allow_lan }))
            .build()
            .map_err(|_| anyhow!("could not build the tracker client"))?;
        Ok(Self {
            client,
            allow_lan,
            limits,
        })
    }

    fn allowed(&self, ip: IpAddr) -> bool {
        self.allow_lan || !is_local_ip(ip)
    }

    /// The body of a successful answer to a GET of `url`.
    pub async fn get(&self, url: Url) -> anyhow::Result<Vec<u8>> {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("tracker scheme refused");
        }
        // The resolver below never sees a numeric host.
        match url.host() {
            None => bail!("tracker URL without a host"),
            Some(url::Host::Ipv4(ip)) if !self.allowed(ip.into()) => {
                bail!("tracker address refused")
            }
            Some(url::Host::Ipv6(ip)) if !self.allowed(ip.into()) => {
                bail!("tracker address refused")
            }
            Some(_) => {}
        }
        // The client's own timeout covers the body too; this one holds
        // even if that ever changes.
        tokio::time::timeout(self.limits.timeout, self.fetch(url))
            .await
            .map_err(|_| anyhow!("tracker timed out"))?
    }

    async fn fetch(&self, url: Url) -> anyhow::Result<Vec<u8>> {
        let clean = |e: reqwest::Error| {
            if e.is_timeout() {
                anyhow!("tracker timed out")
            } else {
                anyhow!("tracker request failed: {}", e.without_url())
            }
        };
        let mut response = self.client.get(url).send().await.map_err(clean)?;
        let status = response.status();
        if status.is_redirection() {
            bail!("tracker redirect refused");
        }
        if !status.is_success() {
            bail!("tracker answered {}", status.as_u16());
        }
        let max = self.limits.max_body;
        if response.content_length().is_some_and(|n| n > max as u64) {
            bail!("tracker answer too large");
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(clean)? {
            if body.len() + chunk.len() > max {
                bail!("tracker answer too large");
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// Resolves a tracker name, keeping only the addresses the rule allows.
struct Resolver {
    allow_lan: bool,
}

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_lan = self.allow_lan;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let kept: Vec<SocketAddr> = lookup(&host)
                .await?
                .into_iter()
                .filter(|addr| allow_lan || !is_local_ip(addr.ip()))
                .collect();
            if kept.is_empty() {
                return Err("tracker name has no public address".into());
            }
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

async fn lookup(host: &str) -> Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(ips) = test_names::get(host) {
        return Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect());
    }
    Ok(tokio::net::lookup_host((host, 0)).await?.collect())
}

/// Names the tests resolve to addresses of their choosing.
#[cfg(any(test, feature = "test-support"))]
mod test_names {
    use std::collections::HashMap;
    use std::net::IpAddr;
    use std::sync::{Mutex, PoisonError};

    static NAMES: Mutex<Option<HashMap<String, Vec<IpAddr>>>> = Mutex::new(None);

    pub fn set(name: &str, ips: Vec<IpAddr>) {
        NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(HashMap::new)
            .insert(name.to_ascii_lowercase(), ips);
    }

    pub fn get(name: &str) -> Option<Vec<IpAddr>> {
        NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()?
            .get(&name.to_ascii_lowercase())
            .cloned()
    }
}

/// Makes tracker host `name` resolve to `ips` for the rest of the
/// process, in every session: for tests that need a tracker name on this
/// machine. Only with the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub fn resolve_tracker_name_for_tests(name: &str, ips: Vec<IpAddr>) {
    test_names::set(name, ips);
}

/// The registered sessions, by peer id.
#[derive(Default)]
struct Registry {
    sessions: Mutex<Vec<Registered>>,
}

struct Registered {
    peer_id: Id20,
    /// The session, held weakly: its rules go with it.
    session: Weak<dyn Any + Send + Sync>,
    announcer: Arc<Announcer>,
}

impl Registry {
    fn insert(&self, peer_id: Id20, session: Weak<dyn Any + Send + Sync>, announcer: Announcer) {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.retain(|r| r.session.strong_count() > 0);
        sessions.push(Registered {
            peer_id,
            session,
            announcer: Arc::new(announcer),
        });
    }

    fn find(&self, peer_id: Id20) -> Option<Arc<Announcer>> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|r| r.peer_id == peer_id && r.session.strong_count() > 0)
            .map(|r| r.announcer.clone())
    }
}

impl TrackerHooks for Registry {
    fn announce(&self, peer_id: Id20, url: Url) -> AnnounceFuture {
        let announcer = self.find(peer_id);
        Box::pin(async move {
            match announcer {
                Some(announcer) => announcer.get(url).await,
                None => Err(anyhow!("tracker request from an unknown session")),
            }
        })
    }

    fn udp_target_allowed(&self, peer_id: Id20, addr: SocketAddr) -> bool {
        self.find(peer_id).is_some_and(|a| a.allowed(addr.ip()))
    }
}

fn registry() -> &'static Arc<Registry> {
    static REGISTRY: OnceLock<Arc<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let registry = Arc::new(Registry::default());
        // Nothing else in the process installs hooks.
        install_tracker_hooks(registry.clone());
        registry
    })
}

/// A fresh peer id, librqbit's own kind (`-rQ9100-` and 12 random
/// bytes), for a session about to start.
pub(crate) fn new_peer_id() -> Id20 {
    librqbit::generate_azereus_style(*b"rQ", (9, 1, 0, 0))
}

/// Applies `allow_lan` to the trackers of `session`, started with
/// `peer_id`, for as long as it lives.
pub(crate) fn register(
    peer_id: Id20,
    session: &Arc<librqbit::Session>,
    allow_lan: bool,
) -> anyhow::Result<()> {
    let announcer = Announcer::new(allow_lan, Limits::DEFAULT)?;
    let session: Arc<dyn Any + Send + Sync> = session.clone();
    registry().insert(peer_id, Arc::downgrade(&session), announcer);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
    use std::thread;

    /// A one-thread HTTP server on 127.0.0.1 that reads each request's
    /// head and answers it with `reply`.
    fn server(reply: impl Fn(&mut TcpStream) + Send + 'static) -> SocketAddr {
        server_on(Ipv4Addr::LOCALHOST.into(), reply)
    }

    /// [`server`], on `ip`.
    fn server_on(ip: IpAddr, reply: impl Fn(&mut TcpStream) + Send + 'static) -> SocketAddr {
        let listener = TcpListener::bind((ip, 0)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                reply(&mut stream);
            }
        });
        addr
    }

    fn ok(stream: &mut TcpStream, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    }

    const ANSWER: &[u8] = b"d8:intervali1800e5:peers6:\x01\x02\x03\x04\x1a\xe1e";

    fn run<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(f)
    }

    fn quick() -> Limits {
        Limits {
            timeout: Duration::from_secs(2),
            max_body: 64 << 10,
        }
    }

    fn url(text: &str) -> Url {
        Url::parse(text).expect("url")
    }

    #[test]
    fn a_normal_announce_returns_the_body() {
        let addr = server(|s| ok(s, ANSWER));
        let lan = Announcer::new(true, quick()).expect("client");
        let body = run(lan.get(url(&format!("http://{addr}/announce?info_hash=x"))));
        assert_eq!(body.expect("body"), ANSWER);
    }

    #[test]
    fn numeric_hosts_the_rule_allows_are_reached() {
        let lan = Announcer::new(true, quick()).expect("client");
        let v4 = server(|s| ok(s, ANSWER));
        let v6 = server_on(Ipv6Addr::LOCALHOST.into(), |s| ok(s, ANSWER));
        for target in [
            format!("http://{v4}/a"),
            format!("http://[::1]:{}/a", v6.port()),
        ] {
            assert_eq!(run(lan.get(url(&target))).expect(&target), ANSWER);
        }
    }

    #[test]
    fn local_addresses_are_refused_without_a_request_unless_lan_is_allowed() {
        let (tx, rx) = std::sync::mpsc::channel();
        let addr = server(move |s| {
            let _ = tx.send(());
            ok(s, ANSWER);
        });
        let public = Announcer::new(false, quick()).expect("client");
        for host in [
            format!("http://{addr}/a"),
            format!("http://[::1]:{}/a", addr.port()),
            format!("http://[::ffff:127.0.0.1]:{}/a", addr.port()),
            "http://10.0.0.1/a".to_owned(),
            "http://169.254.169.254/a".to_owned(),
            "http://100.64.0.1/a".to_owned(),
            "http://0.0.0.0/a".to_owned(),
            "http://224.0.0.1/a".to_owned(),
            "http://[fe80::1]/a".to_owned(),
            "http://[fd00::1]/a".to_owned(),
            // NAT64 and 6to4 forms of a loopback address.
            "http://[64:ff9b::7f00:1]/a".to_owned(),
            "http://[2002:7f00:1::]/a".to_owned(),
            // Numeric forms the URL parser reads as 127.0.0.1, so they
            // reach the check as an address, never as a name.
            format!("http://127.1:{}/a", addr.port()),
            format!("http://2130706433:{}/a", addr.port()),
            format!("http://0x7f.1:{}/a", addr.port()),
            format!("http://0177.0.0.1:{}/a", addr.port()),
            format!("http://127.0.0.1.:{}/a", addr.port()),
        ] {
            let e = run(public.get(url(&host))).expect_err(&host);
            assert_eq!(e.to_string(), "tracker address refused", "{host}");
        }
        assert!(rx.try_recv().is_err(), "a refused tracker was contacted");
    }

    #[test]
    fn a_name_resolving_to_a_local_address_is_refused() {
        let (tx, rx) = std::sync::mpsc::channel();
        let addr = server(move |s| {
            let _ = tx.send(());
            ok(s, ANSWER);
        });
        resolve_tracker_name_for_tests(
            "lan-tracker.example.test",
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        );
        let target = url(&format!(
            "http://lan-tracker.example.test:{}/announce",
            addr.port()
        ));
        let public = Announcer::new(false, quick()).expect("client");
        let e = run(public.get(target.clone())).expect_err("refused");
        assert!(e.to_string().starts_with("tracker request failed"), "{e}");
        assert!(rx.try_recv().is_err(), "the local address was contacted");
        // The same name with LAN peers allowed reaches the server: the
        // refusal came from the address rule.
        let lan = Announcer::new(true, quick()).expect("client");
        assert_eq!(run(lan.get(target)).expect("body"), ANSWER);
    }

    #[test]
    fn redirects_are_never_followed() {
        let (tx, rx) = std::sync::mpsc::channel();
        let target = server(move |s| {
            let _ = tx.send(());
            ok(s, ANSWER);
        });
        for code in [301, 302, 303, 307, 308] {
            let redirect = server(move |s| {
                let head = format!(
                    "HTTP/1.1 {code} Moved\r\nLocation: http://{target}/announce\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(head.as_bytes());
            });
            // LAN allowed, so only the redirect rule can refuse it.
            let lan = Announcer::new(true, quick()).expect("client");
            let e = run(lan.get(url(&format!("http://{redirect}/announce")))).expect_err("3xx");
            assert_eq!(e.to_string(), "tracker redirect refused");
        }
        assert!(rx.try_recv().is_err(), "a redirect was followed");
    }

    #[test]
    fn a_slow_drip_times_out() {
        let addr = server(|s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            for _ in 0..100 {
                if s.write_all(b"d").is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let lan = Announcer::new(
            true,
            Limits {
                timeout: Duration::from_millis(700),
                ..quick()
            },
        )
        .expect("client");
        let start = std::time::Instant::now();
        let e = run(lan.get(url(&format!("http://{addr}/a")))).expect_err("timeout");
        assert_eq!(e.to_string(), "tracker timed out");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_silent_server_times_out() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        // Accepted by the backlog, never answered.
        let lan = Announcer::new(
            true,
            Limits {
                timeout: Duration::from_millis(500),
                ..quick()
            },
        )
        .expect("client");
        let e = run(lan.get(url(&format!("http://{addr}/a")))).expect_err("timeout");
        assert_eq!(e.to_string(), "tracker timed out");
        drop(listener);
    }

    #[test]
    fn a_huge_body_is_cut_off() {
        let max = quick().max_body;
        // Declared too long: refused before reading.
        let declared = server(move |s| ok(s, &vec![b'x'; max + 1]));
        // No length, streamed until the cap is passed.
        let streamed = server(move |s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            let chunk = vec![b'x'; 8 << 10];
            for _ in 0..(max / chunk.len() + 4) {
                if s.write_all(&chunk).is_err() {
                    return;
                }
            }
        });
        let lan = Announcer::new(true, quick()).expect("client");
        for addr in [declared, streamed] {
            let e = run(lan.get(url(&format!("http://{addr}/a")))).expect_err("too large");
            assert_eq!(e.to_string(), "tracker answer too large");
        }
        // At the cap exactly, it is read.
        let exact = server(move |s| ok(s, &vec![b'x'; max]));
        assert_eq!(
            run(lan.get(url(&format!("http://{exact}/a"))))
                .expect("body")
                .len(),
            max
        );
    }

    /// The proxy variables are read when a client is built, and setting
    /// them needs `unsafe` here, so the check runs in a child process of
    /// this same test binary with them set.
    #[test]
    fn proxy_variables_are_ignored() {
        if let Ok(target) = std::env::var("NIMBUS_TEST_TRACKER_URL") {
            // A client with reqwest's defaults goes through the proxy:
            // the variables are in effect.
            let plain = reqwest::Client::builder().build().expect("client");
            let proxied = run(async {
                plain
                    .get(url(&target))
                    .send()
                    .await
                    .expect("send")
                    .bytes()
                    .await
                    .expect("body")
            });
            assert_eq!(&proxied[..], b"proxied");
            let lan = Announcer::new(true, quick()).expect("client");
            assert_eq!(run(lan.get(url(&target))).expect("body"), ANSWER);
            return;
        }
        let proxy = server(|s| ok(s, b"proxied"));
        let addr = server(|s| ok(s, ANSWER));
        let proxy_url = format!("http://{proxy}");
        let output = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["--exact", "trackers::tests::proxy_variables_are_ignored"])
            .env("NIMBUS_TEST_TRACKER_URL", format!("http://{addr}/a"))
            .env("HTTP_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .expect("child");
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{out}");
        // The child ran the test, rather than matching nothing.
        assert!(out.contains("1 passed"), "{out}");
    }

    #[test]
    fn non_http_schemes_and_bad_statuses_fail() {
        let lan = Announcer::new(true, quick()).expect("client");
        let e = run(lan.get(url("udp://tracker.example.test:6969/a"))).expect_err("udp");
        assert_eq!(e.to_string(), "tracker scheme refused");
        let addr = server(|s| {
            let _ = s.write_all(b"HTTP/1.1 500 Oops\r\nContent-Length: 0\r\n\r\n");
        });
        let e = run(lan.get(url(&format!("http://{addr}/a")))).expect_err("500");
        assert_eq!(e.to_string(), "tracker answered 500");
    }

    #[test]
    fn the_user_agent_is_librqbits_own() {
        let (tx, rx) = std::sync::mpsc::channel();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                head.push(byte[0]);
            }
            let _ = tx.send(String::from_utf8_lossy(&head).into_owned());
            ok(&mut stream, ANSWER);
        });
        let lan = Announcer::new(true, quick()).expect("client");
        run(lan.get(url(&format!("http://{addr}/a")))).expect("body");
        let head = rx.recv().expect("head").to_ascii_lowercase();
        assert!(head.contains("\r\nuser-agent: rqbit 9.1.0\r\n"), "{head}");
        assert!(!head.contains("cookie"), "{head}");
    }

    #[test]
    fn udp_targets_follow_the_sessions_rule_while_it_lives() {
        let hooks = Registry::default();
        let (public, lan) = (new_peer_id(), new_peer_id());
        let public_session: Arc<dyn Any + Send + Sync> = Arc::new(());
        let lan_session: Arc<dyn Any + Send + Sync> = Arc::new(());
        hooks.insert(
            public,
            Arc::downgrade(&public_session),
            Announcer::new(false, quick()).expect("client"),
        );
        hooks.insert(
            lan,
            Arc::downgrade(&lan_session),
            Announcer::new(true, quick()).expect("client"),
        );
        let addr = |s: &str| s.parse::<SocketAddr>().expect("addr");
        for local in [
            "127.0.0.1:6969",
            "10.1.2.3:6969",
            "[::1]:6969",
            "[fe80::1]:6969",
        ] {
            assert!(!hooks.udp_target_allowed(public, addr(local)), "{local}");
            assert!(hooks.udp_target_allowed(lan, addr(local)), "{local}");
        }
        assert!(hooks.udp_target_allowed(public, addr("192.0.2.1:6969")));
        drop(public_session);
        assert!(!hooks.udp_target_allowed(public, addr("192.0.2.1:6969")));
        assert!(hooks.udp_target_allowed(lan, addr("192.0.2.1:6969")));
        // The next session's registration drops the dead one's entry.
        let next_session: Arc<dyn Any + Send + Sync> = Arc::new(());
        hooks.insert(
            new_peer_id(),
            Arc::downgrade(&next_session),
            Announcer::new(false, quick()).expect("client"),
        );
        let kept = hooks
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|r| r.peer_id)
            .collect::<Vec<_>>();
        assert_eq!(kept.len(), 2);
        assert!(!kept.contains(&public));
    }

    #[test]
    fn unknown_sessions_are_refused() {
        let hooks = Registry::default();
        let e = run(hooks.announce(new_peer_id(), url("http://192.0.2.1/a"))).expect_err("unknown");
        assert_eq!(e.to_string(), "tracker request from an unknown session");
        assert!(!hooks.udp_target_allowed(new_peer_id(), "192.0.2.1:6969".parse().expect("addr")));
    }
}
