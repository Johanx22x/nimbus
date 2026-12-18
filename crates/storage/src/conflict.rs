// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sync conflicts waiting for the user, and the last lists a pass read
//! (ADR 0016).
//!
//! Both belong to one account (ADR 0007): they are only ever read,
//! replaced or resolved for the account that owns the tracker's state
//! now. Another account's conflicts stay, untouched, until it signs in
//! again; another account's lists are dropped when the state changes
//! hands.

use domain::conflict::{ConflictBase, ConflictSide, Keep, SyncConflict};
use domain::ids::WorkId;
use domain::outbox::ProgressUpdate;
use domain::time::Timestamp;
use domain::tracker::{AccountId, ListStatus, TrackerKey};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::codec::to_u32;
use crate::error::{Error, Result};
use crate::outbox::enqueue_in;
use crate::store::Store;
use crate::tracker::owner_in;

const COLUMNS: &str = "work_id, base_progress, base_status, local_progress, local_status, \
                       local_at, remote_progress, remote_status, remote_at, progress_differs, \
                       status_differs";

/// A stored row, as read.
type Row = (
    i64,
    i64,
    String,
    i64,
    String,
    Option<i64>,
    i64,
    String,
    Option<i64>,
    bool,
    bool,
);

fn status(s: &str) -> Result<ListStatus> {
    s.parse()
        .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))
}

fn from_row(r: Row) -> Result<SyncConflict> {
    let (work, bp, bs, lp, ls, la, rp, rs, ra, progress, st) = r;
    Ok(SyncConflict {
        work: WorkId::from_raw(work),
        base: ConflictBase {
            progress: to_u32(bp, "base progress")?,
            status: status(&bs)?,
        },
        device: ConflictSide {
            progress: to_u32(lp, "local progress")?,
            status: status(&ls)?,
            changed_at: la.map(Timestamp::from_millis),
        },
        tracker: ConflictSide {
            progress: to_u32(rp, "remote progress")?,
            status: status(&rs)?,
            changed_at: ra.map(Timestamp::from_millis),
        },
        progress,
        status: st,
    })
}

/// The conflicts of `owner` on `tracker`, by work.
fn conflicts_in(
    tx: &Transaction<'_>,
    tracker: &TrackerKey,
    owner: &AccountId,
) -> Result<Vec<SyncConflict>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM sync_conflicts WHERE tracker = ?1 AND owner = ?2 ORDER BY work_id"
    ))?;
    let rows = stmt
        .query_map(params![tracker.as_str(), owner.as_str()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<Row>>>()?;
    rows.into_iter().map(from_row).collect()
}

/// The owner on record, which must be `owner`: fails closed otherwise.
fn require_owner(tx: &Transaction<'_>, tracker: &TrackerKey, owner: &AccountId) -> Result<()> {
    match owner_in(tx, tracker)? {
        Some(o) if &o.account == owner => Ok(()),
        _ => Err(Error::Invalid(
            "the sync state belongs to another account".into(),
        )),
    }
}

impl Store {
    /// The conflicts waiting for the account that owns `tracker`'s state
    /// now, by work; none before any account. Never another account's.
    ///
    /// # Errors
    ///
    /// Database errors, and a row that does not decode.
    pub fn sync_conflicts(&self, tracker: &TrackerKey) -> Result<Vec<SyncConflict>> {
        self.read(|tx| match owner_in(tx, tracker)? {
            Some(o) => conflicts_in(tx, tracker, &o.account),
            None => Ok(Vec::new()),
        })
    }

    /// Replaces `owner`'s conflicts on `tracker` with `conflicts`, as a
    /// pass found them. Refused unless `owner` owns the state now.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if another account owns the state, [`Error::NotFound`]
    /// if a work does not exist, and database errors. Nothing changes then.
    pub fn set_sync_conflicts(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        conflicts: Vec<SyncConflict>,
    ) -> Result<()> {
        let tracker = tracker.clone();
        let owner = owner.clone();
        self.write(move |tx| {
            require_owner(tx, &tracker, &owner)?;
            tx.execute(
                "DELETE FROM sync_conflicts WHERE tracker = ?1 AND owner = ?2",
                params![tracker.as_str(), owner.as_str()],
            )?;
            for c in conflicts {
                crate::tracker::require_work(tx, c.work)?;
                tx.execute(
                    &format!(
                        "INSERT INTO sync_conflicts (tracker, owner, {COLUMNS})
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
                    ),
                    params![
                        tracker.as_str(),
                        owner.as_str(),
                        c.work.raw(),
                        c.base.progress,
                        c.base.status.as_str(),
                        c.device.progress,
                        c.device.status.as_str(),
                        c.device.changed_at.map(Timestamp::as_millis),
                        c.tracker.progress,
                        c.tracker.status.as_str(),
                        c.tracker.changed_at.map(Timestamp::as_millis),
                        c.progress,
                        c.status,
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Settles the conflict of `work`, for the account that owns
    /// `tracker`'s state now, in one transaction:
    ///
    /// - The link's mirrored status and progress become the tracker's
    ///   values, so the next pass sees the tracker as unchanged.
    /// - [`Keep::Device`]: this device's values are queued through the
    ///   outbox, merged with the held rows, and the next pass sends them.
    /// - [`Keep::Tracker`]: the work's queued rows for this account are
    ///   dropped; nothing is sent.
    ///
    /// Returns whether there was such a conflict: `false` for another
    /// account's, or one already settled.
    ///
    /// # Errors
    ///
    /// Database errors only. Nothing changes then.
    pub fn resolve_sync_conflict(
        &self,
        tracker: &TrackerKey,
        work: WorkId,
        keep: Keep,
        now: Timestamp,
    ) -> Result<bool> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            let Some(owner) = owner_in(tx, &tracker)?.map(|o| o.account) else {
                return Ok(false);
            };
            let Some(c) = conflicts_in(tx, &tracker, &owner)?
                .into_iter()
                .find(|c| c.work == work)
            else {
                return Ok(false);
            };
            tx.execute(
                "DELETE FROM sync_conflicts WHERE tracker = ?1 AND owner = ?2 AND work_id = ?3",
                params![tracker.as_str(), owner.as_str(), work.raw()],
            )?;
            tx.execute(
                "UPDATE tracker_links SET status = ?3, remote_progress = ?4
                 WHERE work_id = ?1 AND tracker = ?2",
                params![
                    work.raw(),
                    tracker.as_str(),
                    c.tracker.status.as_str(),
                    c.tracker.progress
                ],
            )?;
            match keep {
                Keep::Device => {
                    let update = ProgressUpdate {
                        chapters: c.device.progress,
                        volumes: None,
                        status: c.status.then_some(c.device.status),
                    };
                    enqueue_in(tx, work, &tracker, Some(&owner), update, now)?;
                }
                Keep::Tracker => {
                    tx.execute(
                        "DELETE FROM outbox WHERE work_id = ?1 AND tracker = ?2 AND owner = ?3",
                        params![work.raw(), tracker.as_str(), owner.as_str()],
                    )?;
                }
            }
            Ok(true)
        })
    }

    /// The lists the last pass read for the account that owns `tracker`'s
    /// state now, as the app encoded them, with that account; `None`
    /// before any account or before any pass.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn remote_lists(&self, tracker: &TrackerKey) -> Result<Option<(AccountId, String)>> {
        self.read(|tx| {
            let Some(owner) = owner_in(tx, tracker)?.map(|o| o.account) else {
                return Ok(None);
            };
            let lists: Option<String> = tx
                .query_row(
                    "SELECT lists FROM remote_lists WHERE tracker = ?1 AND owner = ?2",
                    params![tracker.as_str(), owner.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(lists.map(|l| (owner, l)))
        })
    }

    /// Keeps `lists`, encoded by the app, as `owner`'s last lists on
    /// `tracker`. Refused unless `owner` owns the state now.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if another account owns the state, and database
    /// errors.
    pub fn set_remote_lists(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        lists: String,
        at: Timestamp,
    ) -> Result<()> {
        let tracker = tracker.clone();
        let owner = owner.clone();
        self.write(move |tx| {
            require_owner(tx, &tracker, &owner)?;
            tx.execute(
                "INSERT INTO remote_lists (tracker, owner, lists, saved_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (tracker, owner) DO UPDATE SET
                     lists = excluded.lists, saved_at = excluded.saved_at",
                params![tracker.as_str(), owner.as_str(), lists, at.as_millis()],
            )?;
            Ok(())
        })
    }

    /// Forgets every account's last lists on `tracker`, as when its
    /// account signs out. Returns how many there were.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn clear_remote_lists(&self, tracker: &TrackerKey) -> Result<usize> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            Ok(tx.execute(
                "DELETE FROM remote_lists WHERE tracker = ?1",
                [tracker.as_str()],
            )?)
        })
    }
}

#[cfg(test)]
mod tests {
    use domain::library::{MediaKind, ScannedLibrary, ScannedWork};
    use domain::tracker::{RemoteId, TrackerLink};

    use super::*;

    fn account(id: &str) -> AccountId {
        AccountId::new(id).unwrap()
    }

    fn setup() -> (tempfile::TempDir, Store, TrackerKey, WorkId) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
        store
            .upsert_library(
                ScannedLibrary {
                    folder: dir.path().join("lib"),
                    works: vec![ScannedWork {
                        path: "Lantern Atlas".into(),
                        title: "Lantern Atlas".into(),
                        kind: MediaKind::Manga,
                        chapters: vec![],
                    }],
                },
                Timestamp::from_millis(1),
            )
            .unwrap();
        let work = store.works(None).unwrap()[0].id;
        let key = TrackerKey::new("fake").unwrap();
        store
            .claim_tracker(&key, &account("7"), Timestamp::from_millis(2))
            .unwrap();
        store
            .set_link(TrackerLink {
                work,
                tracker: key.clone(),
                remote_id: RemoteId::new("10").unwrap(),
                status: Some(ListStatus::Current),
                score: None,
                remote_progress: Some(10),
                synced_at: Some(Timestamp::from_millis(3)),
            })
            .unwrap();
        (dir, store, key, work)
    }

    fn conflict(work: WorkId) -> SyncConflict {
        SyncConflict {
            work,
            base: ConflictBase {
                progress: 10,
                status: ListStatus::Current,
            },
            device: ConflictSide {
                progress: 12,
                status: ListStatus::Paused,
                changed_at: Some(Timestamp::from_millis(300)),
            },
            tracker: ConflictSide {
                progress: 0,
                status: ListStatus::Dropped,
                changed_at: Some(Timestamp::from_millis(200)),
            },
            progress: true,
            status: true,
        }
    }

    fn reopen(dir: &tempfile::TempDir) -> Store {
        Store::open(dir.path().join("db.sqlite3")).unwrap()
    }

    #[test]
    fn conflicts_outlive_a_restart() {
        let (dir, store, key, work) = setup();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        drop(store);
        let store = reopen(&dir);
        assert_eq!(store.sync_conflicts(&key).unwrap(), [conflict(work)]);
    }

    #[test]
    fn another_accounts_conflicts_are_never_shown_written_or_resolved() {
        let (_dir, store, key, work) = setup();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .claim_tracker(&key, &account("8"), Timestamp::from_millis(9))
            .unwrap();
        assert_eq!(store.sync_conflicts(&key).unwrap(), []);
        assert!(
            store
                .set_sync_conflicts(&key, &account("7"), vec![])
                .is_err(),
            "only the owner on record writes them"
        );
        assert!(
            !store
                .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(10))
                .unwrap()
        );
        // The first account back finds its conflict as it left it.
        store
            .claim_tracker(&key, &account("7"), Timestamp::from_millis(11))
            .unwrap();
        assert_eq!(store.sync_conflicts(&key).unwrap(), [conflict(work)]);
    }

    fn queued(store: &Store, key: &TrackerKey) -> Vec<ProgressUpdate> {
        store
            .outbox_dequeue(key, 10)
            .unwrap()
            .into_iter()
            .map(|e| e.update)
            .collect()
    }

    #[test]
    fn keeping_the_device_queues_its_values_and_takes_the_trackers_as_the_base() {
        let (_dir, store, key, work) = setup();
        store
            .outbox_enqueue(
                work,
                &key,
                ProgressUpdate {
                    chapters: 12,
                    volumes: None,
                    status: None,
                },
                Timestamp::from_millis(300),
            )
            .unwrap();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        assert!(
            store
                .resolve_sync_conflict(&key, work, Keep::Device, Timestamp::from_millis(400))
                .unwrap()
        );
        assert_eq!(store.sync_conflicts(&key).unwrap(), []);
        assert_eq!(
            queued(&store, &key),
            [ProgressUpdate {
                chapters: 12,
                volumes: None,
                status: Some(ListStatus::Paused),
            }]
        );
        let link = store.link(work, &key).unwrap().unwrap();
        assert_eq!(
            (link.status, link.remote_progress),
            (Some(ListStatus::Dropped), Some(0))
        );
        assert!(
            !store
                .resolve_sync_conflict(&key, work, Keep::Device, Timestamp::from_millis(401))
                .unwrap(),
            "settled once"
        );
    }

    #[test]
    fn keeping_the_tracker_drops_the_held_changes() {
        let (_dir, store, key, work) = setup();
        store
            .outbox_enqueue(
                work,
                &key,
                ProgressUpdate {
                    chapters: 12,
                    volumes: None,
                    status: Some(ListStatus::Paused),
                },
                Timestamp::from_millis(300),
            )
            .unwrap();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        assert!(
            store
                .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(400))
                .unwrap()
        );
        assert_eq!(queued(&store, &key), []);
        assert_eq!(store.sync_conflicts(&key).unwrap(), []);
    }

    #[test]
    fn the_last_lists_belong_to_their_account() {
        let (dir, store, key, _) = setup();
        store
            .set_remote_lists(&key, &account("7"), "{}".into(), Timestamp::from_millis(5))
            .unwrap();
        drop(store);
        let store = reopen(&dir);
        assert_eq!(
            store.remote_lists(&key).unwrap(),
            Some((account("7"), "{}".into()))
        );
        store
            .claim_tracker(&key, &account("8"), Timestamp::from_millis(9))
            .unwrap();
        assert_eq!(store.remote_lists(&key).unwrap(), None);
        assert!(
            store
                .set_remote_lists(&key, &account("7"), "{}".into(), Timestamp::from_millis(6))
                .is_err()
        );
        store
            .claim_tracker(&key, &account("7"), Timestamp::from_millis(12))
            .unwrap();
        assert_eq!(
            store.remote_lists(&key).unwrap(),
            None,
            "a change of hands dropped them"
        );
        store
            .set_remote_lists(&key, &account("7"), "{}".into(), Timestamp::from_millis(13))
            .unwrap();
        assert_eq!(store.clear_remote_lists(&key).unwrap(), 1);
        assert_eq!(store.remote_lists(&key).unwrap(), None);
    }
}
