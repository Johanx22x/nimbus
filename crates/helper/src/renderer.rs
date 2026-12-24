// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The render thread: it owns EGL, the render context and the pool, and
//! carries out what the [`Session`] decides.
//!
//! One `poll` waits on everything the thread reacts to:
//!
//! - the frame socket (a message from Nimbus, or its end);
//! - the update signal (mpv has a frame, or wants a redraw);
//! - the fence of the frame in flight (the GPU is done with it, so it
//!   may go to Nimbus: the protocol has no fence fd);
//! - the stop signal (the core shut down).
//!
//! The thread never waits on the core (`render.h`, advanced control): it
//! calls no property or command. It only blocks in
//! `mpv_render_context_render` until the frame's display time
//! (`block_for_target_time`, mpv's default), which paces playback, and
//! reports the swap right after the send. Spike S5e measured that as the
//! ideal cadence; reporting the swap at the presentation instead halved
//! the frame rate once the presentation took two refreshes
//! (`docs/spikes/s5e.md`).
//!
//! Each frame goes out with its target time on `CLOCK_MONOTONIC`, and
//! Nimbus's reports of when frames were shown feed the A/V sync
//! (`pacing.rs`): the delay it asks for goes to the core thread, which
//! sets it.

use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;

use frame::channel::{ChannelError, HelperEnd};
use render::{
    AllowList, BufferPool, Context, Core, Display, Error, FormatModifier, Fourcc, GbmDevice,
    Modifier, PoolConfig, RenderContext, RenderOptions, RenderParams, Sequence, SlotId, Waker,
};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;

use crate::pacing::{AvSync, DelayRequest};
use crate::session::{Action, Failure, Outgoing, Session};
use crate::wire;

/// Buffers in the pool: four, as spike S5b settled on.
pub const POOL_SLOTS: u8 = 4;

/// Why the render thread ended.
#[derive(Debug)]
pub enum End {
    /// Nimbus closed the frame socket or asked for shutdown, or the core
    /// stopped: the normal ends.
    Done,
    /// The GPU could not be set up; Nimbus was told.
    Setup(Error),
    /// The socket failed, or Nimbus broke the protocol.
    Session(String),
}

/// What the render thread is given.
pub struct Inputs<'a> {
    /// The render node Nimbus granted.
    pub node: &'a Path,
    /// The core, for the render context.
    pub core: Core,
    /// The frame socket.
    pub channel: HelperEnd,
    /// Readable when the core has shut down.
    pub stop: OwnedFd,
    /// Where the A/V sync's delay goes, for the core thread to set.
    pub delay: Arc<DelayRequest>,
    /// Wakes the core thread to set it.
    pub waker: Waker,
    /// Print each full A/V sync window to standard error
    /// (`NIMBUS_DEBUG_AVSYNC=1`, `main.rs`).
    pub debug_avsync: bool,
}

/// `CLOCK_MONOTONIC` now, in nanoseconds.
fn monotonic_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(t.tv_sec).unwrap_or(0) * 1_000_000_000 + u64::try_from(t.tv_nsec).unwrap_or(0)
}

/// A target time on mpv's clock as `CLOCK_MONOTONIC` ns, given
/// `offset_ns` (monotonic minus mpv's clock); 0 ("as soon as possible")
/// for none, or one that does not fit.
fn to_monotonic(target_ns: Option<i64>, offset_ns: i64) -> u64 {
    target_ns
        .and_then(|t| t.checked_add(offset_ns))
        .and_then(|t| u64::try_from(t).ok())
        .unwrap_or(0)
}

/// A frame's `pts_ns` for Nimbus: its target on `CLOCK_MONOTONIC`, or 0
/// for a redraw. mpv gives a redraw no target (`vo.c` sets its pts to
/// 0); one that had any would be a time already past, and the A/V sync
/// would take its lateness for the compositor's.
fn frame_pts(target_ns: Option<i64>, redraw: bool, offset_ns: i64) -> u64 {
    if redraw {
        0
    } else {
        to_monotonic(target_ns, offset_ns)
    }
}

/// The GPU side, made on this thread (an EGL context is current on one
/// thread). Field order is drop order: the pool and the render context
/// go before the context they use.
struct Gpu {
    pool: Option<BufferPool>,
    rc: RenderContext,
    gbm: Option<GbmDevice>,
    context: Context,
    _display: Display,
    /// `CLOCK_MONOTONIC` minus mpv's clock: mpv's clock is
    /// `CLOCK_MONOTONIC` from an origin of its own, so one offset
    /// converts every target time.
    offset_ns: i64,
}

/// A frame rendered, its fence pending.
struct Rendered {
    slot: SlotId,
    sequence: Sequence,
    fence: OwnedFd,
    /// Its target time on `CLOCK_MONOTONIC`, 0 if none.
    pts_ns: u64,
}

impl Gpu {
    fn open(node: &Path, core: &Core) -> Result<Self, Error> {
        let display = Display::open(node)?;
        let context = display.create_context()?;
        // GBM is the second way to get a buffer; export is tried first.
        let gbm = GbmDevice::open(node).ok();
        let rc = RenderContext::new(
            core,
            &context,
            RenderParams {
                advanced_control: true,
                drm_render_fd: None,
            },
        )?;
        let offset_ns = i64::try_from(monotonic_ns()).unwrap_or(0) - core.clock_ns();
        Ok(Self {
            pool: None,
            rc,
            gbm,
            context,
            _display: display,
            offset_ns,
        })
    }

    fn build(&mut self, width: u32, height: u32, formats: &[(u32, u64)]) -> Result<(), Failure> {
        // The old buffers go first: Nimbus's imports keep their memory
        // alive, the pool's own references need not.
        self.pool = None;
        let config = PoolConfig::new(width, height, POOL_SLOTS).map_err(|_| Failure::Allocation)?;
        let allow = AllowList::new(formats.iter().map(|&(fourcc, modifier)| FormatModifier {
            fourcc: Fourcc(fourcc),
            modifier: Modifier(modifier),
        }));
        match BufferPool::new(&self.context, self.gbm.as_ref(), config, &allow) {
            Ok(pool) => {
                self.pool = Some(pool);
                Ok(())
            }
            Err(Error::NoFormat(_)) => Err(Failure::NoUsableFormat),
            Err(_) => Err(Failure::Allocation),
        }
    }

    /// Renders mpv's next frame into a free slot. `None` when every slot
    /// is with Nimbus.
    fn render(&mut self) -> Option<Result<Rendered, Error>> {
        let pool = self.pool.as_mut()?;
        let slot = pool.acquire()?;
        let result = (|| {
            let info = self.rc.next_frame_info()?;
            self.rc.render(
                pool.target(slot)?,
                RenderOptions {
                    block_for_target_time: true,
                },
            )?;
            let fence = self.context.fence()?;
            let frame = pool.submit(slot, fence, info)?;
            Ok((
                frame.sequence,
                frame.fence,
                frame_pts(frame.target_time_ns, frame.redraw, self.offset_ns),
            ))
        })();
        Some(match result {
            Ok((sequence, fence, pts_ns)) => Ok(Rendered {
                slot,
                sequence,
                fence,
                pts_ns,
            }),
            Err(e) => {
                let _ = pool.abandon(slot);
                Err(e)
            }
        })
    }
}

/// Runs the render thread until the session ends.
#[must_use]
pub fn run(inputs: Inputs<'_>) -> End {
    let Inputs {
        node,
        core,
        channel,
        stop,
        delay,
        waker,
        debug_avsync,
    } = inputs;
    let mut av = Pacing::new(delay, waker, debug_avsync);
    let mut gpu = match Gpu::open(node, &core) {
        Ok(gpu) => gpu,
        Err(e) => {
            let _ = send(
                &channel,
                &Outgoing::Error {
                    failure: Failure::Render,
                    detail: 0,
                },
            );
            return End::Setup(e);
        }
    };
    drop(core);
    let mut session = Session::new((frame::wire::VERSION, frame::wire::VERSION), POOL_SLOTS);
    let mut fence: Option<OwnedFd> = None;
    // mpv asked for a frame that could not be drawn yet (no pool, no
    // free slot, a frame in flight).
    let mut due = false;
    loop {
        if due && session.may_render() {
            match gpu.render() {
                None => {}
                Some(Ok(r)) => {
                    due = false;
                    session.rendered(r.slot.0, r.sequence.0, r.pts_ns);
                    fence = Some(r.fence);
                }
                Some(Err(_)) => {
                    due = false;
                    let actions = session.render_failed(0);
                    if let Err(end) = apply(
                        &mut gpu,
                        &channel,
                        &mut session,
                        &mut fence,
                        &mut av,
                        actions,
                    ) {
                        return end;
                    }
                }
            }
        }
        let ready = match wait(&channel, &gpu, &stop, fence.as_ref()) {
            Ok(ready) => ready,
            Err(e) => return End::Session(format!("poll: {e}")),
        };
        if ready.stop {
            return End::Done;
        }
        if ready.update {
            gpu.rc.signal().clear();
            match gpu.rc.update() {
                Ok(flags) => due |= flags.frame,
                Err(e) => return End::Session(format!("update: {e}")),
            }
        }
        let mut actions = Vec::new();
        if ready.fence {
            fence = None;
            actions.extend(session.fence_signalled());
        }
        if ready.channel {
            match receive(&channel, &mut session) {
                Ok(more) => actions.extend(more),
                Err(end) => return end,
            }
        }
        let rebuilt = actions
            .iter()
            .any(|a| matches!(a, Action::BuildPool { .. }));
        if let Err(end) = apply(
            &mut gpu,
            &channel,
            &mut session,
            &mut fence,
            &mut av,
            actions,
        ) {
            return end;
        }
        // A new pool needs a first frame at its size, which mpv will not
        // ask for. (A frame waiting for a free slot is still due.)
        if rebuilt {
            due = true;
        }
        if session.ended() {
            return End::Done;
        }
    }
}

/// Every message from Nimbus waiting on the socket, through the session.
/// The socket blocks, so each one after the first is read only once
/// `poll` says there is one: a loop iteration takes them all, rather
/// than one between two frames while the reports pile up.
fn receive(channel: &HelperEnd, session: &mut Session) -> Result<Vec<Action>, End> {
    let mut actions = Vec::new();
    loop {
        match channel.recv() {
            Ok(message) => {
                let more = session
                    .receive(wire::incoming(message))
                    .map_err(|violation| {
                        let _ = send(
                            channel,
                            &Outgoing::Error {
                                failure: Failure::Internal,
                                detail: 0,
                            },
                        );
                        End::Session(format!("{violation:?}"))
                    })?;
                actions.extend(more);
            }
            Err(ChannelError::Closed) => return Err(End::Done),
            Err(ChannelError::Io(Errno::AGAIN | Errno::INTR)) => return Ok(actions),
            Err(e) => return Err(End::Session(e.to_string())),
        }
        if !readable_now(channel) {
            return Ok(actions);
        }
    }
}

/// Whether a message waits on the socket, without blocking.
fn readable_now(channel: &HelperEnd) -> bool {
    let mut fds = [PollFd::new(channel, PollFlags::IN)];
    let zero = rustix::time::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    loop {
        match poll(&mut fds, Some(&zero)) {
            Ok(n) => return n > 0,
            Err(Errno::INTR) => {}
            Err(_) => return false,
        }
    }
}

/// Which of the polled fds are ready.
#[derive(Clone, Copy, Debug, Default)]
#[expect(clippy::struct_excessive_bools, reason = "one flag per polled fd")]
struct Ready {
    channel: bool,
    update: bool,
    fence: bool,
    stop: bool,
}

fn wait(
    channel: &HelperEnd,
    gpu: &Gpu,
    stop: &OwnedFd,
    fence: Option<&OwnedFd>,
) -> Result<Ready, Errno> {
    let readable = |f: PollFlags| f.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR);
    let mut fds = vec![
        PollFd::new(channel, PollFlags::IN),
        PollFd::new(gpu.rc.signal(), PollFlags::IN),
        PollFd::new(stop, PollFlags::IN),
    ];
    if let Some(fence) = fence {
        fds.push(PollFd::new(fence, PollFlags::IN));
    }
    loop {
        match poll(&mut fds, None) {
            Ok(_) => break,
            Err(Errno::INTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Ready {
        channel: readable(fds[0].revents()),
        update: readable(fds[1].revents()),
        stop: readable(fds[2].revents()),
        fence: fds.get(3).is_some_and(|f| readable(f.revents())),
    })
}

fn send(channel: &HelperEnd, message: &Outgoing) -> Result<(), ChannelError> {
    channel.send(&wire::outgoing(message), &[])
}

/// The A/V sync and where its delay goes.
struct Pacing {
    sync: AvSync,
    delay: Arc<DelayRequest>,
    waker: Waker,
    /// Report each full window (the debug readout).
    debug: bool,
}

impl Pacing {
    fn new(delay: Arc<DelayRequest>, waker: Waker, debug: bool) -> Self {
        if debug {
            // Says the switch got through the sandbox.
            eprintln!("avsync readout on");
        }
        Self {
            sync: AvSync::default(),
            delay,
            waker,
            debug,
        }
    }

    /// Frame `sequence` was shown at `time_ns`, or not (`None`): a new
    /// delay goes to the core thread, which is woken to set it. Returns
    /// the readout's line for a full window, when it is on.
    fn presented(&mut self, sequence: u64, time_ns: Option<u64>) -> Option<String> {
        let window = self.sync.fate(sequence, time_ns, self.delay.applied())?;
        if let Some(ns) = window.ask {
            self.delay.put(ns);
            self.waker.wake();
        }
        self.debug.then(|| window.to_string())
    }
}

/// Carries out `actions`, and what building a pool leads to.
fn apply(
    gpu: &mut Gpu,
    channel: &HelperEnd,
    session: &mut Session,
    fence: &mut Option<OwnedFd>,
    av: &mut Pacing,
    actions: Vec<Action>,
) -> Result<(), End> {
    let fail = |e: ChannelError| End::Session(e.to_string());
    let mut queue = std::collections::VecDeque::from(actions);
    while let Some(action) = queue.pop_front() {
        match action {
            Action::Send(message) => send(channel, &message).map_err(fail)?,
            Action::BuildPool {
                width,
                height,
                formats,
            } => {
                *fence = None;
                av.sync.reset();
                let built = gpu.build(width, height, &formats);
                queue.extend(session.pool_built(built));
            }
            Action::Release { slot, sequence } => {
                if let Some(pool) = gpu.pool.as_mut() {
                    // A release the pool refuses (stale, or for a frame
                    // never sent) changes nothing: Nimbus only loses a slot.
                    let _ = pool.release(pool.generation(), SlotId(slot), Sequence(sequence));
                }
            }
            Action::SendFrame {
                slot,
                sequence,
                pts_ns,
            } => {
                let Some(pool) = gpu.pool.as_ref() else {
                    continue;
                };
                let buffers = pool.buffers();
                let Some(view) = buffers.iter().find(|b| b.slot == SlotId(slot)) else {
                    continue;
                };
                let message = wire::frame_ready(slot, sequence, pts_ns, pool.layout())
                    .map_err(|e| End::Session(e.to_owned()))?;
                let fds: Vec<_> = view.fds.iter().map(AsFd::as_fd).collect();
                // When it left: before the send and the swap, which are
                // not the frame's lateness.
                let at_ns = monotonic_ns();
                channel.send(&message, &fds).map_err(fail)?;
                gpu.rc.report_swap();
                av.sync.sent(sequence, pts_ns, at_ns);
            }
            Action::Presented { sequence, time_ns } => {
                if let Some(line) = av.presented(sequence, time_ns) {
                    eprintln!("{line}");
                }
            }
            Action::Exit => return Err(End::Done),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacing::{MIN_SAMPLES, WINDOW};
    use frame::channel::{AppEnd, pair};
    use frame::{Fate, ToHelper};
    use render::{Mpv, MpvOption, OptionSet};
    use std::time::{Duration, Instant};

    #[test]
    fn a_target_on_mpvs_clock_becomes_monotonic() {
        assert_eq!(to_monotonic(Some(1_000), 500), 1_500);
        assert_eq!(to_monotonic(Some(1_000), -400), 600);
        // None, before the epoch or past i64: as soon as possible.
        assert_eq!(to_monotonic(None, 500), 0);
        assert_eq!(to_monotonic(Some(100), -400), 0);
        assert_eq!(to_monotonic(Some(i64::MAX), 1), 0);
        // A redraw has no target, whatever mpv said.
        assert_eq!(frame_pts(Some(1_000), true, 500), 0);
        assert_eq!(frame_pts(Some(1_000), false, 500), 1_500);
        // The clock is in nanoseconds.
        let now = monotonic_ns();
        std::thread::sleep(Duration::from_millis(20));
        let waited = monotonic_ns() - now;
        assert!((20_000_000..1_000_000_000).contains(&waited), "{waited}");
    }

    #[test]
    fn a_full_window_of_reports_reaches_the_core_threads_request() {
        let mut options = OptionSet::new();
        options.set(MpvOption::text("vo", "null").unwrap());
        options.set(MpvOption::text("ao", "null").unwrap());
        let mut mpv = Mpv::new(&options).unwrap();
        // Whatever the core says at start-up, so that a wait below
        // returns early only for the wake-up.
        while mpv.wait_event(Some(Duration::from_millis(50))).is_some() {}
        let delay = Arc::new(DelayRequest::default());
        let mut av = Pacing {
            sync: AvSync::default(),
            delay: Arc::clone(&delay),
            waker: mpv.waker(),
            debug: false,
        };
        let period = WINDOW / 50;
        for seq in 1..=MIN_SAMPLES as u64 {
            let pts = 1_000_000_000 + seq * period;
            av.sync.sent(seq, pts, pts - 1_000_000);
            // The readout is off.
            assert_eq!(av.presented(seq, Some(pts + 30_000_000)), None);
            if seq < MIN_SAMPLES as u64 {
                assert!(!delay.pending(), "{seq}");
            }
        }
        assert_eq!(delay.take(), Some(30_000_000));
        // The core thread was woken to set it.
        let waited = Instant::now();
        let _ = mpv.wait_event(Some(Duration::from_secs(5)));
        assert!(waited.elapsed() < Duration::from_secs(2), "not woken");
        // Once mpv has it, the same lateness asks for nothing more; with
        // the readout on, the window is reported once, when full.
        delay.confirm(30_000_000);
        av.debug = true;
        let mut lines = Vec::new();
        for seq in 1..=MIN_SAMPLES as u64 {
            let pts = 10_000_000_000 + seq * period;
            av.sync.sent(seq, pts, pts - 1_000_000);
            lines.extend(av.presented(seq, Some(pts + 30_000_000)));
        }
        assert!(!delay.pending());
        assert_eq!(
            lines,
            [
                "avsync window: n=60 span=2.36s presented-target median=+30.00ms \
              p10=+30.00ms p90=+30.00ms audio-delay=+30.00ms (kept)"
            ]
        );
    }

    fn incoming(app: &AppEnd, messages: &[ToHelper]) {
        for m in messages {
            app.send(m).unwrap();
        }
    }

    #[test]
    fn every_waiting_message_is_read_in_one_go() {
        let (a, b) = pair().unwrap();
        let app = AppEnd::new(a).unwrap();
        let helper = HelperEnd::new(b);
        let mut session = Session::new((frame::wire::VERSION, frame::wire::VERSION), 4);
        incoming(
            &app,
            &[ToHelper::Hello {
                min_version: frame::wire::VERSION,
                max_version: frame::wire::VERSION,
            }],
        );
        assert_eq!(receive(&helper, &mut session).unwrap().len(), 1);
        let report = |sequence| ToHelper::FramePresented {
            serial: 1,
            slot: 0,
            sequence,
            fate: Fate::NotShown,
        };
        let size = ToHelper::SetSize {
            serial: 1,
            size: frame::Size {
                width: 8,
                height: 8,
            },
        };
        incoming(
            &app,
            &[
                size,
                ToHelper::Formats(frame::FormatList::new(1, vec![]).unwrap()),
            ],
        );
        let actions = receive(&helper, &mut session).unwrap();
        assert!(matches!(actions.as_slice(), [Action::BuildPool { .. }]));
        let _ = session.pool_built(Ok(()));
        incoming(&app, &[report(1), report(2), report(3)]);
        let actions = receive(&helper, &mut session).unwrap();
        assert_eq!(actions.len(), 3, "{actions:?}");
        // Then the socket is empty: the next read would block.
        assert!(!readable_now(&helper));
        // Shutdown stops the reading there.
        incoming(&app, &[ToHelper::Shutdown, report(4)]);
        assert_eq!(receive(&helper, &mut session).unwrap(), [Action::Exit]);
    }
}
