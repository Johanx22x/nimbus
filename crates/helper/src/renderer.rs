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
//!   may go to Teno: version 1 of the protocol has no fence fd);
//! - the stop signal (the core shut down).
//!
//! The thread never waits on the core (`render.h`, advanced control): it
//! calls no property or command. It only blocks in
//! `mpv_render_context_render` until the frame's display time
//! (`block_for_target_time`, mpv's default): with no presentation
//! feedback from Teno yet (S5e), that is what paces playback.

use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use frame::channel::{ChannelError, HelperEnd};
use render::{
    AllowList, BufferPool, Context, Core, Display, Error, FormatModifier, Fourcc, GbmDevice,
    Modifier, PoolConfig, RenderContext, RenderOptions, RenderParams, Sequence, SlotId,
};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;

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
        Ok(Self {
            pool: None,
            rc,
            gbm,
            context,
            _display: display,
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

    /// Renders mpv's next frame into a free slot: the slot, the frame's
    /// sequence and its fence. `None` when every slot is with Teno.
    fn render(&mut self) -> Option<Result<(SlotId, Sequence, OwnedFd), Error>> {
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
            Ok((frame.sequence, frame.fence))
        })();
        Some(match result {
            Ok((sequence, fence)) => Ok((slot, sequence, fence)),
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
    } = inputs;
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
                Some(Ok((slot, sequence, f))) => {
                    due = false;
                    session.rendered(slot.0, sequence.0);
                    fence = Some(f);
                }
                Some(Err(_)) => {
                    due = false;
                    let actions = session.render_failed(0);
                    if let Err(end) = apply(&mut gpu, &channel, &mut session, &mut fence, actions) {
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
            match channel.recv() {
                Ok(message) => match session.receive(wire::incoming(message)) {
                    Ok(more) => actions.extend(more),
                    Err(violation) => {
                        let _ = send(
                            &channel,
                            &Outgoing::Error {
                                failure: Failure::Internal,
                                detail: 0,
                            },
                        );
                        return End::Session(format!("{violation:?}"));
                    }
                },
                Err(ChannelError::Closed) => return End::Done,
                Err(ChannelError::Io(Errno::AGAIN | Errno::INTR)) => {}
                Err(e) => return End::Session(e.to_string()),
            }
        }
        let rebuilt = actions
            .iter()
            .any(|a| matches!(a, Action::BuildPool { .. }));
        if let Err(end) = apply(&mut gpu, &channel, &mut session, &mut fence, actions) {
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

/// Carries out `actions`, and what building a pool leads to.
fn apply(
    gpu: &mut Gpu,
    channel: &HelperEnd,
    session: &mut Session,
    fence: &mut Option<OwnedFd>,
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
            Action::SendFrame { slot, sequence } => {
                let Some(pool) = gpu.pool.as_ref() else {
                    continue;
                };
                let buffers = pool.buffers();
                let Some(view) = buffers.iter().find(|b| b.slot == SlotId(slot)) else {
                    continue;
                };
                let message = wire::frame_ready(slot, sequence, pool.layout())
                    .map_err(|e| End::Session(e.to_owned()))?;
                let fds: Vec<_> = view.fds.iter().map(AsFd::as_fd).collect();
                channel.send(&message, &fds).map_err(fail)?;
                gpu.rc.report_swap();
            }
            Action::Exit => return Err(End::Done),
        }
    }
    Ok(())
}
