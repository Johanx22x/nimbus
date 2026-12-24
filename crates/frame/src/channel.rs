// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//!   (`MSG_CMSG_CLOEXEC`), so no process Nimbus starts later inherits a
//!   helper buffer, and each becomes an `OwnedFd` at once, so every
//!   error path closes them.
//! - A message must come with exactly the fds it carries (one per plane
//!   for a frame, none otherwise), or it is
//!   [`ChannelError::UnexpectedFds`].
//!
//! Sends use `MSG_NOSIGNAL`: a helper that died is an error to handle,
//! not a `SIGPIPE` for Nimbus. Nimbus's end is non-blocking: a receive with
//! nothing waiting is `None`, and a send that would block means the
//! helper stopped reading, which ends the session
//! ([`ChannelError::PeerNotReading`]).
//!
//! The module also gathers the facts about each received fd
//! ([`fd_facts`]) and the main device's exporter ([`main_exporter`]),
//! from `/proc` and `/sys`.

use std::fs::File;
use std::io::{IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{SeekFrom, fstat, fstatfs, major, minor, seek};
use rustix::io::{Errno, ioctl_fionbio};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType, recvmsg,
    sendmsg, socketpair,
};

use crate::validate::{FdFacts, FileId, ReceivedFd, exporter_for_driver};
use crate::wire::{MAX_MESSAGE_LEN, MAX_PLANES, ParseError, ToApp, ToHelper};

/// Why a send or a receive failed. Every variant means the session is
/// over.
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
    /// Nimbus's send would block: the helper is not reading.
    PeerNotReading,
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
            ChannelError::PeerNotReading => write!(f, "the helper stopped reading"),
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
/// and fds. [`AppEnd`] and [`HelperEnd`] add the messages.
#[derive(Debug)]
pub struct Channel {
    fd: OwnedFd,
}

/// A connected pair, both ends close-on-exec. Nimbus keeps one end; the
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

/// The start of a dmabuf's `/proc/self/fd` link: the kernel names a
/// dmabuf `/dmabuf:<name>` (`dmabuffs_dname`).
pub const DMABUF_LINK_PREFIX: &str = "/dmabuf:";

/// What Nimbus learns about a received fd, by itself.
///
/// First the fd's `/proc/self/fd` link: unless it names a dmabuf, nothing
/// else is asked and the facts are empty (the validator refuses them).
/// That keeps `fstatfs` and `lseek` off files on FUSE or a network file
/// system, where a hostile server could make them block. Then:
///
/// - the filesystem magic from `fstatfs`;
/// - the size from `lseek(SEEK_END)`, which a dmabuf supports and which
///   is fixed when it is exported; the file offset is put back to 0
///   afterwards (it is shared with the helper, which cannot rely on it
///   anyway);
/// - the identity from `fstat`;
/// - the exporter (`exp_name`) from `/proc/self/fdinfo`.
///
/// A failed call leaves its fact empty. The fd is Nimbus's own, so what it
/// refers to cannot change between the checks.
#[must_use]
pub fn fd_facts(fd: BorrowedFd<'_>) -> FdFacts {
    let n = fd.as_raw_fd();
    let is_dmabuf = std::fs::read_link(format!("/proc/self/fd/{n}")).is_ok_and(|l| {
        l.as_os_str()
            .as_bytes()
            .starts_with(DMABUF_LINK_PREFIX.as_bytes())
    });
    if !is_dmabuf {
        return FdFacts::not_dmabuf();
    }
    measure(fd)
}

/// The facts of an fd already known to be a dmabuf.
fn measure(fd: BorrowedFd<'_>) -> FdFacts {
    let fs_magic = fstatfs(fd)
        .ok()
        .and_then(|s| u64::try_from(s.f_type).ok())
        .unwrap_or(0);
    let size = seek(fd, SeekFrom::End(0)).ok();
    let _ = seek(fd, SeekFrom::Start(0));
    let id = fstat(fd).ok().map(|st| FileId {
        dev: st.st_dev,
        ino: st.st_ino,
    });
    let exporter = read_fdinfo(fd.as_raw_fd())
        .as_deref()
        .and_then(exporter_from_fdinfo);
    FdFacts::new(fs_magic, size, exporter, id)
}

/// `/proc/self/fdinfo/<n>`, at most 4 KiB of it.
fn read_fdinfo(n: RawFd) -> Option<String> {
    let mut text = String::new();
    File::open(format!("/proc/self/fdinfo/{n}"))
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The `exp_name:` line of a dmabuf's fdinfo.
fn exporter_from_fdinfo(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("exp_name:"))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// The exporter name of the buffers the compositor's main device exports,
/// for [`Feedback::main_exporter`](crate::Feedback): the kernel driver
/// bound to the device, from
/// `/sys/dev/char/<major>:<minor>/device/driver`, mapped by
/// [`exporter_for_driver`]. `None` if the driver is unknown or sysfs
/// cannot say.
#[must_use]
pub fn main_exporter(main_device: u64) -> Option<String> {
    // The logic is main_exporter_in's, tested on a fake sysfs; what the
    // real one says depends on the machine's GPUs.
    main_exporter_in(Path::new("/sys"), main_device)
}

fn main_exporter_in(sysfs: &Path, main_device: u64) -> Option<String> {
    let link = sysfs.join(format!(
        "dev/char/{}:{}/device/driver",
        major(main_device),
        minor(main_device)
    ));
    let driver = std::fs::read_link(link).ok()?;
    exporter_for_driver(driver.file_name()?.to_str()?).map(str::to_owned)
}

/// A message from the helper and the fds that came with it.
pub type Incoming = (ToApp, Vec<ReceivedFd<OwnedFd>>);

/// Nimbus's end: sends [`ToHelper`], receives [`ToApp`]. Non-blocking, so
/// that a helper that stops reading or writing can never stall Nimbus.
#[derive(Debug)]
pub struct AppEnd(Channel);

impl AppEnd {
    /// Nimbus's end of a [`pair`], made non-blocking.
    ///
    /// # Errors
    ///
    /// The `ioctl(FIONBIO)` error.
    pub fn new(channel: Channel) -> Result<AppEnd, ChannelError> {
        ioctl_fionbio(&channel.fd, true)?;
        Ok(AppEnd(channel))
    }

    /// Sends one message (none of them carries fds).
    ///
    /// # Errors
    ///
    /// [`ChannelError::PeerNotReading`] when the socket's buffer is full,
    /// else see [`Channel::send_raw`]. Both end the session.
    pub fn send(&self, msg: &ToHelper) -> Result<(), ChannelError> {
        match self.0.send_raw(&msg.encode(), &[]) {
            Err(ChannelError::Io(Errno::AGAIN)) => Err(ChannelError::PeerNotReading),
            other => other,
        }
    }

    /// Receives and parses one message, or `None` when there is none
    /// waiting. A frame comes with its fds and the facts about them,
    /// ready for [`crate::Session::frame`]; anything else comes with none.
    ///
    /// # Errors
    ///
    /// Any [`ChannelError`]; all of them end the session.
    pub fn recv(&self) -> Result<Option<Incoming>, ChannelError> {
        let Received { bytes, fds } = match self.0.recv_raw() {
            Err(ChannelError::Io(Errno::AGAIN)) => return Ok(None),
            other => other?,
        };
        let msg = ToApp::parse(&bytes)?;
        let expected = msg.fd_count();
        if fds.len() != expected {
            return Err(ChannelError::UnexpectedFds {
                expected,
                got: fds.len(),
            });
        }
        let fds = fds
            .into_iter()
            .map(|fd| {
                let facts = fd_facts(fd.as_fd());
                ReceivedFd::new(fd, facts)
            })
            .collect();
        Ok(Some((msg, fds)))
    }
}

impl AsFd for AppEnd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// The helper's end: sends [`ToApp`], receives [`ToHelper`].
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
    pub fn send(&self, msg: &ToApp, fds: &[BorrowedFd<'_>]) -> Result<(), ChannelError> {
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
    /// Any [`ChannelError`]; Nimbus never sends fds, so any fd is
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dmabuf_is_measured_and_rewound() {
        // The measuring half of fd_facts, on a memfd: safe Rust cannot
        // make a dmabuf (tests/live_dmabuf.py feeds real ones).
        let fd = rustix::fs::memfd_create("frame-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 12345).unwrap();
        seek(&fd, SeekFrom::Start(7)).unwrap();
        let st = fstat(&fd).unwrap();
        let facts = measure(fd.as_fd());
        assert_eq!(facts.fs_magic(), 0x0102_1994);
        assert_eq!(facts.size(), Some(12345));
        assert_eq!(
            facts.id(),
            Some(FileId {
                dev: st.st_dev,
                ino: st.st_ino
            })
        );
        // A memfd's fdinfo has no exporter.
        assert_eq!(facts.exporter(), None);
        assert_eq!(seek(&fd, SeekFrom::Current(0)).unwrap(), 0);
        // A socket cannot seek.
        let (a, _b) = pair().unwrap();
        assert_eq!(measure(a.as_fd()).size(), None);
    }

    #[test]
    fn fdinfo_is_read_for_the_fd_asked() {
        let fd = rustix::fs::memfd_create("frame-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let ino = fstat(&fd).unwrap().st_ino;
        let text = read_fdinfo(fd.as_raw_fd()).expect("fdinfo");
        assert!(text.contains("pos:\t0\n"), "{text}");
        assert!(text.contains(&format!("ino:\t{ino}\n")), "{text}");
    }

    #[test]
    fn the_exporter_is_read_from_fdinfo() {
        // As read from a GBM buffer on the NVIDIA render node, 2026-12-23.
        let nvidia = "pos:\t0\nflags:\t02000002\nmnt_id:\t16\nino:\t42485\nsize:\t262144\ncount:\t3\nexp_name:\tdrm\n";
        assert_eq!(exporter_from_fdinfo(nvidia).as_deref(), Some("drm"));
        assert_eq!(
            exporter_from_fdinfo("size:\t4096\nexp_name:\tudmabuf\n").as_deref(),
            Some("udmabuf")
        );
        // A memfd's fdinfo has no exporter.
        assert_eq!(exporter_from_fdinfo("pos:\t0\nflags:\t0100002\n"), None);
        assert_eq!(exporter_from_fdinfo("exp_name:\t\n"), None);
    }

    #[test]
    fn the_main_exporter_comes_from_the_driver_in_sysfs() {
        let sysfs = tempfile::tempdir().unwrap();
        let link = |dev: &str, driver: &str| {
            let device = sysfs.path().join("dev/char").join(dev).join("device");
            std::fs::create_dir_all(&device).unwrap();
            std::os::unix::fs::symlink(
                format!("../../../bus/pci/drivers/{driver}"),
                device.join("driver"),
            )
            .unwrap();
        };
        // The NVIDIA and Intel render nodes of this machine: 226:128 and 226:129.
        link("226:128", "nvidia");
        link("226:129", "i915");
        link("226:130", "amdgpu");
        let root = sysfs.path();
        assert_eq!(main_exporter_in(root, 0xe280).as_deref(), Some("drm"));
        assert_eq!(main_exporter_in(root, 0xe281).as_deref(), Some("i915"));
        // Not measured yet, and no device at all.
        assert_eq!(main_exporter_in(root, 0xe282), None);
        assert_eq!(main_exporter_in(root, 0xe283), None);
        // A large minor, in the split dev_t encoding (minor 0x1_0080).
        link("226:65664", "i915");
        let dev = (226 << 8) | 0x80 | (0x100 << 20);
        assert_eq!(main_exporter_in(root, dev).as_deref(), Some("i915"));
        // 0:0 is no device in the real sysfs either.
        assert_eq!(main_exporter(0), None);
    }
}
