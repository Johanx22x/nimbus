// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Moving messages and fds: a `SOCK_SEQPACKET` socketpair with
//! `SCM_RIGHTS`, through rustix's safe API. The only module of the crate
//! that makes system calls.
//!
//! `SOCK_SEQPACKET` keeps message boundaries and order, so one `recvmsg`
//! is one message. On the receiving side:
//!
//! - The data buffer is one byte longer than the longest message and the
//!   control buffer has room for [`MAX_PLANES`] fds (plus the alignment
//!   slack rustix adds, which can fit one or two more), so a longer
//!   message or many more fds arrive **truncated** (`MSG_TRUNC`,
//!   `MSG_CTRUNC`). Either is [`ChannelError::Truncated`] and ends the
//!   session: the kernel has already dropped part of what the helper
//!   sent, so nothing that follows can be trusted to line up. A few extra
//!   fds that do fit fail the count check below.
//! - Received fds are close-on-exec from the moment they exist
//!   (`MSG_CMSG_CLOEXEC`), so no process Teno starts later inherits a
//!   helper buffer, and each becomes an `OwnedFd` at once, so every
//!   error path closes them.
//! - A message must come with exactly the fds it carries (one per plane
//!   for a frame, none otherwise), or it is
//!   [`ChannelError::UnexpectedFds`].
//!
//! Sends use `MSG_NOSIGNAL`: a helper that died is an error to handle,
//! not a `SIGPIPE` for Teno.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::fs::{SeekFrom, fstatfs, seek};
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType, recvmsg,
    sendmsg, socketpair,
};

use crate::validate::{FdFacts, ReceivedFd};
use crate::wire::{MAX_MESSAGE_LEN, MAX_PLANES, ParseError, ToHelper, ToTeno};

/// Why a send or a receive failed. Every variant but [`Io`] with
/// `EAGAIN` or `EINTR` means the session is over.
///
/// [`Io`]: ChannelError::Io
#[derive(Debug, PartialEq, Eq)]
pub enum ChannelError {
    /// The peer closed its end (or sent an empty message, which no
    /// version does).
    Closed,
    /// The kernel cut the message (`data`, `MSG_TRUNC`) or its fds
    /// (`control`, `MSG_CTRUNC`).
    Truncated {
        /// `MSG_TRUNC`: the message was longer than any valid one.
        data: bool,
        /// `MSG_CTRUNC`: more fds than any valid message carries.
        control: bool,
    },
    /// The message did not parse.
    Parse(ParseError),
    /// A message came with a number of fds it does not carry.
    UnexpectedFds {
        /// Fds the message carries.
        expected: usize,
        /// Fds that came.
        got: usize,
    },
    /// The send went out short (never expected on `SOCK_SEQPACKET`).
    ShortSend(usize),
    /// A system call failed.
    Io(Errno),
}

impl std::fmt::Display for ChannelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChannelError::Closed => write!(f, "the peer closed the frame channel"),
            ChannelError::Truncated { data, control } => write!(
                f,
                "a frame channel message was truncated (data: {data}, fds: {control})"
            ),
            ChannelError::Parse(e) => e.fmt(f),
            ChannelError::UnexpectedFds { expected, got } => {
                write!(f, "a message came with {got} fds instead of {expected}")
            }
            ChannelError::ShortSend(n) => write!(f, "only {n} bytes of a message went out"),
            ChannelError::Io(e) => write!(f, "frame channel: {e}"),
        }
    }
}

impl std::error::Error for ChannelError {}

impl From<Errno> for ChannelError {
    fn from(e: Errno) -> ChannelError {
        ChannelError::Io(e)
    }
}

impl From<ParseError> for ChannelError {
    fn from(e: ParseError) -> ChannelError {
        ChannelError::Parse(e)
    }
}

/// One message as it came off the socket, not parsed yet.
#[derive(Debug)]
pub struct Received {
    /// The message's bytes.
    pub bytes: Vec<u8>,
    /// The fds that came with it, close-on-exec, in order.
    pub fds: Vec<OwnedFd>,
}

/// One end of the socketpair, with no notion of direction: raw bytes
/// and fds. [`TenoEnd`] and [`HelperEnd`] add the messages.
#[derive(Debug)]
pub struct Channel {
    fd: OwnedFd,
}

/// A connected pair, both ends close-on-exec. Teno keeps one end; the
/// other is handed to the helper when it is started (the launcher clears
/// close-on-exec on that one fd only).
///
/// # Errors
///
/// The `socketpair` error.
pub fn pair() -> Result<(Channel, Channel), Errno> {
    let (a, b) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )?;
    Ok((Channel { fd: a }, Channel { fd: b }))
}

impl Channel {
    /// Wraps an inherited end (the helper's side). The fd must be a
    /// `SOCK_SEQPACKET` Unix socket; on another kind of socket message
    /// boundaries are lost and parsing fails.
    #[must_use]
    pub fn from_fd(fd: OwnedFd) -> Channel {
        Channel { fd }
    }

    /// Sends one message with its fds.
    ///
    /// # Errors
    ///
    /// The `sendmsg` error, or [`ChannelError::ShortSend`].
    pub fn send_raw(&self, bytes: &[u8], fds: &[BorrowedFd<'_>]) -> Result<(), ChannelError> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PLANES))];
        let mut big_space;
        let space: &mut [MaybeUninit<u8>] = if fds.len() <= MAX_PLANES {
            &mut space
        } else {
            // Only a test sends more; the receiver rejects it.
            big_space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(fds.len()))];
            &mut big_space
        };
        let mut control = SendAncillaryBuffer::new(space);
        if !fds.is_empty() {
            let pushed = control.push(SendAncillaryMessage::ScmRights(fds));
            debug_assert!(pushed, "the control buffer is sized for the fds");
        }
        let sent = loop {
            match sendmsg(
                &self.fd,
                &[IoSlice::new(bytes)],
                &mut control,
                SendFlags::NOSIGNAL,
            ) {
                Err(Errno::INTR) => {}
                other => break other?,
            }
        };
        if sent != bytes.len() {
            return Err(ChannelError::ShortSend(sent));
        }
        Ok(())
    }

    /// Receives one message and its fds.
    ///
    /// # Errors
    ///
    /// [`ChannelError::Closed`] at the end of the stream,
    /// [`ChannelError::Truncated`] for a message cut by the kernel, or the
    /// `recvmsg` error (`EAGAIN` on a non-blocking socket with nothing to
    /// read).
    pub fn recv_raw(&self) -> Result<Received, ChannelError> {
        let mut bytes = vec![0u8; MAX_MESSAGE_LEN + 1];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PLANES))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let msg = loop {
            match recvmsg(
                &self.fd,
                &mut [IoSliceMut::new(&mut bytes)],
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Err(Errno::INTR) => {}
                other => break other?,
            }
        };
        // Own every fd first, so that the error paths below close them.
        let mut fds = Vec::new();
        for m in control.drain() {
            if let RecvAncillaryMessage::ScmRights(rights) = m {
                fds.extend(rights);
            }
        }
        let data = msg.flags.contains(ReturnFlags::TRUNC);
        let ctrl = msg.flags.contains(ReturnFlags::CTRUNC);
        if data || ctrl {
            return Err(ChannelError::Truncated {
                data,
                control: ctrl,
            });
        }
        if msg.bytes == 0 {
            return Err(ChannelError::Closed);
        }
        bytes.truncate(msg.bytes);
        Ok(Received { bytes, fds })
    }
}

impl AsFd for Channel {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// What Teno learns about a received fd, by itself: the filesystem magic
/// from `fstatfs` and the size from `lseek(SEEK_END)`, which a dmabuf
/// supports and which is fixed when it is exported. A failed call gives
/// a fact the validator rejects (magic 0, size `None`).
///
/// The fd's file offset is put back to 0 afterwards; it is shared with
/// the helper, which cannot rely on it anyway.
#[must_use]
pub fn fd_facts(fd: BorrowedFd<'_>) -> FdFacts {
    let fs_magic = fstatfs(fd)
        .ok()
        .and_then(|s| u64::try_from(s.f_type).ok())
        .unwrap_or(0);
    let size = seek(fd, SeekFrom::End(0)).ok();
    let _ = seek(fd, SeekFrom::Start(0));
    FdFacts { fs_magic, size }
}

/// Teno's end: sends [`ToHelper`], receives [`ToTeno`].
#[derive(Debug)]
pub struct TenoEnd(Channel);

impl TenoEnd {
    /// Teno's end of a [`pair`].
    #[must_use]
    pub fn new(channel: Channel) -> TenoEnd {
        TenoEnd(channel)
    }

    /// Sends one message (none of them carries fds).
    ///
    /// # Errors
    ///
    /// See [`Channel::send_raw`].
    pub fn send(&self, msg: &ToHelper) -> Result<(), ChannelError> {
        self.0.send_raw(&msg.encode(), &[])
    }

    /// Receives and parses one message. A frame comes with its fds and
    /// the facts about them, ready for [`crate::validate::validate`];
    /// anything else comes with none.
    ///
    /// # Errors
    ///
    /// Any [`ChannelError`]; all but `EAGAIN` end the session.
    pub fn recv(&self) -> Result<(ToTeno, Vec<ReceivedFd<OwnedFd>>), ChannelError> {
        let Received { bytes, fds } = self.0.recv_raw()?;
        let msg = ToTeno::parse(&bytes)?;
        let expected = msg.fd_count();
        if fds.len() != expected {
            return Err(ChannelError::UnexpectedFds {
                expected,
                got: fds.len(),
            });
        }
        let fds = fds
            .into_iter()
            .map(|fd| ReceivedFd {
                facts: fd_facts(fd.as_fd()),
                fd,
            })
            .collect();
        Ok((msg, fds))
    }
}

impl AsFd for TenoEnd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// The helper's end: sends [`ToTeno`], receives [`ToHelper`].
#[derive(Debug)]
pub struct HelperEnd(Channel);

impl HelperEnd {
    /// The helper's end of a [`pair`].
    #[must_use]
    pub fn new(channel: Channel) -> HelperEnd {
        HelperEnd(channel)
    }

    /// Sends one message; a frame takes one fd per plane, anything else
    /// none.
    ///
    /// # Errors
    ///
    /// [`ChannelError::UnexpectedFds`] for the wrong number of fds, else
    /// see [`Channel::send_raw`].
    pub fn send(&self, msg: &ToTeno, fds: &[BorrowedFd<'_>]) -> Result<(), ChannelError> {
        let expected = msg.fd_count();
        if fds.len() != expected {
            return Err(ChannelError::UnexpectedFds {
                expected,
                got: fds.len(),
            });
        }
        self.0.send_raw(&msg.encode(), fds)
    }

    /// Receives and parses one message.
    ///
    /// # Errors
    ///
    /// Any [`ChannelError`]; Teno never sends fds, so any fd is
    /// [`ChannelError::UnexpectedFds`].
    pub fn recv(&self) -> Result<ToHelper, ChannelError> {
        let Received { bytes, fds } = self.0.recv_raw()?;
        let msg = ToHelper::parse(&bytes)?;
        if !fds.is_empty() {
            return Err(ChannelError::UnexpectedFds {
                expected: 0,
                got: fds.len(),
            });
        }
        Ok(msg)
    }
}

impl AsFd for HelperEnd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
