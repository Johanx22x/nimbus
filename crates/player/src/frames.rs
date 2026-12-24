// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Teno's side of the frame socket: the helper's frames, checked, handed
//! to a [`FrameSink`].
//!
//! The sink is where the frames go. For now that is a trait: the Wayland
//! importer, which attaches each buffer to a subsurface of the window,
//! comes after spike S5b's stall investigation. It gives the
//! compositor's dmabuf feedback and the size to render at, and gets
//! [`ValidatedFrame`]s only: nothing the helper says reaches it unchecked
//! (ADR 0032).
//!
//! `Driver` is the protocol with no I/O, around the frame crate's
//! [`frame::Session`], which holds what the checks need across frames
//! (held slots, pinned buffers, serials, the reject cap): hello, then
//! the formats and the size, then frames. Releases go through it too, so
//! a slot is handed back once, for the frame it holds. So do the
//! frames' fates on screen ([`FramePresentation`]), one per frame, which
//! the helper uses for A/V sync (spike S5e). One thread per helper
//! process ([`run`]) carries it out, polling the non-blocking socket and
//! the sink's releases and reports together.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use frame::channel::{Channel, ChannelError, TenoEnd};
use frame::session::SessionError;
use frame::wire::VERSION;
use frame::{
    ErrorCode, Fate, Feedback, FormatList, FrameReady, ReceivedFd, Session, Size, ToHelper, ToTeno,
    ValidatedFrame,
};
use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd, poll};
use rustix::io::Errno;

/// Where the helper's frames go: the importer (S5b), later.
///
/// What S5b found binds the importer, so it is part of this contract:
///
/// - **Readiness**: never commit a buffer whose dmabuf does not poll
///   readable ([`is_readable`]); release it straight back instead. Never
///   enter sync mode while the buffer on screen is not readable. (The
///   helper sends a frame only once its GPU fence has signalled, since
///   protocol version 1 has no fence fd, so a frame that is not
///   readable is one the helper should not have sent.)
/// - **Viewport**: set only the destination size, from
///   [`FrameSink::size`]; never a source rectangle.
/// - **Stale frames**: a frame received before [`FrameSink::reset`] is
///   of the old pool; the session drops those before they get here.
/// - **Presentation**: request `wp_presentation` feedback for every
///   commit of a frame and report it through the frame's
///   [`FramePresentation`] ([`FrameRelease::presentation`]): `presented`
///   with the time on `CLOCK_MONOTONIC` (the clock `wp_presentation`
///   announces; report nothing for another clock) and the refresh,
///   `discarded`, or nothing (drop it) for a frame never committed. The
///   helper's A/V sync depends on it: without reports the picture stays
///   late by the compositor's latency (s5e.md). Its
///   [`ValidatedFrame::present_at`] is when the helper wants it shown.
pub trait FrameSink: Send {
    /// The compositor's dmabuf feedback for the video surface, with the
    /// main device's exporter ([`frame::channel::main_exporter`]).
    fn feedback(&self) -> Feedback;

    /// The size to render at, in buffer pixels.
    fn size(&self) -> Size;

    /// A frame, checked. `release` hands its slot back to the helper
    /// (from any thread); dropping it does too.
    fn frame(&mut self, frame: ValidatedFrame<OwnedFd>, release: FrameRelease);

    /// The helper made a new pool: every buffer imported so far is gone.
    fn reset(&mut self) {}

    /// The helper process the frames come from, before its first frame:
    /// a sink that finds the compositor stalled on one of its buffers
    /// kills it (S5b's watchdog).
    fn helper(&mut self, helper: crate::process::HelperKill) {
        let _ = helper;
    }
}

/// Whether every plane of `frame` polls readable now: its GPU work is
/// done (implicit sync). S5b's readiness check, for the importer.
#[must_use]
pub fn is_readable(frame: &ValidatedFrame<OwnedFd>) -> bool {
    let mut fds: Vec<PollFd<'_>> = frame
        .planes()
        .iter()
        .map(|p| PollFd::new(p.fd(), PollFlags::IN))
        .collect();
    let zero = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    matches!(poll(&mut fds, Some(&zero)), Ok(n) if n == fds.len())
        && fds.iter().all(|f| f.revents().contains(PollFlags::IN))
}

/// Why a frame session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionEnd {
    /// The socket closed: the helper exited, or was stopped.
    Closed,
    /// The helper's hello was not one Teno speaks, or came out of
    /// order.
    Protocol,
    /// The socket failed, or a message did not parse.
    Channel,
    /// The frame crate's session ended it (too many rejects, a frame
    /// before any size, a serial not asked for).
    Session(SessionError),
    /// The helper reported an error.
    Helper(ErrorCode),
    /// The helper did not answer the hello in time.
    NoAnswer,
    /// Teno stopped it ([`Stopper::stop`]).
    Stopped,
}

/// Ends a [`run`] from another thread, whatever the helper does: Teno
/// never waits on the peer to close the socket (a fork of the helper
/// may hold it open).
#[derive(Clone, Debug)]
pub struct Stopper(Arc<OwnedFd>);

impl Stopper {
    fn new() -> Result<Self, SessionEnd> {
        eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map(|fd| Self(Arc::new(fd)))
            .map_err(|_| SessionEnd::Channel)
    }

    /// Ends the session: [`run`] returns soon after, with
    /// [`SessionEnd::Stopped`].
    pub fn stop(&self) {
        let _ = rustix::io::write(&*self.0, &1u64.to_ne_bytes());
    }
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

/// What the driver does next.
#[derive(Debug)]
pub(crate) enum Step<F> {
    Send(ToHelper),
    Frame(ValidatedFrame<F>),
    Reset,
    Notice(FrameNotice),
}

/// The frame protocol on Teno's side, with no I/O.
#[derive(Debug)]
pub(crate) struct Driver {
    feedback: Feedback,
    size: Size,
    /// `None` until the helper's hello.
    session: Option<Session>,
    ended: bool,
    reported: bool,
}

impl Driver {
    pub(crate) fn new(feedback: Feedback, size: Size) -> Self {
        Self {
            feedback,
            size,
            session: None,
            ended: false,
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
        self.ended
    }

    fn end<F>(&mut self, why: SessionEnd) -> Vec<Step<F>> {
        if self.ended {
            return Vec::new();
        }
        self.ended = true;
        vec![Step::Notice(FrameNotice::Ended(why))]
    }

    /// The channel failed or closed.
    pub(crate) fn lost<F>(&mut self, why: SessionEnd) -> Vec<Step<F>> {
        self.end(why)
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "each message is handed over as it came off the socket"
    )]
    pub(crate) fn receive<F>(
        &mut self,
        message: ToTeno,
        fds: Vec<ReceivedFd<F>>,
        now: Instant,
    ) -> Vec<Step<F>> {
        if self.ended {
            return Vec::new();
        }
        if let ToTeno::Error { code, .. } = message {
            return self.end(SessionEnd::Helper(code));
        }
        let Some(session) = self.session.as_mut() else {
            let ToTeno::Hello {
                version,
                pool_slots,
            } = message
            else {
                return self.end(SessionEnd::Protocol);
            };
            if version != VERSION {
                return self.end(SessionEnd::Protocol);
            }
            let mut session = match Session::new(pool_slots) {
                Ok(session) => session,
                Err(e) => return self.end(SessionEnd::Session(e)),
            };
            let size = session.set_size(self.size);
            self.session = Some(session);
            let mut steps = vec![Step::Send(ToHelper::Formats(FormatList::from_feedback(
                &self.feedback,
            )))];
            steps.extend(size.map(Step::Send));
            return steps;
        };
        match message {
            ToTeno::Hello { .. } => self.end(SessionEnd::Protocol),
            ToTeno::PoolReset { serial } => match session.pool_reset(serial) {
                Ok(next) => {
                    let mut steps = vec![Step::Reset];
                    steps.extend(next.map(Step::Send));
                    steps
                }
                Err(e) => self.end(SessionEnd::Session(e)),
            },
            ToTeno::FrameReady(frame) => self.frame(&frame, fds, now),
            ToTeno::Error { .. } => unreachable!("handled above"),
        }
    }

    fn frame<F>(
        &mut self,
        frame: &FrameReady,
        fds: Vec<ReceivedFd<F>>,
        now: Instant,
    ) -> Vec<Step<F>> {
        let Some(session) = self.session.as_mut() else {
            return self.end(SessionEnd::Protocol);
        };
        match session.frame(frame, fds, false, &self.feedback, now) {
            Ok(Ok(valid)) => {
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
            Ok(Err(reject)) => Session::answer(reject, frame)
                .map(Step::Send)
                .into_iter()
                .collect(),
            Err(e) => self.end(SessionEnd::Session(e)),
        }
    }

    /// The sink learnt what became of a frame on screen.
    pub(crate) fn presented<F>(&mut self, frame: Released, fate: Fate) -> Vec<Step<F>> {
        if self.ended {
            return Vec::new();
        }
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        session
            .presented(frame.serial, frame.slot, frame.sequence, fate)
            .map(Step::Send)
            .into_iter()
            .collect()
    }

    /// The sink let go of a frame.
    pub(crate) fn released<F>(&mut self, release: Released) -> Vec<Step<F>> {
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        if self.ended {
            return Vec::new();
        }
        match session.release(release.serial, release.slot, release.sequence) {
            Ok(message) => message.map(Step::Send).into_iter().collect(),
            Err(e) => self.end(SessionEnd::Session(e)),
        }
    }
}

/// A frame the sink let go of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Released {
    pub(crate) serial: u32,
    pub(crate) slot: u32,
    pub(crate) sequence: u64,
}

/// What the sink tells the session thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SinkEvent {
    Released(Released),
    Presented(Released, Fate),
}

/// The way back to the session thread: a channel and the eventfd that
/// wakes its poll.
#[derive(Clone, Debug)]
pub(crate) struct Back {
    pub(crate) to: Sender<SinkEvent>,
    pub(crate) wake: Arc<OwnedFd>,
}

impl Back {
    fn send(&self, event: SinkEvent) {
        // A session that is over takes no more.
        if self.to.send(event).is_ok() {
            let _ = rustix::io::write(&*self.wake, &1u64.to_ne_bytes());
        }
    }
}

/// Hands a frame's slot back to the helper, once: by
/// [`FrameRelease::release`] or when dropped. The session thread sends
/// the release; one for a frame of an older pool is dropped there.
///
/// If the sink never took the frame's [`FramePresentation`], the frame
/// counts as not shown when it is released.
pub struct FrameRelease {
    frame: Released,
    back: Back,
    done: bool,
    /// The presentation report is still here, not taken.
    report: bool,
}

impl std::fmt::Debug for FrameRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameRelease")
            .field("slot", &self.frame.slot)
            .finish_non_exhaustive()
    }
}

impl FrameRelease {
    pub(crate) fn new(frame: Released, back: Back) -> Self {
        Self {
            frame,
            back,
            done: false,
            report: true,
        }
    }

    /// The slot it hands back.
    #[must_use]
    pub fn slot(&self) -> u32 {
        self.frame.slot
    }

    /// The frame's presentation report, the first time: keep it with the
    /// commit's `wp_presentation_feedback`, which may outlive the buffer.
    pub fn presentation(&mut self) -> Option<FramePresentation> {
        std::mem::take(&mut self.report).then(|| FramePresentation {
            frame: self.frame,
            back: self.back.clone(),
            done: false,
        })
    }

    /// Hands the slot back now.
    pub fn release(mut self) {
        self.send();
    }

    fn send(&mut self) {
        if !self.done {
            self.done = true;
            if std::mem::take(&mut self.report) {
                self.back
                    .send(SinkEvent::Presented(self.frame, Fate::NotShown));
            }
            self.back.send(SinkEvent::Released(self.frame));
        }
    }
}

/// Tells the helper what became of a frame on screen, once: by
/// [`FramePresentation::presented`] or [`FramePresentation::discarded`],
/// or "not shown" when dropped.
pub struct FramePresentation {
    frame: Released,
    back: Back,
    done: bool,
}

impl std::fmt::Debug for FramePresentation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FramePresentation")
            .field("slot", &self.frame.slot)
            .field("sequence", &self.frame.sequence)
            .finish_non_exhaustive()
    }
}

impl FramePresentation {
    /// The compositor showed the frame at `time_ns` on
    /// `CLOCK_MONOTONIC`, on an output refreshing every `refresh_ns`
    /// (0 if unknown): `wp_presentation_feedback.presented`.
    pub fn presented(mut self, time_ns: u64, refresh_ns: u32) {
        self.send(Fate::Presented {
            time_ns,
            refresh_ns,
        });
    }

    /// The compositor dropped the frame unseen
    /// (`wp_presentation_feedback.discarded`).
    pub fn discarded(mut self) {
        self.send(Fate::Discarded);
    }

    fn send(&mut self, fate: Fate) {
        if !self.done {
            self.done = true;
            self.back.send(SinkEvent::Presented(self.frame, fate));
        }
    }
}

impl Drop for FramePresentation {
    fn drop(&mut self) {
        self.send(Fate::NotShown);
    }
}

/// Frame releases whose reports a test reads, for sinks' tests.
#[cfg(feature = "test-support")]
pub mod testing {
    use std::sync::Arc;
    use std::sync::mpsc;

    use frame::Fate;
    use rustix::event::{EventfdFlags, eventfd};

    use super::{Back, FrameRelease, Released, SinkEvent};

    /// What the sink told the helper about a frame.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Told {
        /// Its slot back.
        Released,
        /// Its fate on screen.
        Presented(Fate),
    }

    /// The other end of [`release`].
    #[derive(Debug)]
    pub struct Reports(mpsc::Receiver<SinkEvent>);

    impl Reports {
        /// Everything told so far, in order.
        #[must_use]
        pub fn told(&self) -> Vec<Told> {
            self.0
                .try_iter()
                .map(|e| match e {
                    SinkEvent::Released(_) => Told::Released,
                    SinkEvent::Presented(_, fate) => Told::Presented(fate),
                })
                .collect()
        }
    }

    /// A release for slot `slot`, whose reports go to [`Reports`].
    ///
    /// # Panics
    /// When no eventfd can be made.
    #[must_use]
    pub fn release(slot: u32, sequence: u64) -> (FrameRelease, Reports) {
        let (to, from) = mpsc::channel();
        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).expect("an eventfd");
        let back = Back {
            to,
            wake: Arc::new(wake),
        };
        let frame = Released {
            serial: 0,
            slot,
            sequence,
        };
        (FrameRelease::new(frame, back), Reports(from))
    }
}

impl Drop for FrameRelease {
    fn drop(&mut self) {
        self.send();
    }
}

/// Teno's end of a helper's frame socket once the helper has answered
/// the hello.
pub struct Greeted {
    end: TenoEnd,
    hello: ToTeno,
    stop: Stopper,
}

impl Greeted {
    /// The helper's hello.
    #[must_use]
    pub fn hello(&self) -> &ToTeno {
        &self.hello
    }

    /// What ends the [`run`] of this session.
    #[must_use]
    pub fn stopper(&self) -> Stopper {
        self.stop.clone()
    }
}

impl std::fmt::Debug for Greeted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Greeted")
            .field("hello", &self.hello)
            .finish_non_exhaustive()
    }
}

/// Sends the hello on `socket` and waits up to `timeout` for the
/// helper's. The helper answers only once its render context exists,
/// and libmpv refuses a file that comes before (`vo=libmpv`: "No render
/// context set"), so Teno loads nothing until this returns.
///
/// # Errors
/// [`SessionEnd`]: no answer in time ([`SessionEnd::NoAnswer`]), an
/// error from the helper, or anything but a hello.
pub fn greet(socket: OwnedFd, timeout: std::time::Duration) -> Result<Greeted, SessionEnd> {
    let end = TenoEnd::new(Channel::from_fd(socket)).map_err(|_| SessionEnd::Channel)?;
    let stop = Stopper::new()?;
    end.send(&Driver::start()).map_err(|e| channel_end(&e))?;
    let deadline = Instant::now() + timeout;
    loop {
        match end.recv().map_err(|e| channel_end(&e))? {
            Some((hello @ ToTeno::Hello { .. }, _)) => return Ok(Greeted { end, hello, stop }),
            Some((ToTeno::Error { code, .. }, _)) => return Err(SessionEnd::Helper(code)),
            Some(_) => return Err(SessionEnd::Protocol),
            None => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(SessionEnd::NoAnswer);
        }
        let wait = rustix::event::Timespec {
            tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        let mut fds = [PollFd::new(&end, PollFlags::IN)];
        match poll(&mut fds, Some(&wait)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(_) => return Err(SessionEnd::Channel),
        }
    }
}

/// Runs the session that [`greet`] started until it ends, telling
/// `notify` what happened, or until its [`Stopper`] stops it. Blocks:
/// run it on a thread of its own.
pub fn run(greeted: Greeted, sink: &mut dyn FrameSink, notify: &dyn Fn(FrameNotice)) {
    serve(greeted, sink, notify, &|fd| fd);
}

/// [`run`], each received fd passed through `measured` first: the
/// identity, but for tests that give memfds the facts of a dmabuf.
fn serve(
    greeted: Greeted,
    sink: &mut dyn FrameSink,
    notify: &dyn Fn(FrameNotice),
    measured: &dyn Fn(ReceivedFd<OwnedFd>) -> ReceivedFd<OwnedFd>,
) {
    let mut driver = Driver::new(sink.feedback(), sink.size());
    let Greeted { end, hello, stop } = greeted;
    let Ok(wake) = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK) else {
        notify(FrameNotice::Ended(SessionEnd::Channel));
        return;
    };
    let wake = Arc::new(wake);
    let (to, events) = mpsc::channel();
    let back = Back {
        to,
        wake: Arc::clone(&wake),
    };
    let mut steps = driver.receive::<OwnedFd>(hello, Vec::new(), Instant::now());
    loop {
        while !steps.is_empty() {
            for step in std::mem::take(&mut steps) {
                match step {
                    Step::Send(message) => {
                        if let Err(e) = end.send(&message) {
                            steps.extend(driver.lost(channel_end(&e)));
                        }
                    }
                    Step::Frame(frame) => {
                        let release = FrameRelease::new(
                            Released {
                                serial: frame.serial(),
                                slot: frame.slot(),
                                sequence: frame.sequence(),
                            },
                            back.clone(),
                        );
                        sink.frame(frame, release);
                    }
                    Step::Reset => sink.reset(),
                    Step::Notice(notice) => notify(notice),
                }
            }
        }
        if driver.ended() {
            return;
        }
        let mut fds = [
            PollFd::new(&end, PollFlags::IN),
            PollFd::new(&*wake, PollFlags::IN),
            PollFd::new(&*stop.0, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(_) => {
                steps.extend(driver.lost(SessionEnd::Channel));
                continue;
            }
        }
        if !fds[2].revents().is_empty() {
            steps.extend(driver.lost(SessionEnd::Stopped));
            continue;
        }
        let mut buf = [0u8; 8];
        let _ = rustix::io::read(&*wake, &mut buf);
        for event in events.try_iter() {
            steps.extend(match event {
                SinkEvent::Released(release) => driver.released(release),
                SinkEvent::Presented(frame, fate) => driver.presented(frame, fate),
            });
        }
        // Everything waiting, so one poll serves a burst.
        while !driver.ended() {
            match end.recv() {
                Ok(Some((message, fds))) => {
                    let fds = fds.into_iter().map(measured).collect();
                    steps.extend(driver.receive(message, fds, Instant::now()));
                }
                Ok(None) => break,
                Err(e) => steps.extend(driver.lost(channel_end(&e))),
            }
        }
    }
}

fn channel_end(e: &ChannelError) -> SessionEnd {
    match e {
        // A send to a helper that has gone fails rather than reads 0.
        ChannelError::Closed | ChannelError::Io(Errno::PIPE | Errno::CONNRESET) => {
            SessionEnd::Closed
        }
        _ => SessionEnd::Channel,
    }
}

#[cfg(test)]
mod tests;
