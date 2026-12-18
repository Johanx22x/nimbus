// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Progress updates waiting to be sent to a tracker, kept so that reading
//! offline still syncs later.

use crate::ids::{OutboxId, WorkId};
use crate::time::Timestamp;
use crate::tracker::{ListStatus, TrackerKey};

/// The state to set on the tracker. Every field is absolute, not a delta,
/// so a newer update for the same work replaces an older one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressUpdate {
    /// Chapters read.
    pub chapters: u32,
    /// Volumes read, if known.
    pub volumes: Option<u32>,
    /// List status to set, if it changes.
    pub status: Option<ListStatus>,
}

/// One pending update in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    /// Its id; also its place in the queue.
    pub id: OutboxId,
    /// The local work.
    pub work: WorkId,
    /// The tracker to send it to.
    pub tracker: TrackerKey,
    /// What to set.
    pub update: ProgressUpdate,
    /// When it was queued.
    pub enqueued_at: Timestamp,
    /// Failed send attempts so far.
    pub attempts: u32,
    /// The last failure, for display.
    pub last_error: Option<String>,
}
