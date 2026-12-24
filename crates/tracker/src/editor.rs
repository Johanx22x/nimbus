// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
    cell::Cell,
    collections::HashMap,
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
/// Tracker id, user and folder.
type BackupKey = (String, u64, PathBuf);

static BACKED_UP: Mutex<Option<HashMap<BackupKey, PathBuf>>> = Mutex::new(None);

/// Applies [`ListOp`]s for one user, with a backup before the first one in
/// the process. Every call first checks that the token is the user's.
pub struct ListEditor<'a> {
    tracker: &'a dyn Tracker,
    token: &'a AccessToken,
    user: UserId,
    backup_dir: PathBuf,
    owner_checked: Cell<bool>,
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
            owner_checked: Cell::new(false),
        }
    }

    /// The token must belong to `user`, or the backup and the writes would
    /// be of another account. Asked once per editor.
    fn check_owner(&self) -> Result<(), Error> {
        if self.owner_checked.get() {
            return Ok(());
        }
        let owner = self.tracker.viewer(self.token)?.id;
        if owner != self.user {
            return Err(Error::WrongAccount {
                expected: self.user.0,
                token_owner: owner.0,
            });
        }
        self.owner_checked.set(true);
        Ok(())
    }

    /// The mutations `op` would send, after the same reads and checks as
    /// [`apply`](Self::apply), without sending any.
    ///
    /// # Errors
    ///
    /// [`Error::WrongAccount`], or what `op` would fail with before
    /// writing.
    pub fn dry_run(&self, op: &ListOp) -> Result<Vec<PlannedMutation>, Error> {
        self.check_owner()?;
        self.tracker.dry_run(self.token, self.user, op)
    }

    fn key(&self) -> BackupKey {
        (
            self.tracker.id().to_owned(),
            self.user.0,
            self.backup_dir.clone(),
        )
    }

    /// Writes a backup and records it as this session's.
    fn backup_now(&self) -> Result<PathBuf, Error> {
        let path = backup::export(self.tracker, self.token, self.user, &self.backup_dir)?;
        if !path.is_file() {
            return Err(Error::Backup(format!(
                "{} is gone after writing",
                path.display()
            )));
        }
        BACKED_UP
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(HashMap::new)
            .insert(self.key(), path.clone());
        Ok(path)
    }

    /// Writes the backup unless this process already wrote one for this
    /// tracker, user and folder that is still there. Returns the file when
    /// it wrote one.
    ///
    /// # Errors
    ///
    /// [`Error::WrongAccount`] when the token is not the user's;
    /// [`Error::Backup`] when reading or writing the backup fails.
    pub fn ensure_backup(&self) -> Result<Option<PathBuf>, Error> {
        self.check_owner()?;
        if self.session_backup().is_some() {
            return Ok(None);
        }
        self.backup_now().map(Some)
    }

    /// This session's backup, if it still exists.
    fn session_backup(&self) -> Option<PathBuf> {
        let done = BACKED_UP.lock().unwrap_or_else(PoisonError::into_inner);
        done.as_ref()
            .and_then(|d| d.get(&self.key()))
            .filter(|p| p.is_file())
            .cloned()
    }

    /// Before a removal: the entry must be in a backup, so it can be
    /// brought back. One added since the session's backup gets a new one.
    fn ensure_entry_backed_up(&self, kind: MediaKind, media: RemoteId) -> Result<(), Error> {
        let has = |p: &Path| {
            backup::read(p).is_ok_and(|b| {
                b.kinds
                    .iter()
                    .any(|k| k.kind == kind && k.entries.iter().any(|e| e.media_id == media.0))
            })
        };
        if self.session_backup().is_some_and(|p| has(&p)) {
            return Ok(());
        }
        self.backup_now().map(drop)
    }

    /// Backs up if needed, then applies `op`.
    ///
    /// # Errors
    ///
    /// [`Error::WrongAccount`] or [`Error::Backup`] (and nothing is
    /// written), or the errors of the matching [`Tracker`] call.
    pub fn apply(&self, op: &ListOp) -> Result<Applied, Error> {
        self.ensure_backup()?;
        if let ListOp::RemoveEntry { kind, media } = op {
            self.ensure_entry_backed_up(*kind, *media)?;
        }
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
