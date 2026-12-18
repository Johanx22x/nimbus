// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Progress sync: what to push to the tracker and what to pull from it.
//!
//! [`plan`] is pure: it takes the outbox of local changes, the local state
//! and the remote list, and returns a [`Plan`]. [`push`] then sends the
//! plan's pushes through a [`Tracker`] and reports which outbox entries
//! are done. The rules:
//!
//! 1. **Local progress never goes backwards because of a remote value.**
//!    A pull only ever raises local progress.
//! 2. **Conflicts take the larger progress**, field by field, and **the
//!    status with the later timestamp** (local change time against the
//!    remote entry's `updated_at`; a tie keeps the remote status, so two
//!    devices do not undo each other).
//! 3. **Only the outbox pushes.** Local progress above the remote value
//!    is not pushed without a pending change, so an edit the user made on
//!    the tracker's site is not overwritten by stale local state.
//! 4. **A batch respects the rate limit:** at most
//!    [`Limits::max_pushes`] pushes, oldest change first; the rest are
//!    [`Plan::deferred`] to the next batch. Pulls cost no request: the
//!    whole list came in one.
//!
//! The types here are this crate's own; mapping them to the domain model
//! is the caller's job.

use std::{collections::BTreeMap, time::SystemTime};

use crate::{
    AccessToken, EntryUpdate, Error, ListEntry, ListStatus, MediaKind, Progress, RemoteId, Tracker,
};

/// A work, as both sides know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkKey {
    /// Anime or manga.
    pub kind: MediaKind,
    /// The tracker's id.
    pub id: RemoteId,
}

/// One pending local change, from the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxChange {
    /// The outbox row, reported back once the change is on the tracker.
    pub outbox_id: u64,
    /// The work.
    pub key: WorkKey,
    /// Progress after the change.
    pub progress: Progress,
    /// Status after the change, if the change set one.
    pub status: Option<ListStatus>,
    /// When the change was made.
    pub changed_at: SystemTime,
}

/// What the app holds for a work linked to the tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEntry {
    /// The work.
    pub key: WorkKey,
    /// Local progress.
    pub progress: Progress,
    /// Local status, if any.
    pub status: Option<ListStatus>,
    /// When the local status was last set.
    pub status_changed_at: Option<SystemTime>,
}

/// Bounds for one batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most pushes in one batch. Each push is one request.
    pub max_pushes: usize,
}

impl Default for Limits {
    /// Twenty pushes: two thirds of the tracker's degraded 30 requests per
    /// minute, leaving room for the list fetches and the UI's searches.
    fn default() -> Self {
        Self { max_pushes: 20 }
    }
}

/// Everything [`plan`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The kinds whose remote list is in `remote`, complete. Changes of
    /// other kinds are deferred: without the remote entry there is nothing
    /// to compare with.
    pub kinds: &'a [MediaKind],
    /// The outbox, in any order; several changes per work are fine.
    pub outbox: &'a [OutboxChange],
    /// Local state of the works linked to the tracker.
    pub local: &'a [LocalEntry],
    /// The user's remote lists of `kinds`.
    pub remote: &'a [ListEntry],
}

/// A change to send to the tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Push {
    /// The request.
    pub update: EntryUpdate,
    /// The outbox rows this push settles.
    pub outbox_ids: Vec<u64>,
    /// The oldest of those changes, which orders the batch.
    pub oldest_change: SystemTime,
}

/// A change to apply locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    /// The work.
    pub key: WorkKey,
    /// New local progress; never below the old one.
    pub progress: Progress,
    /// New local status, when the remote one wins.
    pub status: Option<ListStatus>,
    /// The remote entry's timestamp, to store as the status time.
    pub remote_updated_at: Option<SystemTime>,
}

/// What one batch does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Requests to send, oldest change first.
    pub push: Vec<Push>,
    /// Local updates.
    pub pull: Vec<Pull>,
    /// Outbox rows already satisfied by the remote state: drop them.
    pub settled: Vec<u64>,
    /// Outbox rows left for a later batch.
    pub deferred: Vec<u64>,
}

/// The outbox changes of one work, merged.
struct Pending {
    ids: Vec<u64>,
    oldest: SystemTime,
    /// Progress of the latest change: the user's latest intent.
    progress: Progress,
    latest_at: SystemTime,
    /// Status of the latest change that set one, with its time.
    status: Option<(ListStatus, SystemTime)>,
}

fn merge_outbox(outbox: &[OutboxChange]) -> BTreeMap<WorkKey, Pending> {
    let mut out: BTreeMap<WorkKey, Pending> = BTreeMap::new();
    for c in outbox {
        let p = out.entry(c.key).or_insert_with(|| Pending {
            ids: Vec::new(),
            oldest: c.changed_at,
            progress: c.progress,
            latest_at: c.changed_at,
            status: None,
        });
        p.ids.push(c.outbox_id);
        p.oldest = p.oldest.min(c.changed_at);
        if c.changed_at >= p.latest_at {
            p.latest_at = c.changed_at;
            p.progress = c.progress;
        }
        if let Some(s) = c.status
            && p.status.is_none_or(|(_, at)| c.changed_at >= at)
        {
            p.status = Some((s, c.changed_at));
        }
    }
    for p in out.values_mut() {
        p.ids.sort_unstable();
    }
    out
}

/// The local status that counts: the latest pending change's, else the
/// stored one, with its time.
fn local_status(p: Option<&Pending>, l: Option<&LocalEntry>) -> Option<(ListStatus, SystemTime)> {
    p.and_then(|p| p.status)
        .or_else(|| l.and_then(|l| l.status.zip(l.status_changed_at)))
}

/// The push for one work with pending changes; `None` when the remote
/// entry already has everything (rules 1 and 2).
fn push_for(
    key: WorkKey,
    p: &Pending,
    l: Option<&LocalEntry>,
    r: Option<&ListEntry>,
) -> Option<Push> {
    // The latest change's progress, never below what is stored locally
    // (the outbox may be behind the local state).
    let local_progress = l.map_or(p.progress, |l| l.progress.max(p.progress));
    let local_status = local_status(Some(p), l);
    let update = match r {
        None => EntryUpdate {
            kind: key.kind,
            media: key.id,
            // A new entry needs a status; a work with progress is being
            // watched or read.
            status: Some(local_status.map_or(ListStatus::Current, |(s, _)| s)),
            progress: Some(local_progress),
        },
        Some(r) => {
            let merged = local_progress.max(r.progress);
            let status = match local_status {
                Some((s, at)) if r.updated_at.is_none_or(|ru| at > ru) => s,
                _ => r.status,
            };
            if merged == r.progress && status == r.status {
                return None;
            }
            EntryUpdate {
                kind: key.kind,
                media: key.id,
                status: (status != r.status).then_some(status),
                progress: (merged != r.progress).then_some(merged),
            }
        }
    };
    Some(Push {
        update,
        outbox_ids: p.ids.clone(),
        oldest_change: p.oldest,
    })
}

/// The pull for one remote entry; `None` when local already matches.
fn pull_for(
    key: WorkKey,
    r: &ListEntry,
    l: Option<&LocalEntry>,
    p: Option<&Pending>,
) -> Option<Pull> {
    // What the app holds now: the stored entry, raised by any pending
    // change (the outbox may be ahead of the stored entry, or alone).
    let local_progress = match (l, p) {
        (Some(l), Some(p)) => Some(l.progress.max(p.progress)),
        (Some(l), None) => Some(l.progress),
        (None, Some(p)) => Some(p.progress),
        (None, None) => None,
    };
    let progress = local_progress.map_or(r.progress, |lp| lp.max(r.progress));
    // The remote status wins unless a local status is newer.
    let local_status = local_status(p, l);
    let remote_wins = match local_status {
        Some((_, at)) => r.updated_at.is_some_and(|ru| ru >= at),
        None => true,
    };
    let current = local_status
        .map(|(s, _)| s)
        .or_else(|| l.and_then(|l| l.status));
    let status = (remote_wins && current != Some(r.status)).then_some(r.status);
    (local_progress != Some(progress) || status.is_some()).then_some(Pull {
        key,
        progress,
        status,
        remote_updated_at: r.updated_at,
    })
}

/// Decides what one batch pushes and pulls. Pure: no I/O, no clock.
#[must_use]
pub fn plan(input: Input<'_>, limits: Limits) -> Plan {
    let pending = merge_outbox(input.outbox);
    let local: BTreeMap<WorkKey, &LocalEntry> = input.local.iter().map(|l| (l.key, l)).collect();
    let remote: BTreeMap<WorkKey, &ListEntry> = input
        .remote
        .iter()
        .filter(|r| input.kinds.contains(&r.media.kind))
        .map(|r| {
            (
                WorkKey {
                    kind: r.media.kind,
                    id: r.media.id,
                },
                r,
            )
        })
        .collect();

    let mut out = Plan::default();
    let mut pushes = Vec::new();

    for (key, p) in &pending {
        if !input.kinds.contains(&key.kind) {
            out.deferred.extend(&p.ids);
            continue;
        }
        match push_for(*key, p, local.get(key).copied(), remote.get(key).copied()) {
            Some(push) => pushes.push(push),
            None => out.settled.extend(&p.ids),
        }
    }
    for (key, r) in &remote {
        if let Some(pull) = pull_for(*key, r, local.get(key).copied(), pending.get(key)) {
            out.pull.push(pull);
        }
    }

    pushes.sort_by_key(|p| (p.oldest_change, p.update.kind, p.update.media));
    let keep = limits.max_pushes.min(pushes.len());
    for p in pushes.drain(keep..) {
        out.deferred.extend(p.outbox_ids);
    }
    out.push = pushes;
    out.settled.sort_unstable();
    out.deferred.sort_unstable();
    out
}

/// What [`push`] achieved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushReport {
    /// Outbox rows now on the tracker: drop them.
    pub done: Vec<u64>,
    /// The entries as the tracker now has them, to store locally.
    pub updated: Vec<ListEntry>,
    /// Outbox rows not sent, because a push failed first. Keep them.
    pub remaining: Vec<u64>,
    /// The error that stopped the batch, if any.
    pub stopped_by: Option<Error>,
}

/// Sends a plan's pushes in order. Stops at the first error, so a lost
/// session or a rate limit does not burn through the rest of the batch;
/// everything not sent is reported as remaining.
pub fn push(tracker: &dyn Tracker, token: &AccessToken, pushes: &[Push]) -> PushReport {
    let mut report = PushReport::default();
    for (i, p) in pushes.iter().enumerate() {
        match tracker.update_entry(token, &p.update) {
            Ok(entry) => {
                report.done.extend(&p.outbox_ids);
                report.updated.push(entry);
            }
            Err(e) => {
                report.stopped_by = Some(e);
                for rest in &pushes[i..] {
                    report.remaining.extend(&rest.outbox_ids);
                }
                break;
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Mutex,
        time::{Duration, UNIX_EPOCH},
    };

    use super::*;
    use crate::{LoginFlow, Media, Title, UserId, Viewer};

    fn t(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
    }
    fn key(id: u64) -> WorkKey {
        WorkKey {
            kind: MediaKind::Manga,
            id: RemoteId(id),
        }
    }
    fn prog(count: u32, volumes: u32) -> Progress {
        Progress { count, volumes }
    }
    fn change(
        outbox_id: u64,
        id: u64,
        count: u32,
        status: Option<ListStatus>,
        at: u64,
    ) -> OutboxChange {
        OutboxChange {
            outbox_id,
            key: key(id),
            progress: prog(count, 0),
            status,
            changed_at: t(at),
        }
    }
    fn local(id: u64, count: u32, status: Option<ListStatus>, at: Option<u64>) -> LocalEntry {
        LocalEntry {
            key: key(id),
            progress: prog(count, 0),
            status,
            status_changed_at: at.map(t),
        }
    }
    fn remote(id: u64, count: u32, status: ListStatus, at: u64) -> ListEntry {
        ListEntry {
            media: Media {
                id: RemoteId(id),
                kind: MediaKind::Manga,
                title: Title {
                    romaji: Some(format!("Fictional Work {id}")),
                    ..Title::default()
                },
                synonyms: vec![],
                episodes: None,
                chapters: None,
                volumes: None,
                start_year: None,
                is_adult: false,
            },
            status,
            progress: prog(count, 0),
            score: None,
            updated_at: Some(t(at)),
        }
    }
    fn run(outbox: &[OutboxChange], local: &[LocalEntry], remote: &[ListEntry]) -> Plan {
        plan(
            Input {
                kinds: &[MediaKind::Manga],
                outbox,
                local,
                remote,
            },
            Limits::default(),
        )
    }
    use ListStatus::{Completed, Current, Paused, Planning};

    #[test]
    fn a_local_change_ahead_of_remote_is_pushed() {
        let p = run(
            &[change(1, 10, 5, None, 100)],
            &[local(10, 5, Some(Current), Some(50))],
            &[remote(10, 3, Current, 60)],
        );
        assert_eq!(p.push.len(), 1);
        assert_eq!(
            p.push[0].update,
            EntryUpdate {
                kind: MediaKind::Manga,
                media: RemoteId(10),
                status: None,
                progress: Some(prog(5, 0)),
            }
        );
        assert_eq!(p.push[0].outbox_ids, vec![1]);
        assert!(p.pull.is_empty(), "{:?}", p.pull);
    }

    #[test]
    fn remote_ahead_is_pulled_and_local_never_goes_back() {
        let p = run(
            &[],
            &[local(10, 5, Some(Current), Some(50))],
            &[remote(10, 8, Current, 60)],
        );
        assert_eq!(p.pull.len(), 1);
        assert_eq!(p.pull[0].progress, prog(8, 0));
        assert_eq!(p.pull[0].status, None);

        // Remote behind local, nothing pending: no pull, and no push either
        // (rule 3).
        let p = run(
            &[],
            &[local(10, 5, Some(Current), Some(50))],
            &[remote(10, 2, Current, 60)],
        );
        assert!(p.pull.is_empty() && p.push.is_empty(), "{p:?}");
    }

    #[test]
    fn conflicts_take_max_progress_and_the_later_status() {
        // Local paused at 4 (t=100); remote went to 9 and completed at t=200.
        let p = run(
            &[change(1, 10, 4, Some(Paused), 100)],
            &[local(10, 4, Some(Paused), Some(100))],
            &[remote(10, 9, Completed, 200)],
        );
        assert!(p.push.is_empty(), "{p:?}");
        assert_eq!(p.settled, vec![1]);
        assert_eq!(p.pull[0].progress, prog(9, 0));
        assert_eq!(p.pull[0].status, Some(Completed));

        // Local is later: its status is pushed, with no progress change
        // since remote is ahead; local pulls the progress.
        let p = run(
            &[change(1, 10, 4, Some(Paused), 300)],
            &[local(10, 4, Some(Paused), Some(300))],
            &[remote(10, 9, Current, 200)],
        );
        assert_eq!(p.push[0].update.status, Some(Paused));
        assert_eq!(p.push[0].update.progress, None);
        assert_eq!(p.pull[0].progress, prog(9, 0));
        assert_eq!(
            p.pull[0].status, None,
            "the local status must not be undone"
        );
    }

    #[test]
    fn a_tie_keeps_the_remote_status() {
        let p = run(
            &[change(1, 10, 3, Some(Paused), 100)],
            &[local(10, 3, Some(Paused), Some(100))],
            &[remote(10, 3, Current, 100)],
        );
        assert_eq!(p.push, Vec::<Push>::new());
        assert_eq!(p.settled, vec![1]);
        assert_eq!(p.pull[0].status, Some(Current));
    }

    #[test]
    fn volumes_merge_field_by_field() {
        let mut c = change(1, 10, 20, None, 100);
        c.progress.volumes = 1;
        let mut r = remote(10, 12, Current, 50);
        r.progress.volumes = 3;
        let p = run(&[c], &[], &[r]);
        assert_eq!(p.push[0].update.progress, Some(prog(20, 3)));
        assert_eq!(p.pull[0].progress, prog(20, 3));
    }

    #[test]
    fn several_changes_merge_into_one_push() {
        let p = run(
            &[
                change(3, 10, 7, None, 300),
                change(1, 10, 5, Some(Current), 100),
                change(2, 10, 6, None, 200),
            ],
            &[],
            &[remote(10, 1, Planning, 50)],
        );
        assert_eq!(p.push.len(), 1);
        assert_eq!(p.push[0].outbox_ids, vec![1, 2, 3]);
        assert_eq!(p.push[0].update.progress, Some(prog(7, 0)));
        assert_eq!(p.push[0].update.status, Some(Current));
        assert_eq!(p.push[0].oldest_change, t(100));
    }

    #[test]
    fn a_work_missing_remotely_is_created() {
        let p = run(
            &[change(1, 10, 2, None, 100)],
            &[local(10, 2, None, None)],
            &[],
        );
        assert_eq!(p.push[0].update.status, Some(Current));
        assert_eq!(p.push[0].update.progress, Some(prog(2, 0)));
        let p = run(&[change(1, 10, 0, Some(Planning), 100)], &[], &[]);
        assert_eq!(p.push[0].update.status, Some(Planning));
    }

    #[test]
    fn remote_entries_unknown_locally_are_pulled() {
        let p = run(&[], &[], &[remote(10, 4, Completed, 50)]);
        assert_eq!(
            p.pull,
            vec![Pull {
                key: key(10),
                progress: prog(4, 0),
                status: Some(Completed),
                remote_updated_at: Some(t(50)),
            }]
        );
        // Already in sync: nothing at all.
        let p = run(
            &[],
            &[local(10, 4, Some(Completed), Some(50))],
            &[remote(10, 4, Completed, 50)],
        );
        assert_eq!(p, Plan::default());
    }

    #[test]
    fn a_batch_respects_the_limit_oldest_first() {
        let outbox: Vec<_> = (0..5)
            .map(|i| change(i, 100 + i, 1, None, 500 - i))
            .collect();
        let p = plan(
            Input {
                kinds: &[MediaKind::Manga],
                outbox: &outbox,
                local: &[],
                remote: &[],
            },
            Limits { max_pushes: 2 },
        );
        assert_eq!(p.push.len(), 2);
        // Outbox 4 changed at t=496 and 3 at t=497: the oldest go first.
        assert_eq!(p.push[0].outbox_ids, vec![4]);
        assert_eq!(p.push[1].outbox_ids, vec![3]);
        assert_eq!(p.deferred, vec![0, 1, 2]);
    }

    #[test]
    fn kinds_without_a_remote_list_are_deferred() {
        let mut c = change(1, 10, 2, None, 100);
        c.key.kind = MediaKind::Anime;
        let p = run(&[c], &[], &[]);
        assert_eq!(p.push, Vec::<Push>::new());
        assert_eq!(p.deferred, vec![1]);
    }

    /// A tracker that records updates and can fail on the n-th one.
    struct Recorder {
        fail_at: Option<usize>,
        calls: Mutex<Vec<EntryUpdate>>,
    }

    impl Tracker for Recorder {
        fn id(&self) -> &'static str {
            "recorder"
        }
        fn display_name(&self) -> &'static str {
            "Recorder"
        }
        fn authorize_url(&self, _: LoginFlow, _: &str) -> Option<String> {
            None
        }
        fn viewer(&self, _: &AccessToken) -> Result<Viewer, Error> {
            Ok(Viewer {
                id: UserId(1),
                name: "Fictional".into(),
            })
        }
        fn list(&self, _: &AccessToken, _: UserId, _: MediaKind) -> Result<Vec<ListEntry>, Error> {
            Ok(vec![])
        }
        fn media(
            &self,
            _: Option<&AccessToken>,
            _: MediaKind,
            _: RemoteId,
        ) -> Result<Media, Error> {
            Err(Error::NotFound)
        }
        fn search(
            &self,
            _: Option<&AccessToken>,
            _: MediaKind,
            _: &str,
        ) -> Result<Vec<Media>, Error> {
            Ok(vec![])
        }
        fn update_entry(&self, _: &AccessToken, u: &EntryUpdate) -> Result<ListEntry, Error> {
            let mut calls = self.calls.lock().unwrap();
            if self.fail_at == Some(calls.len()) {
                return Err(Error::Unauthorized);
            }
            calls.push(u.clone());
            Ok(remote(
                u.media.0,
                u.progress.map_or(0, |p| p.count),
                Current,
                999,
            ))
        }
    }

    #[test]
    fn push_stops_at_the_first_error() {
        let outbox: Vec<_> = (0..3).map(|i| change(i, 100 + i, 1, None, i)).collect();
        let p = run(&outbox, &[], &[]);
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();

        let ok = Recorder {
            fail_at: None,
            calls: Mutex::new(vec![]),
        };
        let r = push(&ok, &token, &p.push);
        assert_eq!(r.done, vec![0, 1, 2]);
        assert_eq!(r.updated.len(), 3);
        assert!(r.remaining.is_empty() && r.stopped_by.is_none());

        let failing = Recorder {
            fail_at: Some(1),
            calls: Mutex::new(vec![]),
        };
        let r = push(&failing, &token, &p.push);
        assert_eq!(r.done, vec![0]);
        assert_eq!(r.remaining, vec![1, 2]);
        assert_eq!(r.stopped_by, Some(Error::Unauthorized));
        assert_eq!(failing.calls.lock().unwrap().len(), 1);
    }
}
