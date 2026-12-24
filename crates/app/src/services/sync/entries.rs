// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine's side of entry editing: queueing the screens' requests in
//! the entry outbox for the account they were made for, handing the
//! screens what is queued, settling the questions, and, in each pass,
//! sending what is due (ADR 0016, entry fields).

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime},
};

use domain::{
    conflict::Keep,
    entry::{EntryConflict, EntryField, EntryValues, FieldValue, ScoreFormat},
    time::Timestamp,
};
use storage::{EditQueued, NewEdit};
use tracker::{UserId, sync::WorkKey};

use super::{Engine, account_id};
use crate::services::{
    entry::{EditRefusal, EntryCommand, EntryEdits, EntryRequest, Refused, entry_key, values_of},
    session::Signed,
};

/// What the engine keeps of entry editing between passes.
#[derive(Debug, Default)]
pub(super) struct State {
    /// The account's score format, from the last pass's list options.
    pub(super) score_format: Option<ScoreFormat>,
    /// Favourites the tracker confirmed in this run.
    pub(super) favourites: BTreeMap<WorkKey, bool>,
    /// The last request handled.
    pub(super) handled: u64,
}

impl Engine {
    /// The account a request may be queued for: the one signed in, or
    /// the owner on record before a session opens, and only if it is
    /// the one whose lists the user was looking at.
    fn entry_account(&self, owner: UserId) -> Result<domain::tracker::AccountId, Refused> {
        let on_record = self.store.tracker_owner(&self.key).map_err(|e| {
            tracing::warn!("cannot read whose sync state this is: {e}");
            Refused::Store
        })?;
        let account = match self.signed.get() {
            Signed::Account(a) => a,
            Signed::OnRecord => on_record
                .as_ref()
                .map(|o| o.account.clone())
                .ok_or(Refused::SignedOut)?,
            Signed::Nobody | Signed::SigningIn => return Err(Refused::SignedOut),
        };
        if account != account_id(owner) || on_record.map(|o| o.account) != Some(account.clone()) {
            return Err(Refused::SignedOut);
        }
        Ok(account)
    }

    /// The tracker's values for `key`, as the last read saw them: the
    /// base of a new edit.
    fn tracker_values(&self, key: WorkKey) -> Option<EntryValues> {
        self.remote
            .entries
            .iter()
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
            .map(|e| values_of(e, self.entries.score_format))
    }

    /// Whether the account may not see the listed work `key`: an adult
    /// work, or one not known not to be, on an account that hides them.
    fn hidden(&self, key: WorkKey) -> bool {
        self.remote
            .entries
            .iter()
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
            .is_some_and(|e| e.media.is_adult != Some(false) && self.adult != Some(true))
    }

    /// Queues one request from the screens.
    ///
    /// # Errors
    ///
    /// The [`EditRefusal`] to show; nothing was queued.
    pub fn queue_entry(&mut self, cmd: &EntryCommand, now: SystemTime) -> Result<(), EditRefusal> {
        self.entries.handled = self.entries.handled.max(cmd.seq);
        let fields = match &cmd.request {
            EntryRequest::Edit { change, effects } => std::iter::once(change)
                .chain(effects)
                .map(domain::entry::EntryChange::field)
                .collect(),
            EntryRequest::Delete { .. } | EntryRequest::UndoDelete => vec![EntryField::Delete],
            EntryRequest::Favourite(_) => vec![EntryField::Favourite],
        };
        let refuse = |why| EditRefusal {
            key: cmd.key,
            fields: fields.clone(),
            why,
        };
        let account = self.entry_account(cmd.owner).map_err(refuse)?;
        let at = Timestamp::from_system_time(now);
        let key = entry_key(cmd.key);
        let known = self.tracker_values(cmd.key);
        // A work the account may not see is never edited: checked again
        // here, so no other path writes to one.
        if self.hidden(cmd.key) {
            return Err(refuse(Refused::Hidden));
        }
        let queued = self.store.entry_edits(&self.key).map_err(|e| {
            tracing::warn!("cannot read the entry outbox: {e}");
            refuse(Refused::Store)
        })?;
        let deleting = queued
            .iter()
            .any(|q| q.key == key && q.field == EntryField::Delete);
        // An entry whose add is still queued: what the add makes.
        let adding = self
            .adds
            .get(&cmd.key)
            .map(|e| values_of(e, self.entries.score_format));
        let base = known.clone().or(adding.clone()).unwrap_or_default();
        let edits: Vec<NewEdit> = match &cmd.request {
            EntryRequest::Edit { change, effects } => {
                if deleting {
                    return Err(refuse(Refused::Deleting));
                }
                let edit = |c: &domain::entry::EntryChange, cause: Option<EntryField>| NewEdit {
                    key: key.clone(),
                    field: c.field(),
                    value: c.value(),
                    base: base.get(&c.field()),
                    not_before: None,
                    cause,
                };
                std::iter::once(edit(change, None))
                    .chain(effects.iter().map(|c| edit(c, Some(change.field()))))
                    .collect()
            }
            EntryRequest::Delete { not_before } => {
                if known.is_none() && adding.is_none() {
                    return Err(refuse(Refused::NotListed));
                }
                vec![NewEdit {
                    key: key.clone(),
                    field: EntryField::Delete,
                    value: FieldValue::Flag(true),
                    base: FieldValue::Fingerprint(base.fingerprint()),
                    not_before: Some(*not_before),
                    cause: None,
                }]
            }
            EntryRequest::UndoDelete => {
                let dropped = self
                    .store
                    .entry_edit_drop(&self.key, &account, &key, &EntryField::Delete)
                    .map_err(|e| {
                        tracing::warn!("cannot take a removal back: {e}");
                        refuse(Refused::Store)
                    })?;
                return if dropped {
                    Ok(())
                } else {
                    Err(refuse(Refused::TooLate))
                };
            }
            EntryRequest::Favourite(on) => vec![NewEdit {
                key: key.clone(),
                field: EntryField::Favourite,
                value: FieldValue::Flag(*on),
                base: FieldValue::Flag(
                    self.entries
                        .favourites
                        .get(&cmd.key)
                        .copied()
                        .unwrap_or(!on),
                ),
                not_before: None,
                cause: None,
            }],
        };
        self.store
            .entry_edit_queue(&self.key, &account, edits, at)
            .map(|done: Vec<EditQueued>| drop(done))
            .map_err(|e| {
                tracing::warn!("cannot queue an entry edit: {e}");
                refuse(Refused::Store)
            })
    }

    /// The entry edits held for the account signed in, for the screens;
    /// `handled` is the last request handled, or 0 for none new.
    #[must_use]
    pub fn entry_edits(&mut self, handled: u64) -> Arc<EntryEdits> {
        self.entries.handled = self.entries.handled.max(handled);
        let owner = match self.signed.get() {
            Signed::Account(a) => Some(a),
            Signed::OnRecord => self
                .store
                .tracker_owner(&self.key)
                .ok()
                .flatten()
                .map(|o| o.account),
            Signed::Nobody | Signed::SigningIn => None,
        };
        let user = owner
            .as_ref()
            .and_then(|a| a.as_str().parse().ok())
            .map(UserId);
        let (edits, conflicts) = if user.is_some() {
            let edits = self.store.entry_edits(&self.key).unwrap_or_else(|e| {
                tracing::warn!("cannot read the entry outbox: {e}");
                Vec::new()
            });
            let conflicts = self.store.entry_conflicts(&self.key).unwrap_or_else(|e| {
                tracing::warn!("cannot read the entry questions: {e}");
                Vec::new()
            });
            (edits, conflicts)
        } else {
            (Vec::new(), Vec::new())
        };
        Arc::new(EntryEdits {
            owner: user,
            score_format: user.and(self.entries.score_format),
            edits,
            conflicts,
            favourites: if user.is_some() {
                self.entries.favourites.clone()
            } else {
                BTreeMap::new()
            },
            handled: self.entries.handled,
        })
    }

    /// Settles the entry question `shown` as the user chose, if it is
    /// still as shown. Returns whether something is to be sent now.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn resolve_entry_conflict(
        &mut self,
        shown: &EntryConflict,
        keep: Keep,
        _now: SystemTime,
    ) -> storage::Result<bool> {
        let Some(account) = self.signed_account() else {
            return Ok(false);
        };
        let mut all = self.store.entry_conflicts(&self.key)?;
        let Some(at) = all.iter().position(|c| c == shown) else {
            return Ok(false);
        };
        let c = all.remove(at);
        let edit = self
            .store
            .entry_edits(&self.key)?
            .into_iter()
            .find(|e| e.key == c.key && e.field == c.field);
        let mut send = false;
        if let Some(edit) = edit {
            match keep {
                Keep::Device => {
                    send = self.store.entry_edit_rebase(edit.id, &c.tracker)?;
                }
                Keep::Tracker => {
                    self.store.entry_edit_ack(edit.id)?;
                    // Its side effects go with it.
                    self.store
                        .entry_edits_drop_caused(&self.key, &account, &c.key, &c.field)?;
                }
            }
        }
        self.store.set_entry_conflicts(&self.key, &account, all)?;
        Ok(send)
    }

    /// The account signed in now, as the sync state's owner.
    fn signed_account(&self) -> Option<domain::tracker::AccountId> {
        match self.signed.get() {
            Signed::Account(a) => Some(a),
            _ => None,
        }
    }

    /// When the first undo window still open ends, from `now`: only a
    /// removal still waiting for its window counts, never one waiting for
    /// the user or for the tracker (that is the pass's own retry).
    pub(super) fn entries_due_in(&self, now: SystemTime) -> Option<Duration> {
        let edits = self.store.entry_edits(&self.key).ok()?;
        let held = self.store.entry_conflicts(&self.key).ok()?;
        let at = Timestamp::from_system_time(now);
        edits
            .iter()
            .filter(|e| !held.iter().any(|c| c.key == e.key && c.field == e.field))
            .filter_map(|e| e.not_before.filter(|nb| *nb > at))
            .map(crate::services::convert::to_system_time)
            .min()
            .map(|t| t.duration_since(now).unwrap_or_default() + Duration::from_millis(100))
    }

    /// Arms the removals whose undo window ran out, while the app is
    /// open: at the start of every pass, even one the tracker fails.
    pub(super) fn arm_removals(&self, now: SystemTime) {
        if let Err(e) = self
            .store
            .entry_removals_arm(&self.key, Timestamp::from_system_time(now))
        {
            tracing::warn!("cannot arm the removals due: {e}");
        }
    }
}

/// What one pass's entry sends came to.
#[derive(Debug, Default)]
pub(super) struct Sent {
    /// Edits taken back, for the screens.
    pub(super) refused: Vec<EditRefusal>,
    /// A failure that stops the sync for now: the session, or one that
    /// may pass. Every edit not sent waits, without counting a try.
    pub(super) stopped_by: Option<tracker::Error>,
    /// An edit failed in a way that may pass: tried again soon.
    pub(super) unsure: bool,
}

/// What [`send`] works with.
pub(super) struct Pass<'a> {
    pub(super) store: &'a storage::Store,
    pub(super) tracker: &'a dyn tracker::Tracker,
    pub(super) key: &'a domain::tracker::TrackerKey,
    pub(super) account: &'a domain::tracker::AccountId,
    pub(super) token: &'a tracker::AccessToken,
    pub(super) user: UserId,
    pub(super) backup_dir: &'a std::path::Path,
    pub(super) state: &'a mut State,
}

/// How one failed call ends for the rows it carried.
enum Failed {
    /// Stop the pass; the rows wait.
    Stop(tracker::Error),
    /// Taken back for good, with a reason safe to show and keep.
    Refused(String),
    /// Counted as a try; tried again.
    Retry(String),
}

/// What went wrong, in words of our own: the tracker's text can echo
/// what was sent (notes, list names), so it is never kept or logged.
fn kind_of(e: &tracker::Error) -> String {
    use tracker::Error as E;
    match e {
        E::NotFound => "not found".into(),
        E::Invalid(s) | E::Unsupported(s) | E::Conflict(s) => (*s).into(),
        E::Server { status, .. } => format!("refused by the tracker ({status})"),
        E::Decode(_) => "the answer could not be read".into(),
        E::AdultHidden => "hidden from this account".into(),
        E::Backup(_) => "the backup failed".into(),
        _ => "the tracker failed".into(),
    }
}

fn failed(e: tracker::Error, attempts: u32) -> Failed {
    if e.needs_login() || e.is_transient() {
        Failed::Stop(e)
    } else if super::refuses(&e) || attempts + 1 >= super::MAX_ATTEMPTS {
        Failed::Refused(kind_of(&e))
    } else {
        Failed::Retry(kind_of(&e))
    }
}

/// The write that sends `values`, one per field.
fn write_of(
    e: &tracker::ListEntry,
    format: Option<ScoreFormat>,
    sends: &[(EntryField, FieldValue)],
    lists: Option<Vec<String>>,
) -> tracker::EntryWrite {
    use crate::services::entry::to_partial;
    let mut w = tracker::EntryWrite::new(e.media.kind, e.media.id);
    w.entry = e.entry_id;
    w.account_format = format;
    for (field, value) in sends {
        match (field, value) {
            (EntryField::Status, FieldValue::Status(Some(s))) => {
                w.status = Some(crate::services::convert::to_remote_status(*s));
            }
            (EntryField::Progress, FieldValue::Count(n)) => w.progress = Some(*n),
            (EntryField::Volumes, FieldValue::Count(n)) => w.volumes = Some(*n),
            (EntryField::Repeat, FieldValue::Count(n)) => w.repeat = Some(*n),
            (EntryField::Score, FieldValue::Score(s)) => w.score = Some(*s),
            (EntryField::Started, FieldValue::Date(d)) => w.started = Some(d.map(to_partial)),
            (EntryField::Completed, FieldValue::Date(d)) => w.completed = Some(d.map(to_partial)),
            (EntryField::Notes, FieldValue::Text(t)) => w.notes = Some(t.clone()),
            (EntryField::Private, FieldValue::Flag(b)) => w.private = Some(*b),
            (EntryField::Hidden, FieldValue::Flag(b)) => w.hidden = Some(*b),
            _ => {}
        }
    }
    w.custom_lists = lists;
    w
}

/// Whether the tracker kept `sent` for `field`: the same score in
/// another format is the same score.
fn kept(field: &EntryField, sent: &FieldValue, now: &FieldValue) -> bool {
    match (field, sent, now) {
        (EntryField::Score, FieldValue::Score(a), FieldValue::Score(b)) => {
            a.map(domain::entry::FormatScore::to_points)
                == b.map(domain::entry::FormatScore::to_points)
        }
        _ => sent == now,
    }
}

type Row<'r> = &'r domain::entry::QueuedEdit;

/// One pass's bookkeeping for the rows of one work.
struct Work<'p, 'a> {
    p: &'p mut Pass<'a>,
    key: domain::entry::EntryKey,
    wk: WorkKey,
}

impl Work<'_, '_> {
    /// Takes `rows` back, telling the screens why.
    fn take_back(&mut self, out: &mut Sent, rows: &[Row<'_>], why: Refused) -> storage::Result<()> {
        for r in rows {
            self.p.store.entry_edit_ack(r.id)?;
            // What it brought along goes with it.
            self.p.store.entry_edits_drop_caused(
                self.p.key,
                self.p.account,
                &self.key,
                &r.field,
            )?;
        }
        out.refused.push(EditRefusal {
            key: self.wk,
            fields: rows.iter().map(|r| r.field.clone()).collect(),
            why,
        });
        Ok(())
    }

    /// Ends `rows` after a failed call. Returns whether the pass stops.
    fn fail(
        &mut self,
        out: &mut Sent,
        rows: &[Row<'_>],
        e: tracker::Error,
    ) -> storage::Result<bool> {
        let attempts = rows.iter().map(|r| r.attempts).max().unwrap_or(0);
        match failed(e, attempts) {
            Failed::Stop(e) => {
                out.stopped_by = Some(e);
                return Ok(true);
            }
            Failed::Refused(why) => {
                tracing::info!("the tracker refused an entry edit: {why}");
                self.take_back(out, rows, Refused::Tracker(why))?;
            }
            Failed::Retry(why) => {
                for r in rows {
                    self.p.store.entry_edit_fail(r.id, &why)?;
                }
                out.unsure = true;
            }
        }
        Ok(false)
    }
}

/// Sends the entry edits that are due, after the pass's other pushes,
/// against a fresh read of each entry: per field, what only this device
/// changed goes, what both changed is asked, and the rest is done (ADR
/// 0016, entry fields). A side effect goes only with its cause. `remote`
/// is kept as the tracker has it now.
///
/// # Errors
///
/// Database errors.
#[expect(
    clippy::too_many_lines,
    reason = "one work's send, in the order it runs, reads best whole"
)]
pub(super) fn send(
    p: &mut Pass<'_>,
    remote: &mut crate::services::model::RemoteSnapshot,
    now: SystemTime,
) -> storage::Result<Sent> {
    use domain::entry::Decision;
    let mut out = Sent::default();
    let edits = p.store.entry_edits(p.key)?;
    if edits.is_empty() {
        return Ok(out);
    }
    let held = p.store.entry_conflicts(p.key)?;
    let mut asked: Vec<EntryConflict> = held
        .iter()
        .filter(|c| edits.iter().any(|e| e.key == c.key && e.field == c.field))
        .cloned()
        .collect();
    let waiting =
        |e: &domain::entry::QueuedEdit| held.iter().any(|c| c.key == e.key && c.field == e.field);
    let at = Timestamp::from_system_time(now);
    let format = p.state.score_format;
    // Works in the order their first edit was made.
    let mut works: Vec<domain::entry::EntryKey> = Vec::new();
    for e in &edits {
        if !works.contains(&e.key) {
            works.push(e.key.clone());
        }
    }
    let gone = |remote: &mut crate::services::model::RemoteSnapshot, wk: WorkKey| {
        remote
            .entries
            .retain(|e| !(e.media.kind == wk.kind && e.media.id == wk.id));
    };
    for key in works {
        let Some(wk) = crate::services::entry::work_key(&key) else {
            continue;
        };
        let rows: Vec<Row<'_>> = edits
            .iter()
            .filter(|e| e.key == key && !waiting(e))
            .collect();
        let mut w = Work {
            p: &mut *p,
            key: key.clone(),
            wk,
        };

        // The favourite is not part of the entry: it goes first, alone.
        if let Some(f) = rows
            .iter()
            .copied()
            .find(|r| r.field == EntryField::Favourite)
        {
            let FieldValue::Flag(on) = f.value else {
                w.p.store.entry_edit_ack(f.id)?;
                continue;
            };
            match w.p.tracker.set_favourite(w.p.token, wk.kind, wk.id, on) {
                Ok(now) => {
                    w.p.state.favourites.insert(wk, now.on);
                    if now.on == on {
                        w.p.store.entry_edit_ack(f.id)?;
                    } else if f.attempts + 1 >= super::MAX_ATTEMPTS {
                        // Changed elsewhere every time: the tracker's stays.
                        w.take_back(&mut out, &[f], Refused::Tracker("changed elsewhere".into()))?;
                    } else {
                        // Changed elsewhere meanwhile: the next pass reads
                        // it again and settles on the user's value.
                        w.p.store.entry_edit_fail(f.id, "changed elsewhere")?;
                        out.unsure = true;
                    }
                }
                Err(e) => {
                    if w.fail(&mut out, &[f], e)? {
                        break;
                    }
                }
            }
        }

        let fields: Vec<Row<'_>> = rows
            .iter()
            .copied()
            .filter(|r| r.field != EntryField::Favourite)
            .collect();
        if fields.is_empty() {
            continue;
        }
        // A removal not armed yet holds the entry: its undo window is open.
        let delete = fields
            .iter()
            .copied()
            .find(|r| r.field == EntryField::Delete);
        if delete.is_some_and(|d| d.not_before.is_some_and(|nb| nb > at)) {
            continue;
        }
        let fresh = match w.p.tracker.entry(w.p.token, w.p.user, wk.kind, wk.id) {
            Ok(e) => e,
            Err(e) => {
                // Counted against the rows, so a read that never works
                // ends in a refusal rather than a read every minute.
                if w.fail(&mut out, &fields, e)? {
                    break;
                }
                continue;
            }
        };

        if let Some(d) = delete {
            let Some(entry) = fresh else {
                // Already gone: nothing to remove, nothing else to send.
                w.p.store
                    .entry_edits_drop_entry(w.p.key, w.p.account, &key)?;
                asked.retain(|c| c.key != key || c.field == EntryField::Favourite);
                gone(remote, wk);
                continue;
            };
            let now_values = values_of(&entry, format);
            let print = FieldValue::Fingerprint(now_values.fingerprint());
            if print != d.base {
                // Changed on the tracker since the user chose to remove
                // it: asked, never removed blind.
                asked.push(EntryConflict {
                    key: key.clone(),
                    field: EntryField::Delete,
                    base: d.base.clone(),
                    device: d.value.clone(),
                    device_at: d.enqueued_at,
                    tracker: print,
                    tracker_entry: Some(now_values),
                    tracker_at: entry.updated_at.map(Timestamp::from_system_time),
                });
                remote.upsert(entry);
                continue;
            }
            let editor =
                tracker::editor::ListEditor::new(w.p.tracker, w.p.token, w.p.user, w.p.backup_dir);
            let op = tracker::editor::ListOp::RemoveEntry {
                kind: wk.kind,
                media: wk.id,
            };
            match editor.apply(&op) {
                Ok(_) => {
                    w.p.store
                        .entry_edits_drop_entry(w.p.key, w.p.account, &key)?;
                    asked.retain(|c| c.key != key || c.field == EntryField::Favourite);
                    gone(remote, wk);
                }
                Err(e) => {
                    remote.upsert(entry);
                    if w.fail(&mut out, &[d], e)? {
                        break;
                    }
                }
            }
            continue;
        }

        let Some(entry) = fresh else {
            // Removed on the tracker: there is nothing to edit.
            w.take_back(&mut out, &fields, Refused::NotListed)?;
            continue;
        };
        let theirs = values_of(&entry, format);
        let names = remote
            .custom_lists
            .get(&wk.kind)
            .cloned()
            .unwrap_or_default();
        // The user's own edits first; side effects follow their cause.
        // `gave` marks a row settled the tracker's way: its side effects
        // drop with it.
        let mut decided: Vec<(Row<'_>, Decision, bool)> = Vec::new();
        let (own, effects): (Vec<Row<'_>>, Vec<Row<'_>>) =
            fields.iter().copied().partition(|r| r.cause.is_none());
        for r in own.into_iter().chain(effects) {
            let tracker_value = theirs.get(&r.field);
            let mut d = domain::entry::decide(&r.field, &r.base, &r.value, &tracker_value);
            if let Some(cause) = &r.cause {
                match decided.iter().find(|(c, _, _)| c.field == *cause) {
                    // Its cause waits for the user: so does it.
                    Some((_, Decision::Ask, _)) => continue,
                    // Its cause gave way to the tracker: it goes too.
                    Some((_, _, true)) => d = Decision::Done,
                    _ => {}
                }
                // A side effect only fills in: one the tracker answered
                // differently (a date set there, a planned work moved
                // elsewhere) gives way, and never asks.
                if d == Decision::Ask {
                    d = Decision::Done;
                }
            }
            let gave = d == Decision::Done && tracker_value != r.value;
            decided.push((r, d, gave));
        }
        let mut sends: Vec<(EntryField, FieldValue)> = Vec::new();
        let mut sent_rows: Vec<Row<'_>> = Vec::new();
        let mut lists = theirs.lists.clone();
        let mut lists_touched = false;
        for (r, d, gave) in &decided {
            let r = *r;
            match d {
                Decision::Done => {
                    w.p.store.entry_edit_ack(r.id)?;
                    if *gave && r.cause.is_none() {
                        w.p.store
                            .entry_edits_drop_caused(w.p.key, w.p.account, &key, &r.field)?;
                    }
                }
                Decision::Ask => asked.push(EntryConflict {
                    key: key.clone(),
                    field: r.field.clone(),
                    base: r.base.clone(),
                    device: r.value.clone(),
                    device_at: r.enqueued_at,
                    tracker: theirs.get(&r.field),
                    tracker_entry: None,
                    tracker_at: entry.updated_at.map(Timestamp::from_system_time),
                }),
                Decision::Send(v) => {
                    if let (EntryField::List(name), FieldValue::Flag(member)) = (&r.field, v) {
                        let exists = names.iter().any(|n| tracker::same_list_name(n, name));
                        if *member && !exists {
                            w.take_back(&mut out, &[r], Refused::ListGone)?;
                            continue;
                        }
                        if *member {
                            lists.insert(name.clone());
                        } else {
                            lists.retain(|n| !tracker::same_list_name(n, name));
                        }
                        lists_touched = true;
                    } else {
                        sends.push((r.field.clone(), v.clone()));
                    }
                    sent_rows.push(r);
                }
            }
        }
        if sent_rows.is_empty() {
            remote.upsert(entry);
            continue;
        }
        // Every list in the tracker's order; any it no longer has goes.
        let lists = lists_touched.then(|| {
            names
                .iter()
                .filter(|n| lists.iter().any(|l| tracker::same_list_name(l, n)))
                .cloned()
                .collect::<Vec<_>>()
        });
        let write = write_of(&entry, format, &sends, lists.clone());
        if write.is_empty() {
            for r in &sent_rows {
                w.p.store.entry_edit_ack(r.id)?;
            }
            remote.upsert(entry);
            continue;
        }
        match w.p.tracker.save_entry(w.p.token, &write) {
            Ok(saved) => {
                // The answer must hold what was sent: a field the tracker
                // did not keep is taken back, by name only.
                let now_saved = values_of(&saved, format);
                let mut lost = Vec::new();
                for r in &sent_rows {
                    let ok = match &r.field {
                        EntryField::List(_) => lists.as_ref().is_none_or(|l| {
                            l.iter().all(|n| {
                                now_saved
                                    .lists
                                    .iter()
                                    .any(|s| tracker::same_list_name(s, n))
                            }) && now_saved.lists.len() == l.len()
                        }),
                        f => sends
                            .iter()
                            .find(|(sf, _)| sf == f)
                            .is_none_or(|(_, v)| kept(f, v, &now_saved.get(f))),
                    };
                    if ok {
                        w.p.store.entry_edit_ack(r.id)?;
                    } else {
                        lost.push(*r);
                    }
                }
                if !lost.is_empty() {
                    let names: Vec<String> = lost.iter().map(|r| field_name(&r.field)).collect();
                    tracing::info!("the tracker did not keep: {}", names.join(", "));
                    w.take_back(&mut out, &lost, Refused::Tracker("not kept".into()))?;
                }
                remote.upsert(saved);
            }
            Err(e) => {
                remote.upsert(entry);
                if w.fail(&mut out, &sent_rows, e)? {
                    break;
                }
            }
        }
    }
    p.store.set_entry_conflicts(p.key, p.account, asked)?;
    Ok(out)
}

/// A field's name for the logs: never a list's own name.
fn field_name(f: &EntryField) -> String {
    match f {
        EntryField::List(_) => "a list".into(),
        f => f.key(),
    }
}

#[cfg(test)]
mod tests;
