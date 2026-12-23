// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Teno's side of the frame socket: the helper's frames, checked, handed
//! to a [`FrameSink`].
//!
//! The sink is where the frames go. For now that is a trait: the Wayland
//! importer, which attaches each buffer to a subsurface of the window,
//! comes after spike S5b. It gives the compositor's dmabuf feedback and
//! the size to render at, and gets [`ValidatedFrame`]s only: nothing the
//! helper says reaches it unchecked (ADR 0032).
//!
//! [`Session`] is the protocol with no I/O: hello, then the formats and
//! the size, then frames, each validated against the size the helper
//! acknowledged. A frame the validator rejects is dropped and its slot
//! handed back; [`MAX_REJECTS`] in a row end the session, as does any
//! error from the helper or a message out of order. One thread per
//! helper process ([`run`]) carries it out.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use frame::channel::{Channel, ChannelError, TenoEnd};
use frame::wire::{MAX_SLOTS, VERSION};
use frame::{
    ErrorCode, Feedback, FormatList, ReceivedFd, Reject, Request, Size, ToHelper, ToTeno,
    ValidatedFrame, validate,
};
use rustix::io::Errno;

/// Rejected frames in a row that end the session.
pub const MAX_REJECTS: u32 = 8;

/// Where the helper's frames go.
pub trait FrameSink: Send {
    /// The compositor's dmabuf feedback for the video surface.
    fn feedback(&self) -> Feedback;

    /// The size to render at, in buffer pixels.
    fn size(&self) -> Size;

    /// A frame, checked. `release` hands its slot back to the helper;
    /// dropping it does too.
    fn frame(&mut self, frame: ValidatedFrame<OwnedFd>, release: FrameRelease);

    /// The helper made a new pool: every buffer imported so far is gone.
    fn reset(&mut self) {}
}

/// Why a frame session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionEnd {
    /// The socket closed: the helper exited, or was stopped.
    Closed,
    /// The helper broke the protocol (a message out of order, a version
    /// or pool size Teno does not speak).
    Protocol,
    /// The socket failed, or a message did not parse.
    Channel,
    /// Too many frames in a row were rejected; the last reason.
    Rejected(Reject),
    /// The helper reported an error.
    Helper(ErrorCode),
}

/// What [`run`] tells the player about the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameNotice {
    /// The first frame was accepted, in this format.
    Format {
        /// The DRM fourcc.
        fourcc: u32,
        /// The DRM modifier.
        modifier: u64,
    },
    /// The session ended.
    Ended(SessionEnd),
}

/// What the session does next.
#[derive(Debug)]
pub(crate) enum Step<F> {
    Send(ToHelper),
    Frame(ValidatedFrame<F>),
    /// Hand back the slot of a frame that was dropped.
    Release(u32),
    Reset,
    Notice(FrameNotice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    AwaitHello,
    Running,
    Ended,
}

/// The frame protocol on Teno's side, with no I/O.
#[derive(Debug)]
pub(crate) struct Session {
    phase: Phase,
    feedback: Feedback,
    pool_slots: u32,
    /// The size last asked for, and its serial.
    asked: (u32, Size),
    /// The size the helper acknowledged with a pool reset.
    acked: Option<Size>,
    rejects: u32,
    reported: bool,
}

impl Session {
    pub(crate) fn new(feedback: Feedback, size: Size) -> Self {
        Self {
            phase: Phase::AwaitHello,
            feedback,
            pool_slots: 0,
            asked: (1, size),
            acked: None,
            rejects: 0,
            reported: false,
        }
    }

    pub(crate) fn start() -> ToHelper {
        ToHelper::Hello {
            min_version: VERSION,
            max_version: VERSION,
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.phase == Phase::Ended
    }

    fn end<F>(&mut self, why: SessionEnd) -> Vec<Step<F>> {
        self.phase = Phase::Ended;
        vec![Step::Notice(FrameNotice::Ended(why))]
    }

    /// The channel failed or closed.
    pub(crate) fn lost<F>(&mut self, why: SessionEnd) -> Vec<Step<F>> {
        if self.ended() {
            return Vec::new();
        }
        self.end(why)
    }

    pub(crate) fn receive<F>(&mut self, message: ToTeno, fds: Vec<ReceivedFd<F>>) -> Vec<Step<F>> {
        match (self.phase, message) {
            (Phase::Ended, _) => Vec::new(),
            (
                Phase::AwaitHello,
                ToTeno::Hello {
                    version,
                    pool_slots,
                },
            ) => {
                if version != VERSION || !(1..=MAX_SLOTS).contains(&pool_slots) {
                    return self.end(SessionEnd::Protocol);
                }
                self.pool_slots = pool_slots;
                self.phase = Phase::Running;
                let (serial, size) = self.asked;
                vec![
                    Step::Send(ToHelper::Formats(FormatList::from_feedback(&self.feedback))),
                    Step::Send(ToHelper::SetSize { serial, size }),
                ]
            }
            (_, ToTeno::Error { code, .. }) => self.end(SessionEnd::Helper(code)),
            (Phase::AwaitHello, _) | (Phase::Running, ToTeno::Hello { .. }) => {
                self.end(SessionEnd::Protocol)
            }
            (Phase::Running, ToTeno::PoolReset { serial }) => {
                // An answer to an older request is not the size now.
                if serial != self.asked.0 {
                    return Vec::new();
                }
                self.acked = Some(self.asked.1);
                vec![Step::Reset]
            }
            (Phase::Running, ToTeno::FrameReady(frame)) => {
                let slot = frame.slot;
                // Before the first pool reset no size is agreed: the
                // validator gets one no frame can have.
                let request = Request {
                    size: self.acked.unwrap_or(Size {
                        width: 0,
                        height: 0,
                    }),
                    pool_slots: self.pool_slots,
                };
                match validate(&frame, fds, false, &self.feedback, &request) {
                    Ok(valid) => {
                        self.rejects = 0;
                        let mut steps = Vec::new();
                        if !self.reported {
                            self.reported = true;
                            steps.push(Step::Notice(FrameNotice::Format {
                                fourcc: valid.fourcc(),
                                modifier: valid.modifier(),
                            }));
                        }
                        steps.push(Step::Frame(valid));
                        steps
                    }
                    Err(reject) => {
                        self.rejects += 1;
                        if self.rejects >= MAX_REJECTS {
                            return self.end(SessionEnd::Rejected(reject));
                        }
                        if slot < self.pool_slots {
                            vec![Step::Release(slot)]
                        } else {
                            Vec::new()
                        }
                    }
                }
            }
        }
    }
}

/// Hands a frame's slot back to the helper, once: by
/// [`FrameRelease::release`] or when dropped.
pub struct FrameRelease {
    end: Arc<TenoEnd>,
    slot: u32,
    done: bool,
}

impl std::fmt::Debug for FrameRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameRelease")
            .field("slot", &self.slot)
            .finish_non_exhaustive()
    }
}

impl FrameRelease {
    /// The slot it hands back.
    #[must_use]
    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// Hands the slot back now.
    pub fn release(mut self) {
        self.send();
    }

    fn send(&mut self) {
        if !self.done {
            self.done = true;
            // A closed socket means the session is over anyway.
            let _ = self.end.send(&ToHelper::FrameReleased { slot: self.slot });
        }
    }
}

impl Drop for FrameRelease {
    fn drop(&mut self) {
        self.send();
    }
}

/// Runs the session on `socket` (Teno's end of the frame socket) until
/// it ends, telling `notify` what happened. Blocks: run it on a thread
/// of its own.
pub fn run(socket: OwnedFd, sink: &mut dyn FrameSink, notify: &dyn Fn(FrameNotice)) {
    let end = Arc::new(TenoEnd::new(Channel::from_fd(socket)));
    let mut session = Session::new(sink.feedback(), sink.size());
    let mut steps = if end.send(&Session::start()).is_ok() {
        Vec::new()
    } else {
        session.lost(SessionEnd::Closed)
    };
    loop {
        for step in steps.drain(..) {
            match step {
                Step::Send(message) => {
                    if end.send(&message).is_err() {
                        steps_after_loss(&mut session, notify);
                        return;
                    }
                }
                Step::Frame(frame) => {
                    let release = FrameRelease {
                        end: Arc::clone(&end),
                        slot: frame.slot(),
                        done: false,
                    };
                    sink.frame(frame, release);
                }
                Step::Release(slot) => {
                    let _ = end.send(&ToHelper::FrameReleased { slot });
                }
                Step::Reset => sink.reset(),
                Step::Notice(notice) => notify(notice),
            }
        }
        if session.ended() {
            return;
        }
        steps = match end.recv() {
            Ok((message, fds)) => session.receive(message, fds),
            Err(ChannelError::Io(Errno::INTR | Errno::AGAIN)) => Vec::new(),
            Err(ChannelError::Closed) => session.lost(SessionEnd::Closed),
            Err(_) => session.lost(SessionEnd::Channel),
        };
    }
}

fn steps_after_loss(session: &mut Session, notify: &dyn Fn(FrameNotice)) {
    for step in session.lost::<OwnedFd>(SessionEnd::Closed) {
        if let Step::Notice(notice) = step {
            notify(notice);
        }
    }
}

#[cfg(test)]
mod tests;
