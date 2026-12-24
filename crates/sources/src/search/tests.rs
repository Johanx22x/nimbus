// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The fetcher against a local server. All data is fictional (ADR 0004).
//!
//! A feed marked local may reach 127.0.0.1 under the real rules. Tests of
//! a public feed reach the server only through the test-only switch
//! (`TestNet`): a fake name for 127.0.0.1, and loopback counted as public.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use super::*;
use crate::fake::{FakeFeed, release};
use crate::link::DropReason;
use crate::net::TestNet;
use crate::test_server::{Body, Reply, Server};

const KEY: &str = "FICTIONAL-key/0042+z";
/// The key as the template encodes it.
const KEY_ENCODED: &str = "FICTIONAL-key%2F0042%2Bz";
const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
const RSS: &str = "application/rss+xml; charset=utf-8";

fn key() -> ApiKey {
    ApiKey::new(KEY).unwrap()
}

fn limits() -> FetchLimits {
    FetchLimits {
        connect_timeout: Duration::from_secs(2),
        read_timeout: Duration::from_secs(2),
        total_timeout: Duration::from_secs(5),
        parse: Limits::DEFAULT,
        max_torrent_bytes: 1024,
        min_interval: Duration::ZERO,
    }
}

fn config(template: &str, network: Network) -> FeedConfig {
    FeedConfig {
        id: "f-test".into(),
        name: "Test feed".into(),
        template: UrlTemplate::parse(template).unwrap(),
        api_key: Some(key()),
        categories: Vec::new(),
        network,
        kind: FeedKind::Rss,
        enabled: true,
    }
}

const LOCAL: Network = Network::Local { plain_http: true };

/// A local feed on the server, under the real rules.
fn local_feed(server: &Server, path: &str) -> HttpFeed {
    let template = format!("{}{path}", server.base());
    HttpFeed::new(config(&template, LOCAL), Limiter::default(), limits()).unwrap()
}

const PUBLIC_HOST: &str = "feed.example.test";

/// The test-only switch: `feed.example.test` is 127.0.0.1, loopback
/// counts as public, plain http is allowed.
fn public_net() -> TestNet {
    TestNet {
        plain_http: true,
        loopback_is_public: true,
        hosts: vec![(PUBLIC_HOST.into(), vec![IpAddr::from([127, 0, 0, 1])])],
    }
}

fn public_base(server: &Server) -> String {
    format!("http://{PUBLIC_HOST}:{}", server.addr.port())
}

/// A public feed on the server, through the test-only switch.
fn public_feed(server: &Server, path: &str, limits: FetchLimits) -> HttpFeed {
    let template = format!("{}{path}", public_base(server));
    HttpFeed::with_test_net(
        config(&template, Network::Public),
        Limiter::default(),
        limits,
        public_net(),
    )
    .unwrap()
}

fn item(title: &str, extra: &str) -> String {
    format!("<item><title>{title}</title>{extra}</item>")
}

fn rss(items: &[String]) -> String {
    format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\" \
         xmlns:torznab=\"http://torznab.com/schemas/2015/feed\"><channel>\
         <title>Example Feed</title>{}</channel></rss>",
        items.concat()
    )
}

fn q() -> Query {
    Query::text("Example Manga")
}

#[test]
fn a_local_feed_is_fetched_parsed_and_its_links_sorted() {
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let b = base.clone();
    let server = Server::start(move |_| {
        let base = b.get().unwrap();
        Reply::ok(
            RSS,
            rss(&[
                item(
                    "Example Manga v01",
                    &format!(
                        "<link>magnet:?xt=urn:btih:{HASH}</link>\
                         <torznab:attr name=\"magneturl\" value=\"magnet:?xt=urn:btih:{HASH}\"/>"
                    ),
                ),
                item(
                    "Example Manga v02",
                    "<link>https://files.example.test/v02.torrent</link>",
                ),
                item(
                    "Example Manga v03",
                    &format!(
                        "<link>{base}/dl/3?apikey={KEY_ENCODED}</link><guid>{base}/dl/3?apikey={KEY_ENCODED}</guid>"
                    ),
                ),
                item(
                    "Example Manga v04",
                    "<link>http://files.example.test/v04.torrent</link>",
                ),
                item(
                    "Example Manga v05",
                    "<link>https://192.168.1.1/v05.torrent</link>",
                ),
                item(
                    "Example Manga v06",
                    "<link>https://files.example.test/page.html</link>",
                ),
            ]),
        )
    });
    base.set(server.base()).unwrap();
    let mut cfg = config(
        &format!(
            "{}/api?t=search&q={{query}}&cat={{category}}&apikey={{apikey}}",
            server.base()
        ),
        LOCAL,
    );
    cfg.categories = vec![7030, 7020];
    let feed = HttpFeed::new(cfg, Limiter::default(), limits()).unwrap();
    let r = feed.search(&q()).unwrap();

    assert_eq!(r.kind, FeedKind::Torznab);
    let titles: Vec<_> = r.releases.iter().map(|r| r.item.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Example Manga v01",
            "Example Manga v02",
            "Example Manga v03"
        ]
    );
    assert!(matches!(r.releases[0].link, ReleaseLink::Magnet(_)));
    assert!(matches!(r.releases[1].link, ReleaseLink::Torrent(_)));
    let ReleaseLink::Torrent(own) = &r.releases[2].link else {
        panic!("same-origin link kept");
    };
    assert!(own.expose().contains(KEY_ENCODED));
    assert!(r.releases.iter().all(|r| r.item.link.is_none()));
    assert_eq!(r.dropped.get(DropReason::Scheme), 1);
    assert_eq!(r.dropped.get(DropReason::LocalHost), 1);
    assert_eq!(r.dropped.get(DropReason::NotTorrent), 1);
    assert_eq!(r.dropped.total(), 3);

    // What went over the wire: the values encoded, the key sent, a
    // generic agent, no cookies, nothing compressed.
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let head = &requests[0];
    assert!(
        head.starts_with(&format!(
            "GET /api?t=search&q=Example%20Manga&cat=7030%2C7020&apikey={KEY_ENCODED} "
        )),
        "{head}"
    );
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains(&format!(
        "user-agent: {}/",
        domain::product::NAME.to_ascii_lowercase()
    )));
    assert!(!lower.contains("cookie"));
    assert!(!lower.contains("gzip"));
}

#[test]
fn plain_http_needs_the_feeds_permission() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])));
    let template = format!("{}/rss", server.base());
    let strict = Network::Local { plain_http: false };
    assert_eq!(
        HttpFeed::new(config(&template, strict), Limiter::default(), limits()).unwrap_err(),
        SearchError::PlainHttp
    );
    // A public feed never gets plain http.
    assert_eq!(
        HttpFeed::new(
            config("http://feed.example.test/rss", Network::Public),
            Limiter::default(),
            limits()
        )
        .unwrap_err(),
        SearchError::PlainHttp
    );
    assert_eq!(server.hits(), 0);
    // Allowed, it works.
    assert!(local_feed(&server, "/rss").search(&q()).is_ok());
    assert_eq!(server.hits(), 1);
}

#[test]
fn a_public_feed_never_reaches_this_machine_or_the_lan() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])));
    let port = server.addr.port();
    for template in [
        format!("https://127.0.0.1:{port}/rss"),
        format!("https://[::1]:{port}/rss"),
        format!("https://localhost:{port}/rss"),
        format!("https://127.1:{port}/rss"),
        format!("https://0x7f.0.0.1:{port}/rss"),
        "https://192.168.1.20/rss".to_owned(),
        "https://nas.lan/rss".to_owned(),
        "https://router/rss".to_owned(),
    ] {
        let r = HttpFeed::new(
            config(&template, Network::Public),
            Limiter::default(),
            limits(),
        );
        assert_eq!(r.unwrap_err(), SearchError::LocalAddress, "{template}");
    }
    assert_eq!(server.hits(), 0);
}

#[test]
fn addresses_are_checked_after_resolving_and_are_the_ones_connected_to() {
    let server = Server::start(|_| {
        Reply::ok(
            RSS,
            rss(&[item(
                "Example Manga v01",
                &format!("<link>magnet:?xt=urn:btih:{HASH}</link>"),
            )]),
        )
    });
    let template = format!("{}/rss", public_base(&server));
    let feed_with = |test: TestNet| {
        HttpFeed::with_test_net(
            config(&template, Network::Public),
            Limiter::default(),
            limits(),
            test,
        )
        .unwrap()
    };
    // A public-looking name that resolves to loopback (DNS rebinding):
    // refused once resolved, before any connection.
    let rebind = feed_with(TestNet {
        loopback_is_public: false,
        ..public_net()
    });
    assert_eq!(rebind.search(&q()).unwrap_err(), SearchError::LocalAddress);
    // One local address among public ones refuses the whole answer.
    let mixed = feed_with(TestNet {
        hosts: vec![(
            PUBLIC_HOST.into(),
            vec![IpAddr::from([127, 0, 0, 1]), IpAddr::from([10, 0, 0, 5])],
        )],
        ..public_net()
    });
    assert_eq!(mixed.search(&q()).unwrap_err(), SearchError::LocalAddress);
    assert_eq!(server.hits(), 0);
    // The checked address is the one connected to: the name has no real
    // DNS entry, yet the request reaches the server.
    let r = feed_with(public_net()).search(&q()).unwrap();
    assert_eq!(r.releases.len(), 1);
    assert_eq!(server.hits(), 1);
}

#[test]
fn a_local_feed_never_reaches_the_internet() {
    let template = "https://indexer.lan/api?q={query}";
    let feed = HttpFeed::with_test_net(
        config(template, Network::Local { plain_http: false }),
        Limiter::default(),
        limits(),
        TestNet {
            hosts: vec![("indexer.lan".into(), vec![IpAddr::from([203, 0, 113, 5])])],
            ..TestNet::default()
        },
    )
    .unwrap();
    assert_eq!(feed.search(&q()).unwrap_err(), SearchError::NotLocal);
    assert_eq!(
        HttpFeed::new(
            config(
                "https://203.0.113.5/api",
                Network::Local { plain_http: false }
            ),
            Limiter::default(),
            limits()
        )
        .unwrap_err(),
        SearchError::NotLocal
    );
}

#[test]
fn redirects_are_bounded_and_keep_the_scheme_and_the_network() {
    let other = Server::start(|_| Reply::ok(RSS, rss(&[])));
    let other_base = other.base();
    let local_name = format!("http://localhost:{}/rss", other.addr.port());
    let server = Server::start(move |target| match target.split('?').next().unwrap_or("") {
        "/localname" => Reply::redirect(&local_name),
        "/ok" => Reply::ok(RSS, rss(&[])),
        "/one" => Reply::redirect("/ok"),
        "/elsewhere" => Reply::redirect(&format!("{other_base}/rss")),
        "/r1" => Reply::redirect("/r2"),
        "/r2" => Reply::redirect("/r3"),
        "/r3" => Reply::redirect("/ok?after=3"),
        "/loop" => Reply::redirect("/loop"),
        "/https" => Reply::redirect("https://127.0.0.1/rss"),
        "/lan" => Reply::redirect("http://192.168.1.1/rss"),
        "/public" => Reply::redirect("http://203.0.113.9/rss"),
        "/file" => Reply::redirect("file:///etc/passwd"),
        "/bad" => Reply::redirect("http://[::1/"),
        "/nolocation" => Reply::status(302),
        _ => Reply::status(404),
    });
    let get = |path: &str| local_feed(&server, path).search(&q());
    assert!(get("/one").is_ok());
    assert!(get("/elsewhere").is_ok(), "same network, other server");
    assert_eq!(other.hits(), 1);
    assert!(get("/r1").is_ok(), "three redirects are allowed");
    assert_eq!(
        get("/loop").unwrap_err(),
        SearchError::Redirect(RedirectError::TooMany)
    );
    assert_eq!(
        get("/https").unwrap_err(),
        SearchError::Redirect(RedirectError::SchemeChanged)
    );
    assert_eq!(
        get("/file").unwrap_err(),
        SearchError::Redirect(RedirectError::SchemeChanged)
    );
    assert_eq!(
        get("/public").unwrap_err(),
        SearchError::NotLocal,
        "a local feed is not redirected to the internet"
    );
    assert_eq!(
        get("/bad").unwrap_err(),
        SearchError::Redirect(RedirectError::Invalid)
    );
    assert_eq!(get("/nolocation").unwrap_err(), SearchError::Status(302));
    // A public feed is not redirected into the LAN.
    let public = public_feed(&server, "/lan", limits());
    assert_eq!(public.search(&q()).unwrap_err(), SearchError::LocalAddress);
    // Nor to a local name, checked as written: under the test switch its
    // loopback address alone would pass.
    let public = public_feed(&server, "/localname", limits());
    assert_eq!(public.search(&q()).unwrap_err(), SearchError::LocalAddress);
    // Four hops in /loop: the start and three redirects, then refused.
    let loops = server
        .requests()
        .iter()
        .filter(|r| r.starts_with("GET /loop "))
        .count();
    assert_eq!(loops, 1 + MAX_REDIRECTS as usize);
}

#[test]
fn the_body_is_capped_while_it_streams() {
    let small = FetchLimits {
        parse: Limits {
            max_document_bytes: 1024,
            ..Limits::DEFAULT
        },
        ..limits()
    };
    let server = Server::start(|target| match target {
        "/declared" => Reply::ok(RSS, vec![b' '; 4096]),
        "/endless" => Reply {
            body: Body::Endless,
            ..Reply::ok(RSS, Vec::new())
        },
        _ => Reply::ok(RSS, rss(&[])),
    });
    let feed = |path: &str| {
        HttpFeed::new(
            config(&format!("{}{path}", server.base()), LOCAL),
            Limiter::default(),
            small,
        )
        .unwrap()
    };
    let too_large = SearchError::TooLarge { limit: 1024 };
    assert_eq!(feed("/declared").search(&q()).unwrap_err(), too_large);
    assert_eq!(feed("/endless").search(&q()).unwrap_err(), too_large);
    assert!(feed("/small").search(&q()).is_ok());
}

#[test]
fn slow_servers_time_out() {
    let fast = FetchLimits {
        read_timeout: Duration::from_millis(300),
        total_timeout: Duration::from_millis(800),
        ..limits()
    };
    let server = Server::start(|target| match target {
        "/silent" => Reply::ok(RSS, rss(&[])).delay(Duration::from_secs(3)),
        // Each byte comes in time, the whole never does.
        _ => Reply {
            body: Body::Trickle(rss(&[]).into_bytes(), Duration::from_millis(50)),
            ..Reply::ok(RSS, Vec::new())
        },
    });
    for path in ["/silent", "/trickle"] {
        let feed = HttpFeed::new(
            config(&format!("{}{path}", server.base()), LOCAL),
            Limiter::default(),
            fast,
        )
        .unwrap();
        let start = Instant::now();
        assert_eq!(
            feed.search(&q()).unwrap_err(),
            SearchError::Timeout,
            "{path}"
        );
        assert!(start.elapsed() < Duration::from_secs(2), "{path}");
    }
}

#[test]
fn content_types_and_statuses() {
    let server = Server::start(|target| match target {
        "/html" => Reply::ok("text/html; charset=utf-8", "<html></html>"),
        "/json" => Reply::ok("application/json", "{}"),
        "/none" => Reply {
            headers: Vec::new(),
            ..Reply::ok("", rss(&[]))
        },
        "/atom" => Reply::ok(
            "application/atom+xml",
            "<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Example</title></feed>",
        ),
        "/401" => Reply::status(401),
        "/403" => Reply::status(403),
        "/429" => Reply::status(429).header("Retry-After", "60"),
        "/500" => Reply::status(500),
        "/notafeed" => Reply::ok("text/xml", "<html/>"),
        _ => Reply::status(404),
    });
    let get = |path: &str| local_feed(&server, path).search(&q());
    assert_eq!(
        get("/html").unwrap_err(),
        SearchError::ContentType("text/html".into())
    );
    assert_eq!(
        get("/json").unwrap_err(),
        SearchError::ContentType("application/json".into())
    );
    assert!(get("/none").is_ok());
    assert_eq!(get("/atom").unwrap().kind, FeedKind::Atom);
    assert_eq!(get("/401").unwrap_err(), SearchError::Unauthorized(401));
    assert_eq!(get("/403").unwrap_err(), SearchError::Unauthorized(403));
    assert_eq!(get("/429").unwrap_err(), SearchError::RateLimited);
    assert_eq!(get("/500").unwrap_err(), SearchError::Status(500));
    assert_eq!(get("/404").unwrap_err(), SearchError::Status(404));
    assert_eq!(
        get("/notafeed").unwrap_err(),
        SearchError::Feed(FeedError::NotAFeed)
    );
}

#[test]
fn a_feed_without_a_query_is_filtered_here() {
    let server = Server::start(|_| {
        Reply::ok(
            RSS,
            rss(&[
                item(
                    "Example Manga v01",
                    &format!("<link>magnet:?xt=urn:btih:{HASH}</link>"),
                ),
                item(
                    "Other Story v01",
                    &format!("<link>magnet:?xt=urn:btih:{HASH}</link>"),
                ),
            ]),
        )
    });
    let mut cfg = config(&format!("{}/rss", server.base()), LOCAL);
    cfg.api_key = None;
    let feed = HttpFeed::new(cfg, Limiter::default(), limits()).unwrap();
    let r = feed.search(&Query::text("example MANGA")).unwrap();
    assert_eq!(r.releases.len(), 1);
    assert_eq!(r.filtered, 1);
    assert!(server.requests()[0].starts_with("GET /rss "));
    let report = feed.test(&Query::text("")).unwrap();
    assert_eq!(report.kept, 2);
    assert_eq!(report.sample, ["Example Manga v01", "Other Story v01"]);
}

#[test]
fn a_template_with_a_key_needs_one() {
    let mut cfg = config(
        "https://feed.example.test/api?apikey={apikey}",
        Network::Public,
    );
    cfg.api_key = None;
    assert_eq!(
        HttpFeed::new(cfg, Limiter::default(), limits()).unwrap_err(),
        SearchError::Template(TemplateError::MissingApiKey)
    );
}

/// Every way the key could leak: errors, Debug output, kept items.
#[test]
fn the_key_never_shows() {
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let b = base.clone();
    let server = Server::start(move |target| {
        let base = b.get().unwrap();
        let path = target.split('?').next().unwrap_or("");
        match path {
            "/indexer-error" => Reply::ok(
                "text/xml",
                format!(
                    "<?xml version=\"1.0\"?><error code=\"100\" \
                     description=\"Invalid API Key: {KEY_ENCODED} ({KEY})\"/>"
                ),
            ),
            "/items" => Reply::ok(
                RSS,
                rss(&[item(
                    &format!("Example Manga v01 {KEY}"),
                    &format!(
                        "<link>{base}/dl/1?apikey={KEY_ENCODED}</link>\
                         <guid>{base}/dl/1?apikey={KEY}</guid>\
                         <category>Books {KEY}</category>\
                         <torznab:attr name=\"comments\" value=\"{base}/c?apikey={KEY_ENCODED}\"/>"
                    ),
                )]),
            ),
            "/redirect" => Reply::redirect(&format!("https://127.0.0.1/x?apikey={KEY_ENCODED}")),
            "/big" => Reply {
                body: Body::Endless,
                ..Reply::ok(RSS, Vec::new())
            },
            _ => Reply::status(401),
        }
    });
    base.set(server.base()).unwrap();
    let feed = |path: &str| {
        HttpFeed::new(
            config(
                &format!("{}{path}?q={{query}}&apikey={{apikey}}", server.base()),
                LOCAL,
            ),
            Limiter::default(),
            limits(),
        )
        .unwrap()
    };
    let leaks = |text: &str| text.contains("FICTIONAL") || text.contains("0042");

    let mut printed = Vec::new();
    for path in ["/indexer-error", "/redirect", "/denied"] {
        let f = feed(path);
        let e = f.search(&q()).unwrap_err();
        printed.push(format!("{e}"));
        printed.push(format!("{e:?}"));
        printed.push(format!("{f:?}"));
        printed.push(format!("{:?}", f.config()));
    }
    let small = HttpFeed::new(
        config(&format!("{}/big?apikey={{apikey}}", server.base()), LOCAL),
        Limiter::default(),
        FetchLimits {
            parse: Limits {
                max_document_bytes: 100,
                ..Limits::DEFAULT
            },
            ..limits()
        },
    )
    .unwrap();
    printed.push(format!("{:?}", small.search(&q()).unwrap_err()));
    let r = feed("/items").search(&q()).unwrap();
    assert_eq!(r.releases.len(), 1);
    assert_eq!(r.releases[0].item.categories, ["Books <redacted>"]);
    printed.push(format!("{r:?}"));
    let ReleaseLink::Torrent(url) = &r.releases[0].link else {
        panic!("same-origin link kept");
    };
    printed.push(url.shown().to_owned());
    assert!(
        url.expose().contains(KEY_ENCODED),
        "the request still has it"
    );
    for text in &printed {
        assert!(!leaks(text), "{text}");
    }
    let Err(SearchError::Feed(FeedError::Indexer { description, .. })) =
        feed("/indexer-error").search(&q())
    else {
        panic!("indexer error");
    };
    assert_eq!(description, "Invalid API Key: <redacted> (<redacted>)");
}

#[test]
fn one_request_at_a_time_per_feed() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])).delay(Duration::from_millis(200)));
    let feed = local_feed(&server, "/rss");
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| feed.search(&q()).unwrap());
        }
    });
    assert_eq!(server.hits(), 3);
    assert_eq!(server.peak(), 1);
}

#[test]
fn the_limiter_bounds_requests_across_feeds() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])).delay(Duration::from_millis(200)));
    let limiter = Limiter::new(2);
    let feeds: Vec<HttpFeed> = (0..5)
        .map(|i| {
            let mut cfg = config(&format!("{}/rss/{i}", server.base()), LOCAL);
            cfg.id = format!("f-{i}");
            HttpFeed::new(cfg, limiter.clone(), limits()).unwrap()
        })
        .collect();
    let dyns: Vec<&dyn Feed> = feeds.iter().map(|f| f as &dyn Feed).collect();
    let mut n = 0;
    search_all(&dyns, &q(), |o| {
        assert!(o.result.is_ok());
        n += 1;
    });
    assert_eq!(n, 5);
    assert_eq!(server.hits(), 5);
    assert_eq!(server.peak(), 2);
}

/// Sets `cancel` after `after`, on its own thread.
fn cancel_after(cancel: &Cancel, after: Duration) -> std::thread::JoinHandle<()> {
    let cancel = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(after);
        cancel.cancel();
    })
}

#[test]
fn a_stopped_search_gives_its_place_in_the_limiter_back() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])).delay(Duration::from_millis(600)));
    let limiter = Limiter::new(1);
    let feed = |i: usize| {
        let mut cfg = config(&format!("{}/rss/{i}", server.base()), LOCAL);
        cfg.id = format!("f-{i}");
        HttpFeed::new(cfg, limiter.clone(), limits()).unwrap()
    };
    let (busy, waiting) = (feed(0), feed(1));
    std::thread::scope(|s| {
        let first = s.spawn(|| busy.search(&q()));
        // The first request holds the only place.
        while server.hits() == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancel = Cancel::default();
        let stopper = cancel_after(&cancel, Duration::from_millis(50));
        let started = Instant::now();
        assert_eq!(
            waiting.search_until(&q(), &cancel).unwrap_err(),
            SearchError::Cancelled
        );
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "not after the first"
        );
        stopper.join().unwrap();
        assert!(first.join().unwrap().is_ok());
    });
    assert_eq!(server.hits(), 1, "the stopped search sent nothing");
}

#[test]
fn a_stopped_search_does_not_wait_out_its_feeds_interval() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])));
    let template = format!("{}/rss", server.base());
    let slow = FetchLimits {
        min_interval: Duration::from_secs(20),
        ..limits()
    };
    let feed = HttpFeed::new(config(&template, LOCAL), Limiter::default(), slow).unwrap();
    assert!(feed.search(&q()).is_ok());
    let cancel = Cancel::default();
    let stopper = cancel_after(&cancel, Duration::from_millis(50));
    let started = Instant::now();
    assert_eq!(
        feed.search_until(&q(), &cancel).unwrap_err(),
        SearchError::Cancelled
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    stopper.join().unwrap();
    assert_eq!(server.hits(), 1);
}

#[test]
fn search_all_until_asks_nothing_once_stopped() {
    let server = Server::start(|_| Reply::ok(RSS, rss(&[])));
    let real = local_feed(&server, "/rss");
    let fake = FakeFeed::new("f-fake", "Fake");
    fake.put([release("f-fake", "Example Manga v01", 1)]);
    let feeds: [&dyn Feed; 2] = [&real, &fake];
    let cancel = Cancel::default();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    let mut n = 0;
    search_all_until(&feeds, &q(), &cancel, |o| {
        assert_eq!(o.result.unwrap_err(), SearchError::Cancelled);
        n += 1;
    });
    assert_eq!(n, 2);
    assert_eq!(server.hits(), 0);
    assert_eq!(fake.queries(), [], "the fake is not asked either");
    // A token that is never set changes nothing.
    let mut kept = 0;
    search_all_until(&feeds, &q(), &Cancel::default(), |o| {
        kept += o.result.unwrap().releases.len();
    });
    assert_eq!(kept, 1);
}

struct Panics;

impl Feed for Panics {
    fn id(&self) -> &'static str {
        "f-panics"
    }
    fn name(&self) -> &'static str {
        "Panics"
    }
    fn enabled(&self) -> bool {
        true
    }
    fn search(&self, _: &Query) -> Result<SearchResults, SearchError> {
        panic!("a bug in one feed");
    }
    fn torrent(&self, _: &TorrentUrl) -> Result<TorrentFile, SearchError> {
        panic!("a bug in one feed");
    }
}

#[test]
fn search_all_keeps_each_feeds_answer_apart() {
    let ok = FakeFeed::new("f-ok", "Ok");
    ok.put([release("f-ok", "Example Manga v01", 1)]);
    let slow = FakeFeed::new("f-slow", "Slow");
    slow.set_delay(Duration::from_millis(400));
    slow.put([release("f-slow", "Example Manga v02", 2)]);
    let broken = FakeFeed::new("f-broken", "Broken");
    broken.set_error(Some(SearchError::Status(500)));
    let off = FakeFeed::new("f-off", "Off").disabled();
    off.put([release("f-off", "Example Manga v03", 3)]);
    // A real feed whose server is down, next to the fakes.
    let mut cfg = config("http://127.0.0.1:1/rss?q={query}", LOCAL);
    cfg.id = "f-down".into();
    let down = HttpFeed::new(cfg, Limiter::default(), limits()).unwrap();
    let feeds: [&dyn Feed; 6] = [&ok, &slow, &broken, &off, &Panics, &down];
    let mut order = Vec::new();
    let mut results = std::collections::HashMap::new();
    search_all(&feeds, &q(), |o| {
        order.push(o.id.clone());
        results.insert(o.id, o.result);
    });
    assert_eq!(results.len(), 5, "the disabled feed is not asked");
    assert_eq!(off.queries(), []);
    assert_eq!(order.last().map(String::as_str), Some("f-slow"));
    assert_eq!(results["f-ok"].as_ref().unwrap().releases.len(), 1);
    assert_eq!(results["f-slow"].as_ref().unwrap().releases.len(), 1);
    assert_eq!(results["f-broken"], Err(SearchError::Status(500)));
    assert_eq!(results["f-panics"], Err(SearchError::Failed));
    assert_eq!(results["f-down"], Err(SearchError::Unreachable));
}

const TORRENT: &[u8] = b"d8:announce0:4:infod4:name4:teste";

#[test]
fn torrent_files_come_through_the_same_rules() {
    let server = Server::start(|target| match target {
        "/dl/ok" => Reply::ok("application/x-bittorrent", TORRENT),
        "/dl/untyped" => Reply {
            headers: Vec::new(),
            ..Reply::ok("", TORRENT)
        },
        "/dl/html" => Reply::ok("text/html", "<html>"),
        "/dl/big" => Reply::ok("application/octet-stream", vec![b'd'; 2048]),
        "/dl/endless" => Reply {
            body: Body::Endless,
            ..Reply::ok("application/x-bittorrent", Vec::new())
        },
        "/dl/notbencode" => Reply::ok("application/octet-stream", "<rss/>"),
        "/dl/magnet" => Reply::redirect(&format!("magnet:?xt=urn:btih:{HASH}&dn=Example")),
        "/dl/badmagnet" => Reply::redirect("magnet:?xt=urn:btih:nothex"),
        "/dl/hop" => Reply::redirect("/dl/ok"),
        "/dl/https" => Reply::redirect("https://127.0.0.1/dl/ok"),
        _ => Reply::status(404),
    });
    let feed = local_feed(&server, "/rss");
    let get = |path: &str| feed.torrent(&TorrentUrl::new(format!("{}{path}", server.base()), None));
    assert_eq!(get("/dl/ok").unwrap(), TorrentFile::Bytes(TORRENT.to_vec()));
    assert_eq!(
        get("/dl/untyped").unwrap(),
        TorrentFile::Bytes(TORRENT.to_vec())
    );
    assert_eq!(
        get("/dl/hop").unwrap(),
        TorrentFile::Bytes(TORRENT.to_vec())
    );
    assert_eq!(
        get("/dl/html").unwrap_err(),
        SearchError::ContentType("text/html".into())
    );
    let too_large = SearchError::TooLarge { limit: 1024 };
    assert_eq!(get("/dl/big").unwrap_err(), too_large);
    assert_eq!(get("/dl/endless").unwrap_err(), too_large);
    assert_eq!(get("/dl/notbencode").unwrap_err(), SearchError::NotATorrent);
    let TorrentFile::Magnet(m) = get("/dl/magnet").unwrap() else {
        panic!("a redirect to a magnet is the magnet");
    };
    assert_eq!(m.info_hashes().primary().to_string(), HASH);
    assert_eq!(
        get("/dl/badmagnet").unwrap_err(),
        SearchError::Redirect(RedirectError::Invalid)
    );
    assert_eq!(
        get("/dl/https").unwrap_err(),
        SearchError::Redirect(RedirectError::SchemeChanged)
    );
    // A feed's own search never takes a magnet redirect.
    let search = local_feed(&server, "/dl/magnet");
    assert_eq!(
        search.search(&q()).unwrap_err(),
        SearchError::Redirect(RedirectError::SchemeChanged)
    );
}

#[test]
fn a_local_feeds_links_elsewhere_go_out_as_public_requests() {
    let server = Server::start(|_| Reply::ok("application/x-bittorrent", TORRENT));
    let port = server.addr.port();
    // Under the test switch loopback counts as public, so the feed's own
    // (local) client would refuse this server and only the public one
    // reaches it.
    let test = TestNet {
        plain_http: true,
        loopback_is_public: true,
        hosts: vec![(
            "files.example.test".into(),
            vec![IpAddr::from([127, 0, 0, 1])],
        )],
    };
    let feed = HttpFeed::with_test_net(
        config(
            "http://192.168.1.20:9117/api?q={query}&apikey={apikey}",
            LOCAL,
        ),
        Limiter::default(),
        limits(),
        test,
    )
    .unwrap();
    let elsewhere = TorrentUrl::new(format!("http://files.example.test:{port}/x.torrent"), None);
    assert_eq!(
        feed.torrent(&elsewhere).unwrap(),
        TorrentFile::Bytes(TORRENT.to_vec())
    );
    // Other origins never reach the LAN, even from a local feed.
    let lan = TorrentUrl::new("https://192.168.1.30/x.torrent".into(), None);
    assert_eq!(feed.torrent(&lan).unwrap_err(), SearchError::LocalAddress);
    assert_eq!(server.hits(), 1);
}

const CAPS: &str = "<caps><server title=\"Example Indexer\"/>\
    <searching><search available=\"yes\" supportedParams=\"q\"/></searching>\
    <categories><category id=\"7000\" name=\"Books\">\
    <subcat id=\"7030\" name=\"Comics\"/></category></categories></caps>";

#[test]
fn a_torznab_feeds_test_reads_its_capabilities() {
    let server = Server::start(|target| {
        if target.starts_with("/api?t=caps") {
            Reply::ok("application/xml", CAPS)
        } else if target.contains("?t=search") {
            Reply::ok(
                RSS,
                rss(&[item(
                    "Example Manga v01",
                    &format!("<link>magnet:?xt=urn:btih:{HASH}</link>"),
                )]),
            )
        } else {
            Reply::status(404)
        }
    });
    let template = |path: &str| {
        format!(
            "{}{path}?t=search&q={{query}}&cat={{category}}&apikey={{apikey}}#x",
            server.base()
        )
    };
    let mut cfg = config(&template("/api"), LOCAL);
    cfg.kind = FeedKind::Torznab;
    let feed = HttpFeed::new(cfg.clone(), Limiter::default(), limits()).unwrap();
    let report = feed.test(&q()).unwrap();
    assert_eq!(report.kept, 1);
    let caps = report.caps.unwrap().unwrap();
    assert_eq!(caps.server_title.as_deref(), Some("Example Indexer"));
    assert_eq!(caps.categories[0].subcategories[0].id, 7030);
    // Only the key goes with t=caps.
    let requests = server.requests();
    assert!(
        requests[0].starts_with(&format!("GET /api?t=caps&apikey={KEY_ENCODED} ")),
        "{}",
        requests[0]
    );

    // A caps failure is reported, and the search still runs.
    cfg.template = UrlTemplate::parse(&template("/nocaps")).unwrap();
    let broken = HttpFeed::new(cfg, Limiter::default(), limits()).unwrap();
    let report = broken.test(&q()).unwrap();
    assert_eq!(report.kept, 1);
    assert_eq!(report.caps, Some(Err(SearchError::Status(404))));

    // Other feeds send no caps request.
    let before = server.hits();
    let rss_feed = HttpFeed::new(
        config(&template("/api"), LOCAL),
        Limiter::default(),
        limits(),
    )
    .unwrap();
    assert_eq!(rss_feed.test(&q()).unwrap().caps, None);
    assert_eq!(server.hits(), before + 1);
}

#[test]
fn requests_to_one_feed_are_spaced_out() {
    let server = Server::start(|target| {
        if target.starts_with("/dl") {
            Reply::ok("application/x-bittorrent", TORRENT)
        } else {
            Reply::ok(RSS, rss(&[]))
        }
    });
    let spaced = FetchLimits {
        min_interval: Duration::from_millis(300),
        ..limits()
    };
    let feed = |path: &str| {
        HttpFeed::new(
            config(&format!("{}{path}", server.base()), LOCAL),
            Limiter::default(),
            spaced,
        )
        .unwrap()
    };
    let one = feed("/a");
    let start = Instant::now();
    one.search(&q()).unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(300),
        "the first is not delayed"
    );
    one.search(&q()).unwrap();
    let link = TorrentUrl::new(format!("{}/dl/1", server.base()), None);
    one.torrent(&link).unwrap();
    assert!(
        start.elapsed() >= Duration::from_millis(600),
        "{:?}",
        start.elapsed()
    );
    // Another feed has its own interval.
    let other = feed("/b");
    let start = Instant::now();
    other.search(&q()).unwrap();
    assert!(start.elapsed() < Duration::from_millis(300));
    assert_eq!(server.hits(), 4);
}

#[test]
fn a_local_feeds_torrent_redirects_elsewhere_follow_the_public_rules() {
    // A local indexer proxy often redirects a download to whatever the
    // remote indexer's item said: that is a link from the internet, so
    // off the feed's own origin it gets the link rules' public request,
    // never the local network.
    let lan = Server::start(|_| Reply::ok("application/x-bittorrent", TORRENT));
    let lan_name = format!("http://localhost:{}/x.torrent", lan.addr.port());
    let lan_addr = format!("{}/x.torrent", lan.base());
    let server = Server::start(move |target| match target {
        "/dl/name" => Reply::redirect(&lan_name),
        "/dl/addr" => Reply::redirect(&lan_addr),
        "/dl/ok" => Reply::ok("application/x-bittorrent", TORRENT),
        "/dl/hop" => Reply::redirect("/dl/ok"),
        _ => Reply::status(404),
    });
    // Plain http allowed on both clients, so only the network decides.
    let test = TestNet {
        plain_http: true,
        ..TestNet::default()
    };
    let feed = HttpFeed::with_test_net(
        config(&format!("{}/rss", server.base()), LOCAL),
        Limiter::default(),
        limits(),
        test,
    )
    .unwrap();
    let get = |path: &str| feed.torrent(&TorrentUrl::new(format!("{}{path}", server.base()), None));
    assert_eq!(get("/dl/name").unwrap_err(), SearchError::LocalAddress);
    assert_eq!(get("/dl/addr").unwrap_err(), SearchError::LocalAddress);
    assert_eq!(lan.hits(), 0, "the other LAN server is never asked");
    // Redirects on the feed's own origin still go through its own rules.
    assert_eq!(
        get("/dl/hop").unwrap(),
        TorrentFile::Bytes(TORRENT.to_vec())
    );
    // A feed search is the user's own address: its redirects keep the
    // feed's network (see redirects_are_bounded_...).
}

#[test]
fn server_text_in_caps_and_types_is_redacted() {
    let server = Server::start(|target| {
        if target.starts_with("/api?t=caps") {
            Reply::ok(
                "application/xml",
                format!(
                    "<caps><server title=\"Example Indexer {KEY}\"/>\
                     <searching><search available=\"yes\" supportedParams=\"q,{KEY}\"/>\
                     </searching><categories><category id=\"7000\" name=\"Books {KEY}\">\
                     <subcat id=\"7030\" name=\"Comics {KEY_ENCODED}\"/></category>\
                     </categories></caps>"
                ),
            )
        } else {
            Reply::ok("text/x-fictional-key0042", "x")
        }
    });
    // A key made only of lowercase token characters, so it survives
    // `shown_type`.
    let token_key = ApiKey::new("fictional-key0042").unwrap();
    let mut cfg = config(
        &format!(
            "{}/api?t=search&q={{query}}&apikey={{apikey}}",
            server.base()
        ),
        LOCAL,
    );
    cfg.kind = FeedKind::Torznab;
    let feed = HttpFeed::new(cfg.clone(), Limiter::default(), limits()).unwrap();
    let caps = feed.caps().unwrap().unwrap();
    let printed = format!("{caps:?}");
    assert!(!printed.contains("FICTIONAL"), "{printed}");
    assert!(!printed.contains("0042"), "{printed}");
    assert_eq!(
        caps.server_title.as_deref(),
        Some("Example Indexer <redacted>")
    );

    cfg.api_key = Some(token_key);
    let feed = HttpFeed::new(cfg, Limiter::default(), limits()).unwrap();
    let e = feed.search(&q()).unwrap_err();
    assert!(matches!(e, SearchError::ContentType(_)), "{e:?}");
    assert!(!format!("{e} {e:?}").contains("fictional-key0042"), "{e:?}");
}

/// Waits until `n` threads sleep in `limiter`, without a deadline: the
/// test fails by its own timeout if they never do.
fn wait_for_waiters(limiter: &Limiter, n: usize) {
    while limiter.0.waiting.load(Ordering::SeqCst) < n {
        std::thread::yield_now();
    }
}

/// A stopped waiter woken by a freed slot passes the wakeup on, so the
/// next waiter takes the slot now, not at its next poll. The poll is an
/// hour, so only the wakeup can let the second waiter in: no timing.
#[test]
fn a_stopped_waiter_passes_a_freed_slot_on() {
    let limiter = Limiter::with_poll(1, Duration::from_secs(3600));
    let held = limiter.acquire(&Cancel::default()).unwrap();
    let stopped = Cancel::default();
    std::thread::scope(|s| {
        // The stopped one waits first, so it is the one a single wakeup
        // reaches (waiters on a condition variable wake in order on Linux).
        let first = s.spawn(|| limiter.acquire(&stopped).is_some());
        wait_for_waiters(&limiter, 1);
        stopped.cancel();
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = &limiter;
        let second = s.spawn(move || {
            let got = shared.acquire(&Cancel::default()).is_some();
            tx.send(got).unwrap();
        });
        wait_for_waiters(&limiter, 2);
        // Counted just before it sleeps: a waiter not yet asleep when the
        // slot is freed wakes by itself, and the test would pass without
        // the hand-off. The pause only makes it test something; with the
        // hand-off it passes either way.
        std::thread::sleep(Duration::from_millis(50));
        drop(held);
        assert!(!first.join().unwrap(), "the stopped waiter took no slot");
        let got = rx.recv_timeout(Duration::from_secs(20));
        // On failure, wake it so the test ends instead of waiting an hour.
        limiter.0.freed.notify_all();
        second.join().unwrap();
        assert_eq!(got, Ok(true), "the second waiter got the slot");
    });
}

#[test]
fn the_query_filter_compares_titles_as_the_matcher_does() {
    // Long vowels, and a hyphen between syllables, either way round.
    for (title, query) in [
        ("[Example Subs] Kyouhen Sample (BD 1080p)", "Kyo-hen Sample"),
        ("[Example Subs] Kyo-hen Sample (BD 1080p)", "Kyouhen Sample"),
        ("[Example Subs] Kyouhen Sample - 03", "Kyohen sample"),
        ("[Example Subs] Mooshi Kuuro - 03", "Moshi Kuro"),
        ("[Example Subs] Sam-poh Example - 03", "Sampou Example"),
        (
            "[Example Subs] Sample, the Example! - 03",
            "sample the example",
        ),
        ("[Example Subs] Sample Kyōhen - 03", "Sample Kyouhen"),
        ("[Example Subs] Re-Sample - 03", "Re Sample"),
        ("anything at all", ""),
    ] {
        assert!(matches_query(title, query), "{title} / {query}");
    }
    for (title, query) in [
        ("[Example Subs] Kyouhen Sample - 03", "Kyouhen Other"),
        ("[Example Subs] Kyouhen - 03", "Kyouhen Sample"),
        ("[Example Subs] Kahen Sample - 03", "Kyohen Sample"),
    ] {
        assert!(!matches_query(title, query), "{title} / {query}");
    }
}
