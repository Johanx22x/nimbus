// SPDX-FileCopyrightText: 2026 The Teno contributors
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

    /// Queues one request from the screens.
    ///
    /// # Errors
    ///
    /// The [`EditRefusal`] to show; nothing was queued.
    pub fn queue_entry(&mut self, cmd: &EntryCommand, now: SystemTime) -> Result<(), EditRefusal> {
        self.entries.handled = self.entries.handled.max(cmd.seq);
        let fields = match &cmd.request {
            EntryRequest::Edit(changes) => changes
                .iter()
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
        if let Some(e) = self
            .remote
            .entries
            .iter()
            .find(|e| e.media.kind == cmd.key.kind && e.media.id == cmd.key.id)
            && e.media.is_adult != Some(false)
            && self.adult != Some(true)
        {
            return Err(refuse(Refused::SignedOut));
        }
        let queued = self.store.entry_edits(&self.key).map_err(|e| {
            tracing::warn!("cannot read the entry outbox: {e}");
            refuse(Refused::Store)
        })?;
        let deleting = queued
            .iter()
            .any(|q| q.key == key && q.field == EntryField::Delete);
        let base = known.clone().unwrap_or_default();
        let edits: Vec<NewEdit> = match &cmd.request {
            EntryRequest::Edit(changes) => {
                if deleting {
                    return Err(refuse(Refused::SignedOut));
                }
                changes
                    .iter()
                    .map(|c| NewEdit {
                        key: key.clone(),
                        field: c.field(),
                        value: c.value(),
                        base: base.get(&c.field()),
                        not_before: None,
                    })
                    .collect()
            }
            EntryRequest::Delete { not_before } => {
                if known.is_none() && !self.adds.contains_key(&cmd.key) {
                    return Err(refuse(Refused::SignedOut));
                }
                vec![NewEdit {
                    key: key.clone(),
                    field: EntryField::Delete,
                    value: FieldValue::Flag(true),
                    base: FieldValue::Fingerprint(base.fingerprint()),
                    not_before: Some(*not_before),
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

    /// When the first queued removal's undo window ends, from `now`.
    pub(super) fn entries_due_in(&self, now: SystemTime) -> Option<Duration> {
        let edits = self.store.entry_edits(&self.key).ok()?;
        edits
            .iter()
            .filter_map(|e| e.not_before)
            .map(crate::services::convert::to_system_time)
            .min()
            .map(|at| at.duration_since(now).unwrap_or_default() + Duration::from_millis(100))
    }
}
