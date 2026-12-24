// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The pool: 3 or 4 render targets in one format and layout, and which of
//! them may be rendered into.
//!
//! [`BufferPool::new`] tries each [`Strategy`] from
//! [`crate::format::strategies`] on the first buffer, and keeps the first
//! whose layout is on the allow-list; the other buffers are made the same
//! way and must come out in the same layout. A resize is a new pool with
//! the next [`Generation`], which the pool takes from a process-wide
//! counter.
//!
//! The loop is:
//!
//! ```text
//! acquire -> render into target(slot) -> fence -> submit -> (send Frame)
//!                                       consumer's release -> release
//! ```

use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::Error;
use crate::ffi::{Context, FrameInfo, GbmDevice, RenderTarget};
use crate::format::{AllowList, Strategy, strategies};
use crate::frame::{BufferLayout, BufferView, Frame, PoolConfig};
use crate::slots::{Generation, Release, Sequence, SlotId, SlotTable};

/// Render targets and their slots.
#[derive(Debug)]
pub struct BufferPool {
    targets: Vec<RenderTarget>,
    slots: SlotTable,
    layout: BufferLayout,
    strategy: Strategy,
}

/// The last generation handed out in this process.
static GENERATION: AtomicU32 = AtomicU32::new(0);

fn next_generation() -> Generation {
    // Wrapping after 2^32 pools is harmless: releases that old are long
    // gone.
    Generation(GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1))
}

fn make(
    context: &Context,
    gbm: Option<&GbmDevice>,
    config: PoolConfig,
    strategy: &Strategy,
    allow: &AllowList,
) -> Result<RenderTarget, Error> {
    let (w, h) = (config.width(), config.height());
    let target = match strategy {
        Strategy::Export { fourcc } => RenderTarget::export(context, w, h, *fourcc)?,
        Strategy::Allocate { fourcc, modifiers } => {
            let gbm = gbm.ok_or(Error::Buffer("no GBM device to allocate with"))?;
            RenderTarget::allocate(context, gbm, w, h, *fourcc, modifiers)?
        }
    };
    let l = target.layout();
    if !allow.accepts(l.fourcc, l.modifier) {
        return Err(Error::NotAllowed {
            fourcc: l.fourcc,
            modifier: l.modifier,
        });
    }
    Ok(target)
}

impl BufferPool {
    /// Allocates `config.count()` buffers in the first format and layout
    /// that is on `allow` and renders here. `gbm` is needed only for the
    /// allocating strategies.
    ///
    /// The pool takes the next [`Generation`] of the process: the caller
    /// does not choose it, so two pools never share one.
    ///
    /// # Errors
    /// [`Error::GpuMismatch`] if `gbm` is on another GPU than `context`;
    /// [`Error::NoFormat`] with each strategy's failure when none works;
    /// [`Error::Buffer`] if a later buffer comes out in another layout.
    pub fn new(
        context: &Context,
        gbm: Option<&GbmDevice>,
        config: PoolConfig,
        allow: &AllowList,
    ) -> Result<Self, Error> {
        let display = context.display();
        let tried = strategies(allow, |f| display.render_modifiers(f).unwrap_or_default());
        Self::with_strategies(context, gbm, config, allow, tried)
    }

    /// [`BufferPool::new`] with the strategies given.
    pub(crate) fn with_strategies(
        context: &Context,
        gbm: Option<&GbmDevice>,
        config: PoolConfig,
        allow: &AllowList,
        tried: Vec<Strategy>,
    ) -> Result<Self, Error> {
        if let Some(gbm) = gbm {
            let display = context.display();
            if gbm.device() != display.device() {
                return Err(Error::GpuMismatch {
                    display: display.device().to_owned(),
                    gbm: gbm.device().to_owned(),
                });
            }
        }
        let mut failures = Vec::new();
        let mut first = None;
        for strategy in tried {
            match make(context, gbm, config, &strategy, allow) {
                Ok(t) => {
                    first = Some((strategy, t));
                    break;
                }
                Err(e) => failures.push(format!("{strategy:?}: {e}")),
            }
        }
        let (strategy, first) = first.ok_or(Error::NoFormat(failures))?;
        let layout = first.layout().clone();
        let mut targets = vec![first];
        for _ in 1..config.count() {
            let t = make(context, gbm, config, &strategy, allow)?;
            if t.layout() != &layout {
                return Err(Error::Buffer("buffers of one pool in different layouts"));
            }
            targets.push(t);
        }
        Ok(Self {
            targets,
            slots: SlotTable::new(config.count(), next_generation()),
            layout,
            strategy,
        })
    }

    /// The layout every buffer has.
    #[must_use]
    pub fn layout(&self) -> &BufferLayout {
        &self.layout
    }

    /// How the buffers were made.
    #[must_use]
    pub fn strategy(&self) -> &Strategy {
        &self.strategy
    }

    /// This pool's generation.
    #[must_use]
    pub fn generation(&self) -> Generation {
        self.slots.generation()
    }

    /// How many buffers are free to render into.
    #[must_use]
    pub fn free_count(&self) -> usize {
        self.slots.free_count()
    }

    fn view(&self, slot: SlotId) -> Result<BufferView<'_>, Error> {
        let t = self
            .targets
            .get(usize::from(slot.0))
            .ok_or(crate::slots::SlotError::Unknown(slot))?;
        Ok(BufferView {
            slot,
            generation: self.generation(),
            layout: &self.layout,
            fds: t.fds().iter().map(AsFd::as_fd).collect(),
        })
    }

    /// Every buffer, to send to the consumer once per pool.
    #[must_use]
    pub fn buffers(&self) -> Vec<BufferView<'_>> {
        (0..self.targets.len())
            .filter_map(|i| u8::try_from(i).ok())
            .filter_map(|i| self.view(SlotId(i)).ok())
            .collect()
    }

    /// A free buffer to render into; `None` when the consumer holds all.
    pub fn acquire(&mut self) -> Option<SlotId> {
        self.slots.acquire()
    }

    /// The render target of a slot to render into.
    ///
    /// # Errors
    /// No such slot, or it is not acquired: a buffer the consumer may be
    /// reading, or one free for another frame, is never handed out.
    pub fn target(&self, slot: SlotId) -> Result<&RenderTarget, Error> {
        self.slots.check_rendering(slot)?;
        Ok(self
            .targets
            .get(usize::from(slot.0))
            .ok_or(crate::slots::SlotError::Unknown(slot))?)
    }

    /// The frame in `slot` is rendered and `fence` signals when the GPU is
    /// done with it; the returned [`Frame`] is what to send.
    ///
    /// # Errors
    /// The slot was not acquired.
    pub fn submit(
        &mut self,
        slot: SlotId,
        fence: OwnedFd,
        info: Option<FrameInfo>,
    ) -> Result<Frame<'_>, Error> {
        let sequence = self.slots.submit(slot)?;
        Ok(Frame {
            buffer: self.view(slot)?,
            fence,
            sequence,
            target_time_ns: info.and_then(|i| i.target_time_ns),
            redraw: info.is_some_and(|i| i.redraw),
        })
    }

    /// Rendering into `slot` failed; it is free again.
    ///
    /// # Errors
    /// The slot was not acquired.
    pub fn abandon(&mut self, slot: SlotId) -> Result<(), Error> {
        Ok(self.slots.abandon(slot)?)
    }

    /// The consumer let go of frame `sequence`, in `slot` of
    /// `generation`.
    ///
    /// # Errors
    /// A release of this generation that breaks the protocol.
    pub fn release(
        &mut self,
        generation: Generation,
        slot: SlotId,
        sequence: Sequence,
    ) -> Result<Release, Error> {
        Ok(self.slots.release(generation, slot, sequence)?)
    }
}
