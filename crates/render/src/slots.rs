// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//! *Presented* means the consumer (Nimbus, then the compositor) may still be
//! reading the buffer; only the consumer's release frees it. Without
//! explicit sync on niri, `wl_buffer.release` is that signal (plan,
//! option 2b). Only a slot in *Rendering* may be rendered into
//! ([`SlotTable::check_rendering`]).
//!
//! Every submit gets the next [`Sequence`], and a release names the
//! sequence of the frame it releases. So a late duplicate release of an
//! earlier frame cannot free the slot once it holds a newer frame: it is
//! [`Release::Stale`] and ignored.
//!
//! A pool is reallocated on every resize, so a release can arrive for a
//! buffer of the pool before. Each pool has a [`Generation`]; a release
//! for another generation is also [`Release::Stale`]. A release of the
//! current generation that cannot be right (a slot that does not exist,
//! a sequence never sent, the same frame released twice) is a
//! [`SlotError`]: the consumer broke the protocol.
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

/// The number of a submitted frame within its pool, from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sequence(pub u64);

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
    /// Rendered into, submitted or abandoned while not being rendered.
    #[error("slot {0:?} is not being rendered")]
    NotRendering(SlotId),
    /// The frame in the slot was released already.
    #[error("slot {0:?} is not presented")]
    NotPresented(SlotId),
    /// A release names a frame the pool never sent.
    #[error("no frame {0:?} was sent")]
    NotSent(Sequence),
}

/// What a release did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// The slot is free again.
    Freed,
    /// The release was for an earlier pool, or an earlier frame of the
    /// slot, and changed nothing.
    Stale,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    state: State,
    /// The last frame submitted in it.
    last: Option<Sequence>,
}

/// The state of every slot of one pool.
#[derive(Clone, Debug)]
pub struct SlotTable {
    generation: Generation,
    slots: Vec<Slot>,
    /// Free slots, oldest-released first.
    free: VecDeque<SlotId>,
    /// The last sequence handed out.
    sequence: u64,
}

impl SlotTable {
    /// `count` free slots of `generation`.
    #[must_use]
    pub fn new(count: u8, generation: Generation) -> Self {
        Self {
            generation,
            slots: vec![
                Slot {
                    state: State::Free,
                    last: None,
                };
                usize::from(count)
            ],
            free: (0..count).map(SlotId).collect(),
            sequence: 0,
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
        self.slots.len()
    }

    /// Whether the pool has no slots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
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
        self.slots[usize::from(slot.0)].state = State::Rendering;
        Some(slot)
    }

    fn slot(&self, slot: SlotId) -> Result<Slot, SlotError> {
        self.slots
            .get(usize::from(slot.0))
            .copied()
            .ok_or(SlotError::Unknown(slot))
    }

    fn set(&mut self, slot: SlotId, state: State) {
        self.slots[usize::from(slot.0)].state = state;
    }

    /// Whether `slot` may be rendered into: acquired and not yet
    /// submitted or abandoned.
    ///
    /// # Errors
    /// No such slot, or it is not being rendered.
    pub fn check_rendering(&self, slot: SlotId) -> Result<(), SlotError> {
        if self.slot(slot)?.state == State::Rendering {
            Ok(())
        } else {
            Err(SlotError::NotRendering(slot))
        }
    }

    /// The frame in `slot` was sent to the consumer; its sequence.
    ///
    /// # Errors
    /// The slot is not being rendered.
    pub fn submit(&mut self, slot: SlotId) -> Result<Sequence, SlotError> {
        self.check_rendering(slot)?;
        self.sequence += 1;
        let seq = Sequence(self.sequence);
        self.slots[usize::from(slot.0)] = Slot {
            state: State::Presented,
            last: Some(seq),
        };
        Ok(seq)
    }

    /// Rendering into `slot` failed; it is free again, first in line.
    ///
    /// # Errors
    /// The slot is not being rendered.
    pub fn abandon(&mut self, slot: SlotId) -> Result<(), SlotError> {
        self.check_rendering(slot)?;
        self.set(slot, State::Free);
        // Nobody read it, so it is the safest to overwrite.
        self.free.push_front(slot);
        Ok(())
    }

    /// The consumer let go of frame `sequence` in `slot` of `generation`.
    ///
    /// # Errors
    /// For this generation: a slot that does not exist, a sequence never
    /// sent, or the slot's latest frame released twice.
    pub fn release(
        &mut self,
        generation: Generation,
        slot: SlotId,
        sequence: Sequence,
    ) -> Result<Release, SlotError> {
        if generation != self.generation {
            return Ok(Release::Stale);
        }
        let s = self.slot(slot)?;
        if sequence.0 == 0 || sequence.0 > self.sequence {
            return Err(SlotError::NotSent(sequence));
        }
        if s.last != Some(sequence) {
            // An earlier frame of this slot (or a confused one): the slot
            // has moved on, so this release says nothing about it now.
            return Ok(Release::Stale);
        }
        if s.state != State::Presented {
            return Err(SlotError::NotPresented(slot));
        }
        self.set(slot, State::Free);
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
        assert_eq!(t.check_rendering(s), Ok(()));
        let seq = t.submit(s).unwrap();
        assert_eq!(seq, Sequence(1));
        assert_eq!(t.check_rendering(s), Err(SlotError::NotRendering(s)));
        assert_eq!(t.free_count(), 2);
        assert_eq!(t.release(G, s, seq), Ok(Release::Freed));
        assert_eq!(t.free_count(), 3);
        assert_eq!(t.generation(), G);
        assert!(SlotTable::new(0, G).is_empty());
    }

    #[test]
    fn only_an_acquired_slot_may_be_rendered_into() {
        let mut t = SlotTable::new(3, G);
        assert_eq!(
            t.check_rendering(SlotId(0)),
            Err(SlotError::NotRendering(SlotId(0)))
        );
        assert_eq!(
            t.check_rendering(SlotId(3)),
            Err(SlotError::Unknown(SlotId(3)))
        );
        let s = t.acquire().unwrap();
        t.abandon(s).unwrap();
        assert_eq!(t.check_rendering(s), Err(SlotError::NotRendering(s)));
    }

    #[test]
    fn sequences_count_submits_across_slots() {
        let mut t = SlotTable::new(3, G);
        let a = t.acquire().unwrap();
        let b = t.acquire().unwrap();
        assert_eq!(t.submit(b), Ok(Sequence(1)));
        assert_eq!(t.submit(a), Ok(Sequence(2)));
    }

    #[test]
    fn the_oldest_released_buffer_is_reused_first() {
        let mut t = SlotTable::new(3, G);
        let a = t.acquire().unwrap();
        let b = t.acquire().unwrap();
        let c = t.acquire().unwrap();
        assert_eq!(t.acquire(), None);
        let seqs: Vec<Sequence> = [a, b, c].iter().map(|&s| t.submit(s).unwrap()).collect();
        t.release(G, c, seqs[2]).unwrap();
        t.release(G, a, seqs[0]).unwrap();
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
    fn a_late_duplicate_release_cannot_free_a_slot_presented_again() {
        let mut t = SlotTable::new(3, G);
        let s = t.acquire().unwrap();
        let first = t.submit(s).unwrap();
        assert_eq!(t.release(G, s, first), Ok(Release::Freed));
        // The slot comes round again (oldest-released first), with a
        // newer frame in it.
        t.acquire().unwrap();
        t.acquire().unwrap();
        assert_eq!(t.acquire(), Some(s));
        let again = t.submit(s).unwrap();
        // The first release, arriving again late, is ignored.
        assert_eq!(t.release(G, s, first), Ok(Release::Stale));
        assert_eq!(t.check_rendering(s), Err(SlotError::NotRendering(s)));
        assert_eq!(t.release(G, s, again), Ok(Release::Freed));
    }

    #[test]
    fn protocol_breaks_are_errors_and_stale_releases_are_ignored() {
        let mut t = SlotTable::new(3, G);
        assert_eq!(
            t.release(G, SlotId(0), Sequence(1)),
            Err(SlotError::NotSent(Sequence(1)))
        );
        assert_eq!(
            t.release(G, SlotId(3), Sequence(1)),
            Err(SlotError::Unknown(SlotId(3)))
        );
        assert_eq!(t.submit(SlotId(9)), Err(SlotError::Unknown(SlotId(9))));
        assert_eq!(t.submit(SlotId(1)), Err(SlotError::NotRendering(SlotId(1))));
        let s = t.acquire().unwrap();
        let seq = t.submit(s).unwrap();
        assert_eq!(t.submit(s), Err(SlotError::NotRendering(s)));
        assert_eq!(t.abandon(s), Err(SlotError::NotRendering(s)));
        assert_eq!(
            t.release(G, s, Sequence(0)),
            Err(SlotError::NotSent(Sequence(0)))
        );
        assert_eq!(
            t.release(G, s, Sequence(2)),
            Err(SlotError::NotSent(Sequence(2)))
        );
        // Another slot's frame: that slot never held it.
        assert_eq!(t.release(G, SlotId(2), seq), Ok(Release::Stale));
        assert_eq!(t.release(Generation(6), s, seq), Ok(Release::Stale));
        assert_eq!(
            t.release(Generation(99), SlotId(200), Sequence(9)),
            Ok(Release::Stale)
        );
        assert_eq!(t.free_count(), 2);
        assert_eq!(t.release(G, s, seq), Ok(Release::Freed));
        assert_eq!(t.release(G, s, seq), Err(SlotError::NotPresented(s)));
    }

    #[derive(Clone, Debug)]
    enum Op {
        Acquire,
        Submit(u8),
        Abandon(u8),
        Release(bool, u8, u64),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            Just(Op::Acquire),
            (0u8..5).prop_map(Op::Submit),
            (0u8..5).prop_map(Op::Abandon),
            (any::<bool>(), 0u8..5, 0u64..12).prop_map(|(g, s, q)| Op::Release(g, s, q)),
        ]
    }

    proptest! {
        /// Under any sequence of calls, a slot is never handed out twice,
        /// the free count is the slots not handed out, and only the
        /// latest frame of a presented slot frees it.
        #[test]
        fn no_slot_is_handed_out_twice(ops in proptest::collection::vec(op(), 0..60)) {
            let mut t = SlotTable::new(4, G);
            let mut out: Vec<SlotId> = Vec::new();
            let mut latest: Vec<(SlotId, Sequence)> = Vec::new();
            for op in ops {
                match op {
                    Op::Acquire => if let Some(s) = t.acquire() {
                        prop_assert!(!out.contains(&s));
                        out.push(s);
                    },
                    Op::Submit(s) => if let Ok(q) = t.submit(SlotId(s)) {
                        latest.retain(|&(x, _)| x != SlotId(s));
                        latest.push((SlotId(s), q));
                    },
                    Op::Abandon(s) => if t.abandon(SlotId(s)).is_ok() {
                        out.retain(|&o| o != SlotId(s));
                    },
                    Op::Release(current, s, q) => {
                        let g = if current { G } else { Generation(0) };
                        if t.release(g, SlotId(s), Sequence(q)) == Ok(Release::Freed) {
                            prop_assert!(latest.contains(&(SlotId(s), Sequence(q))));
                            out.retain(|&o| o != SlotId(s));
                        }
                    }
                }
                prop_assert_eq!(t.free_count() + out.len(), 4);
            }
        }
    }
}
