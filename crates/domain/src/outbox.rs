// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Changes waiting to be sent to a tracker, kept so that reading offline
//! or adding a work to a list offline still syncs later.

use crate::ids::{OutboxId, WorkId};
use crate::library::MediaKind;
use crate::time::Timestamp;
use crate::tracker::{ListStatus, RemoteId, TrackerKey};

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

/// The work a change is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OutboxTarget {
    /// A local work, linked to the tracker or about to be.
    Work(WorkId),
    /// A work known only on the tracker, by its kind and remote id: one
    /// the user adds to a list without having it on disk.
    Remote {
        /// Anime or manga.
        kind: MediaKind,
        /// The tracker's id.
        id: RemoteId,
    },
}

/// One pending update in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    /// Its id; also its place in the queue.
    pub id: OutboxId,
    /// The work.
    pub target: OutboxTarget,
    /// The tracker to send it to.
    pub tracker: TrackerKey,
    /// What to set.
    pub update: ProgressUpdate,
    /// An add to the user's lists: the entry is created with the update's
    /// status only if the tracker has none for the work, and an entry it
    /// already has is never changed by it.
    pub adds: bool,
    /// When it was queued.
    pub enqueued_at: Timestamp,
    /// Failed send attempts so far.
    pub attempts: u32,
    /// The last failure, for display.
    pub last_error: Option<String>,
}

impl OutboxEntry {
    /// The local work, when the change is for one.
    #[must_use]
    pub fn work(&self) -> Option<WorkId> {
        match self.target {
            OutboxTarget::Work(w) => Some(w),
            OutboxTarget::Remote { .. } => None,
        }
    }
}
