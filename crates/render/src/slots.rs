// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which of the pool's buffers may be rendered into.
//!
//! Each slot is in one of three states:
//!
//! ```text
//!   Free --acquire--> Rendering --submit--> Presented --release--> Free
//!                         \--abandon--> Free
//! ```
//!
//! *Presented* means the consumer (Teno, then the compositor) may still be
//! reading the buffer; only the consumer's release frees it. Without
//! explicit sync on niri, `wl_buffer.release` is that signal (plan,
//! option 2b).
//!
//! A pool is reallocated on every resize, so a release can arrive for a
//! buffer of the pool before. Each pool has a [`Generation`]; a release
//! for another generation is [`Release::Stale`] and ignored, while a
//! release of the current generation that does not match a presented
//! slot is a [`SlotError`]: the consumer broke the protocol.
//!
//! Free slots are handed out oldest-released first, so the buffer the
//! compositor let go of last is the last to be overwritten.
//!
//! Rejected: a free bitmask with lowest-index-first reuse. Simpler, but it
//! reuses the most recently released buffer, which on a driver with only
//! implicit or no sync is the one most likely still being sampled.

use std::collections::VecDeque;

use thiserror::Error;

/// A buffer's index in its pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SlotId(pub u8);

/// Which allocation of the pool a slot belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Generation(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Free,
    Rendering,
    Presented,
}

/// A transition the slot's state does not allow.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SlotError {
    /// No such slot in this pool.
    #[error("no slot {0:?} in the pool")]
    Unknown(SlotId),
    /// Submitted or abandoned while not being rendered.
    #[error("slot {0:?} is not being rendered")]
    NotRendering(SlotId),
    /// Released while not presented: a double release, or a release of a
    /// buffer that was never sent.
    #[error("slot {0:?} is not presented")]
    NotPresented(SlotId),
}

/// What a release did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// The slot is free again.
    Freed,
    /// The release was for an earlier pool and changed nothing.
    Stale,
}

/// The state of every slot of one pool.
#[derive(Clone, Debug)]
pub struct SlotTable {
    generation: Generation,
    states: Vec<State>,
    /// Free slots, oldest-released first.
    free: VecDeque<SlotId>,
}

impl SlotTable {
    /// `count` free slots of `generation`.
    #[must_use]
    pub fn new(count: u8, generation: Generation) -> Self {
        Self {
            generation,
            states: vec![State::Free; usize::from(count)],
            free: (0..count).map(SlotId).collect(),
        }
    }

    /// This pool's generation.
    #[must_use]
    pub fn generation(&self) -> Generation {
        self.generation
    }

    /// How many slots the pool has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.states.len()
    }

    /// Whether the pool has no slots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// How many slots are free.
    #[must_use]
    pub fn free_count(&self) -> usize {
        self.free.len()
    }

    /// A free slot to render into, now *Rendering*; `None` when the
    /// consumer holds every buffer.
    pub fn acquire(&mut self) -> Option<SlotId> {
        let slot = self.free.pop_front()?;
        self.states[usize::from(slot.0)] = State::Rendering;
        Some(slot)
    }

    fn state(&self, slot: SlotId) -> Result<State, SlotError> {
        self.states
            .get(usize::from(slot.0))
            .copied()
            .ok_or(SlotError::Unknown(slot))
    }

    /// The frame in `slot` was sent to the consumer.
    ///
    /// # Errors
    /// The slot is not being rendered.
    pub fn submit(&mut self, slot: SlotId) -> Result<(), SlotError> {
        if self.state(slot)? != State::Rendering {
            return Err(SlotError::NotRendering(slot));
        }
        self.states[usize::from(slot.0)] = State::Presented;
        Ok(())
    }

    /// Rendering into `slot` failed; it is free again, first in line.
    ///
    /// # Errors
    /// The slot is not being rendered.
    pub fn abandon(&mut self, slot: SlotId) -> Result<(), SlotError> {
        if self.state(slot)? != State::Rendering {
            return Err(SlotError::NotRendering(slot));
        }
        self.states[usize::from(slot.0)] = State::Free;
        // Nobody read it, so it is the safest to overwrite.
        self.free.push_front(slot);
        Ok(())
    }

    /// The consumer let go of `slot` of `generation`.
    ///
    /// # Errors
    /// For this generation, a slot that does not exist or is not
    /// presented.
    pub fn release(&mut self, generation: Generation, slot: SlotId) -> Result<Release, SlotError> {
        if generation != self.generation {
            return Ok(Release::Stale);
        }
        if self.state(slot)? != State::Presented {
            return Err(SlotError::NotPresented(slot));
        }
        self.states[usize::from(slot.0)] = State::Free;
        self.free.push_back(slot);
        Ok(Release::Freed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const G: Generation = Generation(7);

    #[test]
    fn a_slot_goes_round_the_cycle() {
        let mut t = SlotTable::new(3, G);
        assert_eq!((t.len(), t.free_count(), t.is_empty()), (3, 3, false));
        let s = t.acquire().unwrap();
        assert_eq!(s, SlotId(0));
        assert_eq!(t.free_count(), 2);
        t.submit(s).unwrap();
        assert_eq!(t.free_count(), 2);
        assert_eq!(t.release(G, s), Ok(Release::Freed));
        assert_eq!(t.free_count(), 3);
        assert_eq!(t.generation(), G);
        assert!(SlotTable::new(0, G).is_empty());
    }

    #[test]
    fn the_oldest_released_buffer_is_reused_first() {
        let mut t = SlotTable::new(3, G);
        let a = t.acquire().unwrap();
        let b = t.acquire().unwrap();
        let c = t.acquire().unwrap();
        assert_eq!(t.acquire(), None);
        for s in [a, b, c] {
            t.submit(s).unwrap();
        }
        t.release(G, c).unwrap();
        t.release(G, a).unwrap();
        assert_eq!(t.acquire(), Some(c));
        assert_eq!(t.acquire(), Some(a));
        assert_eq!(t.acquire(), None);
    }

    #[test]
    fn an_abandoned_slot_is_next_in_line() {
        let mut t = SlotTable::new(3, G);
        let a = t.acquire().unwrap();
        t.abandon(a).unwrap();
        assert_eq!(t.free_count(), 3);
        assert_eq!(t.acquire(), Some(a));
        assert_eq!(
            t.abandon(SlotId(2)),
            Err(SlotError::NotRendering(SlotId(2)))
        );
    }

    #[test]
    fn protocol_breaks_are_errors_and_stale_releases_are_ignored() {
        let mut t = SlotTable::new(3, G);
        assert_eq!(
            t.release(G, SlotId(0)),
            Err(SlotError::NotPresented(SlotId(0)))
        );
        assert_eq!(t.release(G, SlotId(3)), Err(SlotError::Unknown(SlotId(3))));
        assert_eq!(t.submit(SlotId(9)), Err(SlotError::Unknown(SlotId(9))));
        assert_eq!(t.submit(SlotId(1)), Err(SlotError::NotRendering(SlotId(1))));
        let s = t.acquire().unwrap();
        assert_eq!(t.release(G, s), Err(SlotError::NotPresented(s)));
        t.submit(s).unwrap();
        assert_eq!(t.submit(s), Err(SlotError::NotRendering(s)));
        assert_eq!(t.abandon(s), Err(SlotError::NotRendering(s)));
        assert_eq!(t.release(Generation(6), s), Ok(Release::Stale));
        assert_eq!(t.release(Generation(99), SlotId(200)), Ok(Release::Stale));
        assert_eq!(t.free_count(), 2);
        assert_eq!(t.release(G, s), Ok(Release::Freed));
        assert_eq!(t.release(G, s), Err(SlotError::NotPresented(s)));
    }

    #[derive(Clone, Debug)]
    enum Op {
        Acquire,
        Submit(u8),
        Abandon(u8),
        Release(bool, u8),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            Just(Op::Acquire),
            (0u8..5).prop_map(Op::Submit),
            (0u8..5).prop_map(Op::Abandon),
            (any::<bool>(), 0u8..5).prop_map(|(g, s)| Op::Release(g, s)),
        ]
    }

    proptest! {
        /// Under any sequence of calls, a slot is never handed out twice
        /// and the free count is the slots not handed out.
        #[test]
        fn no_slot_is_handed_out_twice(ops in proptest::collection::vec(op(), 0..60)) {
            let mut t = SlotTable::new(4, G);
            let mut out: Vec<SlotId> = Vec::new();
            for op in ops {
                match op {
                    Op::Acquire => if let Some(s) = t.acquire() {
                        prop_assert!(!out.contains(&s));
                        out.push(s);
                    },
                    Op::Submit(s) => { let _ = t.submit(SlotId(s)); }
                    Op::Abandon(s) => if t.abandon(SlotId(s)).is_ok() {
                        out.retain(|&o| o != SlotId(s));
                    },
                    Op::Release(current, s) => {
                        let g = if current { G } else { Generation(0) };
                        if t.release(g, SlotId(s)) == Ok(Release::Freed) {
                            out.retain(|&o| o != SlotId(s));
                        }
                    }
                }
                prop_assert_eq!(t.free_count() + out.len(), 4);
            }
        }
    }
}
