// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A minimal HTTP/1.1 server that exposes exactly one torrent file per
//! route to mpv, on loopback only.
//!
//! Rules: bind 127.0.0.1 on an ephemeral port; every route is
//! `/<token>/<fixed name>`, where the token is 128 random bits per route and
//! the name is chosen by us, never taken from torrent metadata. Anything else
//! is 404. GET and HEAD only, a single byte range, bounded header size and
//! header read time, and a cap on concurrent connections, because every open
//! librqbit stream holds one of the session's blocking permits.

use std::{
    collections::HashMap,
    io::SeekFrom,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use librqbit::ManagedTorrent;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
};

/// Largest request head we accept, request line plus headers.
const MAX_HEAD: usize = 8 * 1024;
/// Time a client gets to send its request head. mpv sends it at once.
const HEAD_TIMEOUT: Duration = Duration::from_secs(2);
/// Connections still sending their head. Kept apart from the stream cap,
/// so idle connections without the token cannot starve playback.
pub const MAX_PENDING: usize = 64;
/// Responses streaming a body, across all routes; each holds a librqbit
/// stream. mpv uses one at a time, plus a short overlap after a seek. Must
/// stay well below the session's blocking permits (librqbit default: 8),
/// see docs/spikes/s3.md. Only taken once Host and token match.
pub const MAX_STREAMS: usize = 4;
/// Default time a single write to the client may take. A client that stops
/// reading (a full socket buffer) is dropped, releasing its stream.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

trait StreamIo: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> StreamIo for T {}

struct Route {
    torrent: Arc<ManagedTorrent>,
    file_id: usize,
    len: u64,
    /// Set when the route is removed: aborts its in-flight responses.
    closed: watch::Sender<bool>,
}

struct Shared {
    routes: Mutex<HashMap<String, Route>>,
    port: u16,
    pending_permits: Arc<Semaphore>,
    stream_permits: Arc<Semaphore>,
    write_timeout: Duration,
    /// Requests being served right now (each holds one librqbit stream).
    active: AtomicUsize,
    rejected: AtomicUsize,
}

pub struct StreamServer {
    shared: Arc<Shared>,
    addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

/// 128 bits from the OS RNG, hex-encoded.
pub fn random_token() -> anyhow::Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Constant-time comparison, so response timing does not leak the token.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl StreamServer {
    pub async fn start(write_timeout: Duration) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            routes: Mutex::new(HashMap::new()),
            port: addr.port(),
            pending_permits: Arc::new(Semaphore::new(MAX_PENDING)),
            stream_permits: Arc::new(Semaphore::new(MAX_STREAMS)),
            write_timeout,
            active: AtomicUsize::new(0),
            rejected: AtomicUsize::new(0),
        });
        let (shutdown, mut rx) = watch::channel(false);
        let s = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    acc = listener.accept() => {
                        let Ok((sock, peer)) = acc else { continue };
                        // Defence in depth: the socket is bound to loopback,
                        // so this can only fail if that changes.
                        if !peer.ip().is_loopback() {
                            continue;
                        }
                        // Too many heads in flight: close without a word.
                        let Ok(pending) = s.pending_permits.clone().try_acquire_owned() else {
                            s.rejected.fetch_add(1, Ordering::Relaxed);
                            continue;
                        };
                        let s = s.clone();
                        let rx = rx.clone();
                        tokio::spawn(async move {
                            let _ = handle(s, sock, rx, pending).await;
                        });
                    }
                }
            }
            // Dropping the listener here closes the port.
        });
        Ok(Self {
            shared,
            addr,
            shutdown,
            task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Registers one file and returns its URL. `name` is ours (for example
    /// "video.mkv"), so that untrusted names never reach mpv's command line.
    pub fn add_route(
        &self,
        torrent: Arc<ManagedTorrent>,
        file_id: usize,
        len: u64,
        name: &str,
    ) -> anyhow::Result<String> {
        anyhow::ensure!(
            name.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-'),
            "route name must be [A-Za-z0-9.-]"
        );
        let token = random_token()?;
        let path = format!("/{token}/{name}");
        self.shared.routes.lock().unwrap().insert(
            path.clone(),
            Route {
                torrent,
                file_id,
                len,
                closed: watch::channel(false).0,
            },
        );
        Ok(format!("http://{}{}", self.addr, path))
    }

    pub fn remove_route(&self, url: &str) {
        if let Some(path) = url.strip_prefix(&format!("http://{}", self.addr))
            && let Some(r) = self.shared.routes.lock().unwrap().remove(path)
        {
            let _ = r.closed.send(true);
        }
    }

    pub fn write_timeout(&self) -> Duration {
        self.shared.write_timeout
    }

    pub fn active(&self) -> usize {
        self.shared.active.load(Ordering::Relaxed)
    }

    pub fn rejected(&self) -> usize {
        self.shared.rejected.load(Ordering::Relaxed)
    }

    /// Stops accepting, aborts in-flight responses and closes the port.
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
        self.shared.routes.lock().unwrap().clear();
    }
}

struct Request {
    method: String,
    path: String,
    host: Option<String>,
    range: Option<String>,
}

async fn read_head(sock: &mut TcpStream) -> anyhow::Result<Option<Request>> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            buf.truncate(end);
            break;
        }
        if buf.len() > MAX_HEAD {
            sock.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
            return Ok(None);
        }
        let n = sock.read(&mut tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let head = std::str::from_utf8(&buf).context("non-UTF-8 head")?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_owned();
    let path = first.next().unwrap_or("").to_owned();
    let mut req = Request {
        method,
        path,
        host: None,
        range: None,
    };
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim().to_owned();
        if k.eq_ignore_ascii_case("host") {
            req.host = Some(v);
        } else if k.eq_ignore_ascii_case("range") {
            req.range = Some(v);
        }
    }
    Ok(Some(req))
}

/// Parses a single range `bytes=a-b`, `bytes=a-` or `bytes=-n`.
/// `Ok(None)`: no usable range, serve the whole file (RFC 9110 lets a server
/// ignore Range). `Err(())`: unsatisfiable, answer 416.
#[allow(clippy::result_unit_err)]
pub fn parse_range(v: &str, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = v.strip_prefix("bytes=") else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return Ok(None);
    };
    let (start, end_incl) = if a.is_empty() {
        let n: u64 = b.parse().map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        (len.saturating_sub(n), len - 1)
    } else {
        let s: u64 = a.parse().map_err(|_| ())?;
        let e = if b.is_empty() {
            len - 1
        } else {
            b.parse::<u64>().map_err(|_| ())?.min(len - 1)
        };
        (s, e)
    };
    if start >= len || end_incl < start {
        return Err(());
    }
    Ok(Some((start, end_incl)))
}

async fn reply(sock: &mut TcpStream, status: &str) -> anyhow::Result<()> {
    sock.write_all(
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await?;
    Ok(())
}

async fn handle(
    s: Arc<Shared>,
    mut sock: TcpStream,
    shutdown: watch::Receiver<bool>,
    pending: tokio::sync::OwnedSemaphorePermit,
) -> anyhow::Result<()> {
    let req = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut sock)).await {
        Ok(Ok(Some(r))) => r,
        _ => return Ok(()),
    };
    if req.method != "GET" && req.method != "HEAD" {
        return reply(&mut sock, "405 Method Not Allowed").await;
    }
    // DNS-rebinding guard: a browser tricked into talking to us sends the
    // attacker's host name. mpv sends the address we gave it.
    let expected_host = format!("127.0.0.1:{}", s.port);
    if req.host.as_deref() != Some(expected_host.as_str()) {
        return reply(&mut sock, "403 Forbidden").await;
    }
    // Exact match against the route table; no decoding, no normalisation,
    // so there is no path to traverse. Compared in constant time.
    let route = {
        let routes = s.routes.lock().unwrap();
        routes
            .iter()
            .find(|(p, _)| ct_eq(p.as_bytes(), req.path.as_bytes()))
            .map(|(_, r)| (r.torrent.clone(), r.file_id, r.len, r.closed.subscribe()))
    };
    let Some((torrent, file_id, len, closed)) = route else {
        return reply(&mut sock, "404 Not Found").await;
    };

    let (status, start, end_incl) = match req.range.as_deref().map(|r| parse_range(r, len)) {
        None | Some(Ok(None)) => ("200 OK", 0, len - 1),
        Some(Ok(Some((a, b)))) => ("206 Partial Content", a, b),
        Some(Err(())) => {
            let h = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(h.as_bytes()).await?;
            return Ok(());
        }
    };
    // The request is valid and carries the token: trade the pending slot for
    // a stream slot.
    drop(pending);
    let Ok(_stream_permit) = s.stream_permits.clone().try_acquire_owned() else {
        s.rejected.fetch_add(1, Ordering::Relaxed);
        return reply(&mut sock, "503 Service Unavailable").await;
    };
    let body_len = end_incl - start + 1;
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: video/x-matroska\r\nAccept-Ranges: bytes\r\nContent-Length: {body_len}\r\nConnection: close\r\nCache-Control: no-store\r\n"
    );
    if status.starts_with("206") {
        head.push_str(&format!(
            "Content-Range: bytes {start}-{end_incl}/{len}\r\n"
        ));
    }
    head.push_str("\r\n");
    tokio::time::timeout(s.write_timeout, sock.write_all(head.as_bytes())).await??;
    if req.method == "HEAD" {
        return Ok(());
    }

    s.active.fetch_add(1, Ordering::Relaxed);
    // Opening the stream can wait too (librqbit waits for the torrent to be
    // initialised), so the whole body is raced against route removal.
    let mut closed2 = closed.clone();
    let r = tokio::select! {
        r = serve_body((torrent, file_id), (start, body_len), sock, shutdown, closed, s.write_timeout) => r,
        _ = closed2.changed() => Ok(()),
    };
    s.active.fetch_sub(1, Ordering::Relaxed);
    r
}

async fn serve_body(
    (torrent, file_id): (Arc<ManagedTorrent>, usize),
    (start, body_len): (u64, u64),
    sock: TcpStream,
    mut shutdown: watch::Receiver<bool>,
    mut closed: watch::Receiver<bool>,
    write_timeout: Duration,
) -> anyhow::Result<()> {
    let stream = torrent.stream(file_id).await?;
    let mut stream: Pin<Box<dyn StreamIo>> = Box::pin(stream);
    stream.seek(SeekFrom::Start(start)).await?;
    let mut stream = stream.take(body_len);
    let (mut rd, mut wr) = sock.into_split();
    let mut buf = vec![0u8; 64 * 1024];
    let mut probe = [0u8; 1];
    loop {
        // Also watch the client side: mpv drops the old connection on every
        // seek. Without this, a request blocked on a missing piece would keep
        // its stream (and the piece priority at the old position) alive.
        let n = tokio::select! {
            r = stream.read(&mut buf) => r?,
            _ = rd.read(&mut probe) => return Ok(()),
            _ = shutdown.changed() => return Ok(()),
            _ = closed.changed() => return Ok(()),
        };
        if n == 0 {
            return Ok(());
        }
        // The write is raced too: a client that stops reading fills the
        // socket buffer, and an unbounded write would hold its slot and its
        // librqbit stream forever.
        tokio::select! {
            r = tokio::time::timeout(write_timeout, wr.write_all(&buf[..n])) => {
                r.map_err(|_| anyhow::anyhow!("client stopped reading"))??
            }
            _ = shutdown.changed() => return Ok(()),
            _ = closed.changed() => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=2-4", 10), Ok(Some((2, 4))));
        assert_eq!(parse_range("bytes=2-400", 10), Ok(Some((2, 9))));
        assert_eq!(parse_range("bytes=-3", 10), Ok(Some((7, 9))));
        assert_eq!(parse_range("bytes=-30", 10), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=10-", 10), Err(()));
        assert_eq!(parse_range("bytes=5-2", 10), Err(()));
        assert_eq!(parse_range("bytes=-0", 10), Err(()));
        assert_eq!(parse_range("bytes=x-", 10), Err(()));
        assert_eq!(parse_range("bytes=0-1,4-5", 10), Ok(None));
        assert_eq!(parse_range("items=0-1", 10), Ok(None));
    }

    #[test]
    fn token_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
