// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Torrent downloads and their files (ADR 0020).
//!
//! The store keeps what a restart needs: the torrent, which files were
//! selected, where the download is in its life, and where each finished
//! file was placed. Storage never touches the files themselves; the
//! download service does, and records here what it did.
//!
//! Rules kept here, whatever the caller does:
//!
//! - One live download per info hash. Adding a torrent that is already
//!   there changes nothing and hands back the existing download. Adding
//!   one whose download was removed, but not purged yet, starts a new
//!   download: the removed row keeps its records (its placed files, and
//!   whether to delete them) until its cleanup is done, exactly as if the
//!   torrent had not been added again. Both use the same engine folder,
//!   `.engine/<info hash>`: the download service finishes deleting the
//!   removed one's engine folder before it starts the new one.
//! - `downloaded` and `uploaded` count bytes over the download's whole
//!   life, and never go down: a lower total, as an engine that restarted
//!   its own count would report, is ignored.
//! - A removed download is final. It keeps its row until the engine
//!   folder, and the placed files if the user asked, are deleted; then
//!   [`Store::download_purge`] drops it.
//! - Placement records its intent first: the path it is about to
//!   create ([`Store::download_intend_placement`]), then copies the file,
//!   then confirms ([`Store::download_mark_file`]). A crash in between
//!   leaves the intent, which the next start reconciles: a file at that
//!   path that is the engine's copy (same size and content hash) is
//!   confirmed, otherwise the intent is dropped and the file left alone.
//! - A file that was placed keeps its record, unchanged, until its
//!   download is removed: its status cannot change and the file list can
//!   no longer be replaced. The schema enforces it as well.
//! - A managed folder may also hold the user's own files, so the placed
//!   paths are the only record of what Teno put there. No two files of
//!   the same kind, in any download, removed ones included, record the
//!   same intended or placed path (a unique index), so deleting one
//!   download's library copy can never take a file another one placed.
//!   Paths are compared as exact bytes, which is what Linux file names
//!   are; see the schema notes for case-insensitive file systems.
//! - The work folders Teno created are recorded
//!   ([`Store::download_folder_created`]), so removal can tell them from
//!   the user's: it may delete a work folder only if it is recorded and
//!   empty.

use std::path::{Path, PathBuf};

use domain::download::{
    Download, DownloadFile, DownloadSource, DownloadState, DownloadTarget, FileStatus, InfoHash,
    MAX_ERROR_LEN, MAX_FEED_ID_LEN, MAX_FILES, MAX_MAGNET_LEN, MAX_NAME_LEN, MAX_TORRENT_BYTES,
    NewDownload, NewFile, PlacedFile, Placement, VolumeRange,
};
use domain::ids::{DownloadId, WorkId};
use domain::library::{MediaKind, Number};
use domain::time::Timestamp;
use domain::tracker::{RemoteId, TrackerKey};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::codec::{
    blob_to_path, hash_from_blob, normalize_folder, normalize_relative, path_to_blob,
    size_from_sql, size_to_sql, to_u32,
};
use crate::error::{Error, Result};
use crate::store::Store;
use crate::tracker::require_work;

/// What [`Store::download_add`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Added {
    /// The live download with that info hash.
    pub id: DownloadId,
    /// `false` if a live one was already there, and nothing changed.
    pub created: bool,
}

const COLUMNS: &str =
    "id, info_hash, kind, name, magnet, torrent IS NOT NULL, feed_id, release_title,
     tracker, remote_id, work_id, state, error, selected_bytes, downloaded, uploaded, added_at,
     completed_at, seed_until, delete_library_copy, work_title, library_root, link_conflict";

impl Store {
    /// Adds a download in [`DownloadState::Metadata`] when it came from a
    /// magnet link, or [`DownloadState::Queued`] when it came with its
    /// torrent, with `files` as its file list (empty until a magnet's
    /// metadata arrives; see [`Store::download_set_files`]).
    ///
    /// A name or release title over [`MAX_NAME_LEN`] characters is cut to
    /// it, on a character boundary: a feed may carry titles of up to
    /// 4 KiB, and refusing the download for a long title would help no
    /// one.
    ///
    /// A removed download of the same torrent that was not purged yet
    /// stays as it is, with its own records, and a new download starts.
    ///
    /// # Errors
    ///
    /// - [`Error::Invalid`] if a field is empty, too long (other than the
    ///   two texts above) or holds control characters, or the file list
    ///   breaks the rules of [`Store::download_set_files`].
    /// - [`Error::NotFound`] if `new.work` does not exist.
    pub fn download_add(&self, new: &NewDownload, files: Vec<NewFile>) -> Result<Added> {
        let mut new = new.clone();
        new.name = cut_text(&new.name);
        new.release_title = cut_text(&new.release_title);
        new.work_title = new.work_title.as_deref().map(cut_text);
        check_text("name", &new.name)?;
        check_text("release title", &new.release_title)?;
        if let Some(title) = &new.work_title {
            check_text("work title", title)?;
        }
        if let Some(feed) = &new.feed
            && (feed.is_empty() || feed.len() > MAX_FEED_ID_LEN)
        {
            return Err(Error::Invalid(format!(
                "a feed id has 1 to {MAX_FEED_ID_LEN} bytes"
            )));
        }
        let (torrent, magnet, state) = match &new.source {
            DownloadSource::Torrent(bytes) => {
                check_torrent(bytes)?;
                (Some(bytes.clone()), None, DownloadState::Queued)
            }
            DownloadSource::Magnet(link) => {
                if link.is_empty() || link.len() > MAX_MAGNET_LEN {
                    return Err(Error::Invalid(format!(
                        "a magnet link has 1 to {MAX_MAGNET_LEN} bytes"
                    )));
                }
                (None, Some(link.clone()), DownloadState::Metadata)
            }
        };
        let files = check_files(files)?;
        self.write(move |tx| {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM downloads WHERE info_hash = ?1 AND state != 'removed'",
                    [new.info_hash.as_bytes()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(Added {
                    id: DownloadId::from_raw(id),
                    created: false,
                });
            }
            if let Some(work) = new.work {
                require_work(tx, work)?;
            }
            let (tracker, remote) = match &new.target {
                Some(t) => (Some(t.tracker.as_str()), Some(t.remote_id.as_str())),
                None => (None, None),
            };
            let id: i64 = tx.query_row(
                "INSERT INTO downloads (info_hash, kind, name, torrent, magnet, feed_id, release_title,
                                        tracker, remote_id, work_id, state, added_at, work_title)
                     VALUES (?1, ?12, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?13) RETURNING id",
                params![
                    new.info_hash.as_bytes(),
                    new.name,
                    torrent,
                    magnet,
                    new.feed,
                    new.release_title,
                    tracker,
                    remote,
                    new.work.map(WorkId::raw),
                    state.as_str(),
                    new.added_at.as_millis(),
                    new.kind.as_str(),
                    new.work_title,
                ],
                |r| r.get(0),
            )?;
            let id = DownloadId::from_raw(id);
            insert_files(tx, id, &files)?;
            Ok(Added { id, created: true })
        })
    }

    /// One download, if it exists.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn download(&self, id: DownloadId) -> Result<Option<Download>> {
        self.read(|tx| {
            tx.query_row(
                &format!("SELECT {COLUMNS} FROM downloads WHERE id = ?1"),
                [id.raw()],
                raw_download,
            )
            .optional()?
            .map(RawDownload::into_download)
            .transpose()
        })
    }

    /// Every download, removed ones included, oldest first.
    ///
    /// # Errors
    ///
    /// As [`Store::download`].
    pub fn downloads(&self) -> Result<Vec<Download>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(&format!(
                "SELECT {COLUMNS} FROM downloads ORDER BY added_at, id"
            ))?;
            let raws = stmt
                .query_map([], raw_download)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            raws.into_iter().map(RawDownload::into_download).collect()
        })
    }

    /// The stored torrent of a download, if it has one yet.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the download does not exist.
    pub fn download_torrent(&self, id: DownloadId) -> Result<Option<Vec<u8>>> {
        self.read(|tx| {
            tx.query_row(
                "SELECT torrent FROM downloads WHERE id = ?1",
                [id.raw()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| not_found(id))
        })
    }

    /// Stores the torrent of a download, as when a magnet's metadata
    /// arrives.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the torrent is empty or over
    /// [`MAX_TORRENT_BYTES`], or the download was removed;
    /// [`Error::NotFound`] if it does not exist.
    pub fn download_set_torrent(&self, id: DownloadId, torrent: Vec<u8>) -> Result<()> {
        check_torrent(&torrent)?;
        self.write(move |tx| {
            live_state(tx, id)?;
            tx.execute(
                "UPDATE downloads SET torrent = ?2 WHERE id = ?1",
                params![id.raw(), torrent],
            )?;
            Ok(())
        })
    }

    /// Replaces the file list of a download, and sets its selected bytes
    /// to the sum of the selected files. Selected files start
    /// [`FileStatus::Pending`], the others [`FileStatus::Skipped`].
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the list has more than [`MAX_FILES`] files,
    /// the same index or path twice, or a path that is absolute, empty or
    /// holds `..`; if a file of the download was already placed; or if the
    /// download was removed. [`Error::NotFound`] if it does not exist.
    pub fn download_set_files(&self, id: DownloadId, files: Vec<NewFile>) -> Result<()> {
        let files = check_files(files)?;
        self.write(move |tx| {
            live_state(tx, id)?;
            let placed: i64 = tx.query_row(
                "SELECT count(*) FROM download_files WHERE download_id = ?1 AND status = 'placed'",
                [id.raw()],
                |r| r.get(0),
            )?;
            if placed > 0 {
                return Err(Error::Invalid(
                    "the files of a download cannot change once one was placed".into(),
                ));
            }
            tx.execute(
                "DELETE FROM download_files WHERE download_id = ?1",
                [id.raw()],
            )?;
            insert_files(tx, id, &files)
        })
    }

    /// The files of a download, by index.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn download_files(&self, id: DownloadId) -> Result<Vec<DownloadFile>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT file_index, rel_path, size, selected, volume_from, volume_to, status,
                        intent_path, placed_path, placed_modified, placed_hash
                 FROM download_files WHERE download_id = ?1 ORDER BY file_index",
            )?;
            let raws = stmt
                .query_map([id.raw()], |r| {
                    Ok(RawFile {
                        index: r.get(0)?,
                        rel_path: r.get(1)?,
                        size: r.get(2)?,
                        selected: r.get(3)?,
                        volume_from: r.get(4)?,
                        volume_to: r.get(5)?,
                        status: r.get(6)?,
                        intent: r.get(7)?,
                        placed_path: r.get(8)?,
                        placed_modified: r.get(9)?,
                        placed_hash: r.get(10)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            raws.into_iter().map(RawFile::into_file).collect()
        })
    }

    /// Moves a download to `state`. `error` is the reason, required for
    /// [`DownloadState::Failed`] and refused for any other state; it is
    /// cut to [`MAX_ERROR_LEN`] characters. The first time a download
    /// becomes complete ([`DownloadState::is_complete`]), its completion
    /// time is set to `at`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a missing or unexpected error, for
    /// [`DownloadState::Removed`] (use [`Store::download_remove`]), or if
    /// the download was removed. [`Error::NotFound`] if it does not exist.
    pub fn download_set_state(
        &self,
        id: DownloadId,
        state: DownloadState,
        error: Option<&str>,
        at: Timestamp,
    ) -> Result<()> {
        if state == DownloadState::Removed {
            return Err(Error::Invalid(
                "a download is removed with download_remove".into(),
            ));
        }
        let error = match (state, error) {
            (DownloadState::Failed, Some(e)) if !e.trim().is_empty() => {
                Some(e.chars().take(MAX_ERROR_LEN).collect::<String>())
            }
            (DownloadState::Failed, _) => {
                return Err(Error::Invalid("a failed download needs a reason".into()));
            }
            (_, None) => None,
            (_, Some(_)) => {
                return Err(Error::Invalid("only a failed download has an error".into()));
            }
        };
        self.write(move |tx| {
            live_state(tx, id)?;
            tx.execute(
                "UPDATE downloads SET state = ?2, error = ?3,
                     completed_at = CASE WHEN ?4 AND completed_at IS NULL THEN ?5
                                         ELSE completed_at END
                 WHERE id = ?1",
                params![
                    id.raw(),
                    state.as_str(),
                    error,
                    state.is_complete(),
                    at.as_millis()
                ],
            )?;
            Ok(())
        })
    }

    /// Records the bytes a download has received and sent over its whole
    /// life. Each counter keeps the larger of its stored value and the
    /// new one, so it never goes down. A removed download keeps its last
    /// counts.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a count beyond what SQLite stores, or if
    /// the download was removed; [`Error::NotFound`] if it does not exist.
    pub fn download_record_transfer(
        &self,
        id: DownloadId,
        downloaded: u64,
        uploaded: u64,
    ) -> Result<()> {
        let downloaded = size_to_sql(downloaded)?;
        let uploaded = size_to_sql(uploaded)?;
        self.write(move |tx| {
            live_state(tx, id)?;
            tx.execute(
                "UPDATE downloads SET downloaded = max(downloaded, ?2),
                                      uploaded = max(uploaded, ?3)
                 WHERE id = ?1",
                params![id.raw(), downloaded, uploaded],
            )?;
            Ok(())
        })
    }

    /// Sets, or clears, when seeding stops under the seeding policy
    /// (planned as ADR 0019, not written yet).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed;
    /// [`Error::NotFound`] if it does not exist.
    pub fn download_set_seed_until(&self, id: DownloadId, until: Option<Timestamp>) -> Result<()> {
        self.write(move |tx| {
            live_state(tx, id)?;
            tx.execute(
                "UPDATE downloads SET seed_until = ?2 WHERE id = ?1",
                params![id.raw(), until.map(Timestamp::as_millis)],
            )?;
            Ok(())
        })
    }

    /// Sets, or clears, the download's link conflict
    /// ([`Download::link_conflict`]).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed;
    /// [`Error::NotFound`] if it does not exist.
    pub fn download_set_link_conflict(&self, id: DownloadId, conflict: bool) -> Result<()> {
        self.write(move |tx| {
            live_state(tx, id)?;
            tx.execute(
                "UPDATE downloads SET link_conflict = ?2 WHERE id = ?1",
                params![id.raw(), conflict],
            )?;
            Ok(())
        })
    }

    /// Records the local work a download's files went to.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed;
    /// [`Error::NotFound`] if it or the work does not exist.
    pub fn download_set_work(&self, id: DownloadId, work: WorkId) -> Result<()> {
        self.write(move |tx| {
            live_state(tx, id)?;
            require_work(tx, work)?;
            tx.execute(
                "UPDATE downloads SET work_id = ?2 WHERE id = ?1",
                params![id.raw(), work.raw()],
            )?;
            Ok(())
        })
    }

    /// Records the path placement is about to create for the selected,
    /// pending file `index`, relative to the managed folder of the
    /// download's kind, before it links or copies the file there. Calling
    /// it again replaces the intent, as after a name clash.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the file is not pending (skipped, placed or
    /// unreadable), the path is not relative or holds `..`, another file
    /// of the same kind already holds that path (as an intent or placed),
    /// or the download was removed; [`Error::NotFound`] if the download or
    /// the file does not exist.
    pub fn download_intend_placement(&self, id: DownloadId, index: u32, path: &Path) -> Result<()> {
        let path = path_to_blob(&normalize_relative(path)?);
        self.write(move |tx| {
            live_state(tx, id)?;
            let current = file_state(tx, id, index)?;
            if current.status != FileStatus::Pending {
                return Err(Error::Invalid(format!(
                    "file {index} of {id} is {}, not pending",
                    current.status.as_str()
                )));
            }
            if path_taken(tx, id, index, &path)? {
                return Err(taken());
            }
            tx.execute(
                "UPDATE download_files SET intent_path = ?3
                 WHERE download_id = ?1 AND file_index = ?2",
                params![id.raw(), index, path],
            )?;
            Ok(())
        })
    }

    /// Drops the intent of a pending file, as when the next start finds
    /// nothing of ours at the intended path. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed;
    /// [`Error::NotFound`] if the download or the file does not exist.
    pub fn download_drop_intent(&self, id: DownloadId, index: u32) -> Result<bool> {
        self.write(move |tx| {
            live_state(tx, id)?;
            let current = file_state(tx, id, index)?;
            if current.intent.is_none() {
                return Ok(false);
            }
            tx.execute(
                "UPDATE download_files SET intent_path = NULL
                 WHERE download_id = ?1 AND file_index = ?2",
                params![id.raw(), index],
            )?;
            Ok(true)
        })
    }

    /// Records what placement did with the selected, pending file
    /// `index`. [`Placement::Placed`] confirms the file's intent: its path
    /// must be the one [`Store::download_intend_placement`] recorded.
    /// A placed file is final: recording the same placement again is
    /// harmless, any other change is refused.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the file was not selected, was already placed
    /// (differently) or found unreadable, a placed path is not the
    /// recorded intent, or the download was removed; [`Error::NotFound`]
    /// if the download or the file does not exist.
    pub fn download_mark_file(
        &self,
        id: DownloadId,
        index: u32,
        placement: Placement,
    ) -> Result<()> {
        let placed = match placement {
            Placement::Placed(p) => Some((
                path_to_blob(&normalize_relative(&p.path)?),
                p.modified.as_millis(),
                p.hash.as_bytes().to_vec(),
            )),
            Placement::Unreadable => None,
        };
        self.write(move |tx| {
            live_state(tx, id)?;
            let current = file_state(tx, id, index)?;
            match (current.status, &placed) {
                (FileStatus::Skipped, _) => Err(Error::Invalid(format!(
                    "file {index} of {id} was not selected"
                ))),
                (FileStatus::Placed, Some(new)) if current.placed.as_ref() == Some(new) => Ok(()),
                (FileStatus::Placed, _) => Err(Error::Invalid(format!(
                    "file {index} of {id} was placed, and its record stays as it is"
                ))),
                (FileStatus::Unreadable, None) => Ok(()),
                (FileStatus::Unreadable, Some(_)) => Err(Error::Invalid(format!(
                    "file {index} of {id} was found unreadable"
                ))),
                (FileStatus::Pending, None) => {
                    tx.execute(
                        "UPDATE download_files SET status = 'unreadable', intent_path = NULL
                         WHERE download_id = ?1 AND file_index = ?2",
                        params![id.raw(), index],
                    )?;
                    Ok(())
                }
                (FileStatus::Pending, Some((path, modified, hash))) => {
                    if current.intent.as_ref() != Some(path) {
                        return Err(Error::Invalid(format!(
                            "file {index} of {id} was placed at a path it did not record first"
                        )));
                    }
                    tx.execute(
                        "UPDATE download_files SET status = 'placed', intent_path = NULL,
                             placed_path = ?3, placed_modified = ?4, placed_hash = ?5
                         WHERE download_id = ?1 AND file_index = ?2",
                        params![id.raw(), index, path, modified, hash],
                    )?;
                    Ok(())
                }
            }
        })
    }

    /// Records the managed folder download `id` places into, `root`
    /// (absolute), unless one is recorded: once set, it never changes,
    /// since every placed path is read against it. Returns the recorded
    /// root. Call it before the first file is placed.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `root` is not absolute or holds `..`, or the
    /// download was removed; [`Error::NotFound`] if it does not exist.
    pub fn download_set_library_root(&self, id: DownloadId, root: &Path) -> Result<PathBuf> {
        let root = path_to_blob(&normalize_folder(root)?);
        self.write(move |tx| {
            live_state(tx, id)?;
            tx.execute(
                "UPDATE downloads SET library_root = ?2 WHERE id = ?1 AND library_root IS NULL",
                params![id.raw(), root],
            )?;
            let stored: Vec<u8> = tx.query_row(
                "SELECT library_root FROM downloads WHERE id = ?1",
                [id.raw()],
                |r| r.get(0),
            )?;
            Ok(blob_to_path(stored))
        })
    }

    /// Records that Teno created the work folder `path`, relative to the
    /// managed folder `root` of `kind`. Call it right after creating the
    /// folder, and never for one that was already there: a crash in
    /// between then leaves at worst an empty folder Teno will not remove,
    /// never a folder of the user's that Teno would. Recording it again
    /// keeps the first time.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `root` is not absolute, or the path is not
    /// relative, or either holds `..`.
    pub fn download_folder_created(
        &self,
        kind: MediaKind,
        root: &Path,
        path: &Path,
        at: Timestamp,
    ) -> Result<()> {
        let root = path_to_blob(&normalize_folder(root)?);
        let path = path_to_blob(&normalize_relative(path)?);
        self.write(move |tx| {
            tx.execute(
                "INSERT INTO download_folders (kind, root, path, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT DO NOTHING",
                params![kind.as_str(), root, path, at.as_millis()],
            )?;
            Ok(())
        })
    }

    /// The work folders Teno created in the managed folder `root` of
    /// `kind`, in byte order.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `root` is not absolute or holds `..`.
    pub fn download_folders_created(&self, kind: MediaKind, root: &Path) -> Result<Vec<PathBuf>> {
        let root = path_to_blob(&normalize_folder(root)?);
        self.read(move |tx| {
            let mut stmt = tx.prepare(
                "SELECT path FROM download_folders WHERE kind = ?1 AND root = ?2 ORDER BY path",
            )?;
            let paths = stmt
                .query_map(params![kind.as_str(), root], |r| r.get::<_, Vec<u8>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(paths.into_iter().map(blob_to_path).collect())
        })
    }

    /// Forgets a work folder Teno created in `root`, once it was removed
    /// (or the user took it over). Returns whether it was recorded.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `root` is not absolute, or the path is not
    /// relative, or either holds `..`.
    pub fn download_folder_forget(
        &self,
        kind: MediaKind,
        root: &Path,
        path: &Path,
    ) -> Result<bool> {
        let root = path_to_blob(&normalize_folder(root)?);
        let path = path_to_blob(&normalize_relative(path)?);
        self.write(move |tx| {
            let gone = tx.execute(
                "DELETE FROM download_folders WHERE kind = ?1 AND root = ?2 AND path = ?3",
                params![kind.as_str(), root, path],
            )?;
            Ok(gone > 0)
        })
    }

    /// Marks a download removed by the user, and records whether its
    /// placed files go too. Nothing is deleted yet: the service deletes
    /// the engine folder (and the placed files, when asked), then calls
    /// [`Store::download_purge`]. Removing a removed download again keeps
    /// the first choice, unless this one also deletes the library copy.
    ///
    /// With the library copy deleted, the service deletes each placed
    /// path only if the file there still has the recorded size,
    /// modification time and content hash, and then each recorded work
    /// folder ([`Store::download_folders_created`]) that is left empty.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the download does not exist.
    pub fn download_remove(&self, id: DownloadId, delete_library_copy: bool) -> Result<()> {
        self.write(move |tx| {
            let updated = tx.execute(
                "UPDATE downloads SET state = 'removed', error = NULL,
                     delete_library_copy = max(delete_library_copy, ?2)
                 WHERE id = ?1",
                params![id.raw(), delete_library_copy],
            )?;
            if updated == 0 {
                return Err(not_found(id));
            }
            Ok(())
        })
    }

    /// Drops a removed download and its files' records. Returns whether
    /// it was there.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was not removed first.
    pub fn download_purge(&self, id: DownloadId) -> Result<bool> {
        self.write(move |tx| {
            let state = state_in(tx, id)?;
            match state {
                None => Ok(false),
                Some(DownloadState::Removed) => {
                    tx.execute("DELETE FROM downloads WHERE id = ?1", [id.raw()])?;
                    Ok(true)
                }
                Some(_) => Err(Error::Invalid(format!(
                    "{id} must be removed before it is purged"
                ))),
            }
        })
    }
}

fn not_found(id: DownloadId) -> Error {
    Error::NotFound {
        what: "download",
        id: id.raw(),
    }
}

/// `text` cut to [`MAX_NAME_LEN`] characters, on a character boundary.
fn cut_text(text: &str) -> String {
    text.chars().take(MAX_NAME_LEN).collect()
}

/// Names are shown to the user: not empty, bounded, and without control,
/// bidirectional formatting, zero-width or other hidden characters
/// (`domain::text::is_hidden`, the one list every crate uses), which could
/// hide or reorder text. The caller sanitises; this refuses what it
/// missed.
fn check_text(what: &str, text: &str) -> Result<()> {
    let chars = text.chars().count();
    if chars == 0 || chars > MAX_NAME_LEN || text.chars().any(domain::text::is_hidden) {
        return Err(Error::Invalid(format!(
            "a {what} has 1 to {MAX_NAME_LEN} characters and no control or hidden characters"
        )));
    }
    Ok(())
}

fn check_torrent(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_TORRENT_BYTES {
        return Err(Error::Invalid(format!(
            "a torrent has 1 to {MAX_TORRENT_BYTES} bytes"
        )));
    }
    Ok(())
}

/// A file ready to insert: index, path blob, size, selected, volumes.
type FileRow = (u32, Vec<u8>, i64, bool, Option<(i64, i64)>);

fn check_files(files: Vec<NewFile>) -> Result<Vec<FileRow>> {
    if files.len() > MAX_FILES {
        return Err(Error::Invalid(format!(
            "a download has at most {MAX_FILES} files"
        )));
    }
    let mut indices: Vec<u32> = files.iter().map(|f| f.index).collect();
    indices.sort_unstable();
    if indices.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::Invalid("a file index appears twice".into()));
    }
    let rows = files
        .into_iter()
        .map(|f| {
            let path = normalize_relative(&f.rel_path)?;
            let volumes = f.volumes.map(|v| {
                (
                    i64::from(v.from().thousandths()),
                    i64::from(v.to().thousandths()),
                )
            });
            Ok((
                f.index,
                path_to_blob(&path),
                size_to_sql(f.size)?,
                f.selected,
                volumes,
            ))
        })
        .collect::<Result<Vec<FileRow>>>()?;
    // Compared after normalising, so `a/./b` and `a/b` are the same file.
    let mut paths: Vec<&[u8]> = rows.iter().map(|r| r.1.as_slice()).collect();
    paths.sort_unstable();
    if paths.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::Invalid("a file path appears twice".into()));
    }
    Ok(rows)
}

fn insert_files(tx: &Transaction<'_>, id: DownloadId, files: &[FileRow]) -> Result<()> {
    let mut stmt = tx.prepare(
        "INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                     volume_from, volume_to, status)
             VALUES (?1, (SELECT kind FROM downloads WHERE id = ?1), ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    let mut selected_bytes: i64 = 0;
    for (index, path, size, selected, volumes) in files {
        let status = if *selected {
            FileStatus::Pending
        } else {
            FileStatus::Skipped
        };
        stmt.execute(params![
            id.raw(),
            index,
            path,
            size,
            selected,
            volumes.map(|v| v.0),
            volumes.map(|v| v.1),
            status.as_str(),
        ])?;
        if *selected {
            selected_bytes = selected_bytes
                .checked_add(*size)
                .ok_or_else(|| Error::Invalid("the selected files are too large".into()))?;
        }
    }
    tx.execute(
        "UPDATE downloads SET selected_bytes = ?2 WHERE id = ?1",
        params![id.raw(), selected_bytes],
    )?;
    Ok(())
}

/// Whether a file other than `index` of `id`, in any download of the
/// same kind, removed ones included, holds `path` as its intent or its
/// placed path. The unique index `download_files_paths` enforces the
/// same; this turns it into a clear error.
fn path_taken(tx: &Transaction<'_>, id: DownloadId, index: u32, path: &[u8]) -> Result<bool> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM download_files
             WHERE kind = (SELECT kind FROM downloads WHERE id = ?1)
               AND (placed_path = ?3 OR intent_path = ?3)
               AND NOT (download_id = ?1 AND file_index = ?2)
             LIMIT 1",
            params![id.raw(), index, path],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn taken() -> Error {
    Error::Invalid("another file already holds that path in the managed folder".into())
}

/// What [`file_state`] reads of one file.
struct FileState {
    status: FileStatus,
    intent: Option<Vec<u8>>,
    /// Path, modification time and hash, when placed.
    placed: Option<(Vec<u8>, i64, Vec<u8>)>,
}

fn file_state(tx: &Transaction<'_>, id: DownloadId, index: u32) -> Result<FileState> {
    let row = tx
        .query_row(
            "SELECT status, intent_path, placed_path, placed_modified, placed_hash
             FROM download_files WHERE download_id = ?1 AND file_index = ?2",
            params![id.raw(), index],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<Vec<u8>>>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((status, intent, path, modified, hash)) = row else {
        return Err(Error::NotFound {
            what: "download file",
            id: i64::from(index),
        });
    };
    let placed = match (path, modified, hash) {
        (Some(p), Some(m), Some(h)) => Some((p, m, h)),
        (None, None, None) => None,
        _ => return Err(Error::Invalid("a stored placement is half recorded".into())),
    };
    Ok(FileState {
        status: status
            .parse()
            .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))?,
        intent,
        placed,
    })
}

/// A `download_files` row as SQLite returns it.
struct RawFile {
    index: i64,
    rel_path: Vec<u8>,
    size: i64,
    selected: bool,
    volume_from: Option<i64>,
    volume_to: Option<i64>,
    status: String,
    intent: Option<Vec<u8>>,
    placed_path: Option<Vec<u8>>,
    placed_modified: Option<i64>,
    placed_hash: Option<Vec<u8>>,
}

impl RawFile {
    fn into_file(self) -> Result<DownloadFile> {
        let placed = match (self.placed_path, self.placed_modified, self.placed_hash) {
            (Some(path), Some(modified), Some(hash)) => Some(PlacedFile {
                path: blob_to_path(path),
                modified: Timestamp::from_millis(modified),
                hash: hash_from_blob(&hash)?,
            }),
            (None, None, None) => None,
            _ => return Err(Error::Invalid("a stored placement is half recorded".into())),
        };
        Ok(DownloadFile {
            index: to_u32(self.index, "file index")?,
            rel_path: blob_to_path(self.rel_path),
            size: size_from_sql(self.size)?,
            selected: self.selected,
            volumes: volumes_from_sql(self.volume_from, self.volume_to)?,
            status: self
                .status
                .parse::<FileStatus>()
                .map_err(|e| Error::Invalid(e.to_string()))?,
            intent: self.intent.map(blob_to_path),
            placed,
        })
    }
}

fn state_in(tx: &Transaction<'_>, id: DownloadId) -> Result<Option<DownloadState>> {
    tx.query_row(
        "SELECT state FROM downloads WHERE id = ?1",
        [id.raw()],
        |r| r.get::<_, String>(0),
    )
    .optional()?
    .map(|s| {
        s.parse::<DownloadState>()
            .map_err(|e| Error::Invalid(e.to_string()))
    })
    .transpose()
}

/// The state of a download that may still change: it exists and was not
/// removed.
fn live_state(tx: &Transaction<'_>, id: DownloadId) -> Result<DownloadState> {
    match state_in(tx, id)? {
        None => Err(not_found(id)),
        Some(DownloadState::Removed) => Err(Error::Invalid(format!("{id} was removed"))),
        Some(state) => Ok(state),
    }
}

fn volumes_from_sql(from: Option<i64>, to: Option<i64>) -> Result<Option<VolumeRange>> {
    match (from, to) {
        (None, None) => Ok(None),
        (Some(from), Some(to)) => {
            let n = |v| to_u32(v, "volume").map(Number::from_thousandths);
            VolumeRange::new(n(from)?, n(to)?)
                .map(Some)
                .ok_or_else(|| Error::Invalid("a stored volume range runs backwards".into()))
        }
        _ => Err(Error::Invalid("a stored volume range is half empty".into())),
    }
}

/// A `downloads` row as SQLite returns it, in [`COLUMNS`] order.
struct RawDownload {
    id: i64,
    info_hash: Vec<u8>,
    kind: String,
    name: String,
    magnet: Option<String>,
    has_torrent: bool,
    feed: Option<String>,
    release_title: String,
    tracker: Option<String>,
    remote_id: Option<String>,
    work: Option<i64>,
    state: String,
    error: Option<String>,
    selected_bytes: i64,
    downloaded: i64,
    uploaded: i64,
    added_at: i64,
    completed_at: Option<i64>,
    seed_until: Option<i64>,
    delete_library_copy: bool,
    work_title: Option<String>,
    library_root: Option<Vec<u8>>,
    link_conflict: bool,
}

fn raw_download(r: &Row<'_>) -> rusqlite::Result<RawDownload> {
    Ok(RawDownload {
        id: r.get(0)?,
        info_hash: r.get(1)?,
        kind: r.get(2)?,
        name: r.get(3)?,
        magnet: r.get(4)?,
        has_torrent: r.get(5)?,
        feed: r.get(6)?,
        release_title: r.get(7)?,
        tracker: r.get(8)?,
        remote_id: r.get(9)?,
        work: r.get(10)?,
        state: r.get(11)?,
        error: r.get(12)?,
        selected_bytes: r.get(13)?,
        downloaded: r.get(14)?,
        uploaded: r.get(15)?,
        added_at: r.get(16)?,
        completed_at: r.get(17)?,
        seed_until: r.get(18)?,
        delete_library_copy: r.get(19)?,
        work_title: r.get(20)?,
        library_root: r.get(21)?,
        link_conflict: r.get(22)?,
    })
}

impl RawDownload {
    fn into_download(self) -> Result<Download> {
        let invalid = |e: domain::ParseError| Error::Invalid(e.to_string());
        let target = match (self.tracker, self.remote_id) {
            (Some(tracker), Some(remote)) => Some(DownloadTarget {
                tracker: TrackerKey::new(&tracker).map_err(invalid)?,
                remote_id: RemoteId::new(&remote).map_err(invalid)?,
            }),
            (None, None) => None,
            _ => return Err(Error::Invalid("a download names half a target".into())),
        };
        Ok(Download {
            id: DownloadId::from_raw(self.id),
            info_hash: InfoHash::from_bytes(&self.info_hash).map_err(invalid)?,
            kind: self.kind.parse().map_err(invalid)?,
            name: self.name,
            magnet: self.magnet,
            has_torrent: self.has_torrent,
            feed: self.feed,
            release_title: self.release_title,
            target,
            work: self.work.map(WorkId::from_raw),
            work_title: self.work_title,
            library_root: self.library_root.map(blob_to_path),
            state: self.state.parse().map_err(invalid)?,
            error: self.error,
            selected_bytes: size_from_sql(self.selected_bytes)?,
            downloaded: size_from_sql(self.downloaded)?,
            uploaded: size_from_sql(self.uploaded)?,
            added_at: Timestamp::from_millis(self.added_at),
            completed_at: self.completed_at.map(Timestamp::from_millis),
            seed_until: self.seed_until.map(Timestamp::from_millis),
            delete_library_copy: self.delete_library_copy,
            link_conflict: self.link_conflict,
        })
    }
}
