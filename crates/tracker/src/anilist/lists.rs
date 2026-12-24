// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Writes to the structure of the user's lists, with a fresh read before
//! and a check after each one.
//!
//! The list names live in the user's list options, which `UpdateUser`
//! writes per kind as one input object. What the tracker does with a field
//! left out of that object is not documented, so every write sends both
//! kinds whole, as just read, with only the intended `customLists`
//! changed: the fields in [`ROUND_TRIP_FIELDS`]. The schema check fails
//! when the tracker gains a field that this list does not cover.
//!
//! After each write the options (and, where a write can touch them, the
//! entries' lists) are read again and compared with what was expected.
//! Anything else that changed stops the operation with
//! [`Error::UnexpectedChange`], carrying both states; nothing is undone,
//! because an undo would be another unverified write.
//!
//! What is compared:
//! - every field of both kinds, exactly, except
//! - the changed kind's `customLists`, compared as a set (the tracker may
//!   keep its own order), and
//! - `sectionOrder`, where the names the operation adds or removes may
//!   appear or disappear;
//! - the settings only the user page writes (`scoreFormat`, `rowOrder`),
//!   exactly.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Client, kind_name, queries, saved_entry, status_name};
use crate::{
    AccessToken, Error, ListEntry, ListStatus, MediaKind, RemoteId, Tracker, UnexpectedChange,
    UserId, backup::EntryRecord, editor::PlannedMutation, same_list_name, valid_list_name,
};

/// The per-kind list options that can be both read
/// (`MediaListTypeOptions`) and written (`MediaListOptionsInput`), checked
/// against the live schema every week.
pub(crate) const ROUND_TRIP_FIELDS: [&str; 5] = [
    "sectionOrder",
    "splitCompletedSectionByFormat",
    "customLists",
    "advancedScoring",
    "advancedScoringEnabled",
];

/// Input fields that cannot be read back, so cannot be sent as they are:
/// left out. A new one fails the schema check until it is judged.
#[cfg(test)]
pub(crate) const WRITE_ONLY_FIELDS: [&str; 1] = ["theme"];

/// The user's settings read with the options and compared after a write,
/// but never sent: `UpdateUser` takes them as separate arguments.
#[cfg(test)]
pub(crate) const COMPARED_SETTINGS: [&str; 2] = ["scoreFormat", "rowOrder"];

const EXISTS: Error = Error::Conflict("a list with that name already exists");
const BAD_NAME: Error = Error::Invalid("not a valid list name");

fn kind_key(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Anime => "animeList",
        MediaKind::Manga => "mangaList",
    }
}

/// The custom list names of one kind in `opts`.
pub(super) fn names(opts: &Value, kind: MediaKind) -> Vec<String> {
    opts[kind_key(kind)]["customLists"]
        .as_array()
        .map_or_else(Vec::new, |a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

/// The input object of one kind: every round-trip field as read (a null
/// has nothing to keep and is left out), `customLists` replaced if given.
fn input(opts: &Value, kind: MediaKind, names: Option<&[String]>) -> Value {
    let read = &opts[kind_key(kind)];
    let mut m = Map::new();
    for f in ROUND_TRIP_FIELDS {
        if let Some(v) = read.get(f).filter(|v| !v.is_null()) {
            m.insert(f.into(), v.clone());
        }
    }
    if let Some(n) = names {
        m.insert("customLists".into(), json!(n));
    }
    Value::Object(m)
}

/// The `UpdateUser` that sets `kind`'s names to `names`, both kinds whole.
fn names_write(opts: &Value, kind: MediaKind, names: &[String]) -> PlannedMutation {
    let of = |k| input(opts, k, (k == kind).then_some(names));
    PlannedMutation {
        operation: "UpdateUser".into(),
        document: queries::SET_LIST_OPTIONS.into(),
        variables: json!({ "anime": of(MediaKind::Anime), "manga": of(MediaKind::Manga) }),
    }
}

fn save_write(vars: Map<String, Value>) -> PlannedMutation {
    PlannedMutation {
        operation: "SaveMediaListEntry".into(),
        document: queries::SAVE_ENTRY.into(),
        variables: Value::Object(vars),
    }
}

/// The variables that set an existing entry's lists, by its own id.
fn lists_vars(e: &ListEntry, lists: &[String]) -> Map<String, Value> {
    let mut vars = Map::new();
    if let Some(id) = e.entry_id {
        vars.insert("id".into(), json!(id.0));
    }
    vars.insert("mediaId".into(), json!(e.media.id.0));
    vars.insert("customLists".into(), json!(lists));
    vars
}

fn without(list: &[String], name: &str) -> Vec<String> {
    list.iter().filter(|n| *n != name).cloned().collect()
}

fn as_set(v: &Value) -> Option<BTreeSet<String>> {
    v.as_array().map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

/// Every difference between `before` and `after` other than `kind`'s
/// names becoming `want` (when given) and `touched` names coming or going
/// in a section order.
fn differences(
    before: &Value,
    after: &Value,
    kind: MediaKind,
    want: Option<&[String]>,
    touched: &[&str],
) -> Vec<String> {
    let mut out = Vec::new();
    let keys = |v: &Value| -> BTreeSet<String> {
        v.as_object()
            .map_or_else(BTreeSet::new, |o| o.keys().cloned().collect())
    };
    let top: BTreeSet<String> = keys(before).union(&keys(after)).cloned().collect();
    for k in &top {
        let (b, a) = (&before[k.as_str()], &after[k.as_str()]);
        let changed_kind = [MediaKind::Anime, MediaKind::Manga]
            .into_iter()
            .find(|m| kind_key(*m) == k);
        let Some(this) = changed_kind else {
            if b != a {
                out.push(format!("{k}: {b} -> {a}"));
            }
            continue;
        };
        for f in keys(b).union(&keys(a)) {
            let (bf, af) = (&b[f.as_str()], &a[f.as_str()]);
            let same = match f.as_str() {
                "customLists" if this == kind && want.is_some() => {
                    let want: BTreeSet<String> = want.unwrap_or_default().iter().cloned().collect();
                    as_set(af).unwrap_or_default() == want
                }
                "sectionOrder" if this == kind => {
                    let strip = |v: &Value| -> Vec<Value> {
                        v.as_array().map_or_else(Vec::new, |s| {
                            s.iter()
                                .filter(|x| !touched.iter().any(|t| x.as_str() == Some(t)))
                                .cloned()
                                .collect()
                        })
                    };
                    bf.is_null() == af.is_null() && strip(bf) == strip(af)
                }
                _ => bf == af,
            };
            if !same {
                out.push(format!("{k}.{f}: {bf} -> {af}"));
            }
        }
    }
    out
}

fn unexpected(
    operation: &'static str,
    differences: Vec<String>,
    before: Value,
    after: Value,
) -> Error {
    Error::UnexpectedChange(Box::new(UnexpectedChange {
        operation,
        differences,
        before,
        after,
    }))
}

fn check_options(
    operation: &'static str,
    before: &Value,
    after: &Value,
    kind: MediaKind,
    want: Option<&[String]>,
    touched: &[&str],
) -> Result<(), Error> {
    let d = differences(before, after, kind, want, touched);
    if d.is_empty() {
        Ok(())
    } else {
        Err(unexpected(operation, d, before.clone(), after.clone()))
    }
}

/// The name came back exactly as sent.
fn check_name(now: &[String], sent: &str) -> Result<(), Error> {
    if now.iter().any(|n| n == sent) {
        return Ok(());
    }
    let stored = now.iter().find(|n| same_list_name(n.trim(), sent)).cloned();
    Err(Error::NameAltered {
        sent: sent.to_owned(),
        stored,
    })
}

fn sorted(l: &[String]) -> Vec<String> {
    let mut l = l.to_vec();
    l.sort();
    l
}

/// What of an entry a list write must leave as it was.
fn kept(
    e: &ListEntry,
) -> (
    ListStatus,
    crate::Progress,
    Option<crate::Score>,
    bool,
    &crate::EntryDetails,
) {
    (
        e.status,
        e.progress,
        e.score,
        e.hidden_from_status_lists,
        &e.details,
    )
}

/// A saved entry has exactly `lists` and nothing else of `before` changed.
fn check_saved(
    before: Option<&ListEntry>,
    saved: &ListEntry,
    lists: &[String],
) -> Result<(), Error> {
    let mut d = Vec::new();
    if saved.custom_lists != sorted(lists) {
        d.push(format!(
            "lists: wanted {:?}, the tracker kept {:?}",
            sorted(lists),
            saved.custom_lists
        ));
    }
    if let Some(b) = before
        && kept(b) != kept(saved)
    {
        d.push(format!(
            "work {}: status, progress, score or visibility changed",
            b.media.id.0
        ));
    }
    if d.is_empty() {
        return Ok(());
    }
    let rec = |e: Option<&ListEntry>| json!(e.map(EntryRecord::from));
    Err(unexpected(
        "SaveMediaListEntry",
        d,
        rec(before),
        rec(Some(saved)),
    ))
}

/// After a list delete: every entry is still there, unchanged, with only
/// `name` gone from its lists.
fn check_entries(name: &str, before: &[ListEntry], after: &[ListEntry]) -> Result<(), Error> {
    let mut d = Vec::new();
    for b in before {
        match after.iter().find(|a| a.media.id == b.media.id) {
            None => d.push(format!("work {} is gone from the list", b.media.id.0)),
            Some(a) => {
                if a.custom_lists != sorted(&without(&b.custom_lists, name)) {
                    d.push(format!(
                        "work {}: lists {:?} -> {:?}",
                        b.media.id.0, b.custom_lists, a.custom_lists
                    ));
                }
                if kept(a) != kept(b) {
                    d.push(format!(
                        "work {}: status, progress, score or visibility changed",
                        b.media.id.0
                    ));
                }
            }
        }
    }
    for a in after {
        if !before.iter().any(|b| b.media.id == a.media.id) {
            d.push(format!("work {} appeared in the list", a.media.id.0));
        }
    }
    if d.is_empty() {
        return Ok(());
    }
    let recs = |l: &[ListEntry]| json!(l.iter().map(EntryRecord::from).collect::<Vec<_>>());
    Err(unexpected("DeleteCustomList", d, recs(before), recs(after)))
}

/// A removal must be undoable from a backup. Every field the tracker
/// returns for an entry is backed up, but section scores are read as a map
/// and written as a list in an order that is not documented, so an entry
/// that has them is not removed.
pub(super) fn refuse_unrestorable(e: &ListEntry) -> Result<(), Error> {
    if e.details.has_advanced_scores() {
        return Err(Error::Unsupported(
            "removing an entry with section scores: a backup cannot restore them yet",
        ));
    }
    Ok(())
}

/// A checked create: the state it starts from and the write.
pub(super) struct CreatePlan {
    before: Value,
    names: Vec<String>,
    name: String,
    pub(super) mutation: PlannedMutation,
}

/// A checked delete.
pub(super) struct DeletePlan {
    before: Value,
    entries: Vec<ListEntry>,
    name: String,
    pub(super) mutation: PlannedMutation,
}

/// A checked rename: an optional create, the moves, then a delete.
pub(super) struct RenamePlan {
    pub(super) create: Option<CreatePlan>,
    /// Each entry to move, with its new lists and the write.
    pub(super) moves: Vec<(ListEntry, Vec<String>, PlannedMutation)>,
    /// The delete of the old name, if it still exists.
    pub(super) delete: Option<PlannedMutation>,
    from: Option<String>,
    to: String,
}

/// A checked change of one work's lists.
pub(super) struct SetListsPlan {
    before: Value,
    existing: Option<ListEntry>,
    wanted: Vec<String>,
    pub(super) mutation: PlannedMutation,
}

impl Client {
    /// The user's whole list options, as read now.
    pub(super) fn read_options(&self, token: &AccessToken) -> Result<Value, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            viewer: Option<Owner>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Owner {
            media_list_options: Option<Value>,
        }
        let d: Data = self.run(queries::LIST_OPTIONS, &json!({}), Some(token))?;
        d.viewer
            .ok_or(Error::Unauthorized)?
            .media_list_options
            .filter(Value::is_object)
            .ok_or_else(|| Error::Decode("no list options in the response".into()))
    }

    fn send(&self, token: &AccessToken, m: &PlannedMutation) -> Result<Value, Error> {
        self.run(&m.document, &m.variables, Some(token))
    }

    pub(super) fn plan_create(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        name: &str,
    ) -> Result<CreatePlan, Error> {
        let name = valid_list_name(name).ok_or(BAD_NAME)?;
        // Fresh: the write replaces the whole set, so a list made on the
        // site meanwhile must be in it.
        let before = self.read_options(token)?;
        let mut names = names(&before, kind);
        if names.iter().any(|n| same_list_name(n, name)) {
            return Err(EXISTS);
        }
        names.push(name.to_owned());
        let mutation = names_write(&before, kind, &names);
        Ok(CreatePlan {
            before,
            names,
            name: name.to_owned(),
            mutation,
        })
    }

    pub(super) fn run_create(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        p: &CreatePlan,
    ) -> Result<Vec<String>, Error> {
        self.send(token, &p.mutation)?;
        let after = self.read_options(token)?;
        let now = names(&after, kind);
        check_name(&now, &p.name)?;
        check_options(
            "UpdateUser",
            &p.before,
            &after,
            kind,
            Some(&p.names),
            &[&p.name],
        )?;
        Ok(now)
    }

    pub(super) fn plan_delete(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        name: &str,
    ) -> Result<Option<DeletePlan>, Error> {
        if name.is_empty() {
            return Err(BAD_NAME);
        }
        let before = self.read_options(token)?;
        let now = names(&before, kind);
        if !now.iter().any(|n| n == name) {
            return Ok(None);
        }
        // If the tracker matches names without case, the delete could take
        // the other list too.
        if now.iter().any(|n| n != name && same_list_name(n, name)) {
            return Err(Error::Conflict(
                "another list has the same name in another case",
            ));
        }
        let entries = self.list(token, user, kind)?;
        Ok(Some(DeletePlan {
            before,
            entries,
            name: name.to_owned(),
            mutation: PlannedMutation {
                operation: "DeleteCustomList".into(),
                document: queries::DELETE_CUSTOM_LIST.into(),
                variables: json!({ "name": name, "type": kind_name(kind) }),
            },
        }))
    }

    pub(super) fn run_delete(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        p: &DeletePlan,
    ) -> Result<bool, Error> {
        let d = self.send(token, &p.mutation)?;
        let deleted = d["DeleteCustomList"]["deleted"] == json!(true);
        let after = self.read_options(token)?;
        let want = without(&names(&p.before, kind), &p.name);
        check_options(
            "DeleteCustomList",
            &p.before,
            &after,
            kind,
            Some(&want),
            &[&p.name],
        )?;
        let entries = self.list(token, user, kind)?;
        check_entries(&p.name, &p.entries, &entries)?;
        Ok(deleted)
    }

    pub(super) fn plan_rename(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        from: &str,
        to: &str,
        resume: bool,
    ) -> Result<Option<RenamePlan>, Error> {
        let to = valid_list_name(to).ok_or(BAD_NAME)?;
        if from == to {
            return Ok(None);
        }
        // Add-then-delete would be unsafe for a change of case: if the
        // tracker compares names without case, deleting `from` could
        // delete the new list too.
        if same_list_name(from, to) {
            return Err(Error::Invalid(
                "a rename that only changes case is not supported",
            ));
        }
        // Not a rewrite of the name set: whether the tracker carries the
        // entries over to a renamed name is not documented. Instead: add
        // the new list, put every entry of the old one in it, then delete
        // the old one, whose documented effect is to remove only the list.
        let before = self.read_options(token)?;
        let now = names(&before, kind);
        let has_from = now.iter().any(|n| n == from);
        let has_to = now.iter().any(|n| n == to);
        let name_in_use = now.iter().any(|n| n != from && same_list_name(n, to));
        // Only an exact `to` can be the target of a resume; anything else
        // that matches it in some case is another list.
        if name_in_use && !(resume && has_to) {
            return Err(EXISTS);
        }
        if !has_from && !has_to {
            return Err(Error::NotFound);
        }
        let create = (!has_to).then(|| {
            let mut names = now.clone();
            names.push(to.to_owned());
            CreatePlan {
                mutation: names_write(&before, kind, &names),
                before: before.clone(),
                names,
                name: to.to_owned(),
            }
        });
        let mut moves = Vec::new();
        if has_from {
            for e in self.list(token, user, kind)? {
                let inside = |n: &str| e.custom_lists.iter().any(|l| l == n);
                if inside(from) && !inside(to) {
                    let mut lists = e.custom_lists.clone();
                    lists.push(to.to_owned());
                    let m = save_write(lists_vars(&e, &lists));
                    moves.push((e, lists, m));
                }
            }
        }
        let delete = has_from.then(|| PlannedMutation {
            operation: "DeleteCustomList".into(),
            document: queries::DELETE_CUSTOM_LIST.into(),
            variables: json!({ "name": from, "type": kind_name(kind) }),
        });
        Ok(Some(RenamePlan {
            create,
            moves,
            delete,
            from: has_from.then(|| from.to_owned()),
            to: to.to_owned(),
        }))
    }

    pub(super) fn run_rename(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        p: &RenamePlan,
    ) -> Result<Vec<String>, Error> {
        if let Some(c) = &p.create {
            self.run_create(token, kind, c)?;
        }
        if p.moves.is_empty() && p.from.is_none() {
            return Ok(names(&self.read_options(token)?, kind));
        }
        let mid = self.read_options(token)?;
        for (e, lists, m) in &p.moves {
            let saved = saved_entry(kind, self.send(token, m)?)?;
            check_saved(Some(e), &saved, lists)?;
        }
        if !p.moves.is_empty() {
            let post = self.read_options(token)?;
            check_options("SaveMediaListEntry", &mid, &post, kind, None, &[])?;
        }
        if let Some(from) = &p.from {
            // Planned again, fresh, with its own checks.
            if let Some(d) = self.plan_delete(token, user, kind, from)? {
                self.run_delete(token, user, kind, &d)?;
            }
        }
        let now = names(&self.read_options(token)?, kind);
        check_name(&now, &p.to)?;
        Ok(now)
    }

    pub(super) fn plan_set_lists(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
        lists: &[String],
    ) -> Result<SetListsPlan, Error> {
        let mut wanted: Vec<String> = Vec::new();
        for l in lists {
            let n = valid_list_name(l).ok_or(BAD_NAME)?;
            if wanted.iter().any(|w| same_list_name(w, n)) {
                return Err(Error::Invalid("the same list is named twice"));
            }
            wanted.push(n.to_owned());
        }
        let before = self.read_options(token)?;
        let known = names(&before, kind);
        // Never make a list as a side effect of an entry write.
        if !wanted.iter().all(|w| known.contains(w)) {
            return Err(Error::NotFound);
        }
        let existing = self.entry(token, user, kind, media)?;
        let vars = if let Some(e) = &existing {
            lists_vars(e, &wanted)
        } else {
            // Not in the list yet: added as planned.
            let mut vars = Map::new();
            vars.insert("mediaId".into(), json!(media.0));
            vars.insert("status".into(), json!(status_name(ListStatus::Planning)));
            vars.insert("customLists".into(), json!(wanted));
            vars
        };
        Ok(SetListsPlan {
            before,
            existing,
            wanted,
            mutation: save_write(vars),
        })
    }

    pub(super) fn run_set_lists(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        p: &SetListsPlan,
    ) -> Result<ListEntry, Error> {
        let saved = saved_entry(kind, self.send(token, &p.mutation)?)?;
        check_saved(p.existing.as_ref(), &saved, &p.wanted)?;
        let after = self.read_options(token)?;
        check_options("SaveMediaListEntry", &p.before, &after, kind, None, &[])?;
        Ok(saved)
    }

    /// The mutations `op` would send, after the same reads and checks.
    pub(super) fn plan_op(
        &self,
        token: &AccessToken,
        user: UserId,
        op: &crate::ListOp,
    ) -> Result<Vec<PlannedMutation>, Error> {
        use crate::ListOp as Op;
        Ok(match op {
            Op::CreateList { kind, name } => vec![self.plan_create(token, *kind, name)?.mutation],
            Op::DeleteList { kind, name } => self
                .plan_delete(token, user, *kind, name)?
                .map(|p| p.mutation)
                .into_iter()
                .collect(),
            Op::RenameList {
                kind,
                from,
                to,
                resume,
            } => match self.plan_rename(token, user, *kind, from, to, *resume)? {
                None => vec![],
                Some(p) => p
                    .create
                    .map(|c| c.mutation)
                    .into_iter()
                    .chain(p.moves.into_iter().map(|(_, _, m)| m))
                    .chain(p.delete)
                    .collect(),
            },
            Op::SetEntryLists { kind, media, lists } => {
                vec![
                    self.plan_set_lists(token, user, *kind, *media, lists)?
                        .mutation,
                ]
            }
            Op::RemoveEntry { kind, media } => match self.entry(token, user, *kind, *media)? {
                None => vec![],
                Some(e) => {
                    refuse_unrestorable(&e)?;
                    let id = e
                        .entry_id
                        .ok_or_else(|| Error::Decode("the entry has no id".into()))?;
                    vec![PlannedMutation {
                        operation: "DeleteMediaListEntry".into(),
                        document: queries::DELETE_ENTRY.into(),
                        variables: json!({ "id": id.0 }),
                    }]
                }
            },
        })
    }
}
