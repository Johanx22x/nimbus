// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading progress.

use domain::ids::{ChapterId, WorkId};
use domain::library::Number;
use domain::outbox::{OutboxTarget, ProgressUpdate};
use domain::progress::{ChapterProgress, WorkProgress};
use domain::time::Timestamp;
use domain::tracker::{AccountId, TrackerKey};
use rusqlite::{OptionalExtension, params};

use crate::codec::{number_from_sql, to_u32};
use crate::error::{Error, Result};
use crate::outbox::{Enqueued, enqueue_target_in, tag_for};
use crate::store::Store;

/// A tracker update to queue with a progress write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    /// The tracker.
    pub tracker: TrackerKey,
    /// The account the update was worked out for; see
    /// [`Store::outbox_enqueue_for`].
    pub owner: Option<AccountId>,
    /// The update.
    pub update: ProgressUpdate,
    /// Whom it is for, when not the work of the chapter written: an
    /// episode that belongs to a sequel's entry updates that entry, by
    /// the local work linked to it or by the tracker's id.
    pub target: Option<OutboxTarget>,
}

/// Queues `queue` with a progress write on a chapter of `work`, at
/// `at`, for the queue's target or else for `work`.
pub(crate) fn enqueue_with(
    tx: &rusqlite::Transaction<'_>,
    work: WorkId,
    queue: Queue,
    at: Timestamp,
) -> Result<Enqueued> {
    let Queue {
        tracker,
        owner,
        update,
        target,
    } = queue;
    let owner = tag_for(tx, &tracker, owner)?;
    let target = target.unwrap_or(OutboxTarget::Work(work));
    enqueue_target_in(tx, &target, &tracker, owner.as_ref(), update, at)
}

impl Store {
    /// Records progress in a chapter. Returns `false`, and changes nothing,
    /// if the stored progress is newer than `progress.updated_at`.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the chapter does not exist.
    pub fn set_progress(&self, chapter: ChapterId, progress: ChapterProgress) -> Result<bool> {
        self.write(move |tx| set_progress_in(tx, chapter, progress, false))
    }

    /// Records progress in a chapter and, in the same transaction, queues
    /// `update` for `tracker` on the chapter's work, so a crash can never
    /// keep one without the other. The update is only queued when the
    /// progress was recorded. Returns whether it was, and what the
    /// enqueue did.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the chapter does not exist.
    pub fn set_progress_and_enqueue(
        &self,
        chapter: ChapterId,
        progress: ChapterProgress,
        queue: Option<Queue>,
    ) -> Result<(bool, Option<Enqueued>)> {
        self.progress_and_enqueue(chapter, progress, queue, false)
    }

    /// [`Store::set_progress_and_enqueue`] for reading: a chapter stored as
    /// completed stays completed, whatever `progress.completed` says, so
    /// turning back a page in a read chapter never makes it unread. The
    /// check runs inside the write, so no stale read can undo it. Marking
    /// a chapter unread on purpose goes through the plain variant.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the chapter does not exist.
    pub fn record_reading_progress(
        &self,
        chapter: ChapterId,
        progress: ChapterProgress,
        queue: Option<Queue>,
    ) -> Result<(bool, Option<Enqueued>)> {
        self.progress_and_enqueue(chapter, progress, queue, true)
    }

    fn progress_and_enqueue(
        &self,
        chapter: ChapterId,
        progress: ChapterProgress,
        queue: Option<Queue>,
        sticky: bool,
    ) -> Result<(bool, Option<Enqueued>)> {
        self.write(move |tx| {
            if !set_progress_in(tx, chapter, progress, sticky)? {
                return Ok((false, None));
            }
            let Some(queue) = queue else {
                return Ok((true, None));
            };
            let work: i64 = tx.query_row(
                "SELECT work_id FROM chapters WHERE id = ?1",
                [chapter.raw()],
                |r| r.get(0),
            )?;
            let queued = enqueue_with(tx, WorkId::from_raw(work), queue, progress.updated_at)?;
            Ok((true, Some(queued)))
        })
    }

    /// Progress in one chapter, if it was ever opened.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn progress(&self, chapter: ChapterId) -> Result<Option<ChapterProgress>> {
        self.read(|tx| {
            let raw: Option<(i64, bool, i64)> = tx
                .query_row(
                    "SELECT page, completed, updated_at FROM chapter_progress
                     WHERE chapter_id = ?1",
                    [chapter.raw()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            raw.map(|(page, completed, updated_at)| {
                Ok(ChapterProgress {
                    page: to_u32(page, "page")?,
                    completed,
                    updated_at: Timestamp::from_millis(updated_at),
                })
            })
            .transpose()
        })
    }

    /// Progress over a work. The chapter counts cover files present on
    /// disk; `highest_completed`, `last_read` and `updated_at` cover every
    /// chapter, missing ones included, so deleting chapters already read
    /// never lowers the progress sent to a tracker.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the work does not exist.
    pub fn work_progress(&self, work: WorkId) -> Result<WorkProgress> {
        self.read(|tx| {
            let exists: Option<i64> = tx
                .query_row("SELECT 1 FROM works WHERE id = ?1", [work.raw()], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(Error::NotFound {
                    what: "work",
                    id: work.raw(),
                });
            }
            // Counts cover files on disk; what was read covers every
            // chapter, so deleting read files does not lower progress.
            let (total, completed, highest, updated): (i64, i64, Option<i64>, Option<i64>) = tx
                .query_row(
                    "SELECT count(*) FILTER (WHERE c.missing_since IS NULL),
                            count(*) FILTER (WHERE c.missing_since IS NULL AND p.completed = 1),
                            max(CASE WHEN p.completed = 1 THEN c.number END),
                            max(p.updated_at)
                     FROM chapters c LEFT JOIN chapter_progress p ON p.chapter_id = c.id
                     WHERE c.work_id = ?1",
                    [work.raw()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?;
            let last_read: Option<i64> = tx
                .query_row(
                    "SELECT c.id FROM chapters c JOIN chapter_progress p ON p.chapter_id = c.id
                     WHERE c.work_id = ?1
                     ORDER BY p.updated_at DESC, c.id DESC LIMIT 1",
                    [work.raw()],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(WorkProgress {
                work,
                chapters_total: to_u32(total, "chapter count")?,
                chapters_completed: to_u32(completed, "chapter count")?,
                highest_completed: number_from_sql(highest)?,
                last_read: last_read.map(ChapterId::from_raw),
                updated_at: updated.map(Timestamp::from_millis),
            })
        })
    }
}

impl Store {
    /// The highest chapter of `work` finished at or after `since`, missing
    /// chapters included, as [`WorkProgress::highest_completed`] counts.
    /// Finishing a chapter again counts; opening one finished earlier
    /// does not.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn highest_completed_since(
        &self,
        work: WorkId,
        since: Timestamp,
    ) -> Result<Option<Number>> {
        self.read(|tx| {
            let highest: Option<i64> = tx.query_row(
                "SELECT max(c.number) FROM chapters c
                 JOIN chapter_progress p ON p.chapter_id = c.id
                 WHERE c.work_id = ?1 AND p.completed = 1 AND p.completed_at >= ?2",
                params![work.raw(), since.as_millis()],
                |row| row.get(0),
            )?;
            number_from_sql(highest)
        })
    }
}

/// [`Store::set_progress`] inside a write transaction. With `sticky`, a
/// stored completion is kept.
fn set_progress_in(
    tx: &rusqlite::Transaction<'_>,
    chapter: ChapterId,
    progress: ChapterProgress,
    sticky: bool,
) -> Result<bool> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM chapters WHERE id = ?1",
            [chapter.raw()],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(Error::NotFound {
            what: "chapter",
            id: chapter.raw(),
        });
    }
    // `completed_at` moves only when this write finishes the chapter; a
    // kept completion keeps its time.
    let changed = tx.execute(
        "INSERT INTO chapter_progress (chapter_id, page, completed, updated_at, completed_at)
         VALUES (?1, ?2, ?3, ?4, CASE WHEN ?3 THEN ?4 END)
         ON CONFLICT (chapter_id) DO UPDATE SET
             page = excluded.page,
             completed = excluded.completed OR (?5 AND chapter_progress.completed),
             updated_at = excluded.updated_at,
             completed_at = CASE
                 WHEN excluded.completed THEN excluded.updated_at
                 WHEN ?5 AND chapter_progress.completed THEN chapter_progress.completed_at
             END
         WHERE excluded.updated_at >= chapter_progress.updated_at",
        params![
            chapter.raw(),
            progress.page,
            progress.completed,
            progress.updated_at.as_millis(),
            sticky
        ],
    )?;
    Ok(changed > 0)
}
