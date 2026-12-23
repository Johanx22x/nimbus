// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;
use std::time::Duration;

use frame::channel::{Channel, HelperEnd};
use frame::validate::{AB24, DMA_BUF_MAGIC, MOD_LINEAR};
use frame::{FdFacts, FormatPair, FrameReady, Plane, Tranche};

use super::*;

const MAIN: u64 = 0xe280;
const SIZE: Size = Size {
    width: 64,
    height: 32,
};

fn feedback() -> Feedback {
    Feedback {
        interface_version: 4,
        main_device: MAIN,
        tranches: vec![Tranche {
            target_device: MAIN,
            pairs: vec![FormatPair {
                fourcc: AB24,
                modifier: MOD_LINEAR,
            }],
        }],
    }
}

fn frame(slot: u32, width: u32) -> FrameReady {
    let mut planes = [Plane::default(); 4];
    planes[0] = Plane {
        offset: 0,
        stride: width * 4,
    };
    FrameReady {
        slot,
        size: Size {
            width,
            height: SIZE.height,
        },
        fourcc: AB24,
        modifier: MOD_LINEAR,
        n_planes: 1,
        planes,
        pts_ns: 0,
        duration_ns: 0,
    }
}

/// One fd of `magic` big enough for the frame.
fn fd(magic: u64) -> Vec<ReceivedFd<()>> {
    vec![ReceivedFd {
        fd: (),
        facts: FdFacts {
            fs_magic: magic,
            size: Some(1 << 20),
        },
    }]
}

fn hello(pool_slots: u32) -> ToTeno {
    ToTeno::Hello {
        version: VERSION,
        pool_slots,
    }
}

/// A session past its hello and the pool reset for `SIZE`.
fn running() -> Session {
    let mut s = Session::new(feedback(), SIZE);
    let steps = s.receive::<()>(hello(3), vec![]);
    let [
        Step::Send(ToHelper::Formats(list)),
        Step::Send(ToHelper::SetSize { serial, size }),
    ] = steps.as_slice()
    else {
        panic!("{steps:?}");
    };
    assert_eq!(list.pairs(), feedback().tranches[0].pairs.as_slice());
    assert_eq!(list.main_device(), MAIN);
    assert_eq!((*serial, *size), (1, SIZE));
    assert!(matches!(
        s.receive::<()>(ToTeno::PoolReset { serial: 1 }, vec![])
            .as_slice(),
        [Step::Reset]
    ));
    s
}

#[test]
fn the_session_starts_with_hello_then_formats_and_size() {
    assert_eq!(
        Session::start(),
        ToHelper::Hello {
            min_version: VERSION,
            max_version: VERSION
        }
    );
    let _ = running();
}

#[test]
fn a_hello_teno_does_not_speak_ends_the_session() {
    for bad in [
        ToTeno::Hello {
            version: VERSION + 1,
            pool_slots: 3,
        },
        hello(0),
        hello(MAX_SLOTS + 1),
        ToTeno::PoolReset { serial: 1 },
        ToTeno::FrameReady(frame(0, 64)),
    ] {
        let mut s = Session::new(feedback(), SIZE);
        let steps = s.receive::<()>(bad.clone(), vec![]);
        assert!(
            matches!(
                steps.as_slice(),
                [Step::Notice(FrameNotice::Ended(SessionEnd::Protocol))]
            ),
            "{bad:?}: {steps:?}"
        );
        assert!(s.ended());
        assert!(s.receive::<()>(hello(3), vec![]).is_empty());
    }
    let mut s = running();
    assert!(matches!(
        s.receive::<()>(hello(3), vec![]).as_slice(),
        [Step::Notice(FrameNotice::Ended(SessionEnd::Protocol))]
    ));
}

#[test]
fn a_frame_is_checked_and_the_first_reports_its_format() {
    let mut s = running();
    let steps = s.receive(ToTeno::FrameReady(frame(1, 64)), fd(DMA_BUF_MAGIC));
    let [
        Step::Notice(FrameNotice::Format { fourcc, modifier }),
        Step::Frame(valid),
    ] = steps.as_slice()
    else {
        panic!("{steps:?}");
    };
    assert_eq!((*fourcc, *modifier), (AB24, MOD_LINEAR));
    assert_eq!(valid.slot(), 1);
    // The report comes once.
    let steps = s.receive(ToTeno::FrameReady(frame(2, 64)), fd(DMA_BUF_MAGIC));
    assert!(matches!(steps.as_slice(), [Step::Frame(_)]), "{steps:?}");
}

#[test]
fn a_rejected_frame_hands_its_slot_back_and_too_many_end_the_session() {
    let mut s = running();
    // Not a dmabuf.
    for _ in 1..MAX_REJECTS {
        let steps = s.receive(ToTeno::FrameReady(frame(2, 64)), fd(0x0102_1994));
        assert!(matches!(steps.as_slice(), [Step::Release(2)]), "{steps:?}");
    }
    // An accepted frame starts the count again.
    let steps = s.receive(ToTeno::FrameReady(frame(2, 64)), fd(DMA_BUF_MAGIC));
    assert!(matches!(
        steps.as_slice(),
        [Step::Notice(_), Step::Frame(_)]
    ));
    for _ in 1..MAX_REJECTS {
        // A slot outside the pool has nothing to hand back.
        let steps = s.receive(ToTeno::FrameReady(frame(3, 64)), fd(DMA_BUF_MAGIC));
        assert!(steps.is_empty(), "{steps:?}");
    }
    let steps = s.receive(ToTeno::FrameReady(frame(3, 64)), fd(DMA_BUF_MAGIC));
    assert!(
        matches!(
            steps.as_slice(),
            [Step::Notice(FrameNotice::Ended(SessionEnd::Rejected(
                Reject::SlotOutOfRange(3)
            )))]
        ),
        "{steps:?}"
    );
    assert!(s.ended());
}

#[test]
fn frames_are_held_to_the_size_the_helper_acknowledged() {
    // Before any pool reset, no frame passes.
    let mut s = Session::new(feedback(), SIZE);
    let _ = s.receive::<()>(hello(3), vec![]);
    let steps = s.receive(ToTeno::FrameReady(frame(0, 64)), fd(DMA_BUF_MAGIC));
    assert!(matches!(steps.as_slice(), [Step::Release(0)]), "{steps:?}");
    // A reset for an older request does not count.
    assert!(
        s.receive::<()>(ToTeno::PoolReset { serial: 9 }, vec![])
            .is_empty()
    );
    let steps = s.receive(ToTeno::FrameReady(frame(0, 64)), fd(DMA_BUF_MAGIC));
    assert!(matches!(steps.as_slice(), [Step::Release(0)]), "{steps:?}");
    // After the right one, a frame of another size is still refused.
    let _ = s.receive::<()>(ToTeno::PoolReset { serial: 1 }, vec![]);
    let steps = s.receive(ToTeno::FrameReady(frame(0, 32)), fd(DMA_BUF_MAGIC));
    assert!(matches!(steps.as_slice(), [Step::Release(0)]), "{steps:?}");
    let steps = s.receive(ToTeno::FrameReady(frame(0, 64)), fd(DMA_BUF_MAGIC));
    assert!(matches!(
        steps.as_slice(),
        [Step::Notice(_), Step::Frame(_)]
    ));
}

#[test]
fn an_error_from_the_helper_ends_the_session() {
    let error = ToTeno::Error {
        code: ErrorCode::NoUsableFormat,
        detail: 0,
    };
    let mut s = running();
    assert!(matches!(
        s.receive::<()>(error.clone(), vec![]).as_slice(),
        [Step::Notice(FrameNotice::Ended(SessionEnd::Helper(
            ErrorCode::NoUsableFormat
        )))]
    ));
    // Even before the hello (a helper whose GPU failed says so at once).
    let mut s = Session::new(feedback(), SIZE);
    assert!(matches!(
        s.receive::<()>(error, vec![]).as_slice(),
        [Step::Notice(FrameNotice::Ended(SessionEnd::Helper(_)))]
    ));
    assert!(s.lost::<()>(SessionEnd::Closed).is_empty(), "ended once");
}

/// A sink that keeps what it was given.
struct Keep {
    frames: Vec<(u32, FrameRelease)>,
    resets: u32,
}

impl FrameSink for Keep {
    fn feedback(&self) -> Feedback {
        feedback()
    }
    fn size(&self) -> Size {
        SIZE
    }
    fn frame(&mut self, frame: ValidatedFrame<OwnedFd>, release: FrameRelease) {
        self.frames.push((frame.slot(), release));
    }
    fn reset(&mut self) {
        self.resets += 1;
    }
}

fn ends() -> (OwnedFd, HelperEnd) {
    let (a, b) = rustix::net::socketpair(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::SEQPACKET,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    (a, HelperEnd::new(Channel::from_fd(b)))
}

fn memfd() -> OwnedFd {
    let fd = rustix::fs::memfd_create("frame", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&fd, 1 << 20).unwrap();
    fd
}

#[test]
fn the_thread_speaks_the_protocol_over_a_socket_and_hands_back_what_it_drops() {
    let (teno, helper) = ends();
    let notices = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        let notices = &notices;
        let teno_side = scope.spawn(move || {
            let mut sink = Keep {
                frames: Vec::new(),
                resets: 0,
            };
            run(teno, &mut sink, &|n| notices.lock().unwrap().push(n));
            sink
        });
        assert_eq!(helper.recv().unwrap(), Session::start());
        helper.send(&hello(3), &[]).unwrap();
        assert!(matches!(helper.recv().unwrap(), ToHelper::Formats(_)));
        assert!(matches!(
            helper.recv().unwrap(),
            ToHelper::SetSize { serial: 1, .. }
        ));
        helper.send(&ToTeno::PoolReset { serial: 1 }, &[]).unwrap();
        // A memfd is not a dmabuf: rejected, and the slot comes back.
        let fd = memfd();
        helper
            .send(&ToTeno::FrameReady(frame(2, 64)), &[fd.as_fd()])
            .unwrap();
        assert_eq!(helper.recv().unwrap(), ToHelper::FrameReleased { slot: 2 });
        drop(helper);
        let sink = teno_side.join().unwrap();
        assert_eq!(sink.resets, 1);
        assert!(sink.frames.is_empty());
    });
    assert_eq!(
        notices.into_inner().unwrap(),
        [FrameNotice::Ended(SessionEnd::Closed)]
    );
}

#[test]
fn a_release_is_sent_once_whether_called_or_dropped() {
    let (teno, helper) = ends();
    let end = Arc::new(TenoEnd::new(Channel::from_fd(teno)));
    let release = |slot| FrameRelease {
        end: Arc::clone(&end),
        slot,
        done: false,
    };
    let first = release(1);
    assert_eq!(first.slot(), 1);
    first.release();
    drop(release(2));
    assert_eq!(helper.recv().unwrap(), ToHelper::FrameReleased { slot: 1 });
    assert_eq!(helper.recv().unwrap(), ToHelper::FrameReleased { slot: 2 });
    // Nothing more: each went once.
    rustix::net::sockopt::set_socket_timeout(
        &helper,
        rustix::net::sockopt::Timeout::Recv,
        Some(Duration::from_millis(50)),
    )
    .unwrap();
    assert!(helper.recv().is_err());
}
