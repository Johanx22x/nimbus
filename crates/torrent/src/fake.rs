// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory [`Engine`] for other crates' tests and for building
//! screens before the real engine is wired in, behind the `test-support`
//! feature. It never touches the network.
//!
//! It keeps the real engine's rules where they are visible from outside:
//! validated metainfo only, v2-only torrents refused (librqbit 9.1.0
//! handles v1 and hybrids), selections checked, one folder per torrent
//! under its root when it has roots, state saved there so a new
//! [`FakeEngine::with_roots`] on the same roots resumes, moves between
//! roots journalled and settled as the real engine does them, the
//! stream cache swept on start. Without roots ([`FakeEngine::new`])
//! nothing is written anywhere, and every kind of root is there.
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
    AddRequest, Engine, EngineError, Failure, InspectOptions, NetworkSettings, RemoveData,
    RootKind, Roots, Source, Stats, TorrentState, added_bytes, check_selection, has_peer_source,
    revalidate, selected_bytes,
};
use crate::metainfo::Metainfo;
use crate::root::{Root, RootSet, Saved, Transfer, relocate, settle_now};
use crate::seeding::{Clock, Meter, SeedEnd, SeedLimits, SystemClock, seeding_done};
use crate::subscribers::Subscribers;

/// The in-memory engine.
pub struct FakeEngine {
    inner: Mutex<Inner>,
    subscribers: Mutex<Subscribers>,
}

struct Inner {
    roots: Option<RootSet>,
    transfer: Transfer,
    swarm: Vec<Metainfo>,
    torrents: BTreeMap<InfoHash, Torrent>,
    network: NetworkSettings,
    clock: Arc<dyn Clock>,
    fail_next: Option<EngineError>,
    stopped: bool,
}

#[derive(Default)]
struct Torrent {
    /// The root it is in; `None` only without roots.
    root: Option<Root>,
    kind: RootKind,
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

    /// An engine on a manga root only, as [`FakeEngine::with_roots`].
    ///
    /// # Errors
    ///
    /// As [`crate::session::Session::start`] for the root.
    pub fn with_root(root: &Path) -> Result<Self, EngineError> {
        Self::with_roots(&Roots::manga(root.to_owned()))
    }

    /// An engine on `roots`, as [`crate::session::Session::start`] opens
    /// them: moves cut short settled, the stream cache swept, and what a
    /// previous engine on them saved resumed.
    ///
    /// # Errors
    ///
    /// As [`crate::session::Session::start`] for the roots.
    pub fn with_roots(roots: &Roots) -> Result<Self, EngineError> {
        let roots = RootSet::open(roots)?;
        roots.recover();
        let loaded = roots.load()?;
        if let Ok(cache) = roots.get(RootKind::Cache) {
            cache.sweep(
                &loaded
                    .iter()
                    .filter(|(kind, _)| roots.same(*kind, RootKind::Cache))
                    .map(|(_, l)| l.info_hash)
                    .collect(),
            );
        }
        let engine = Self::build(Some(roots));
        {
            let mut inner = engine.lock();
            for (kind, entry) in loaded {
                let root = inner.roots.as_ref().and_then(|r| r.get(kind).ok()).cloned();
                let failure = match (&entry.saved, entry.folder_ok) {
                    (None, _) => Some(Failure::BadState),
                    (Some(_), false) => Some(Failure::FolderMissing),
                    (Some(_), true) => None,
                };
                // A finished torrent had all of its files; any other has
                // what its check finds on disk.
                let have = match (&entry.saved, &root) {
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
                        root,
                        kind,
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

    fn build(roots: Option<RootSet>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                roots,
                transfer: Transfer::Auto,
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

    /// Moves between roots by the verified copy, as between two file
    /// systems, even on one.
    #[must_use]
    pub fn copying_moves(self) -> Self {
        self.lock().transfer = Transfer::Copy;
        self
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

    fn notify(&self) {
        let stats = self.stats();
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .publish(&stats);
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
    fn save(&self, saved: &Saved) -> Result<(), EngineError> {
        self.root.as_ref().map_or(Ok(()), |root| root.save(saved))
    }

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
            if let Some(root) = &t.root {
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
            let root = match &inner.roots {
                Some(roots) => Some(roots.get(request.root)?.clone()),
                None => None,
            };
            if let Some(root) = &root {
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
                    root,
                    kind: request.root,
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
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            let saved = t.saved.as_mut().ok_or(EngineError::NotFound)?;
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
            let selected = check_selection(&saved.metainfo, files)?;
            if let Some(root) = &t.root {
                root.check_space(added_bytes(&saved.metainfo, &saved.selected, &selected))?;
            }
            saved.selected = selected;
            let saved = saved.clone();
            let selected = t.selected_bytes();
            t.have = t.have.min(selected);
            t.save(&saved)?;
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
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            let saved = t.saved.as_mut().ok_or(EngineError::NotFound)?;
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
            saved.limits = limits;
            if let Some(root) = &t.root {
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
            if let Some(root) = &t.root {
                root.save(saved)?;
            }
        }
        self.notify();
        Ok(())
    }

    fn remove(
        &self,
        torrent: InfoHash,
        data: RemoveData,
        root: RootKind,
    ) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            let gone = inner.torrents.remove(&torrent);
            let mut removed = gone.is_some();
            // Its own root; one the engine no longer knows, only the root
            // the caller names, and nothing when the engine lacks it.
            let roots: Vec<Root> = match (gone.and_then(|t| t.root), &inner.roots) {
                (Some(own), _) => vec![own],
                (None, Some(roots)) => roots.get(root).ok().cloned().into_iter().collect(),
                (None, None) => Vec::new(),
            };
            for root in &roots {
                removed |= root.forget(torrent)?;
                root.clear_move(torrent)?;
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

    fn move_to(&self, torrent: InfoHash, to: RootKind) -> Result<(), EngineError> {
        {
            let mut inner = self.begin()?;
            inner.tick();
            let dest = match &inner.roots {
                Some(roots) => Some(roots.get(to)?.clone()),
                None => None,
            };
            let transfer = inner.transfer;
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            let (Some(from), Some(dest)) = (t.root.clone(), dest) else {
                // Without roots there is nothing on disk to move.
                t.kind = to;
                drop(inner);
                self.notify();
                return Ok(());
            };
            if from.path() == dest.path() {
                t.kind = to;
                return Ok(());
            }
            if t.failure.is_some() {
                return Err(EngineError::Engine(
                    "a failed download cannot be moved".to_owned(),
                ));
            }
            let saved = t.saved.clone().ok_or(EngineError::NotFound)?;
            let result = match relocate(&from, &dest, to, &saved, transfer) {
                Ok(()) => Ok(()),
                Err(m) if m.committed => {
                    let _ = settle_now(&from, &dest, torrent);
                    Err(m.error)
                }
                Err(m) => return Err(m.error),
            };
            t.kind = to;
            t.root = Some(dest);
            drop(inner);
            self.notify();
            result
        }
    }

    fn stats(&self) -> Vec<Stats> {
        let mut inner = self.lock();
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
                    root: t.kind,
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
                for t in inner.torrents.values() {
                    if let Some(saved) = &t.saved {
                        let _ = t.save(saved);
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
                t.save(&saved)?;
            }
        }
        self.notify();
        Ok(())
    }
}
