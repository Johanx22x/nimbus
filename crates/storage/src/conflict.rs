// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sync conflicts waiting for the user, and the last lists a pass read
//! (ADR 0016).
//!
//! Both belong to one account (ADR 0007): they are only ever read,
//! replaced or resolved for the account that owns the tracker's state
//! now. Another account's conflicts stay, untouched, until it signs in
//! again; another account's lists are dropped when the state changes
//! hands.

use std::collections::BTreeMap;

use domain::conflict::{ConflictBase, ConflictSide, Keep, SyncConflict};
use domain::ids::WorkId;
use domain::outbox::ProgressUpdate;
use domain::time::Timestamp;
use domain::tracker::{AccountId, ListStatus, RemoteId, TrackerKey};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::codec::to_u32;
use crate::error::{Error, Result};
use crate::outbox::enqueue_in;
use crate::store::Store;
use crate::tracker::owner_in;

const COLUMNS: &str = "work_id, base_progress, base_status, local_progress, local_status, \
                       local_at, remote_progress, remote_status, remote_at, progress_differs, \
                       status_differs, base_device, removed";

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
    Option<i64>,
    bool,
);

fn status(s: &str) -> Result<ListStatus> {
    s.parse()
        .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))
}

fn from_row(r: Row) -> Result<SyncConflict> {
    let (work, bp, bs, lp, ls, la, rp, rs, ra, progress, st, bd, removed) = r;
    Ok(SyncConflict {
        work: WorkId::from_raw(work),
        base: ConflictBase {
            progress: to_u32(bp, "base progress")?,
            status: status(&bs)?,
            device: bd.map(|d| to_u32(d, "base device progress")).transpose()?,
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
        removed,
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
                r.get(11)?,
                r.get(12)?,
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
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"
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
                        c.base.device,
                        c.removed,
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
    ///   [`Keep::Tracker`] takes this device's progress as its side of
    ///   the base, [`Keep::Device`] the tracker's.
    /// - A work the tracker removed ([`SyncConflict::removed`]) is
    ///   unlinked for [`Keep::Tracker`], and for [`Keep::Device`] loses
    ///   its base and gets its values queued with the status, so the next
    ///   pass adds it back.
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
        self.resolve_in(tracker, work, None, keep, now)
    }

    /// As [`Store::resolve_sync_conflict`], only if the stored conflict
    /// is still `shown`, as the user saw it: one that changed since it
    /// was drawn is left for the user to see again. Returns whether it
    /// was settled.
    ///
    /// # Errors
    ///
    /// Database errors only. Nothing changes then.
    pub fn resolve_sync_conflict_as_shown(
        &self,
        tracker: &TrackerKey,
        shown: SyncConflict,
        keep: Keep,
        now: Timestamp,
    ) -> Result<bool> {
        self.resolve_in(tracker, shown.work, Some(shown), keep, now)
    }

    fn resolve_in(
        &self,
        tracker: &TrackerKey,
        work: WorkId,
        shown: Option<SyncConflict>,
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
            if shown.is_some_and(|s| s != c) {
                return Ok(false);
            }
            tx.execute(
                "DELETE FROM sync_conflicts WHERE tracker = ?1 AND owner = ?2 AND work_id = ?3",
                params![tracker.as_str(), owner.as_str(), work.raw()],
            )?;
            let drop_held = |tx: &Transaction<'_>| {
                tx.execute(
                    "DELETE FROM outbox WHERE work_id = ?1 AND tracker = ?2 AND owner = ?3",
                    params![work.raw(), tracker.as_str(), owner.as_str()],
                )
            };
            match (keep, c.removed) {
                (Keep::Tracker, true) => {
                    drop_held(tx)?;
                    tx.execute(
                        "DELETE FROM tracker_links WHERE work_id = ?1 AND tracker = ?2",
                        params![work.raw(), tracker.as_str()],
                    )?;
                }
                (Keep::Device, true) => {
                    // No base: the next pass adds the entry back.
                    tx.execute(
                        "UPDATE tracker_links SET status = NULL, remote_progress = NULL,
                             synced_at = NULL, device_progress = NULL, rewatch_from = NULL
                         WHERE work_id = ?1 AND tracker = ?2",
                        params![work.raw(), tracker.as_str()],
                    )?;
                    let update = ProgressUpdate {
                        chapters: c.device.progress,
                        volumes: None,
                        status: Some(c.device.status),
                    };
                    enqueue_in(tx, work, &tracker, Some(&owner), update, now)?;
                }
                (keep, false) => {
                    // The tracker's values become the base. This device's
                    // side of it is its own progress when the user kept
                    // the tracker, so only reading further counts as a
                    // change; when the user kept this device, the
                    // tracker's, so the device's values count as changed
                    // and are sent.
                    let device = match keep {
                        Keep::Tracker => c.device.progress,
                        Keep::Device => c.tracker.progress,
                    };
                    // Kept a tracker value below this device's: a rewatch
                    // or reread, followed from here on without asking.
                    let rewatch = (keep == Keep::Tracker && c.tracker.progress < c.device.progress)
                        .then_some(c.device.progress);
                    tx.execute(
                        "UPDATE tracker_links SET status = ?3, remote_progress = ?4,
                             device_progress = ?5, rewatch_from = ?6
                         WHERE work_id = ?1 AND tracker = ?2",
                        params![
                            work.raw(),
                            tracker.as_str(),
                            c.tracker.status.as_str(),
                            c.tracker.progress,
                            device,
                            rewatch,
                        ],
                    )?;
                    if keep == Keep::Device {
                        let update = ProgressUpdate {
                            chapters: c.device.progress,
                            volumes: None,
                            status: c.status.then_some(c.device.status),
                        };
                        enqueue_in(tx, work, &tracker, Some(&owner), update, now)?;
                    } else {
                        drop_held(tx)?;
                    }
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

    /// This device's side of the base of every work linked to `tracker`:
    /// its own progress when the work last synced.
    ///
    /// # Errors
    ///
    /// Database errors, and a stored value out of range.
    pub fn device_bases(&self, tracker: &TrackerKey) -> Result<BTreeMap<WorkId, u32>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT work_id, device_progress FROM tracker_links
                 WHERE tracker = ?1 AND device_progress IS NOT NULL",
            )?;
            let rows = stmt
                .query_map([tracker.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
            rows.into_iter()
                .map(|(w, d)| Ok((WorkId::from_raw(w), to_u32(d, "device progress")?)))
                .collect()
        })
    }

    /// The works linked to `tracker` whose reset the user kept, with this
    /// device's highest progress then ([`Store::resolve_sync_conflict`]).
    ///
    /// # Errors
    ///
    /// Database errors, and a stored value out of range.
    pub fn rewatches(&self, tracker: &TrackerKey) -> Result<BTreeMap<WorkId, u32>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT work_id, rewatch_from FROM tracker_links
                 WHERE tracker = ?1 AND rewatch_from IS NOT NULL",
            )?;
            let rows = stmt
                .query_map([tracker.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
            rows.into_iter()
                .map(|(w, d)| Ok((WorkId::from_raw(w), to_u32(d, "rewatch")?)))
                .collect()
        })
    }

    /// Ends the rewatch of `works`: the tracker caught up.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn end_rewatches(&self, tracker: &TrackerKey, works: Vec<WorkId>) -> Result<()> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            for work in works {
                tx.execute(
                    "UPDATE tracker_links SET rewatch_from = NULL
                     WHERE work_id = ?1 AND tracker = ?2",
                    params![work.raw(), tracker.as_str()],
                )?;
            }
            Ok(())
        })
    }

    /// Sets this device's side of the base of linked works, as a pass
    /// settled them: `(work, entry, progress)`. Works not linked to that
    /// entry on `tracker` (any more) are skipped.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn set_device_bases(
        &self,
        tracker: &TrackerKey,
        bases: Vec<(WorkId, RemoteId, u32)>,
    ) -> Result<()> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            for (work, remote, device) in bases {
                tx.execute(
                    "UPDATE tracker_links SET device_progress = ?3
                     WHERE work_id = ?1 AND tracker = ?2 AND remote_id = ?4",
                    params![work.raw(), tracker.as_str(), device, remote.as_str()],
                )?;
            }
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
                device: Some(10),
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
            removed: false,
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

    fn link_of(store: &Store, key: &TrackerKey, work: WorkId) -> Option<TrackerLink> {
        store.link(work, key).unwrap()
    }

    #[test]
    fn the_devices_base_follows_the_answer() {
        let (_dir, store, key, work) = setup();
        store
            .set_device_bases(&key, vec![(work, RemoteId::new("10").unwrap(), 10)])
            .unwrap();
        assert_eq!(store.device_bases(&key).unwrap().get(&work), Some(&10));
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(400))
            .unwrap();
        // Kept the tracker: only reading past 12 here is a change.
        assert_eq!(store.device_bases(&key).unwrap().get(&work), Some(&12));
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .resolve_sync_conflict(&key, work, Keep::Device, Timestamp::from_millis(500))
            .unwrap();
        // Kept this device: its 12 counts as changed against the 0 taken.
        assert_eq!(store.device_bases(&key).unwrap().get(&work), Some(&0));
        assert_eq!(store.clear_link_state(&key).unwrap(), 1);
        assert_eq!(store.device_bases(&key).unwrap().get(&work), None);
    }

    fn removed(work: WorkId) -> SyncConflict {
        let mut c = conflict(work);
        c.removed = true;
        c.progress = false;
        c.status = false;
        c.tracker = ConflictSide {
            progress: 0,
            status: c.base.status,
            changed_at: None,
        };
        c
    }

    #[test]
    fn a_removal_kept_unlinks_the_work_and_drops_its_changes() {
        let (dir, store, key, work) = setup();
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
            .set_sync_conflicts(&key, &account("7"), vec![removed(work)])
            .unwrap();
        drop(store);
        let store = reopen(&dir);
        assert_eq!(store.sync_conflicts(&key).unwrap(), [removed(work)]);
        assert!(
            store
                .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(400))
                .unwrap()
        );
        assert_eq!(link_of(&store, &key, work), None);
        assert_eq!(queued(&store, &key), []);
    }

    #[test]
    fn a_removal_overruled_queues_the_devices_values_without_a_base() {
        let (_dir, store, key, work) = setup();
        store
            .set_device_bases(&key, vec![(work, RemoteId::new("10").unwrap(), 10)])
            .unwrap();
        store
            .set_sync_conflicts(&key, &account("7"), vec![removed(work)])
            .unwrap();
        assert!(
            store
                .resolve_sync_conflict(&key, work, Keep::Device, Timestamp::from_millis(400))
                .unwrap()
        );
        let link = link_of(&store, &key, work).unwrap();
        assert_eq!((link.status, link.remote_progress), (None, None));
        assert_eq!(store.device_bases(&key).unwrap().get(&work), None);
        assert_eq!(
            queued(&store, &key),
            [ProgressUpdate {
                chapters: 12,
                volumes: None,
                status: Some(ListStatus::Paused),
            }]
        );
    }

    #[test]
    fn keeping_the_tracker_never_drops_another_accounts_changes() {
        let (_dir, store, key, work) = setup();
        let row = |chapters| ProgressUpdate {
            chapters,
            volumes: None,
            status: None,
        };
        // Account 8 queued a change while it owned the state.
        store
            .claim_tracker(&key, &account("8"), Timestamp::from_millis(4))
            .unwrap();
        store
            .outbox_enqueue_for(
                work,
                &key,
                Some(&account("8")),
                row(20),
                Timestamp::from_millis(5),
            )
            .unwrap();
        store
            .claim_tracker(&key, &account("7"), Timestamp::from_millis(6))
            .unwrap();
        store
            .outbox_enqueue_for(
                work,
                &key,
                Some(&account("7")),
                row(12),
                Timestamp::from_millis(7),
            )
            .unwrap();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        assert!(
            store
                .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(8))
                .unwrap()
        );
        assert_eq!(queued(&store, &key), [], "account 7's row is gone");
        store
            .claim_tracker(&key, &account("8"), Timestamp::from_millis(9))
            .unwrap();
        assert_eq!(queued(&store, &key), [row(20)], "account 8's row stays");
    }

    #[test]
    fn the_last_lists_are_read_for_the_owner_only_whatever_is_stored() {
        let (_dir, store, key, _) = setup();
        store
            .set_remote_lists(
                &key,
                &account("7"),
                "seven".into(),
                Timestamp::from_millis(5),
            )
            .unwrap();
        // Another account's row left behind, as if the delete on a change
        // of hands had never run.
        let k = key.clone();
        store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO remote_lists (tracker, owner, lists, saved_at)
                     VALUES (?1, '8', 'eight', 6)",
                    [k.as_str()],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            store.remote_lists(&key).unwrap(),
            Some((account("7"), "seven".into()))
        );
        let k = key.clone();
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE tracker_state SET owner = '8' WHERE tracker = ?1",
                    [k.as_str()],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            store.remote_lists(&key).unwrap(),
            Some((account("8"), "eight".into()))
        );
    }

    #[test]
    fn signing_out_leaves_no_lists_stored() {
        let (_dir, store, key, _) = setup();
        store
            .set_remote_lists(
                &key,
                &account("7"),
                "seven".into(),
                Timestamp::from_millis(5),
            )
            .unwrap();
        store.clear_remote_lists(&key).unwrap();
        let k = key.clone();
        let rows: i64 = store
            .read(move |tx| {
                Ok(tx.query_row(
                    "SELECT count(*) FROM remote_lists WHERE tracker = ?1",
                    [k.as_str()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn a_conflict_changed_since_it_was_shown_is_not_settled() {
        let (_dir, store, key, work) = setup();
        let shown = conflict(work);
        let mut stored = shown;
        stored.tracker.progress = 2;
        store
            .set_sync_conflicts(&key, &account("7"), vec![stored])
            .unwrap();
        assert!(
            !store
                .resolve_sync_conflict_as_shown(
                    &key,
                    shown,
                    Keep::Device,
                    Timestamp::from_millis(9)
                )
                .unwrap()
        );
        assert_eq!(store.sync_conflicts(&key).unwrap(), [stored]);
        assert_eq!(queued(&store, &key), []);
        assert!(
            store
                .resolve_sync_conflict_as_shown(
                    &key,
                    stored,
                    Keep::Device,
                    Timestamp::from_millis(9)
                )
                .unwrap()
        );
    }

    /// A rewatch and a held conflict are about the entry the link points
    /// at: relinking the same entry keeps them, moving the link to
    /// another entry or the user unlinking it drops them.
    #[test]
    fn a_moved_link_drops_the_old_entrys_rewatch_and_conflict() {
        let (_dir, store, key, work) = setup();
        let link = |remote: &str| TrackerLink {
            work,
            tracker: key.clone(),
            remote_id: RemoteId::new(remote).unwrap(),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        };
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(9))
            .unwrap();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store.set_link(link("10")).unwrap();
        assert_eq!(store.rewatches(&key).unwrap().get(&work), Some(&12));
        assert_eq!(store.sync_conflicts(&key).unwrap().len(), 1);
        store.set_link(link("20")).unwrap();
        assert_eq!(store.rewatches(&key).unwrap().get(&work), None);
        assert_eq!(store.sync_conflicts(&key).unwrap(), []);

        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        assert!(store.unlink_by_user(work, &key).unwrap());
        assert_eq!(store.sync_conflicts(&key).unwrap(), []);
    }

    /// A conflict held for another account was found against that
    /// account's link, which a switch reset: the account signed in now
    /// moving or unlinking its own link does not touch it.
    #[test]
    fn moving_a_link_keeps_another_accounts_conflict() {
        let (_dir, store, key, work) = setup();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .claim_tracker(&key, &account("8"), Timestamp::from_millis(9))
            .unwrap();
        for remote in ["10", "20"] {
            store
                .set_link(TrackerLink {
                    work,
                    tracker: key.clone(),
                    remote_id: RemoteId::new(remote).unwrap(),
                    status: None,
                    score: None,
                    remote_progress: None,
                    synced_at: None,
                })
                .unwrap();
        }
        assert!(store.unlink_by_user(work, &key).unwrap());
        store
            .claim_tracker(&key, &account("7"), Timestamp::from_millis(11))
            .unwrap();
        assert_eq!(store.sync_conflicts(&key).unwrap(), [conflict(work)]);
    }

    #[test]
    fn keeping_a_lower_tracker_value_starts_a_rewatch() {
        let (_dir, store, key, work) = setup();
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(9))
            .unwrap();
        assert_eq!(store.rewatches(&key).unwrap().get(&work), Some(&12));
        store.end_rewatches(&key, vec![work]).unwrap();
        assert_eq!(store.rewatches(&key).unwrap().get(&work), None);
        // Keeping this device starts none.
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .resolve_sync_conflict(&key, work, Keep::Device, Timestamp::from_millis(10))
            .unwrap();
        assert_eq!(store.rewatches(&key).unwrap().get(&work), None);
        // Signing out forgets it with the rest of the link's state.
        store
            .set_sync_conflicts(&key, &account("7"), vec![conflict(work)])
            .unwrap();
        store
            .resolve_sync_conflict(&key, work, Keep::Tracker, Timestamp::from_millis(11))
            .unwrap();
        store.clear_link_state(&key).unwrap();
        assert_eq!(store.rewatches(&key).unwrap().get(&work), None);
    }
}
