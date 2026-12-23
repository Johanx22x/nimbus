// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The channel over a real socketpair, with memfds standing in for
//! dmabufs: no GPU and no compositor involved. `live_dmabuf` (ignored)
//! takes real dmabufs from `tests/live_dmabuf.py`.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::time::Duration;

use frame::channel::{self, ChannelError, HelperEnd, TenoEnd, fd_facts};
use frame::validate::{AB24, DMA_BUF_MAGIC, MOD_LINEAR};
use frame::wire::{MAX_MESSAGE_LEN, MAX_PLANES};
use frame::{
    ErrorCode, FdFacts, Feedback, FileId, FormatPair, FrameReady, ParseError, Plane, ReceivedFd,
    Reject, Request, Size, ToHelper, ToTeno, Tranche, validate,
};
use rustix::fs::{MemfdFlags, fstat, ftruncate, memfd_create};
use rustix::io::{FdFlags, fcntl_getfd};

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
    (teno_end(a), HelperEnd::new(b))
}

fn teno_end(c: channel::Channel) -> TenoEnd {
    TenoEnd::new(c).expect("non-blocking")
}

/// The next message, which the test already sent.
fn recv(teno: &TenoEnd) -> Result<(ToTeno, Vec<ReceivedFd<OwnedFd>>), ChannelError> {
    teno.recv().map(|m| m.expect("a message is waiting"))
}

/// Fds open in this process (nextest runs each test in its own).
fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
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
        sequence: 3,
    }
}

fn feedback() -> Feedback {
    Feedback {
        interface_version: 5,
        main_device: 1,
        main_exporter: Some("drm".to_owned()),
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
        ToHelper::FrameReleased {
            slot: 1,
            sequence: 3,
        },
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
        let (got, fds) = recv(&teno).unwrap();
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
    let (msg, fds) = recv(&teno).unwrap();
    assert_eq!(msg, ToTeno::FrameReady(frame()));
    assert_eq!(fds.len(), 1);
    let got = &fds[0];
    assert!(same_file(got.fd().as_fd(), buffer.as_fd()));
    // A new fd in Teno's table, close-on-exec from the start.
    assert!(fcntl_getfd(got.fd()).unwrap().contains(FdFlags::CLOEXEC));
    // Its link says memfd, not dmabuf: nothing else was asked.
    assert_eq!(*got.facts(), FdFacts::for_tests(0, None, None, None));

    // A memfd is not a dmabuf: the validator refuses it.
    let ToTeno::FrameReady(f) = msg else {
        unreachable!()
    };
    let req = Request {
        size: size(),
        pool_slots: 4,
        serial: 1,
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
    let (msg, fds) = recv(&teno).unwrap();
    let ToTeno::FrameReady(f) = msg else {
        unreachable!()
    };
    // Pretend the memfd is a dmabuf of the main device.
    let st = fstat(&buffer).unwrap();
    let id = FileId {
        dev: st.st_dev,
        ino: st.st_ino,
    };
    let fds = fds
        .into_iter()
        .map(|r| {
            let facts = FdFacts::for_tests(DMA_BUF_MAGIC, Some(4096), Some("drm"), Some(id));
            ReceivedFd::for_tests(r.fd().try_clone().unwrap(), facts)
        })
        .collect();
    let req = Request {
        size: size(),
        pool_slots: 4,
        serial: 1,
    };
    let v = validate(&f, fds, false, &feedback(), &req).expect("a fitting buffer");
    assert!(same_file(v.planes()[0].fd().as_fd(), buffer.as_fd()));
    assert_eq!((v.width(), v.height(), v.slot()), (32, 32, 1));
}

#[test]
fn only_a_dmabuf_link_gets_measured() {
    // A memfd, a pipe and a socket: no fstatfs, no lseek.
    let (r, _w) = std::io::pipe().unwrap();
    let (a, _b) = channel::pair().unwrap();
    let m = memfd(12345);
    for fd in [m.as_fd(), r.as_fd(), a.as_fd()] {
        assert_eq!(fd_facts(fd), FdFacts::for_tests(0, None, None, None));
    }
}

#[test]
fn a_helper_that_never_reads_ends_the_session_and_never_blocks_teno() {
    let (teno, helper) = ends();
    let (done, finished) = std::sync::mpsc::channel();
    // Without a non-blocking end this thread would block for good; the
    // test waits for it with a deadline instead.
    let sender = std::thread::spawn(move || {
        let mut sent = 0u32;
        let r = loop {
            match teno.send(&ToHelper::FrameReleased {
                slot: 0,
                sequence: 1,
            }) {
                Ok(()) => sent += 1,
                Err(e) => break e,
            }
            if sent > 1_000_000 {
                break ChannelError::ShortSend(0);
            }
        };
        done.send((sent, r)).unwrap();
    });
    let (sent, r) = finished
        .recv_timeout(Duration::from_secs(10))
        .expect("Teno's send blocked");
    sender.join().unwrap();
    assert_eq!(r, ChannelError::PeerNotReading);
    assert!(sent > 0, "the socket took nothing at all");
    drop(helper);
}

#[test]
fn nothing_waiting_is_none_not_a_wait() {
    let (teno, helper) = ends();
    assert_eq!(teno.recv().unwrap().map(|(m, _)| m), None);
    helper.send(&ToTeno::PoolReset { serial: 1 }, &[]).unwrap();
    assert_eq!(
        teno.recv().unwrap().map(|(m, _)| m),
        Some(ToTeno::PoolReset { serial: 1 })
    );
    assert_eq!(teno.recv().unwrap().map(|(m, _)| m), None);
}

#[test]
fn received_fds_are_closed_on_every_error_path() {
    let (a, b) = pair();
    let teno = teno_end(a);
    let fds: Vec<OwnedFd> = (0..16).map(|_| memfd(1)).collect();
    let all: Vec<BorrowedFd<'_>> = fds.iter().map(AsFd::as_fd).collect();
    let before = open_fds();
    let cases: Vec<(Vec<u8>, usize)> = vec![
        // Truncated fds, wrong count for a frame, fds on a message with
        // none, a parse error, a truncated message.
        (ToTeno::FrameReady(frame()).encode(), 16),
        (ToTeno::FrameReady(frame()).encode(), 3),
        (ToTeno::PoolReset { serial: 1 }.encode(), 2),
        (b"garbage".to_vec(), 2),
        (vec![0u8; MAX_MESSAGE_LEN + 2], 2),
    ];
    for (bytes, n) in cases {
        b.send_raw(&bytes, &all[..n]).unwrap();
        assert!(teno.recv().is_err());
        assert_eq!(open_fds(), before, "fds leaked after {n} fds");
    }
    // A rejected frame closes its fds too.
    b.send_raw(&ToTeno::FrameReady(frame()).encode(), &all[..1])
        .unwrap();
    let (msg, got) = recv(&teno).unwrap();
    assert_eq!(open_fds(), before + 1);
    let ToTeno::FrameReady(f) = msg else {
        unreachable!()
    };
    let req = Request {
        size: size(),
        pool_slots: 4,
        serial: 1,
    };
    assert!(validate(&f, got, false, &feedback(), &req).is_err());
    assert_eq!(open_fds(), before);
}

/// Real dmabufs from `tests/live_dmabuf.py`, which allocates them (GBM on
/// the NVIDIA render node, and a udmabuf) and sends each as a frame over
/// a socket at `FRAME_LIVE_SOCKET`, with the exporter expected in
/// `FRAME_LIVE_EXPECT` (`name:size,name:size`). Ignored: it needs that
/// peer and the hardware.
#[test]
#[ignore = "needs tests/live_dmabuf.py and a GPU"]
fn live_dmabuf() {
    use rustix::net::{
        AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with,
    };
    let path = std::env::var("FRAME_LIVE_SOCKET").expect("FRAME_LIVE_SOCKET");
    let expect = std::env::var("FRAME_LIVE_EXPECT").expect("FRAME_LIVE_EXPECT");
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    connect(&fd, &SocketAddrUnix::new(path.as_str()).unwrap()).unwrap();
    let channel = channel::Channel::from_fd(fd);
    rustix::net::sockopt::set_socket_timeout(
        &channel,
        rustix::net::sockopt::Timeout::Recv,
        Some(Duration::from_secs(10)),
    )
    .unwrap();
    for want in expect.split(',') {
        let (exporter, size) = want.split_once(':').unwrap();
        let size: u64 = size.parse().unwrap();
        // Blocking here (the peer sends when it is ready); TenoEnd's own
        // non-blocking receive is tested above.
        let received = channel.recv_raw().unwrap();
        assert_eq!(ToTeno::parse(&received.bytes).map(|m| m.fd_count()), Ok(1));
        let fd = &received.fds[0];
        let link = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).unwrap();
        eprintln!("{want}: link {}", link.display());
        let facts = fd_facts(fd.as_fd());
        eprintln!("{want}: {facts:?}");
        assert_eq!(facts.fs_magic(), DMA_BUF_MAGIC);
        assert_eq!(facts.exporter(), Some(exporter));
        assert_eq!(facts.size(), Some(size));
        assert!(facts.id().is_some());
    }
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
    let teno2 = teno_end(a);
    b.send_raw(&ToTeno::FrameReady(f).encode(), &borrowed)
        .unwrap();
    assert_eq!(
        recv(&teno2).unwrap_err(),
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
        recv(&teno2).unwrap_err(),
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
    let teno = teno_end(a);
    b.send_raw(&vec![0u8; MAX_MESSAGE_LEN + 2], &[]).unwrap();
    assert_eq!(
        recv(&teno).unwrap_err(),
        ChannelError::Truncated {
            data: true,
            control: false
        }
    );
    // One byte longer than the longest message is still seen whole, and
    // fails to parse.
    b.send_raw(&vec![0u8; MAX_MESSAGE_LEN + 1], &[]).unwrap();
    assert_eq!(
        recv(&teno).unwrap_err(),
        ChannelError::Parse(ParseError::BadMagic)
    );
}

#[test]
fn fds_on_a_message_without_fds_end_the_session() {
    let (a, b) = pair();
    let teno = teno_end(a);
    let stray = memfd(1);
    b.send_raw(&ToTeno::PoolReset { serial: 1 }.encode(), &[stray.as_fd()])
        .unwrap();
    assert_eq!(
        recv(&teno).unwrap_err(),
        ChannelError::UnexpectedFds {
            expected: 0,
            got: 1
        }
    );
    // A frame with fewer fds than planes, too.
    b.send_raw(&ToTeno::FrameReady(frame()).encode(), &[])
        .unwrap();
    assert_eq!(
        recv(&teno).unwrap_err(),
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
    let teno = teno_end(a);
    b.send_raw(b"hello", &[]).unwrap();
    assert_eq!(
        recv(&teno).unwrap_err(),
        ChannelError::Parse(ParseError::TooShort(5))
    );
    b.send_raw(&ToHelper::Shutdown.encode(), &[]).unwrap();
    assert_eq!(
        recv(&teno).unwrap_err(),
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
        ChannelError::PeerNotReading,
        ChannelError::Io(rustix::io::Errno::PIPE),
    ] {
        assert_ne!(e.to_string(), "");
    }
}

#[test]
fn a_closed_peer_is_an_error_not_a_signal() {
    let (teno, helper) = ends();
    drop(helper);
    assert_eq!(recv(&teno).unwrap_err(), ChannelError::Closed);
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
