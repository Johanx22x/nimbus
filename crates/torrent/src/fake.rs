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
//! [`FakeEngine::complete`] move a download along,
//! [`FakeEngine::add_uploaded`] and [`FakeEngine::set_rates`] stand in
//! for the peers, [`FakeEngine::fail`] stops one, [`FakeEngine::fail_next`]
//! fails the next call. The seeding policy runs as in the real engine, on
//! every [`Engine::stats`] call, by the clock given to
//! [`FakeEngine::with_clock`]; reported rates are held to the rate caps.
//! It writes no file of a torrent; on a restart, what it has of one is
//! what its check finds there: the selected files present at their full
//! size, or all of them for a finished torrent.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use domain::download::InfoHash;

use crate::engine::{
    AddRequest, Engine, EngineError, Failure, InspectOptions, NetworkSettings, RemoveData, Source,
    Stats, TorrentState, added_bytes, check_selection, has_peer_source, revalidate, selected_bytes,
};
use crate::metainfo::Metainfo;
use crate::root::{Root, Saved};
use crate::seeding::{Clock, Meter, SeedEnd, SeedLimits, SystemClock, seeding_done};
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
    clock: Arc<dyn Clock>,
    fail_next: Option<EngineError>,
    stopped: bool,
}

#[derive(Default)]
struct Torrent {
    saved: Option<Saved>,
    have: u64,
    /// The scripted upload counter, as the real engine's per-run one.
    raw_uploaded: u64,
    meter: Meter,
    /// Scripted rates, before the caps.
    rates: (u64, u64),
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
                // A finished torrent had all of its files; any other has
                // what its check finds on disk.
                let have = match (&entry.saved, &inner.root) {
                    (Some(saved), _) if saved.finished.is_some() => {
                        selected_bytes(&saved.metainfo, &saved.selected)
                    }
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
                        failure,
                        ..Torrent::default()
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
                clock: Arc::new(SystemClock::new()),
                fail_next: None,
                stopped: false,
            }),
            subscribers: Mutex::new(Subscribers::default()),
        }
    }

    /// Counts seeding time by `clock` from now on.
    #[must_use]
    pub fn with_clock(self, clock: Arc<dyn Clock>) -> Self {
        self.lock().clock = clock;
        self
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
            if !t.is_finished() {
                let selected = t.selected_bytes();
                t.have = bytes.min(selected);
            }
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
        self.mutate(torrent, |t| {
            t.raw_uploaded = t.raw_uploaded.saturating_add(bytes);
        })
    }

    /// Sets the rates a download would have with no caps, bytes per
    /// second; [`Engine::stats`] reports them held to
    /// [`NetworkSettings::rate_limits`], and only while it transfers.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn set_rates(
        &self,
        torrent: InfoHash,
        download: u64,
        upload: u64,
    ) -> Result<(), EngineError> {
        self.mutate(torrent, |t| t.rates = (download, upload))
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

    /// Publishes a snapshot. It is taken and sent under the engine's
    /// lock, so two calls on two threads reach a reader in the order
    /// their snapshots were taken, never an older one last.
    fn notify(&self) {
        let mut inner = self.lock();
        let stats = Self::snapshot(&mut inner);
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .publish(&stats);
    }

    /// The numbers now, as [`Engine::stats`] gives them.
    fn snapshot(inner: &mut Inner) -> Vec<Stats> {
        if inner.stopped {
            return Vec::new();
        }
        inner.tick();
        let caps = inner.network.rate_limits;
        let cap = |rate: u64, cap: Option<std::num::NonZeroU32>| {
            cap.map_or(rate, |c| rate.min(u64::from(c.get())))
        };
        inner
            .torrents
            .iter()
            .map(|(hash, t)| {
                let state = t.state();
                let (down, up) = match state {
                    TorrentState::Downloading => (t.rates.0, t.rates.1),
                    TorrentState::Seeding => (0, t.rates.1),
                    _ => (0, 0),
                };
                Stats {
                    info_hash: *hash,
                    state,
                    selected_bytes: t.selected_bytes(),
                    have_bytes: t.have,
                    uploaded_bytes: t.saved.as_ref().map_or(0, |s| s.uploaded),
                    download_rate: cap(down, caps.download),
                    upload_rate: cap(up, caps.upload),
                    peers: 0,
                    seeders: 0,
                    seeding_time: t.saved.as_ref().map_or(Duration::ZERO, |s| s.seeding),
                    seed_limits: inner.limits_of(t),
                    private: t.saved.as_ref().is_some_and(|s| s.metainfo.private),
                    ratio_waived: t
                        .saved
                        .as_ref()
                        .is_some_and(|s| s.ratio_waived(inner.network.seeding)),
                }
            })
            .collect()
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

    fn is_finished(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| s.finished.is_some())
    }

    fn is_complete(&self) -> bool {
        let selected = self.selected_bytes();
        self.failure.is_none() && selected > 0 && self.have >= selected
    }

    fn state(&self) -> TorrentState {
        let paused = self.saved.as_ref().is_some_and(|s| s.paused);
        match (&self.failure, self.saved.as_ref().and_then(|s| s.finished)) {
            (Some(f), _) => TorrentState::Failed(f.clone()),
            (None, Some(end)) => TorrentState::Finished(end),
            (None, None) if paused => TorrentState::Paused,
            (None, None) if self.is_complete() => TorrentState::Seeding,
            (None, None) => TorrentState::Downloading,
        }
    }
}

impl Inner {
    /// A policy tick: counts, seeding time, and the seeding limits, as the
    /// real engine's tick does.
    fn tick(&mut self) {
        let now = self.clock.now();
        let default = self.network.seeding;
        let root = self.root.clone();
        for t in self.torrents.values_mut() {
            if t.failure.is_some() || t.is_finished() {
                continue;
            }
            let state = t.state();
            let raw = t.raw_uploaded;
            let complete = t.is_complete();
            let Some(saved) = t.saved.as_mut() else {
                continue;
            };
            // One run for the whole life of the fake: its counter never restarts.
            saved.uploaded = saved.uploaded.saturating_add(t.meter.uploaded(raw, false));
            saved.seeding = saved
                .seeding
                .saturating_add(t.meter.seeded(state == TorrentState::Seeding, now));
            let size = selected_bytes(&saved.metainfo, &saved.selected);
            let limits = saved.limits_or(default);
            let end = complete
                .then(|| seeding_done(&limits, saved.uploaded, size, saved.seeding))
                .flatten();
            if let Some(end) = end {
                saved.finished = Some(end);
                t.meter.saved(now);
            } else if !t.meter.save_due(now) {
                continue;
            }
            // A failed save keeps the counts in memory, for the next one.
            if let Some(root) = &root {
                let _ = root.save(saved);
            }
        }
    }

    fn limits_of(&self, t: &Torrent) -> SeedLimits {
        t.saved
            .as_ref()
            .map_or(self.network.seeding, |s| s.limits_or(self.network.seeding))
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
            let saved = Saved::new(metainfo, selected, request.paused, request.seeding);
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
                    ..Torrent::default()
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
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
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

    fn set_seeding(
        &self,
        torrent: InfoHash,
        limits: Option<SeedLimits>,
    ) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            let root = inner.root.clone();
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            let saved = t.saved.as_mut().ok_or(EngineError::NotFound)?;
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
            saved.limits = limits;
            if let Some(root) = &root {
                root.save(saved)?;
            }
        }
        self.notify();
        Ok(())
    }

    fn stop_seeding(&self, torrent: InfoHash) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            inner.tick();
            let now = inner.clock.now();
            let root = inner.root.clone();
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if t.is_finished() {
                return Ok(());
            }
            if !t.is_complete() {
                return Err(EngineError::NotComplete);
            }
            let saved = t.saved.as_mut().ok_or(EngineError::NotComplete)?;
            saved.finished = Some(SeedEnd::Stopped);
            t.meter.saved(now);
            if let Some(root) = &root {
                root.save(saved)?;
            }
        }
        self.notify();
        Ok(())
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
        Self::snapshot(&mut self.lock())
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

    fn set_network(&self, mut settings: NetworkSettings) -> Result<(), EngineError> {
        settings.check()?;
        settings.rate_limits = settings.rate_limits.raised();
        self.begin()?.network = settings;
        Ok(())
    }

    fn shutdown(&self) {
        {
            let mut inner = self.lock();
            if !inner.stopped {
                // The counts as they are now, as the real engine saves them.
                inner.tick();
                if let Some(root) = &inner.root {
                    for saved in inner.torrents.values().filter_map(|t| t.saved.as_ref()) {
                        let _ = root.save(saved);
                    }
                }
            }
            inner.stopped = true;
        }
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
            // The counts up to now, before the state changes.
            inner.tick();
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if t.is_finished() {
                // Nothing to stop; nothing to start again.
                return if paused {
                    Ok(())
                } else {
                    Err(EngineError::Finished)
                };
            }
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
