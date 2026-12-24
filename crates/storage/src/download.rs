// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//!   paths are the only record of what Nimbus put there. No two files of
//!   the same kind, in any download, removed ones included, record the
//!   same intended or placed path (a unique index), so deleting one
//!   download's library copy can never take a file another one placed.
//!   Paths are compared as exact bytes, which is what Linux file names
//!   are; see the schema notes for case-insensitive file systems.
//! - The work folders Nimbus created are recorded
//!   ([`Store::download_folder_created`]), so removal can tell them from
//!   the user's: it may delete a work folder only if it is recorded and
//!   empty.
//! - A cached download ([`DownloadPurpose::Cache`], anime only) is never
//!   placed; promoted ([`Store::download_promote`]), it is a download
//!   like any other, and never goes back to the cache.
//! - Volumes are a manga file's, roles, seasons, episodes and playback an
//!   anime file's; a companion names a video of the same download. The
//!   playback of a file still in the engine moves to its library chapter
//!   when the download is linked to its work ([`Store::download_set_work`]).

use std::path::{Path, PathBuf};

use domain::download::{
    AnimeFile, Download, DownloadFile, DownloadPurpose, DownloadSource, DownloadState,
    DownloadTarget, FileRole, FileStatus, InfoHash, MAX_ERROR_LEN, MAX_FEED_ID_LEN, MAX_FILES,
    MAX_MAGNET_LEN, MAX_NAME_LEN, MAX_TORRENT_BYTES, NewDownload, NewFile, PlacedFile, Placement,
    VolumeRange,
};
use domain::episode::{EpisodeNumber, EpisodeRange, Season, Watched};
use domain::ids::{DownloadId, WorkId};
use domain::library::{MediaKind, Number};
use domain::outbox::OutboxTarget;
use domain::playback::EpisodeProgress;
use domain::time::Timestamp;
use domain::tracker::{RemoteId, TrackerKey};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::codec::{
    blob_to_path, hash_from_blob, normalize_folder, normalize_relative, path_to_blob,
    size_from_sql, size_to_sql, to_u32,
};
use crate::error::{Error, Result};
use crate::outbox::{Enqueued, enqueue_target_in, tag_for};
use crate::playback::{hand_over_in, played_from_sql, position_from_sql, position_to_sql};
use crate::progress::Queue;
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
     completed_at, seed_until, delete_library_copy, work_title, library_root, link_conflict,
     purpose";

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
    /// - [`Error::Invalid`] if a manga download is to be cached, or a file
    ///   holds fields of the other kind ([`NewFile::volumes`] for anime,
    ///   [`NewFile::anime`] for manga).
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
        if new.purpose == DownloadPurpose::Cache && new.kind != MediaKind::Anime {
            return Err(Error::Invalid("only anime is cached".into()));
        }
        let files = check_files(files, new.kind)?;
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
                                        tracker, remote_id, work_id, state, added_at, work_title,
                                        purpose)
                     VALUES (?1, ?12, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?13, ?14)
                     RETURNING id",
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
                    new.purpose.as_str(),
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
    /// holds `..`, or fields of the other kind; if a file of the download
    /// was already placed or played; or if the download was removed.
    /// [`Error::NotFound`] if it does not exist.
    pub fn download_set_files(&self, id: DownloadId, files: Vec<NewFile>) -> Result<()> {
        self.write(move |tx| {
            live_state(tx, id)?;
            let files = check_files(files, kind_in(tx, id)?)?;
            let (placed, with_playback): (i64, i64) = tx.query_row(
                "SELECT count(*) FILTER (WHERE status = 'placed'),
                        count(*) FILTER (WHERE position_ms IS NOT NULL OR watched_at IS NOT NULL)
                 FROM download_files WHERE download_id = ?1",
                [id.raw()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if placed > 0 {
                return Err(Error::Invalid(
                    "the files of a download cannot change once one was placed".into(),
                ));
            }
            if with_playback > 0 {
                return Err(Error::Invalid(
                    "the files of a download cannot change once one was played".into(),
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
                        intent_path, placed_path, placed_modified, placed_hash, role,
                        companion_of, season, episode_from, episode_to, position_ms,
                        duration_ms, watched_at, last_played_at, played_ms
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
                        role: r.get(11)?,
                        companion_of: r.get(12)?,
                        season: r.get(13)?,
                        episode_from: r.get(14)?,
                        episode_to: r.get(15)?,
                        position_ms: r.get(16)?,
                        duration_ms: r.get(17)?,
                        watched_at: r.get(18)?,
                        last_played_at: r.get(19)?,
                        played_ms: r.get(20)?,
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

    /// Records the local work a download's files went to and, in the same
    /// transaction, hands the playback of its placed files over to their
    /// chapters (ADR 0024): each placed file with a position or a watch
    /// moves them to the chapter of `work` at its placed path, in the
    /// library folder it was placed into, merged with what the chapter
    /// has ([`EpisodeProgress::merge`]), so nothing watched is lost or
    /// lowered. Call it after the scan that made those chapters. A file
    /// whose chapter is not there keeps its playback for a later call.
    /// Returns how many files handed theirs over.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed;
    /// [`Error::NotFound`] if it or the work does not exist.
    pub fn download_set_work(&self, id: DownloadId, work: WorkId) -> Result<usize> {
        self.write(move |tx| {
            live_state(tx, id)?;
            require_work(tx, work)?;
            tx.execute(
                "UPDATE downloads SET work_id = ?2 WHERE id = ?1",
                params![id.raw(), work.raw()],
            )?;
            hand_over_in(tx, id, work)
        })
    }

    /// Records playback of a video of an anime download, merged with what
    /// the file has ([`EpisodeProgress::merge`]); `progress.updated_at` is
    /// also when it was last played, the stream cache's eviction order.
    /// Returns whether anything changed.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the file is not a selected video, or the
    /// download was removed; [`Error::NotFound`] if the download or the
    /// file does not exist.
    pub fn download_record_playback(
        &self,
        id: DownloadId,
        index: u32,
        progress: EpisodeProgress,
    ) -> Result<bool> {
        self.write(move |tx| record_file_playback_in(tx, id, index, progress))
    }

    /// [`Store::download_record_playback`] and, in the same transaction,
    /// `queue` for its [target](Queue::target), else the download's work,
    /// only when something changed: a streamed episode the tracker hears
    /// of (ADR 0024). Returns whether it did, and what the enqueue did.
    ///
    /// # Errors
    ///
    /// As [`Store::download_record_playback`]; [`Error::Invalid`] for a
    /// queue with no target on a download of no work; [`Error::NotFound`]
    /// if the work the queue names does not exist.
    pub fn download_record_playback_and_enqueue(
        &self,
        id: DownloadId,
        index: u32,
        progress: EpisodeProgress,
        queue: Option<Queue>,
    ) -> Result<(bool, Option<Enqueued>)> {
        self.write(move |tx| {
            if !record_file_playback_in(tx, id, index, progress)? {
                return Ok((false, None));
            }
            let Some(queue) = queue else {
                return Ok((true, None));
            };
            let Queue {
                tracker,
                owner,
                update,
                target,
            } = queue;
            let target = match target {
                Some(target) => target,
                None => {
                    let work: Option<i64> = tx.query_row(
                        "SELECT work_id FROM downloads WHERE id = ?1",
                        [id.raw()],
                        |r| r.get(0),
                    )?;
                    OutboxTarget::Work(WorkId::from_raw(work.ok_or_else(|| {
                        Error::Invalid(format!("{id} is for no work: the update needs a target"))
                    })?))
                }
            };
            let owner = tag_for(tx, &tracker, owner)?;
            let queued = enqueue_target_in(
                tx,
                &target,
                &tracker,
                owner.as_ref(),
                update,
                progress.updated_at,
            )?;
            Ok((true, Some(queued)))
        })
    }

    /// Selects more files of a download, as when the user plays another
    /// episode of a cached batch: each skipped file of `indices` becomes
    /// selected and pending, and the selected bytes grow with it. Files
    /// already selected stay as they are.
    ///
    /// # Errors
    ///
    /// As [`Store::download_select_anime_files`].
    pub fn download_select_files(&self, id: DownloadId, indices: &[u32]) -> Result<()> {
        let files: Vec<(u32, Option<AnimeFile>)> = indices.iter().map(|&i| (i, None)).collect();
        self.download_select_anime_files(id, &files)
    }

    /// Selects more files of a download, as [`Store::download_select_files`],
    /// recording what each is in an anime torrent where it was not
    /// recorded yet: a file added to a download after it started has no
    /// role until then. A file that has one keeps it. Videos are recorded
    /// before the companions that name them.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed, a record is for a
    /// download that is not anime, or a companion names a file that is
    /// not one of its videos; [`Error::NotFound`] if the download or one
    /// of the files does not exist.
    pub fn download_select_anime_files(
        &self,
        id: DownloadId,
        files: &[(u32, Option<AnimeFile>)],
    ) -> Result<()> {
        let mut files = files.to_vec();
        // Videos before their companions, which name them.
        files.sort_by_key(|(_, a)| a.and_then(|a| a.companion_of).is_some());
        self.write(move |tx| {
            live_state(tx, id)?;
            if files.iter().any(|(_, a)| a.is_some()) && kind_in(tx, id)? != MediaKind::Anime {
                return Err(Error::Invalid("only an anime file has a role".into()));
            }
            for (index, anime) in files {
                let size: Option<(i64, bool)> = tx
                    .query_row(
                        "SELECT size, selected FROM download_files
                         WHERE download_id = ?1 AND file_index = ?2",
                        params![id.raw(), index],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((size, selected)) = size else {
                    return Err(Error::NotFound {
                        what: "download file",
                        id: i64::from(index),
                    });
                };
                if let Some(a) = anime {
                    record_anime(tx, id, index, a)?;
                }
                if selected {
                    continue;
                }
                tx.execute(
                    "UPDATE download_files SET selected = 1, status = 'pending'
                     WHERE download_id = ?1 AND file_index = ?2",
                    params![id.raw(), index],
                )?;
                tx.execute(
                    "UPDATE downloads SET selected_bytes = selected_bytes + ?2 WHERE id = ?1",
                    params![id.raw(), size],
                )?;
            }
            Ok(())
        })
    }

    /// The tracker entry each video of a download is an episode of, by
    /// index, where one is recorded ([`Store::download_set_entries`]).
    /// A video with none is the download's own entry's
    /// ([`Download::target`]).
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored id out of range.
    pub fn download_entries(&self, id: DownloadId) -> Result<Vec<(u32, RemoteId)>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT file_index, remote_id FROM download_files
                 WHERE download_id = ?1 AND remote_id IS NOT NULL ORDER BY file_index",
            )?;
            let rows = stmt
                .query_map([id.raw()], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter()
                .map(|(index, remote)| {
                    Ok((
                        to_u32(index, "file index")?,
                        RemoteId::new(&remote).map_err(|e| Error::Invalid(e.to_string()))?,
                    ))
                })
                .collect()
        })
    }

    /// Records the tracker entry, on the download's tracker, each video of
    /// `entries` is an episode of, as the file selection matched it on the
    /// season chain, replacing what was recorded: the work page of that
    /// entry shows the video. All or nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed, was picked for no
    /// tracker entry, or a file is not a video; [`Error::NotFound`] if
    /// the download or a file does not exist.
    pub fn download_set_entries(&self, id: DownloadId, entries: &[(u32, RemoteId)]) -> Result<()> {
        let entries = entries.to_vec();
        self.write(move |tx| {
            live_state(tx, id)?;
            let targeted: bool = tx.query_row(
                "SELECT tracker IS NOT NULL FROM downloads WHERE id = ?1",
                [id.raw()],
                |r| r.get(0),
            )?;
            if !targeted {
                return Err(Error::Invalid(format!("{id} was picked for no entry")));
            }
            for (index, remote) in entries {
                let role: Option<Option<String>> = tx
                    .query_row(
                        "SELECT role FROM download_files WHERE download_id = ?1 AND file_index = ?2",
                        params![id.raw(), index],
                        |r| r.get(0),
                    )
                    .optional()?;
                match role {
                    None => {
                        return Err(Error::NotFound {
                            what: "download file",
                            id: i64::from(index),
                        });
                    }
                    Some(role) if role.as_deref() != Some(FileRole::Video.as_str()) => {
                        return Err(Error::Invalid(format!(
                            "file {index} of {id} is not a video"
                        )));
                    }
                    Some(_) => {}
                }
                tx.execute(
                    "UPDATE download_files SET remote_id = ?3
                     WHERE download_id = ?1 AND file_index = ?2",
                    params![id.raw(), index, remote.as_str()],
                )?;
            }
            Ok(())
        })
    }

    /// Promotes a cached download to a download (ADR 0026, "Keep"): its
    /// files may then be placed, with their playback, and it is no longer
    /// the cache's. Returns whether it was cached; a download stays as it
    /// is.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the download was removed;
    /// [`Error::NotFound`] if it does not exist.
    pub fn download_promote(&self, id: DownloadId) -> Result<bool> {
        self.write(move |tx| {
            live_state(tx, id)?;
            let changed = tx.execute(
                "UPDATE downloads SET purpose = 'download' WHERE id = ?1 AND purpose = 'cache'",
                [id.raw()],
            )?;
            Ok(changed > 0)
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

    /// Records that Nimbus created the work folder `path`, relative to the
    /// managed folder `root` of `kind`. Call it right after creating the
    /// folder, and never for one that was already there: a crash in
    /// between then leaves at worst an empty folder Nimbus will not remove,
    /// never a folder of the user's that Nimbus would. Recording it again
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

    /// The work folders Nimbus created in the managed folder `root` of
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

    /// Forgets a work folder Nimbus created in `root`, once it was removed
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

/// What [`Store::download_record_playback`] reads of a file: role,
/// selected, position, duration, played time, watched and last played.
type PlaybackRow = (
    Option<String>,
    bool,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// A file ready to insert.
struct FileRow {
    index: u32,
    path: Vec<u8>,
    size: i64,
    selected: bool,
    volumes: Option<(i64, i64)>,
    anime: Option<AnimeFile>,
}

/// Checks a file list for a download of `kind`.
fn check_files(files: Vec<NewFile>, kind: MediaKind) -> Result<Vec<FileRow>> {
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
    if kind != MediaKind::Manga && files.iter().any(|f| f.volumes.is_some()) {
        return Err(Error::Invalid("only a manga file has volumes".into()));
    }
    if kind != MediaKind::Anime && files.iter().any(|f| f.anime.is_some()) {
        return Err(Error::Invalid("only an anime file has a role".into()));
    }
    let videos: std::collections::HashSet<u32> = files
        .iter()
        .filter(|f| f.anime.is_some_and(|a| a.role == FileRole::Video))
        .map(|f| f.index)
        .collect();
    for (f, of) in files
        .iter()
        .filter_map(|f| Some((f, f.anime?.companion_of?)))
    {
        let role = f.anime.map(|a| a.role);
        if !role.is_some_and(FileRole::is_companion) || !videos.contains(&of) {
            return Err(Error::Invalid(format!(
                "file {} goes with file {of}, which is not a video of the torrent, or is not \
                 a subtitle, audio or font file",
                f.index
            )));
        }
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
            Ok(FileRow {
                index: f.index,
                path: path_to_blob(&path),
                size: size_to_sql(f.size)?,
                selected: f.selected,
                volumes,
                anime: f.anime,
            })
        })
        .collect::<Result<Vec<FileRow>>>()?;
    // Compared after normalising, so `a/./b` and `a/b` are the same file.
    let mut paths: Vec<&[u8]> = rows.iter().map(|r| r.path.as_slice()).collect();
    paths.sort_unstable();
    if paths.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::Invalid("a file path appears twice".into()));
    }
    Ok(rows)
}

/// The kind of a download that exists.
fn kind_in(tx: &Transaction<'_>, id: DownloadId) -> Result<MediaKind> {
    let kind: String = tx.query_row(
        "SELECT kind FROM downloads WHERE id = ?1",
        [id.raw()],
        |r| r.get(0),
    )?;
    kind.parse()
        .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))
}

/// Records what file `index` of download `id` is, unless it has a role.
fn record_anime(tx: &Transaction<'_>, id: DownloadId, index: u32, a: AnimeFile) -> Result<()> {
    if a.companion_of.is_some() && !a.role.is_companion() {
        return Err(Error::Invalid(format!(
            "file {index} goes with a video, but is not a subtitle, audio or font file"
        )));
    }
    if let Some(of) = a.companion_of {
        let video: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM download_files
                            WHERE download_id = ?1 AND file_index = ?2 AND role = 'video')",
            params![id.raw(), of],
            |r| r.get(0),
        )?;
        if !video {
            return Err(Error::Invalid(format!(
                "file {index} goes with file {of}, which is not a video of the torrent"
            )));
        }
    }
    let episodes = a.episodes.map(|e| {
        (
            i64::from(e.start().number().thousandths()),
            i64::from(e.end().number().thousandths()),
        )
    });
    tx.execute(
        "UPDATE download_files
            SET role = ?3, companion_of = ?4, season = ?5, episode_from = ?6, episode_to = ?7
          WHERE download_id = ?1 AND file_index = ?2 AND role IS NULL",
        params![
            id.raw(),
            index,
            a.role.as_str(),
            a.companion_of,
            a.season.map(Season::get),
            episodes.map(|e| e.0),
            episodes.map(|e| e.1),
        ],
    )?;
    Ok(())
}

fn insert_files(tx: &Transaction<'_>, id: DownloadId, files: &[FileRow]) -> Result<()> {
    let mut stmt = tx.prepare(
        "INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                     volume_from, volume_to, status, role, companion_of, season,
                                     episode_from, episode_to)
             VALUES (?1, (SELECT kind FROM downloads WHERE id = ?1), ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                     ?9, ?10, ?11, ?12, ?13)",
    )?;
    let mut selected_bytes: i64 = 0;
    // Videos before their companions, which name them.
    let mut order: Vec<&FileRow> = files.iter().collect();
    order.sort_by_key(|f| f.anime.and_then(|a| a.companion_of).is_some());
    for f in order {
        let status = if f.selected {
            FileStatus::Pending
        } else {
            FileStatus::Skipped
        };
        let episodes = f.anime.and_then(|a| a.episodes).map(|e| {
            (
                i64::from(e.start().number().thousandths()),
                i64::from(e.end().number().thousandths()),
            )
        });
        stmt.execute(params![
            id.raw(),
            f.index,
            f.path,
            f.size,
            f.selected,
            f.volumes.map(|v| v.0),
            f.volumes.map(|v| v.1),
            status.as_str(),
            f.anime.map(|a| a.role.as_str()),
            f.anime.and_then(|a| a.companion_of),
            f.anime.and_then(|a| a.season).map(Season::get),
            episodes.map(|e| e.0),
            episodes.map(|e| e.1),
        ])?;
        if f.selected {
            selected_bytes = selected_bytes
                .checked_add(f.size)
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
    role: Option<String>,
    companion_of: Option<i64>,
    season: Option<i64>,
    episode_from: Option<i64>,
    episode_to: Option<i64>,
    position_ms: Option<i64>,
    duration_ms: Option<i64>,
    watched_at: Option<i64>,
    last_played_at: Option<i64>,
    played_ms: Option<i64>,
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
        let anime = self
            .role
            .map(|role| {
                Ok::<_, Error>(AnimeFile {
                    role: role
                        .parse()
                        .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))?,
                    companion_of: self
                        .companion_of
                        .map(|i| to_u32(i, "file index"))
                        .transpose()?,
                    season: self
                        .season
                        .map(|s| to_u32(s, "season").map(Season::new))
                        .transpose()?,
                    episodes: episodes_from_sql(self.episode_from, self.episode_to)?,
                })
            })
            .transpose()?;
        let playback = match (self.position_ms, self.watched_at, self.last_played_at) {
            (None, None, _) => None,
            (position, watched, Some(last_played)) => Some(EpisodeProgress {
                position: position_from_sql(position, self.duration_ms)?,
                played_ms: played_from_sql(self.played_ms)?,
                watched: watched.map(|at| Watched {
                    at: Timestamp::from_millis(at),
                }),
                updated_at: Timestamp::from_millis(last_played),
            }),
            (_, _, None) => {
                return Err(Error::Invalid("stored playback has no time".into()));
            }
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
            anime,
            playback,
            last_played_at: self.last_played_at.map(Timestamp::from_millis),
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

fn episodes_from_sql(from: Option<i64>, to: Option<i64>) -> Result<Option<EpisodeRange>> {
    match (from, to) {
        (None, None) => Ok(None),
        (Some(from), Some(to)) => {
            let n = |v| {
                to_u32(v, "episode")
                    .map(Number::from_thousandths)
                    .map(EpisodeNumber::new)
            };
            EpisodeRange::new(n(from)?, n(to)?)
                .map(Some)
                .ok_or_else(|| Error::Invalid("a stored episode range runs backwards".into()))
        }
        _ => Err(Error::Invalid(
            "a stored episode range is half empty".into(),
        )),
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
    purpose: String,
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
        purpose: r.get(23)?,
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
            purpose: self.purpose.parse().map_err(invalid)?,
        })
    }
}

/// Records playback of video `index` of download `id`, as
/// [`Store::download_record_playback`] says.
fn record_file_playback_in(
    tx: &rusqlite::Transaction<'_>,
    id: DownloadId,
    index: u32,
    progress: EpisodeProgress,
) -> Result<bool> {
    live_state(tx, id)?;
    let row: Option<PlaybackRow> = tx
        .query_row(
            "SELECT role, selected, position_ms, duration_ms, played_ms, watched_at,
                    last_played_at
             FROM download_files WHERE download_id = ?1 AND file_index = ?2",
            params![id.raw(), index],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((role, selected, position, duration, played_ms, watched, played)) = row else {
        return Err(Error::NotFound {
            what: "download file",
            id: i64::from(index),
        });
    };
    if role.as_deref() != Some(FileRole::Video.as_str()) || !selected {
        return Err(Error::Invalid(format!(
            "file {index} of {id} is not a selected video"
        )));
    }
    let stored = played.map(|played| {
        Ok::<_, Error>(EpisodeProgress {
            position: position_from_sql(position, duration)?,
            played_ms: played_from_sql(played_ms)?,
            watched: watched.map(|at| Watched {
                at: Timestamp::from_millis(at),
            }),
            updated_at: Timestamp::from_millis(played),
        })
    });
    let stored = stored.transpose()?;
    let merged = stored.map_or_else(|| progress.clamped(), |s| s.merge(progress));
    if stored == Some(merged) {
        return Ok(false);
    }
    let (position, duration) = position_to_sql(merged.position);
    tx.execute(
        "UPDATE download_files SET position_ms = ?3, duration_ms = ?4, watched_at = ?5,
             last_played_at = ?6, played_ms = ?7
         WHERE download_id = ?1 AND file_index = ?2",
        params![
            id.raw(),
            index,
            position,
            duration,
            merged.watched.map(|w| w.at.as_millis()),
            merged.updated_at.as_millis(),
            merged.played_ms
        ],
    )?;
    Ok(true)
}
