// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading progress, per chapter and per work.

use crate::ids::{ChapterId, WorkId};
use crate::library::Number;
use crate::time::Timestamp;

/// Where the reader is in one chapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChapterProgress {
    /// Zero-based index of the last page shown.
    pub page: u32,
    /// Whether the chapter was read to the end.
    pub completed: bool,
    /// When this progress was recorded. A write older than the stored one
    /// is ignored, so a late update cannot undo a newer one.
    pub updated_at: Timestamp,
}

/// Progress over a whole work, derived from its chapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkProgress {
    /// The work.
    pub work: WorkId,
    /// Chapters present on disk.
    pub chapters_total: u32,
    /// Chapters present on disk and completed.
    pub chapters_completed: u32,
    /// The highest chapter number completed, if any completed chapter has one,
    /// including chapters no longer on disk. This is what a tracker calls
    /// progress.
    pub highest_completed: Option<Number>,
    /// The chapter touched most recently, to resume reading; it may be
    /// missing from disk.
    pub last_read: Option<ChapterId>,
    /// When any chapter's progress last changed.
    pub updated_at: Option<Timestamp>,
}
