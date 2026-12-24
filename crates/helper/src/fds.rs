// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The two sockets the helper is started with (ADR 0034):
//!
//! - **Standard input** is the JSON IPC socket, a `SOCK_STREAM` that
//!   libmpv reads as `input-ipc-client=fd://0`, exactly as M3's mpv does.
//!   It stays where it is, because the number is part of the flag Nimbus
//!   reads back, but is made close-on-exec at once, so nothing started
//!   before libmpv's IPC (which sets the flag itself) inherits it. mpv
//!   only needs the number: the GPU test's session goes over it.
//! - **Standard output** is the frame socket, a `SOCK_SEQPACKET`. It is
//!   moved to a new close-on-exec descriptor before libmpv starts, and
//!   standard output is pointed at standard error (`/dev/null` from
//!   `HelperProcess`), so a C library that prints cannot write into the
//!   frame protocol and nothing mpv starts inherits the socket.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::net::SocketType;

/// Why the sockets were refused.
#[derive(Debug)]
pub enum FdError {
    /// Standard input is not a stream socket.
    Ipc,
    /// Standard output is not a `SOCK_SEQPACKET` socket.
    Frames,
    /// A `dup` or `fcntl` failed.
    Io(io::Error),
}

impl std::fmt::Display for FdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ipc => f.write_str("standard input is not the IPC stream socket"),
            Self::Frames => f.write_str("standard output is not the frame socket"),
            Self::Io(e) => write!(f, "setting up the sockets: {e}"),
        }
    }
}

/// Sets `FD_CLOEXEC` on `fd`. mpv sets it on its `fd://` socket too,
/// but only once its IPC starts (seen in `/proc/<pid>/fdinfo/0`); this
/// covers the time before.
fn close_on_exec(fd: BorrowedFd<'_>) -> io::Result<()> {
    let flags = rustix::io::fcntl_getfd(fd)?;
    rustix::io::fcntl_setfd(fd, flags | rustix::io::FdFlags::CLOEXEC)?;
    Ok(())
}

fn socket_type(fd: BorrowedFd<'_>) -> Option<SocketType> {
    rustix::net::sockopt::socket_type(fd).ok()
}

/// Checks both sockets and takes the frame socket off standard output.
///
/// # Errors
/// [`FdError`].
pub fn take_sockets() -> Result<OwnedFd, FdError> {
    if socket_type(io::stdin().as_fd()) != Some(SocketType::STREAM) {
        return Err(FdError::Ipc);
    }
    close_on_exec(io::stdin().as_fd()).map_err(FdError::Io)?;
    let stdout = io::stdout();
    if socket_type(stdout.as_fd()) != Some(SocketType::SEQPACKET) {
        return Err(FdError::Frames);
    }
    // F_DUPFD_CLOEXEC.
    let frames = stdout.as_fd().try_clone_to_owned().map_err(FdError::Io)?;
    rustix::stdio::dup2_stdout(io::stderr()).map_err(|e| FdError::Io(e.into()))?;
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_socket_is_made_close_on_exec_and_stays_a_socket() {
        let (a, _b) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            SocketType::STREAM,
            rustix::net::SocketFlags::empty(),
            None,
        )
        .unwrap();
        let fd = a.as_fd();
        assert!(
            !rustix::io::fcntl_getfd(fd)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        close_on_exec(fd).unwrap();
        assert!(
            rustix::io::fcntl_getfd(fd)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        assert_eq!(socket_type(fd), Some(SocketType::STREAM));
    }
}
