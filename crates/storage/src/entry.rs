// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The entry outbox: edits of the user's own list entries waiting for a
//! tracker, one row per work, account and field (schema version 7), and
//! the questions about them (ADR 0016, entry fields).
//!
//! Like the progress outbox, delivery is at least once and every row
//! belongs to the account it was queued for (ADR 0007): only the rows of
//! the account that owns the tracker's state now are handed out or
//! replaced; another account's are held, untouched.
//!
//! Merging is per field. A newer edit of a field replaces its row with a
//! new id at the back of the queue, so acknowledging the old id, already
//! handed out, cannot drop the newer value. The base (the tracker's value
//! when the user first changed the field) stays. An edit back to the base
//! removes the row: there is nothing left to send.

use domain::entry::{
    EditId, EntryConflict, EntryField, EntryKey, EntryValues, FieldValue, FormatScore, FuzzyDate,
    QueuedEdit,
};
use domain::time::Timestamp;
use domain::tracker::{AccountId, ListStatus, RemoteId, TrackerKey};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::codec::to_u32;
use crate::error::{Error, Result};
use crate::store::Store;
use crate::tracker::owner_in;

/// Rows of the account that owns the tracker's state now; `?1` is the
/// tracker.
const OWNED: &str = "owner IS (SELECT owner FROM tracker_state WHERE tracker = ?1)";

/// Longest error message kept for a row.
const MAX_ERROR_LEN: usize = 1024;

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("an entry edit holds {what}"))
}

/// The stored text of a value: a tag, a colon, the value.
#[must_use]
pub(crate) fn encode(v: &FieldValue) -> String {
    match v {
        FieldValue::Status(s) => format!("s:{}", s.map_or("", ListStatus::as_str)),
        FieldValue::Count(n) => format!("n:{n}"),
        FieldValue::Score(None) => "c:".into(),
        FieldValue::Score(Some(s)) => format!("c:{}:{}", s.format().as_str(), s.tenths()),
        FieldValue::Date(None) => "d:".into(),
        FieldValue::Date(Some(d)) => format!("d:{d}"),
        FieldValue::Text(t) => format!("t:{t}"),
        FieldValue::Flag(b) => format!("b:{}", u8::from(*b)),
        FieldValue::Fingerprint(f) => format!("f:{f:016x}"),
    }
}

/// The inverse of [`encode`].
pub(crate) fn decode(text: &str) -> Result<FieldValue> {
    let (tag, rest) = text.split_once(':').ok_or_else(|| invalid("no value"))?;
    let bad = |_| invalid("a malformed value");
    Ok(match tag {
        "s" if rest.is_empty() => FieldValue::Status(None),
        "s" => FieldValue::Status(Some(rest.parse().map_err(bad)?)),
        "n" => FieldValue::Count(rest.parse().map_err(|_| invalid("a malformed count"))?),
        "c" if rest.is_empty() => FieldValue::Score(None),
        "c" => {
            let (format, tenths) = rest.split_once(':').ok_or_else(|| invalid("a score"))?;
            let format = format.parse().map_err(bad)?;
            let tenths = tenths.parse().map_err(|_| invalid("a malformed score"))?;
            FieldValue::Score(Some(
                FormatScore::new(format, tenths)
                    .ok_or_else(|| invalid("a score off its format"))?,
            ))
        }
        "d" if rest.is_empty() => FieldValue::Date(None),
        "d" => FieldValue::Date(Some(rest.parse::<FuzzyDate>().map_err(bad)?)),
        "t" => FieldValue::Text(rest.to_owned()),
        "b" if rest == "1" => FieldValue::Flag(true),
        "b" if rest == "0" => FieldValue::Flag(false),
        "f" => FieldValue::Fingerprint(
            u64::from_str_radix(rest, 16).map_err(|_| invalid("a malformed fingerprint"))?,
        ),
        _ => return Err(invalid("an unknown value")),
    })
}

/// Every field of an entry, as one text: each value [`encode`]d and
/// prefixed with its length, the list names last.
fn encode_values(v: &EntryValues) -> String {
    let mut parts = vec![
        FieldValue::Status(v.status),
        FieldValue::Count(v.progress),
        FieldValue::Count(v.volumes),
        FieldValue::Score(v.score),
        FieldValue::Date(v.started),
        FieldValue::Date(v.completed),
        FieldValue::Count(v.repeat),
        FieldValue::Text(v.notes.clone()),
        FieldValue::Flag(v.private),
        FieldValue::Flag(v.hidden),
    ];
    parts.extend(v.lists.iter().map(|l| FieldValue::Text(l.clone())));
    let mut out = String::new();
    for p in parts {
        let e = encode(&p);
        out.push_str(&e.len().to_string());
        out.push(':');
        out.push_str(&e);
    }
    out
}

fn decode_values(text: &str) -> Result<EntryValues> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (len, tail) = rest
            .split_once(':')
            .ok_or_else(|| invalid("a malformed entry"))?;
        let len: usize = len.parse().map_err(|_| invalid("a malformed entry"))?;
        let part = tail.get(..len).ok_or_else(|| invalid("a cut entry"))?;
        parts.push(decode(part)?);
        rest = &tail[len..];
    }
    let mut it = parts.into_iter();
    let mut next = || it.next().ok_or_else(|| invalid("a short entry"));
    let wrong = || invalid("an entry of the wrong shape");
    let FieldValue::Status(status) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Count(progress) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Count(volumes) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Score(score) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Date(started) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Date(completed) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Count(repeat) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Text(notes) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Flag(private) = next()? else {
        return Err(wrong());
    };
    let FieldValue::Flag(hidden) = next()? else {
        return Err(wrong());
    };
    let mut lists = std::collections::BTreeSet::new();
    for p in it {
        let FieldValue::Text(name) = p else {
            return Err(wrong());
        };
        lists.insert(name);
    }
    Ok(EntryValues {
        status,
        progress,
        volumes,
        score,
        started,
        completed,
        repeat,
        notes,
        private,
        hidden,
        lists,
    })
}

fn key_of(kind: &str, id: &str) -> Result<EntryKey> {
    Ok(EntryKey {
        kind: kind.parse().map_err(|_| invalid("an unknown kind"))?,
        id: RemoteId::new(id).map_err(|_| invalid("a bad remote id"))?,
    })
}

/// The account that owns `tracker`'s state now, which must be `owner`.
fn require_owner(tx: &Transaction<'_>, tracker: &TrackerKey, owner: &AccountId) -> Result<()> {
    match owner_in(tx, tracker)? {
        Some(o) if o.account == *owner => Ok(()),
        _ => Err(Error::Invalid(
            "the sync state belongs to another account".into(),
        )),
    }
}

/// What [`Store::entry_edit_queue`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditQueued {
    /// The edit waits under this id.
    Queued(EditId),
    /// The value is the base again: nothing is left to send for the field.
    Undone,
    /// The same value was queued already: nothing changed.
    Unchanged(EditId),
}

/// One edit to queue: see [`Store::entry_edit_queue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEdit {
    /// The work.
    pub key: EntryKey,
    /// The field.
    pub field: EntryField,
    /// The value to set.
    pub value: FieldValue,
    /// The tracker's value now, as the user saw it: kept only if no edit
    /// of the field is queued yet.
    pub base: FieldValue,
    /// Not sent before this time.
    pub not_before: Option<Timestamp>,
    /// The field whose edit this one is a side effect of.
    pub cause: Option<EntryField>,
}

type EditRow = (
    i64,
    String,
    String,
    String,
    String,
    String,
    Option<i64>,
    Option<String>,
    i64,
    i64,
    Option<String>,
);

fn edit_from(r: EditRow) -> Result<QueuedEdit> {
    let (id, kind, rid, field, value, base, not_before, cause, at, attempts, error) = r;
    let field_of = |f: &str| EntryField::from_key(f).map_err(|_| invalid("an unknown field"));
    Ok(QueuedEdit {
        id: EditId::from_raw(id),
        key: key_of(&kind, &rid)?,
        field: field_of(&field)?,
        value: decode(&value)?,
        base: decode(&base)?,
        not_before: not_before.map(Timestamp::from_millis),
        cause: cause.as_deref().map(field_of).transpose()?,
        enqueued_at: Timestamp::from_millis(at),
        attempts: to_u32(attempts, "attempts")?,
        last_error: error,
    })
}

impl Store {
    /// Queues edits for `owner`, who must own `tracker`'s state now, in
    /// one transaction: all of them or none. Each merges with the queued
    /// edit of its field, per [`EditQueued`]: a newer value replaces the
    /// older under a new id at the back of the queue, the first base
    /// stays, and a value equal to that base removes the row. Its failed
    /// attempts start again from zero.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when another account owns the state; database
    /// errors.
    pub fn entry_edit_queue(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        edits: Vec<NewEdit>,
        at: Timestamp,
    ) -> Result<Vec<EditQueued>> {
        let tracker = tracker.clone();
        let owner = owner.clone();
        self.write(move |tx| {
            require_owner(tx, &tracker, &owner)?;
            edits
                .iter()
                .map(|e| queue_in(tx, &tracker, &owner, e, at))
                .collect()
        })
    }

    /// The edits queued for the account that owns `tracker`'s state now,
    /// oldest first; never another account's.
    ///
    /// # Errors
    ///
    /// Database errors, or a row this version cannot read.
    pub fn entry_edits(&self, tracker: &TrackerKey) -> Result<Vec<QueuedEdit>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, remote_kind, remote_id, field, value, base, not_before, cause,
                        enqueued_at, attempts, last_error
                 FROM entry_edits WHERE tracker = ?1 AND {OWNED} ORDER BY id"
            ))?;
            let rows = stmt
                .query_map([tracker.as_str()], |r| {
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
                .collect::<rusqlite::Result<Vec<EditRow>>>()?;
            rows.into_iter().map(edit_from).collect()
        })
    }

    /// How many entry edits for `tracker` belong to another account than
    /// the one that owns its state now: held until it signs in again.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_edits_held(&self, tracker: &TrackerKey) -> Result<usize> {
        self.read(|tx| {
            let n: i64 = tx.query_row(
                &format!("SELECT count(*) FROM entry_edits WHERE tracker = ?1 AND NOT ({OWNED})"),
                [tracker.as_str()],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
    }

    /// Removes an edit the tracker accepted, or one with nothing left to
    /// send. Returns whether it was still queued: `false` means a newer
    /// edit replaced it.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_edit_ack(&self, id: EditId) -> Result<bool> {
        self.write(move |tx| {
            Ok(tx.execute("DELETE FROM entry_edits WHERE id = ?1", [id.raw()])? > 0)
        })
    }

    /// Records a failed attempt to send an edit, which stays queued.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_edit_fail(&self, id: EditId, error: &str) -> Result<bool> {
        let error: String = error.chars().take(MAX_ERROR_LEN).collect();
        self.write(move |tx| {
            Ok(tx.execute(
                "UPDATE entry_edits SET attempts = attempts + 1, last_error = ?2 WHERE id = ?1",
                params![id.raw(), error],
            )? > 0)
        })
    }

    /// Sets the base of a queued edit: after the user kept this device's
    /// value over the tracker's, the tracker's value becomes the base, so
    /// the edit is sent without asking again. Returns whether it was
    /// still queued.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_edit_rebase(&self, id: EditId, base: &FieldValue) -> Result<bool> {
        let base = encode(base);
        self.write(move |tx| {
            Ok(tx.execute(
                "UPDATE entry_edits SET base = ?2 WHERE id = ?1",
                params![id.raw(), base],
            )? > 0)
        })
    }

    /// Removes the queued edit of `field` of `key` for `owner`, who must
    /// own the state: an undone removal, or a question settled for the
    /// tracker. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when another account owns the state; database
    /// errors.
    pub fn entry_edit_drop(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        key: &EntryKey,
        field: &EntryField,
    ) -> Result<bool> {
        let (tracker, owner, key, field) =
            (tracker.clone(), owner.clone(), key.clone(), field.key());
        self.write(move |tx| {
            require_owner(tx, &tracker, &owner)?;
            Ok(tx.execute(
                "DELETE FROM entry_edits WHERE tracker = ?1 AND owner = ?2 AND remote_kind = ?3
                     AND remote_id = ?4 AND field = ?5",
                params![
                    tracker.as_str(),
                    owner.as_str(),
                    key.kind.as_str(),
                    key.id.as_str(),
                    field
                ],
            )? > 0)
        })
    }

    /// Removes every queued edit of the entry `key` for `owner`, the
    /// favourite excepted (it is not part of the entry), and the entry's
    /// questions: once its removal was sent. Returns how many edits went.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_edits_drop_entry(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        key: &EntryKey,
    ) -> Result<usize> {
        let (tracker, owner, key) = (tracker.clone(), owner.clone(), key.clone());
        self.write(move |tx| {
            let args = params![
                tracker.as_str(),
                owner.as_str(),
                key.kind.as_str(),
                key.id.as_str()
            ];
            let n = tx.execute(
                "DELETE FROM entry_edits WHERE tracker = ?1 AND owner = ?2 AND remote_kind = ?3
                     AND remote_id = ?4 AND field <> 'favourite'",
                args,
            )?;
            tx.execute(
                "DELETE FROM entry_conflicts WHERE tracker = ?1 AND owner = ?2
                     AND remote_kind = ?3 AND remote_id = ?4 AND field <> 'favourite'",
                args,
            )?;
            Ok(n)
        })
    }

    /// Replaces the entry questions of `owner`, who must own the state,
    /// with `conflicts`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when another account owns the state; database
    /// errors.
    pub fn set_entry_conflicts(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        conflicts: Vec<EntryConflict>,
    ) -> Result<()> {
        let (tracker, owner) = (tracker.clone(), owner.clone());
        self.write(move |tx| {
            require_owner(tx, &tracker, &owner)?;
            tx.execute(
                "DELETE FROM entry_conflicts WHERE tracker = ?1 AND owner = ?2",
                params![tracker.as_str(), owner.as_str()],
            )?;
            for c in conflicts {
                tx.execute(
                    "INSERT OR REPLACE INTO entry_conflicts
                        (tracker, owner, remote_kind, remote_id, field, base, local, local_at,
                         remote, remote_entry, remote_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        tracker.as_str(),
                        owner.as_str(),
                        c.key.kind.as_str(),
                        c.key.id.as_str(),
                        c.field.key(),
                        encode(&c.base),
                        encode(&c.device),
                        c.device_at.as_millis(),
                        encode(&c.tracker),
                        c.tracker_entry.as_ref().map(encode_values),
                        c.tracker_at.map(Timestamp::as_millis),
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// The entry questions of the account that owns `tracker`'s state
    /// now; never another account's.
    ///
    /// # Errors
    ///
    /// Database errors, or a row this version cannot read.
    pub fn entry_conflicts(&self, tracker: &TrackerKey) -> Result<Vec<EntryConflict>> {
        type Row = (
            String,
            String,
            String,
            String,
            String,
            i64,
            String,
            Option<String>,
            Option<i64>,
        );
        self.read(|tx| {
            let mut stmt = tx.prepare(&format!(
                "SELECT remote_kind, remote_id, field, base, local, local_at, remote, remote_entry,
                        remote_at
                 FROM entry_conflicts WHERE tracker = ?1 AND {OWNED}
                 ORDER BY remote_kind, remote_id, field"
            ))?;
            let rows = stmt
                .query_map([tracker.as_str()], |r| {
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
                    ))
                })?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            rows.into_iter()
                .map(
                    |(kind, rid, field, base, local, local_at, remote, entry, remote_at)| {
                        Ok(EntryConflict {
                            key: key_of(&kind, &rid)?,
                            field: EntryField::from_key(&field)
                                .map_err(|_| invalid("an unknown field"))?,
                            base: decode(&base)?,
                            device: decode(&local)?,
                            device_at: Timestamp::from_millis(local_at),
                            tracker: decode(&remote)?,
                            tracker_entry: entry.as_deref().map(decode_values).transpose()?,
                            tracker_at: remote_at.map(Timestamp::from_millis),
                        })
                    },
                )
                .collect()
        })
    }
}

fn queue_in(
    tx: &Transaction<'_>,
    tracker: &TrackerKey,
    owner: &AccountId,
    e: &NewEdit,
    at: Timestamp,
) -> Result<EditQueued> {
    let field = e.field.key();
    let args = params![
        tracker.as_str(),
        owner.as_str(),
        e.key.kind.as_str(),
        e.key.id.as_str(),
        field
    ];
    let pending: Option<(i64, String, String)> = tx
        .query_row(
            "SELECT id, value, base FROM entry_edits WHERE tracker = ?1 AND owner = ?2
                 AND remote_kind = ?3 AND remote_id = ?4 AND field = ?5",
            args,
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let value = encode(&e.value);
    let cause = e.cause.as_ref().map(EntryField::key);
    let base = match &pending {
        Some((id, old, _)) if *old == value => {
            // The user set by hand what a side effect had set: it is the
            // user's now, and no longer waits for its cause.
            if cause.is_none() {
                tx.execute("UPDATE entry_edits SET cause = NULL WHERE id = ?1", [id])?;
            }
            return Ok(EditQueued::Unchanged(EditId::from_raw(*id)));
        }
        Some((_, _, base)) => base.clone(),
        None => encode(&e.base),
    };
    if let Some((id, _, _)) = pending {
        tx.execute("DELETE FROM entry_edits WHERE id = ?1", [id])?;
        // The side effects of the edit replaced go with it.
        drop_caused_in(tx, tracker, owner, &e.key, &field)?;
    }
    // A removal always goes: its base is a fingerprint, never its value.
    if value == base {
        return Ok(EditQueued::Undone);
    }
    let id: i64 = tx.query_row(
        "INSERT INTO entry_edits (tracker, owner, remote_kind, remote_id, field, value, base,
                                  not_before, cause, enqueued_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) RETURNING id",
        params![
            tracker.as_str(),
            owner.as_str(),
            e.key.kind.as_str(),
            e.key.id.as_str(),
            field,
            value,
            base,
            e.not_before.map(Timestamp::as_millis),
            cause,
            at.as_millis(),
        ],
        |r| r.get(0),
    )?;
    Ok(EditQueued::Queued(EditId::from_raw(id)))
}

/// Removes the side effects of `cause` queued for `key`.
fn drop_caused_in(
    tx: &Transaction<'_>,
    tracker: &TrackerKey,
    owner: &AccountId,
    key: &EntryKey,
    cause: &str,
) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM entry_edits WHERE tracker = ?1 AND owner = ?2 AND remote_kind = ?3
             AND remote_id = ?4 AND cause = ?5",
        params![
            tracker.as_str(),
            owner.as_str(),
            key.kind.as_str(),
            key.id.as_str(),
            cause
        ],
    )?)
}

impl Store {
    /// Removes the side effects of the edit of `cause` queued for `key`:
    /// its cause was dropped, or gave way to the tracker. Returns how
    /// many went.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_edits_drop_caused(
        &self,
        tracker: &TrackerKey,
        owner: &AccountId,
        key: &EntryKey,
        cause: &EntryField,
    ) -> Result<usize> {
        let (tracker, owner, key, cause) =
            (tracker.clone(), owner.clone(), key.clone(), cause.key());
        self.write(move |tx| drop_caused_in(tx, &tracker, &owner, &key, &cause))
    }

    /// Arms the removals whose undo window ended by `now`, while the app
    /// is open: they are sent from now on, even after a restart. Returns
    /// how many.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_removals_arm(&self, tracker: &TrackerKey, now: Timestamp) -> Result<usize> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            Ok(tx.execute(
                "UPDATE entry_edits SET not_before = NULL
                 WHERE tracker = ?1 AND field = 'delete' AND not_before <= ?2",
                params![tracker.as_str(), now.as_millis()],
            )?)
        })
    }

    /// Cancels every removal whose undo window had not run out when the
    /// app last closed: at start, before any pass. The entry stays; any
    /// account's, since the window ran in an earlier run. Returns how many.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn entry_removals_cancel_unarmed(&self, tracker: &TrackerKey) -> Result<usize> {
        let tracker = tracker.clone();
        self.write(move |tx| {
            let n = tx.execute(
                "DELETE FROM entry_edits
                 WHERE tracker = ?1 AND field = 'delete' AND not_before IS NOT NULL",
                [tracker.as_str()],
            )?;
            tx.execute(
                "DELETE FROM entry_conflicts WHERE tracker = ?1 AND field = 'delete'
                     AND NOT EXISTS (SELECT 1 FROM entry_edits e WHERE e.tracker = ?1
                         AND e.owner = entry_conflicts.owner AND e.field = 'delete'
                         AND e.remote_kind = entry_conflicts.remote_kind
                         AND e.remote_id = entry_conflicts.remote_id)",
                [tracker.as_str()],
            )?;
            Ok(n)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_round_trips() {
        use domain::entry::ScoreFormat;
        let values = [
            FieldValue::Status(None),
            FieldValue::Status(Some(ListStatus::Repeating)),
            FieldValue::Count(0),
            FieldValue::Count(u32::MAX),
            FieldValue::Score(None),
            FieldValue::Score(FormatScore::new(ScoreFormat::Point10Decimal, 85)),
            FieldValue::Date(None),
            FieldValue::Date(FuzzyDate::new(2026, Some(3), None).ok()),
            FieldValue::Text(String::new()),
            FieldValue::Text("a:b\nc ———☆☆———".into()),
            FieldValue::Flag(true),
            FieldValue::Flag(false),
            FieldValue::Fingerprint(u64::MAX),
            FieldValue::Fingerprint(0),
        ];
        for v in values {
            assert_eq!(decode(&encode(&v)).unwrap(), v, "{v:?}");
        }
        for bad in [
            "",
            "x",
            "s:nope",
            "n:-1",
            "c:point5:45",
            "d:2026-02-30",
            "b:2",
            "z:1",
        ] {
            assert!(decode(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn whole_entries_round_trip() {
        let v = EntryValues {
            status: Some(ListStatus::Current),
            progress: 7,
            notes: "12:t:x".into(),
            lists: ["———☆☆———".to_owned(), "9:x".to_owned()]
                .into_iter()
                .collect(),
            ..EntryValues::default()
        };
        assert_eq!(decode_values(&encode_values(&v)).unwrap(), v);
        assert_eq!(
            decode_values(&encode_values(&EntryValues::default())).unwrap(),
            EntryValues::default()
        );
        assert!(decode_values("3:n:1").is_err());
        assert!(decode_values("99:n:1").is_err());
    }
}
