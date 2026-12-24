// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A start of an anime torrent that is a download already: Play on
//! another episode of a batch, Play on an episode again, or Download on
//! a torrent in the stream cache (ADR 0026). There is one download per
//! torrent, so the start joins the one there rather than failing:
//!
//! - **Nothing new:** every file asked for is selected already. The
//!   download is used as it is; nothing is fetched again.
//! - **More files:** the ones asked for that it skips are added to it
//!   ([`Engine::select`]), with what each is in the torrent (role,
//!   video, season and episodes), and fetched from where it is. One
//!   done seeding is reopened for them.
//! - **Download on a cached torrent** keeps it
//!   ([`DownloadService::promote`]): moved into the library root, never
//!   fetched again, its earlier episodes with it.
//! - **A download done** is in the library only, the engine's copy gone
//!   (ADR 0020): nothing of it can be streamed or added to, and the
//!   start says so ([`DownloadError::InLibrary`]).
//!
//! Never a second download of the torrent, and never one the user has
//! dropped or fetched again. The download keeps the entry it was picked
//! for, but every start, a join too, records the entry each video it
//! asks for is an episode of (`StartRequest::entries`): a stream joined
//! from another season's page shows on that page.

use domain::download::{AnimeFile, DownloadPurpose, DownloadState, NewFile};
use domain::ids::DownloadId;
use torrent::EngineError;

use super::{After, DownloadError, DownloadService, Inner, Tracked};

impl DownloadService {
    /// Joins a start of `files` (the request's, `selected` set on those
    /// asked for) for `purpose` to download `id`, of the same torrent.
    /// Returns whether it is to be kept after (Download on a cached one),
    /// which runs without the lock.
    pub(super) fn join_locked(
        &self,
        inner: &mut Inner,
        after: &mut After,
        id: DownloadId,
        purpose: DownloadPurpose,
        files: &[NewFile],
    ) -> Result<bool, DownloadError> {
        let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
        let cached = tracked.row.download.purpose == DownloadPurpose::Cache;
        let state = tracked.state();
        let stored = self.store.download_files(id)?;
        let fresh: Vec<(u32, Option<AnimeFile>)> = files
            .iter()
            .filter(|f| f.selected)
            .filter(|f| !stored.iter().any(|s| s.index == f.index && s.selected))
            .map(|f| (f.index, f.anime))
            .collect();
        let play = purpose == DownloadPurpose::Cache;
        // Done, a download has left the engine for the library.
        if !cached && state == DownloadState::Done && (play || !fresh.is_empty()) {
            return Err(DownloadError::InLibrary(id));
        }
        if inner.moving.contains(&id) {
            return Err(EngineError::Moving.into());
        }
        if state == DownloadState::Failed {
            return Err(DownloadError::NotResumable);
        }
        if fresh.is_empty() {
            // A library download the user paused stays paused for a
            // Download; one to play, or to keep, comes again.
            if state == DownloadState::Paused && (play || cached) {
                self.resume_locked(inner, after, id)?;
            }
        } else {
            self.add_files_locked(inner, after, id, &fresh)?;
        }
        Ok(cached && !play)
    }

    /// Adds `files` (index into the torrent, and what each is) to
    /// download `id`: selected in the engine first, then recorded, and
    /// fetched, a paused one resumed. Files it selects already are left
    /// as they are, and their records with them.
    pub(super) fn add_files_locked(
        &self,
        inner: &mut Inner,
        after: &mut After,
        id: DownloadId,
        files: &[(u32, Option<AnimeFile>)],
    ) -> Result<(), DownloadError> {
        let state = inner
            .rows
            .get(&id)
            .map(Tracked::state)
            .ok_or(DownloadError::NotFound)?;
        // Done seeding, a cached one keeps its files, and the engine
        // reopens it for the new ones.
        if !matches!(
            state,
            DownloadState::Downloading
                | DownloadState::Paused
                | DownloadState::Seeding
                | DownloadState::Done
        ) {
            return Err(DownloadError::NotResumable);
        }
        if inner.moving.contains(&id) {
            return Err(EngineError::Moving.into());
        }
        let stored = self.store.download_files(id)?;
        let fresh: Vec<(u32, Option<AnimeFile>)> = files
            .iter()
            .filter(|(i, _)| !stored.iter().any(|f| f.index == *i && f.selected))
            .copied()
            .collect();
        if fresh.is_empty() {
            return Ok(());
        }
        let engine = self.ensure_engine(inner, after)?;
        // Starting the engine may have found it failed.
        let Some(tracked) = inner.rows.get(&id) else {
            return Err(DownloadError::NotFound);
        };
        let (hash, state) = (tracked.hash(), tracked.state());
        if state == DownloadState::Failed {
            return Err(DownloadError::NotResumable);
        }
        let mut selected: Vec<usize> = stored
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.index)
            .chain(fresh.iter().map(|(i, _)| *i))
            .map(|i| usize::try_from(i).map_err(|_| DownloadError::InvalidSelection))
            .collect::<Result<_, _>>()?;
        selected.sort_unstable();
        selected.dedup();
        // The engine first: refused there, nothing is recorded.
        engine.select(hash, &selected)?;
        self.store.download_select_anime_files(id, &fresh)?;
        if state == DownloadState::Paused {
            engine.resume(hash)?;
        }
        // Coming again: not complete until the new files are in.
        self.set_state(inner, id, DownloadState::Downloading, None)
    }
}
