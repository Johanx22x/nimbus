// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the importer does, with no I/O: spike S5b's rules as a state
//! machine that returns the Wayland requests to make.
//!
//! - **Slots**: each pool slot's buffer is imported once, with `create`
//!   (never `create_immed`), when its first frame comes. A frame waits
//!   for the import; a slot whose import fails ends the session.
//! - **Releases**: a frame stays held while its buffer is on the
//!   subsurface, and goes back to the helper when the compositor
//!   releases that buffer. Frames never shown go back at once.
//! - **Hold** (spike S2): a geometry change in sync mode, committed with
//!   GPUI's next frame; no video frame is committed until that frame is
//!   presented, or [`HOLD_LIMIT`] has passed. A change of [`Stack`] is a
//!   geometry change: it is made in the same batch, before the position,
//!   and the compositor applies it with GPUI's next commit too.
//! - **Readiness**: a frame whose dmabuf does not poll readable is never
//!   committed, and sync mode is never entered while the buffer on
//!   screen is not readable: GPUI's commit would wait on it.
//! - **Watchdog**: GPUI drew a frame that has not been presented for
//!   [`WATCHDOG`] while the buffer on screen is not readable. The
//!   compositor is then waiting on the helper's buffer, and GPUI with
//!   it: the helper is killed (which releases its fences) and the
//!   subsurface unmapped.
//!
//! The frame type `F` is the caller's: what is held, and released when
//! the machine hands it back ([`Action::Release`]).

use std::time::{Duration, Instant};

/// Slots in the helper's pool, at most (the frame protocol's limit).
pub const POOL: usize = frame::wire::MAX_SLOTS as usize;

/// The longest a geometry change holds video frames back.
pub const HOLD_LIMIT: Duration = Duration::from_millis(100);

/// How long a frame of GPUI's may go unpresented, while the buffer on
/// screen is not readable, before the helper is killed. GPUI draws at
/// the display's rate, so a whole second is dozens of missed frames,
/// and S5b's killed helpers let GPUI go on within 37 to 173 ms.
pub const WATCHDOG: Duration = Duration::from_secs(1);

/// Where the video goes, in the parent surface's logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub width: i32,
    /// Height.
    pub height: i32,
}

impl Rect {
    /// Nothing to show: a zero-size viewport is a protocol error, so the
    /// subsurface is unmapped instead.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }
}

/// Where the subsurface is stacked against GPUI's surface (ADR 0037).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stack {
    /// Below it: the video shows through a hole that GPUI leaves.
    #[default]
    Below,
    /// Above it: the video covers what GPUI drew there, and GPUI needs
    /// no hole. Its input still goes to GPUI: the subsurface takes none.
    Above,
}

/// A Wayland request, or a hand-back, for the caller to carry out in
/// order.
#[derive(Debug, PartialEq, Eq)]
pub enum Action<F> {
    /// Import this slot's buffer from its waiting frame
    /// ([`Machine::waiting`]): `create`, one params object.
    Import(usize),
    /// Attach this slot's buffer, damage it all, and commit.
    Show(usize),
    /// Attach no buffer, and commit.
    Unmap,
    /// Sync mode.
    SetSync,
    /// `place_above` or `place_below` GPUI's surface: pending state that
    /// the compositor applies with GPUI's next commit, as the position.
    Stack(Stack),
    /// Desync mode.
    SetDesync,
    /// The subsurface's position, the viewport destination (never a
    /// source) and opaque region, then commit. No buffer is attached:
    /// after a [`Action::Hide`], the next frame maps the subsurface
    /// again, through the readiness check.
    Place(Rect),
    /// The subsurface's position only, then the unmapping commit.
    Hide {
        /// The new position.
        x: i32,
        /// The new position.
        y: i32,
    },
    /// Presentation feedback on GPUI's next commit for this geometry
    /// change ([`Machine::applied`]).
    AppliedFeedback(u64),
    /// Presentation feedback on GPUI's next commit, for the watchdog
    /// ([`Machine::parent_presented`]).
    ParentFeedback,
    /// Destroy every imported buffer.
    DestroyBuffers,
    /// Hand this frame back to the helper.
    Release(F),
    /// Kill the helper.
    Kill,
}

/// Counters, for diagnostics and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Frames that came from the helper.
    pub received: u64,
    /// Frames committed to the subsurface.
    pub shown: u64,
    /// Frames sent back during a hold.
    pub held: u64,
    /// Frames sent back while nothing is to be shown.
    pub unmapped: u64,
    /// Frames sent back because their buffer was not readable.
    pub not_ready: u64,
    /// Geometry changes made without sync mode, because the buffer on
    /// screen was not readable.
    pub sync_skipped: u64,
    /// Frames the compositor reported presented, on `CLOCK_MONOTONIC`:
    /// each went to the helper. Counted by the surface, not the machine.
    pub presented: u64,
    /// Times the watchdog started watching one of GPUI's frames.
    pub watches: u64,
    /// Geometry changes made in sync mode, each a hold.
    pub holds: u64,
    /// Holds that ended by [`HOLD_LIMIT`].
    pub hold_timeouts: u64,
    /// Geometry changes.
    pub placed: u64,
    /// Changes of [`Stack`], each also a geometry change.
    pub restacked: u64,
    /// Buffers imported.
    pub imported: u64,
    /// Helpers the watchdog killed.
    pub killed: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Import {
    None,
    Pending,
    Ready,
    Failed,
}

#[derive(Debug)]
struct Slot<F> {
    import: Import,
    /// The newest frame waiting for its import.
    waiting: Option<F>,
    /// The frame whose buffer the compositor has.
    shown: Option<F>,
}

impl<F> Default for Slot<F> {
    fn default() -> Self {
        Self {
            import: Import::None,
            waiting: None,
            shown: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Hold {
    since: Instant,
    generation: u64,
}

/// The importer's state for one subsurface, across helper sessions.
#[derive(Debug)]
pub struct Machine<F> {
    slots: [Slot<F>; POOL],
    /// Frames come and buffers are imported (between
    /// [`Machine::begin`] and [`Machine::end`] or a watchdog kill).
    live: bool,
    geometry: Option<Rect>,
    stack: Stack,
    generation: u64,
    hold: Option<Hold>,
    /// A buffer is attached to the subsurface.
    mapped: bool,
    /// The slot attached last.
    current: Option<usize>,
    /// When GPUI drew the frame whose presentation is awaited.
    painted: Option<Instant>,
    stats: Stats,
}

impl<F> Default for Machine<F> {
    fn default() -> Self {
        Self {
            slots: Default::default(),
            live: false,
            geometry: None,
            stack: Stack::Below,
            generation: 0,
            hold: None,
            mapped: false,
            current: None,
            painted: None,
            stats: Stats::default(),
        }
    }
}

impl<F> Machine<F> {
    /// The counters so far.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Whether a video frame is on the subsurface.
    #[must_use]
    pub fn mapped(&self) -> bool {
        self.mapped
    }

    /// Where the video was placed last, and how it is stacked.
    #[must_use]
    pub fn geometry(&self) -> Option<(Rect, Stack)> {
        self.geometry.map(|g| (g, self.stack))
    }

    /// Whether a helper session is on.
    #[must_use]
    pub fn live(&self) -> bool {
        self.live
    }

    /// The frame waiting for `slot`'s import, whose planes it imports.
    #[must_use]
    pub fn waiting(&self, slot: usize) -> Option<&F> {
        self.slots.get(slot)?.waiting.as_ref()
    }

    /// The frame shown in `slot`, until it is released: the one an
    /// [`Action::Show`] commits.
    pub fn shown_mut(&mut self, slot: usize) -> Option<&mut F> {
        self.slots.get_mut(slot)?.shown.as_mut()
    }

    /// The newest frame on screen.
    #[must_use]
    pub fn on_screen(&self) -> Option<&F> {
        let slot = self.current.filter(|_| self.mapped)?;
        self.slots[slot].shown.as_ref()
    }

    /// Whether every buffer the compositor may still read polls
    /// readable (`true` for none): each frame committed and not yet
    /// released, not only the newest, since the compositor may hold an
    /// older one until it releases it.
    fn screen_readable(&self, readable: &dyn Fn(&F) -> bool) -> bool {
        self.slots
            .iter()
            .filter_map(|s| s.shown.as_ref())
            .all(readable)
    }

    /// A helper session starts: frames will come, for a new pool.
    pub fn begin(&mut self) -> Vec<Action<F>> {
        self.live = true;
        self.reset()
    }

    /// The helper session ended: nothing more to show from it.
    pub fn end(&mut self) -> Vec<Action<F>> {
        self.live = false;
        let mut actions = Vec::new();
        if self.hold.take().is_some() {
            actions.push(Action::SetDesync);
        }
        actions.extend(self.clear());
        actions
    }

    /// The helper made a new pool: its buffers are gone. What is on the
    /// subsurface stays until the next frame (the compositor keeps a
    /// destroyed buffer's content).
    pub fn reset(&mut self) -> Vec<Action<F>> {
        let mut actions = vec![Action::DestroyBuffers];
        for slot in &mut self.slots {
            slot.import = Import::None;
            actions.extend(slot.waiting.take().map(Action::Release));
            actions.extend(slot.shown.take().map(Action::Release));
        }
        self.current = None;
        actions
    }

    /// Unmaps, destroys the buffers and hands every frame back.
    fn clear(&mut self) -> Vec<Action<F>> {
        let mut actions = Vec::new();
        if self.mapped {
            actions.push(Action::Unmap);
        }
        self.mapped = false;
        actions.extend(self.reset());
        self.painted = None;
        actions
    }

    /// A frame for `slot`, whose dmabuf polls `readable` now.
    pub fn frame(&mut self, slot: usize, frame: F, readable: bool) -> Vec<Action<F>> {
        self.stats.received += 1;
        if !self.live || slot >= POOL {
            return vec![Action::Release(frame)];
        }
        match self.slots[slot].import {
            Import::Ready => self.show(slot, frame, readable),
            Import::Failed => vec![Action::Release(frame)],
            Import::Pending => self.slots[slot]
                .waiting
                .replace(frame)
                .map(Action::Release)
                .into_iter()
                .collect(),
            Import::None => {
                self.slots[slot].import = Import::Pending;
                self.slots[slot].waiting = Some(frame);
                vec![Action::Import(slot)]
            }
        }
    }

    fn show(&mut self, slot: usize, frame: F, readable: bool) -> Vec<Action<F>> {
        if self.hold.is_some() {
            self.stats.held += 1;
            return vec![Action::Release(frame)];
        }
        if self.geometry.is_none_or(|g| g.is_empty()) {
            self.stats.unmapped += 1;
            return vec![Action::Release(frame)];
        }
        if !readable {
            self.stats.not_ready += 1;
            return vec![Action::Release(frame)];
        }
        let mut actions = vec![Action::Show(slot)];
        // The session never sends a slot it has not had back, so this
        // is only a guard.
        actions.extend(self.slots[slot].shown.replace(frame).map(Action::Release));
        self.current = Some(slot);
        self.mapped = true;
        self.stats.shown += 1;
        actions
    }

    /// The compositor imported `slot`'s buffer; its waiting frame, which
    /// polls `readable` now, can be shown.
    pub fn created(&mut self, slot: usize, readable: &dyn Fn(&F) -> bool) -> Vec<Action<F>> {
        let Some(s) = self.slots.get_mut(slot) else {
            return Vec::new();
        };
        if s.import != Import::Pending {
            return Vec::new();
        }
        s.import = Import::Ready;
        self.stats.imported += 1;
        match s.waiting.take() {
            Some(frame) => {
                let ready = readable(&frame);
                self.show(slot, frame, ready)
            }
            None => Vec::new(),
        }
    }

    /// The compositor refused `slot`'s buffer, one that passed Nimbus's
    /// checks: this helper's frames cannot be shown, so it is killed
    /// and the player falls back.
    pub fn failed(&mut self, slot: usize) -> Vec<Action<F>> {
        if self
            .slots
            .get(slot)
            .is_none_or(|s| s.import != Import::Pending)
        {
            return Vec::new();
        }
        self.slots[slot].import = Import::Failed;
        self.kill()
    }

    /// The compositor released `slot`'s buffer.
    pub fn released(&mut self, slot: usize) -> Vec<Action<F>> {
        self.slots
            .get_mut(slot)
            .and_then(|s| s.shown.take())
            .map(Action::Release)
            .into_iter()
            .collect()
    }

    /// The video area moved or changed size, below GPUI's surface; the
    /// buffer on screen polls `readable` now.
    pub fn place(
        &mut self,
        rect: Rect,
        now: Instant,
        readable: &dyn Fn(&F) -> bool,
    ) -> Vec<Action<F>> {
        self.place_stacked(rect, Stack::Below, now, readable)
    }

    /// As [`Machine::place`], stacked at `stack`.
    pub fn place_stacked(
        &mut self,
        rect: Rect,
        stack: Stack,
        now: Instant,
        readable: &dyn Fn(&F) -> bool,
    ) -> Vec<Action<F>> {
        if self.geometry == Some(rect) && self.stack == stack {
            return Vec::new();
        }
        self.geometry = Some(rect);
        self.stats.placed += 1;
        let restack = self.stack != stack;
        self.stack = stack;
        let mut actions = Vec::new();
        // Sync mode makes GPUI's next commit wait for this one, so it
        // is only safe when the buffer on screen is readable.
        let ready = self.screen_readable(readable);
        let sync = self.mapped && ready && self.hold.is_none();
        if self.mapped && !ready {
            self.stats.sync_skipped += 1;
        }
        self.generation += 1;
        if sync {
            self.stats.holds += 1;
            actions.push(Action::SetSync);
            self.hold = Some(Hold {
                since: now,
                generation: self.generation,
            });
        } else if let Some(hold) = &mut self.hold {
            // A change during a hold rides the same hold, now for the
            // newest geometry.
            hold.generation = self.generation;
        }
        if restack {
            self.stats.restacked += 1;
            actions.push(Action::Stack(stack));
        }
        if rect.is_empty() {
            actions.push(Action::Hide {
                x: rect.x,
                y: rect.y,
            });
            // Never attached again: the compositor releases what it
            // showed (its frame goes back then), and the next frame maps
            // the subsurface, readiness checked. A buffer attached again
            // could be released by the unmapping commit's late release
            // while on screen.
            self.mapped = false;
        } else {
            actions.push(Action::Place(rect));
        }
        if self.hold.is_some() {
            actions.push(Action::AppliedFeedback(self.generation));
        }
        actions
    }

    /// GPUI's commit with geometry change `generation` was presented (or
    /// discarded): the hold ends if it was the newest.
    pub fn applied(&mut self, generation: u64) -> Vec<Action<F>> {
        match self.hold {
            Some(h) if h.generation == generation => {
                self.hold = None;
                vec![Action::SetDesync]
            }
            _ => Vec::new(),
        }
    }

    /// GPUI is drawing a frame.
    pub fn painted(&mut self, now: Instant) -> Vec<Action<F>> {
        if self.painted.is_some() {
            return Vec::new();
        }
        self.painted = Some(now);
        self.stats.watches += 1;
        vec![Action::ParentFeedback]
    }

    /// The frame GPUI drew was presented (or discarded).
    pub fn parent_presented(&mut self) {
        self.painted = None;
    }

    /// Time passes: holds run out, and the watchdog looks.
    pub fn tick(&mut self, now: Instant, readable: &dyn Fn(&F) -> bool) -> Vec<Action<F>> {
        let mut actions = Vec::new();
        if let Some(hold) = self.hold
            && now.saturating_duration_since(hold.since) >= HOLD_LIMIT
        {
            self.hold = None;
            self.stats.hold_timeouts += 1;
            actions.push(Action::SetDesync);
        }
        let stalled = self
            .painted
            .is_some_and(|p| now.saturating_duration_since(p) >= WATCHDOG);
        if self.live && stalled && !self.screen_readable(readable) {
            actions.extend(self.kill());
        }
        actions
    }

    /// Kills the helper and stops showing its frames.
    pub fn kill(&mut self) -> Vec<Action<F>> {
        self.stats.killed += 1;
        let mut actions = vec![Action::Kill];
        actions.extend(self.end());
        actions
    }
}

#[cfg(test)]
mod tests;
