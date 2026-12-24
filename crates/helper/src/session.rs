// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The render thread's side of the frame protocol, as a state machine
//! with no I/O: messages from Nimbus and what the pool and the GPU did go
//! in, [`Action`]s come out, and the render loop (`renderer.rs`) carries
//! them out.
//!
//! The order Nimbus follows (ADR 0032): hello, then the formats and a
//! size in either order; the helper builds its pool when it has both and
//! acknowledges the size with a pool reset; frames follow, each sent only
//! once its fence has signalled, because the protocol has no fence fd
//! (the helper waits for the GPU, not Nimbus). One frame is in flight at a
//! time: the next is rendered after this one is sent. Each frame carries
//! its target display time, and Nimbus reports when it was shown, for A/V
//! sync (`pacing.rs`).
//!
//! Nimbus is trusted here (it is the helper that is not), but a message out
//! of order still ends the session rather than being guessed at.

use std::collections::BTreeMap;

/// A message from Nimbus, in the frame crate's terms but without its
/// types (`wire.rs` converts), so that this machine is tested alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// The versions Nimbus speaks.
    Hello {
        /// Oldest.
        min: u16,
        /// Newest.
        max: u16,
    },
    /// Render at this size.
    SetSize {
        /// Nimbus's counter, echoed in the pool reset.
        serial: u32,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// The (fourcc, modifier) pairs to allocate in.
    Formats(Vec<(u32, u64)>),
    /// Nimbus no longer reads a slot. `sequence` names the frame (protocol
    /// version 1 carries it); without it, the last frame sent in the
    /// slot.
    Released {
        /// The slot.
        slot: u32,
        /// The frame's sequence, when known.
        sequence: Option<u64>,
    },
    /// Stop.
    Shutdown,
    /// What became of the frame `sequence` on screen: shown at `time_ns`
    /// (`CLOCK_MONOTONIC`), or `None` when it was not shown.
    Presented {
        /// The size serial of the frame's pool.
        serial: u32,
        /// The frame's sequence.
        sequence: u64,
        /// When it was shown.
        time_ns: Option<u64>,
    },
}

/// Why the helper reports an error to Nimbus (the frame crate's closed
/// list).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The pool could not be made.
    Allocation,
    /// Rendering failed.
    Render,
    /// No pair Nimbus offered can be rendered.
    NoUsableFormat,
    /// A protocol error on Nimbus's side.
    Internal,
}

/// A message to Nimbus that is not a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outgoing {
    /// The answer to the hello.
    Hello {
        /// The version picked.
        version: u16,
        /// The pool size.
        pool_slots: u32,
    },
    /// The pool was rebuilt for the size request `serial`.
    PoolReset {
        /// The serial of the request.
        serial: u32,
    },
    /// Something failed.
    Error {
        /// What.
        failure: Failure,
        /// A number for the logs.
        detail: u32,
    },
}

/// What the render loop does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send a message.
    Send(Outgoing),
    /// Drop the pool (and a frame in flight) and build a new one.
    BuildPool {
        /// Width.
        width: u32,
        /// Height.
        height: u32,
        /// The pairs, in Nimbus's order.
        formats: Vec<(u32, u64)>,
    },
    /// Give the slot back to the pool, for the frame `sequence`.
    Release {
        /// The slot.
        slot: u8,
        /// The frame's sequence.
        sequence: u64,
    },
    /// Send the frame rendered in `slot`, with the pool's fds.
    SendFrame {
        /// The slot.
        slot: u8,
        /// The frame's sequence in its pool, echoed in its release.
        sequence: u64,
        /// When it should be shown, `CLOCK_MONOTONIC` ns; 0 for "as
        /// soon as possible".
        pts_ns: u64,
    },
    /// Frame `sequence` was shown at `time_ns`, or not (`None`): for
    /// the A/V sync.
    Presented {
        /// The frame's sequence.
        sequence: u64,
        /// When it was shown.
        time_ns: Option<u64>,
    },
    /// End the session.
    Exit,
}

/// Nimbus broke the protocol's order; the session ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Violation {
    /// Anything before the hello.
    NoHello,
    /// A second hello.
    SecondHello,
    /// No version both sides speak.
    NoVersion,
    /// A size of zero, or past the pool's limit.
    BadSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    AwaitHello,
    Negotiated,
    Ended,
}

/// The frame session on the helper's side.
#[derive(Debug)]
pub struct Session {
    versions: (u16, u16),
    pool_slots: u8,
    phase: Phase,
    formats: Option<Vec<(u32, u64)>>,
    /// The last size asked for: (serial, width, height).
    size: Option<(u32, u32, u32)>,
    /// The serial the pool being built answers.
    building: Option<u32>,
    /// The serial of the pool frames come from now, once built.
    serving: Option<u32>,
    ready: bool,
    /// Rendered, its fence not signalled yet: (slot, sequence, pts).
    in_flight: Option<(u8, u64, u64)>,
    /// The frame last sent in each slot and not released yet.
    sent: BTreeMap<u8, u64>,
}

/// The largest side the pool takes (`render::PoolConfig`).
pub const MAX_SIDE: u32 = 8192;

impl Session {
    /// A session for a helper that speaks `versions` (`min..=max`) and
    /// keeps `pool_slots` buffers.
    #[must_use]
    pub fn new(versions: (u16, u16), pool_slots: u8) -> Self {
        Self {
            versions,
            pool_slots,
            phase: Phase::AwaitHello,
            formats: None,
            size: None,
            building: None,
            serving: None,
            ready: false,
            in_flight: None,
            sent: BTreeMap::new(),
        }
    }

    /// Whether the loop may render a frame now: the pool is up and no
    /// frame is waiting for its fence.
    #[must_use]
    pub fn may_render(&self) -> bool {
        self.phase == Phase::Negotiated && self.ready && self.in_flight.is_none()
    }

    /// Whether the session is over.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.phase == Phase::Ended
    }

    /// A message from Nimbus.
    ///
    /// # Errors
    /// [`Violation`] when it breaks the order; the caller ends the
    /// session (the session is then over).
    pub fn receive(&mut self, message: Incoming) -> Result<Vec<Action>, Violation> {
        let result = self.receive_inner(message);
        if result.is_err() {
            self.phase = Phase::Ended;
        }
        result
    }

    fn receive_inner(&mut self, message: Incoming) -> Result<Vec<Action>, Violation> {
        if self.phase == Phase::Ended {
            return Ok(Vec::new());
        }
        if let Incoming::Shutdown = message {
            self.phase = Phase::Ended;
            return Ok(vec![Action::Exit]);
        }
        match (self.phase, message) {
            (Phase::AwaitHello, Incoming::Hello { min, max }) => {
                let version = overlap(self.versions, (min, max)).ok_or(Violation::NoVersion)?;
                self.phase = Phase::Negotiated;
                Ok(vec![Action::Send(Outgoing::Hello {
                    version,
                    pool_slots: u32::from(self.pool_slots),
                })])
            }
            (Phase::AwaitHello, _) => Err(Violation::NoHello),
            (_, Incoming::Hello { .. }) => Err(Violation::SecondHello),
            (_, Incoming::Formats(pairs)) => {
                self.formats = Some(pairs);
                Ok(self.rebuild())
            }
            (
                _,
                Incoming::SetSize {
                    serial,
                    width,
                    height,
                },
            ) => {
                if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
                    return Err(Violation::BadSize);
                }
                self.size = Some((serial, width, height));
                Ok(self.rebuild())
            }
            (_, Incoming::Released { slot, sequence }) => Ok(self.released(slot, sequence)),
            // Only the current pool's frames: an older pool's sequences
            // start again and would be taken for new frames.
            (
                _,
                Incoming::Presented {
                    serial,
                    sequence,
                    time_ns,
                },
            ) if self.serving == Some(serial) => Ok(vec![Action::Presented { sequence, time_ns }]),
            (_, Incoming::Presented { .. }) => Ok(Vec::new()),
            (_, Incoming::Shutdown) => unreachable!("handled above"),
        }
    }

    /// Nimbus let go of a slot. Unknown slots and releases with nothing
    /// sent (a release that crossed a pool reset) are ignored: the pool
    /// has already forgotten those buffers.
    fn released(&mut self, slot: u32, sequence: Option<u64>) -> Vec<Action> {
        let Ok(slot) = u8::try_from(slot) else {
            return Vec::new();
        };
        let sent = self.sent.get(&slot).copied();
        let sequence = match (sequence, sent) {
            (Some(seq), Some(last)) if seq == last => seq,
            (None, Some(last)) => last,
            (Some(_) | None, _) => return Vec::new(),
        };
        self.sent.remove(&slot);
        vec![Action::Release { slot, sequence }]
    }

    /// The pool is rebuilt whenever the size or the formats change, once
    /// both are known. A frame in flight is dropped with the old pool.
    fn rebuild(&mut self) -> Vec<Action> {
        let (Some((serial, width, height)), Some(formats)) = (self.size, self.formats.clone())
        else {
            return Vec::new();
        };
        self.building = Some(serial);
        self.serving = None;
        self.ready = false;
        self.in_flight = None;
        self.sent.clear();
        vec![Action::BuildPool {
            width,
            height,
            formats,
        }]
    }

    /// The pool asked for by the last [`Action::BuildPool`] is built, or
    /// `Err(failure)` it could not be.
    pub fn pool_built(&mut self, result: Result<(), Failure>) -> Vec<Action> {
        let Some(serial) = self.building.take() else {
            return Vec::new();
        };
        match result {
            Ok(()) => {
                self.ready = true;
                self.serving = Some(serial);
                vec![Action::Send(Outgoing::PoolReset { serial })]
            }
            Err(failure) => vec![Action::Send(Outgoing::Error { failure, detail: 0 })],
        }
    }

    /// A frame was rendered into `slot` as `sequence`, to be shown at
    /// `pts_ns`; its fence is pending.
    pub fn rendered(&mut self, slot: u8, sequence: u64, pts_ns: u64) {
        if self.may_render() {
            self.in_flight = Some((slot, sequence, pts_ns));
        }
    }

    /// The fence of the frame in flight signalled: send it.
    pub fn fence_signalled(&mut self) -> Vec<Action> {
        let Some((slot, sequence, pts_ns)) = self.in_flight.take() else {
            return Vec::new();
        };
        self.sent.insert(slot, sequence);
        vec![Action::SendFrame {
            slot,
            sequence,
            pts_ns,
        }]
    }

    /// Rendering failed: tell Nimbus. The loop gives the slot back itself.
    pub fn render_failed(&mut self, detail: u32) -> Vec<Action> {
        self.in_flight = None;
        vec![Action::Send(Outgoing::Error {
            failure: Failure::Render,
            detail,
        })]
    }
}

/// The newest version in both ranges.
fn overlap(ours: (u16, u16), theirs: (u16, u16)) -> Option<u16> {
    let low = ours.0.max(theirs.0);
    let high = ours.1.min(theirs.1);
    (low <= high && low >= 1).then_some(high)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn negotiated() -> Session {
        let mut s = Session::new((1, 1), 3);
        let out = s.receive(Incoming::Hello { min: 1, max: 1 }).unwrap();
        assert_eq!(
            out,
            [Action::Send(Outgoing::Hello {
                version: 1,
                pool_slots: 3
            })]
        );
        s
    }

    const PAIR: (u32, u64) = (0x3432_4241, 0x0300_0000_00e0_8014);

    fn size(serial: u32) -> Incoming {
        Incoming::SetSize {
            serial,
            width: 64,
            height: 32,
        }
    }

    fn running() -> Session {
        let mut s = negotiated();
        assert_eq!(s.receive(size(7)).unwrap(), []);
        let out = s.receive(Incoming::Formats(vec![PAIR])).unwrap();
        assert_eq!(
            out,
            [Action::BuildPool {
                width: 64,
                height: 32,
                formats: vec![PAIR]
            }]
        );
        assert!(!s.may_render());
        assert_eq!(
            s.pool_built(Ok(())),
            [Action::Send(Outgoing::PoolReset { serial: 7 })]
        );
        assert!(s.may_render());
        s
    }

    #[test]
    fn the_hello_comes_first_and_once() {
        let mut s = Session::new((1, 1), 3);
        assert_eq!(s.receive(size(1)), Err(Violation::NoHello));
        assert!(s.ended());
        let mut s = negotiated();
        assert_eq!(
            s.receive(Incoming::Hello { min: 1, max: 1 }),
            Err(Violation::SecondHello)
        );
        assert!(s.ended());
        // Once ended, nothing more happens.
        assert_eq!(s.receive(size(1)), Ok(vec![]));
    }

    #[test]
    fn the_newest_common_version_is_picked() {
        assert_eq!(overlap((1, 3), (2, 5)), Some(3));
        assert_eq!(overlap((1, 3), (1, 1)), Some(1));
        assert_eq!(overlap((2, 3), (1, 1)), None);
        assert_eq!(overlap((0, 0), (0, 0)), None);
        let mut s = Session::new((2, 2), 3);
        assert_eq!(
            s.receive(Incoming::Hello { min: 1, max: 1 }),
            Err(Violation::NoVersion)
        );
    }

    #[test]
    fn the_pool_waits_for_both_the_size_and_the_formats_in_any_order() {
        let mut s = negotiated();
        assert_eq!(s.receive(Incoming::Formats(vec![PAIR])).unwrap(), []);
        assert!(matches!(
            s.receive(size(2)).unwrap().as_slice(),
            [Action::BuildPool { width: 64, .. }]
        ));
        let _ = running();
    }

    #[test]
    fn bad_sizes_end_the_session() {
        for (width, height) in [(0, 1), (1, 0), (MAX_SIDE + 1, 1), (1, MAX_SIDE + 1)] {
            let mut s = negotiated();
            assert_eq!(
                s.receive(Incoming::SetSize {
                    serial: 1,
                    width,
                    height
                }),
                Err(Violation::BadSize)
            );
        }
        let mut s = negotiated();
        assert!(
            s.receive(Incoming::SetSize {
                serial: 1,
                width: MAX_SIDE,
                height: 1
            })
            .is_ok()
        );
    }

    #[test]
    fn a_frame_goes_out_when_its_fence_signals_and_one_at_a_time() {
        let mut s = running();
        assert_eq!(s.fence_signalled(), [], "nothing in flight");
        s.rendered(0, 1, 77);
        assert!(!s.may_render(), "one frame in flight");
        assert_eq!(
            s.fence_signalled(),
            [Action::SendFrame {
                slot: 0,
                sequence: 1,
                pts_ns: 77
            }]
        );
        assert!(s.may_render());
        assert_eq!(s.fence_signalled(), [], "sent once");
    }

    #[test]
    fn a_release_frees_the_frame_last_sent_in_the_slot() {
        let mut s = running();
        s.rendered(1, 4, 0);
        let _ = s.fence_signalled();
        // By slot alone (protocol version 1).
        assert_eq!(
            s.receive(Incoming::Released {
                slot: 1,
                sequence: None
            })
            .unwrap(),
            [Action::Release {
                slot: 1,
                sequence: 4
            }]
        );
        // Twice: nothing is sent there any more.
        assert_eq!(
            s.receive(Incoming::Released {
                slot: 1,
                sequence: None
            })
            .unwrap(),
            []
        );
        // By sequence: only the frame that is out.
        s.rendered(2, 5, 0);
        let _ = s.fence_signalled();
        let release = |seq| Incoming::Released {
            slot: 2,
            sequence: Some(seq),
        };
        assert_eq!(s.receive(release(4)).unwrap(), []);
        assert_eq!(
            s.receive(release(5)).unwrap(),
            [Action::Release {
                slot: 2,
                sequence: 5
            }]
        );
        // Slots past a byte are ignored.
        assert_eq!(
            s.receive(Incoming::Released {
                slot: 256,
                sequence: None
            })
            .unwrap(),
            []
        );
    }

    #[test]
    fn a_new_size_rebuilds_the_pool_and_forgets_what_was_out() {
        let mut s = running();
        s.rendered(0, 1, 0);
        let _ = s.fence_signalled();
        s.rendered(1, 2, 0);
        assert!(matches!(
            s.receive(size(8)).unwrap().as_slice(),
            [Action::BuildPool { .. }]
        ));
        assert!(!s.may_render());
        // The frame in flight went with the old pool.
        assert_eq!(s.fence_signalled(), []);
        assert_eq!(
            s.pool_built(Ok(())),
            [Action::Send(Outgoing::PoolReset { serial: 8 })]
        );
        // A release of the old pool's frame crossed the reset.
        assert_eq!(
            s.receive(Incoming::Released {
                slot: 0,
                sequence: None
            })
            .unwrap(),
            []
        );
        // A second built report answers nothing.
        assert_eq!(s.pool_built(Ok(())), []);
    }

    #[test]
    fn a_frame_report_goes_to_the_av_sync_and_only_for_the_current_pool() {
        let report = |serial, sequence, time_ns| Incoming::Presented {
            serial,
            sequence,
            time_ns,
        };
        let mut s = Session::new((1, 1), 3);
        assert_eq!(s.receive(report(7, 3, Some(9))), Err(Violation::NoHello));
        let mut s = running();
        assert_eq!(
            s.receive(report(7, 3, Some(9))).unwrap(),
            [Action::Presented {
                sequence: 3,
                time_ns: Some(9)
            }]
        );
        assert_eq!(
            s.receive(report(7, 4, None)).unwrap(),
            [Action::Presented {
                sequence: 4,
                time_ns: None
            }]
        );
        // Another pool's.
        assert_eq!(s.receive(report(6, 5, Some(9))).unwrap(), []);
        // While the next pool is built, neither the old one's nor the
        // new one's; then the new one's only.
        assert!(matches!(
            s.receive(size(8)).unwrap().as_slice(),
            [Action::BuildPool { .. }]
        ));
        assert_eq!(s.receive(report(7, 5, Some(9))).unwrap(), []);
        assert_eq!(s.receive(report(8, 1, Some(9))).unwrap(), []);
        let _ = s.pool_built(Ok(()));
        assert_eq!(s.receive(report(7, 1, Some(9))).unwrap(), []);
        assert_eq!(s.receive(report(8, 1, Some(9))).unwrap().len(), 1);
    }

    #[test]
    fn a_pool_that_cannot_be_built_is_reported_and_nothing_renders() {
        let mut s = negotiated();
        let _ = s.receive(size(3)).unwrap();
        let _ = s.receive(Incoming::Formats(vec![])).unwrap();
        assert_eq!(
            s.pool_built(Err(Failure::NoUsableFormat)),
            [Action::Send(Outgoing::Error {
                failure: Failure::NoUsableFormat,
                detail: 0
            })]
        );
        assert!(!s.may_render());
        s.rendered(0, 1, 0);
        assert_eq!(s.fence_signalled(), [], "nothing renders without a pool");
    }

    #[test]
    fn a_failed_render_is_reported_and_frees_the_loop() {
        let mut s = running();
        s.rendered(0, 1, 0);
        assert_eq!(
            s.render_failed(9),
            [Action::Send(Outgoing::Error {
                failure: Failure::Render,
                detail: 9
            })]
        );
        assert!(s.may_render());
    }

    #[test]
    fn shutdown_ends_the_session_at_any_point() {
        let mut s = Session::new((1, 1), 3);
        assert_eq!(s.receive(Incoming::Shutdown).unwrap(), [Action::Exit]);
        assert!(s.ended());
        let mut s = running();
        assert_eq!(s.receive(Incoming::Shutdown).unwrap(), [Action::Exit]);
        assert!(s.ended() && !s.may_render());
    }
}
