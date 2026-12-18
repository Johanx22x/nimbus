// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Changes to the structure of the user's lists, made as safely as the
//! tracker allows.
//!
//! [`ListEditor`] is how the app changes lists: before the first change in
//! a process it writes a backup ([`backup`](mod@crate::backup)), and it can show the
//! exact mutations of a change without sending them
//! ([`ListEditor::dry_run`]). The adapter itself reads fresh state right
//! before each write, checks after it that nothing else changed, and stops
//! with [`Error::UnexpectedChange`] or [`Error::NameAltered`] if something
//! did.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use serde::Serialize;

use crate::{AccessToken, Error, ListEntry, MediaKind, RemoteId, Tracker, UserId, backup};

/// One change to the structure of the user's lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListOp {
    /// Make a custom list.
    CreateList {
        /// Anime or manga.
        kind: MediaKind,
        /// Its name.
        name: String,
    },
    /// Rename a custom list, keeping its entries.
    RenameList {
        /// Anime or manga.
        kind: MediaKind,
        /// The current name.
        from: String,
        /// The new name.
        to: String,
        /// Finish a rename that stopped half way.
        resume: bool,
    },
    /// Delete a custom list; its entries stay in the user's list.
    DeleteList {
        /// Anime or manga.
        kind: MediaKind,
        /// Its name.
        name: String,
    },
    /// Set the custom lists a work is in.
    SetEntryLists {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
        /// The lists, by name.
        lists: Vec<String>,
    },
    /// Remove a work from the user's list.
    RemoveEntry {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
    },
}

/// A mutation that would be sent: the document and its variables. Never
/// holds the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedMutation {
    /// The mutation's root field, e.g. `UpdateUser`.
    pub operation: String,
    /// The GraphQL document, or the adapter's equivalent.
    pub document: String,
    /// The variables, exactly as they would be sent.
    pub variables: serde_json::Value,
}

/// What a change returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// The list names of the kind, as the tracker now has them.
    Names(Vec<String>),
    /// Whether a delete or removal found something to remove.
    Removed(bool),
    /// The entry as the tracker now has it.
    Entry(Box<ListEntry>),
}

/// Backups already made in this process, by tracker, user and folder.
static BACKED_UP: Mutex<Option<HashSet<(String, u64, PathBuf)>>> = Mutex::new(None);

/// Applies [`ListOp`]s for one user, with a backup before the first one in
/// the process.
pub struct ListEditor<'a> {
    tracker: &'a dyn Tracker,
    token: &'a AccessToken,
    user: UserId,
    backup_dir: PathBuf,
}

impl<'a> ListEditor<'a> {
    /// An editor that keeps its backups in `backup_dir`, e.g.
    /// [`backup::default_dir`].
    #[must_use]
    pub fn new(
        tracker: &'a dyn Tracker,
        token: &'a AccessToken,
        user: UserId,
        backup_dir: &Path,
    ) -> Self {
        Self {
            tracker,
            token,
            user,
            backup_dir: backup_dir.to_owned(),
        }
    }

    /// The mutations `op` would send, after the same reads and checks as
    /// [`apply`](Self::apply), without sending any.
    ///
    /// # Errors
    ///
    /// What `op` would fail with before writing.
    pub fn dry_run(&self, op: &ListOp) -> Result<Vec<PlannedMutation>, Error> {
        self.tracker.dry_run(self.token, self.user, op)
    }

    /// Writes the backup unless this process already wrote one for this
    /// tracker, user and folder. Returns the file when it wrote one.
    ///
    /// # Errors
    ///
    /// [`Error::Backup`] when reading or writing the backup fails.
    pub fn ensure_backup(&self) -> Result<Option<PathBuf>, Error> {
        let key = (
            self.tracker.id().to_owned(),
            self.user.0,
            self.backup_dir.clone(),
        );
        let mut done = BACKED_UP.lock().unwrap_or_else(PoisonError::into_inner);
        if done.as_ref().is_some_and(|d| d.contains(&key)) {
            return Ok(None);
        }
        let path = backup::export(self.tracker, self.token, self.user, &self.backup_dir)?;
        done.get_or_insert_with(HashSet::new).insert(key);
        Ok(Some(path))
    }

    /// Backs up if needed, then applies `op`.
    ///
    /// # Errors
    ///
    /// [`Error::Backup`] (and nothing is written), or the errors of the
    /// matching [`Tracker`] call.
    pub fn apply(&self, op: &ListOp) -> Result<Applied, Error> {
        self.ensure_backup()?;
        let (t, token, user) = (self.tracker, self.token, self.user);
        Ok(match op {
            ListOp::CreateList { kind, name } => {
                Applied::Names(t.create_custom_list(token, *kind, name)?)
            }
            ListOp::RenameList {
                kind,
                from,
                to,
                resume,
            } => Applied::Names(t.rename_custom_list(token, user, *kind, from, to, *resume)?),
            ListOp::DeleteList { kind, name } => {
                Applied::Removed(t.delete_custom_list(token, user, *kind, name)?)
            }
            ListOp::SetEntryLists { kind, media, lists } => Applied::Entry(Box::new(
                t.set_entry_lists(token, user, *kind, *media, lists)?,
            )),
            ListOp::RemoveEntry { kind, media } => {
                Applied::Removed(t.remove_entry(token, user, *kind, *media)?)
            }
        })
    }
}
