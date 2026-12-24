// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The loopback stream server against a plain TCP client, one rule at a
//! time (`torrent::stream`). No player is involved.

use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf},
    net::TcpStream,
    runtime::Handle,
};
use torrent::stream::{
    Limits, MAX_PENDING, MAX_ROUTES, MAX_STREAMS, MemorySource, Opening, Reader, Route, RouteError,
    RouteName, Server, StreamSource,
};

/// A fictional file: bytes that differ at every offset, so a wrong range
/// shows.
fn content(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 7 + i / 251) % 256).unwrap())
        .collect()
}

fn name(name: &str) -> RouteName {
    RouteName::new(name).unwrap()
}

fn start() -> Server {
    Server::start(&Handle::current()).unwrap()
}

fn memory_route(server: &Server, bytes: Vec<u8>) -> Route {
    server
        .add(Arc::new(MemorySource::new(bytes)), name("video.mkv"))
        .unwrap()
}

/// The path part of a route's URL.
fn path(server: &Server, route: &Route) -> String {
    let prefix = format!("http://{}", server.addr());
    route
        .url()
        .for_player()
        .strip_prefix(&prefix)
        .unwrap()
        .to_owned()
}

fn host(server: &Server) -> String {
    format!("127.0.0.1:{}", server.addr().port())
}

fn get(server: &Server, path: &str, extra: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: test\r\n{extra}\r\n",
        host(server)
    )
}

#[derive(Debug)]
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Reads to the end of the connection (the server closes after every
/// answer) and splits the answer. `None` when the server closed without
/// one.
async fn read_response(socket: &mut TcpStream) -> Option<Response> {
    let mut raw = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(10), socket.read_to_end(&mut raw)).await;
    assert!(read.is_ok(), "the server kept the connection open");
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Option<Response> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).unwrap();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    assert!(status_line.starts_with("HTTP/1.1 "), "{status_line}");
    let status = status_line[9..12].parse().unwrap();
    let headers = lines
        .map(|line| {
            let (n, v) = line.split_once(": ").unwrap();
            (n.to_owned(), v.to_owned())
        })
        .collect();
    Some(Response {
        status,
        headers,
        body: raw[end + 4..].to_vec(),
    })
}

async fn connect(addr: SocketAddr) -> TcpStream {
    TcpStream::connect(addr).await.unwrap()
}

async fn request(addr: SocketAddr, raw: &[u8]) -> Option<Response> {
    let mut socket = connect(addr).await;
    socket.write_all(raw).await.unwrap();
    read_response(&mut socket).await
}

async fn status(addr: SocketAddr, raw: &str) -> u16 {
    request(addr, raw.as_bytes())
        .await
        .expect("an answer")
        .status
}

/// Reads until the response head has arrived, and returns it with the
/// body bytes read so far.
async fn read_head(socket: &mut TcpStream) -> (Response, usize) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), socket.read(&mut buf))
            .await
            .expect("a head in time")
            .unwrap();
        assert_ne!(n, 0, "closed before a head");
        raw.extend_from_slice(&buf[..n]);
        if let Some(response) = parse_response(&raw) {
            let body = response.body.len();
            return (response, body);
        }
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A reader that never yields a byte, as an engine stream waiting on a
/// piece that never comes. Counts the readers alive.
struct Never(Arc<AtomicUsize>);

impl AsyncRead for Never {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

impl Drop for Never {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serves `prefix`, then stalls forever, of a file `len` bytes long.
struct Stalling {
    prefix: Arc<[u8]>,
    len: u64,
    open: Arc<AtomicUsize>,
}

impl Stalling {
    fn new(prefix: usize, len: u64) -> (Arc<Self>, Arc<AtomicUsize>) {
        let open = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(Self {
            prefix: content(prefix).into(),
            len,
            open: open.clone(),
        });
        (source, open)
    }
}

impl StreamSource for Stalling {
    fn len(&self) -> u64 {
        self.len
    }

    fn open(&self, start: u64) -> Opening {
        self.open.fetch_add(1, Ordering::SeqCst);
        let never = Never(self.open.clone());
        let mut cursor = std::io::Cursor::new(self.prefix.clone());
        cursor.set_position(start);
        Box::pin(async move { Ok(Box::pin(cursor.chain(never)) as Reader) })
    }
}

/// An endless file of one repeated byte, counting its readers.
struct Endless(Arc<AtomicUsize>);

struct Counted<R>(R, Arc<AtomicUsize>);

impl<R: AsyncRead + Unpin> AsyncRead for Counted<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<R> Drop for Counted<R> {
    fn drop(&mut self) {
        self.1.fetch_sub(1, Ordering::SeqCst);
    }
}

impl StreamSource for Endless {
    fn len(&self) -> u64 {
        1 << 40
    }

    fn open(&self, _: u64) -> Opening {
        self.0.fetch_add(1, Ordering::SeqCst);
        let reader = Counted(tokio::io::repeat(0x5a), self.0.clone());
        Box::pin(async move { Ok(Box::pin(reader) as Reader) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listens_on_loopback_with_a_token_per_route() {
    let server = start();
    assert_eq!(server.addr().ip().to_string(), "127.0.0.1");
    let a = memory_route(&server, content(10));
    let b = memory_route(&server, content(10));
    let (pa, pb) = (path(&server, &a), path(&server, &b));
    for p in [&pa, &pb] {
        let (token, rest) = p[1..].split_once('/').unwrap();
        assert_eq!(token.len(), 32);
        assert!(
            token
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(rest, "video.mkv");
    }
    assert_ne!(pa, pb);
    assert_eq!(server.stats().routes, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn debug_never_shows_the_token() {
    let server = start();
    let route = memory_route(&server, content(10));
    let token = path(&server, &route)[1..33].to_owned();
    for shown in [
        format!("{route:?}"),
        format!("{:?}", route.url()),
        format!("{server:?}"),
        format!("{route:#?}"),
    ] {
        assert!(!shown.contains(&token), "{shown}");
    }
    assert_eq!(format!("{:?}", route.url()), "StreamUrl(<redacted>)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_and_head_serve_the_whole_file() {
    let server = start();
    let bytes = content(300_000);
    let route = memory_route(&server, bytes.clone());
    let p = path(&server, &route);

    let response = request(server.addr(), get(&server, &p, "").as_bytes())
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Length"), Some("300000"));
    assert_eq!(response.header("Content-Type"), Some("video/x-matroska"));
    assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
    assert_eq!(response.header("Connection"), Some("close"));
    assert_eq!(response.header("Content-Range"), None);
    assert!(response.body == bytes, "body differs");

    let head = format!("HEAD {p} HTTP/1.1\r\nHost: {}\r\n\r\n", host(&server));
    let response = request(server.addr(), head.as_bytes()).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Length"), Some("300000"));
    assert_eq!(response.body, [] as [u8; 0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_single_range_is_served() {
    let server = start();
    let bytes = content(1_000_000);
    let route = memory_route(&server, bytes.clone());
    let p = path(&server, &route);
    let cases: [(&str, usize, usize); 4] = [
        ("bytes=0-99", 0, 99),
        ("bytes=123456-654321", 123_456, 654_321),
        ("bytes=999000-", 999_000, 999_999),
        ("bytes=-10", 999_990, 999_999),
    ];
    for (range, first, last) in cases {
        let raw = get(&server, &p, &format!("Range: {range}\r\n"));
        let response = request(server.addr(), raw.as_bytes()).await.unwrap();
        assert_eq!(response.status, 206, "{range}");
        assert_eq!(
            response.header("Content-Range"),
            Some(format!("bytes {first}-{last}/1000000").as_str())
        );
        assert_eq!(
            response.header("Content-Length"),
            Some((last - first + 1).to_string().as_str())
        );
        assert!(response.body == bytes[first..=last], "{range}");
    }
    // Past the end is cut to the end.
    let raw = get(&server, &p, "Range: bytes=999998-5000000\r\n");
    let response = request(server.addr(), raw.as_bytes()).await.unwrap();
    assert_eq!(response.status, 206);
    assert_eq!(response.body, bytes[999_998..]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_ranges_and_bad_ranges_are_416() {
    let server = start();
    let route = memory_route(&server, content(1000));
    let p = path(&server, &route);
    for range in [
        "bytes=0-1,4-5",
        "bytes=0-1, 4-5",
        "bytes=1000-",
        "bytes=5-2",
        "bytes=-0",
        "bytes=abc",
        "bytes= 0-1",
        "items=0-1",
        "bytes=18446744073709551616-",
    ] {
        let raw = get(&server, &p, &format!("Range: {range}\r\n"));
        let response = request(server.addr(), raw.as_bytes()).await.unwrap();
        assert_eq!(response.status, 416, "{range}");
        assert_eq!(response.header("Content-Range"), Some("bytes */1000"));
        assert_eq!(response.body, [] as [u8; 0]);
    }
    // Two Range headers are not one range either.
    let raw = get(&server, &p, "Range: bytes=0-1\r\nRange: bytes=2-3\r\n");
    assert_eq!(status(server.addr(), &raw).await, 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_file() {
    let server = start();
    let route = memory_route(&server, Vec::new());
    let p = path(&server, &route);
    let response = request(server.addr(), get(&server, &p, "").as_bytes())
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Length"), Some("0"));
    let raw = get(&server, &p, "Range: bytes=0-\r\n");
    assert_eq!(status(server.addr(), &raw).await, 416);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anything_but_the_exact_path_is_404() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    let token = &p[1..33];
    let mut changed = token.to_owned().into_bytes();
    changed[7] = if changed[7] == b'a' { b'b' } else { b'a' };
    let changed = String::from_utf8(changed).unwrap();
    let paths = [
        format!("/{changed}/video.mkv"),
        format!("/{}/video.mkv", token.to_ascii_uppercase()),
        format!("/{token}/other.mkv"),
        format!("/{token}/video.mkv/"),
        format!("/{token}/video.mkv?x=1"),
        format!("/{token}/video.mkv#x"),
        format!("/{token}//video.mkv"),
        format!("//{token}/video.mkv"),
        format!("/{token}/./video.mkv"),
        format!("/{token}/x/../video.mkv"),
        format!("/{token}/%76ideo.mkv"),
        format!("/{token}"),
        format!("/{token}/"),
        "/video.mkv".to_owned(),
        "/".to_owned(),
        format!("/{token}/../../../etc/passwd"),
    ];
    for other in paths {
        assert_eq!(
            status(server.addr(), &get(&server, &other, "")).await,
            404,
            "{other}"
        );
    }
    // Absolute-form targets are not origin-form, so not even looked up.
    let absolute = format!("http://{}{p}", host(&server));
    assert_eq!(
        status(server.addr(), &get(&server, &absolute, "")).await,
        400
    );
    // The real path still works.
    assert_eq!(status(server.addr(), &get(&server, &p, "")).await, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_must_be_ours() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    let port = server.addr().port();
    let with_host = |h: &str| format!("GET {p} HTTP/1.1\r\nHost: {h}\r\n\r\n");
    for wrong in [
        format!("attacker.example.test:{port}"),
        format!("localhost:{port}"),
        "127.0.0.1".to_owned(),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        format!("[::1]:{port}"),
        format!("127.0.0.1:{port}."),
        String::new(),
    ] {
        assert_eq!(
            status(server.addr(), &with_host(&wrong)).await,
            403,
            "{wrong}"
        );
    }
    let missing = format!("GET {p} HTTP/1.1\r\n\r\n");
    assert_eq!(status(server.addr(), &missing).await, 400);
    let twice =
        format!("GET {p} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    assert_eq!(status(server.addr(), &twice).await, 400);
    // Whitespace around the value is not part of it.
    assert_eq!(
        status(server.addr(), &with_host(&format!(" 127.0.0.1:{port} "))).await,
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_get_and_head() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    for method in ["POST", "PUT", "DELETE", "OPTIONS", "PATCH", "get"] {
        let raw = format!("{method} {p} HTTP/1.1\r\nHost: {}\r\n\r\n", host(&server));
        let response = request(server.addr(), raw.as_bytes()).await.unwrap();
        assert_eq!(response.status, 405, "{method}");
        assert_eq!(response.header("Allow"), Some("GET, HEAD"));
    }
    for raw in [
        format!("GET {p} HTTP/1.0\r\nHost: {}\r\n\r\n", host(&server)),
        format!("GET {p}\r\nHost: {}\r\n\r\n", host(&server)),
        format!("GET {p} HTTP/1.1\nHost: {}\n\n", host(&server)),
        get(&server, &p, "Content-Length: 4\r\n"),
        get(&server, &p, "Transfer-Encoding: chunked\r\n"),
        get(&server, &p, " folded\r\n"),
    ] {
        let response = request(server.addr(), raw.as_bytes()).await;
        // A head with bare LF never ends, so it times out unanswered.
        if let Some(response) = response {
            assert_eq!(response.status, 400, "{raw:?}");
        } else {
            assert!(raw.contains("\nHost") && !raw.contains("\r\n"), "{raw:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heads_over_16_kib_are_431() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    // Exactly the cap, without the blank line that would end it.
    let mut raw = get(&server, &p, "").trim_end().to_owned().into_bytes();
    raw.extend_from_slice(b"\r\nX-Padding: ");
    raw.resize(16 * 1024, b'a');
    let response = request(server.addr(), &raw).await.unwrap();
    assert_eq!(response.status, 431);
    // Just under the cap is fine.
    let pad = 16 * 1024 - get(&server, &p, "X: \r\n").len();
    let raw = get(&server, &p, &format!("X: {}\r\n", "a".repeat(pad)));
    assert_eq!(raw.len(), 16 * 1024);
    assert_eq!(status(server.addr(), &raw).await, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_head_is_dropped_after_2_s() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    let raw = get(&server, &p, "");
    let mut socket = connect(server.addr()).await;
    let began = Instant::now();
    // One byte every 300 ms: the whole head would take far longer than 2 s.
    let mut answer = Vec::new();
    for byte in raw.as_bytes() {
        if socket.write_all(&[*byte]).await.is_err() {
            break;
        }
        let mut buf = [0u8; 64];
        match tokio::time::timeout(Duration::from_millis(300), socket.read(&mut buf)).await {
            Err(_) => {}
            Ok(Ok(0) | Err(_)) => break,
            Ok(Ok(n)) => answer.extend_from_slice(&buf[..n]),
        }
    }
    let took = began.elapsed();
    assert!(answer.is_empty(), "answered a slow head");
    assert!(took >= Duration::from_millis(1800), "{took:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    wait_until("the pending slot is back", || server.stats().pending == 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_connections_cannot_starve_a_valid_request() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);

    // Well below the pending cap, idle connections change nothing.
    let mut idle = Vec::new();
    for _ in 0..16 {
        idle.push(connect(server.addr()).await);
    }
    wait_until("16 pending", || server.stats().pending == 16).await;
    assert_eq!(status(server.addr(), &get(&server, &p, "")).await, 200);

    // At the cap, more connections are closed without an answer.
    for _ in 16..MAX_PENDING {
        idle.push(connect(server.addr()).await);
    }
    wait_until("the pending cap", || server.stats().pending == MAX_PENDING).await;
    let began = Instant::now();
    let over = request(server.addr(), get(&server, &p, "").as_bytes()).await;
    assert!(over.is_none(), "{over:?}");
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(server.stats().refused >= 1);

    // The idle ones time out, and then requests go through again.
    wait_until("the idle heads time out", || server.stats().pending == 0).await;
    assert_eq!(status(server.addr(), &get(&server, &p, "")).await, 200);
    drop(idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_most_four_streams_and_a_leaving_client_frees_its_slot() {
    let server = start();
    let (source, open) = Stalling::new(1000, 1 << 30);
    let route = server.add(source, name("video.mkv")).unwrap();
    let p = path(&server, &route);
    let raw = get(&server, &p, "");

    let mut held = Vec::new();
    for _ in 0..MAX_STREAMS {
        let mut socket = connect(server.addr()).await;
        socket.write_all(raw.as_bytes()).await.unwrap();
        let (response, _) = read_head(&mut socket).await;
        assert_eq!(response.status, 200);
        held.push(socket);
    }
    wait_until("4 active", || server.stats().active == MAX_STREAMS).await;
    assert_eq!(open.load(Ordering::SeqCst), MAX_STREAMS);

    // A fifth is refused, a HEAD still answered, and the 4 held.
    assert_eq!(status(server.addr(), &raw).await, 503);
    let head_only = format!("HEAD {p} HTTP/1.1\r\nHost: {}\r\n\r\n", host(&server));
    assert_eq!(status(server.addr(), &head_only).await, 200);
    assert_eq!(server.stats().active, MAX_STREAMS);

    // A client that leaves while its read waits gives back its slot and
    // its reader at once.
    drop(held.pop());
    wait_until("a slot freed", || server.stats().active == MAX_STREAMS - 1).await;
    wait_until("its reader dropped", || {
        open.load(Ordering::SeqCst) == MAX_STREAMS - 1
    })
    .await;
    let mut socket = connect(server.addr()).await;
    socket.write_all(raw.as_bytes()).await.unwrap();
    assert_eq!(read_head(&mut socket).await.0.status, 200);
    held.push(socket);

    drop(held);
    wait_until("all slots freed", || server.stats().active == 0).await;
    wait_until("all readers dropped", || open.load(Ordering::SeqCst) == 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_route_cuts_its_responses_off() {
    let server = start();
    let (source, open) = Stalling::new(200_000, 1 << 30);
    let route = server.add(source, name("video.mkv")).unwrap();
    let other = memory_route(&server, content(50));
    let p = path(&server, &route);
    let other_path = path(&server, &other);

    let mut socket = connect(server.addr()).await;
    socket
        .write_all(get(&server, &p, "").as_bytes())
        .await
        .unwrap();
    let (response, mut got) = read_head(&mut socket).await;
    assert_eq!(response.status, 200);
    // Some of the body arrives, then the source stalls.
    let mut buf = vec![0u8; 65536];
    while got < 200_000 {
        let n = socket.read(&mut buf).await.unwrap();
        assert_ne!(n, 0);
        got += n;
    }
    wait_until("1 active", || server.stats().active == 1).await;

    route.remove();
    // The connection ends (closed or reset) instead of waiting on.
    let _ = tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut buf))
        .await
        .expect("cut off at once");
    wait_until("no active", || server.stats().active == 0).await;
    wait_until("its reader dropped", || open.load(Ordering::SeqCst) == 0).await;
    assert_eq!(status(server.addr(), &get(&server, &p, "")).await, 404);
    // Other routes are untouched.
    assert_eq!(
        status(server.addr(), &get(&server, &other_path, "")).await,
        200
    );
    assert_eq!(server.stats().routes, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_stops_reading_is_dropped() {
    let limits = Limits {
        write_timeout: Duration::from_millis(300),
        ..Limits::default()
    };
    let server = Server::start_with(&Handle::current(), limits).unwrap();
    let open = Arc::new(AtomicUsize::new(0));
    let route = server
        .add(Arc::new(Endless(open.clone())), name("video.mkv"))
        .unwrap();
    let p = path(&server, &route);
    let raw = get(&server, &p, "");
    let mut held = Vec::new();
    for _ in 0..MAX_STREAMS {
        let mut socket = connect(server.addr()).await;
        socket.write_all(raw.as_bytes()).await.unwrap();
        held.push(socket);
    }
    wait_until("4 active", || server.stats().active == MAX_STREAMS).await;
    // Nobody reads: the socket buffers fill, the writes time out.
    wait_until("all dropped", || server.stats().active == 0).await;
    wait_until("readers dropped", || open.load(Ordering::SeqCst) == 0).await;
    // And the slots serve the next request.
    let mut socket = connect(server.addr()).await;
    socket.write_all(raw.as_bytes()).await.unwrap();
    assert_eq!(read_head(&mut socket).await.0.status, 200);
    drop(held);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_cuts_everything_off_and_closes_the_port() {
    let server = start();
    let addr = server.addr();
    let (source, open) = Stalling::new(10, 1 << 30);
    let route = server.add(source, name("video.mkv")).unwrap();
    let p = path(&server, &route);

    let mut streaming = connect(addr).await;
    streaming
        .write_all(get(&server, &p, "").as_bytes())
        .await
        .unwrap();
    assert_eq!(read_head(&mut streaming).await.0.status, 200);
    // And one still sending its head.
    let mut pending = connect(addr).await;
    pending.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    wait_until("both in", || {
        let stats = server.stats();
        stats.active == 1 && stats.pending == 1
    })
    .await;

    tokio::time::timeout(Duration::from_secs(5), server.shutdown())
        .await
        .expect("shutdown in time");
    assert_eq!(open.load(Ordering::SeqCst), 0);
    for socket in [&mut streaming, &mut pending] {
        let mut rest = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut rest)).await;
        assert!(read.is_ok(), "still open after shutdown");
    }
    assert!(
        TcpStream::connect(addr).await.is_err(),
        "the port is still open"
    );
    // A route outliving the server is harmless.
    drop(route);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_limits() {
    let server = start();
    let mut routes = Vec::new();
    for _ in 0..MAX_ROUTES {
        routes.push(memory_route(&server, content(1)));
    }
    let full = server.add(Arc::new(MemorySource::new(content(1))), name("x.mkv"));
    assert_eq!(full.unwrap_err(), RouteError::Full);
    routes.pop();
    assert!(
        server
            .add(Arc::new(MemorySource::new(content(1))), name("x.mkv"))
            .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_forbid_sniffing_and_grant_no_cors() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    let head = format!("HEAD {p} HTTP/1.1\r\nHost: {}\r\n\r\n", host(&server));
    let options = format!(
        "OPTIONS {p} HTTP/1.1\r\nHost: {}\r\nOrigin: http://attacker.example.test\r\nAccess-Control-Request-Method: GET\r\n\r\n",
        host(&server)
    );
    let answered = [
        get(&server, &p, ""),
        get(&server, &p, "Range: bytes=1-2\r\n"),
        head,
    ];
    for raw in &answered {
        let response = request(server.addr(), raw.as_bytes()).await.unwrap();
        assert!(matches!(response.status, 200 | 206), "{raw:?}");
        assert_eq!(
            response.header("X-Content-Type-Options"),
            Some("nosniff"),
            "{raw:?}"
        );
    }
    let refused = [
        options,
        get(&server, "/nothing", ""),
        format!("GET {p} HTTP/1.1\r\nHost: attacker.example.test\r\n\r\n"),
    ];
    for raw in answered.iter().chain(&refused) {
        let response = request(server.addr(), raw.as_bytes()).await.unwrap();
        assert!(
            response
                .headers
                .iter()
                .all(|(name, _)| !name.to_ascii_lowercase().starts_with("access-control")),
            "{raw:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_tricks_are_403() {
    let server = start();
    let route = memory_route(&server, content(100));
    let p = path(&server, &route);
    let port = server.addr().port();
    for wrong in [
        format!("127.0.0.1:{port}@attacker.example.test"),
        format!("attacker.example.test@127.0.0.1:{port}"),
        format!("127.0.0.1:0{port}"),
        format!("127.0.0.1:{port}:{port}"),
        format!("127.0.0.1:{port}, attacker.example.test"),
        format!("127.0.0.1.:{port}"),
        format!("127.1:{port}"),
        format!("0x7f000001:{port}"),
        format!("[::ffff:127.0.0.1]:{port}"),
        format!("127.0.0.1:{port}/"),
    ] {
        let raw = format!("GET {p} HTTP/1.1\r\nHost: {wrong}\r\n\r\n");
        assert_eq!(status(server.addr(), &raw).await, 403, "{wrong}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_request_per_connection() {
    let server = start();
    let bytes = content(1000);
    let route = memory_route(&server, bytes.clone());
    let p = path(&server, &route);
    // Two heads at once: only the first is answered, then the server
    // closes; the second is never read as a request.
    let raw = format!(
        "{}{}",
        get(&server, &p, "Range: bytes=0-9\r\n"),
        get(&server, &p, "")
    );
    let response = request(server.addr(), raw.as_bytes()).await.unwrap();
    assert_eq!(response.status, 206);
    assert_eq!(response.body, bytes[..10]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_port_is_closed_when_shutdown_returns() {
    for _ in 0..200 {
        let server = start();
        let addr = server.addr();
        server.shutdown().await;
        assert!(
            TcpStream::connect(addr).await.is_err(),
            "the port is still open"
        );
    }
}
