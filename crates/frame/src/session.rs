// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Teno's state for one helper session: which slots the compositor
//! holds, which size is current, and how often the helper is refused.
//!
//! [`crate::validate`] judges one frame on its own; this type judges it
//! against what came before, so that the helper cannot:
//!
//! - send a frame for a slot whose buffer the compositor still holds
//!   (it would be drawing into a buffer on screen, and Teno would hold
//!   two imports of one slot);
//! - have more imports in flight than its pool has slots;
//! - acknowledge a size Teno did not ask for, or an older one: Teno
//!   sends one [`ToHelper::SetSize`] at a time and keeps only the
//!   latest size wanted until the helper's [`ToTeno::PoolReset`]
//!   answers it, so the only serial accepted is the last one sent;
//! - swap the buffer behind a slot: the first frame of a slot after a
//!   pool reset pins the slot to its dmabuf's identity, and another
//!   buffer is refused until the next reset;
//! - flood Teno with frames it must refuse: more than
//!   [`MAX_REJECTS`] rejects within [`REJECT_WINDOW`] end the session.
//!
//! Pure: the caller passes the time in.
//!
//! [`ToTeno::PoolReset`]: crate::ToTeno::PoolReset

use std::time::{Duration, Instant};

use crate::validate::{Feedback, FileId, ReceivedFd, Reject, Request, ValidatedFrame, validate};
use crate::wire::{FrameReady, MAX_SLOTS, Size, ToHelper};

/// Rejects tolerated within [`REJECT_WINDOW`]. A feedback change can
/// legitimately refuse every slot of the pool once; a few more is a
/// helper that does not listen.
pub const MAX_REJECTS: usize = 8;
/// The window for [`MAX_REJECTS`].
pub const REJECT_WINDOW: Duration = Duration::from_secs(1);

const SLOTS: usize = MAX_SLOTS as usize;

/// Why the session must end. Every variant means the helper is broken
/// or hostile (or, for [`SessionError::NotHeld`], that Teno is).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionError {
    /// A pool size outside 1..=[`MAX_SLOTS`].
    PoolSlots(u32),
    /// A frame before the helper acknowledged any size.
    FrameBeforePoolReset,
    /// A pool reset whose serial is not the last size request's.
    UnexpectedSerial {
        /// The serial the helper sent.
        got: u32,
        /// The serial Teno waits for, if any.
        expected: Option<u32>,
    },
    /// Too many rejects too fast.
    TooManyRejects,
    /// Teno released a slot the compositor did not hold.
    NotHeld(u32),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "helper session ended: {self:?}")
    }
}

impl std::error::Error for SessionError {}

#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    held: bool,
    pinned: Option<FileId>,
}

/// One helper session, from its hello to its end.
#[derive(Debug)]
pub struct Session {
    pool_slots: u32,
    slots: [Slot; SLOTS],
    next_serial: u32,
    /// The size request sent and not answered yet.
    pending: Option<(u32, Size)>,
    /// The size wanted after the pending one, not sent yet.
    queued: Option<Size>,
    /// The size request the helper last answered: the frames' size.
    current: Option<(u32, Size)>,
    /// When the latest rejects happened, oldest first.
    rejects: Vec<Instant>,
}

impl Session {
    /// A session with the pool size from the helper's hello.
    ///
    /// # Errors
    ///
    /// [`SessionError::PoolSlots`] outside 1..=[`MAX_SLOTS`].
    pub fn new(pool_slots: u32) -> Result<Session, SessionError> {
        if pool_slots == 0 || pool_slots > MAX_SLOTS {
            return Err(SessionError::PoolSlots(pool_slots));
        }
        Ok(Session {
            pool_slots,
            slots: [Slot::default(); SLOTS],
            next_serial: 1,
            pending: None,
            queued: None,
            current: None,
            rejects: Vec::with_capacity(MAX_REJECTS + 1),
        })
    }

    /// Teno wants frames of `size` from now on. Returns the message to
    /// send, or `None` while an earlier request is unanswered: the size
    /// is then sent when the helper answers ([`Session::pool_reset`]).
    pub fn set_size(&mut self, size: Size) -> Option<ToHelper> {
        if self.pending.is_some() {
            self.queued = Some(size);
            return None;
        }
        Some(self.send_size(size))
    }

    fn send_size(&mut self, size: Size) -> ToHelper {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        self.pending = Some((serial, size));
        ToHelper::SetSize { serial, size }
    }

    /// The helper reallocated its pool for the size request `serial`.
    /// Every slot is free and unpinned again, and frames from now on
    /// belong to this serial. Returns the queued size request to send
    /// next, if Teno asked for another size meanwhile.
    ///
    /// # Errors
    ///
    /// [`SessionError::UnexpectedSerial`] unless `serial` is the last
    /// size request's.
    pub fn pool_reset(&mut self, serial: u32) -> Result<Option<ToHelper>, SessionError> {
        match self.pending {
            Some((s, size)) if s == serial => {
                self.pending = None;
                self.current = Some((s, size));
                self.slots = [Slot::default(); SLOTS];
                Ok(self.queued.take().map(|size| self.send_size(size)))
            }
            pending => Err(SessionError::UnexpectedSerial {
                got: serial,
                expected: pending.map(|(s, _)| s),
            }),
        }
    }

    /// What frames must match now, once the helper answered a size.
    #[must_use]
    pub fn request(&self) -> Option<Request> {
        self.current.map(|(serial, size)| Request {
            size,
            pool_slots: self.pool_slots,
            serial,
        })
    }

    /// Checks a frame against the session and [`validate`]. An accepted
    /// frame's slot is held until [`Session::release`].
    ///
    /// The inner `Err` is a frame to drop: Teno answers it with
    /// [`ToHelper::FrameReleased`] for its slot, unless the reject is
    /// [`Reject::SlotHeld`] (the compositor still holds that slot).
    ///
    /// # Errors
    ///
    /// The outer `Err` ends the session: a frame before any pool reset,
    /// or the reject that went over the rate cap.
    pub fn frame<F>(
        &mut self,
        frame: &FrameReady,
        fds: Vec<ReceivedFd<F>>,
        control_truncated: bool,
        feedback: &Feedback,
        now: Instant,
    ) -> Result<Result<ValidatedFrame<F>, Reject>, SessionError> {
        let request = self.request().ok_or(SessionError::FrameBeforePoolReset)?;
        let r = self.check(frame, fds, control_truncated, feedback, &request);
        if r.is_err() {
            self.count_reject(now)?;
        }
        Ok(r)
    }

    fn check<F>(
        &mut self,
        frame: &FrameReady,
        fds: Vec<ReceivedFd<F>>,
        control_truncated: bool,
        feedback: &Feedback,
        request: &Request,
    ) -> Result<ValidatedFrame<F>, Reject> {
        if let Some(slot) = self.slot(frame.slot)
            && slot.held
        {
            return Err(Reject::SlotHeld(frame.slot));
        }
        let v = validate(frame, fds, control_truncated, feedback, request)?;
        // validate checked the slot against the pool and gave one plane.
        let slot = &mut self.slots[v.slot() as usize];
        let id = v.planes()[0].id();
        match slot.pinned {
            Some(pinned) if pinned != id => return Err(Reject::BufferChanged(v.slot())),
            _ => slot.pinned = Some(id),
        }
        slot.held = true;
        Ok(v)
    }

    fn slot(&self, slot: u32) -> Option<&Slot> {
        if slot < self.pool_slots {
            self.slots.get(slot as usize)
        } else {
            None
        }
    }

    fn count_reject(&mut self, now: Instant) -> Result<(), SessionError> {
        self.rejects
            .retain(|&t| now.saturating_duration_since(t) < REJECT_WINDOW);
        self.rejects.push(now);
        if self.rejects.len() > MAX_REJECTS {
            return Err(SessionError::TooManyRejects);
        }
        Ok(())
    }

    /// The compositor released the buffer of `frame`'s slot, or its
    /// import failed: the slot is free. Returns the message telling the
    /// helper, or `None` for a frame of an earlier pool, whose buffers
    /// the helper already dropped at the pool reset.
    ///
    /// # Errors
    ///
    /// [`SessionError::NotHeld`] for a current slot that was not held: a
    /// bug in Teno's importer.
    pub fn release(&mut self, serial: u32, slot: u32) -> Result<Option<ToHelper>, SessionError> {
        if self.current.is_none_or(|(s, _)| s != serial) {
            return Ok(None);
        }
        match self.slots.get_mut(slot as usize) {
            Some(s) if s.held => {
                s.held = false;
                Ok(Some(ToHelper::FrameReleased { slot }))
            }
            _ => Err(SessionError::NotHeld(slot)),
        }
    }

    /// Slots the compositor holds now: at most the pool size.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.slots.iter().filter(|s| s.held).count()
    }

    /// Whether a frame belongs to the current size. A frame validated
    /// before a pool reset is stale: drop it, do not attach it.
    #[must_use]
    pub fn is_current<F>(&self, frame: &ValidatedFrame<F>) -> bool {
        self.current.is_some_and(|(s, _)| s == frame.serial())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::{AB24, DMA_BUF_MAGIC, FdFacts, MOD_LINEAR, Tranche};
    use crate::wire::{FormatPair, MAX_PLANES, Plane};

    const SIZE: Size = Size {
        width: 32,
        height: 32,
    };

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

    fn frame(slot: u32) -> FrameReady {
        let mut planes = [Plane::default(); MAX_PLANES];
        planes[0] = Plane {
            offset: 0,
            stride: 128,
        };
        FrameReady {
            slot,
            size: SIZE,
            fourcc: AB24,
            modifier: MOD_LINEAR,
            n_planes: 1,
            planes,
            pts_ns: 0,
            duration_ns: 0,
        }
    }

    /// One 4 KiB dmabuf with inode `ino`.
    fn buffer(ino: u64) -> Vec<ReceivedFd<()>> {
        let id = FileId { dev: 0xe, ino };
        vec![ReceivedFd::new(
            (),
            FdFacts::for_tests(DMA_BUF_MAGIC, Some(4096), Some("drm"), Some(id)),
        )]
    }

    /// A session of `slots` that has answered one size request.
    fn ready(slots: u32) -> Session {
        let mut s = Session::new(slots).unwrap();
        let Some(ToHelper::SetSize { serial, size }) = s.set_size(SIZE) else {
            panic!("the first size request goes out at once");
        };
        assert_eq!(size, SIZE);
        assert_eq!(s.pool_reset(serial), Ok(None));
        s
    }

    fn send(s: &mut Session, slot: u32, ino: u64, now: Instant) -> Result<u32, Reject> {
        s.frame(&frame(slot), buffer(ino), false, &feedback(), now)
            .expect("the session goes on")
            .map(|v| v.slot())
    }

    #[test]
    fn pool_sizes() {
        assert_eq!(Session::new(0).unwrap_err(), SessionError::PoolSlots(0));
        assert_eq!(
            Session::new(MAX_SLOTS + 1).unwrap_err(),
            SessionError::PoolSlots(MAX_SLOTS + 1)
        );
        for n in 1..=MAX_SLOTS {
            assert!(Session::new(n).is_ok());
        }
    }

    #[test]
    fn no_frame_before_the_first_pool_reset() {
        let mut s = Session::new(4).unwrap();
        assert_eq!(s.request(), None);
        let r = s.frame(&frame(0), buffer(1), false, &feedback(), Instant::now());
        assert_eq!(r.unwrap_err(), SessionError::FrameBeforePoolReset);
        // Still none while the first request is unanswered.
        s.set_size(SIZE).unwrap();
        let r = s.frame(&frame(0), buffer(1), false, &feedback(), Instant::now());
        assert_eq!(r.unwrap_err(), SessionError::FrameBeforePoolReset);
    }

    #[test]
    fn a_held_slot_takes_no_frame_until_released() {
        let mut s = ready(2);
        let now = Instant::now();
        assert_eq!(send(&mut s, 0, 1, now), Ok(0));
        assert_eq!(send(&mut s, 0, 1, now), Err(Reject::SlotHeld(0)));
        let serial = s.request().unwrap().serial;
        assert_eq!(
            s.release(serial, 0),
            Ok(Some(ToHelper::FrameReleased { slot: 0 }))
        );
        assert_eq!(send(&mut s, 0, 1, now), Ok(0));
        // Releasing a slot that is not held is Teno's bug.
        assert_eq!(s.release(serial, 1), Err(SessionError::NotHeld(1)));
        assert_eq!(s.release(serial, 7), Err(SessionError::NotHeld(7)));
    }

    #[test]
    fn imports_in_flight_never_exceed_the_pool() {
        let mut s = ready(3);
        let now = Instant::now();
        for slot in 0..3 {
            assert_eq!(send(&mut s, slot, u64::from(slot) + 1, now), Ok(slot));
            assert_eq!(s.in_flight(), slot as usize + 1);
        }
        // A fourth slot is outside the pool; every held one is refused.
        assert_eq!(send(&mut s, 3, 9, now), Err(Reject::SlotOutOfRange(3)));
        for slot in 0..3 {
            assert_eq!(
                send(&mut s, slot, u64::from(slot) + 1, now),
                Err(Reject::SlotHeld(slot))
            );
        }
        assert_eq!(s.in_flight(), 3);
    }

    #[test]
    fn a_slot_keeps_its_buffer_until_the_pool_reset() {
        let mut s = ready(2);
        let now = Instant::now();
        let serial = s.request().unwrap().serial;
        assert_eq!(send(&mut s, 0, 1, now), Ok(0));
        s.release(serial, 0).unwrap();
        // Another buffer behind slot 0, or slot 0's buffer behind slot 1.
        assert_eq!(send(&mut s, 0, 2, now), Err(Reject::BufferChanged(0)));
        assert_eq!(send(&mut s, 1, 5, now), Ok(1));
        s.release(serial, 1).unwrap();
        assert_eq!(send(&mut s, 1, 6, now), Err(Reject::BufferChanged(1)));
        // A refused buffer does not hold the slot.
        assert_eq!(send(&mut s, 0, 1, now), Ok(0));
        // After a reset every slot may get a new buffer.
        let Some(ToHelper::SetSize { serial, .. }) = s.set_size(SIZE) else {
            panic!("nothing pending");
        };
        s.pool_reset(serial).unwrap();
        assert_eq!(s.in_flight(), 0);
        assert_eq!(send(&mut s, 0, 2, now), Ok(0));
    }

    #[test]
    fn only_the_last_size_request_is_answered() {
        let mut s = Session::new(4).unwrap();
        assert_eq!(
            s.pool_reset(1),
            Err(SessionError::UnexpectedSerial {
                got: 1,
                expected: None
            })
        );
        let Some(ToHelper::SetSize { serial: first, .. }) = s.set_size(SIZE) else {
            panic!("the first request goes out at once");
        };
        // While it is unanswered, newer sizes wait; only the latest goes.
        let big = Size {
            width: 64,
            height: 64,
        };
        let bigger = Size {
            width: 128,
            height: 128,
        };
        assert_eq!(s.set_size(big), None);
        assert_eq!(s.set_size(bigger), None);
        assert_eq!(
            s.pool_reset(first + 1),
            Err(SessionError::UnexpectedSerial {
                got: first + 1,
                expected: Some(first)
            })
        );
        let next = s.pool_reset(first).unwrap();
        assert_eq!(s.request().map(|r| (r.serial, r.size)), Some((first, SIZE)));
        let Some(ToHelper::SetSize {
            serial: second,
            size,
        }) = next
        else {
            panic!("the queued size goes out on the answer");
        };
        assert_eq!(size, bigger);
        assert_ne!(second, first);
        // The old serial again is refused, the new one accepted.
        assert_eq!(
            s.pool_reset(first),
            Err(SessionError::UnexpectedSerial {
                got: first,
                expected: Some(second)
            })
        );
        assert_eq!(s.pool_reset(second), Ok(None));
        assert_eq!(
            s.request().map(|r| (r.serial, r.size)),
            Some((second, bigger))
        );
        assert_eq!(s.request().map(|r| r.pool_slots), Some(4));
    }

    #[test]
    fn serials_skip_zero_when_they_wrap() {
        let mut s = Session::new(1).unwrap();
        s.next_serial = u32::MAX;
        let Some(ToHelper::SetSize { serial, .. }) = s.set_size(SIZE) else {
            panic!()
        };
        assert_eq!(serial, u32::MAX);
        s.pool_reset(serial).unwrap();
        let Some(ToHelper::SetSize { serial, .. }) = s.set_size(SIZE) else {
            panic!()
        };
        assert_eq!(serial, 1);
    }

    #[test]
    fn frames_of_an_earlier_pool_are_stale() {
        let mut s = ready(2);
        let now = Instant::now();
        let v = s
            .frame(&frame(0), buffer(1), false, &feedback(), now)
            .unwrap()
            .unwrap();
        assert!(s.is_current(&v));
        let old = v.serial();
        let Some(ToHelper::SetSize { serial, .. }) = s.set_size(SIZE) else {
            panic!()
        };
        // Still current until the helper answers.
        assert!(s.is_current(&v));
        s.pool_reset(serial).unwrap();
        assert!(!s.is_current(&v));
        // Its release is no message: the helper dropped those buffers.
        assert_eq!(s.release(old, 0), Ok(None));
        assert_eq!(s.in_flight(), 0);
    }

    #[test]
    fn a_flood_of_rejects_ends_the_session() {
        let mut s = ready(1);
        let t0 = Instant::now();
        let bad = |s: &mut Session, at| s.frame(&frame(3), buffer(1), false, &feedback(), at);
        for _ in 0..MAX_REJECTS {
            assert_eq!(bad(&mut s, t0), Ok(Err(Reject::SlotOutOfRange(3))));
        }
        // Spread out, rejects are fine.
        let later = t0 + REJECT_WINDOW;
        assert_eq!(bad(&mut s, later), Ok(Err(Reject::SlotOutOfRange(3))));
        for _ in 1..MAX_REJECTS {
            assert!(bad(&mut s, later).unwrap().is_err());
        }
        assert_eq!(
            bad(&mut s, later).unwrap_err(),
            SessionError::TooManyRejects
        );
        // Accepted frames do not count.
        let mut s = ready(1);
        for _ in 0..3 * MAX_REJECTS {
            assert_eq!(send(&mut s, 0, 1, t0), Ok(0));
            let serial = s.request().unwrap().serial;
            s.release(serial, 0).unwrap();
        }
    }

    #[test]
    fn errors_say_what_went_wrong() {
        let e = SessionError::NotHeld(3).to_string();
        assert!(e.contains("NotHeld(3)"), "{e}");
    }
}
