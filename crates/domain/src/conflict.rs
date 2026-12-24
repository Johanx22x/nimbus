// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sync conflicts: a work both this device and the tracker changed in a
//! way only the user can settle (ADR 0016). Until the user answers, the
//! work's queued changes are held.

use crate::ids::WorkId;
use crate::time::Timestamp;
use crate::tracker::ListStatus;

/// What the last sync saw on the tracker: the values both sides changed
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConflictBase {
    /// Episodes or chapters.
    pub progress: u32,
    /// The list status.
    pub status: ListStatus,
    /// This device's own progress then, if known.
    pub device: Option<u32>,
}

/// One side's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConflictSide {
    /// Episodes or chapters.
    pub progress: u32,
    /// The list status.
    pub status: ListStatus,
    /// When this side last changed, if known.
    pub changed_at: Option<Timestamp>,
}

/// A work waiting for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncConflict {
    /// The local work.
    pub work: WorkId,
    /// What the last sync saw.
    pub base: ConflictBase,
    /// This device's values.
    pub device: ConflictSide,
    /// The tracker's values.
    pub tracker: ConflictSide,
    /// Whether the progress differs in a way that needs the user.
    pub progress: bool,
    /// Whether the status differs in a way that needs the user.
    pub status: bool,
    /// The tracker no longer has the entry, while this device changed it:
    /// [`Keep::Tracker`] keeps it removed and unlinks the work,
    /// [`Keep::Device`] adds it back with this device's values. The
    /// tracker side then repeats the base.
    pub removed: bool,
}

/// The user's answer to a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Send this device's values to the tracker.
    Device,
    /// Take the tracker's values and drop this device's queued changes.
    Tracker,
}
