// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The render thread: it owns EGL, the render context and the pool, and
//! carries out what the [`Session`] decides.
//!
//! One `poll` waits on everything the thread reacts to:
//!
//! - the frame socket (a message from Teno, or its end);
//! - the update signal (mpv has a frame, or wants a redraw);
//! - the fence of the frame in flight (the GPU is done with it, so it
//!   may go to Teno: the protocol has no fence fd);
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
//! Teno's reports of when frames were shown feed the A/V sync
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
    /// Teno closed the frame socket or asked for shutdown, or the core
    /// stopped: the normal ends.
    Done,
    /// The GPU could not be set up; Teno was told.
    Setup(Error),
    /// The socket failed, or Teno broke the protocol.
    Session(String),
}

/// What the render thread is given.
pub struct Inputs<'a> {
    /// The render node Teno granted.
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
        // The old buffers go first: Teno's imports keep their memory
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
    /// is with Teno.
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
            Ok((frame.sequence, frame.fence, frame.target_time_ns))
        })();
        Some(match result {
            Ok((sequence, fence, target)) => Ok(Rendered {
                slot,
                sequence,
                fence,
                pts_ns: to_monotonic(target, self.offset_ns),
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
    } = inputs;
    let mut av = Pacing {
        sync: AvSync::default(),
        delay,
        waker,
    };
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

/// One message from Teno, through the session.
fn receive(channel: &HelperEnd, session: &mut Session) -> Result<Vec<Action>, End> {
    match channel.recv() {
        Ok(message) => session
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
            }),
        Err(ChannelError::Closed) => Err(End::Done),
        Err(ChannelError::Io(Errno::AGAIN | Errno::INTR)) => Ok(Vec::new()),
        Err(e) => Err(End::Session(e.to_string())),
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
                    // never sent) changes nothing: Teno only loses a slot.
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
                channel.send(&message, &fds).map_err(fail)?;
                gpu.rc.report_swap();
                av.sync.sent(sequence, pts_ns, monotonic_ns());
            }
            Action::Presented { sequence, time_ns } => {
                if let Some(ns) = av.sync.fate(sequence, time_ns) {
                    av.delay.put(ns);
                    av.waker.wake();
                }
            }
            Action::Exit => return Err(End::Done),
        }
    }
    Ok(())
}
