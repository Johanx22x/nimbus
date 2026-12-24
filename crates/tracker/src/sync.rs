// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Progress sync: what to push to the tracker and what to pull from it.
//!
//! [`plan`] is pure: it takes the outbox of local changes, the local state
//! and the remote list, and returns a [`Plan`]. [`push`] then sends the
//! plan's pushes through a [`Tracker`] and reports which outbox entries
//! are done. The rules:
//!
//! 1. **Each field is compared with what the last sync saw** (the
//!    [`Base`]). A field only one side changed takes that side's value;
//!    when both changed it, [`rules`] decide: two progress increases take
//!    the higher, a status that only follows the progress settles by
//!    itself, and anything else **asks the user** ([`Plan::conflicts`]).
//!    Until the user answers, nothing of that work is sent: its outbox
//!    rows are held, not dropped, and the rest of the batch goes on.
//! 2. **Without a base** (a work linked just now, or the state of an
//!    account that signed out) there is no telling who changed what:
//!    progress takes the larger value, field by field, and the status
//!    the later timestamp (local change time against the remote entry's
//!    `updated_at`; a tie keeps the remote status, so two devices do not
//!    undo each other).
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

pub mod rules;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::SystemTime,
};

use crate::{
    AccessToken, EntryUpdate, Error, ListEntry, ListStatus, MediaKind, Progress, RemoteId, Tracker,
    UserId,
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
    /// An add to the user's lists: it creates the entry with `status`
    /// when the tracker has none, and never changes one it has.
    pub adds: bool,
}

/// What the last sync saw on the tracker for a work: the value both
/// sides changed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    /// Episodes or chapters, on the tracker.
    pub count: u32,
    /// The list status.
    pub status: ListStatus,
    /// This device's own progress at the last sync, if known: the device
    /// changed only when it read further than this.
    pub device: Option<u32>,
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
    /// What the last sync saw on the tracker, if it is known.
    pub base: Option<Base>,
    /// A question about this work waits for the user, found against
    /// `base`: nothing of it is sent, and it goes only once both sides
    /// agree.
    pub held: bool,
    /// The user kept a tracker value below this device's (a rewatch or
    /// reread): progress follows the changes queued here, each the
    /// chapter or episode just read, and never asks.
    pub rewatch: bool,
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

/// The local side a push was decided from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalSide {
    /// Local progress: the latest change's, never below the stored one.
    pub progress: Progress,
    /// Local status with the time it was set, if any. An add's status is
    /// never here: see [`LocalSide::add_status`].
    pub status: Option<(ListStatus, SystemTime)>,
    /// The status of the latest add ([`OutboxChange::adds`]), with its
    /// time. It is used only to create an entry the tracker does not
    /// have: when the list or the fresh read holds one, it is ignored.
    pub add_status: Option<(ListStatus, SystemTime)>,
    /// The status the pending changes set, if any.
    pub pending_status: Option<ListStatus>,
    /// When the latest pending change was made.
    pub changed_at: SystemTime,
    /// What the last sync saw on the tracker, if it is known.
    pub base: Option<Base>,
    /// See [`LocalEntry::rewatch`].
    pub rewatch: bool,
    /// The work is linked here ([`LocalEntry`]), not only known on the
    /// tracker.
    pub linked: bool,
}

/// One side of a [`Conflict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Side {
    /// Episodes or chapters.
    pub count: u32,
    /// The list status.
    pub status: ListStatus,
    /// When this side last changed, if known.
    pub changed_at: Option<SystemTime>,
}

/// A work both sides changed in ways only the user can settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The work.
    pub key: WorkKey,
    /// Its outbox rows: held, neither sent nor dropped, until the user
    /// answers.
    pub outbox_ids: Vec<u64>,
    /// What the last sync saw.
    pub base: Base,
    /// This device's values.
    pub local: Side,
    /// The tracker's values.
    pub remote: Side,
    /// Whether the progress needs the user.
    pub progress: bool,
    /// Whether the status needs the user.
    pub status: bool,
    /// The tracker no longer has the entry, while this device changed
    /// it: keep it removed, or add it back with this device's values.
    pub removed: bool,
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
    /// What the update was decided from, so [`push`] can decide again.
    pub local: LocalSide,
    /// The work was not in the remote list given to [`plan`]. [`push`]
    /// reads the entry first and creates it only if it is really missing,
    /// so an incomplete list can never overwrite an entry.
    pub creates: bool,
    /// Every change it settles is an add ([`OutboxChange::adds`]): when
    /// the fresh read finds an entry, nothing is sent and the entry is
    /// taken as it is.
    pub adds: bool,
}

/// A change to apply locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    /// The work.
    pub key: WorkKey,
    /// New local progress; never below the stored one.
    pub progress: Progress,
    /// New local status, when the remote one wins.
    pub status: Option<ListStatus>,
    /// The remote entry's timestamp, to store as the status time. Set only
    /// together with `status`.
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
    /// Works only the user can settle, by work. Their rows are in none
    /// of the lists above.
    pub conflicts: Vec<Conflict>,
}

/// The outbox changes of one work, merged.
struct Pending {
    ids: Vec<u64>,
    oldest: SystemTime,
    /// When the latest change was made.
    latest: SystemTime,
    /// Progress of the latest change: the user's latest intent.
    progress: Progress,
    /// Status of the latest change that set one, with its time; adds
    /// left out.
    status: Option<(ListStatus, SystemTime)>,
    /// Status of the latest add, with its time.
    add_status: Option<(ListStatus, SystemTime)>,
    /// Every change is an add.
    adds: bool,
}

fn merge_outbox(outbox: &[OutboxChange]) -> BTreeMap<WorkKey, Pending> {
    // In change order, ties broken by outbox id, so the result does not
    // depend on the order of the input.
    let mut changes: Vec<&OutboxChange> = outbox.iter().collect();
    changes.sort_by_key(|c| (c.changed_at, c.outbox_id));
    let mut out: BTreeMap<WorkKey, Pending> = BTreeMap::new();
    for c in changes {
        let p = out.entry(c.key).or_insert_with(|| Pending {
            ids: Vec::new(),
            oldest: c.changed_at,
            latest: c.changed_at,
            progress: c.progress,
            status: None,
            add_status: None,
            adds: true,
        });
        p.ids.push(c.outbox_id);
        p.latest = c.changed_at;
        p.adds &= c.adds;
        // Later in the sorted order means later or equal in time.
        p.progress = c.progress;
        if let Some(s) = c.status {
            if c.adds {
                p.add_status = Some((s, c.changed_at));
            } else {
                p.status = Some((s, c.changed_at));
            }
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

/// What one work needs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Decision {
    /// The remote entry already has everything.
    Nothing,
    /// Send this.
    Update(EntryUpdate),
    /// Only the user can settle it: which fields ask.
    Ask { progress: bool, status: bool },
}

/// The episodes or chapters of the work behind `r`, if known.
fn total(r: &ListEntry) -> Option<u32> {
    match r.media.kind {
        MediaKind::Anime => r.media.episodes,
        MediaKind::Manga => r.media.chapters,
    }
}

/// The update one work needs, given the local side and the remote entry.
fn decide(key: WorkKey, local: &LocalSide, r: Option<&ListEntry>) -> Decision {
    let Some(r) = r else {
        return Decision::Update(EntryUpdate {
            entry: None,
            kind: key.kind,
            media: key.id,
            // A new entry needs a status: the one set, else the add's;
            // a work with progress is being watched or read.
            status: Some(
                local
                    .status
                    .or(local.add_status)
                    .map_or(ListStatus::Current, |(s, _)| s),
            ),
            progress: Some(local.progress),
        });
    };
    let (progress, status) = if let Some(base) = local.base {
        let count = if local.rewatch {
            rules::Outcome::Settled(local.progress.count.max(r.progress.count))
        } else {
            rules::device_progress(
                rules::ProgressBase {
                    tracker: base.count,
                    device: base.device,
                },
                local.progress.count,
                true,
                r.progress.count,
            )
        };
        let around = rules::Around {
            base: base.count,
            local: local.progress.count,
            remote: r.progress.count,
            merged: count.settled(),
            total: total(r),
        };
        let mine = local.pending_status.unwrap_or(base.status);
        let status = rules::status(base.status, mine, r.status, around);
        let (Some(count), Some(status)) = (count.settled(), status.settled()) else {
            return Decision::Ask {
                progress: count.settled().is_none(),
                status: status.settled().is_none(),
            };
        };
        // Volumes have no base: the larger, unless the tracker's
        // lower count won.
        let volumes = if count < local.progress.count {
            r.progress.volumes
        } else {
            local.progress.volumes.max(r.progress.volumes)
        };
        (Progress { count, volumes }, status)
    } else {
        // Nobody can tell who changed what. A higher count here over a
        // tracker that has some progress may undo a reset there: the user
        // decides. Over none, it is a catch-up.
        if local.linked
            && !local.rewatch
            && local.progress.count > r.progress.count
            && r.progress.count > 0
        {
            return Decision::Ask {
                progress: true,
                status: false,
            };
        }
        let status = match local.status {
            Some((s, at)) if r.updated_at.is_none_or(|ru| at > ru) => s,
            _ => r.status,
        };
        (local.progress.max(r.progress), status)
    };
    if progress == r.progress && status == r.status {
        return Decision::Nothing;
    }
    Decision::Update(EntryUpdate {
        entry: r.entry_id,
        kind: key.kind,
        media: key.id,
        status: (status != r.status).then_some(status),
        progress: (progress != r.progress).then_some(progress),
    })
}

/// The conflict `local` and `r` came to.
fn conflict(
    key: WorkKey,
    outbox_ids: &[u64],
    local: &LocalSide,
    r: &ListEntry,
    (progress, status): (bool, bool),
) -> Conflict {
    // Without a base, the tracker's values stand for it.
    let base = local.base.unwrap_or(Base {
        count: r.progress.count,
        status: r.status,
        device: None,
    });
    Conflict {
        key,
        outbox_ids: outbox_ids.to_vec(),
        base,
        local: Side {
            count: local.progress.count,
            status: local.pending_status.unwrap_or(base.status),
            changed_at: Some(local.changed_at),
        },
        remote: Side {
            count: r.progress.count,
            status: r.status,
            changed_at: r.updated_at,
        },
        progress,
        status,
        removed: false,
    }
}

/// Whether this device changed the work since the last sync: read
/// further, or set another status.
fn device_changed(local: &LocalSide, base: Base) -> bool {
    local.progress.count > base.device.unwrap_or(base.count)
        || local.pending_status.is_some_and(|s| s != base.status)
}

/// The conflict of a work the tracker removed while this device changed
/// it.
fn removed(key: WorkKey, outbox_ids: &[u64], local: &LocalSide) -> Option<Conflict> {
    let base = local.base.filter(|b| device_changed(local, *b))?;
    Some(Conflict {
        key,
        outbox_ids: outbox_ids.to_vec(),
        base,
        local: Side {
            count: local.progress.count,
            status: local.pending_status.unwrap_or(base.status),
            changed_at: Some(local.changed_at),
        },
        remote: Side {
            count: 0,
            status: base.status,
            changed_at: None,
        },
        progress: false,
        status: false,
        removed: true,
    })
}

/// The conflict a work with no change queued here comes to, if any: the
/// tracker went down below what this device has read; or, with nothing
/// known of this device's side (a work linked just now, reading while
/// signed out, a database from before the device's base), this device
/// is above the tracker, which may be either side moving. That is asked
/// once: the answer settles it. A tracker with no progress on a planned
/// work is no question.
fn unasked(key: WorkKey, l: &LocalEntry, r: &ListEntry) -> Option<Conflict> {
    if l.rewatch {
        return None;
    }
    let base = l.base.unwrap_or(Base {
        count: r.progress.count,
        status: r.status,
        device: None,
    });
    let untouched = r.progress.count == 0 && r.status == ListStatus::Planning;
    let unknown = base.device.is_none() && l.progress.count > r.progress.count && !untouched;
    let progress = rules::device_progress(
        rules::ProgressBase {
            tracker: base.count,
            device: base.device,
        },
        l.progress.count,
        false,
        r.progress.count,
    );
    (unknown || progress == rules::Outcome::Ask).then(|| Conflict {
        key,
        outbox_ids: Vec::new(),
        base,
        local: Side {
            count: l.progress.count,
            status: r.status,
            changed_at: None,
        },
        remote: Side {
            count: r.progress.count,
            status: r.status,
            changed_at: r.updated_at,
        },
        progress: true,
        status: false,
        removed: false,
    })
}

/// A held question (`l.held`) as it stands now: gone once both sides
/// agree, else asked with the values each side has now. Never settled by
/// a rule that would write.
fn still_held(
    key: WorkKey,
    p: Option<&Pending>,
    l: &LocalEntry,
    r: Option<&ListEntry>,
) -> Option<Conflict> {
    let base = l.base.or_else(|| {
        r.map(|r| Base {
            count: r.progress.count,
            status: r.status,
            device: None,
        })
    })?;
    let count = p.map_or(l.progress.count, |p| {
        if l.rewatch {
            p.progress.count
        } else {
            l.progress.count.max(p.progress.count)
        }
    });
    // A status this device did not choose follows the tracker: it is not
    // part of the question.
    let status = p
        .and_then(|p| p.status)
        .map_or_else(|| r.map_or(base.status, |r| r.status), |(s, _)| s);
    let local = Side {
        count,
        status,
        changed_at: p.map(|p| p.latest),
    };
    let Some(r) = r else {
        return Some(Conflict {
            key,
            outbox_ids: p.map_or_else(Vec::new, |p| p.ids.clone()),
            base,
            local,
            remote: Side {
                count: 0,
                status: base.status,
                changed_at: None,
            },
            progress: false,
            status: false,
            removed: true,
        });
    };
    let (progress, status) = (count != r.progress.count, status != r.status);
    (progress || status).then(|| Conflict {
        key,
        outbox_ids: p.map_or_else(Vec::new, |p| p.ids.clone()),
        base,
        local,
        remote: Side {
            count: r.progress.count,
            status: r.status,
            changed_at: r.updated_at,
        },
        progress,
        status,
        removed: false,
    })
}

/// What one work with pending changes comes to.
enum Planned {
    Push(Push),
    Settled,
    Ask(Conflict),
}

/// The push for one work with pending changes.
fn push_for(key: WorkKey, p: &Pending, l: Option<&LocalEntry>, r: Option<&ListEntry>) -> Planned {
    // An add is done once the work is in the list, whatever its entry
    // says.
    if p.adds && r.is_some() {
        return Planned::Settled;
    }
    // The latest change's progress, never below what is stored locally
    // (the outbox may be behind the local state).
    let rewatch = l.is_some_and(|l| l.rewatch);
    let local = LocalSide {
        // In a rewatch, the chapter just read, not the old highest.
        progress: match l {
            Some(l) if !rewatch => l.progress.max(p.progress),
            _ => p.progress,
        },
        status: local_status(Some(p), l),
        add_status: p.add_status,
        pending_status: p.status.map(|(s, _)| s),
        changed_at: p.latest,
        base: l.and_then(|l| l.base),
        rewatch,
        linked: l.is_some(),
    };
    if r.is_none() && !p.adds && local.base.is_some() {
        // Removed on the tracker since the last sync: asked about only
        // if this device changed it too; else the removal stands.
        return removed(key, &p.ids, &local).map_or(Planned::Settled, Planned::Ask);
    }
    match decide(key, &local, r) {
        Decision::Nothing => Planned::Settled,
        Decision::Update(update) => Planned::Push(Push {
            update,
            outbox_ids: p.ids.clone(),
            oldest_change: p.oldest,
            local,
            creates: r.is_none(),
            adds: p.adds,
        }),
        Decision::Ask { progress, status } => r
            .map(|r| conflict(key, &p.ids, &local, r, (progress, status)))
            .map_or(Planned::Settled, Planned::Ask),
    }
}

/// Whether changes are only updates of an entry known by its tracker
/// id: no local work is linked to it and none of them adds it. Such an
/// entry is updated while it is on a list, never created: off the
/// lists, it was taken off them (ADR 0020).
fn is_update_only(local: &LocalSide) -> bool {
    !local.linked && local.add_status.is_none()
}

/// The pull for one remote entry; `None` when the stored entry already
/// matches.
fn pull_for(
    key: WorkKey,
    r: &ListEntry,
    l: Option<&LocalEntry>,
    p: Option<&Pending>,
) -> Option<Pull> {
    // Compared with the stored entry, so the caller raises it even when a
    // pending change already reached the same value remotely.
    let stored = l.map(|l| l.progress);
    let mut progress = r.progress;
    for lp in [stored, p.map(|p| p.progress)].into_iter().flatten() {
        progress = progress.max(lp);
    }
    // The remote status wins unless a local status is newer.
    let remote_wins = match local_status(p, l) {
        Some((_, at)) => r.updated_at.is_some_and(|ru| ru >= at),
        None => true,
    };
    let status = (remote_wins && l.and_then(|l| l.status) != Some(r.status)).then_some(r.status);
    (stored != Some(progress) || status.is_some()).then_some(Pull {
        key,
        progress,
        status,
        remote_updated_at: status.and(r.updated_at),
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

    // Questions waiting for the user first: they stay until both sides
    // agree, and nothing else is decided for them.
    let mut held = BTreeSet::new();
    for l in input.local.iter().filter(|l| l.held) {
        if !input.kinds.contains(&l.key.kind) {
            continue;
        }
        held.insert(l.key);
        let p = pending.get(&l.key);
        match still_held(l.key, p, l, remote.get(&l.key).copied()) {
            Some(c) => out.conflicts.push(c),
            None => out
                .settled
                .extend(p.map_or_else(Vec::new, |p| p.ids.clone())),
        }
    }

    for (key, p) in &pending {
        if held.contains(key) {
            continue;
        }
        if !input.kinds.contains(&key.kind) {
            out.deferred.extend(&p.ids);
            continue;
        }
        match push_for(*key, p, local.get(key).copied(), remote.get(key).copied()) {
            Planned::Push(push) => pushes.push(push),
            Planned::Settled => out.settled.extend(&p.ids),
            Planned::Ask(c) => out.conflicts.push(c),
        }
    }
    for (key, r) in &remote {
        if held.contains(key) {
            continue;
        }
        if !pending.contains_key(key)
            && let Some(c) = local.get(key).and_then(|l| unasked(*key, l, r))
        {
            out.conflicts.push(c);
        }
        // A work waiting for the user keeps what it has.
        if out.conflicts.iter().any(|c| c.key == *key) {
            continue;
        }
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
    /// The entries as the tracker now has them after a write, to store
    /// locally.
    pub updated: Vec<ListEntry>,
    /// Pushes skipped because the fresh entry was already at or above the
    /// local side: apply these locally, as with [`Plan::pull`].
    pub pull: Vec<Pull>,
    /// Outbox rows not sent, because a push failed first. Keep them.
    pub remaining: Vec<u64>,
    /// Pushes not sent because the fresh entry showed the tracker changed
    /// the same fields meanwhile: only the user can settle them. Their
    /// rows are held.
    pub conflicts: Vec<Conflict>,
    /// Entries read fresh before a push that sent nothing (skipped, or
    /// held for the user): the tracker's state now, to keep as the base.
    pub fresh: Vec<ListEntry>,
    /// The error that stopped the batch, if any.
    pub stopped_by: Option<Error>,
}

/// What one push came to.
enum Sent {
    /// The tracker took an update and returned the entry.
    Written(Box<ListEntry>),
    /// The fresh entry already had everything: nothing was sent.
    Skipped(Pull, Option<Box<ListEntry>>),
    /// The fresh entry changed the same fields, or is gone: nothing was
    /// sent.
    Asked(Conflict, Option<Box<ListEntry>>),
}

/// One push. The entry is read fresh first and the update decided again
/// against it: the plan's remote list may be stale, and sending the
/// planned update could lower progress the user raised on the site
/// meanwhile, or overwrite an entry the list did not show.
fn send(tracker: &dyn Tracker, token: &AccessToken, user: UserId, p: &Push) -> Result<Sent, Error> {
    let key = WorkKey {
        kind: p.update.kind,
        id: p.update.media,
    };
    let fresh = tracker.entry(token, user, key.kind, key.id)?;
    if p.adds
        && let Some(r) = fresh
    {
        // Added meanwhile, here or elsewhere: the entry stays as it is.
        return Ok(Sent::Skipped(
            Pull {
                key,
                progress: r.progress,
                status: Some(r.status),
                remote_updated_at: r.updated_at,
            },
            Some(Box::new(r)),
        ));
    }
    // Gone from the tracker since the last sync, while this device
    // changed it: removed there, or to be added back, is the user's call.
    if fresh.is_none() && !p.adds && p.local.base.is_some() {
        return Ok(match removed(key, &p.outbox_ids, &p.local) {
            Some(c) => Sent::Asked(c, None),
            // Not changed here since: the removal stands.
            None => Sent::Skipped(
                Pull {
                    key,
                    progress: p.local.progress,
                    status: None,
                    remote_updated_at: None,
                },
                None,
            ),
        });
    }
    // An entry known only by its id, gone from the tracker: taken off the
    // lists since they were read, or never on them. The list given to
    // the plan may miss an entry (a hidden custom list), so only the
    // fresh read tells.
    if fresh.is_none() && is_update_only(&p.local) {
        return Ok(Sent::Skipped(
            Pull {
                key,
                progress: p.local.progress,
                status: None,
                remote_updated_at: None,
            },
            None,
        ));
    }
    match (decide(key, &p.local, fresh.as_ref()), fresh) {
        (Decision::Update(update), _) => match tracker.update_entry(token, &update) {
            Ok(e) => Ok(Sent::Written(Box::new(e))),
            Err(e) => landed(tracker, token, user, &update, &e)
                .map(|entry| Sent::Written(Box::new(entry)))
                .ok_or(e),
        },
        (Decision::Ask { progress, status }, Some(r)) => Ok(Sent::Asked(
            conflict(key, &p.outbox_ids, &p.local, &r, (progress, status)),
            Some(Box::new(r)),
        )),
        (Decision::Nothing, Some(r)) => {
            // At or above local: take it locally instead.
            let remote_wins = p
                .local
                .status
                .is_none_or(|(_, at)| r.updated_at.is_some_and(|ru| ru >= at));
            let status = remote_wins.then_some(r.status);
            Ok(Sent::Skipped(
                Pull {
                    key,
                    progress: p.local.progress.max(r.progress),
                    status,
                    remote_updated_at: status.and(r.updated_at),
                },
                Some(Box::new(r)),
            ))
        }
        // `decide` always creates when there is no entry.
        (_, None) => Err(Error::Decode("nothing to create".into())),
    }
}

/// The entry `update` was meant to write, if a failed write landed after
/// all: an answer lost on the way back, say. Read once more, except when
/// the session is gone or the tracker asked to slow down. Without this,
/// the next pass would take the write for a change made on the tracker.
fn landed(
    tracker: &dyn Tracker,
    token: &AccessToken,
    user: UserId,
    update: &EntryUpdate,
    error: &Error,
) -> Option<ListEntry> {
    if error.needs_login() || matches!(error, Error::RateLimited { .. }) {
        return None;
    }
    let entry = tracker
        .entry(token, user, update.kind, update.media)
        .ok()??;
    let wrote = update.status.is_none_or(|s| s == entry.status)
        && update.progress.is_none_or(|p| p == entry.progress);
    wrote.then_some(entry)
}

/// Sends a plan's pushes in order for `user`, each after a fresh read of
/// its entry (one extra request per push; the limiter paces both). Stops
/// at the first error, so a lost session or a rate limit does not burn
/// through the rest of the batch; everything not sent is reported as
/// remaining.
pub fn push(
    tracker: &dyn Tracker,
    token: &AccessToken,
    user: UserId,
    pushes: &[Push],
) -> PushReport {
    let mut report = PushReport::default();
    for (i, p) in pushes.iter().enumerate() {
        match send(tracker, token, user, p) {
            Ok(Sent::Asked(c, fresh)) => {
                report.conflicts.push(c);
                report.fresh.extend(fresh.map(|e| *e));
            }
            Ok(sent) => {
                report.done.extend(&p.outbox_ids);
                match sent {
                    Sent::Written(entry) => report.updated.push(*entry),
                    Sent::Skipped(pull, fresh) => {
                        report.pull.push(pull);
                        report.fresh.extend(fresh.map(|e| *e));
                    }
                    Sent::Asked(..) => {}
                }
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
    use crate::{EntryId, LoginFlow, Media, Title, Viewer};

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
            adds: false,
        }
    }
    fn add(outbox_id: u64, id: u64, status: ListStatus, at: u64) -> OutboxChange {
        OutboxChange {
            adds: true,
            ..change(outbox_id, id, 0, Some(status), at)
        }
    }
    fn local(id: u64, count: u32, status: Option<ListStatus>, at: Option<u64>) -> LocalEntry {
        LocalEntry {
            key: key(id),
            progress: prog(count, 0),
            status,
            status_changed_at: at.map(t),
            base: None,
            held: false,
            rewatch: false,
        }
    }
    /// A linked work whose last sync saw `count` and `status`.
    fn synced(id: u64, count: u32, status: ListStatus) -> LocalEntry {
        LocalEntry {
            key: key(id),
            progress: prog(count, 0),
            status: Some(status),
            status_changed_at: Some(t(10)),
            base: Some(Base {
                count,
                status,
                device: Some(count),
            }),
            held: false,
            rewatch: false,
        }
    }
    fn remote(id: u64, count: u32, status: ListStatus, at: u64) -> ListEntry {
        ListEntry {
            entry_id: Some(EntryId(id + 1000)),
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
                is_adult: Some(false),
            },
            status,
            progress: prog(count, 0),
            score: None,
            format_score: None,
            updated_at: Some(t(at)),
            custom_lists: vec![],
            hidden_from_status_lists: false,
            details: crate::EntryDetails::default(),
            cover: None,
            cover_color: None,
            banner: None,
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
    use ListStatus::{Completed, Current, Dropped, Paused, Planning, Repeating};

    #[test]
    fn a_local_change_ahead_of_remote_is_pushed() {
        let p = run(
            &[change(1, 10, 5, None, 100)],
            &[LocalEntry {
                progress: prog(5, 0),
                ..synced(10, 3, Current)
            }],
            &[remote(10, 3, Current, 60)],
        );
        assert_eq!(p.push.len(), 1);
        assert_eq!(
            p.push[0].update,
            EntryUpdate {
                entry: Some(EntryId(1010)),
                kind: MediaKind::Manga,
                media: RemoteId(10),
                status: None,
                progress: Some(prog(5, 0)),
            }
        );
        assert!(!p.push[0].creates);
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

    /// Without a base nobody can tell which side changed what: the old
    /// rule, larger progress and the later status, still holds.
    #[test]
    fn without_a_base_conflicts_take_max_progress_and_the_later_status() {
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
        assert_eq!(
            p.pull[0].remote_updated_at, None,
            "the status time belongs to the status"
        );
    }

    #[test]
    fn outbox_ties_do_not_depend_on_input_order() {
        let a = change(1, 10, 4, Some(Paused), 100);
        let b = change(2, 10, 6, Some(Completed), 100);
        let forward = run(&[a.clone(), b.clone()], &[], &[]);
        let backward = run(&[b, a], &[], &[]);
        assert_eq!(forward, backward);
        // The higher outbox id is the later change.
        assert_eq!(forward.push[0].update.status, Some(Completed));
        assert_eq!(forward.push[0].update.progress, Some(prog(6, 0)));
    }

    #[test]
    fn a_stale_stored_entry_is_raised_when_the_outbox_settles() {
        // The change reached the tracker already, but the stored entry is
        // behind it.
        let p = run(
            &[change(1, 10, 7, None, 100)],
            &[local(10, 5, Some(Current), Some(50))],
            &[remote(10, 7, Current, 120)],
        );
        assert_eq!(p.settled, vec![1]);
        assert_eq!(p.push, Vec::<Push>::new());
        assert_eq!(p.pull.len(), 1);
        assert_eq!(p.pull[0].progress, prog(7, 0));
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
        assert!(p.push[0].creates);
    }

    #[test]
    fn a_change_to_an_entry_known_only_by_its_id_never_creates_it() {
        // Queued while the lists showed it (a sequel's episode), then
        // taken off them: that is no add. The plan's list may miss it (a
        // hidden custom list), so the fresh read decides.
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        for listed in [vec![], vec![remote(10, 1, Current, 60)]] {
            let p = run(&[change(1, 10, 2, Some(Current), 100)], &[], &listed);
            assert_eq!(p.push.len(), 1);
            let gone = Recorder::default();
            let r = push(&gone, &token, UserId(1), &p.push);
            assert_eq!(gone.calls.lock().unwrap().len(), 0, "nothing was created");
            assert_eq!(r.done, [1]);
            assert!(r.conflicts.is_empty() && r.updated.is_empty());
        }
        // With an add among its changes, it is created as before.
        let p = run(
            &[add(1, 10, Planning, 100), change(2, 10, 2, None, 110)],
            &[],
            &[],
        );
        assert!(p.push[0].creates);
    }

    #[test]
    fn an_add_creates_the_entry_with_its_status_and_nothing_else() {
        let p = run(&[add(1, 10, Planning, 100)], &[], &[]);
        assert_eq!(p.push.len(), 1);
        let push = &p.push[0];
        assert!(push.creates && push.adds);
        assert_eq!(push.update.entry, None);
        assert_eq!(push.update.status, Some(Planning));
        assert_eq!(push.update.progress, Some(prog(0, 0)));
    }

    #[test]
    fn an_add_never_changes_an_entry_the_list_has() {
        // Added on the site, even before the add was queued: it stays.
        for at in [50, 500] {
            let p = run(
                &[add(1, 10, Planning, 100)],
                &[],
                &[remote(10, 4, Current, at)],
            );
            assert_eq!(p.push.len(), 0, "{at}");
            assert_eq!(p.settled, vec![1]);
        }
        // With a progress change for the same work it is a normal push,
        // of the progress only: the add's status, newer than the site's,
        // still never applies.
        let p = run(
            &[add(1, 10, Planning, 100), change(2, 10, 6, None, 110)],
            &[],
            &[remote(10, 4, Current, 50)],
        );
        assert_eq!(p.push.len(), 1);
        let push = &p.push[0];
        assert!(!push.adds && !push.creates);
        assert_eq!(push.outbox_ids, vec![1, 2]);
        assert_eq!(
            push.update,
            EntryUpdate {
                entry: Some(EntryId(1010)),
                kind: MediaKind::Manga,
                media: RemoteId(10),
                status: None,
                progress: Some(prog(6, 0)),
            }
        );
        // Nothing to raise: settled without a write.
        let p = run(
            &[add(1, 10, Planning, 100), change(2, 10, 3, None, 110)],
            &[],
            &[remote(10, 4, Current, 50)],
        );
        assert_eq!(p.push.len(), 0);
        assert_eq!(p.settled, vec![1, 2]);
        assert_eq!(p.pull.len(), 1);
        assert_eq!(p.pull[0].status, Some(Current), "the site's status is kept");
    }

    #[test]
    fn an_add_merged_with_progress_keeps_the_status_the_fresh_read_finds() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        // Planned as a create: the list did not show the work.
        let p = run(
            &[add(1, 10, Planning, 100), change(2, 10, 6, None, 110)],
            &[],
            &[],
        );
        assert!(p.push[0].creates && !p.push[0].adds);
        assert_eq!(p.push[0].update.status, Some(Planning));
        // Meanwhile it was set to Current on the site.
        let t = Recorder {
            existing: vec![remote(10, 4, Current, 50)],
            ..Recorder::default()
        };
        push(&t, &token, UserId(1), &p.push);
        let calls = t.calls.lock().unwrap();
        assert_eq!(
            calls[..],
            [EntryUpdate {
                entry: Some(EntryId(1010)),
                kind: MediaKind::Manga,
                media: RemoteId(10),
                status: None,
                progress: Some(prog(6, 0)),
            }]
        );
    }

    #[test]
    fn an_add_found_on_the_fresh_read_is_not_sent() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        let p = run(&[add(1, 10, Planning, 100)], &[], &[]);
        let t = Recorder {
            existing: vec![remote(10, 3, Paused, 50)],
            ..Recorder::default()
        };
        let r = push(&t, &token, UserId(1), &p.push);
        assert_eq!(t.calls.lock().unwrap().len(), 0, "nothing is written");
        assert_eq!(r.done, vec![1]);
        assert_eq!(r.pull[0].status, Some(Paused));
        assert_eq!(r.pull[0].progress, prog(3, 0));
        // Missing: created.
        let t = Recorder::default();
        let r = push(&t, &token, UserId(1), &p.push);
        assert_eq!(t.calls.lock().unwrap()[0].status, Some(Planning));
        assert_eq!(r.done, vec![1]);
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

    /// A tracker that records updates, can fail on the n-th one, and holds
    /// entries that `entry` returns.
    #[derive(Default)]
    struct Recorder {
        fail_at: Option<usize>,
        calls: Mutex<Vec<EntryUpdate>>,
        existing: Vec<ListEntry>,
        entry_fails: bool,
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
                display_adult: None,
                title_language: None,
                avatar: None,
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
        fn entry(
            &self,
            _: &AccessToken,
            _: UserId,
            _: MediaKind,
            media: RemoteId,
        ) -> Result<Option<ListEntry>, Error> {
            if self.entry_fails {
                return Err(Error::Unauthorized);
            }
            Ok(self.existing.iter().find(|e| e.media.id == media).cloned())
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
        let linked: Vec<_> = (0..3).map(|i| local(100 + i, 1, None, None)).collect();
        let p = run(&outbox, &linked, &[]);
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();

        let ok = Recorder::default();
        let r = push(&ok, &token, UserId(1), &p.push);
        assert_eq!(r.done, vec![0, 1, 2]);
        assert_eq!(r.updated.len(), 3);
        assert!(r.remaining.is_empty() && r.stopped_by.is_none());

        let failing = Recorder {
            fail_at: Some(1),
            ..Recorder::default()
        };
        let r = push(&failing, &token, UserId(1), &p.push);
        assert_eq!(r.done, vec![0]);
        assert_eq!(r.remaining, vec![1, 2]);
        assert_eq!(r.stopped_by, Some(Error::Unauthorized));
        assert_eq!(failing.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_create_never_overwrites_an_entry_missing_from_the_list() {
        // The work is in the user's list but not in the list given to plan
        // (e.g. only in a hidden custom list): completed, 120 of 120.
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        let mut done = remote(10, 120, Completed, 500);
        done.hidden_from_status_lists = true;
        let p = run(&[change(1, 10, 3, None, 100)], &[], &[]);
        assert!(p.push[0].creates);

        let t1 = Recorder {
            existing: vec![done.clone()],
            ..Recorder::default()
        };
        let r = push(&t1, &token, UserId(1), &p.push);
        assert_eq!(t1.calls.lock().unwrap().len(), 0, "nothing to send");
        assert_eq!(r.done, vec![1]);
        assert_eq!(r.updated, Vec::<ListEntry>::new());
        assert_eq!(
            r.pull,
            vec![Pull {
                key: key(10),
                progress: prog(120, 0),
                status: Some(Completed),
                remote_updated_at: Some(t(500)),
            }]
        );

        // Local is ahead of the found entry: an update of that entry, not
        // a create with a default status.
        let mut behind = done;
        behind.progress = prog(2, 0);
        behind.status = Current;
        let t2 = Recorder {
            existing: vec![behind],
            ..Recorder::default()
        };
        push(&t2, &token, UserId(1), &p.push);
        let calls = t2.calls.lock().unwrap();
        assert_eq!(
            calls[0],
            EntryUpdate {
                entry: Some(EntryId(1010)),
                kind: MediaKind::Manga,
                media: RemoteId(10),
                status: None,
                progress: Some(prog(3, 0)),
            }
        );
    }

    #[test]
    fn a_push_never_lowers_progress_raised_on_the_site_meanwhile() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        // Planned against remote 3: push 5.
        let p = run(
            &[change(1, 10, 5, None, 100)],
            &[synced(10, 3, Current)],
            &[remote(10, 3, Current, 60)],
        );
        assert_eq!(p.push[0].update.progress, Some(prog(5, 0)));
        assert!(!p.push[0].creates);

        // Meanwhile the user reached 9 on the site.
        let ahead = Recorder {
            existing: vec![remote(10, 9, Current, 200)],
            ..Recorder::default()
        };
        let r = push(&ahead, &token, UserId(1), &p.push);
        assert_eq!(ahead.calls.lock().unwrap().len(), 0, "9 must not become 5");
        assert_eq!(r.done, vec![1]);
        assert_eq!(r.pull.len(), 1);
        assert_eq!(r.pull[0].progress, prog(9, 0));
        assert_eq!(r.pull[0].status, Some(Current));

        // Or only to 4: the push still goes out, decided against 4.
        let behind = Recorder {
            existing: vec![remote(10, 4, Current, 200)],
            ..Recorder::default()
        };
        let r = push(&behind, &token, UserId(1), &p.push);
        assert_eq!(behind.calls.lock().unwrap()[0].progress, Some(prog(5, 0)));
        assert_eq!(r.updated.len(), 1);
        assert_eq!(r.pull, Vec::<Pull>::new());
    }

    #[test]
    fn a_failed_fresh_read_stops_the_batch() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        let p = run(
            &[change(1, 10, 5, None, 100)],
            &[],
            &[remote(10, 3, Current, 60)],
        );
        let broken = Recorder {
            entry_fails: true,
            ..Recorder::default()
        };
        let r = push(&broken, &token, UserId(1), &p.push);
        assert_eq!(r.remaining, vec![1]);
        assert_eq!(r.stopped_by, Some(Error::Unauthorized));
        assert_eq!(broken.calls.lock().unwrap().len(), 0);
    }

    #[test]
    fn a_field_only_the_tracker_changed_is_kept_and_the_rest_pushed() {
        // The last sync saw 4, Current. The device read to 6; the tracker
        // was paused on the site.
        let p = run(
            &[change(1, 10, 6, None, 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 4, Paused, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push[0].update.progress, Some(prog(6, 0)));
        assert_eq!(p.push[0].update.status, None, "the pause stays");
    }

    #[test]
    fn two_increases_push_the_higher_without_asking() {
        let p = run(
            &[change(1, 10, 9, None, 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 6, Current, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push[0].update.progress, Some(prog(9, 0)));
        let p = run(
            &[change(1, 10, 5, None, 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 8, Current, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push, vec![]);
        assert_eq!(p.settled, vec![1]);
    }

    #[test]
    fn a_reset_on_the_tracker_against_local_reading_is_held_for_the_user() {
        // The tracker went back to 0 (a rewatch) while the device read
        // on to 12. Another work syncs as usual.
        let p = run(
            &[change(1, 10, 12, None, 300), change(2, 20, 3, None, 310)],
            &[synced(10, 10, Current), synced(20, 1, Current)],
            &[remote(10, 0, Repeating, 200), remote(20, 1, Current, 50)],
        );
        assert_eq!(
            p.conflicts,
            vec![Conflict {
                key: key(10),
                outbox_ids: vec![1],
                base: Base {
                    count: 10,
                    status: Current,
                    device: Some(10),
                },
                local: Side {
                    count: 12,
                    status: Current,
                    changed_at: Some(t(300)),
                },
                remote: Side {
                    count: 0,
                    status: Repeating,
                    changed_at: Some(t(200)),
                },
                progress: true,
                status: false,
                removed: false,
            }]
        );
        // Held: neither sent, nor dropped, nor deferred.
        assert!(!p.settled.contains(&1) && !p.deferred.contains(&1));
        assert!(p.push.iter().all(|push| !push.outbox_ids.contains(&1)));
        assert!(p.pull.iter().all(|pull| pull.key != key(10)));
        // The rest of the sync goes on.
        assert_eq!(p.push.len(), 1);
        assert_eq!(p.push[0].outbox_ids, vec![2]);
    }

    #[test]
    fn two_chosen_statuses_are_held_for_the_user() {
        let p = run(
            &[change(1, 10, 4, Some(Paused), 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 4, Dropped, 200)],
        );
        assert_eq!(p.push, vec![]);
        assert_eq!(p.conflicts.len(), 1);
        let c = &p.conflicts[0];
        assert!(c.status && !c.progress);
        assert_eq!((c.local.status, c.remote.status), (Paused, Dropped));
        assert_eq!(c.outbox_ids, vec![1]);
    }

    #[test]
    fn reaching_the_end_on_the_tracker_completes_without_asking() {
        let mut done = remote(10, 12, Completed, 200);
        done.media.chapters = Some(12);
        let p = run(
            &[change(1, 10, 5, Some(Paused), 300)],
            &[synced(10, 4, Current)],
            &[done.clone()],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push, vec![], "12 of 12 and Completed: nothing to send");
        assert_eq!(p.settled, vec![1]);
        // Without a known length, Completed is a choice like any other.
        done.media.chapters = None;
        let p = run(
            &[change(1, 10, 5, Some(Paused), 300)],
            &[synced(10, 4, Current)],
            &[done],
        );
        assert_eq!(p.conflicts.len(), 1);
    }

    #[test]
    fn starting_a_planned_work_gives_way_to_the_trackers_status() {
        let p = run(
            &[change(1, 10, 1, Some(Current), 300)],
            &[synced(10, 0, Planning)],
            &[remote(10, 0, Dropped, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push[0].update.status, None, "Dropped stays");
        assert_eq!(p.push[0].update.progress, Some(prog(1, 0)));
    }

    #[test]
    fn a_push_whose_fresh_entry_changed_the_same_field_is_held() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        let p = run(
            &[change(1, 10, 6, Some(Paused), 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 4, Current, 60)],
        );
        assert_eq!(p.push[0].update.status, Some(Paused));
        // Meanwhile the tracker was set to Dropped.
        let moved = Recorder {
            existing: vec![remote(10, 4, Dropped, 400)],
            ..Recorder::default()
        };
        let r = push(&moved, &token, UserId(1), &p.push);
        assert_eq!(moved.calls.lock().unwrap().len(), 0, "nothing was sent");
        assert_eq!(r.done, Vec::<u64>::new());
        assert_eq!(r.remaining, Vec::<u64>::new());
        assert_eq!(r.conflicts.len(), 1);
        assert_eq!(r.conflicts[0].outbox_ids, vec![1]);
        assert_eq!(r.conflicts[0].remote.changed_at, Some(t(400)));
        // The tracker's entry as read comes back, to keep as the base.
        assert_eq!(r.fresh, vec![remote(10, 4, Dropped, 400)]);
    }

    #[test]
    fn a_skipped_push_brings_back_the_entry_it_read() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        let p = run(
            &[change(1, 10, 6, None, 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 4, Current, 60)],
        );
        let ahead = Recorder {
            existing: vec![remote(10, 8, Completed, 400)],
            ..Recorder::default()
        };
        let r = push(&ahead, &token, UserId(1), &p.push);
        assert_eq!(r.done, vec![1]);
        assert_eq!(r.fresh, vec![remote(10, 8, Completed, 400)]);
    }

    /// The tracker reset the work to 0 (a rewatch) and the user kept it:
    /// this device had read 3.
    fn kept_reset(id: u64) -> LocalEntry {
        LocalEntry {
            base: Some(Base {
                count: 0,
                status: Repeating,
                device: Some(3),
            }),
            rewatch: true,
            ..synced(id, 3, Repeating)
        }
    }

    #[test]
    fn a_rewatch_sends_the_chapter_just_read_not_the_old_highest() {
        // Chapter 1 read again: 1 goes, not this device's old 3.
        let p = run(
            &[change(1, 10, 1, None, 300)],
            &[kept_reset(10)],
            &[remote(10, 0, Repeating, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push.len(), 1);
        assert_eq!(p.push[0].update.progress, Some(prog(1, 0)));
    }

    #[test]
    fn a_rewatch_never_asks_and_never_lowers_the_tracker() {
        // Past the old highest: it goes, without a question.
        let p = run(
            &[change(1, 10, 4, None, 300)],
            &[kept_reset(10)],
            &[remote(10, 2, Repeating, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push[0].update.progress, Some(prog(4, 0)));
        // Behind the tracker (watched further elsewhere): nothing goes.
        let p = run(
            &[change(1, 10, 2, None, 300)],
            &[kept_reset(10)],
            &[remote(10, 3, Repeating, 200)],
        );
        assert_eq!((p.push, p.conflicts), (vec![], vec![]));
        assert_eq!(p.settled, vec![1]);
        // With nothing queued, the old highest above the tracker asks
        // nothing either.
        let p = run(&[], &[kept_reset(10)], &[remote(10, 0, Repeating, 200)]);
        assert_eq!(p.conflicts, vec![]);
    }

    /// A link with nothing known of this device's side.
    fn unknown_device(id: u64, count: u32, read: u32) -> LocalEntry {
        LocalEntry {
            progress: prog(read, 0),
            base: Some(Base {
                count,
                status: Current,
                device: None,
            }),
            ..synced(id, count, Current)
        }
    }

    #[test]
    fn this_device_above_the_tracker_with_its_side_unknown_asks_once() {
        let p = run(
            &[],
            &[unknown_device(10, 5, 9)],
            &[remote(10, 5, Current, 200)],
        );
        assert_eq!(p.conflicts.len(), 1);
        assert_eq!(
            (p.conflicts[0].local.count, p.conflicts[0].remote.count),
            (9, 5)
        );
        // Below or level: nothing to ask.
        let p = run(
            &[],
            &[unknown_device(10, 5, 4)],
            &[remote(10, 5, Current, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        // A planned work with no progress there: no question either.
        let mut planned = unknown_device(10, 0, 9);
        planned.base = Some(Base {
            count: 0,
            status: Planning,
            device: None,
        });
        let p = run(&[], &[planned], &[remote(10, 0, Planning, 200)]);
        assert_eq!(p.conflicts, vec![]);
    }

    #[test]
    fn without_a_base_a_higher_count_here_asks_instead_of_overwriting() {
        let p = run(
            &[change(1, 10, 9, None, 300)],
            &[local(10, 9, None, None)],
            &[remote(10, 2, Current, 200)],
        );
        assert_eq!(p.push, vec![]);
        assert_eq!(p.conflicts.len(), 1);
        assert_eq!(p.conflicts[0].outbox_ids, vec![1]);
        assert_eq!(
            p.conflicts[0].base.count, 2,
            "the tracker's values stand for the base"
        );
        // Over no progress at all, it is a catch-up.
        let p = run(
            &[change(1, 10, 9, None, 300)],
            &[local(10, 9, None, None)],
            &[remote(10, 0, Current, 200)],
        );
        assert_eq!(p.conflicts, vec![]);
        assert_eq!(p.push[0].update.progress, Some(prog(9, 0)));
    }

    /// A question held since the tracker reset 10 to 2 with this device
    /// at 9.
    fn held(id: u64) -> LocalEntry {
        LocalEntry {
            progress: prog(9, 0),
            base: Some(Base {
                count: 5,
                status: Current,
                device: None,
            }),
            held: true,
            ..synced(id, 5, Current)
        }
    }

    #[test]
    fn a_held_question_never_settles_by_a_rule_that_writes() {
        // The tracker climbed back above the base, still below this
        // device: still asked, with the tracker's value now, nothing sent.
        let p = run(
            &[change(1, 10, 9, None, 300)],
            &[held(10)],
            &[remote(10, 7, Current, 400)],
        );
        assert_eq!(p.push, vec![]);
        assert_eq!(p.settled, Vec::<u64>::new());
        assert_eq!(p.conflicts.len(), 1);
        assert_eq!(p.conflicts[0].remote.count, 7);
        assert_eq!(p.conflicts[0].outbox_ids, vec![1]);
        // Above this device: still asked.
        let p = run(&[], &[held(10)], &[remote(10, 11, Current, 400)]);
        assert_eq!((p.push.len(), p.conflicts.len()), (0, 1));
    }

    #[test]
    fn a_held_question_goes_once_both_sides_agree() {
        let p = run(
            &[change(1, 10, 9, None, 300)],
            &[held(10)],
            &[remote(10, 9, Current, 400)],
        );
        assert_eq!((p.push, p.conflicts), (vec![], vec![]));
        assert_eq!(p.settled, vec![1], "its rows go without a write");
    }

    #[test]
    fn a_reset_with_nothing_queued_here_asks_too() {
        let p = run(
            &[],
            &[synced(10, 3, Current)],
            &[remote(10, 0, Repeating, 200)],
        );
        assert_eq!(p.pull, vec![]);
        assert_eq!(p.conflicts.len(), 1);
        assert_eq!(p.conflicts[0].outbox_ids, Vec::<u64>::new());
        assert_eq!(
            (p.conflicts[0].local.count, p.conflicts[0].remote.count),
            (3, 0)
        );
    }

    #[test]
    fn an_entry_removed_on_the_tracker_while_changed_here_asks() {
        let p = run(
            &[change(1, 10, 6, None, 300)],
            &[synced(10, 4, Current)],
            &[],
        );
        assert_eq!(p.push, vec![]);
        assert_eq!(p.conflicts.len(), 1);
        let c = &p.conflicts[0];
        assert!(c.removed && !c.progress && !c.status);
        assert_eq!((c.outbox_ids.clone(), c.local.count), (vec![1], 6));
    }

    #[test]
    fn an_entry_removed_on_the_tracker_and_untouched_here_stays_removed() {
        // A change that reads nothing new: the removal stands.
        let p = run(
            &[change(1, 10, 4, None, 300)],
            &[synced(10, 4, Current)],
            &[],
        );
        assert_eq!((p.push, p.conflicts), (vec![], vec![]));
        assert_eq!(p.settled, vec![1]);
    }

    #[test]
    fn an_entry_removed_between_the_plan_and_the_push_asks() {
        let token = AccessToken::parse("FICTIONAL-token-for-tests").unwrap();
        let p = run(
            &[change(1, 10, 6, None, 300)],
            &[synced(10, 4, Current)],
            &[remote(10, 4, Current, 60)],
        );
        let gone = Recorder::default();
        let r = push(&gone, &token, UserId(1), &p.push);
        assert_eq!(gone.calls.lock().unwrap().len(), 0, "nothing was created");
        assert_eq!(r.conflicts.len(), 1);
        assert!(r.conflicts[0].removed);
    }
}
