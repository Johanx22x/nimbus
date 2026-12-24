// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;

use frame::channel::HelperEnd;
use frame::validate::{AB24, DMA_BUF_MAGIC, MOD_LINEAR};
use frame::{FdFacts, FileId, FormatPair, Plane, Tranche};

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
        main_exporter: Some("drm".to_owned()),
        tranches: vec![Tranche {
            target_device: MAIN,
            pairs: vec![FormatPair {
                fourcc: AB24,
                modifier: MOD_LINEAR,
            }],
        }],
    }
}

fn frame(slot: u32, sequence: u64, width: u32) -> FrameReady {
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
        sequence,
    }
}

/// One dmabuf of the main device's exporter, its identity by slot.
fn dmabuf(slot: u32) -> Vec<ReceivedFd<()>> {
    fd(DMA_BUF_MAGIC, slot)
}

fn fd(magic: u64, slot: u32) -> Vec<ReceivedFd<()>> {
    vec![ReceivedFd::for_tests(
        (),
        FdFacts::for_tests(
            magic,
            Some(1 << 20),
            Some("drm"),
            Some(FileId {
                dev: 1,
                ino: u64::from(slot) + 100,
            }),
        ),
    )]
}

fn hello(pool_slots: u32) -> ToTeno {
    ToTeno::Hello {
        version: VERSION,
        pool_slots,
    }
}

fn now() -> Instant {
    Instant::now()
}

/// A driver past its hello and the pool reset for `SIZE`.
fn running() -> Driver {
    let mut d = Driver::new(feedback(), SIZE);
    let steps = d.receive::<()>(hello(4), vec![], now());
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
        d.receive::<()>(ToTeno::PoolReset { serial: 1 }, vec![], now())
            .as_slice(),
        [Step::Reset]
    ));
    d
}

fn ended(steps: &[Step<()>]) -> Option<SessionEnd> {
    match steps {
        [Step::Notice(FrameNotice::Ended(why))] => Some(*why),
        _ => None,
    }
}

#[test]
fn the_session_starts_with_hello_then_formats_and_size() {
    assert_eq!(
        Driver::start(),
        ToHelper::Hello {
            min_version: VERSION,
            max_version: VERSION
        }
    );
    let _ = running();
}

#[test]
fn a_hello_teno_does_not_speak_ends_the_session() {
    let cases = [
        (
            ToTeno::Hello {
                version: VERSION + 1,
                pool_slots: 3,
            },
            SessionEnd::Protocol,
        ),
        (
            hello(0),
            SessionEnd::Session(frame::SessionError::PoolSlots(0)),
        ),
        (
            hello(5),
            SessionEnd::Session(frame::SessionError::PoolSlots(5)),
        ),
        (ToTeno::PoolReset { serial: 1 }, SessionEnd::Protocol),
        (ToTeno::FrameReady(frame(0, 1, 64)), SessionEnd::Protocol),
    ];
    for (bad, why) in cases {
        let mut d = Driver::new(feedback(), SIZE);
        let steps = d.receive::<()>(bad.clone(), vec![], now());
        assert_eq!(ended(&steps), Some(why), "{bad:?}");
        assert!(d.ended());
        assert!(d.receive::<()>(hello(3), vec![], now()).is_empty());
    }
    let mut d = running();
    assert_eq!(
        ended(&d.receive::<()>(hello(3), vec![], now())),
        Some(SessionEnd::Protocol)
    );
}

#[test]
fn a_frame_is_checked_and_the_first_reports_its_format() {
    let mut d = running();
    let steps = d.receive(ToTeno::FrameReady(frame(1, 1, 64)), dmabuf(1), now());
    let [
        Step::Notice(FrameNotice::Format { fourcc, modifier }),
        Step::Frame(valid),
    ] = steps.as_slice()
    else {
        panic!("{steps:?}");
    };
    assert_eq!((*fourcc, *modifier), (AB24, MOD_LINEAR));
    assert_eq!((valid.slot(), valid.sequence(), valid.serial()), (1, 1, 1));
    // The report comes once.
    let steps = d.receive(ToTeno::FrameReady(frame(2, 2, 64)), dmabuf(2), now());
    assert!(matches!(steps.as_slice(), [Step::Frame(_)]), "{steps:?}");
}

#[test]
fn a_rejected_frame_hands_its_slot_back_with_its_sequence() {
    let mut d = running();
    // Not a dmabuf.
    let steps = d.receive(
        ToTeno::FrameReady(frame(2, 5, 64)),
        fd(0x0102_1994, 2),
        now(),
    );
    assert!(
        matches!(
            steps.as_slice(),
            [Step::Send(ToHelper::FrameReleased {
                slot: 2,
                sequence: 5
            })]
        ),
        "{steps:?}"
    );
    // Of another size.
    let steps = d.receive(ToTeno::FrameReady(frame(2, 6, 32)), dmabuf(2), now());
    assert!(matches!(
        steps.as_slice(),
        [Step::Send(ToHelper::FrameReleased {
            slot: 2,
            sequence: 6
        })]
    ));
}

#[test]
fn too_many_rejects_end_the_session() {
    let mut d = running();
    let t = now();
    let mut last = Vec::new();
    for seq in 1..=u64::try_from(frame::session::MAX_REJECTS).unwrap() + 1 {
        last = d.receive(ToTeno::FrameReady(frame(0, seq, 32)), dmabuf(0), t);
    }
    assert_eq!(
        ended(&last),
        Some(SessionEnd::Session(frame::SessionError::TooManyRejects))
    );
}

#[test]
fn a_held_slot_is_freed_once_by_its_release() {
    let mut d = running();
    let steps = d.receive(ToTeno::FrameReady(frame(0, 1, 64)), dmabuf(0), now());
    assert!(matches!(
        steps.as_slice(),
        [Step::Notice(_), Step::Frame(_)]
    ));
    // The compositor holds slot 0: another frame there is refused, and
    // nothing is released for it (that would free the frame on screen).
    let steps = d.receive(ToTeno::FrameReady(frame(0, 2, 64)), dmabuf(0), now());
    assert!(steps.is_empty(), "{steps:?}");
    let release = Released {
        serial: 1,
        slot: 0,
        sequence: 1,
    };
    let steps = d.released::<()>(release);
    assert!(matches!(
        steps.as_slice(),
        [Step::Send(ToHelper::FrameReleased {
            slot: 0,
            sequence: 1
        })]
    ));
    // Twice: stale, nothing sent.
    assert!(d.released::<()>(release).is_empty());
    // A release from an older pool frees nothing.
    assert!(
        d.released::<()>(Released {
            serial: 0,
            ..release
        })
        .is_empty()
    );
}

#[test]
fn a_pool_reset_must_answer_the_size_asked_for() {
    let mut d = Driver::new(feedback(), SIZE);
    let _ = d.receive::<()>(hello(4), vec![], now());
    assert!(matches!(
        ended(&d.receive::<()>(ToTeno::PoolReset { serial: 9 }, vec![], now())),
        Some(SessionEnd::Session(frame::SessionError::UnexpectedSerial {
            got: 9,
            ..
        }))
    ));
    // A frame before any reset ends it too.
    let mut d = Driver::new(feedback(), SIZE);
    let _ = d.receive::<()>(hello(4), vec![], now());
    assert_eq!(
        ended(&d.receive(ToTeno::FrameReady(frame(0, 1, 64)), dmabuf(0), now())),
        Some(SessionEnd::Session(
            frame::SessionError::FrameBeforePoolReset
        ))
    );
}

#[test]
fn an_error_from_the_helper_ends_the_session() {
    let error = ToTeno::Error {
        code: ErrorCode::NoUsableFormat,
        detail: 0,
    };
    let mut d = running();
    assert_eq!(
        ended(&d.receive::<()>(error.clone(), vec![], now())),
        Some(SessionEnd::Helper(ErrorCode::NoUsableFormat))
    );
    // Even before the hello (a helper whose GPU failed says so at once).
    let mut d = Driver::new(feedback(), SIZE);
    assert_eq!(
        ended(&d.receive::<()>(error, vec![], now())),
        Some(SessionEnd::Helper(ErrorCode::NoUsableFormat))
    );
    assert!(d.lost::<()>(SessionEnd::Closed).is_empty(), "ended once");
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
            let greeted = greet(teno, std::time::Duration::from_secs(5)).unwrap();
            run(greeted, &mut sink, &|n| notices.lock().unwrap().push(n));
            sink
        });
        assert_eq!(helper.recv().unwrap(), Driver::start());
        helper.send(&hello(4), &[]).unwrap();
        assert!(matches!(helper.recv().unwrap(), ToHelper::Formats(_)));
        assert!(matches!(
            helper.recv().unwrap(),
            ToHelper::SetSize { serial: 1, .. }
        ));
        helper.send(&ToTeno::PoolReset { serial: 1 }, &[]).unwrap();
        // A memfd is not a dmabuf: rejected, and the slot comes back.
        let fd = memfd();
        helper
            .send(&ToTeno::FrameReady(frame(2, 7, 64)), &[fd.as_fd()])
            .unwrap();
        assert_eq!(
            helper.recv().unwrap(),
            ToHelper::FrameReleased {
                slot: 2,
                sequence: 7
            }
        );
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
fn a_frames_fate_is_reported_once_and_only_in_its_pool() {
    let mut d = running();
    let _ = d.receive(ToTeno::FrameReady(frame(0, 1, 64)), dmabuf(0), now());
    let shown = Fate::Presented { time_ns: 7 };
    let f = Released {
        serial: 1,
        slot: 0,
        sequence: 1,
    };
    assert!(matches!(
        d.presented::<()>(f, shown).as_slice(),
        [Step::Send(ToHelper::FramePresented {
            serial: 1,
            slot: 0,
            sequence: 1,
            fate: Fate::Presented { time_ns: 7 }
        })]
    ));
    // Once.
    assert!(d.presented::<()>(f, Fate::NotShown).is_empty());
    // Not for one never accepted.
    assert!(
        d.presented::<()>(Released { sequence: 2, ..f }, shown)
            .is_empty()
    );
    // A frame accepted before a pool reset gets none after it.
    let _ = d.receive(ToTeno::FrameReady(frame(1, 2, 64)), dmabuf(1), now());
    let old = Released {
        serial: 1,
        slot: 1,
        sequence: 2,
    };
    let next = d.session.as_mut().unwrap().set_size(SIZE);
    assert!(matches!(next, Some(ToHelper::SetSize { serial: 2, .. })));
    assert!(matches!(
        d.receive::<()>(ToTeno::PoolReset { serial: 2 }, vec![], now())
            .as_slice(),
        [Step::Reset]
    ));
    assert!(d.presented::<()>(old, shown).is_empty());
    assert!(
        d.presented::<()>(Released { serial: 2, ..old }, shown)
            .is_empty()
    );
    // Not even when the new pool's frame in that slot has its sequence.
    let _ = d.receive(ToTeno::FrameReady(frame(1, 2, 64)), dmabuf(1), now());
    assert!(d.presented::<()>(old, shown).is_empty());
    assert_eq!(
        d.presented::<()>(Released { serial: 2, ..old }, shown)
            .len(),
        1
    );
}

fn back() -> (Back, mpsc::Receiver<SinkEvent>) {
    let (to, events) = mpsc::channel();
    let wake = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).unwrap());
    (Back { to, wake }, events)
}

fn released(slot: u32) -> Released {
    Released {
        serial: 1,
        slot,
        sequence: u64::from(slot),
    }
}

#[test]
fn a_frame_not_reported_counts_as_not_shown_and_a_report_goes_once() {
    let (back, events) = back();
    // Never taken: "not shown", then the release.
    FrameRelease::new(released(1), back.clone()).release();
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [
            SinkEvent::Presented(released(1), Fate::NotShown),
            SinkEvent::Released(released(1))
        ]
    );
    // Taken: the report is its own, once, and the release says nothing.
    let mut r = FrameRelease::new(released(2), back.clone());
    let report = r.presentation().expect("the first time");
    assert!(r.presentation().is_none(), "once");
    drop(r);
    report.presented(5);
    let shown = Fate::Presented { time_ns: 5 };
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [
            SinkEvent::Released(released(2)),
            SinkEvent::Presented(released(2), shown)
        ]
    );
    // Discarded, or dropped unreported: not shown.
    let mut r = FrameRelease::new(released(3), back.clone());
    r.presentation().unwrap().discarded();
    drop(r.presentation());
    let mut r4 = FrameRelease::new(released(4), back);
    drop(r4.presentation());
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [
            SinkEvent::Presented(released(3), Fate::Discarded),
            SinkEvent::Presented(released(4), Fate::NotShown)
        ]
    );
    drop(r);
    drop(r4);
}

#[test]
fn a_release_goes_to_the_session_thread_once_whether_called_or_dropped() {
    let (back, events) = back();
    let wake = Arc::clone(&back.wake);
    let release = |slot| {
        let mut r = FrameRelease::new(released(slot), back.clone());
        // The report goes its own way here.
        std::mem::forget(r.presentation());
        r
    };
    let first = release(1);
    assert_eq!(first.slot(), 1);
    first.release();
    drop(release(2));
    let got: Vec<SinkEvent> = events.try_iter().collect();
    assert_eq!(
        got,
        [
            SinkEvent::Released(released(1)),
            SinkEvent::Released(released(2))
        ]
    );
    // The thread was woken.
    let mut fds = [PollFd::new(&*wake, PollFlags::IN)];
    let zero = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(poll(&mut fds, Some(&zero)).unwrap(), 1);
    // After the session is gone a release is dropped quietly.
    drop(events);
    drop(release(3));
}

#[test]
fn the_greeting_waits_for_the_helpers_hello_and_nothing_else() {
    use std::time::Duration;
    // No answer: given up on in time.
    let (teno, helper) = ends();
    let started = Instant::now();
    assert_eq!(
        greet(teno, Duration::from_millis(50)).unwrap_err(),
        SessionEnd::NoAnswer
    );
    assert!(started.elapsed() >= Duration::from_millis(50));
    assert_eq!(helper.recv().unwrap(), Driver::start());
    // An error, then something else, then a hello, each answered.
    let cases = [
        (
            ToTeno::Error {
                code: ErrorCode::Render,
                detail: 0,
            },
            Err(SessionEnd::Helper(ErrorCode::Render)),
        ),
        (ToTeno::PoolReset { serial: 1 }, Err(SessionEnd::Protocol)),
        (hello(4), Ok(())),
    ];
    for (answer, want) in cases {
        let (teno, helper) = ends();
        helper.send(&answer, &[]).unwrap();
        assert_eq!(
            greet(teno, Duration::from_secs(5)).map(|_| ()),
            want,
            "{answer:?}"
        );
    }
    // A helper that is gone.
    let (teno, helper) = ends();
    drop(helper);
    assert_eq!(
        greet(teno, Duration::from_secs(5)).unwrap_err(),
        SessionEnd::Closed
    );
}

/// A sink that hands each frame and its release to the test.
struct Pass(mpsc::Sender<(u32, u64, FrameRelease)>);

impl FrameSink for Pass {
    fn feedback(&self) -> Feedback {
        feedback()
    }
    fn size(&self) -> Size {
        SIZE
    }
    fn frame(&mut self, frame: ValidatedFrame<OwnedFd>, release: FrameRelease) {
        let _ = self.0.send((frame.slot(), frame.sequence(), release));
    }
}

/// A memfd, measured as a dmabuf of the main device's exporter: what
/// the socket thread needs to accept a frame with no GPU.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the shape `serve` takes: each fd handed over as received"
)]
fn as_dmabuf(fd: ReceivedFd<OwnedFd>) -> ReceivedFd<OwnedFd> {
    let fd = fd.fd().try_clone().unwrap();
    ReceivedFd::for_tests(
        fd,
        FdFacts::for_tests(
            DMA_BUF_MAGIC,
            Some(1 << 20),
            Some("drm"),
            Some(FileId { dev: 1, ino: 100 }),
        ),
    )
}

#[test]
fn an_accepted_frame_reaches_the_sink_and_its_release_reaches_the_helper() {
    let (teno, helper) = ends();
    let (to_test, frames) = mpsc::channel();
    let notices = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        let notices = &notices;
        let teno_side = scope.spawn(move || {
            let greeted = greet(teno, std::time::Duration::from_secs(5)).unwrap();
            let mut sink = Pass(to_test);
            serve(
                greeted,
                &mut sink,
                &|n| notices.lock().unwrap().push(n),
                &as_dmabuf,
            );
        });
        assert_eq!(helper.recv().unwrap(), Driver::start());
        helper.send(&hello(4), &[]).unwrap();
        assert!(matches!(helper.recv().unwrap(), ToHelper::Formats(_)));
        assert!(matches!(
            helper.recv().unwrap(),
            ToHelper::SetSize { serial: 1, .. }
        ));
        helper.send(&ToTeno::PoolReset { serial: 1 }, &[]).unwrap();
        let fd = memfd();
        helper
            .send(&ToTeno::FrameReady(frame(3, 9, 64)), &[fd.as_fd()])
            .unwrap();
        let (slot, sequence, release) = frames
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the frame reached the sink");
        assert_eq!((slot, sequence), (3, 9));
        // Shown: the report reaches the helper.
        let mut release = release;
        release.presentation().unwrap().presented(1_000);
        assert_eq!(
            helper.recv().unwrap(),
            ToHelper::FramePresented {
                serial: 1,
                slot: 3,
                sequence: 9,
                fate: Fate::Presented { time_ns: 1_000 }
            }
        );
        // Held: nothing goes back until the sink lets go.
        release.release();
        assert_eq!(
            helper.recv().unwrap(),
            ToHelper::FrameReleased {
                slot: 3,
                sequence: 9
            }
        );
        drop(helper);
        teno_side.join().unwrap();
    });
    assert_eq!(
        notices.into_inner().unwrap(),
        [
            FrameNotice::Format {
                fourcc: AB24,
                modifier: MOD_LINEAR
            },
            FrameNotice::Ended(SessionEnd::Closed)
        ]
    );
}

#[test]
fn a_stopper_ends_the_session_while_the_helper_keeps_its_socket_open() {
    use std::time::Duration;
    let (teno, helper) = ends();
    helper.send(&hello(4), &[]).unwrap();
    let greeted = greet(teno, Duration::from_secs(5)).unwrap();
    let stopper = greeted.stopper();
    let (done, ended) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut sink = Keep {
            frames: Vec::new(),
            resets: 0,
        };
        run(greeted, &mut sink, &|n| {
            let _ = done.send(n);
        });
    });
    // The helper (or a fork of it) holds its end and says nothing.
    std::thread::sleep(Duration::from_millis(50));
    assert!(ended.try_recv().is_err(), "the session ran on");
    stopper.stop();
    assert_eq!(
        ended.recv_timeout(Duration::from_secs(2)).unwrap(),
        FrameNotice::Ended(SessionEnd::Stopped)
    );
    thread.join().unwrap();
    drop(helper);
}
