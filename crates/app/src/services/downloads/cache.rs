// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The stream cache's side of the download service (ADR 0026).
//!
//! A cached download is an episode the user played rather than
//! downloaded: its torrent lives in the engine's cache root, is never
//! placed, and seeds like any other (ADR 0019). The cache holds at most
//! its cap; over it, the store's eviction order decides what goes
//! ([`storage::Store::cache_to_evict`]: watched first, then the oldest
//! played), never one playing ([`DownloadService::set_playing`]).
//! Evicting a cached download ends its seeding and deletes its engine
//! copy, which is all it has: nothing of it is in the library.
//!
//! - **When:** after a cached download completes, and on every start
//!   ([`DownloadService::reconcile`]). "Clear cache" evicts every cached
//!   download but those playing ([`DownloadService::clear_cache`]).
//! - **Only the cache:** a download is deleted only while the engine
//!   says its torrent is in the cache root. One the engine reports in a
//!   library root was promoted, its promotion cut short before the
//!   database heard: it is promoted now instead.
//! - **Keep:** [`DownloadService::promote`] moves a cached download's
//!   torrent into its kind's library root, renamed or copied and
//!   verified ([`Engine::move_to`]), never fetched again, then records it
//!   as a download. A complete one is then placed as any download is;
//!   its playback moves to the library with it when it is linked to its
//!   work ([`storage::Store::download_set_work`]). The engine moves
//!   first: a crash in between is finished on the next start, which
//!   finds the torrent in the library root.

use std::sync::Arc;

use domain::download::{DownloadPurpose, DownloadState};
use domain::ids::DownloadId;
use torrent::{Engine, EngineError, RootKind};

use super::{After, DownloadError, DownloadService, Inner, engine_log, log_text};

/// The stream cache's default cap: 20 GiB (ADR 0026).
pub const DEFAULT_CACHE_CAP: u64 = 20 * 1024 * 1024 * 1024;

/// What an eviction removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evicted {
    /// The cached downloads removed, in the order they went.
    pub downloads: Vec<DownloadId>,
    /// The bytes they held, as the store counts them.
    pub bytes: u64,
}

impl DownloadService {
    /// Sets the stream cache's cap, bytes, and evicts what no longer fits.
    /// Not held to a range: Settings gives it
    /// [`crate::settings::StreamCacheSettings::cap_bytes`], held there.
    ///
    /// # Errors
    ///
    /// As [`DownloadService::enforce_cache`].
    pub fn set_cache_cap(&self, bytes: u64) -> Result<Evicted, DownloadError> {
        self.lock().cache_cap = bytes;
        self.enforce_cache()
    }

    /// A cached episode starts playing: it is never evicted while it
    /// plays, and one left unfinished is fetched again (ADR 0026: an
    /// unfinished stream is fetched only when it is played again).
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`], or what resuming failed with.
    pub fn play_cached(&self, id: DownloadId) -> Result<(), DownloadError> {
        // One step under the lock, so a stop of the same episode on
        // another thread comes wholly before or after it.
        self.act(|this, inner, after| {
            let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
            if tracked.row.download.purpose != DownloadPurpose::Cache {
                return Ok(());
            }
            let state = tracked.state();
            inner.playing.insert(id);
            if state == DownloadState::Paused {
                this.resume_locked(inner, after, id)?;
            }
            Ok(())
        })
    }

    /// A cached episode stops playing: one still coming is paused, so
    /// nothing is fetched in the background, and the cap holds again.
    ///
    /// # Errors
    ///
    /// What pausing or the eviction failed with. A download no longer
    /// there is not an error: eviction or a removal came first.
    pub fn stop_playing(&self, id: DownloadId) -> Result<Evicted, DownloadError> {
        // One step under the lock, as play_cached.
        self.act(|this, inner, _| {
            inner.playing.remove(&id);
            // One being kept is out of the swarm until it is in place.
            let coming = !inner.moving.contains(&id)
                && inner.rows.get(&id).is_some_and(|t| {
                    t.row.download.purpose == DownloadPurpose::Cache && coming(t.state())
                });
            if coming {
                match this.pause_locked(inner, id) {
                    Ok(()) | Err(DownloadError::NotFound | DownloadError::NotPausable) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        })?;
        self.enforce_cache()
    }

    /// Play on another episode of a cached batch: its files (`files`,
    /// indices into the torrent, the video and its companions) are
    /// added to the cached download, which fetches them from where it
    /// is, never as a second download of the same torrent. One done
    /// seeding is reopened for them ([`Engine::select`]).
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`]; [`DownloadError::InvalidSelection`]
    /// for a download that is not cached or a file it does not have;
    /// [`DownloadError::NotResumable`] for one failed, or still on its
    /// way in (metadata, queued, verifying); what the engine or the
    /// database failed with.
    pub fn play_more(&self, id: DownloadId, files: &[usize]) -> Result<(), DownloadError> {
        self.act(|this, inner, after| {
            let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
            let download = tracked.row.download.clone();
            if download.purpose != DownloadPurpose::Cache {
                return Err(DownloadError::InvalidSelection);
            }
            let state = tracked.state();
            // Done seeding, it keeps its files, and the engine reopens it
            // for the new ones.
            if !matches!(
                state,
                DownloadState::Downloading
                    | DownloadState::Paused
                    | DownloadState::Seeding
                    | DownloadState::Done
            ) {
                return Err(DownloadError::NotResumable);
            }
            let indices: Vec<u32> = files
                .iter()
                .map(|&i| u32::try_from(i).map_err(|_| DownloadError::InvalidSelection))
                .collect::<Result<_, _>>()?;
            // A file the torrent does not have: the engine refuses it.
            let stored = this.store.download_files(id)?;
            if indices
                .iter()
                .all(|i| stored.iter().any(|f| f.index == *i && f.selected))
            {
                return Ok(());
            }
            let engine = this.ensure_engine(inner, after)?;
            let mut selected: Vec<usize> = stored
                .iter()
                .filter(|f| f.selected)
                .filter_map(|f| usize::try_from(f.index).ok())
                .chain(files.iter().copied())
                .collect();
            selected.sort_unstable();
            selected.dedup();
            // The engine first: refused there, nothing is recorded.
            engine.select(download.info_hash, &selected)?;
            this.store.download_select_files(id, &indices)?;
            if state == DownloadState::Paused {
                engine.resume(download.info_hash)?;
            }
            // Coming again: not complete until the new files are in.
            this.set_state(inner, id, DownloadState::Downloading, None)
        })
    }

    /// On start, a cached episode left unfinished waits to be played
    /// again rather than being fetched in the background (ADR 0026).
    /// Only before the engine runs: one already running was started for
    /// a play under way, which [`DownloadService::stop_playing`] pauses.
    pub(super) fn park_unfinished_cache(&self, inner: &mut Inner) {
        if inner.engine.is_some() {
            return;
        }
        let parked: Vec<DownloadId> = inner
            .rows
            .iter()
            .filter(|(id, t)| {
                t.row.download.purpose == DownloadPurpose::Cache && !inner.playing.contains(id)
            })
            .filter(|(_, t)| {
                matches!(
                    t.state(),
                    DownloadState::Downloading | DownloadState::Verifying
                )
            })
            .map(|(id, _)| *id)
            .collect();
        for id in parked {
            if let Err(e) = self.set_state(inner, id, DownloadState::Paused, None) {
                tracing::warn!("cannot hold {id} until it is played: {e}");
            }
        }
    }

    /// Marks a cached download as playing, or no longer: one playing is
    /// never evicted.
    pub fn set_playing(&self, id: DownloadId, playing: bool) {
        let mut inner = self.lock();
        if playing {
            inner.playing.insert(id);
        } else {
            inner.playing.remove(&id);
        }
    }

    /// The bytes the stream cache holds, for Settings.
    ///
    /// # Errors
    ///
    /// The database failing.
    pub fn cache_size(&self) -> Result<u64, DownloadError> {
        Ok(self.store.cache_size()?)
    }

    /// Evicts cached downloads, in the store's order, until the cache
    /// fits its cap, keeping those playing.
    ///
    /// # Errors
    ///
    /// The database failing. A download the engine cannot delete now is
    /// left for the next time, and the others still go.
    pub fn enforce_cache(&self) -> Result<Evicted, DownloadError> {
        self.evict_with(|this, inner| {
            let keep: Vec<DownloadId> = inner.playing.iter().copied().collect();
            Ok(this.store.cache_to_evict(inner.cache_cap, &keep)?)
        })
    }

    /// "Clear cache": evicts every cached download but those playing.
    ///
    /// # Errors
    ///
    /// As [`DownloadService::enforce_cache`].
    pub fn clear_cache(&self) -> Result<Evicted, DownloadError> {
        self.evict_with(|this, inner| {
            let keep: Vec<DownloadId> = inner.playing.iter().copied().collect();
            Ok(this.store.cache_eviction_order(&keep)?)
        })
    }

    fn evict_with(
        &self,
        pick: impl FnOnce(&Self, &Inner) -> Result<Vec<domain::download::CacheEntry>, DownloadError>,
    ) -> Result<Evicted, DownloadError> {
        let mut evicted = Evicted::default();
        self.act(|this, inner, after| {
            for entry in pick(this, inner)? {
                match this.evict(inner, after, entry.id) {
                    Ok(true) => {
                        evicted.downloads.push(entry.id);
                        evicted.bytes = evicted.bytes.saturating_add(entry.bytes);
                    }
                    Ok(false) => {}
                    Err(e) => tracing::warn!("cannot evict {}: {}", entry.id, log_text(&e)),
                }
            }
            Ok(())
        })?;
        Ok(evicted)
    }

    /// Evicts one cached download: removed, its engine copy deleted.
    /// Returns whether it went.
    fn evict(
        &self,
        inner: &mut Inner,
        after: &mut After,
        id: DownloadId,
    ) -> Result<bool, DownloadError> {
        let Some(download) = self.store.download(id)? else {
            return Ok(false);
        };
        if download.purpose != DownloadPurpose::Cache || download.state == DownloadState::Removed {
            return Ok(false);
        }
        // Being kept: its copy goes to the library, never away.
        if inner.moving.contains(&id) {
            return Ok(false);
        }
        let engine = self.ensure_engine(inner, after)?;
        let root = engine
            .stats()
            .into_iter()
            .find(|s| s.info_hash == download.info_hash)
            .map(|s| s.root);
        if root.is_some_and(RootKind::is_library) {
            // Moved to the library: a promotion the database missed.
            self.promoted(inner, after, id);
            return Ok(false);
        }
        self.store.download_remove(id, false)?;
        inner.rows.remove(&id);
        inner.playing.remove(&id);
        let removed = self.store.download(id)?.ok_or(DownloadError::NotFound)?;
        self.clean_up(inner, after, &removed)?;
        Ok(true)
    }

    /// "Keep", or "Download" on a cached episode (ADR 0026): moves the
    /// cached download `id` into its kind's library root without fetching
    /// it again, and makes it a download. A complete one is then placed;
    /// one still coming keeps its state, as a download now. A download
    /// that is not cached is left as it is.
    ///
    /// The engine's move, a copy across disks included, runs without the
    /// service's lock: every other call answers meanwhile, the row says
    /// it is moving ([`super::DownloadRow::moving`]), and the download is
    /// never removed or evicted, nor the engine stopped, until it is over.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`]; [`EngineError::Moving`] while it is
    /// being kept already; [`DownloadError::FolderUnavailable`]
    /// when the library folder is away; what the engine failed with (the
    /// torrent then stays in the cache, or, past its move, is finished on
    /// the next start); the database failing.
    pub fn promote(&self, id: DownloadId) -> Result<(), DownloadError> {
        // Under the lock: checked, its root ready, and marked as moving,
        // which keeps removal, eviction and an engine stop away from it.
        let mut after = After::default();
        let prepared = {
            let mut inner = self.lock();
            let prepared = self.ensure_loaded(&mut inner).and_then(|()| {
                let tracked = inner.rows.get(&id).ok_or(DownloadError::NotFound)?;
                let download = tracked.row.download.clone();
                if download.purpose != DownloadPurpose::Cache {
                    return Ok(None);
                }
                if inner.moving.contains(&id) {
                    return Err(EngineError::Moving.into());
                }
                let target = RootKind::library(download.kind);
                self.ready_library_root(&mut inner, target)?;
                let engine = self.ensure_engine(&mut inner, &mut after)?;
                inner.moving.insert(id);
                Ok(Some((engine, download.info_hash, target)))
            });
            after.notify = Some(self.activity_list(&mut inner));
            prepared
        };
        self.run(after);
        let Some((engine, hash, target)) = prepared? else {
            return Ok(());
        };
        // Without it: a copy across disks takes minutes, and the rows,
        // the stats and every other download go on meanwhile.
        let moved = engine.move_to(hash, target);
        // Under the lock again: recorded as a download, if it still is
        // the cached one that moved.
        let mut after = After::default();
        let result = {
            let mut inner = self.lock();
            inner.moving.remove(&id);
            let result = self.promoted_after_move(&mut inner, &mut after, id, &engine, moved);
            self.stop_if_idle(&mut inner);
            after.notify = Some(self.activity_list(&mut inner));
            result
        };
        self.run(after);
        result
    }

    /// What a Keep's move ended with, recorded: the download becomes a
    /// download when the engine has its torrent in the library root.
    fn promoted_after_move(
        &self,
        inner: &mut Inner,
        after: &mut After,
        id: DownloadId,
        engine: &Arc<dyn Engine>,
        moved: Result<(), EngineError>,
    ) -> Result<(), DownloadError> {
        let Some(download) = inner.rows.get(&id).map(|t| t.row.download.clone()) else {
            // Gone meanwhile: nothing of it is ours to record. Its torrent,
            // wherever it is, is the removal's.
            return moved.map_err(Into::into);
        };
        if download.purpose != DownloadPurpose::Cache {
            return moved.map_err(Into::into);
        }
        let target = RootKind::library(download.kind);
        match moved {
            Ok(()) => {}
            Err(e @ EngineError::Io(..)) => {
                // Past its commit, the torrent may be in the library
                // root already: the engine says where it is.
                let moved = engine
                    .stats()
                    .iter()
                    .any(|s| s.info_hash == download.info_hash && s.root == target);
                if !moved {
                    return Err(e.into());
                }
                tracing::warn!(
                    "{id} moved to the library, the rest on the next start: {}",
                    engine_log(&e)
                );
            }
            Err(e) => return Err(e.into()),
        }
        self.promoted(inner, after, id);
        Ok(())
    }

    /// Records a cached download whose torrent is in the library root as
    /// a download, and hands a complete one to placement.
    pub(super) fn promoted(&self, inner: &mut Inner, after: &mut After, id: DownloadId) {
        if let Err(e) = self.store.download_promote(id) {
            tracing::warn!("cannot record {id} as kept: {e}");
            return;
        }
        let Ok(Some(download)) = self.store.download(id) else {
            return;
        };
        let state = download.state;
        if let Some(tracked) = inner.rows.get_mut(&id) {
            tracked.row.download = download;
        }
        inner.playing.remove(&id);
        if matches!(state, DownloadState::Seeding | DownloadState::Done) {
            match self.set_state(inner, id, DownloadState::Placing, None) {
                Ok(()) => after.complete.push(id),
                Err(e) => tracing::warn!("cannot hand {id} to placement: {e}"),
            }
        }
    }

    /// The library root of `kind`, made for the first download of its
    /// kind, as [`DownloadService::start`] makes the manga one: with any
    /// other download of that kind recorded, a missing root is a disk
    /// that is away.
    pub(super) fn ready_library_root(
        &self,
        inner: &mut Inner,
        kind: RootKind,
    ) -> Result<(), DownloadError> {
        let root = match kind {
            RootKind::Manga => Some(self.engine_root()),
            RootKind::Anime => self.anime_engine_root.clone(),
            RootKind::Cache => None,
        };
        let Some(root) = root else {
            return Err(DownloadError::FolderUnavailable);
        };
        if root.is_dir() {
            return Ok(());
        }
        let media = match kind {
            RootKind::Anime => domain::library::MediaKind::Anime,
            _ => domain::library::MediaKind::Manga,
        };
        let others = self.store.downloads()?.into_iter().any(|d| {
            d.kind == media
                && d.purpose == DownloadPurpose::Download
                && !matches!(d.state, DownloadState::Done | DownloadState::Removed)
        });
        if others {
            return Err(inner.unavailable());
        }
        super::create_root(&root)
    }
}

/// Whether a download in `state` is still fetching, or about to.
fn coming(state: DownloadState) -> bool {
    matches!(
        state,
        DownloadState::Metadata
            | DownloadState::Queued
            | DownloadState::Downloading
            | DownloadState::Verifying
    )
}
