// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The outbox of progress updates waiting for a tracker.
//!
//! Delivery is at least once: [`Store::outbox_dequeue`] hands out entries
//! without removing them, and [`Store::outbox_ack`] removes one after the
//! tracker accepted it. An entry that was sent but not acknowledged, for
//! example because the app quit, is sent again; updates are absolute, so
//! sending one twice is harmless.
//!
//! Every entry belongs to the account it was queued for (ADR 0007): the
//! queue hands out only the entries of the account that owns the
//! tracker's state now. Entries of another account are held, untouched,
//! until that account signs in again.

use domain::ids::{OutboxId, WorkId};
use domain::outbox::{OutboxEntry, ProgressUpdate};
use domain::time::Timestamp;
use domain::tracker::{AccountId, ListStatus, TrackerKey};
use rusqlite::{OptionalExtension, params};

use crate::codec::to_u32;
use crate::error::{Error, Result};
use crate::store::Store;
use crate::tracker::{adopter_in, owner_in, require_work};

/// Entries of the account that owns the tracker's state now; `?1` is the
/// tracker. Before any account, the entries nobody owns.
const OWNED: &str = "owner IS (SELECT owner FROM tracker_state WHERE tracker = ?1)";

/// A pending row: id, chapters, volumes, status and when it was queued.
type PendingRow = (i64, i64, Option<i64>, Option<String>, i64);

/// What [`Store::outbox_enqueue`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enqueued {
    /// The pending entry for the work and tracker after the call.
    pub id: OutboxId,
    /// `false` if the update changed nothing and was skipped.
    pub applied: bool,
}

/// Merges `new` into the pending `old`; see [`Store::outbox_enqueue`].
fn merge(
    old: ProgressUpdate,
    old_at: Timestamp,
    new: ProgressUpdate,
    new_at: Timestamp,
) -> ProgressUpdate {
    let max = |a: Option<u32>, b: Option<u32>| a.max(b);
    let status = if new_at >= old_at {
        new.status.or(old.status)
    } else {
        old.status.or(new.status)
    };
    ProgressUpdate {
        chapters: old.chapters.max(new.chapters),
        volumes: max(old.volumes, new.volumes),
        status,
    }
}

/// Longest error message kept for an entry.
const MAX_ERROR_LEN: usize = 1024;

impl Store {
    /// Queues an update of `work` on `tracker`, merged with any pending
    /// one for the same work and tracker:
    ///
    /// - `chapters` and `volumes` take the larger value. Progress in the
    ///   outbox never goes down, so a late or out-of-order update cannot
    ///   undo a newer one. Lowering progress on the tracker is not done
    ///   through the outbox.
    /// - `None` means "no change", never "clear": a `None` keeps the pending
    ///   value.
    /// - `status` takes the value of the most recent update (by `at`) that
    ///   has one; a late update only fills a status the pending one lacks.
    ///
    /// If the merge changes the pending entry, it is replaced by a new entry
    /// at the back of the queue, so acknowledging the old one, already
    /// handed out by [`Store::outbox_dequeue`], cannot drop the new values.
    /// If it changes nothing, the update is skipped and
    /// [`Enqueued::applied`] is `false`.
    ///
    /// The entry is queued for the account that owns the tracker's state
    /// now, and merges only with that account's pending entry.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the work does not exist.
    pub fn outbox_enqueue(
        &self,
        work: WorkId,
        tracker: &TrackerKey,
        update: ProgressUpdate,
        at: Timestamp,
    ) -> Result<Enqueued> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            let owner = owner_in(tx, &tracker)?.map(|o| o.account);
            enqueue_in(tx, work, &tracker, owner.as_ref(), update, at)
        })
    }

    /// [`Store::outbox_enqueue`] for an update worked out while `owner`
    /// owned the tracker's state. If another account took over meanwhile,
    /// the entry is held for `owner`, never handed to the new one. An
    /// update worked out before any account signed in (`None`) belongs to
    /// the first account, as everything queued before it does.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the work does not exist.
    pub fn outbox_enqueue_for(
        &self,
        work: WorkId,
        tracker: &TrackerKey,
        owner: Option<&AccountId>,
        update: ProgressUpdate,
        at: Timestamp,
    ) -> Result<Enqueued> {
        let tracker = tracker.clone();
        let owner = owner.cloned();
        self.write(move |tx| {
            let owner = tag_for(tx, &tracker, owner)?;
            enqueue_in(tx, work, &tracker, owner.as_ref(), update, at)
        })
    }

    /// How many entries for `tracker` belong to another account than the
    /// one that owns its state now: held, not sent, until it signs in
    /// again. They are kept with no time limit; nothing but that account's
    /// session sends them.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn outbox_held(&self, tracker: &TrackerKey) -> Result<usize> {
        self.read(|tx| {
            let n: i64 = tx.query_row(
                &format!("SELECT count(*) FROM outbox WHERE tracker = ?1 AND NOT ({OWNED})"),
                [tracker.as_str()],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
    }

    /// Sets the failed attempts of every pending entry for `tracker`
    /// back to zero, as when the user asks for another try. Returns how
    /// many had failed.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn outbox_reset_attempts(&self, tracker: &TrackerKey) -> Result<usize> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            Ok(tx.execute(
                "UPDATE outbox SET attempts = 0 WHERE tracker = ?1 AND attempts > 0",
                [tracker.as_str()],
            )?)
        })
    }

    /// Up to `limit` pending entries for `tracker`, oldest first, of the
    /// account that owns its state now; never another account's. They
    /// stay queued until acknowledged.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn outbox_dequeue(&self, tracker: &TrackerKey, limit: usize) -> Result<Vec<OutboxEntry>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, work_id, chapters, volumes, status, enqueued_at, attempts, last_error
                 FROM outbox WHERE tracker = ?1 AND {OWNED} ORDER BY id LIMIT ?2",
            ))?;
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let raws = stmt
                .query_map(params![tracker.as_str(), limit], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            raws.into_iter()
                .map(
                    |(id, work, chapters, volumes, status, at, attempts, error)| {
                        Ok(OutboxEntry {
                            id: OutboxId::from_raw(id),
                            work: WorkId::from_raw(work),
                            tracker: tracker.clone(),
                            update: ProgressUpdate {
                                chapters: to_u32(chapters, "chapters")?,
                                volumes: volumes.map(|v| to_u32(v, "volumes")).transpose()?,
                                status: status
                                    .map(|s| s.parse::<ListStatus>())
                                    .transpose()
                                    .map_err(|e| Error::Invalid(e.to_string()))?,
                            },
                            enqueued_at: Timestamp::from_millis(at),
                            attempts: to_u32(attempts, "attempts")?,
                            last_error: error,
                        })
                    },
                )
                .collect()
        })
    }

    /// Removes an entry the tracker accepted. Returns whether it was still
    /// queued; `false` means it was replaced by a newer update meanwhile.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn outbox_ack(&self, id: OutboxId) -> Result<bool> {
        self.write(move |tx| Ok(tx.execute("DELETE FROM outbox WHERE id = ?1", [id.raw()])? > 0))
    }

    /// Records a failed attempt to send an entry, which stays queued.
    /// Returns whether it was still queued.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn outbox_fail(&self, id: OutboxId, error: &str) -> Result<bool> {
        let error: String = error.chars().take(MAX_ERROR_LEN).collect();
        self.write(move |tx| {
            let updated = tx.execute(
                "UPDATE outbox SET attempts = attempts + 1, last_error = ?2 WHERE id = ?1",
                params![id.raw(), error],
            )?;
            Ok(updated > 0)
        })
    }
}

/// The account an update worked out under `owner` is queued for: see
/// [`Store::outbox_enqueue_for`].
pub(crate) fn tag_for(
    tx: &rusqlite::Transaction<'_>,
    tracker: &TrackerKey,
    owner: Option<AccountId>,
) -> Result<Option<AccountId>> {
    Ok(match owner {
        // Worked out before any account: the first one adopts it, as it
        // adopted everything else queued before it, even when another
        // account owns the state by the time it is written.
        None => adopter_in(tx, tracker)?,
        owner => owner,
    })
}

/// [`Store::outbox_enqueue`] inside a write transaction, for `owner`.
pub(crate) fn enqueue_in(
    tx: &rusqlite::Transaction<'_>,
    work: WorkId,
    tracker: &TrackerKey,
    owner: Option<&AccountId>,
    update: ProgressUpdate,
    at: Timestamp,
) -> Result<Enqueued> {
    require_work(tx, work)?;
    let owner = owner.map(AccountId::as_str);
    let pending: Option<PendingRow> = tx
        .query_row(
            "SELECT id, chapters, volumes, status, enqueued_at FROM outbox
                 WHERE work_id = ?1 AND tracker = ?2 AND owner IS ?3",
            params![work.raw(), tracker.as_str(), owner],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let (merged, at) = match pending {
        None => (update, at),
        Some((id, chapters, volumes, status, enqueued_at)) => {
            let old = ProgressUpdate {
                chapters: to_u32(chapters, "chapters")?,
                volumes: volumes.map(|v| to_u32(v, "volumes")).transpose()?,
                status: status
                    .map(|s| s.parse::<ListStatus>())
                    .transpose()
                    .map_err(|e| Error::Invalid(e.to_string()))?,
            };
            let old_at = Timestamp::from_millis(enqueued_at);
            let merged = merge(old, old_at, update, at);
            if merged == old {
                return Ok(Enqueued {
                    id: OutboxId::from_raw(id),
                    applied: false,
                });
            }
            tx.execute("DELETE FROM outbox WHERE id = ?1", [id])?;
            (merged, old_at.max(at))
        }
    };
    let id: i64 = tx.query_row(
        "INSERT INTO outbox (work_id, tracker, chapters, volumes, status, enqueued_at, owner)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING id",
        params![
            work.raw(),
            tracker.as_str(),
            merged.chapters,
            merged.volumes,
            merged.status.map(ListStatus::as_str),
            at.as_millis(),
            owner,
        ],
        |row| row.get(0),
    )?;
    Ok(Enqueued {
        id: OutboxId::from_raw(id),
        applied: true,
    })
}
