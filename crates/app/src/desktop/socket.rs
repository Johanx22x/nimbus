// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The single-instance fallback for sessions without D-Bus: a lock file
//! and a Unix socket in `$XDG_RUNTIME_DIR/<binary>/`.
//!
//! The directory is 0700 and the socket 0600, and the running instance
//! also checks that the peer has its own uid (`SO_PEERCRED`), so another
//! user cannot hand it links. The lock file decides which process is the
//! running instance; the socket only carries messages to it.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use domain::product;

use super::instance::{EventSink, Request, deliver};

/// The largest message accepted, and the most lines in it.
const MAX_MESSAGE: u64 = 64 * 1024;
const MAX_LINES: usize = 64;
/// How long one read or write may wait, and how long a client may take
/// to send its whole message: the instance serves one client at a time,
/// so a client trickling bytes must not hold the others off.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the lock and the socket live.
#[derive(Clone, Debug)]
pub struct SocketPaths {
    dir: PathBuf,
}

impl SocketPaths {
    /// The paths inside `runtime_dir` (normally `$XDG_RUNTIME_DIR`).
    #[must_use]
    pub fn new(runtime_dir: &Path) -> Self {
        Self {
            dir: runtime_dir.join(product::BINARY),
        }
    }

    /// The private directory that holds both files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The socket the running instance listens on.
    #[must_use]
    pub fn socket(&self) -> PathBuf {
        self.dir.join("instance.sock")
    }

    fn lock(&self) -> PathBuf {
        self.dir.join("instance.lock")
    }
}

/// The running instance's side: holds the lock and serves the socket until
/// dropped. Dropping it removes the socket and releases the lock.
pub struct SocketServer {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    _lock: File,
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = UnixStream::connect(&self.socket);
        let _ = fs::remove_file(&self.socket);
    }
}

/// Takes the lock and starts serving, or returns `None` if another process
/// holds the lock.
///
/// # Errors
///
/// Fails if the directory is not private to this user or the socket cannot
/// be created.
pub fn try_serve(paths: &SocketPaths, sink: EventSink) -> io::Result<Option<SocketServer>> {
    prepare_dir(paths.dir())?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(paths.lock())?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(err)) => return Err(err),
    }
    let socket = paths.socket();
    // We hold the lock, so a socket left here belongs to a dead instance.
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(&socket)?;
    // The directory is already 0700; this keeps the socket private too.
    fs::set_permissions(&socket, Permissions::from_mode(0o600))?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    thread::Builder::new()
        .name("instance-socket".into())
        .spawn(move || accept_loop(&listener, &stop_flag, &sink))?;
    Ok(Some(SocketServer {
        socket,
        stop,
        _lock: lock,
    }))
}

fn accept_loop(listener: &UnixListener, stop: &AtomicBool, sink: &EventSink) {
    let mut failures = 0;
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let stream = match stream {
            Ok(stream) => stream,
            Err(err) => {
                if let Some(delay) = accept_delay(&err, failures) {
                    if failures == 0 {
                        tracing::warn!("instance socket: accept failed ({err}); backing off");
                    }
                    failures += 1;
                    thread::sleep(delay);
                }
                continue;
            }
        };
        failures = 0;
        if let Err(err) = serve_one(stream, sink) {
            tracing::warn!("instance socket: refused a message: {err}");
        }
    }
}

/// How long to wait after `accept` failed `failures` times in a row with
/// `err`. `None` means try again at once: the call was interrupted, or the
/// client gave up before we took it. Anything else (no file descriptors
/// left, above all) will not clear up by itself in a busy loop, so the
/// wait doubles from 10 ms up to a second.
fn accept_delay(err: &io::Error, failures: u32) -> Option<Duration> {
    match err.kind() {
        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted => None,
        _ => Some(
            ACCEPT_BACKOFF_MIN
                .saturating_mul(1 << failures.min(7))
                .min(ACCEPT_BACKOFF_MAX),
        ),
    }
}

const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(10);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);

fn serve_one(mut stream: UnixStream, sink: &EventSink) -> io::Result<()> {
    let peer = rustix::net::sockopt::socket_peercred(&stream)?;
    if peer.uid != rustix::process::getuid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the peer runs as another user",
        ));
    }
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let within = Deadline::new(&stream, IO_TIMEOUT);
    let request = read_request(BufReader::new(within.take(MAX_MESSAGE + 1)))?;
    deliver(request, sink);
    stream.write_all(b"ok\n")
}

/// Reads from a socket until a deadline for the whole message, not only
/// for each read.
struct Deadline<'a> {
    stream: &'a UnixStream,
    end: std::time::Instant,
}

impl<'a> Deadline<'a> {
    fn new(stream: &'a UnixStream, budget: Duration) -> Self {
        Self {
            stream,
            end: std::time::Instant::now() + budget,
        }
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self
            .end
            .saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the message took too long",
            ));
        }
        self.stream.set_read_timeout(Some(left))?;
        let mut stream = self.stream;
        // An expired `SO_RCVTIMEO` reads as `WouldBlock` on Unix.
        stream.read(buf).map_err(|e| match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                io::Error::new(io::ErrorKind::TimedOut, "the message took too long")
            }
            _ => e,
        })
    }
}

/// Sends `request` to the running instance and waits for its answer.
///
/// # Errors
///
/// Fails if no instance listens, or it does not confirm.
pub fn send(paths: &SocketPaths, request: &Request) -> io::Result<()> {
    let mut stream = UnixStream::connect(paths.socket())?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(write_request(request)?.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut answer = String::new();
    stream.take(16).read_to_string(&mut answer)?;
    if answer == "ok\n" {
        Ok(())
    } else {
        Err(io::Error::other("the running instance did not confirm"))
    }
}

fn header() -> String {
    format!("{}-handoff 1", product::BINARY)
}

fn write_request(request: &Request) -> io::Result<String> {
    let mut out = header();
    out.push('\n');
    if let Some(token) = &request.activation_token {
        push_line(&mut out, "token", token)?;
    }
    for uri in &request.uris {
        push_line(&mut out, "open", uri)?;
    }
    Ok(out)
}

fn push_line(out: &mut String, key: &str, value: &str) -> io::Result<()> {
    if value.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a value contains a line break",
        ));
    }
    out.push_str(key);
    out.push(' ');
    out.push_str(value);
    out.push('\n');
    Ok(())
}

fn read_request(reader: impl BufRead) -> io::Result<Request> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut total = 0u64;
    let mut lines = Vec::new();
    for line in reader.lines() {
        let line = line?;
        total += line.len() as u64 + 1;
        if total > MAX_MESSAGE || lines.len() >= MAX_LINES {
            return Err(invalid("message too large"));
        }
        lines.push(line);
    }
    let mut lines = lines.into_iter();
    if lines.next().as_deref() != Some(header().as_str()) {
        return Err(invalid("unknown protocol"));
    }
    let mut request = Request::default();
    for line in lines {
        match line.split_once(' ') {
            Some(("open", uri)) => request.uris.push(uri.to_owned()),
            Some(("token", token)) => request.activation_token = Some(token.to_owned()),
            _ => return Err(invalid("unknown line")),
        }
    }
    Ok(request)
}

/// Creates the directory with mode 0700, or checks an existing one: it must
/// be a real directory owned by this user, and is made private if it is not.
fn prepare_dir(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    if meta.uid() != rustix::process::getuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", dir.display()),
        ));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_failing_accept_backs_off_instead_of_spinning() {
        let emfile = io::Error::from_raw_os_error(24);
        let delays: Vec<_> = (0..10)
            .map(|n| accept_delay(&emfile, n).expect("EMFILE must back off"))
            .collect();
        assert_eq!(delays[0], ACCEPT_BACKOFF_MIN);
        assert!(delays.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(delays[9], ACCEPT_BACKOFF_MAX);
        for kind in [io::ErrorKind::Interrupted, io::ErrorKind::ConnectionAborted] {
            assert_eq!(accept_delay(&io::Error::from(kind), 3), None);
        }
    }

    use std::sync::mpsc;

    use super::*;
    use crate::desktop::instance::InstanceEvent;

    fn channel_sink() -> (EventSink, mpsc::Receiver<InstanceEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        (
            Arc::new(move |event| {
                let _ = tx.lock().unwrap().send(event);
            }),
            rx,
        )
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn a_second_launch_hands_its_links_to_the_first() {
        let runtime = tempfile::tempdir().unwrap();
        let paths = SocketPaths::new(runtime.path());
        let (sink, events) = channel_sink();
        let server = try_serve(&paths, sink).unwrap().expect("first is primary");
        assert_eq!(mode(paths.dir()), 0o700);
        assert_eq!(mode(&paths.socket()), 0o600);

        let (other_sink, _) = channel_sink();
        assert!(
            try_serve(&paths, other_sink).unwrap().is_none(),
            "a second process must not become primary"
        );

        let link = format!("{}://auth#access_token=x&state=y", product::URI_SCHEME);
        let request = Request {
            uris: vec![link.clone(), "https://elsewhere".into()],
            activation_token: Some("token-1".into()),
        };
        send(&paths, &request).unwrap();
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            InstanceEvent::Open {
                uris,
                rejected,
                activation_token,
            } => {
                assert_eq!(uris.len(), 1);
                assert_eq!(uris[0].expose(), link);
                assert_eq!(rejected.len(), 1, "the https link must be refused");
                assert_eq!(activation_token.as_deref(), Some("token-1"));
            }
            other => panic!("unexpected {other:?}"),
        }

        drop(server);
        assert!(!paths.socket().exists(), "the socket must be removed");
        // A process another test is spawning may hold a copy of the lock's
        // descriptor between fork and exec, so allow a moment.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let (sink, _) = channel_sink();
            if try_serve(&paths, sink).unwrap().is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the lock was not released"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_empty_request_activates() {
        let runtime = tempfile::tempdir().unwrap();
        let paths = SocketPaths::new(runtime.path());
        let (sink, events) = channel_sink();
        let _server = try_serve(&paths, sink).unwrap().unwrap();
        send(&paths, &Request::default()).unwrap();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(5)).unwrap(),
            InstanceEvent::Activate { .. }
        ));
    }

    #[test]
    fn an_existing_directory_is_made_private() {
        let runtime = tempfile::tempdir().unwrap();
        let paths = SocketPaths::new(runtime.path());
        fs::create_dir(paths.dir()).unwrap();
        fs::set_permissions(paths.dir(), Permissions::from_mode(0o755)).unwrap();
        let (sink, _) = channel_sink();
        let _server = try_serve(&paths, sink).unwrap().unwrap();
        assert_eq!(mode(paths.dir()), 0o700);
    }

    #[test]
    fn a_symlinked_directory_is_refused() {
        let runtime = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let paths = SocketPaths::new(runtime.path());
        std::os::unix::fs::symlink(elsewhere.path(), paths.dir()).unwrap();
        let (sink, _) = channel_sink();
        assert!(try_serve(&paths, sink).is_err());
    }

    #[test]
    fn a_trickling_client_runs_out_of_time_for_the_whole_message() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let writer = thread::spawn(move || {
            // Each byte comes well within a single read's timeout.
            for _ in 0..40 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        });
        let started = std::time::Instant::now();
        let mut within = Deadline::new(&server, Duration::from_millis(200));
        let mut got = Vec::new();
        let err = within.read_to_end(&mut got).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(600));
        assert!(got.len() < 40, "read {} bytes", got.len());
        drop(server);
        writer.join().unwrap();
    }

    #[test]
    fn malformed_messages_are_refused() {
        let bad = [
            "something-else 1\nopen x\n".to_owned(),
            format!("{}\nrm -rf\n", header()),
            format!("{}\n{}", header(), "open x\n".repeat(MAX_LINES + 1)),
        ];
        for message in bad {
            assert!(read_request(message.as_bytes()).is_err(), "{message:?}");
        }
        let good = format!("{}\nopen a\nopen b\n", header());
        assert_eq!(read_request(good.as_bytes()).unwrap().uris, ["a", "b"]);
    }

    #[test]
    fn values_with_line_breaks_are_not_sent() {
        let request = Request {
            uris: vec!["a\nopen b".into()],
            activation_token: None,
        };
        assert!(write_request(&request).is_err());
    }
}
