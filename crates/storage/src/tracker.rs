// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Links between works and tracker entries.

use std::collections::BTreeSet;

use domain::ids::WorkId;
use domain::time::Timestamp;
use domain::tracker::{
    AccountId, Claim, ListStatus, RemoteId, Score, TrackerKey, TrackerLink, TrackerOwner,
};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::error::{Error, Result};
use crate::store::Store;

const COLUMNS: &str = "work_id, tracker, remote_id, status, score, remote_progress, synced_at";

/// Rows (of `outbox` or `sync_conflicts`) of the account that owns the
/// state of the tracker `?2` now; before any account, the rows nobody owns.
const OWNER_NOW: &str = "owner IS (SELECT owner FROM tracker_state WHERE tracker = ?2)";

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

/// The owner of `tracker`'s sync state, inside a transaction.
pub(crate) fn owner_in(tx: &Transaction<'_>, tracker: &TrackerKey) -> Result<Option<TrackerOwner>> {
    let raw: Option<(Option<String>, Option<i64>)> = tx
        .query_row(
            "SELECT owner, owner_since FROM tracker_state WHERE tracker = ?1",
            [tracker.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((Some(account), since)) = raw else {
        return Ok(None);
    };
    Ok(Some(TrackerOwner {
        account: AccountId::new(&account).map_err(|e| invalid(&e))?,
        since: since.map(Timestamp::from_millis),
    }))
}

/// The first account that owned `tracker`'s sync state, inside a
/// transaction: reading done before any account signed in is its own.
pub(crate) fn adopter_in(tx: &Transaction<'_>, tracker: &TrackerKey) -> Result<Option<AccountId>> {
    let raw: Option<Option<String>> = tx
        .query_row(
            "SELECT adopted_by FROM tracker_state WHERE tracker = ?1",
            [tracker.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    raw.flatten()
        .map(|a| AccountId::new(&a).map_err(|e| invalid(&e)))
        .transpose()
}

impl Store {
    /// The account `tracker`'s links and queued changes belong to, if any
    /// account has opened a session yet.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn tracker_owner(&self, tracker: &TrackerKey) -> Result<Option<TrackerOwner>> {
        self.read(|tx| owner_in(tx, tracker))
    }

    /// Makes `account` the owner of `tracker`'s sync state, at `now`, in
    /// one transaction (ADR 0007):
    ///
    /// - The first account adopts what is there: the links, and the
    ///   changes queued before any account signed in.
    /// - Another account's state is never used for this one: every link
    ///   to `tracker` is removed, with the remote status, score and
    ///   progress it mirrored and the lists last read, and the old
    ///   account's queued changes and conflicts stay
    ///   tagged with it, held until it signs in again. Reading progress on
    ///   this device stays, but only chapters completed after the switch
    ///   count as the new account's reading. The switch is put after
    ///   `now` and after every completion already stored, so a clock that
    ///   ran ahead cannot make the old account's reading look newer.
    ///
    /// # Errors
    ///
    /// In the same transaction, `tracker` is noted as having a session
    /// open ([`Store::tracker_session_open`]).
    ///
    /// # Errors
    ///
    /// Database errors only. Nothing changes then.
    pub fn claim_tracker(
        &self,
        tracker: &TrackerKey,
        account: &AccountId,
        now: Timestamp,
    ) -> Result<Claim> {
        let tracker = tracker.clone();
        let account = account.clone();
        self.write(move |tx| {
            let claim = match owner_in(tx, &tracker)? {
                Some(o) if o.account == account => Claim::Same,
                Some(o) => {
                    tx.execute(
                        "DELETE FROM tracker_links WHERE tracker = ?1",
                        [tracker.as_str()],
                    )?;
                    // The lists last read are the old account's.
                    tx.execute(
                        "DELETE FROM remote_lists WHERE tracker = ?1",
                        [tracker.as_str()],
                    )?;
                    let latest: Option<i64> = tx.query_row(
                        "SELECT max(completed_at) FROM chapter_progress",
                        [],
                        |row| row.get(0),
                    )?;
                    let since = latest.map_or(now.as_millis(), |l| {
                        now.as_millis().max(l.saturating_add(1))
                    });
                    tx.execute(
                        "UPDATE tracker_state SET owner = ?2, owner_since = ?3 WHERE tracker = ?1",
                        params![tracker.as_str(), account.as_str(), since],
                    )?;
                    Claim::Switched { from: o.account }
                }
                None => {
                    tx.execute(
                        "INSERT INTO tracker_state
                             (tracker, signed_out, owner, owner_since, adopted_by)
                         VALUES (?1, 0, ?2, NULL, ?2)
                         ON CONFLICT (tracker) DO UPDATE SET
                             owner = excluded.owner, owner_since = NULL,
                             adopted_by = excluded.adopted_by",
                        params![tracker.as_str(), account.as_str()],
                    )?;
                    tx.execute(
                        "UPDATE outbox SET owner = ?2 WHERE tracker = ?1 AND owner IS NULL",
                        params![tracker.as_str(), account.as_str()],
                    )?;
                    Claim::Adopted
                }
            };
            tx.execute(
                "UPDATE tracker_state SET session_open = 1 WHERE tracker = ?1",
                [tracker.as_str()],
            )?;
            Ok(claim)
        })
    }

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
    /// store may still hold. Noting one also notes the session closed, in
    /// the same write.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn set_signed_out(&self, tracker: &TrackerKey, signed_out: bool) -> Result<()> {
        let key = tracker.as_str().to_owned();
        self.write(move |tx| {
            tx.execute(
                "INSERT INTO tracker_state (tracker, signed_out) VALUES (?1, ?2)
                 ON CONFLICT (tracker) DO UPDATE SET
                     signed_out = excluded.signed_out,
                     session_open = CASE WHEN excluded.signed_out = 1 THEN 0
                                         ELSE session_open END",
                params![key, i64::from(signed_out)],
            )?;
            Ok(())
        })
    }

    /// Whether an account is signed in to `tracker`: a claim noted it and
    /// no session end since. No record means no.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn tracker_session_open(&self, tracker: &TrackerKey) -> Result<bool> {
        let key = tracker.as_str().to_owned();
        self.read(move |tx| {
            let flag: Option<i64> = tx
                .query_row(
                    "SELECT session_open FROM tracker_state WHERE tracker = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(flag == Some(1))
        })
    }

    /// Notes that no account is signed in to `tracker` any more, as when
    /// its token is refused or runs out.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn close_tracker_session(&self, tracker: &TrackerKey) -> Result<()> {
        let key = tracker.as_str().to_owned();
        self.write(move |tx| {
            tx.execute(
                "UPDATE tracker_state SET session_open = 0 WHERE tracker = ?1",
                [&key],
            )?;
            Ok(())
        })
    }

    /// Creates or replaces the link between `link.work` and `link.tracker`.
    /// A work has at most one link per tracker. Moved to another entry,
    /// the link keeps nothing of the old one: no cover, device base,
    /// rewatch, held sync conflict or queued tracker change of the work
    /// (the owner's on record: another account's are about its own links),
    /// which were all about that entry; the next sync
    /// treats the work as linked just now (ADR 0016). A user's earlier
    /// unlink ([`Store::unlink_by_user`]) no longer holds once the work is
    /// linked again.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the work does not exist.
    pub fn set_link(&self, link: TrackerLink) -> Result<()> {
        self.write(move |tx| {
            require_work(tx, link.work)?;
            // A conflict held for the old entry does not apply to the new,
            // and neither do the changes queued for it. Only the owner's
            // now: the links are its own (a switch resets them), and
            // another account's are held for it, about its own links.
            for table in ["sync_conflicts", "outbox"] {
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE tracker = ?2 AND work_id = ?1 AND {OWNER_NOW}
                           AND EXISTS (SELECT 1 FROM tracker_links
                                       WHERE work_id = ?1 AND tracker = ?2 AND remote_id != ?3)"
                    ),
                    params![
                        link.work.raw(),
                        link.tracker.as_str(),
                        link.remote_id.as_str()
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO tracker_links
                     (work_id, tracker, remote_id, status, score, remote_progress, synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (work_id, tracker) DO UPDATE SET
                     cover_url = CASE WHEN remote_id = excluded.remote_id
                                 THEN cover_url END,
                     device_progress = CASE WHEN remote_id = excluded.remote_id
                                       THEN device_progress END,
                     rewatch_from = CASE WHEN remote_id = excluded.remote_id
                                    THEN rewatch_from END,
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
            tx.execute(
                "DELETE FROM auto_link_off WHERE work_id = ?1 AND tracker = ?2",
                params![link.work.raw(), link.tracker.as_str()],
            )?;
            Ok(())
        })
    }

    /// Writes what `link` mirrors of its entry (status, score, progress and
    /// when it synced) only while the work is still linked to that entry
    /// on that tracker: a link the user moved or removed meanwhile stays
    /// as the user left it. Returns whether the link was written.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn refresh_link(&self, link: TrackerLink) -> Result<bool> {
        self.write(move |tx| {
            let n = tx.execute(
                "UPDATE tracker_links
                 SET status = ?4, score = ?5, remote_progress = ?6, synced_at = ?7
                 WHERE work_id = ?1 AND tracker = ?2 AND remote_id = ?3",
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
            Ok(n > 0)
        })
    }

    /// Stores the cover image address the tracker gave for each linked
    /// entry: `(work, entry, url)`, each written only while `work` is
    /// still linked to `entry` on `tracker` and only when it changes.
    /// `None` clears it. Returns how many links changed.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn set_link_covers(
        &self,
        tracker: &TrackerKey,
        covers: Vec<(WorkId, RemoteId, Option<String>)>,
    ) -> Result<usize> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            let mut stmt = tx.prepare(
                "UPDATE tracker_links SET cover_url = ?4
                 WHERE work_id = ?1 AND tracker = ?2 AND remote_id = ?3
                   AND cover_url IS NOT ?4",
            )?;
            let mut changed = 0;
            for (work, remote, url) in &covers {
                let url = url.as_deref().filter(|u| (1..=2048).contains(&u.len()));
                changed +=
                    stmt.execute(params![work.raw(), tracker.as_str(), remote.as_str(), url])?;
            }
            Ok(changed)
        })
    }

    /// The cover image address stored for every link to `tracker`, by
    /// work: only links that have one.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn link_covers(&self, tracker: &TrackerKey) -> Result<Vec<(WorkId, String)>> {
        let tracker = tracker.clone();
        self.read(move |tx| {
            let mut stmt = tx.prepare(
                "SELECT work_id, cover_url FROM tracker_links
                 WHERE tracker = ?1 AND cover_url IS NOT NULL ORDER BY work_id",
            )?;
            let rows = stmt
                .query_map([tracker.as_str()], |row| {
                    Ok((WorkId::from_raw(row.get(0)?), row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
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

    /// Removes a work's link to a tracker as the user asked, with any
    /// sync conflict held for it, and keeps
    /// sync from linking the work to that tracker again by its title
    /// ([`Store::auto_link_off`]) until it is linked some other way
    /// ([`Store::set_link`]). Returns whether there was a link.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the work does not exist.
    pub fn unlink_by_user(&self, work: WorkId, tracker: &TrackerKey) -> Result<bool> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            require_work(tx, work)?;
            let removed = tx.execute(
                "DELETE FROM tracker_links WHERE work_id = ?1 AND tracker = ?2",
                params![work.raw(), tracker.as_str()],
            )?;
            tx.execute(
                &format!(
                    "DELETE FROM sync_conflicts WHERE work_id = ?1 AND tracker = ?2 AND {OWNER_NOW}"
                ),
                params![work.raw(), tracker.as_str()],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO auto_link_off (work_id, tracker) VALUES (?1, ?2)",
                params![work.raw(), tracker.as_str()],
            )?;
            Ok(removed > 0)
        })
    }

    /// The works the user unlinked from `tracker` ([`Store::unlink_by_user`])
    /// and that are not linked to it since: sync does not link them by
    /// their title.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn auto_link_off(&self, tracker: &TrackerKey) -> Result<BTreeSet<WorkId>> {
        let tracker = tracker.clone();
        self.read(move |tx| {
            let mut stmt = tx
                .prepare("SELECT work_id FROM auto_link_off WHERE tracker = ?1 ORDER BY work_id")?;
            let rows = stmt
                .query_map([tracker.as_str()], |row| Ok(WorkId::from_raw(row.get(0)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Forgets the remote state every link to `tracker` mirrors (status,
    /// score, progress, sync time), as when its account signs out. The
    /// links stay, so the works stay matched to their entries. Returns
    /// how many links there were.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn clear_link_state(&self, tracker: &TrackerKey) -> Result<usize> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            Ok(tx.execute(
                "UPDATE tracker_links
                 SET status = NULL, score = NULL, remote_progress = NULL, synced_at = NULL,
                     device_progress = NULL, rewatch_from = NULL
                 WHERE tracker = ?1",
                [tracker.as_str()],
            )?)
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
