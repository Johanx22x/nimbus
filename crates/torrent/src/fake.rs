// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//! [`FakeEngine::hold_moves`] holds a move's copy, as a slow disk would,
//! with the torrent [`TorrentState::Moving`] and the engine answering.
//! It writes no file of a torrent; on a restart, what it has of one is
//! what its check finds there: the selected files present at their full
//! size, or all of them for a finished torrent.
//!
//! Streams ([`Engine::stream`]) are real routes on a real loopback
//! server, on a small runtime of the fake's own, started at the first
//! stream. Their bytes come from memory: [`FakeEngine::set_data`] gives
//! a torrent's content, [`FakeEngine::receive`] makes pieces of it
//! arrive (a read waits until they do), [`FakeEngine::set_peers`] and
//! [`FakeEngine::set_metadata_pending`] script what
//! [`crate::StreamHandle::status`] says. Pieces are checked against the
//! torrent's hashes as the real engine checks them, so content that does
//! not match cuts the response off.

use std::collections::BTreeMap;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use domain::download::InfoHash;

use crate::engine::{
    AddRequest, Engine, EngineError, Failure, InspectOptions, NetworkSettings, RemoveData,
    RootKind, Roots, Source, Stats, TorrentState, added_bytes, check_selection, has_peer_source,
    revalidate, selected_bytes,
};
use crate::metainfo::Metainfo;
use crate::root::{Root, RootSet, Saved, Transfer, relocate, settle_now};
use crate::seeding::{Clock, Meter, SeedEnd, SeedLimits, SystemClock, seeding_done};
use crate::streaming::{
    Backend, Bytes, Cursor, Layout, Ready, StreamHandle, Streams, View, ViewState,
};
use crate::subscribers::Subscribers;

/// The in-memory engine.
pub struct FakeEngine {
    inner: Arc<Mutex<Inner>>,
    subscribers: Mutex<Subscribers>,
    streams: Streams,
    /// The streams' runtime, started at the first stream.
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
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
    /// Moves wait here before they copy ([`FakeEngine::hold_moves`]).
    move_gate: Option<Arc<Gate>>,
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
    /// The torrent's content, for streams.
    data: Option<Arc<[u8]>>,
    /// The pieces in, of the whole torrent, for streams.
    pieces: Vec<bool>,
    /// Scripted peers.
    peers: u32,
    /// Scripted: the metadata is still being fetched.
    metadata_pending: bool,
    /// Bumped whenever pieces arrive, for the reads waiting on them.
    arrivals: Arrivals,
    /// Being moved to another root: its files are not to be touched.
    moving: bool,
}

/// A gate a move waits at, open once its [`MoveHold`] goes.
#[derive(Default)]
pub(crate) struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    /// Waits until the gate is open.
    pub(crate) fn wait(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self
                .opened
                .wait(open)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.opened.notify_all();
    }
}

/// Holds the moves that start from now on before their copy, until it is
/// dropped ([`FakeEngine::hold_moves`]).
pub struct MoveHold(Arc<Gate>);

impl MoveHold {
    /// A hold, and the gate it holds closed.
    pub(crate) fn new() -> (Self, Arc<Gate>) {
        let gate = Arc::new(Gate::default());
        (Self(Arc::clone(&gate)), gate)
    }
}

impl Drop for MoveHold {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// The arrivals signal of a torrent's pieces.
struct Arrivals(watch::Sender<u64>);

impl Default for Arrivals {
    fn default() -> Self {
        Self(watch::channel(0).0)
    }
}

impl Arrivals {
    fn bump(&self) {
        self.0.send_modify(|n| *n = n.wrapping_add(1));
    }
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
            streams: Streams::default(),
            runtime: Mutex::new(None),
            inner: Arc::new(Mutex::new(Inner {
                roots,
                transfer: Transfer::Auto,
                swarm: Vec::new(),
                torrents: BTreeMap::new(),
                network: NetworkSettings::default(),
                clock: Arc::new(SystemClock::new()),
                fail_next: None,
                stopped: false,
                move_gate: None,
            })),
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

    /// Holds every move that starts from now on before it copies, as a
    /// slow disk would, until the hold is dropped: the torrent is
    /// [`TorrentState::Moving`] meanwhile, and every other call answers.
    #[must_use]
    pub fn hold_moves(&self) -> MoveHold {
        let (hold, gate) = MoveHold::new();
        self.lock().move_gate = Some(gate);
        hold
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
        self.mutate(torrent, |t| {
            if let Some(saved) = &t.saved {
                t.pieces = vec![true; piece_count(&saved.metainfo)];
                t.arrivals.bump();
            }
        })?;
        self.set_have(torrent, u64::MAX)
    }

    /// Gives a torrent its content, for streams: every file's bytes in
    /// the torrent's order, padding included, [`Metainfo::total_size`]
    /// in all. Bytes that do not match the torrent's piece hashes are
    /// never served.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`]; [`EngineError::Mismatch`] when the
    /// length is not the torrent's.
    pub fn set_data(
        &self,
        torrent: InfoHash,
        data: impl Into<Arc<[u8]>>,
    ) -> Result<(), EngineError> {
        let data = data.into();
        let mut fits = true;
        self.mutate(torrent, |t| {
            fits = t
                .saved
                .as_ref()
                .is_some_and(|s| s.metainfo.total_size == data.len() as u64);
            if fits {
                t.data = Some(data);
                t.arrivals.bump();
            }
        })?;
        if fits {
            Ok(())
        } else {
            Err(EngineError::Mismatch("content length"))
        }
    }

    /// Makes the pieces under bytes `range` of file `file` arrive, as
    /// from peers: reads waiting on them go on, and the download's
    /// [`Stats::have_bytes`] counts the selected bytes they hold.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`]; [`EngineError::InvalidSelection`] for a
    /// file that is not there.
    pub fn receive(
        &self,
        torrent: InfoHash,
        file: usize,
        range: Range<u64>,
    ) -> Result<(), EngineError> {
        let mut found = true;
        self.mutate(torrent, |t| {
            let Some(saved) = &t.saved else {
                found = false;
                return;
            };
            let metainfo = &saved.metainfo;
            let Some(offset) = file_offset(metainfo, file) else {
                found = false;
                return;
            };
            let len = metainfo.files[file].length;
            let (start, end) = (range.start.min(len), range.end.min(len));
            if t.pieces.is_empty() {
                t.pieces = vec![false; piece_count(metainfo)];
            }
            if start < end {
                let pl = metainfo.piece_length;
                let first = (offset + start) / pl;
                let last = (offset + end - 1) / pl;
                for piece in first..=last {
                    if let Some(p) = usize::try_from(piece)
                        .ok()
                        .and_then(|i| t.pieces.get_mut(i))
                    {
                        *p = true;
                    }
                }
            }
            let covered = covered_bytes(saved, &t.pieces);
            t.have = t.have.max(covered).min(t.selected_bytes());
            t.arrivals.bump();
        })?;
        if found {
            Ok(())
        } else {
            Err(EngineError::InvalidSelection)
        }
    }

    /// Sets how many peers a download has, as [`Stats::peers`] and
    /// [`crate::StreamStatus::peers`] report them.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn set_peers(&self, torrent: InfoHash, peers: u32) -> Result<(), EngineError> {
        self.mutate(torrent, |t| t.peers = peers)
    }

    /// Makes a download's streams say the metadata is still being
    /// fetched ([`crate::StreamPhase::Metadata`]), or stop saying so.
    ///
    /// # Errors
    ///
    /// [`EngineError::NotFound`].
    pub fn set_metadata_pending(
        &self,
        torrent: InfoHash,
        pending: bool,
    ) -> Result<(), EngineError> {
        self.mutate(torrent, |t| t.metadata_pending = pending)
    }

    /// The streams' runtime, started when first needed.
    fn stream_runtime(&self) -> Result<tokio::runtime::Handle, EngineError> {
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        if runtime.is_none() {
            *runtime = Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .thread_name("nimbus-fake-stream")
                    .enable_all()
                    .build()
                    .map_err(|e| EngineError::Io("start the stream runtime", e.kind()))?,
            );
        }
        runtime
            .as_ref()
            .map(|r| r.handle().clone())
            .ok_or(EngineError::Stopped)
    }

    /// Stops the streams and their runtime without waiting.
    fn stop_streams(&self) {
        self.streams.shutdown();
        if let Some(runtime) = self
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            runtime.shutdown_background();
        }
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
                    root: t.kind,
                    state,
                    selected_bytes: t.selected_bytes(),
                    have_bytes: t.have,
                    uploaded_bytes: t.saved.as_ref().map_or(0, |s| s.uploaded),
                    download_rate: cap(down, caps.download),
                    upload_rate: cap(up, caps.upload),
                    peers: t.peers,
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
}

/// How many pieces a torrent has.
fn piece_count(metainfo: &Metainfo) -> usize {
    usize::try_from(metainfo.total_size.div_ceil(metainfo.piece_length)).unwrap_or(0)
}

/// Where file `file` starts in the torrent.
fn file_offset(metainfo: &Metainfo, file: usize) -> Option<u64> {
    metainfo.files.get(file)?;
    Some(metainfo.files[..file].iter().map(|f| f.length).sum())
}

/// The selected bytes under the pieces in `pieces`.
fn covered_bytes(saved: &Saved, pieces: &[bool]) -> u64 {
    let pl = saved.metainfo.piece_length;
    let mut offset = 0u64;
    let mut covered = 0u64;
    for f in &saved.metainfo.files {
        let (start, end) = (offset, offset + f.length);
        offset = end;
        if !saved.selected.contains(&f.index) || start == end {
            continue;
        }
        for piece in start / pl..=(end - 1) / pl {
            let held = usize::try_from(piece)
                .ok()
                .and_then(|i| pieces.get(i))
                .is_some_and(|&h| h);
            if held {
                let (ps, pe) = (piece * pl, (piece + 1) * pl);
                covered += pe.min(end) - ps.max(start);
            }
        }
    }
    covered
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
        if self.moving {
            return TorrentState::Moving;
        }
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
            if t.failure.is_some() || t.is_finished() || t.moving {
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
            if t.moving {
                return Err(EngineError::Moving);
            }
            let saved = t.saved.as_mut().ok_or(EngineError::NotFound)?;
            let selected = check_selection(&saved.metainfo, files)?;
            if saved.finished.is_some() && selected.iter().all(|i| saved.selected.contains(i)) {
                // Every file it was given is in: only files added reopen it.
                return Ok(());
            }
            if let Some(root) = &t.root {
                root.check_space(added_bytes(&saved.metainfo, &saved.selected, &selected))?;
            }
            if saved.finished.take().is_some() {
                // Reopened, and started, to fetch the files added.
                saved.paused = false;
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
            if t.moving {
                return Err(EngineError::Moving);
            }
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
            if t.moving {
                return Err(EngineError::Moving);
            }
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
            if inner.torrents.get(&torrent).is_some_and(|t| t.moving) {
                return Err(EngineError::Moving);
            }
            self.streams.close(torrent);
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
        // Marked as moving under the lock, copied without it, as the real
        // engine does, so a slow copy holds up no other call.
        let (from, dest, saved, transfer, gate) = {
            let mut inner = self.begin()?;
            inner.tick();
            let dest = match &inner.roots {
                Some(roots) => Some(roots.get(to)?.clone()),
                None => None,
            };
            let transfer = inner.transfer;
            let gate = inner.move_gate.clone();
            let t = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if t.moving {
                return Err(EngineError::Moving);
            }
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
            t.moving = true;
            (from, dest, saved, transfer, gate)
        };
        self.notify();
        if let Some(gate) = gate {
            gate.wait();
        }
        let moved = relocate(&from, &dest, to, &saved, transfer);
        let committed = match &moved {
            Ok(()) => true,
            Err(m) if m.committed => {
                let _ = settle_now(&from, &dest, torrent);
                true
            }
            Err(_) => false,
        };
        {
            let mut inner = self.lock();
            if let Some(t) = inner.torrents.get_mut(&torrent) {
                t.moving = false;
                if committed {
                    t.kind = to;
                    t.root = Some(dest);
                }
            }
        }
        self.notify();
        moved.map_err(|m| m.error)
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

    fn stream(&self, torrent: InfoHash, file: usize) -> Result<StreamHandle, EngineError> {
        let layout = {
            let inner = self.begin()?;
            let t = inner.torrents.get(&torrent).ok_or(EngineError::NotFound)?;
            if t.failure.is_some() {
                return Err(EngineError::Engine(
                    "a failed download cannot be streamed".to_owned(),
                ));
            }
            let saved = t.saved.as_ref().ok_or(EngineError::NotFound)?;
            if !saved.selected.contains(&file) {
                return Err(EngineError::InvalidSelection);
            }
            Layout::new(&saved.metainfo, file).ok_or(EngineError::InvalidSelection)?
        };
        let runtime = self.stream_runtime()?;
        let backend = Arc::new(FakeStream {
            inner: Arc::downgrade(&self.inner),
            torrent,
            layout: layout.clone(),
        });
        self.streams.open(&runtime, torrent, file, layout, backend)
    }

    fn shutdown(&self) {
        self.stop_streams();
        {
            let mut inner = self.lock();
            if !inner.stopped {
                // The counts as they are now, as the real engine saves them.
                inner.tick();
                // Not one being moved: the move saves it where it lands.
                for t in inner.torrents.values().filter(|t| !t.moving) {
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

impl Drop for FakeEngine {
    fn drop(&mut self) {
        // A runtime must not be dropped inside another one's tasks.
        self.stop_streams();
    }
}

/// A stream of one of the fake's torrents.
struct FakeStream {
    inner: Weak<Mutex<Inner>>,
    torrent: InfoHash,
    layout: Layout,
}

impl FakeStream {
    fn with<T>(
        inner: &Weak<Mutex<Inner>>,
        torrent: InfoHash,
        f: impl FnOnce(&Torrent) -> T,
    ) -> Option<T> {
        let inner = inner.upgrade()?;
        let inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.stopped {
            return None;
        }
        inner.torrents.get(&torrent).map(f)
    }
}

impl Backend for FakeStream {
    fn cursor(&self) -> Box<dyn Cursor> {
        Box::new(FakeCursor {
            inner: self.inner.clone(),
            torrent: self.torrent,
            first: self.layout.first_piece(),
            layout: self.layout.clone(),
        })
    }

    fn bytes(&self) -> Arc<dyn Bytes> {
        Arc::new(FakeBytes {
            inner: self.inner.clone(),
            torrent: self.torrent,
        })
    }

    fn view(&self) -> View {
        let first = usize::try_from(self.layout.first_piece()).unwrap_or(usize::MAX);
        let pieces = self.layout.pieces();
        Self::with(&self.inner, self.torrent, |t| {
            let state = match t.state() {
                TorrentState::Failed(f) => ViewState::Failed(f),
                TorrentState::Finished(_) => ViewState::Finished,
                _ if t.metadata_pending => ViewState::Metadata,
                TorrentState::Checking | TorrentState::Moving => ViewState::Checking,
                TorrentState::Paused => ViewState::Paused,
                TorrentState::Downloading | TorrentState::Seeding => ViewState::Live,
            };
            View {
                have: (0..pieces)
                    .map(|rel| t.pieces.get(first.saturating_add(rel)).is_some_and(|&h| h))
                    .collect(),
                peers: t.peers,
                download_rate: if state == ViewState::Live {
                    t.rates.0
                } else {
                    0
                },
                state,
            }
        })
        .unwrap_or_else(View::gone)
    }

    fn prefetch(
        &self,
        _permits: Arc<tokio::sync::Semaphore>,
    ) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> {
        None
    }
}

/// Waits for the scripted pieces.
struct FakeCursor {
    inner: Weak<Mutex<Inner>>,
    torrent: InfoHash,
    first: u64,
    layout: Layout,
}

impl Cursor for FakeCursor {
    fn ready(&mut self, pos: u64) -> Ready<'_> {
        let piece = usize::try_from(self.first)
            .ok()
            .and_then(|f| f.checked_add(self.layout.piece_at(pos)));
        Box::pin(async move {
            let piece = piece.ok_or_else(|| io::Error::other("no such piece"))?;
            loop {
                // Subscribed under the lock the pieces change under, so
                // no arrival is missed.
                let mut arrived = FakeStream::with(&self.inner, self.torrent, |t| {
                    let rx = t.arrivals.0.subscribe();
                    let held = t.is_finished() || t.pieces.get(piece).is_some_and(|&h| h);
                    (held, rx)
                })
                .ok_or_else(|| io::Error::other("the download is gone"))?;
                if arrived.0 {
                    return Ok(());
                }
                arrived
                    .1
                    .changed()
                    .await
                    .map_err(|_| io::Error::other("the download is gone"))?;
            }
        })
    }
}

/// The scripted content.
struct FakeBytes {
    inner: Weak<Mutex<Inner>>,
    torrent: InfoHash,
}

impl Bytes for FakeBytes {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let data = FakeStream::with(&self.inner, self.torrent, |t| t.data.clone())
            .flatten()
            .ok_or(io::ErrorKind::NotFound)?;
        let at = usize::try_from(at).map_err(io::Error::other)?;
        let src = at
            .checked_add(buf.len())
            .and_then(|end| data.get(at..end))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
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
            if t.moving {
                return Err(EngineError::Moving);
            }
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
