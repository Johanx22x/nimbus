// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Streams of a torrent's files, read by the player over the loopback
//! stream server ([`crate::stream`]): what [`Engine::stream`] returns and
//! how its bytes reach the server (ADR 0026; spike S3, docs/spikes/s3.md).
//!
//! A [`StreamHandle`] owns one route. The engine side is the same for
//! [`crate::Session`] and the fake, apart from two seams: where a piece
//! is waited for (librqbit's own file stream, or the fake's script), and
//! where the bytes are read from (the torrent's folder, or memory).
//!
//! - **Every byte served is checked.** A read waits until the engine
//!   holds the piece under it, then that piece is read back whole and
//!   its SHA-1 compared with the torrent's before any byte of it goes
//!   out; once checked, a piece stays checked for the handle's life. A
//!   piece that fails cuts the response off: the player sees fewer bytes
//!   than promised, never wrong ones. librqbit only marks a piece it
//!   checked itself, so a failure means the files changed under it
//!   (S3 finding 6 is how that once happened).
//! - **Priority.** librqbit 9.1.0 fetches the pieces in a 32 MiB window
//!   ahead of each of its open file streams, before anything else. Every
//!   range request opens one at its start and moves it along as it is
//!   read, so the window follows the player, and goes when the request
//!   ends. Until the file's first and last [`PREFETCH_SPAN`] bytes are
//!   in, two more streams hold windows there, for the container's header
//!   and index (S3 finding 1). Dropping the handle drops all of them.
//! - **The token.** The URL holds the route's token: [`StreamHandle`]'s
//!   `Debug` never shows it, and [`crate::stream::StreamUrl`] has no
//!   `Display`.
//! - **What a stream may serve.** [`StreamHandle::check_container`] reads
//!   the first, checked bytes and asks [`domain::media::sniff`]; the
//!   player must not see a video URL before it passes (ADR 0026).
//!
//! [`Engine::stream`]: crate::Engine::stream

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use domain::download::InfoHash;
use domain::media::{Container, SNIFF_LEN, sniff};
use sha1::Digest as _;
use tokio::io::{AsyncRead, AsyncReadExt as _, ReadBuf};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::AbortHandle;

use crate::engine::{Cancel, EngineError, Failure};
use crate::metainfo::Metainfo;
use crate::stream::{Opening, Reader, Route, RouteName, Server, StreamSource, StreamUrl};

/// Bytes ahead of the read position that make a stream
/// [`StreamPhase::Ready`] rather than buffering: a few seconds of a
/// 1080p episode.
pub const READY_AHEAD: u64 = 4 * 1024 * 1024;

/// How much of a file's head and of its tail is fetched first, for the
/// container's header and index (Matroska cues, an MP4 `moov` at the end).
pub const PREFETCH_SPAN: u64 = 4 * 1024 * 1024;

/// librqbit 9.1.0's look-ahead window per open file stream; not tunable
/// (`torrent_state/streaming.rs`). A file no longer than it needs no tail
/// prefetch: the head's window covers the tail too.
pub(crate) const ENGINE_WINDOW: u64 = 32 * 1024 * 1024;

/// How much a response reads and checks ahead of what it has sent.
const CHUNK: u64 = 64 * 1024;

/// How much of a piece is read at a time while it is hashed.
const HASH_CHUNK: u64 = 1024 * 1024;

/// How often the prefetch looks whether the head and tail are in.
pub(crate) const PREFETCH_POLL: Duration = Duration::from_millis(200);

/// How often a blocking wait looks at its cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Where a stream is, for the Now playing bar and the Downloads screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamPhase {
    /// The engine does not have the torrent's metadata yet.
    Metadata,
    /// The engine is checking the pieces already on disk.
    Checking,
    /// The torrent is paused: nothing more arrives until it is resumed.
    Paused,
    /// No peer is connected, and the bytes at the read position are
    /// missing.
    Connecting,
    /// Peers are connected; fewer than [`READY_AHEAD`] bytes are in past
    /// the read position.
    Buffering,
    /// At least [`READY_AHEAD`] bytes past the read position are in, or
    /// all of them to the end.
    Ready,
    /// The whole file is in.
    Complete,
    /// The torrent failed.
    Failed(Failure),
    /// The stream was closed, or its torrent removed.
    Closed,
}

/// A stream's state now ([`StreamHandle::status`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamStatus {
    /// Where the stream is.
    pub phase: StreamPhase,
    /// The file's size in bytes.
    pub len: u64,
    /// The file's bytes the engine holds, for the seek bar: sorted,
    /// disjoint ranges, never touching each other.
    pub downloaded: Vec<Range<u64>>,
    /// Where the player read last, in the file.
    pub position: u64,
    /// Bytes the engine holds from [`StreamStatus::position`] on, without
    /// a gap.
    pub ahead: u64,
    /// Peers connected.
    pub peers: u32,
    /// Bytes per second coming in, for the whole torrent.
    pub download_rate: u64,
}

/// One file of a torrent, served on the loopback stream server. Dropping
/// it (or [`StreamHandle::close`]) removes the route: later requests get
/// 404, responses in flight are cut off, and the file loses its priority.
///
/// Its URL holds the route's token: it never appears in `Debug`, and goes
/// only to the player ([`StreamUrl::for_player`]).
pub struct StreamHandle {
    torrent: InfoHash,
    file: usize,
    len: u64,
    url: StreamUrl,
    addr: SocketAddr,
    slot: Arc<RouteSlot>,
    feed: Arc<Feed>,
    runtime: Handle,
    prefetch: Option<AbortHandle>,
}

impl StreamHandle {
    /// The URL to hand to the player, over IPC only.
    #[must_use]
    pub fn url(&self) -> &StreamUrl {
        &self.url
    }

    /// The stream server's address, always on 127.0.0.1: the only port
    /// the player should accept stream URLs for.
    #[must_use]
    pub fn server_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The torrent streamed.
    #[must_use]
    pub fn torrent(&self) -> InfoHash {
        self.torrent
    }

    /// The file's index in the torrent.
    #[must_use]
    pub fn file(&self) -> usize {
        self.file
    }

    /// The file's size in bytes.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether the route is still there: not closed by [`Engine::remove`]
    /// or the engine's shutdown.
    ///
    /// [`Engine::remove`]: crate::Engine::remove
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.slot.is_open()
    }

    /// The stream's state now. Blocks briefly on the engine: call it off
    /// the UI thread, as every engine call.
    #[must_use]
    pub fn status(&self) -> StreamStatus {
        let view = if self.is_open() {
            self.feed.backend.view()
        } else {
            View::gone()
        };
        status(
            &self.feed.layout,
            &view,
            self.feed.position.load(Ordering::Relaxed),
        )
    }

    /// Waits for the file's first bytes, checked against their piece
    /// hash, and tells which container they start: what must pass before
    /// the player gets a video URL (ADR 0026; S3 finding 15). Blocks: off
    /// the UI thread, and never on the engine's own runtime.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotPlayable`]; [`EngineError::StreamTimeout`] after
    /// `timeout`; [`EngineError::Cancelled`]; [`EngineError::StreamClosed`];
    /// [`EngineError::Mismatch`] when the piece fails its hash;
    /// [`EngineError::Io`] when it cannot be read; [`EngineError::Stopped`].
    pub fn check_container(
        &self,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<Container, EngineError> {
        let want = usize::try_from(self.len).map_or(SNIFF_LEN, |len| len.min(SNIFF_LEN));
        if want == 0 {
            return Err(EngineError::NotPlayable);
        }
        if !self.is_open() {
            return Err(EngineError::StreamClosed);
        }
        let feed = self.feed.clone();
        let read = async move {
            let mut reader = feed.reader(0);
            let mut head = vec![0u8; want];
            reader.read_exact(&mut head).await?;
            Ok::<_, io::Error>(head)
        };
        let deadline = Instant::now() + timeout;
        let head = wait_on(&self.runtime, read, |abort| {
            if cancel.is_cancelled() {
                abort.abort();
                return Some(EngineError::Cancelled);
            }
            if !self.is_open() {
                abort.abort();
                return Some(EngineError::StreamClosed);
            }
            if Instant::now() >= deadline {
                abort.abort();
                return Some(EngineError::StreamTimeout);
            }
            None
        })?
        .map_err(|e| read_error(&e))?;
        sniff(&head).ok_or(EngineError::NotPlayable)
    }

    /// Removes the route; the same as dropping the handle.
    pub fn close(self) {}
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        if let Some(prefetch) = self.prefetch.take() {
            prefetch.abort();
        }
        self.slot.close();
    }
}

impl fmt::Debug for StreamHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamHandle")
            .field("torrent", &self.torrent)
            .field("file", &self.file)
            .field("len", &self.len)
            .field("open", &self.is_open())
            .finish_non_exhaustive()
    }
}

/// A read error, as an engine error: a piece that failed its hash is a
/// mismatch with the torrent.
fn read_error(e: &io::Error) -> EngineError {
    match e.kind() {
        io::ErrorKind::InvalidData => EngineError::Mismatch("piece hash"),
        kind => EngineError::Io("read the stream", kind),
    }
}

/// Runs `fut` on `runtime` and waits for it from this thread, asking
/// `stop` every [`CANCEL_POLL`] whether to give up (it aborts the task
/// itself through the handle it is given).
pub(crate) fn wait_on<T, F>(
    runtime: &Handle,
    fut: F,
    mut stop: impl FnMut(&AbortHandle) -> Option<EngineError>,
) -> Result<T, EngineError>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let task = runtime.spawn(fut);
    let abort = task.abort_handle();
    runtime.spawn(async move {
        let _ = tx.send(task.await);
    });
    loop {
        match rx.recv_timeout(CANCEL_POLL) {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(e)) if e.is_panic() => return Err(EngineError::Panicked),
            Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(EngineError::Stopped);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(e) = stop(&abort) {
                    return Err(e);
                }
            }
        }
    }
}

/// The route a handle owns, which the engine can also close (a removed
/// torrent, a shutdown).
pub(crate) struct RouteSlot(Mutex<Option<Route>>);

impl RouteSlot {
    fn lock(&self) -> MutexGuard<'_, Option<Route>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_open(&self) -> bool {
        self.lock().is_some()
    }

    fn close(&self) {
        // Dropped outside the lock: removing a route takes the server's.
        let route = self.lock().take();
        drop(route);
    }
}

/// An engine's streams: the loopback server, started at the first stream,
/// the open routes by torrent, and a signal per torrent for the moments
/// its librqbit handle is replaced (a move, a restart), so that a read
/// waiting on the old one looks again.
pub(crate) struct Streams {
    server: Mutex<Option<Server>>,
    stopped: AtomicBool,
    routes: Mutex<HashMap<InfoHash, Vec<Weak<RouteSlot>>>>,
    cuts: Mutex<HashMap<InfoHash, watch::Sender<u64>>>,
    /// One stream at a time gets the head and tail prefetch: each holds
    /// two of librqbit's blocking permits.
    prefetch: Arc<Semaphore>,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            server: Mutex::new(None),
            stopped: AtomicBool::new(false),
            routes: Mutex::new(HashMap::new()),
            cuts: Mutex::new(HashMap::new()),
            prefetch: Arc::new(Semaphore::new(1)),
        }
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Streams {
    /// Opens a route for `file` of `torrent`, served from `backend`.
    pub(crate) fn open(
        &self,
        runtime: &Handle,
        torrent: InfoHash,
        file: usize,
        layout: Layout,
        backend: Arc<dyn Backend>,
    ) -> Result<StreamHandle, EngineError> {
        let name = route_name(&layout.name)?;
        let len = layout.len;
        let pieces = layout.pieces();
        let feed = Arc::new(Feed {
            layout,
            bytes: backend.bytes(),
            backend,
            checked: Mutex::new(vec![false; pieces]),
            position: AtomicU64::new(0),
        });
        let (route, addr) = {
            let mut server = locked(&self.server);
            if self.stopped.load(Ordering::SeqCst) {
                return Err(EngineError::Stopped);
            }
            if server.is_none() {
                *server = Some(
                    Server::start(runtime)
                        .map_err(|e| EngineError::Io("start the stream server", e.kind()))?,
                );
            }
            let server = server.as_ref().ok_or(EngineError::Stopped)?;
            let source: Arc<dyn StreamSource> = Arc::new(Source(feed.clone()));
            (
                server.add(source, name).map_err(EngineError::Route)?,
                server.addr(),
            )
        };
        let url = route.url().clone();
        let slot = Arc::new(RouteSlot(Mutex::new(Some(route))));
        {
            let mut routes = locked(&self.routes);
            let open = routes.entry(torrent).or_default();
            open.retain(|w| w.strong_count() > 0);
            open.push(Arc::downgrade(&slot));
        }
        let prefetch = feed.backend.prefetch(self.prefetch.clone()).map(|fut| {
            let task = runtime.spawn(fut);
            task.abort_handle()
        });
        Ok(StreamHandle {
            torrent,
            file,
            len,
            url,
            addr,
            slot,
            feed,
            runtime: runtime.clone(),
            prefetch,
        })
    }

    /// Closes every route of `torrent`.
    pub(crate) fn close(&self, torrent: InfoHash) {
        let open = locked(&self.routes).remove(&torrent).unwrap_or_default();
        for slot in open.iter().filter_map(Weak::upgrade) {
            slot.close();
        }
        self.cut(torrent);
    }

    /// Tells `torrent`'s readers that its librqbit handle was replaced.
    pub(crate) fn cut(&self, torrent: InfoHash) {
        if let Some(cut) = locked(&self.cuts).get(&torrent) {
            cut.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// [`Streams::cut`] for every torrent.
    pub(crate) fn cut_all(&self) {
        for cut in locked(&self.cuts).values() {
            cut.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// The signal [`Streams::cut`] sends for `torrent`.
    pub(crate) fn cuts(&self, torrent: InfoHash) -> watch::Receiver<u64> {
        locked(&self.cuts)
            .entry(torrent)
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }

    /// Closes every route and the server, for good.
    pub(crate) fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let all: Vec<_> = locked(&self.routes).drain().collect();
        for slot in all.iter().flat_map(|(_, v)| v).filter_map(Weak::upgrade) {
            slot.close();
        }
        let server = locked(&self.server).take();
        drop(server);
        // Readers still waiting see their signal's sender go.
        locked(&self.cuts).clear();
    }
}

/// The route's name: ours, never the torrent's, with only the extension
/// kept when it is one the server knows.
fn route_name(file_name: &str) -> Result<RouteName, EngineError> {
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    let name = match ext.as_deref() {
        Some(ext @ ("mkv" | "mka" | "webm" | "mp4" | "ass" | "ssa" | "srt")) => {
            format!("stream.{ext}")
        }
        _ => "stream".to_owned(),
    };
    RouteName::new(&name).map_err(EngineError::Route)
}

/// One file of a torrent, as stored: where its bytes and pieces are.
#[derive(Debug, Clone)]
pub(crate) struct Layout {
    piece_length: u64,
    /// The file's first byte, in the whole torrent.
    offset: u64,
    /// The file's length.
    pub(crate) len: u64,
    /// The file's last path component, for its extension only.
    name: String,
    /// The SHA-1 of every piece the file touches, from its first.
    hashes: Vec<[u8; 20]>,
    /// Every file of the torrent, padding included, for reading whole
    /// pieces.
    files: Vec<Span>,
}

/// One file's place in the torrent.
#[derive(Debug, Clone)]
pub(crate) struct Span {
    offset: u64,
    len: u64,
    pad: bool,
    /// Its path inside the torrent's folder, from checked components.
    path: PathBuf,
}

impl Layout {
    /// The layout of `file`, a file that is not padding. `None` for a
    /// v2-only torrent, or a file that is not there.
    pub(crate) fn new(metainfo: &Metainfo, file: usize) -> Option<Self> {
        let info = crate::bencode::decode(metainfo.info_bytes()).ok()?;
        let all = info.as_dict()?.get("pieces")?.as_bytes()?;
        let mut files = Vec::with_capacity(metainfo.files.len());
        let mut offset = 0u64;
        for f in &metainfo.files {
            files.push(Span {
                offset,
                len: f.length,
                pad: f.pad,
                path: f.path.iter().collect(),
            });
            offset = offset.checked_add(f.length)?;
        }
        let this = metainfo.files.get(file).filter(|f| !f.pad)?;
        let span = files.get(file)?;
        let piece_length = metainfo.piece_length;
        let mut layout = Self {
            piece_length,
            offset: span.offset,
            len: this.length,
            name: this.path.last()?.clone(),
            hashes: Vec::new(),
            files,
        };
        let first = usize::try_from(layout.offset / piece_length).ok()?;
        for rel in 0..layout.pieces() {
            let at = first.checked_add(rel)?.checked_mul(20)?;
            layout.hashes.push(all.get(at..at + 20)?.try_into().ok()?);
        }
        Some(layout)
    }

    /// The torrent's piece holding the file's first byte.
    pub(crate) fn first_piece(&self) -> u64 {
        self.offset / self.piece_length
    }

    /// How many pieces the file touches.
    pub(crate) fn pieces(&self) -> usize {
        if self.len == 0 {
            return 0;
        }
        let last = (self.offset + self.len - 1) / self.piece_length;
        usize::try_from(last - self.first_piece() + 1).unwrap_or(usize::MAX)
    }

    /// The piece (counted from the file's first) holding file byte `pos`.
    pub(crate) fn piece_at(&self, pos: u64) -> usize {
        let abs = (self.offset + pos) / self.piece_length;
        usize::try_from(abs - self.first_piece()).unwrap_or(usize::MAX)
    }

    /// Piece `rel`'s bytes in the whole torrent.
    fn piece_bounds(&self, rel: usize) -> Range<u64> {
        let total = self.files.last().map_or(0, |f| f.offset + f.len);
        let start = (self.first_piece() + rel as u64) * self.piece_length;
        start..(start + self.piece_length).min(total)
    }

    /// Piece `rel`'s part of the file, in file bytes.
    pub(crate) fn file_bounds(&self, rel: usize) -> Range<u64> {
        let piece = self.piece_bounds(rel);
        let start = piece.start.max(self.offset) - self.offset;
        let end = piece.end.min(self.offset + self.len) - self.offset;
        start..end
    }
}

/// Where the bytes of a torrent are read from.
pub(crate) trait Bytes: Send + Sync + 'static {
    /// Fills `buf` with the torrent's bytes from byte `at` of the whole
    /// torrent. Blocks.
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// The bytes of a torrent in its folder on disk, padding as zeros. The
/// folder moves with the torrent ([`crate::Engine::move_to`]), so it is
/// shared with whoever learns where it went.
pub(crate) struct DiskBytes {
    pub(crate) folder: Arc<Mutex<PathBuf>>,
    pub(crate) files: Vec<Span>,
}

impl DiskBytes {
    pub(crate) fn new(folder: Arc<Mutex<PathBuf>>, layout: &Layout) -> Self {
        Self {
            folder,
            files: layout.files.clone(),
        }
    }
}

impl Bytes for DiskBytes {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let folder = locked(&self.folder).clone();
        let mut at = at;
        let mut buf = buf;
        for span in &self.files {
            if buf.is_empty() {
                break;
            }
            if at >= span.offset + span.len {
                continue;
            }
            let within = at - span.offset;
            let n =
                usize::try_from(span.len - within).map_or(buf.len(), |left| left.min(buf.len()));
            let (head, rest) = buf.split_at_mut(n);
            if span.pad {
                head.fill(0);
            } else {
                read_exact_at(&open_no_follow(&folder.join(&span.path))?, head, within)?;
            }
            buf = rest;
            at += n as u64;
        }
        if buf.is_empty() {
            Ok(())
        } else {
            Err(io::ErrorKind::UnexpectedEof.into())
        }
    }
}

/// Fills `buf` from `file` at byte `at`.
#[cfg(unix)]
fn read_exact_at(file: &std::fs::File, buf: &mut [u8], at: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt as _;
    file.read_exact_at(buf, at)
}

/// Fills `buf` from `file` at byte `at`: `seek_read` until it is full,
/// as `read_exact_at` does on Unix. It moves the file's cursor, which
/// nothing else uses: each read opens the file anew.
#[cfg(not(unix))]
fn read_exact_at(file: &std::fs::File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt as _;
    while !buf.is_empty() {
        match file.seek_read(buf, at) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Opens a file for reading, refusing a symbolic link in its place
/// (`O_NOFOLLOW`; on Windows a link or a junction,
/// [`platform::fs::open_no_follow`]).
fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
    platform::fs::open_no_follow(path)
}

/// A wait for the engine to hold a piece.
pub(crate) type Ready<'a> = Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>;

/// The engine's side of one response: waits for pieces, and holds the
/// file's priority at the read position while it lives.
pub(crate) trait Cursor: Send + 'static {
    /// Resolves once the engine holds the piece under file byte `pos`,
    /// and moves the priority window there.
    fn ready(&mut self, pos: u64) -> Ready<'_>;
}

/// What a stream asks of the engine it belongs to.
pub(crate) trait Backend: Send + Sync + 'static {
    /// A cursor for a new response.
    fn cursor(&self) -> Box<dyn Cursor>;

    /// Where the torrent's bytes are read from.
    fn bytes(&self) -> Arc<dyn Bytes>;

    /// The torrent as the engine sees it now. Blocks briefly.
    fn view(&self) -> View;

    /// The head and tail prefetch, for one stream at a time, while it
    /// holds a permit of `permits`.
    fn prefetch(&self, permits: Arc<Semaphore>)
    -> Option<Pin<Box<dyn Future<Output = ()> + Send>>>;
}

/// What the engine says of a streamed torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ViewState {
    /// Removed, or the engine stopped.
    Gone,
    Metadata,
    Checking,
    Paused,
    /// Downloading or seeding.
    Live,
    /// Done seeding: every selected file is in.
    Finished,
    Failed(Failure),
}

/// A streamed torrent, as the engine sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) state: ViewState,
    /// For each piece the file touches, from its first, whether the
    /// engine holds it.
    pub(crate) have: Vec<bool>,
    pub(crate) peers: u32,
    pub(crate) download_rate: u64,
}

impl View {
    pub(crate) fn gone() -> Self {
        Self {
            state: ViewState::Gone,
            have: Vec::new(),
            peers: 0,
            download_rate: 0,
        }
    }
}

/// A stream's status from the engine's view and the last read position.
pub(crate) fn status(layout: &Layout, view: &View, position: u64) -> StreamStatus {
    let pieces = layout.pieces();
    let finished = view.state == ViewState::Finished;
    let have: Vec<bool> = if finished {
        vec![true; pieces]
    } else {
        (0..pieces)
            .map(|i| view.have.get(i).copied().unwrap_or(false))
            .collect()
    };
    let downloaded = ranges(layout, &have);
    let complete = have.iter().all(|&h| h);
    let ahead = ahead(layout, &have, position);
    let remaining = layout.len.saturating_sub(position);
    let phase = match &view.state {
        ViewState::Gone => StreamPhase::Closed,
        ViewState::Failed(f) => StreamPhase::Failed(f.clone()),
        ViewState::Metadata => StreamPhase::Metadata,
        ViewState::Checking => StreamPhase::Checking,
        _ if complete => StreamPhase::Complete,
        ViewState::Paused => StreamPhase::Paused,
        _ if ahead >= READY_AHEAD.min(remaining) => StreamPhase::Ready,
        _ if view.peers == 0 => StreamPhase::Connecting,
        _ => StreamPhase::Buffering,
    };
    StreamStatus {
        phase,
        len: layout.len,
        downloaded,
        position,
        ahead,
        peers: view.peers,
        download_rate: view.download_rate,
    }
}

/// The file's bytes under the pieces in `have`, merged.
fn ranges(layout: &Layout, have: &[bool]) -> Vec<Range<u64>> {
    let mut out: Vec<Range<u64>> = Vec::new();
    for (rel, _) in have.iter().enumerate().filter(|(_, h)| **h) {
        let bytes = layout.file_bounds(rel);
        match out.last_mut() {
            Some(last) if last.end == bytes.start => last.end = bytes.end,
            _ => out.push(bytes),
        }
    }
    out
}

/// The bytes held from `pos` on without a gap.
fn ahead(layout: &Layout, have: &[bool], pos: u64) -> u64 {
    if pos >= layout.len {
        return 0;
    }
    let mut rel = layout.piece_at(pos);
    while have.get(rel).copied().unwrap_or(false) {
        rel += 1;
    }
    let end = if rel >= layout.pieces() {
        layout.len
    } else {
        layout.file_bounds(rel).start
    };
    end.saturating_sub(pos)
}

/// What a route serves from: the stream's layout, its engine, and the
/// pieces checked so far.
pub(crate) struct Feed {
    layout: Layout,
    backend: Arc<dyn Backend>,
    bytes: Arc<dyn Bytes>,
    /// For each piece the file touches, whether it passed its hash.
    checked: Mutex<Vec<bool>>,
    /// Where the player read last.
    position: AtomicU64,
}

impl Feed {
    /// A reader from file byte `start`, fed by a task on the current
    /// runtime that lives as long as the reader.
    fn reader(self: &Arc<Self>, start: u64) -> FeedReader {
        let (tx, rx) = mpsc::channel(1);
        self.position.store(start, Ordering::Relaxed);
        let cursor = self.backend.cursor();
        let task = tokio::spawn(produce(self.clone(), cursor, start, tx));
        FeedReader {
            rx,
            chunk: Vec::new(),
            at: 0,
            task: task.abort_handle(),
        }
    }

    fn is_checked(&self, rel: usize) -> bool {
        locked(&self.checked).get(rel).copied().unwrap_or(false)
    }

    fn mark_checked(&self, rel: usize) {
        if let Some(c) = locked(&self.checked).get_mut(rel) {
            *c = true;
        }
    }
}

/// The server's view of a feed.
struct Source(Arc<Feed>);

impl StreamSource for Source {
    fn len(&self) -> u64 {
        self.0.layout.len
    }

    fn open(&self, start: u64) -> Opening {
        let feed = self.0.clone();
        Box::pin(async move { Ok(Box::pin(feed.reader(start)) as Reader) })
    }
}

/// Reads, checks and sends a response's bytes, one chunk ahead of what
/// the server sent. Ends at the end of the file, at the first error, or
/// when the reader goes (it aborts this task).
async fn produce(
    feed: Arc<Feed>,
    mut cursor: Box<dyn Cursor>,
    start: u64,
    tx: mpsc::Sender<io::Result<Vec<u8>>>,
) {
    let mut pos = start;
    while pos < feed.layout.len {
        let chunk = next_chunk(&feed, cursor.as_mut(), pos).await;
        let n = chunk.as_ref().map_or(0, |c| c.len() as u64);
        let failed = chunk.is_err();
        if tx.send(chunk).await.is_err() || failed {
            return;
        }
        pos += n;
        feed.position.store(pos, Ordering::Relaxed);
    }
}

/// The checked bytes from file byte `pos` to the end of its piece, at
/// most [`CHUNK`].
async fn next_chunk(feed: &Arc<Feed>, cursor: &mut dyn Cursor, pos: u64) -> io::Result<Vec<u8>> {
    cursor.ready(pos).await?;
    let layout = &feed.layout;
    let rel = layout.piece_at(pos);
    if !feed.is_checked(rel) {
        let check = feed.clone();
        let ok = tokio::task::spawn_blocking(move || verify(&check.layout, &*check.bytes, rel))
            .await
            .map_err(io::Error::other)??;
        if !ok {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a piece failed its hash check",
            ));
        }
        feed.mark_checked(rel);
    }
    let end = layout.file_bounds(rel).end.min(pos + CHUNK);
    let read = feed.clone();
    tokio::task::spawn_blocking(move || {
        let len = usize::try_from(end - pos).map_err(io::Error::other)?;
        let mut buf = vec![0u8; len];
        read.bytes.read_at(read.layout.offset + pos, &mut buf)?;
        Ok(buf)
    })
    .await
    .map_err(io::Error::other)?
}

/// Whether piece `rel`, read back whole, has the torrent's hash.
pub(crate) fn verify(layout: &Layout, bytes: &dyn Bytes, rel: usize) -> io::Result<bool> {
    let Some(expected) = layout.hashes.get(rel) else {
        return Ok(false);
    };
    let piece = layout.piece_bounds(rel);
    let mut hasher = sha1::Sha1::new();
    let size = (piece.end - piece.start).min(HASH_CHUNK);
    let mut buf = vec![0u8; usize::try_from(size).map_err(io::Error::other)?];
    let mut at = piece.start;
    while at < piece.end {
        let n = usize::try_from((piece.end - at).min(size)).map_err(io::Error::other)?;
        bytes.read_at(at, &mut buf[..n])?;
        hasher.update(&buf[..n]);
        at += n as u64;
    }
    Ok(hasher.finalize().as_slice() == expected)
}

/// The reader a response gets: chunks from its [`produce`] task.
struct FeedReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    chunk: Vec<u8>,
    at: usize,
    task: AbortHandle,
}

impl AsyncRead for FeedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.at == this.chunk.len() {
            match this.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                // The end of the file.
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(e)),
                Poll::Ready(Some(Ok(chunk))) => {
                    this.chunk = chunk;
                    this.at = 0;
                }
            }
        }
        let n = buf.remaining().min(this.chunk.len() - this.at);
        buf.put_slice(&this.chunk[this.at..this.at + n]);
        this.at += n;
        Poll::Ready(Ok(()))
    }
}

impl Drop for FeedReader {
    fn drop(&mut self) {
        // The task and its cursor go now, not when its next wait ends:
        // a cursor holds librqbit's priority and one of its permits.
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two files, the second starting inside the first's last piece.
    fn layout(piece: u64, first_len: u64, second_len: u64, file: usize) -> Layout {
        let files = vec![
            Span {
                offset: 0,
                len: first_len,
                pad: false,
                path: "a.ass".into(),
            },
            Span {
                offset: first_len,
                len: second_len,
                pad: false,
                path: "b.mkv".into(),
            },
        ];
        let span = files[file].clone();
        let mut layout = Layout {
            piece_length: piece,
            offset: span.offset,
            len: span.len,
            name: "b.mkv".to_owned(),
            hashes: Vec::new(),
            files,
        };
        layout.hashes = vec![[0; 20]; layout.pieces()];
        layout
    }

    #[test]
    fn piece_math_across_files() {
        let l = layout(16, 10, 40, 1);
        // Bytes 10..50 of the torrent: pieces 0 (10..16), 1, 2, 3 (48..50).
        assert_eq!(l.first_piece(), 0);
        assert_eq!(l.pieces(), 4);
        assert_eq!(l.piece_at(0), 0);
        assert_eq!(l.piece_at(5), 0);
        assert_eq!(l.piece_at(6), 1);
        assert_eq!(l.piece_at(39), 3);
        assert_eq!(l.file_bounds(0), 0..6);
        assert_eq!(l.file_bounds(1), 6..22);
        assert_eq!(l.file_bounds(3), 38..40);
        assert_eq!(l.piece_bounds(0), 0..16);
        assert_eq!(l.piece_bounds(3), 48..50);
        let first = layout(16, 10, 40, 0);
        assert_eq!(first.pieces(), 1);
        assert_eq!(first.file_bounds(0), 0..10);
        let empty = layout(16, 0, 40, 0);
        assert_eq!(empty.pieces(), 0);
        let aligned = layout(16, 32, 16, 1);
        assert_eq!(aligned.first_piece(), 2);
        assert_eq!(aligned.pieces(), 1);
        assert_eq!(aligned.piece_at(15), 0);
        assert_eq!(aligned.file_bounds(0), 0..16);
    }

    #[test]
    fn ranges_merge_and_ahead_stops_at_a_gap() {
        let l = layout(16, 10, 40, 1);
        assert_eq!(ranges(&l, &[true, true, false, true]), vec![0..22, 38..40]);
        assert_eq!(ranges(&l, &[false; 4]), Vec::<Range<u64>>::new());
        assert_eq!(ranges(&l, &[true; 4]), vec![0..40]);
        assert_eq!(ahead(&l, &[true, true, false, true], 0), 22);
        assert_eq!(ahead(&l, &[true, true, false, true], 7), 15);
        assert_eq!(ahead(&l, &[true, true, false, true], 22), 0);
        assert_eq!(ahead(&l, &[true, true, false, true], 39), 1);
        assert_eq!(ahead(&l, &[true; 4], 0), 40);
        assert_eq!(ahead(&l, &[true; 4], 40), 0);
        assert_eq!(ahead(&l, &[false, true, true, true], 0), 0);
    }

    fn view(state: ViewState, have: Vec<bool>, peers: u32) -> View {
        View {
            state,
            have,
            peers,
            download_rate: 7,
        }
    }

    #[test]
    fn phases() {
        // A big file: READY_AHEAD counts.
        let mib = 1024 * 1024;
        let l = layout(mib, mib, 16 * mib, 1);
        let pieces = l.pieces();
        let mut some = vec![false; pieces];
        let phase = |v: View, pos| status(&l, &v, pos).phase;
        assert_eq!(phase(View::gone(), 0), StreamPhase::Closed);
        assert_eq!(
            phase(
                view(ViewState::Failed(Failure::BadState), some.clone(), 3),
                0
            ),
            StreamPhase::Failed(Failure::BadState)
        );
        assert_eq!(
            phase(view(ViewState::Metadata, some.clone(), 3), 0),
            StreamPhase::Metadata
        );
        assert_eq!(
            phase(view(ViewState::Checking, some.clone(), 3), 0),
            StreamPhase::Checking
        );
        assert_eq!(
            phase(view(ViewState::Paused, some.clone(), 3), 0),
            StreamPhase::Paused
        );
        assert_eq!(
            phase(view(ViewState::Live, some.clone(), 0), 0),
            StreamPhase::Connecting
        );
        assert_eq!(
            phase(view(ViewState::Live, some.clone(), 2), 0),
            StreamPhase::Buffering
        );
        // 4 pieces of 1 MiB ahead: exactly READY_AHEAD.
        for h in some.iter_mut().take(4) {
            *h = true;
        }
        assert_eq!(
            phase(view(ViewState::Live, some.clone(), 0), 0),
            StreamPhase::Ready
        );
        // One byte short of it.
        assert_eq!(
            phase(view(ViewState::Live, some.clone(), 2), 1),
            StreamPhase::Buffering
        );
        // Near the end, what is left is enough.
        let mut tail = vec![false; pieces];
        tail[pieces - 1] = true;
        assert_eq!(
            phase(view(ViewState::Live, tail.clone(), 1), l.len - 10),
            StreamPhase::Ready
        );
        assert_eq!(
            phase(view(ViewState::Live, vec![true; pieces], 0), 0),
            StreamPhase::Complete
        );
        assert_eq!(
            phase(view(ViewState::Paused, vec![true; pieces], 0), 0),
            StreamPhase::Complete
        );
        // Done seeding: complete whatever the view lists.
        let done = status(&l, &view(ViewState::Finished, Vec::new(), 0), 0);
        assert_eq!(done.phase, StreamPhase::Complete);
        assert_eq!(done.downloaded, vec![0..l.len]);
        assert_eq!(done.ahead, l.len);
        let s = status(&l, &view(ViewState::Live, some, 2), mib);
        assert_eq!(s.len, l.len);
        assert_eq!(s.position, mib);
        assert_eq!(s.ahead, 3 * mib);
        assert_eq!(s.peers, 2);
        assert_eq!(s.download_rate, 7);
        assert_eq!(s.downloaded, vec![0..4 * mib]);
    }

    #[test]
    fn route_names_are_ours() {
        let n = |name: &str| route_name(name).unwrap().as_str().to_owned();
        assert_eq!(n("Example Anime 01.MKV"), "stream.mkv");
        assert_eq!(n("subs.ass"), "stream.ass");
        assert_eq!(n("x.mp4"), "stream.mp4");
        assert_eq!(n("x.webm"), "stream.webm");
        assert_eq!(n("x.srt"), "stream.srt");
        assert_eq!(n("x.ssa"), "stream.ssa");
        assert_eq!(n("x.mka"), "stream.mka");
        assert_eq!(n("font.ttf"), "stream");
        assert_eq!(n("../../evil.mkv/x"), "stream");
        assert_eq!(n("no extension"), "stream");
    }

    #[test]
    fn disk_bytes_span_files_and_padding() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("a.bin"), b"abcde").unwrap();
        std::fs::create_dir(temp.path().join("d")).unwrap();
        std::fs::write(temp.path().join("d").join("b.bin"), b"XYZ").unwrap();
        let bytes = DiskBytes {
            folder: Arc::new(Mutex::new(temp.path().to_owned())),
            files: vec![
                Span {
                    offset: 0,
                    len: 5,
                    pad: false,
                    path: "a.bin".into(),
                },
                Span {
                    offset: 5,
                    len: 0,
                    pad: false,
                    path: "empty.bin".into(),
                },
                Span {
                    offset: 5,
                    len: 2,
                    pad: true,
                    path: ".pad/2".into(),
                },
                Span {
                    offset: 7,
                    len: 3,
                    pad: false,
                    path: ["d", "b.bin"].iter().collect(),
                },
            ],
        };
        let mut buf = [9u8; 10];
        bytes.read_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"abcde\0\0XYZ");
        let mut buf = [9u8; 4];
        bytes.read_at(3, &mut buf).unwrap();
        assert_eq!(&buf, b"de\0\0");
        let mut buf = [9u8; 2];
        bytes.read_at(8, &mut buf).unwrap();
        assert_eq!(&buf, b"YZ");
        let mut buf = [9u8; 3];
        assert_eq!(
            bytes.read_at(8, &mut buf).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        // A link in a file's place is not followed.
        std::fs::remove_file(temp.path().join("a.bin")).unwrap();
        std::fs::write(temp.path().join("elsewhere"), b"abcde").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path().join("elsewhere"), temp.path().join("a.bin"))
            .unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(
            temp.path().join("elsewhere"),
            temp.path().join("a.bin"),
        )
        .unwrap();
        let mut buf = [0u8; 2];
        let refused = bytes.read_at(0, &mut buf).unwrap_err();
        assert!(platform::fs::is_link_refused(&refused), "{refused:?}");
    }

    struct Memory(Vec<u8>);

    impl Bytes for Memory {
        fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
            let at = usize::try_from(at).unwrap();
            let src = self
                .0
                .get(at..at + buf.len())
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            buf.copy_from_slice(src);
            Ok(())
        }
    }

    #[test]
    fn verify_hashes_the_whole_piece() {
        let data: Vec<u8> = (0..50u8).collect();
        let mut l = layout(16, 10, 40, 1);
        l.hashes = data
            .chunks(16)
            .map(|c| sha1::Sha1::digest(c).into())
            .collect();
        let good = Memory(data.clone());
        for rel in 0..4 {
            assert!(verify(&l, &good, rel).unwrap(), "{rel}");
        }
        // A byte of the first file, inside the stream's first piece.
        let mut bad = data.clone();
        bad[3] ^= 1;
        let bad = Memory(bad);
        assert!(!verify(&l, &bad, 0).unwrap());
        assert!(verify(&l, &bad, 1).unwrap());
        // The last piece's last byte.
        let mut end = data;
        end[49] ^= 1;
        assert!(!verify(&l, &Memory(end), 3).unwrap());
        assert!(!verify(&l, &good, 4).unwrap());
    }

    /// A backend over memory whose cursor records where it was asked to
    /// wait, holds `ready` pieces and never resolves on the others.
    struct Recording {
        bytes: Arc<Memory>,
        ready: usize,
        asked: Arc<Mutex<Vec<u64>>>,
        dropped: Arc<AtomicBool>,
        layout: Layout,
    }

    struct RecordingCursor {
        ready: usize,
        asked: Arc<Mutex<Vec<u64>>>,
        dropped: Arc<AtomicBool>,
        layout: Layout,
    }

    impl Drop for RecordingCursor {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    impl Cursor for RecordingCursor {
        fn ready(&mut self, pos: u64) -> Ready<'_> {
            locked(&self.asked).push(pos);
            let held = self.layout.piece_at(pos) < self.ready;
            Box::pin(async move {
                if !held {
                    std::future::pending::<()>().await;
                }
                Ok(())
            })
        }
    }

    impl Backend for Recording {
        fn cursor(&self) -> Box<dyn Cursor> {
            Box::new(RecordingCursor {
                ready: self.ready,
                asked: self.asked.clone(),
                dropped: self.dropped.clone(),
                layout: self.layout.clone(),
            })
        }
        fn bytes(&self) -> Arc<dyn Bytes> {
            self.bytes.clone()
        }
        fn view(&self) -> View {
            View::gone()
        }
        fn prefetch(&self, _: Arc<Semaphore>) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    fn recording_feed(
        data: Vec<u8>,
        ready: usize,
    ) -> (Arc<Feed>, Arc<Mutex<Vec<u64>>>, Arc<AtomicBool>) {
        let mut l = layout(16, 10, 40, 1);
        l.hashes = data
            .chunks(16)
            .map(|c| sha1::Sha1::digest(c).into())
            .collect();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let dropped = Arc::new(AtomicBool::new(false));
        let backend = Arc::new(Recording {
            bytes: Arc::new(Memory(data)),
            ready,
            asked: asked.clone(),
            dropped: dropped.clone(),
            layout: l.clone(),
        });
        let pieces = l.pieces();
        let feed = Arc::new(Feed {
            bytes: backend.bytes(),
            backend,
            checked: Mutex::new(vec![false; pieces]),
            position: AtomicU64::new(0),
            layout: l,
        });
        (feed, asked, dropped)
    }

    #[tokio::test]
    async fn a_reader_reads_to_the_end_and_no_further() {
        let data: Vec<u8> = (0..50u8).collect();
        let (feed, asked, _) = recording_feed(data.clone(), 4);
        let mut out = Vec::new();
        let mut reader = feed.reader(3);
        reader.read_to_end(&mut out).await.unwrap();
        assert_eq!(out, data[13..]);
        // One wait per piece, never at the end of the file.
        assert_eq!(*locked(&asked), vec![3, 6, 22, 38]);
        assert_eq!(feed.position.load(Ordering::Relaxed), 40);
        // Small reads get every byte too.
        let mut reader = feed.reader(0);
        let mut small = [0u8; 3];
        let mut all = Vec::new();
        loop {
            let n = reader.read(&mut small).await.unwrap();
            if n == 0 {
                break;
            }
            all.extend_from_slice(&small[..n]);
        }
        assert_eq!(all, data[10..]);
    }

    #[tokio::test]
    async fn a_reader_stops_at_a_bad_piece() {
        let mut data: Vec<u8> = (0..50u8).collect();
        let (feed, asked, _) = recording_feed(data.clone(), 4);
        data[20] ^= 1;
        let bad = Arc::new(Feed {
            bytes: Arc::new(Memory(data)),
            backend: feed.backend.clone(),
            checked: Mutex::new(vec![false; feed.layout.pieces()]),
            position: AtomicU64::new(0),
            layout: feed.layout.clone(),
        });
        let mut reader = bad.reader(0);
        let mut out = Vec::new();
        let err = reader.read_to_end(&mut out).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(out.len(), 6);
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Nothing asked past the bad piece.
        assert_eq!(*locked(&asked), vec![0, 6]);
    }

    #[tokio::test]
    async fn dropping_a_waiting_reader_drops_its_cursor_at_once() {
        let data: Vec<u8> = (0..50u8).collect();
        let (feed, _, dropped) = recording_feed(data, 1);
        let mut reader = feed.reader(20);
        let mut buf = [0u8; 4];
        let waited = tokio::time::timeout(Duration::from_millis(100), reader.read(&mut buf)).await;
        assert!(waited.is_err(), "the piece is not there");
        drop(reader);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            dropped.load(Ordering::SeqCst),
            "the cursor outlived its reader"
        );
    }
}
