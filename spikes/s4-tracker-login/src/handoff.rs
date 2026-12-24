// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Single instance and URI handoff over a Unix socket.
//!
//! Tracker-agnostic. The first process takes an exclusive lock on
//! `$XDG_RUNTIME_DIR/<app>/instance.lock` and listens on `handoff.sock` in
//! the same directory. A process started by the URI scheme handler finds
//! the lock taken, sends its URI over the socket, prints the answer and
//! exits. The directory is 0700 and the socket 0600; the listener also
//! checks that the peer runs as the same user.
//!
//! Protocol: one request line `uri <URI>\n`, one answer line, either
//! `ok\n` or `rejected <reason>\n`.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use crate::redirect::MAX_URI_LEN;

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);

/// The per-user runtime directory for this app, created 0700 if missing
/// and refused if it is not ours or is open to others.
pub fn runtime_dir(app: &str) -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let me = my_uid();
    check_private(&base, me)?;
    let dir = base.join(app);
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    check_private(&dir, me)?;
    Ok(dir)
}

fn check_private(dir: &Path, uid: u32) -> io::Result<()> {
    let md = fs::symlink_metadata(dir)?;
    if !md.is_dir() || md.uid() != uid || md.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "{} must be a directory owned by uid {uid} with mode 0700",
            dir.display()
        )));
    }
    Ok(())
}

/// Who we are for this app.
pub enum Role {
    /// We hold the lock and listen. Keep the value alive while running.
    Primary(Primary),
    /// Another instance is running; hand over to it.
    Secondary(PathBuf),
}

pub struct Primary {
    // Held for the lifetime of the instance; the OS releases it on exit.
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
}

impl Drop for Primary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

/// Takes the instance lock, or reports that another instance has it.
pub fn claim(dir: &Path) -> io::Result<Role> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("instance.lock"))?;
    let socket = dir.join("handoff.sock");
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(Role::Secondary(socket)),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    // We hold the lock, so any socket file left here is stale.
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    Ok(Role::Primary(Primary {
        _lock: lock,
        listener,
        socket,
    }))
}

impl Primary {
    /// Serves handoff requests until `handle` accepts one or `deadline`
    /// passes. A refused URI gets its reason back and the instance keeps
    /// listening.
    pub fn serve<T>(
        &self,
        deadline: Instant,
        mut handle: impl FnMut(&str) -> Result<T, String>,
    ) -> io::Result<Option<T>> {
        let me = my_uid();
        self.listener.set_nonblocking(true)?;
        loop {
            let mut conn = match self.listener.accept() {
                Ok((conn, _)) => conn,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    thread::sleep(POLL);
                    continue;
                }
                Err(e) => return Err(e),
            };
            conn.set_nonblocking(false)?;
            conn.set_read_timeout(Some(IO_TIMEOUT))?;
            conn.set_write_timeout(Some(IO_TIMEOUT))?;
            if peer_uid(&conn).ok() != Some(me) {
                let _ = conn.write_all(b"rejected peer is another user\n");
                continue;
            }
            let uri = match read_request(&conn) {
                Ok(uri) => zeroize::Zeroizing::new(uri),
                Err(e) => {
                    let _ = writeln!(conn, "rejected {e}");
                    continue;
                }
            };
            match handle(&uri) {
                Ok(v) => {
                    let _ = conn.write_all(b"ok\n");
                    return Ok(Some(v));
                }
                Err(reason) => {
                    let _ = writeln!(conn, "rejected {reason}");
                }
            }
        }
    }
}

fn peer_uid(conn: &UnixStream) -> io::Result<u32> {
    Ok(rustix::net::sockopt::socket_peercred(conn)?.uid.as_raw())
}

/// Our own uid.
fn my_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn read_request(conn: &UnixStream) -> Result<String, &'static str> {
    let mut line = String::new();
    let limit = u64::try_from(MAX_URI_LEN + 8).unwrap_or(u64::MAX);
    BufReader::new(conn.take(limit))
        .read_line(&mut line)
        .map_err(|_| "unreadable request")?;
    let line = line
        .strip_suffix('\n')
        .ok_or("request too long or unterminated")?;
    line.strip_prefix("uri ")
        .map(str::to_owned)
        .ok_or("unknown request")
}

/// Sends a URI to the running instance and returns its answer line.
pub fn send(socket: &Path, uri: &str) -> io::Result<String> {
    if uri.contains('\n') || uri.len() > MAX_URI_LEN {
        return Err(io::Error::other("URI is too long or contains a newline"));
    }
    // The primary takes the lock just before it binds: retry briefly.
    let mut tries = 0;
    let mut conn = loop {
        match UnixStream::connect(socket) {
            Ok(c) => break c,
            Err(_) if tries < 20 => {
                tries += 1;
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    };
    conn.set_read_timeout(Some(IO_TIMEOUT))?;
    conn.set_write_timeout(Some(IO_TIMEOUT))?;
    writeln!(conn, "uri {uri}")?;
    let mut answer = String::new();
    BufReader::new(conn.take(512)).read_line(&mut answer)?;
    Ok(answer.trim_end().to_owned())
}
