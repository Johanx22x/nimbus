// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Links between works and tracker entries.

use domain::ids::WorkId;
use domain::time::Timestamp;
use domain::tracker::{ListStatus, RemoteId, Score, TrackerKey, TrackerLink};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::error::{Error, Result};
use crate::store::Store;

const COLUMNS: &str = "work_id, tracker, remote_id, status, score, remote_progress, synced_at";

type RawLink = (
    i64,
    String,
    String,
    Option<String>,
    Option<u8>,
    Option<u32>,
    Option<i64>,
);

fn invalid(e: &domain::ParseError) -> Error {
    Error::Invalid(e.to_string())
}

fn link_from_raw(raw: RawLink) -> Result<TrackerLink> {
    let (work, tracker, remote, status, score, progress, synced) = raw;
    Ok(TrackerLink {
        work: WorkId::from_raw(work),
        tracker: TrackerKey::new(&tracker).map_err(|e| invalid(&e))?,
        remote_id: RemoteId::new(&remote).map_err(|e| invalid(&e))?,
        status: status
            .map(|s| s.parse::<ListStatus>())
            .transpose()
            .map_err(|e| invalid(&e))?,
        score: score.map(Score::new).transpose().map_err(|e| invalid(&e))?,
        remote_progress: progress,
        synced_at: synced.map(Timestamp::from_millis),
    })
}

fn query_links(
    tx: &Transaction<'_>,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<TrackerLink>> {
    let sql = format!("SELECT {COLUMNS} FROM tracker_links WHERE {filter} ORDER BY tracker");
    let mut stmt = tx.prepare(&sql)?;
    let raws = stmt
        .query_map(params, |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<RawLink>>>()?;
    raws.into_iter().map(link_from_raw).collect()
}

pub(crate) fn require_work(tx: &Transaction<'_>, work: WorkId) -> Result<()> {
    let found: Option<i64> = tx
        .query_row("SELECT 1 FROM works WHERE id = ?1", [work.raw()], |r| {
            r.get(0)
        })
        .optional()?;
    found.map(|_| ()).ok_or(Error::NotFound {
        what: "work",
        id: work.raw(),
    })
}

impl Store {
    /// Whether `tracker` has a sign-out whose token the secret store may
    /// still hold. No record means no.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn signed_out(&self, tracker: &TrackerKey) -> Result<bool> {
        let key = tracker.as_str().to_owned();
        self.read(move |tx| {
            let flag: Option<i64> = tx
                .query_row(
                    "SELECT signed_out FROM tracker_state WHERE tracker = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(flag == Some(1))
        })
    }

    /// Notes, or clears, a sign-out of `tracker` whose token the secret
    /// store may still hold.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn set_signed_out(&self, tracker: &TrackerKey, signed_out: bool) -> Result<()> {
        let key = tracker.as_str().to_owned();
        self.write(move |tx| {
            tx.execute(
                "INSERT INTO tracker_state (tracker, signed_out) VALUES (?1, ?2)
                 ON CONFLICT (tracker) DO UPDATE SET signed_out = excluded.signed_out",
                params![key, i64::from(signed_out)],
            )?;
            Ok(())
        })
    }

    /// Creates or replaces the link between `link.work` and `link.tracker`.
    /// A work has at most one link per tracker.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the work does not exist.
    pub fn set_link(&self, link: TrackerLink) -> Result<()> {
        self.write(move |tx| {
            require_work(tx, link.work)?;
            tx.execute(
                "INSERT INTO tracker_links
                     (work_id, tracker, remote_id, status, score, remote_progress, synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (work_id, tracker) DO UPDATE SET
                     remote_id = excluded.remote_id,
                     status = excluded.status,
                     score = excluded.score,
                     remote_progress = excluded.remote_progress,
                     synced_at = excluded.synced_at",
                params![
                    link.work.raw(),
                    link.tracker.as_str(),
                    link.remote_id.as_str(),
                    link.status.map(ListStatus::as_str),
                    link.score.map(Score::points),
                    link.remote_progress,
                    link.synced_at.map(Timestamp::as_millis),
                ],
            )?;
            Ok(())
        })
    }

    /// Removes a work's link to a tracker. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn remove_link(&self, work: WorkId, tracker: &TrackerKey) -> Result<bool> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            let removed = tx.execute(
                "DELETE FROM tracker_links WHERE work_id = ?1 AND tracker = ?2",
                params![work.raw(), tracker.as_str()],
            )?;
            Ok(removed > 0)
        })
    }

    /// Every link of a work, by tracker.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn links(&self, work: WorkId) -> Result<Vec<TrackerLink>> {
        self.read(|tx| query_links(tx, "work_id = ?1", [work.raw()]))
    }

    /// The link of a work to one tracker.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn link(&self, work: WorkId, tracker: &TrackerKey) -> Result<Option<TrackerLink>> {
        self.read(|tx| {
            Ok(query_links(
                tx,
                "work_id = ?1 AND tracker = ?2",
                params![work.raw(), tracker.as_str()],
            )?
            .pop())
        })
    }

    /// Local works linked to one tracker entry. Usually one; more if the
    /// same series sits in two folders.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn works_linked_to(&self, tracker: &TrackerKey, remote: &RemoteId) -> Result<Vec<WorkId>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT work_id FROM tracker_links WHERE tracker = ?1 AND remote_id = ?2
                 ORDER BY work_id",
            )?;
            let ids = stmt
                .query_map(params![tracker.as_str(), remote.as_str()], |row| {
                    Ok(WorkId::from_raw(row.get(0)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(ids)
        })
    }
}
