// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory [`Engine`] for other crates' tests and for building
//! screens before the real engine is wired in, behind the `test-support`
//! feature. It never touches the network.
//!
//! It keeps the real engine's rules where they are visible from outside:
//! validated metainfo only, v2-only torrents refused (librqbit 9.1.0
//! handles v1 and hybrids), selections checked, one folder per torrent
//! under the root when it has one, state saved there so a new
//! [`FakeEngine::with_root`] on the same root resumes. Without a root
//! ([`FakeEngine::new`]) nothing is written anywhere.
//!
//! The swarm is scripted: [`FakeEngine::publish`] makes a torrent's
//! metadata reachable by magnet link, [`FakeEngine::set_have`] and
//! [`FakeEngine::complete`] move a download along, [`FakeEngine::fail`]
//! stops one, [`FakeEngine::fail_next`] fails the next call. It writes
//! no file of a torrent; on a restart, what it has of one is what its
//! check finds there: the selected files present at their full size.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use domain::download::InfoHash;

use crate::engine::{
    AddRequest, Engine, EngineError, Failure, InspectOptions, NetworkSettings, RemoveData, Source,
    Stats, TorrentState, added_bytes, check_selection, has_peer_source, revalidate, selected_bytes,
};
use crate::metainfo::Metainfo;
use crate::root::{Root, Saved};
use crate::subscribers::Subscribers;

/// The in-memory engine.
pub struct FakeEngine {
    inner: Mutex<Inner>,
    subscribers: Mutex<Subscribers>,
}

struct Inner {
    root: Option<Root>,
    swarm: Vec<Metainfo>,
    torrents: BTreeMap<InfoHash, Torrent>,
    network: NetworkSettings,
    fail_next: Option<EngineError>,
    stopped: bool,
}

struct Torrent {
    saved: Option<Saved>,
    have: u64,
    uploaded: u64,
    failure: Option<Failure>,
}

impl Default for FakeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeEngine {
    /// An engine with no root: nothing on disk.
    #[must_use]
    pub fn new() -> Self {
        Self::build(None)
    }

    /// An engine on a root, as [`crate::session::Session::start`] opens
    /// it, resuming what a previous engine on it saved.
    ///
    /// # Errors
    ///
    /// As [`crate::session::Session::start`] for the root.
    pub fn with_root(root: &Path) -> Result<Self, EngineError> {
        let root = Root::open(root)?;
        let loaded = root.load()?;
        let engine = Self::build(Some(root));
        {
            let mut inner = engine.lock();
            for entry in loaded {
                let failure = match (&entry.saved, entry.folder_ok) {
                    (None, _) => Some(Failure::BadState),
                    (Some(_), false) => Some(Failure::FolderMissing),
                    (Some(_), true) => None,
                };
                let have = match (&entry.saved, &inner.root) {
                    (Some(saved), Some(root)) if failure.is_none() => {
                        on_disk(root, entry.info_hash, saved)
                    }
                    _ => 0,
                };
                inner.torrents.insert(
                    entry.info_hash,
                    Torrent {
                        saved: entry.saved,
                        have,
                        uploaded: 0,
                        failure,
                    },
                );
            }
        }
        Ok(engine)
    }

    fn build(root: Option<Root>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                root,
                swarm: Vec::new(),
                torrents: BTreeMap::new(),
                network: NetworkSettings::default(),
                fail_next: None,
                stopped: false,
            }),
            subscribers: Mutex::new(Subscribers::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes a torrent's metadata reachable through its magnet link.
    pub fn publish(&self, metainfo: Metainfo) {
        self.lock().swarm.push(metainfo);
    }

    /// Sets how many selected bytes a download has, capped at its
    /// selection.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn set_have(&self, torrent: InfoHash, bytes: u64) -> Result<(), EngineError> {
        self.mutate(torrent, |t| {
            let selected = t.selected_bytes();
            t.have = bytes.min(selected);
        })
    }

    /// Completes a download: every selected byte received.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn complete(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.set_have(torrent, u64::MAX)
    }

    /// Adds to a download's upload count.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn add_uploaded(&self, torrent: InfoHash, bytes: u64) -> Result<(), EngineError> {
        self.mutate(torrent, |t| t.uploaded = t.uploaded.saturating_add(bytes))
    }

    /// Stops a download with `failure`, as the engine would.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn fail(&self, torrent: InfoHash, failure: Failure) -> Result<(), EngineError> {
        self.mutate(torrent, |t| t.failure = Some(failure))
    }

    /// Fails the next engine call with `error`.
    pub fn fail_next(&self, error: EngineError) {
        self.lock().fail_next = Some(error);
    }

    fn mutate(&self, torrent: InfoHash, f: impl FnOnce(&mut Torrent)) -> Result<(), EngineError> {
        {
            let mut inner = self.lock();
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            f(t);
        }
        self.notify();
        Ok(())
    }

    /// Starts a call: stopped and scripted failures first.
    fn begin(&self) -> Result<MutexGuard<'_, Inner>, EngineError> {
        let mut inner = self.lock();
        if inner.stopped {
            return Err(EngineError::Stopped);
        }
        if let Some(e) = inner.fail_next.take() {
            return Err(e);
        }
        Ok(inner)
    }

    fn notify(&self) {
        let stats = self.stats();
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .publish(&stats);
    }

    fn save(inner: &Inner, saved: &Saved) -> Result<(), EngineError> {
        match &inner.root {
            Some(root) => root.save(saved),
            None => Ok(()),
        }
    }
}

/// The selected bytes a restart's check finds on disk: the selected
/// files that are there at their full size, as the real engine's check
/// of the pieces would.
fn on_disk(root: &Root, hash: InfoHash, saved: &Saved) -> u64 {
    let folder = root.folder(hash);
    saved
        .metainfo
        .files
        .iter()
        .filter(|f| saved.selected.contains(&f.index))
        .filter(|f| {
            let path = f.path.iter().fold(folder.clone(), |p, c| p.join(c));
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == f.length)
        })
        .map(|f| f.length)
        .sum()
}

impl Torrent {
    fn selected_bytes(&self) -> u64 {
        self.saved
            .as_ref()
            .map_or(0, |s| selected_bytes(&s.metainfo, &s.selected))
    }
}

impl Engine for FakeEngine {
    fn inspect(&self, source: Source, options: &InspectOptions) -> Result<Metainfo, EngineError> {
        let deadline = Instant::now() + options.timeout;
        let magnet = match source {
            Source::Torrent(metainfo) => {
                drop(self.begin()?);
                if metainfo.info_hashes.v1().is_none() {
                    return Err(EngineError::Unsupported("v2-only torrents"));
                }
                revalidate(&metainfo)?;
                return Ok(metainfo);
            }
            Source::Magnet(magnet) => magnet,
        };
        let network = self.begin()?.network.clone();
        if magnet.info_hashes().v1().is_none() {
            return Err(EngineError::Unsupported("v2-only magnet links"));
        }
        if !has_peer_source(&magnet, &network, options) {
            return Err(EngineError::NoPeerSource);
        }
        loop {
            {
                let inner = self.lock();
                if inner.stopped {
                    return Err(EngineError::Stopped);
                }
                if let Some(found) = inner
                    .swarm
                    .iter()
                    .find(|m| m.info_hashes.matches(&magnet.info_hashes()))
                {
                    let mut metainfo = found.clone();
                    metainfo.trackers = magnet.trackers().to_vec();
                    return Ok(metainfo);
                }
            }
            if options.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(EngineError::MetadataTimeout);
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(10)));
        }
    }

    fn add(&self, request: AddRequest) -> Result<InfoHash, EngineError> {
        let hash = request.metainfo.info_hashes.primary();
        {
            let mut inner = self.begin()?;
            let metainfo = request.metainfo;
            if metainfo.info_hashes.v1().is_none() {
                return Err(EngineError::Unsupported("v2-only torrents"));
            }
            revalidate(&metainfo)?;
            if inner.torrents.contains_key(&hash) {
                return Err(EngineError::AlreadyAdded);
            }
            let selected = check_selection(&metainfo, &request.selected)?;
            let saved = Saved {
                metainfo,
                selected,
                paused: request.paused,
            };
            if let Some(root) = &inner.root {
                root.check_space(selected_bytes(&saved.metainfo, &saved.selected))?;
                root.create_folder(hash)?;
                if let Err(e) = root.save(&saved) {
                    let _ = root.forget(hash);
                    let _ = root.remove_folder(hash);
                    return Err(e);
                }
            }
            inner.torrents.insert(
                hash,
                Torrent {
                    saved: Some(saved),
                    have: 0,
                    uploaded: 0,
                    failure: None,
                },
            );
        }
        self.notify();
        Ok(hash)
    }

    fn select(&self, torrent: InfoHash, files: &[usize]) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            let root = inner.root.clone();
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            let saved = t.saved.as_mut().ok_or(EngineError::NotFound)?;
            let selected = check_selection(&saved.metainfo, files)?;
            if let Some(root) = &root {
                root.check_space(added_bytes(&saved.metainfo, &saved.selected, &selected))?;
            }
            saved.selected = selected;
            let saved = saved.clone();
            let selected = t.selected_bytes();
            t.have = t.have.min(selected);
            Self::save(&inner, &saved)?;
        }
        self.notify();
        Ok(())
    }

    fn pause(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.set_paused(torrent, true)
    }

    fn resume(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.set_paused(torrent, false)
    }

    fn remove(&self, torrent: InfoHash, data: RemoveData) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            let mut removed = inner.torrents.remove(&torrent).is_some();
            if let Some(root) = &inner.root {
                removed |= root.forget(torrent)?;
                if data == RemoveData::Delete {
                    removed |= root.remove_folder(torrent)?;
                }
            }
            if !removed {
                return Err(EngineError::NotFound);
            }
        }
        self.notify();
        Ok(())
    }

    fn stats(&self) -> Vec<Stats> {
        let inner = self.lock();
        if inner.stopped {
            return Vec::new();
        }
        inner
            .torrents
            .iter()
            .map(|(hash, t)| {
                let paused = t.saved.as_ref().is_some_and(|s| s.paused);
                let selected = t.selected_bytes();
                let state = match (&t.failure, paused) {
                    (Some(f), _) => TorrentState::Failed(f.clone()),
                    (None, true) => TorrentState::Paused,
                    (None, false) if selected > 0 && t.have >= selected => TorrentState::Seeding,
                    (None, false) => TorrentState::Downloading,
                };
                Stats {
                    info_hash: *hash,
                    state,
                    selected_bytes: selected,
                    have_bytes: t.have,
                    uploaded_bytes: t.uploaded,
                    download_rate: 0,
                    upload_rate: 0,
                    peers: 0,
                    seeders: 0,
                }
            })
            .collect()
    }

    fn subscribe(&self) -> async_channel::Receiver<Vec<Stats>> {
        let rx = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add();
        self.notify();
        rx
    }

    fn network(&self) -> NetworkSettings {
        let inner = self.lock();
        if inner.stopped {
            return NetworkSettings::default();
        }
        inner.network.clone()
    }

    fn set_network(&self, settings: NetworkSettings) -> Result<(), EngineError> {
        settings.check()?;
        self.begin()?.network = settings;
        Ok(())
    }

    fn shutdown(&self) {
        self.lock().stopped = true;
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close();
    }
}

impl FakeEngine {
    fn set_paused(&self, torrent: InfoHash, paused: bool) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if !paused && t.failure.is_some() {
                return Err(EngineError::Engine(
                    "a failed download cannot be resumed".to_owned(),
                ));
            }
            // Unreadable state: nothing to save, as in the real engine.
            if let Some(saved) = t.saved.as_mut() {
                saved.paused = paused;
                let saved = saved.clone();
                Self::save(&inner, &saved)?;
            }
        }
        self.notify();
        Ok(())
    }
}
