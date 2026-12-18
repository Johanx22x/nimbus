// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! When a sync decides by itself and when it asks (ADR 0016).
//!
//! Each field is compared with its **base**: the value the last sync saw
//! on the tracker. A side changed a field when its value is not the base
//! any more. There is something to decide only when both sides changed
//! the same field to different values; then:
//!
//! | Field | Both changed | Outcome |
//! |---|---|---|
//! | Progress | both went up | the higher, by itself |
//! | Progress | one went down (a reset, a rewatch) | ask |
//! | Status | one is what the progress makes it ([`Natural`]) | by itself |
//! | Status | otherwise | ask |
//! | Score | to different values | ask |
//!
//! A field only one side changed takes that side's value, and a field
//! both changed to the same value has nothing to decide.

use crate::{ListStatus, Score};

/// How one field comes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome<T> {
    /// The value both sides end with.
    Settled(T),
    /// Both sides changed it, to different values, and neither is
    /// clearly right: the user decides.
    Ask,
}

impl<T> Outcome<T> {
    /// The settled value, if there is one.
    pub fn settled(self) -> Option<T> {
        match self {
            Self::Settled(v) => Some(v),
            Self::Ask => None,
        }
    }
}

/// Any field: the side that changed wins; both changed to different
/// values asks.
#[must_use]
pub fn field<T: Copy + Eq>(base: T, local: T, remote: T) -> Outcome<T> {
    match (local != base, remote != base) {
        (false, _) => Outcome::Settled(remote),
        (true, false) => Outcome::Settled(local),
        (true, true) if local == remote => Outcome::Settled(local),
        (true, true) => Outcome::Ask,
    }
}

/// Progress: as [`field`], except that two increases take the higher.
/// An increase against a decrease, or two different decreases, asks: a
/// decrease is someone starting over, and the other side may not know.
#[must_use]
pub fn progress(base: u32, local: u32, remote: u32) -> Outcome<u32> {
    if local > base && remote > base {
        return Outcome::Settled(local.max(remote));
    }
    field(base, local, remote)
}

/// What the last sync saw of a work's progress, on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressBase {
    /// The tracker's progress.
    pub tracker: u32,
    /// This device's own progress then, if known.
    pub device: Option<u32>,
}

/// Progress, three ways: this device's progress against its own base,
/// the tracker's against its own. This device's reading never goes down,
/// so the device changed only when it read further. Then as
/// [`progress`], and two more cases where the user decides: the tracker
/// went down below what this device has read, which the device cannot
/// follow (a rewatch started on the tracker); and the device read further
/// while the tracker stays below where the device already was (the
/// tracker's rewatch the user kept), since sending the device's count
/// would undo it. Without a device base,
/// a queued change (`pending`) away from the tracker's base counts as
/// the device's.
#[must_use]
pub fn device_progress(
    base: ProgressBase,
    device: u32,
    pending: bool,
    remote: u32,
) -> Outcome<u32> {
    let device_changed = match base.device {
        Some(d) => device > d,
        None => pending && device != base.tracker,
    };
    let tracker_changed = remote != base.tracker;
    match (device_changed, tracker_changed) {
        (true, false) if base.device.is_some_and(|d| d > base.tracker) => Outcome::Ask,
        (true, false) => Outcome::Settled(device.max(remote)),
        (false, true) if remote < base.tracker && device > remote => Outcome::Ask,
        // Nothing moved, or only the tracker did.
        (false, _) => Outcome::Settled(remote),
        (true, true) if remote > base.tracker || remote == device => {
            Outcome::Settled(device.max(remote))
        }
        (true, true) => Outcome::Ask,
    }
}

/// The score: as [`field`].
#[must_use]
pub fn score(
    base: Option<Score>,
    local: Option<Score>,
    remote: Option<Score>,
) -> Outcome<Option<Score>> {
    field(base, local, remote)
}

/// What a status change follows from, when it is only what the progress
/// makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Natural {
    /// Completed, and the progress reached the last episode or chapter.
    Finished,
    /// Current, set by the first progress on a planned work.
    Started,
}

/// The progress around a status decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Around {
    /// Progress at the base.
    pub base: u32,
    /// This device's progress.
    pub local: u32,
    /// The tracker's progress.
    pub remote: u32,
    /// The progress both sides end with, if it is settled.
    pub merged: Option<u32>,
    /// Episodes or chapters in the work, if known.
    pub total: Option<u32>,
}

/// Whether `status`, on a side with `progress`, is only what the
/// progress makes it.
fn natural(status: ListStatus, base: ListStatus, progress: u32, around: Around) -> Option<Natural> {
    let reached = around.merged.unwrap_or(progress);
    match status {
        ListStatus::Completed if around.total.is_some_and(|t| t > 0 && reached >= t) => {
            Some(Natural::Finished)
        }
        ListStatus::Current if base == ListStatus::Planning && progress > around.base => {
            Some(Natural::Started)
        }
        _ => None,
    }
}

/// The status: as [`field`], except that a status that is only what the
/// progress makes it does not ask. Reaching the end is a fact, so a
/// finished work is Completed whatever the other side chose; "started"
/// is only the default for a first episode, so it gives way to a status
/// the other side chose.
#[must_use]
pub fn status(
    base: ListStatus,
    local: ListStatus,
    remote: ListStatus,
    around: Around,
) -> Outcome<ListStatus> {
    let plain = field(base, local, remote);
    if plain != Outcome::Ask {
        return plain;
    }
    let l = natural(local, base, around.local, around);
    let r = natural(remote, base, around.remote, around);
    match (l, r) {
        (Some(Natural::Finished), _) | (None, Some(Natural::Started)) => Outcome::Settled(local),
        (_, Some(Natural::Finished)) | (Some(Natural::Started), None) => Outcome::Settled(remote),
        _ => Outcome::Ask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ListStatus::{Completed, Current, Dropped, Paused, Planning, Repeating};

    /// Both orders of the two sides give the mirrored outcome.
    fn both_ways<T: Copy + Eq + std::fmt::Debug>(
        rule: impl Fn(T, T, T) -> Outcome<T>,
        base: T,
        a: T,
        b: T,
        expected: Outcome<T>,
    ) {
        assert_eq!(rule(base, a, b), expected, "device {a:?}, tracker {b:?}");
        assert_eq!(rule(base, b, a), expected, "device {b:?}, tracker {a:?}");
    }

    #[test]
    fn a_field_only_one_side_changed_takes_that_side() {
        both_ways(progress, 4, 4, 9, Outcome::Settled(9));
        // A decrease on one side alone is applied too.
        both_ways(progress, 4, 4, 0, Outcome::Settled(0));
        both_ways(field, Current, Current, Paused, Outcome::Settled(Paused));
        let s = Score::new(80);
        both_ways(score, None, None, s, Outcome::Settled(s));
    }

    #[test]
    fn both_changed_to_the_same_value_has_nothing_to_decide() {
        both_ways(progress, 4, 0, 0, Outcome::Settled(0));
        both_ways(field, Current, Dropped, Dropped, Outcome::Settled(Dropped));
        let s = Score::new(70);
        both_ways(score, None, s, s, Outcome::Settled(s));
    }

    #[test]
    fn two_increases_take_the_higher_progress() {
        both_ways(progress, 4, 6, 9, Outcome::Settled(9));
    }

    #[test]
    fn a_decrease_against_another_change_asks() {
        // The tracker reset to 0 while this device read on, or the other
        // way round.
        both_ways(progress, 10, 12, 0, Outcome::Ask);
        // Two different restarts.
        both_ways(progress, 10, 2, 0, Outcome::Ask);
    }

    #[test]
    fn the_device_compares_with_its_own_base() {
        let b = |tracker, device| ProgressBase {
            tracker,
            device: Some(device),
        };
        // Nothing moved.
        assert_eq!(device_progress(b(3, 3), 3, true, 3), Outcome::Settled(3));
        // The device read on.
        assert_eq!(device_progress(b(3, 3), 5, true, 3), Outcome::Settled(5));
        // The tracker went on; the device stays behind it.
        assert_eq!(device_progress(b(3, 3), 3, false, 7), Outcome::Settled(7));
        // Both went on.
        assert_eq!(device_progress(b(3, 3), 5, true, 7), Outcome::Settled(7));
        // A reset on the tracker the device cannot follow asks, with or
        // without a change queued here.
        assert_eq!(device_progress(b(3, 3), 3, false, 0), Outcome::Ask);
        assert_eq!(device_progress(b(3, 3), 3, true, 0), Outcome::Ask);
        assert_eq!(device_progress(b(3, 3), 4, true, 0), Outcome::Ask);
        // The user kept the tracker's reset: reading on here still asks,
        // and reading again what was read does not.
        assert_eq!(device_progress(b(0, 3), 4, true, 0), Outcome::Ask);
        assert_eq!(device_progress(b(0, 3), 3, true, 0), Outcome::Settled(0));
        // A decrease the device is already at or below is taken.
        assert_eq!(device_progress(b(9, 2), 2, false, 4), Outcome::Settled(4));
        // Without a device base a queued change away from the base is
        // the device's.
        let old = ProgressBase {
            tracker: 1,
            device: None,
        };
        assert_eq!(device_progress(old, 3, true, 1), Outcome::Settled(3));
        assert_eq!(device_progress(old, 3, true, 0), Outcome::Ask);
        assert_eq!(device_progress(old, 3, false, 0), Outcome::Ask);
    }

    #[test]
    fn two_different_scores_ask() {
        both_ways(
            score,
            Score::new(60),
            Score::new(80),
            Score::new(40),
            Outcome::Ask,
        );
        both_ways(score, Score::new(60), None, Score::new(40), Outcome::Ask);
    }

    fn around(base: u32, local: u32, remote: u32, total: Option<u32>) -> Around {
        Around {
            base,
            local,
            remote,
            merged: progress(base, local, remote).settled(),
            total,
        }
    }

    #[test]
    fn two_chosen_statuses_ask() {
        let a = around(3, 3, 3, Some(12));
        for (l, r) in [(Paused, Dropped), (Dropped, Paused), (Repeating, Paused)] {
            assert_eq!(
                status(Current, l, r, a),
                Outcome::Ask,
                "{l:?} against {r:?}"
            );
        }
        // Completed without reaching the end is a choice, too.
        let a = around(3, 3, 5, Some(12));
        assert_eq!(status(Current, Paused, Completed, a), Outcome::Ask);
        assert_eq!(status(Current, Completed, Paused, a), Outcome::Ask);
        // And without a known length nothing is the end.
        let a = around(3, 3, 12, None);
        assert_eq!(status(Current, Paused, Completed, a), Outcome::Ask);
    }

    #[test]
    fn reaching_the_end_completes_by_itself_on_either_side() {
        // The tracker reached episode 12 of 12 while the device paused.
        let a = around(4, 4, 12, Some(12));
        assert_eq!(
            status(Current, Paused, Completed, a),
            Outcome::Settled(Completed)
        );
        let a = around(4, 12, 4, Some(12));
        assert_eq!(
            status(Current, Completed, Paused, a),
            Outcome::Settled(Completed)
        );
    }

    #[test]
    fn the_first_progress_on_a_planned_work_gives_way_to_a_chosen_status() {
        // The device started a planned work; the tracker dropped it.
        let a = around(0, 1, 0, Some(12));
        assert_eq!(
            status(Planning, Current, Dropped, a),
            Outcome::Settled(Dropped)
        );
        let a = around(0, 0, 1, Some(12));
        assert_eq!(
            status(Planning, Dropped, Current, a),
            Outcome::Settled(Dropped)
        );
        // Started on both sides is the same value: nothing to decide.
        let a = around(0, 1, 2, Some(12));
        assert_eq!(
            status(Planning, Current, Current, a),
            Outcome::Settled(Current)
        );
    }

    #[test]
    fn current_is_only_natural_when_the_work_was_planned_and_progress_rose() {
        // Paused back to Current is a choice.
        let a = around(3, 4, 3, Some(12));
        assert_eq!(status(Paused, Current, Dropped, a), Outcome::Ask);
        // Planned, but this side read nothing: a choice too.
        let a = around(0, 0, 0, Some(12));
        assert_eq!(status(Planning, Current, Dropped, a), Outcome::Ask);
    }
}
