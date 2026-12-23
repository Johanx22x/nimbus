// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The channel over a real socketpair, with memfds standing in for
//! dmabufs: no GPU and no compositor involved.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::Duration;

use frame::channel::{self, ChannelError, HelperEnd, TenoEnd, fd_facts};
use frame::validate::{AB24, DMA_BUF_MAGIC, MOD_LINEAR};
use frame::wire::{MAX_MESSAGE_LEN, MAX_PLANES};
use frame::{
    ErrorCode, FdFacts, Feedback, FormatPair, FrameReady, ParseError, Plane, ReceivedFd, Reject,
    Request, Size, ToHelper, ToTeno, Tranche, validate,
};
use rustix::fs::{MemfdFlags, fstat, ftruncate, memfd_create};
use rustix::io::{FdFlags, fcntl_getfd};

/// tmpfs's `f_type`, where memfds live.
const TMPFS_MAGIC: u64 = 0x0102_1994;

/// A pair whose receives give up after a few seconds, so that a message
/// that never comes fails the test instead of hanging it.
fn pair() -> (channel::Channel, channel::Channel) {
    let (a, b) = channel::pair().expect("socketpair");
    for end in [&a, &b] {
        rustix::net::sockopt::set_socket_timeout(
            end,
            rustix::net::sockopt::Timeout::Recv,
            Some(Duration::from_secs(5)),
        )
        .unwrap();
    }
    (a, b)
}

fn ends() -> (TenoEnd, HelperEnd) {
    let (a, b) = pair();
    (TenoEnd::new(a), HelperEnd::new(b))
}

fn memfd(len: u64) -> OwnedFd {
    let fd = memfd_create("frame-test", MemfdFlags::CLOEXEC).expect("memfd");
    ftruncate(&fd, len).expect("ftruncate");
    fd
}

fn size() -> Size {
    Size {
        width: 32,
        height: 32,
    }
}

fn frame() -> FrameReady {
    let mut planes = [Plane::default(); MAX_PLANES];
    planes[0] = Plane {
        offset: 0,
        stride: 128,
    };
    FrameReady {
        slot: 1,
        size: size(),
        fourcc: AB24,
        modifier: MOD_LINEAR,
        n_planes: 1,
        planes,
        pts_ns: 1,
        duration_ns: 2,
    }
}

fn feedback() -> Feedback {
    Feedback {
        interface_version: 5,
        main_device: 1,
        tranches: vec![Tranche {
            target_device: 1,
            pairs: vec![FormatPair {
                fourcc: AB24,
                modifier: MOD_LINEAR,
            }],
        }],
    }
}

fn same_file(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> bool {
    let (a, b) = (fstat(a).unwrap(), fstat(b).unwrap());
    (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
}

#[test]
fn every_message_crosses_both_ways() {
    let (teno, helper) = ends();
    for m in [
        ToHelper::Hello {
            min_version: 1,
            max_version: 1,
        },
        ToHelper::SetSize {
            serial: 1,
            size: size(),
        },
        ToHelper::Formats(frame::FormatList::from_feedback(&feedback())),
        ToHelper::FrameReleased { slot: 1 },
        ToHelper::Shutdown,
    ] {
        teno.send(&m).unwrap();
        assert_eq!(helper.recv(), Ok(m));
    }
    for m in [
        ToTeno::Hello {
            version: 1,
            pool_slots: 2,
        },
        ToTeno::PoolReset { serial: 1 },
        ToTeno::Error {
            code: ErrorCode::Render,
            detail: 5,
        },
    ] {
        helper.send(&m, &[]).unwrap();
        let (got, fds) = teno.recv().unwrap();
        assert_eq!(got, m);
        assert!(fds.is_empty());
    }
}

#[test]
fn a_frame_brings_its_fd_close_on_exec_with_facts_teno_gathered() {
    let (teno, helper) = ends();
    let buffer = memfd(4096);
    helper
        .send(&ToTeno::FrameReady(frame()), &[buffer.as_fd()])
        .unwrap();
    let (msg, fds) = teno.recv().unwrap();
    assert_eq!(msg, ToTeno::FrameReady(frame()));
    assert_eq!(fds.len(), 1);
    let got = &fds[0];
    assert!(same_file(got.fd.as_fd(), buffer.as_fd()));
    // A new fd in Teno's table, close-on-exec from the start.
    assert!(fcntl_getfd(&got.fd).unwrap().contains(FdFlags::CLOEXEC));
    assert_eq!(
        got.facts,
        FdFacts {
            fs_magic: TMPFS_MAGIC,
            size: Some(4096)
        }
    );

    // A memfd is not a dmabuf: the validator refuses it.
    let ToTeno::FrameReady(f) = msg else {
        unreachable!()
    };
    let req = Request {
        size: size(),
        pool_slots: 4,
    };
    let r = validate(&f, fds, false, &feedback(), &req);
    assert_eq!(r.unwrap_err(), Reject::NotDmabuf { plane: 0 });
}

#[test]
fn the_validated_frame_carries_the_fd_that_was_checked() {
    let (teno, helper) = ends();
    let buffer = memfd(4096);
    helper
        .send(&ToTeno::FrameReady(frame()), &[buffer.as_fd()])
        .unwrap();
    let (msg, fds) = teno.recv().unwrap();
    let ToTeno::FrameReady(f) = msg else {
        unreachable!()
    };
    // Pretend the memfd is a dmabuf, keeping the size Teno measured.
    let fds = fds
        .into_iter()
        .map(|r| ReceivedFd {
            facts: FdFacts {
                fs_magic: DMA_BUF_MAGIC,
                ..r.facts
            },
            fd: r.fd,
        })
        .collect();
    let req = Request {
        size: size(),
        pool_slots: 4,
    };
    let v = validate(&f, fds, false, &feedback(), &req).expect("a fitting buffer");
    assert!(same_file(v.planes()[0].fd().as_fd(), buffer.as_fd()));
    assert_eq!((v.width(), v.height(), v.slot()), (32, 32, 1));
}

#[test]
fn fd_facts_measure_the_size_and_rewind() {
    let fd = memfd(12345);
    rustix::fs::seek(&fd, rustix::fs::SeekFrom::Start(7)).unwrap();
    assert_eq!(
        fd_facts(fd.as_fd()),
        FdFacts {
            fs_magic: TMPFS_MAGIC,
            size: Some(12345)
        }
    );
    assert_eq!(
        rustix::fs::seek(&fd, rustix::fs::SeekFrom::Current(0)).unwrap(),
        0
    );
    // A socket cannot seek: no size.
    let (a, _b) = channel::pair().unwrap();
    assert_eq!(fd_facts(a.as_fd()).size, None);
}

#[test]
fn more_fds_than_any_message_carries_end_the_session() {
    let (teno, helper) = ends();
    let fds: Vec<OwnedFd> = (0..=MAX_PLANES).map(|_| memfd(1)).collect();
    let borrowed: Vec<BorrowedFd<'_>> = fds.iter().map(AsFd::as_fd).collect();
    let mut f = frame();
    f.n_planes = 4;
    // The helper's end refuses to send it...
    assert_eq!(
        helper.send(&ToTeno::FrameReady(f), &borrowed),
        Err(ChannelError::UnexpectedFds {
            expected: 4,
            got: 5
        })
    );
    // ...and a hostile helper that sends it anyway is cut off: five fds
    // may still fit the control buffer's alignment slack, and then the
    // count is wrong for the message...
    let (a, b) = pair();
    let teno2 = TenoEnd::new(a);
    b.send_raw(&ToTeno::FrameReady(f).encode(), &borrowed)
        .unwrap();
    assert_eq!(
        teno2.recv().unwrap_err(),
        ChannelError::UnexpectedFds {
            expected: 4,
            got: 5
        }
    );
    // ...and sixteen do not fit: the kernel truncates them (MSG_CTRUNC).
    let many: Vec<OwnedFd> = (0..16).map(|_| memfd(1)).collect();
    let many: Vec<BorrowedFd<'_>> = many.iter().map(AsFd::as_fd).collect();
    b.send_raw(&ToTeno::FrameReady(f).encode(), &many).unwrap();
    assert_eq!(
        teno2.recv().unwrap_err(),
        ChannelError::Truncated {
            data: false,
            control: true
        }
    );
    drop(teno);
}

#[test]
fn a_message_longer_than_any_ends_the_session() {
    let (a, b) = pair();
    let teno = TenoEnd::new(a);
    b.send_raw(&vec![0u8; MAX_MESSAGE_LEN + 2], &[]).unwrap();
    assert_eq!(
        teno.recv().unwrap_err(),
        ChannelError::Truncated {
            data: true,
            control: false
        }
    );
    // One byte longer than the longest message is still seen whole, and
    // fails to parse.
    b.send_raw(&vec![0u8; MAX_MESSAGE_LEN + 1], &[]).unwrap();
    assert_eq!(
        teno.recv().unwrap_err(),
        ChannelError::Parse(ParseError::BadMagic)
    );
}

#[test]
fn fds_on_a_message_without_fds_end_the_session() {
    let (a, b) = pair();
    let teno = TenoEnd::new(a);
    let stray = memfd(1);
    b.send_raw(&ToTeno::PoolReset { serial: 1 }.encode(), &[stray.as_fd()])
        .unwrap();
    assert_eq!(
        teno.recv().unwrap_err(),
        ChannelError::UnexpectedFds {
            expected: 0,
            got: 1
        }
    );
    // A frame with fewer fds than planes, too.
    b.send_raw(&ToTeno::FrameReady(frame()).encode(), &[])
        .unwrap();
    assert_eq!(
        teno.recv().unwrap_err(),
        ChannelError::UnexpectedFds {
            expected: 1,
            got: 0
        }
    );
    // And the helper takes no fds from Teno.
    let (c, d) = pair();
    let helper = HelperEnd::new(d);
    c.send_raw(&ToHelper::Shutdown.encode(), &[stray.as_fd()])
        .unwrap();
    assert_eq!(
        helper.recv().unwrap_err(),
        ChannelError::UnexpectedFds {
            expected: 0,
            got: 1
        }
    );
    // The helper's end refuses to attach fds to other messages.
    assert_eq!(
        helper.send(&ToTeno::PoolReset { serial: 1 }, &[stray.as_fd()]),
        Err(ChannelError::UnexpectedFds {
            expected: 0,
            got: 1
        })
    );
}

#[test]
fn garbage_and_a_reflected_message_do_not_parse() {
    let (a, b) = pair();
    let teno = TenoEnd::new(a);
    b.send_raw(b"hello", &[]).unwrap();
    assert_eq!(
        teno.recv().unwrap_err(),
        ChannelError::Parse(ParseError::TooShort(5))
    );
    b.send_raw(&ToHelper::Shutdown.encode(), &[]).unwrap();
    assert_eq!(
        teno.recv().unwrap_err(),
        ChannelError::Parse(ParseError::UnknownKind(5))
    );
}

#[test]
fn errors_say_what_went_wrong() {
    let e = ChannelError::UnexpectedFds {
        expected: 1,
        got: 3,
    }
    .to_string();
    assert!(e.contains('1') && e.contains('3'), "{e}");
    let e = ChannelError::Parse(ParseError::BadMagic).to_string();
    assert!(e.contains("BadMagic"), "{e}");
    for e in [
        ChannelError::Closed,
        ChannelError::Truncated {
            data: true,
            control: false,
        },
        ChannelError::ShortSend(3),
        ChannelError::Io(rustix::io::Errno::PIPE),
    ] {
        assert_ne!(e.to_string(), "");
    }
}

#[test]
fn a_closed_peer_is_an_error_not_a_signal() {
    let (teno, helper) = ends();
    drop(helper);
    assert_eq!(teno.recv().unwrap_err(), ChannelError::Closed);
    // MSG_NOSIGNAL: EPIPE, and this test process is still alive.
    assert_eq!(
        teno.send(&ToHelper::Shutdown),
        Err(ChannelError::Io(rustix::io::Errno::PIPE))
    );
}

#[test]
fn the_socket_is_close_on_exec_and_seqpacket() {
    let (a, _b) = channel::pair().unwrap();
    assert!(fcntl_getfd(&a).unwrap().contains(FdFlags::CLOEXEC));
    assert_eq!(
        rustix::net::sockopt::socket_type(&a).unwrap(),
        rustix::net::SocketType::SEQPACKET
    );
}
