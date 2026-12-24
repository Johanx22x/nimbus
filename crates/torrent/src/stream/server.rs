// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The loopback HTTP/1.1 server itself: the listener, the route table and
//! one task per connection. Ported from spike S3's `http.rs`, with the
//! review round's fixes (docs/spikes/s3.md, findings 5, 9 and 15).

use std::{
    collections::HashMap,
    fmt::{self, Write as _},
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener as StdListener},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::Instant,
};

use super::{
    Limits, StreamSource,
    request::{self, HeadError, Method, Ranged},
};

/// The most routes registered at once. mpv reads one video and a few
/// companions at a time; the cap only bounds the constant-time lookup.
pub const MAX_ROUTES: usize = 64;

/// The longest route name, in bytes.
pub const MAX_NAME: usize = 64;

/// How much of a body is read from the source and written per step.
const CHUNK: usize = 64 * 1024;

/// The pause after a failed `accept` (out of file descriptors, say), so a
/// lasting failure does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

/// A route's last path segment: a name we choose, such as `video.mkv`,
/// never one taken from a torrent. 1 to [`MAX_NAME`] bytes of ASCII
/// letters, digits, `.`, `-` and `_`, not starting with a dot. Its
/// extension picks the `Content-Type`.
#[derive(Clone, PartialEq, Eq)]
pub struct RouteName(String);

impl RouteName {
    /// Checks a name.
    ///
    /// # Errors
    ///
    /// [`RouteError::Name`] when it breaks the rules above.
    pub fn new(name: &str) -> Result<Self, RouteError> {
        let ok = !name.is_empty()
            && name.len() <= MAX_NAME
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_');
        if ok {
            Ok(Self(name.to_owned()))
        } else {
            Err(RouteError::Name)
        }
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The `Content-Type` its extension stands for. mpv sniffs the bytes
    /// anyway; this only keeps the answer honest. Answers also carry
    /// `X-Content-Type-Options: nosniff`, so a browser never takes a
    /// subtitle or a video for a script or a page.
    fn content_type(&self) -> &'static str {
        let ext = self
            .0
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        match ext.as_deref() {
            Some("mkv") => "video/x-matroska",
            Some("mka") => "audio/x-matroska",
            Some("webm") => "video/webm",
            Some("mp4") => "video/mp4",
            Some("ass" | "ssa") => "text/x-ssa",
            Some("srt") => "application/x-subrip",
            _ => "application/octet-stream",
        }
    }
}

impl fmt::Debug for RouteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RouteName").field(&self.0).finish()
    }
}

/// Why a route could not be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteError {
    /// The name breaks [`RouteName`]'s rules.
    Name,
    /// [`MAX_ROUTES`] routes are registered already.
    Full,
    /// The OS random source failed, so there is no token.
    Random,
    /// The server was shut down.
    Stopped,
}

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name => "the stream route name is not allowed",
            Self::Full => "too many stream routes are open",
            Self::Random => "the OS random source failed",
            Self::Stopped => "the stream server has stopped",
        })
    }
}

impl std::error::Error for RouteError {}

/// A route's URL, `http://127.0.0.1:<port>/<token>/<name>`. It holds the
/// token, so it has no `Display`, its `Debug` prints nothing of it, and it
/// must never be logged, not even redacted. The one place it goes is the
/// player, over IPC ([`StreamUrl::for_player`]).
#[derive(Clone, PartialEq, Eq)]
pub struct StreamUrl(String);

impl StreamUrl {
    /// The URL itself, for the player's `loadfile` (or `sub-add`) over
    /// IPC. Never for a log line, an error, a title or a command line.
    #[must_use]
    pub fn for_player(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for StreamUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StreamUrl(<redacted>)")
    }
}

/// One registered file. Dropping it removes the route: later requests get
/// 404, and responses in flight are cut off at once.
pub struct Route {
    shared: Arc<Shared>,
    id: u64,
    name: RouteName,
    len: u64,
    url: StreamUrl,
}

impl Route {
    /// The URL to hand to the player.
    #[must_use]
    pub fn url(&self) -> &StreamUrl {
        &self.url
    }

    /// The route's name.
    #[must_use]
    pub fn name(&self) -> &RouteName {
        &self.name
    }

    /// The file's length, as its source gave it when the route was added.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Removes the route; the same as dropping it.
    pub fn remove(self) {}
}

impl Drop for Route {
    fn drop(&mut self) {
        if let Some(entry) = self.shared.routes().remove(&self.id) {
            entry.closed.send_replace(true);
        }
    }
}

impl fmt::Debug for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Route")
            .field("name", &self.name)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

struct Entry {
    /// `/<token>/<name>`, compared in constant time.
    path: String,
    source: Arc<dyn StreamSource>,
    len: u64,
    content_type: &'static str,
    /// Set when the route goes: cuts off its responses in flight.
    closed: watch::Sender<bool>,
}

struct Shared {
    routes: Mutex<HashMap<u64, Entry>>,
    next_id: AtomicU64,
    stopped: watch::Sender<bool>,
    /// `127.0.0.1:<port>`, the only `Host` accepted.
    host: String,
    limits: Limits,
    pending: Arc<Semaphore>,
    streams: Arc<Semaphore>,
    active: AtomicUsize,
    refused: AtomicUsize,
}

impl Shared {
    /// The route table. A panic while it was held cannot leave it half
    /// changed (every change is one map call), so a poisoned lock is
    /// taken as it is.
    fn routes(&self) -> MutexGuard<'_, HashMap<u64, Entry>> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counters, for tests and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerStats {
    /// Connections still sending their request head.
    pub pending: usize,
    /// Responses holding a stream slot right now.
    pub active: usize,
    /// Connections refused for want of a pending or stream slot, since the
    /// server started.
    pub refused: usize,
    /// Routes registered.
    pub routes: usize,
}

/// The loopback stream server. See the [module documentation](super).
pub struct Server {
    shared: Arc<Shared>,
    addr: SocketAddr,
    /// Closes once the accept loop and every connection task have ended.
    done: mpsc::Receiver<()>,
}

impl Server {
    /// Starts a server with the [default limits](Limits::default) on
    /// `runtime`, which must be a multi-thread runtime when the sources
    /// block in place (librqbit's streams do).
    ///
    /// # Errors
    ///
    /// When 127.0.0.1 cannot be bound.
    pub fn start(runtime: &Handle) -> io::Result<Self> {
        Self::start_with(runtime, Limits::default())
    }

    /// Starts a server with the given limits.
    ///
    /// # Errors
    ///
    /// When 127.0.0.1 cannot be bound.
    pub fn start_with(runtime: &Handle, limits: Limits) -> io::Result<Self> {
        // Loopback only, on a port the kernel picks; never a wildcard.
        let std_listener = StdListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        std_listener.set_nonblocking(true)?;
        let addr = std_listener.local_addr()?;
        let listener = {
            let _guard = runtime.enter();
            TcpListener::from_std(std_listener)?
        };
        let (stopped, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            routes: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            stopped,
            host: format!("127.0.0.1:{}", addr.port()),
            pending: Arc::new(Semaphore::new(limits.max_pending)),
            streams: Arc::new(Semaphore::new(limits.max_streams)),
            limits,
            active: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
        });
        let (alive, done) = mpsc::channel(1);
        runtime.spawn(accept_loop(listener, shared.clone(), alive));
        Ok(Self { shared, addr, done })
    }

    /// The address it listens on, always 127.0.0.1.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Registers `source` under a new random token and returns its route.
    ///
    /// # Errors
    ///
    /// [`RouteError::Full`], [`RouteError::Random`] or
    /// [`RouteError::Stopped`].
    pub fn add(&self, source: Arc<dyn StreamSource>, name: RouteName) -> Result<Route, RouteError> {
        if *self.shared.stopped.borrow() {
            return Err(RouteError::Stopped);
        }
        let mut token = [0u8; 16];
        getrandom::fill(&mut token).map_err(|_| RouteError::Random)?;
        let mut path = String::with_capacity(34 + name.0.len());
        path.push('/');
        for byte in token {
            path.push(char::from(HEX[usize::from(byte >> 4)]));
            path.push(char::from(HEX[usize::from(byte & 0xf)]));
        }
        path.push('/');
        path.push_str(&name.0);
        let url = StreamUrl(format!("http://{}{path}", self.shared.host));
        let len = source.len();
        let entry = Entry {
            path,
            source,
            len,
            content_type: name.content_type(),
            closed: watch::channel(false).0,
        };
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut routes = self.shared.routes();
            // Checked again under the lock: `stop` sets the flag before
            // it drains the table, so a route is either drained or never
            // inserted.
            if *self.shared.stopped.borrow() {
                return Err(RouteError::Stopped);
            }
            if routes.len() >= MAX_ROUTES {
                return Err(RouteError::Full);
            }
            routes.insert(id, entry);
        }
        Ok(Route {
            shared: self.shared.clone(),
            id,
            name,
            len,
            url,
        })
    }

    /// The counters right now.
    #[must_use]
    pub fn stats(&self) -> ServerStats {
        let limits = &self.shared.limits;
        ServerStats {
            pending: limits.max_pending - self.shared.pending.available_permits(),
            active: self.shared.active.load(Ordering::Relaxed),
            refused: self.shared.refused.load(Ordering::Relaxed),
            routes: self.shared.routes().len(),
        }
    }

    /// Stops accepting, cuts off every response in flight, closes the port
    /// and waits until every connection task has ended. Routes still held
    /// answer nothing afterwards. Dropping the server does the same
    /// without waiting.
    pub async fn shutdown(mut self) {
        stop(&self.shared);
        while self.done.recv().await.is_some() {}
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        stop(&self.shared);
    }
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("addr", &self.addr)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn stop(shared: &Shared) {
    shared.stopped.send_replace(true);
    for (_, entry) in shared.routes().drain() {
        entry.closed.send_replace(true);
    }
}

/// Resolves once `flag` is set, or its sender is gone.
async fn set(mut flag: watch::Receiver<bool>) {
    let _ = flag.wait_for(|set| *set).await;
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>, alive: mpsc::Sender<()>) {
    let stopped = shared.stopped.subscribe();
    loop {
        let accepted = tokio::select! {
            () = set(stopped.clone()) => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((socket, peer)) = accepted else {
            tokio::time::sleep(ACCEPT_BACKOFF).await;
            continue;
        };
        // The socket is bound to 127.0.0.1, so this holds; kept in case
        // that ever changes.
        if !peer.ip().is_loopback() {
            continue;
        }
        // Too many heads in flight: close without a word.
        let Ok(pending) = shared.pending.clone().try_acquire_owned() else {
            shared.refused.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let shared = shared.clone();
        let alive = alive.clone();
        tokio::spawn(async move {
            connection(&shared, socket, pending).await;
            drop(alive);
        });
    }
    // Close the port before giving up `alive`: `shutdown` returns once
    // the last sender is gone, and parameters drop in reverse order, so
    // left to itself `alive` would go first.
    drop(listener);
    drop(alive);
}

/// What the head phase decided.
enum Verdict {
    /// Answer with this status and no body, then close.
    Refuse(Refusal),
    /// The token and `Host` match: serve `method` from `entry`.
    Serve(Serve),
}

#[derive(Clone, Copy)]
enum Refusal {
    BadRequest,
    Forbidden,
    NotFound,
    MethodNotAllowed,
    HeaderTooLarge,
    Unsatisfiable(u64),
    Unavailable,
}

struct Serve {
    method: Method,
    source: Arc<dyn StreamSource>,
    len: u64,
    content_type: &'static str,
    closed: watch::Receiver<bool>,
    range: Option<(u64, u64)>,
}

async fn connection(shared: &Shared, socket: TcpStream, pending: OwnedSemaphorePermit) {
    let (mut rd, mut wr) = socket.into_split();
    let stopped = shared.stopped.subscribe();
    let head_deadline = Instant::now() + shared.limits.head_timeout;
    let verdict = tokio::select! {
        () = set(stopped.clone()) => return,
        verdict = tokio::time::timeout_at(head_deadline, read_head(shared, &mut rd)) => verdict,
    };
    let verdict = match verdict {
        // Slow, closed or broken before a whole head arrived: close
        // without a word.
        Err(_) | Ok(None) => return,
        Ok(Some(verdict)) => verdict,
    };
    let serve = match verdict {
        Verdict::Refuse(refusal) => {
            // Still under the head deadline and still holding the pending
            // slot, so a client cannot park here either.
            let reply = refusal_head(refusal);
            let _ = guarded_write(&mut wr, reply.as_bytes(), head_deadline, &stopped, None).await;
            let _ = guarded_shutdown(&mut wr, head_deadline, &stopped, None).await;
            return;
        }
        Verdict::Serve(serve) => serve,
    };
    // The request is valid and carries the token: trade the pending slot
    // for a stream slot. A HEAD needs no stream.
    drop(pending);
    let _slot = if serve.method == Method::Get {
        let Ok(slot) = shared.streams.clone().try_acquire_owned() else {
            shared.refused.fetch_add(1, Ordering::Relaxed);
            let deadline = Instant::now() + shared.limits.write_timeout;
            let reply = refusal_head(Refusal::Unavailable);
            let _ = guarded_write(&mut wr, reply.as_bytes(), deadline, &stopped, None).await;
            let _ = guarded_shutdown(&mut wr, deadline, &stopped, None).await;
            return;
        };
        Some(slot)
    } else {
        None
    };
    let _active = Active::new(&shared.active, serve.method == Method::Get);
    respond(shared, rd, wr, serve, &stopped).await;
}

/// Reads the head (under the caller's deadline) and decides. `None`: the
/// client went away or the socket failed; nothing is answered.
async fn read_head(shared: &Shared, rd: &mut OwnedReadHalf) -> Option<Verdict> {
    let mut buf = vec![0u8; request::MAX_HEAD];
    let mut filled = 0;
    let end = loop {
        if filled == buf.len() {
            return Some(Verdict::Refuse(Refusal::HeaderTooLarge));
        }
        let n = rd.read(&mut buf[filled..]).await.ok()?;
        if n == 0 {
            return None;
        }
        // The blank line may straddle two reads.
        let from = filled.saturating_sub(3);
        filled += n;
        if let Some(end) = request::head_end(&buf[from..filled]) {
            break from + end;
        }
    };
    let head = match request::parse_head(&buf[..end]) {
        Ok(head) => head,
        Err(HeadError::Malformed) => return Some(Verdict::Refuse(Refusal::BadRequest)),
        Err(HeadError::Method) => return Some(Verdict::Refuse(Refusal::MethodNotAllowed)),
    };
    // DNS-rebinding guard: a browser tricked into calling us sends the
    // attacker's host name. mpv sends the address we gave it.
    if !ct_eq(head.host.as_bytes(), shared.host.as_bytes()) {
        return Some(Verdict::Refuse(Refusal::Forbidden));
    }
    // An exact match against the route table: no decoding, no
    // normalisation, so there is no path to traverse. Every route is
    // compared, in constant time, so timing says nothing about the token.
    let found = {
        let routes = shared.routes();
        let mut found = None;
        for entry in routes.values() {
            if ct_eq(entry.path.as_bytes(), head.target.as_bytes()) {
                found = Some((
                    entry.source.clone(),
                    entry.len,
                    entry.content_type,
                    entry.closed.subscribe(),
                ));
            }
        }
        found
    };
    let Some((source, len, content_type, closed)) = found else {
        return Some(Verdict::Refuse(Refusal::NotFound));
    };
    let range = match head.range.map(|value| request::parse_range(value, len)) {
        None => None,
        Some(Ranged::Part { first, last }) => Some((first, last)),
        Some(Ranged::Unsatisfiable) => {
            return Some(Verdict::Refuse(Refusal::Unsatisfiable(len)));
        }
    };
    Some(Verdict::Serve(Serve {
        method: head.method,
        source,
        len,
        content_type,
        closed,
        range,
    }))
}

fn refusal_head(refusal: Refusal) -> String {
    let (status, extra) = match refusal {
        Refusal::BadRequest => ("400 Bad Request", String::new()),
        Refusal::Forbidden => ("403 Forbidden", String::new()),
        Refusal::NotFound => ("404 Not Found", String::new()),
        Refusal::MethodNotAllowed => ("405 Method Not Allowed", "Allow: GET, HEAD\r\n".into()),
        Refusal::HeaderTooLarge => ("431 Request Header Fields Too Large", String::new()),
        Refusal::Unsatisfiable(len) => (
            "416 Range Not Satisfiable",
            format!("Content-Range: bytes */{len}\r\n"),
        ),
        Refusal::Unavailable => ("503 Service Unavailable", String::new()),
    };
    format!("HTTP/1.1 {status}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n")
}

async fn respond(
    shared: &Shared,
    mut rd: OwnedReadHalf,
    mut wr: OwnedWriteHalf,
    serve: Serve,
    stopped: &watch::Receiver<bool>,
) {
    let closed = &serve.closed;
    let write_timeout = shared.limits.write_timeout;
    let (status, first, body_len) = match serve.range {
        Some((first, last)) => ("206 Partial Content", first, last - first + 1),
        None => ("200 OK", 0, serve.len),
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nX-Content-Type-Options: nosniff\r\nAccept-Ranges: bytes\r\nContent-Length: {body_len}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        serve.content_type
    );
    if let Some((first, last)) = serve.range {
        let _ = write!(
            head,
            "Content-Range: bytes {first}-{last}/{}\r\n",
            serve.len
        );
    }
    head.push_str("\r\n");
    let deadline = Instant::now() + write_timeout;
    if guarded_write(&mut wr, head.as_bytes(), deadline, stopped, Some(closed))
        .await
        .is_err()
    {
        return;
    }
    if serve.method == Method::Get && body_len > 0 {
        let body = body(
            &serve.source,
            first,
            body_len,
            &mut wr,
            write_timeout,
            stopped,
            closed,
        );
        // Opening and reading wait on the source (on a missing piece, for
        // librqbit), so they are raced against everything that ends the
        // response: the route going, the server stopping, and the client
        // leaving. mpv drops its connection on every seek; without this, a
        // request stuck on a piece would keep its stream, and its piece
        // priority, at the old position (S3 finding 5).
        let mut probe = [0u8; 1];
        let finished = tokio::select! {
            finished = body => finished,
            _ = rd.read(&mut probe) => false,
            () = set(stopped.clone()) => false,
            () = set(closed.clone()) => false,
        };
        if !finished {
            return;
        }
    }
    let deadline = Instant::now() + write_timeout;
    let _ = guarded_shutdown(&mut wr, deadline, stopped, Some(closed)).await;
}

/// Streams `len` bytes from `first`. `true` when all of them were written.
async fn body(
    source: &Arc<dyn StreamSource>,
    first: u64,
    len: u64,
    wr: &mut OwnedWriteHalf,
    write_timeout: Duration,
    stopped: &watch::Receiver<bool>,
    closed: &watch::Receiver<bool>,
) -> bool {
    let Ok(mut reader) = source.open(first).await else {
        return false;
    };
    let mut buf = vec![0u8; CHUNK];
    let mut left = len;
    while left > 0 {
        let want = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
        let n = match reader.read(&mut buf[..want]).await {
            // The source ended early or failed: cut the response short, so
            // the client sees less than Content-Length promised.
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        let deadline = Instant::now() + write_timeout;
        if guarded_write(wr, &buf[..n], deadline, stopped, Some(closed))
            .await
            .is_err()
        {
            return false;
        }
        left -= n as u64;
    }
    true
}

/// Why a guarded write did not complete. The connection is dropped either
/// way.
struct Cut;

/// Writes `bytes` before `deadline`, unless the server stops or the route
/// goes first. A client that stops reading fills its socket buffer, and
/// an unbounded write would hold its slot forever (S3 finding 15).
async fn guarded_write(
    wr: &mut OwnedWriteHalf,
    bytes: &[u8],
    deadline: Instant,
    stopped: &watch::Receiver<bool>,
    closed: Option<&watch::Receiver<bool>>,
) -> Result<(), Cut> {
    let closed = async {
        match closed {
            Some(closed) => set(closed.clone()).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        written = tokio::time::timeout_at(deadline, wr.write_all(bytes)) => match written {
            Ok(Ok(())) => Ok(()),
            _ => Err(Cut),
        },
        () = set(stopped.clone()) => Err(Cut),
        () = closed => Err(Cut),
    }
}

/// Sends FIN after the last byte, under the same guards as a write, so the
/// client reads the whole answer before the socket closes.
async fn guarded_shutdown(
    wr: &mut OwnedWriteHalf,
    deadline: Instant,
    stopped: &watch::Receiver<bool>,
    closed: Option<&watch::Receiver<bool>>,
) -> Result<(), Cut> {
    let closed = async {
        match closed {
            Some(closed) => set(closed.clone()).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        done = tokio::time::timeout_at(deadline, wr.shutdown()) => match done {
            Ok(Ok(())) => Ok(()),
            _ => Err(Cut),
        },
        () = set(stopped.clone()) => Err(Cut),
        () = closed => Err(Cut),
    }
}

/// Counts a streaming response for [`ServerStats::active`] while it lives.
struct Active<'a>(Option<&'a AtomicUsize>);

impl<'a> Active<'a> {
    fn new(counter: &'a AtomicUsize, counts: bool) -> Self {
        if counts {
            counter.fetch_add(1, Ordering::Relaxed);
            Self(Some(counter))
        } else {
            Self(None)
        }
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        if let Some(counter) = self.0 {
            counter.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Constant-time comparison, so response timing does not leak the token.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(ct_eq(b"", b""));
    }

    #[test]
    fn route_names() {
        for good in ["video.mkv", "sub-1.ass", "a", "audio_2.mka", "x.MP4"] {
            assert!(RouteName::new(good).is_ok(), "{good}");
        }
        let long = "a".repeat(MAX_NAME + 1);
        for bad in [
            "", ".mkv", "a/b", "a b", "../x", "%2e", "é.mkv", "a?b", "a#b", &long,
        ] {
            assert_eq!(RouteName::new(bad), Err(RouteError::Name), "{bad}");
        }
    }

    #[test]
    fn content_types() {
        let ty = |name| RouteName::new(name).unwrap().content_type();
        assert_eq!(ty("video.mkv"), "video/x-matroska");
        assert_eq!(ty("video.MKV"), "video/x-matroska");
        assert_eq!(ty("video.webm"), "video/webm");
        assert_eq!(ty("video.mp4"), "video/mp4");
        assert_eq!(ty("audio.mka"), "audio/x-matroska");
        assert_eq!(ty("subs.ass"), "text/x-ssa");
        assert_eq!(ty("subs.srt"), "application/x-subrip");
        assert_eq!(ty("font.ttf"), "application/octet-stream");
        assert_eq!(ty("noext"), "application/octet-stream");
    }

    #[test]
    fn refusals_are_complete_heads() {
        for refusal in [
            Refusal::BadRequest,
            Refusal::Forbidden,
            Refusal::NotFound,
            Refusal::MethodNotAllowed,
            Refusal::HeaderTooLarge,
            Refusal::Unsatisfiable(10),
            Refusal::Unavailable,
        ] {
            let head = refusal_head(refusal);
            assert!(head.starts_with("HTTP/1.1 "));
            assert!(head.ends_with("Content-Length: 0\r\nConnection: close\r\n\r\n"));
        }
        assert!(refusal_head(Refusal::Unsatisfiable(10)).contains("Content-Range: bytes */10\r\n"));
        assert!(refusal_head(Refusal::MethodNotAllowed).contains("Allow: GET, HEAD\r\n"));
    }
}
