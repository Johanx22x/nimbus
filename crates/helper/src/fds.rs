// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The two sockets the helper is started with (ADR 0034):
//!
//! - **Standard input** is the JSON IPC socket, a `SOCK_STREAM` that
//!   libmpv reads as `input-ipc-client=fd://0`, exactly as M3's mpv does.
//!   It stays where it is, because the number is part of the flag Teno
//!   reads back.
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
    /// A `dup` failed.
    Io(io::Error),
}

impl std::fmt::Display for FdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ipc => f.write_str("standard input is not the IPC stream socket"),
            Self::Frames => f.write_str("standard output is not the frame socket"),
            Self::Io(e) => write!(f, "moving the frame socket: {e}"),
        }
    }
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
    let stdout = io::stdout();
    if socket_type(stdout.as_fd()) != Some(SocketType::SEQPACKET) {
        return Err(FdError::Frames);
    }
    // F_DUPFD_CLOEXEC.
    let frames = stdout.as_fd().try_clone_to_owned().map_err(FdError::Io)?;
    rustix::stdio::dup2_stdout(io::stderr()).map_err(|e| FdError::Io(e.into()))?;
    Ok(frames)
}
