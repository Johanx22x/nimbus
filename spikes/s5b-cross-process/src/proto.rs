// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The spike's socket protocol between the helper and Teno, over a
//! `SOCK_SEQPACKET` socketpair, one message per packet, fds as
//! `SCM_RIGHTS`. All through rustix: no `unsafe` here.
//!
//! Helper to Teno:
//! - "new buffer": S5d's 80-byte `TNFB` message (`wire.rs`), one fd per
//!   plane, once per pool slot;
//! - "frame ready": 32 bytes, `TNFR`, slot, sequence number, the
//!   helper's CLOCK_MONOTONIC time right after the render call, a flags
//!   word (bit 0: a fence fd follows), and zero padding; plus the
//!   frame's sync_file.
//!
//! Teno to helper:
//! - "release": 16 bytes, `TNRL`, slot, the sequence number of the frame
//!   whose release this is (for the log). The helper renders into a slot
//!   again only after its release.
//!
//! - S5e, "presented": 32 bytes, `TNPF`, a flags word (1 presented, 2
//!   discarded by the compositor, 4 dropped by Teno before commit), the
//!   frame's sequence number, the presentation time (CLOCK_MONOTONIC
//!   ns, 0 unless presented), the output's refresh in ns (0 if unknown)
//!   and zero padding. Sent for every frame the helper sent, once its
//!   fate is known, so the helper can call `report_swap` at the real
//!   presentation.
//!
//! Helper to Teno, S5e:
//! - "repeat": 16 bytes, `TNRP`, zero, the sequence number: show the
//!   frame on screen again (mpv's display-sync repeats) and send its
//!   presentation feedback; no new buffer.
//!
//! - test hook only, "hostile fence": 16 bytes, `TNHF`, a duration in
//!   ms, a mode (next frame, late, race) and a delay in µs. The helper then behaves as a hostile one
//!   would: it puts a write fence that does not signal for that long on
//!   the next frame's dmabuf (`DMA_BUF_IOCTL_IMPORT_SYNC_FILE`) and sends
//!   the frame without it, or with `late` on the buffer it sent last,
//!   which Teno has already committed. Not part of any real protocol.
//!
//! The production protocol is designed elsewhere; this one is only
//! fixed-size and strict enough to measure with.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use s5d_dmabuf_validate::wire::{self, FrameMsg};

pub const FRAME_MAGIC: [u8; 4] = *b"TNFR";
pub const FRAME_LEN: usize = 32;
pub const RELEASE_MAGIC: [u8; 4] = *b"TNRL";
pub const RELEASE_LEN: usize = 16;
pub const HOSTILE_MAGIC: [u8; 4] = *b"TNHF";
pub const PRESENTED_MAGIC: [u8; 4] = *b"TNPF";
pub const PRESENTED_LEN: usize = 32;
pub const REPEAT_MAGIC: [u8; 4] = *b"TNRP";
pub const FATE_PRESENTED: u32 = 1;
pub const FATE_DISCARDED: u32 = 2;
pub const FATE_DROPPED: u32 = 4;
const FLAG_FENCE: u32 = 1;
/// One more than the largest message, so an oversized one shows up as
/// `MSG_TRUNC` instead of fitting by accident.
const RECV_BUF: usize = wire::LEN + 1;
const MAX_FDS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameReady {
    pub slot: u32,
    pub seq: u64,
    pub rendered_ns: u64,
}

pub enum FromHelper {
    Buffer {
        msg: FrameMsg,
        fds: Vec<OwnedFd>,
        fds_truncated: bool,
    },
    Frame {
        frame: FrameReady,
        fence: Option<OwnedFd>,
    },
    /// S5e: show frame `seq` again.
    Repeat(u64),
}

#[derive(Debug)]
pub enum ProtoError {
    Io(rustix::io::Errno),
    Truncated,
    Unknown([u8; 4], usize),
    Wire(wire::ParseError),
    BadFrame(&'static str),
}

impl From<rustix::io::Errno> for ProtoError {
    fn from(e: rustix::io::Errno) -> Self {
        ProtoError::Io(e)
    }
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn send(sock: BorrowedFd<'_>, bytes: &[u8], fds: &[BorrowedFd<'_>]) -> Result<(), ProtoError> {
    let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut ctl = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() && !ctl.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(ProtoError::BadFrame("too many fds"));
    }
    let n = sendmsg(sock, &[IoSlice::new(bytes)], &mut ctl, SendFlags::NOSIGNAL)?;
    if n != bytes.len() {
        return Err(ProtoError::Truncated);
    }
    Ok(())
}

/// Receives one packet: its bytes, its fds (each an `OwnedFd` at once),
/// and the kernel's truncation flags. `Ok(None)` is the peer's EOF.
fn recv(
    sock: BorrowedFd<'_>,
    nonblocking: bool,
) -> Result<Option<(Vec<u8>, Vec<OwnedFd>, ReturnFlags)>, ProtoError> {
    let mut buf = [0u8; RECV_BUF];
    let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut ctl = RecvAncillaryBuffer::new(&mut space);
    let mut flags = RecvFlags::CMSG_CLOEXEC;
    if nonblocking {
        flags |= RecvFlags::DONTWAIT;
    }
    let r = recvmsg(sock, &mut [IoSliceMut::new(&mut buf)], &mut ctl, flags)?;
    let mut fds = Vec::new();
    for m in ctl.drain() {
        if let RecvAncillaryMessage::ScmRights(it) = m {
            fds.extend(it);
        }
    }
    if r.bytes == 0 && fds.is_empty() {
        return Ok(None);
    }
    Ok(Some((buf[..r.bytes].to_vec(), fds, r.flags)))
}

pub fn send_buffer(
    sock: BorrowedFd<'_>,
    msg: &FrameMsg,
    fds: &[BorrowedFd<'_>],
) -> Result<(), ProtoError> {
    send(sock, &wire::encode(msg), fds)
}

pub fn encode_frame(f: &FrameReady, has_fence: bool) -> [u8; FRAME_LEN] {
    let mut b = [0u8; FRAME_LEN];
    b[0..4].copy_from_slice(&FRAME_MAGIC);
    b[4..8].copy_from_slice(&f.slot.to_le_bytes());
    b[8..16].copy_from_slice(&f.seq.to_le_bytes());
    b[16..24].copy_from_slice(&f.rendered_ns.to_le_bytes());
    let flags = if has_fence { FLAG_FENCE } else { 0 };
    b[24..28].copy_from_slice(&flags.to_le_bytes());
    b
}

pub fn send_frame(
    sock: BorrowedFd<'_>,
    f: &FrameReady,
    fence: Option<BorrowedFd<'_>>,
) -> Result<(), ProtoError> {
    let fds: Vec<BorrowedFd<'_>> = fence.into_iter().collect();
    send(sock, &encode_frame(f, !fds.is_empty()), &fds)
}

/// Teno's side: one message from the helper. Anything malformed is an
/// error, after which Teno ends the helper session.
pub fn recv_from_helper(sock: BorrowedFd<'_>) -> Result<Option<FromHelper>, ProtoError> {
    let Some((bytes, mut fds, flags)) = recv(sock, false)? else {
        return Ok(None);
    };
    if flags.contains(ReturnFlags::TRUNC) {
        return Err(ProtoError::Truncated);
    }
    let fds_truncated = flags.contains(ReturnFlags::CTRUNC);
    let magic: [u8; 4] = bytes
        .get(..4)
        .and_then(|m| m.try_into().ok())
        .unwrap_or([0; 4]);
    match (magic, bytes.len()) {
        (wire::MAGIC, wire::LEN) => Ok(Some(FromHelper::Buffer {
            msg: wire::parse(&bytes).map_err(ProtoError::Wire)?,
            fds,
            fds_truncated,
        })),
        (FRAME_MAGIC, FRAME_LEN) => {
            let flags = u32_at(&bytes, 24);
            if flags & !FLAG_FENCE != 0 || bytes[28..].iter().any(|&b| b != 0) {
                return Err(ProtoError::BadFrame("non-zero flags or padding"));
            }
            let want = usize::from(flags & FLAG_FENCE != 0);
            if fds.len() != want || fds_truncated {
                return Err(ProtoError::BadFrame("fence fd count"));
            }
            Ok(Some(FromHelper::Frame {
                frame: FrameReady {
                    slot: u32_at(&bytes, 4),
                    seq: u64_at(&bytes, 8),
                    rendered_ns: u64_at(&bytes, 16),
                },
                fence: fds.pop(),
            }))
        }
        (REPEAT_MAGIC, RELEASE_LEN) if fds.is_empty() => {
            Ok(Some(FromHelper::Repeat(u64_at(&bytes, 8))))
        }
        (m, n) => Err(ProtoError::Unknown(m, n)),
    }
}

pub fn send_repeat(sock: BorrowedFd<'_>, seq: u64) -> Result<(), ProtoError> {
    let mut b = [0u8; RELEASE_LEN];
    b[0..4].copy_from_slice(&REPEAT_MAGIC);
    b[8..16].copy_from_slice(&seq.to_le_bytes());
    send(sock, &b, &[])
}

/// S5e: what became of a frame the helper sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Presented {
    pub fate: u32,
    pub seq: u64,
    pub presented_ns: u64,
    pub refresh_ns: u32,
}

pub fn send_presented(sock: BorrowedFd<'_>, p: &Presented) -> Result<(), ProtoError> {
    let mut b = [0u8; PRESENTED_LEN];
    b[0..4].copy_from_slice(&PRESENTED_MAGIC);
    b[4..8].copy_from_slice(&p.fate.to_le_bytes());
    b[8..16].copy_from_slice(&p.seq.to_le_bytes());
    b[16..24].copy_from_slice(&p.presented_ns.to_le_bytes());
    b[24..28].copy_from_slice(&p.refresh_ns.to_le_bytes());
    send(sock, &b, &[])
}

pub fn send_release(sock: BorrowedFd<'_>, slot: u32, seq: u64) -> Result<(), ProtoError> {
    let mut b = [0u8; RELEASE_LEN];
    b[0..4].copy_from_slice(&RELEASE_MAGIC);
    b[4..8].copy_from_slice(&slot.to_le_bytes());
    b[8..16].copy_from_slice(&seq.to_le_bytes());
    send(sock, &b, &[])
}

/// The helper's side: one release, if one is waiting (`nonblocking`) or
/// once one arrives. `Ok(None)` with `nonblocking` means nothing
/// waiting; `Err(Io(EPIPE))`-like errors and EOF end the helper.
pub enum Release {
    Slot(u32, u64),
    /// Test hook: make a buffer not ready for this many ms.
    Hostile {
        ms: u32,
        mode: HostileMode,
    },
    /// S5e: a frame's fate.
    Presented(Presented),
    Nothing,
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostileMode {
    /// On a new frame, sent without a fence.
    Next,
    /// On the buffer last sent, already committed.
    Late,
    /// On a normal frame, this many µs after sending it: a race against
    /// Teno's readiness check.
    Race(u32),
}

pub fn recv_release(sock: BorrowedFd<'_>, nonblocking: bool) -> Result<Release, ProtoError> {
    match recv(sock, nonblocking) {
        Err(ProtoError::Io(rustix::io::Errno::AGAIN)) => Ok(Release::Nothing),
        Err(e) => Err(e),
        Ok(None) => Ok(Release::Eof),
        Ok(Some((b, fds, flags))) => {
            if flags.contains(ReturnFlags::TRUNC) || !fds.is_empty() {
                return Err(ProtoError::Truncated);
            }
            if b.len() == RELEASE_LEN && b[0..4] == HOSTILE_MAGIC {
                let mode = match u32_at(&b, 8) {
                    0 => HostileMode::Next,
                    1 => HostileMode::Late,
                    2 => HostileMode::Race(u32_at(&b, 12)),
                    _ => return Err(ProtoError::BadFrame("hostile mode")),
                };
                return Ok(Release::Hostile {
                    ms: u32_at(&b, 4),
                    mode,
                });
            }
            if b.len() == PRESENTED_LEN && b[0..4] == PRESENTED_MAGIC {
                return Ok(Release::Presented(Presented {
                    fate: u32_at(&b, 4),
                    seq: u64_at(&b, 8),
                    presented_ns: u64_at(&b, 16),
                    refresh_ns: u32_at(&b, 24),
                }));
            }
            if b.len() != RELEASE_LEN || b[0..4] != RELEASE_MAGIC {
                return Err(ProtoError::Unknown(
                    b.get(..4).and_then(|m| m.try_into().ok()).unwrap_or([0; 4]),
                    b.len(),
                ));
            }
            Ok(Release::Slot(u32_at(&b, 4), u64_at(&b, 8)))
        }
    }
}

pub fn send_hostile(sock: BorrowedFd<'_>, ms: u32, mode: HostileMode) -> Result<(), ProtoError> {
    let (m, us) = match mode {
        HostileMode::Next => (0u32, 0u32),
        HostileMode::Late => (1, 0),
        HostileMode::Race(us) => (2, us),
    };
    let mut b = [0u8; RELEASE_LEN];
    b[0..4].copy_from_slice(&HOSTILE_MAGIC);
    b[4..8].copy_from_slice(&ms.to_le_bytes());
    b[8..12].copy_from_slice(&m.to_le_bytes());
    b[12..16].copy_from_slice(&us.to_le_bytes());
    send(sock, &b, &[])
}

pub fn monotonic_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};

    fn pair() -> (OwnedFd, OwnedFd) {
        socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap()
    }

    #[test]
    fn frame_and_release_round_trip() {
        let (a, b) = pair();
        let fence = rustix::fs::memfd_create("fence", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let f = FrameReady {
            slot: 2,
            seq: 77,
            rendered_ns: 123_456,
        };
        send_frame(a.as_fd(), &f, Some(fence.as_fd())).unwrap();
        match recv_from_helper(b.as_fd()).unwrap() {
            Some(FromHelper::Frame { frame, fence }) => {
                assert_eq!(frame, f);
                assert!(fence.is_some());
            }
            _ => panic!("not a frame"),
        }
        send_release(b.as_fd(), 2, 77).unwrap();
        assert!(matches!(
            recv_release(a.as_fd(), true).unwrap(),
            Release::Slot(2, 77)
        ));
        assert!(matches!(
            recv_release(a.as_fd(), true).unwrap(),
            Release::Nothing
        ));
        send_hostile(b.as_fd(), 3000, HostileMode::Late).unwrap();
        assert!(matches!(
            recv_release(a.as_fd(), true).unwrap(),
            Release::Hostile {
                ms: 3000,
                mode: HostileMode::Late
            }
        ));
        send_hostile(b.as_fd(), 5, HostileMode::Race(700)).unwrap();
        assert!(matches!(
            recv_release(a.as_fd(), true).unwrap(),
            Release::Hostile {
                ms: 5,
                mode: HostileMode::Race(700)
            }
        ));
        drop(b);
        assert!(matches!(
            recv_release(a.as_fd(), false).unwrap(),
            Release::Eof
        ));
    }

    #[test]
    fn rejects_fence_flag_without_fd_and_oversized() {
        let (a, b) = pair();
        let f = FrameReady {
            slot: 0,
            seq: 1,
            rendered_ns: 0,
        };
        // Claims a fence, sends none.
        send(a.as_fd(), &encode_frame(&f, true), &[]).unwrap();
        assert!(recv_from_helper(b.as_fd()).is_err());
        // One byte more than any message.
        send(a.as_fd(), &[0u8; RECV_BUF + 1], &[]).unwrap();
        assert!(matches!(
            recv_from_helper(b.as_fd()),
            Err(ProtoError::Truncated)
        ));
        // Unknown magic of a valid length.
        send(a.as_fd(), &[0u8; FRAME_LEN], &[]).unwrap();
        assert!(matches!(
            recv_from_helper(b.as_fd()),
            Err(ProtoError::Unknown(..))
        ));
    }
}
