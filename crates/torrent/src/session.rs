// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The real [`Engine`], on librqbit 9.1.0 (spike S3, docs/spikes/s3.md).
//!
//! librqbit runs on a tokio runtime of its own, on two worker threads
//! named `nimbus-engine`, so it never shares a thread with the UI. Every
//! call into it runs as a task on that runtime: a librqbit panic (spike
//! S3 found one on a zero piece length) ends that task, not the app, and
//! comes back as [`EngineError::Panicked`].
//!
//! What it is told, always:
//!
//! - one empty folder per torrent, named by its info hash, as its
//!   `output_folder`, with `only_files` set to the selection;
//! - no session persistence, no DHT persistence, no fast-resume files:
//!   nothing is written outside the root, which keeps our own saved state
//!   ([the engine root](crate#the-engine-root)). Fast resume is ours: the
//!   pieces of a complete torrent are recorded with what their files
//!   looked like, and the next start hands them to librqbit when the
//!   files are unchanged, through our patch of it (`src/verified.rs`,
//!   `vendor/librqbit/LOCAL-PATCH.md`);
//! - local service discovery off; `UPnP` only with a listener and the
//!   setting on; no listener unless [`Listen::On`];
//! - private torrents (BEP 27) as librqbit reads them: no DHT, local
//!   discovery or peer exchange for them, and only their own first
//!   tracker. Every add checks that librqbit read the flag as
//!   [`Metainfo::private`] says, and refuses the torrent otherwise. A
//!   magnet link has no flag, so its metadata may be looked up on DHT,
//!   when on, before the flag is known;
//! - unless [`NetworkSettings::allow_lan`], a blocklist of every local
//!   and private network ([`domain::net::is_local_ip`]), so peers there
//!   are neither called nor let in, wherever their address came from:
//!   trackers, DHT, peer exchange, or [`AddRequest::peers`]. librqbit
//!   9.1.0 applies that list to incoming connections and to the peers of
//!   a torrent being downloaded or seeded, but **not** while it fetches a
//!   magnet link's metadata (`dht_utils::read_metainfo_from_peer_receiver`
//!   has no check), and it has no other peer filter or hook. Trackers
//!   follow the same rule through our patched copy of librqbit's tracker
//!   crate ([`crate::trackers`], ADR 0029): HTTP announces go through
//!   our own client, which follows no redirect and connects only to
//!   checked addresses, and a UDP tracker name's addresses are checked
//!   before they are used. The tracker URLs themselves are checked first
//!   ([`domain::magnet::check_tracker`]).
//!
//! **The UDP socket.** librqbit 9.1.0 creates its UDP tracker client
//! (`[::]:0`, every interface) whenever a session starts, with trackers
//! disabled and no listener alike, and has no option to leave it out
//! (spike S3, finding 7). It only accepts answers to its own transaction
//! ids. It closes with the session: [`Engine::shutdown`] or dropping the
//! [`Session`]. The app should start the engine only while there are
//! downloads, as the M2 plan's start-up budget already asks, so the
//! socket exists only then. Reported upstream is deferred (S3, "Still to
//! do"); the M2 security audit revisits it.
//!
//! **Rate caps** ([`NetworkSettings::rate_limits`]) are librqbit's
//! session-wide limiters, set when the session starts and changed in
//! place by [`Engine::set_network`], with no restart.
//!
//! **Seeding** ([`crate::seeding`]) is checked on every stats tick, every
//! [`SessionConfig::stats_interval`] whether or not anyone subscribed,
//! and on every [`Engine::stats`] call. A torrent done seeding is taken
//! out of the librqbit session (its files kept) and saved as finished,
//! so no later start adds it again. The loop behind those ticks starts
//! again after a panic.

use std::any::Any;
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use librqbit::api::TorrentIdOrHash;
use librqbit::dht::Id20;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, SessionOptions, TorrentStats, TorrentStatsState,
    ValidatedTorrentMetaV1Info,
};
use tokio::runtime::{Handle, Runtime};

use domain::download::InfoHash;

use crate::engine::{
    AddRequest, Engine, EngineError, Failure, InspectOptions, Listen, NetworkSettings, RemoveData,
    RootKind, Roots, Source, Stats, TorrentState, added_bytes, check_selection, engine_message,
    has_peer_source, revalidate, selected_bytes,
};
use crate::metainfo::{Limits, Metainfo};
use crate::root::{Root, RootSet, Saved, Transfer, relocate, settle_now};
use crate::seeding::{Clock, Meter, SeedEnd, SeedLimits, SystemClock, seeding_done};
use crate::stream::MAX_STREAMS;
use crate::streaming::{
    Backend, Bytes, Cursor, DiskBytes, ENGINE_WINDOW, Layout, PREFETCH_SPAN, Ready, StreamHandle,
    Streams, View, ViewState, wait_on,
};
use crate::subscribers::Subscribers;
use crate::verified::Records;

/// librqbit's blocking permits (`runtime_worker_threads`). Each of its open
/// file streams holds one for its whole life, and its disk writes need
/// one each: with 8, its default, 8 waiting streams stopped every write
/// (S3 finding 5). Ours at most: [`MAX_STREAMS`] responses, the head and
/// tail prefetch of one stream, and a container check; the 8 by default
/// are left to the writes.
const BLOCKING_PERMITS: usize = 8 + MAX_STREAMS + 2 + 1;

/// How a [`Session`] starts.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// The engine roots: `<downloads>/.engine` per kind by ADR 0020, and
    /// the stream cache (ADR 0026). Each is created 0700 when missing;
    /// refused when it is not ours or open to others, or when they
    /// overlap ([`Roots`]). At least one.
    pub roots: Roots,
    /// The network settings.
    pub network: NetworkSettings,
    /// How often [`Engine::subscribe`] streams get a snapshot, and the
    /// seeding policy runs. The M2 plan caps UI updates at 1 Hz; tests go
    /// faster.
    pub stats_interval: Duration,
    /// The clock seeding time is counted by.
    pub clock: Arc<dyn Clock>,
}

impl SessionConfig {
    /// A config with only a manga root, the default settings and a
    /// one-second stats interval.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self::with_roots(Roots::manga(root))
    }

    /// A config on `roots`, the default settings and a one-second stats
    /// interval.
    #[must_use]
    pub fn with_roots(roots: Roots) -> Self {
        Self {
            roots,
            network: NetworkSettings::default(),
            stats_interval: Duration::from_secs(1),
            clock: Arc::new(SystemClock::new()),
        }
    }
}

/// The librqbit engine.
pub struct Session {
    runtime: Mutex<Option<Runtime>>,
    handle: Handle,
    shared: Arc<Shared>,
}

struct Shared {
    roots: RootSet,
    clock: Arc<dyn Clock>,
    inner: tokio::sync::Mutex<Inner>,
    subscribers: Mutex<Subscribers>,
    /// The loopback stream server and its routes.
    streams: Streams,
    /// The verified-pieces records read at start, for librqbit to take.
    records: Arc<Records>,
    /// Ticks of the tick loop left to panic in, for the test that it
    /// survives one.
    #[cfg(test)]
    panic_ticks: std::sync::atomic::AtomicU32,
    /// Moves copy, as between two file systems, for the tests.
    #[cfg(test)]
    force_copy: AtomicBool,
    /// Starts every paused torrent at the end of the next tick, after
    /// its reads: for the test that a snapshot tells what the tick saw.
    #[cfg(test)]
    unpause_after_tick: AtomicBool,
    /// Moves wait here before they copy, for the tests.
    #[cfg(any(test, feature = "test-support"))]
    move_gate: Mutex<Option<Arc<crate::fake::Gate>>>,
}

impl Shared {
    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "the tests' flag is read here")
    )]
    fn transfer(&self) -> Transfer {
        #[cfg(test)]
        if self.force_copy.load(std::sync::atomic::Ordering::SeqCst) {
            return Transfer::Copy;
        }
        Transfer::Auto
    }
}

struct Inner {
    session: Option<Arc<librqbit::Session>>,
    network: NetworkSettings,
    torrents: BTreeMap<InfoHash, Entry>,
    stopped: bool,
}

struct Entry {
    /// The root its folder is in, and that root.
    kind: RootKind,
    root: Root,
    saved: Option<Saved>,
    handle: Option<Arc<ManagedTorrent>>,
    failure: Option<Failure>,
    meter: Meter,
    run: Run,
    /// Finished, but the save that says so failed: tried again on every
    /// tick and at shutdown, so the next start does not seed it again.
    finish_unsaved: bool,
    /// Being moved to another root ([`Engine::move_to`]), with the
    /// selected bytes it had: out of librqbit, its state and files the
    /// move's alone until it is in place.
    moving: Option<u64>,
    /// The librqbit torrent whose pieces were last recorded as verified
    /// ([`crate::verified`]), while it held them all.
    recorded: Option<Weak<ManagedTorrent>>,
}

/// Which librqbit run of a torrent was seen last: librqbit makes a new
/// live state each time it starts a torrent. Held weakly, so the old one
/// is freed, but its address not reused while held.
#[derive(Default)]
struct Run(Option<Weak<dyn Any + Send + Sync>>);

impl Run {
    /// Whether `live` is another run than last time (stopped counts as
    /// one), and remembers it.
    fn changed<T: Any + Send + Sync>(&mut self, live: Option<&Arc<T>>) -> bool {
        let now = live.map(|l| {
            let any: Arc<dyn Any + Send + Sync> = l.clone();
            Arc::downgrade(&any)
        });
        let changed = match (&self.0, &now) {
            (Some(then), Some(now)) => !Weak::ptr_eq(then, now),
            (None, None) => false,
            _ => true,
        };
        self.0 = now;
        changed
    }
}

impl Session {
    /// Starts the engine and resumes every saved torrent whose folder is
    /// still there. A torrent whose folder is gone is listed as
    /// [`Failure::FolderMissing`] and not started; one whose state cannot
    /// be read back, as [`Failure::BadState`].
    ///
    /// # Errors
    ///
    /// [`EngineError::UnsafeRoot`], [`EngineError::Io`],
    /// [`EngineError::Settings`], or [`EngineError::Engine`] when the
    /// session cannot start (a port already taken, say).
    pub fn start(mut config: SessionConfig) -> Result<Self, EngineError> {
        config.network.check()?;
        config.network.rate_limits = config.network.rate_limits.raised();
        let roots = RootSet::open(&config.roots)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nimbus-engine")
            .enable_all()
            .build()
            .map_err(|e| EngineError::Io("start the engine runtime", e.kind()))?;
        let handle = runtime.handle().clone();
        let shared = Arc::new(Shared {
            roots,
            clock: config.clock,
            inner: tokio::sync::Mutex::new(Inner {
                session: None,
                network: config.network,
                torrents: BTreeMap::new(),
                stopped: false,
            }),
            subscribers: Mutex::new(Subscribers::default()),
            streams: Streams::default(),
            records: Arc::default(),
            #[cfg(test)]
            panic_ticks: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            force_copy: AtomicBool::new(false),
            #[cfg(test)]
            unpause_after_tick: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-support"))]
            move_gate: Mutex::new(None),
        });
        let this = Self {
            runtime: Mutex::new(Some(runtime)),
            handle,
            shared,
        };
        let shared = this.shared.clone();
        this.block(async move {
            let mut inner = shared.inner.lock().await;
            let session =
                build_session(shared.roots.first(), &inner.network, &shared.records).await?;
            inner.session = Some(session.clone());
            // Moves cut short first: each torrent is then in one root.
            shared.roots.recover();
            let loaded = shared.roots.load()?;
            // Before librqbit opens a file, and before the sweep.
            let mut records: BTreeMap<InfoHash, Vec<u8>> = BTreeMap::new();
            for root in shared.roots.each() {
                records.extend(root.take_verified());
            }
            if let Ok(cache) = shared.roots.get(RootKind::Cache) {
                cache.sweep(
                    &loaded
                        .iter()
                        .filter(|(kind, _)| shared.roots.same(*kind, RootKind::Cache))
                        .map(|(_, l)| l.info_hash)
                        .collect(),
                );
            }
            for (kind, loaded) in loaded {
                let root = shared.roots.get(kind)?.clone();
                let entry = match loaded.saved {
                    None => Entry::failed(kind, root, None, Failure::BadState),
                    Some(saved) if !loaded.folder_ok => {
                        Entry::failed(kind, root, Some(saved), Failure::FolderMissing)
                    }
                    // Done seeding: never handed to librqbit again.
                    Some(saved) if saved.finished.is_some() => Entry::finished(kind, root, saved),
                    Some(saved) => {
                        if let (Some(text), Ok(v1)) =
                            (records.remove(&loaded.info_hash), v1_hash(&saved.metainfo))
                        {
                            shared.records.insert(
                                v1,
                                text,
                                saved.metainfo.clone(),
                                root.folder(loaded.info_hash),
                            );
                        }
                        resume_saved(kind, root, &session, &inner.network, saved).await
                    }
                };
                inner.torrents.insert(loaded.info_hash, entry);
            }
            Ok(())
        })?;
        let shared = this.shared.clone();
        let interval = config.stats_interval.max(Duration::from_millis(50));
        this.handle.spawn(supervise_ticks(shared, interval));
        Ok(this)
    }

    /// Holds every move that starts from now on before it copies, as a
    /// slow disk would, until the hold is dropped; for tests, as
    /// [`crate::fake::FakeEngine::hold_moves`].
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[must_use]
    pub fn hold_moves(&self) -> crate::fake::MoveHold {
        let (hold, gate) = crate::fake::MoveHold::new();
        *self
            .shared
            .move_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(gate);
        hold
    }

    /// The canonical engine root of `kind`, if the engine has one.
    #[must_use]
    pub fn root(&self, kind: RootKind) -> Option<&Path> {
        self.shared.roots.get(kind).ok().map(Root::path)
    }

    /// Where librqbit listens for peers, when it does.
    #[must_use]
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        let shared = self.shared.clone();
        self.block(async move {
            let inner = shared.inner.lock().await;
            Ok(inner.session.as_ref().and_then(|s| s.listen_addr()))
        })
        .ok()
        .flatten()
    }

    /// Runs `fut` on the engine's runtime and waits for it, from any
    /// thread. A panic inside is contained and reported.
    fn block<T, F>(&self, fut: F) -> Result<T, EngineError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, EngineError>> + Send + 'static,
    {
        if self
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
        {
            return Err(EngineError::Stopped);
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let task = self.handle.spawn(fut);
        self.handle.spawn(async move {
            let _ = tx.send(task.await);
        });
        match rx.recv() {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(EngineError::Panicked),
            Err(_) => Err(EngineError::Stopped),
        }
    }

    fn with_session<T, F, Fut>(&self, f: F) -> Result<T, EngineError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Shared>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, EngineError>> + Send + 'static,
    {
        let shared = self.shared.clone();
        self.block(f(shared))
    }
}

impl Entry {
    fn failed(kind: RootKind, root: Root, saved: Option<Saved>, failure: Failure) -> Self {
        Self {
            kind,
            root,
            saved,
            handle: None,
            failure: Some(failure),
            meter: Meter::default(),
            run: Run::default(),
            finish_unsaved: false,
            moving: None,
            recorded: None,
        }
    }

    fn finished(kind: RootKind, root: Root, saved: Saved) -> Self {
        Self {
            kind,
            root,
            saved: Some(saved),
            handle: None,
            failure: None,
            meter: Meter::default(),
            run: Run::default(),
            finish_unsaved: false,
            moving: None,
            recorded: None,
        }
    }

    fn is_finished(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| s.finished.is_some())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Engine for Session {
    fn inspect(&self, source: Source, options: &InspectOptions) -> Result<Metainfo, EngineError> {
        let options = options.clone();
        self.with_session(move |shared| async move {
            let (session, network) = {
                let inner = shared.inner.lock().await;
                (inner.live_session()?, inner.network.clone())
            };
            inspect(session, network, source, options).await
        })
    }

    fn add(&self, request: AddRequest) -> Result<InfoHash, EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            let session = inner.live_session()?;
            let metainfo = request.metainfo;
            let hash = metainfo.info_hashes.primary();
            v1_hash(&metainfo)?;
            revalidate(&metainfo)?;
            if inner.torrents.contains_key(&hash) {
                return Err(EngineError::AlreadyAdded);
            }
            let selected = check_selection(&metainfo, &request.selected)?;
            let root = shared.roots.get(request.root)?.clone();
            root.check_space(selected_bytes(&metainfo, &selected))?;
            root.create_folder(hash)?;
            let saved = Saved::new(metainfo, selected, request.paused, request.seeding);
            let added = async {
                root.save(&saved)?;
                add_to_session(&root, &session, &inner.network, &saved, request.peers).await
            }
            .await;
            match added {
                Ok(handle) => {
                    inner.torrents.insert(
                        hash,
                        Entry {
                            kind: request.root,
                            root,
                            saved: Some(saved),
                            handle: Some(handle),
                            failure: None,
                            meter: Meter::default(),
                            run: Run::default(),
                            finish_unsaved: false,
                            moving: None,
                            recorded: None,
                        },
                    );
                    Ok(hash)
                }
                Err(e) => {
                    let _ = root.forget(hash);
                    let _ = root.remove_folder(hash);
                    Err(e)
                }
            }
        })
    }

    fn select(&self, torrent: InfoHash, files: &[usize]) -> Result<(), EngineError> {
        let files = files.to_vec();
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            let session = inner.live_session()?;
            let network = inner.network.clone();
            let entry = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if entry.moving.is_some() {
                return Err(EngineError::Moving);
            }
            let saved = entry.saved.as_mut().ok_or(EngineError::NotFound)?;
            let selected = check_selection(&saved.metainfo, &files)?;
            let added = added_bytes(&saved.metainfo, &saved.selected, &selected);
            if saved.finished.is_some() {
                // Every file it was given is in: only files added reopen it.
                if selected.iter().all(|i| saved.selected.contains(i)) {
                    return Ok(());
                }
                entry.root.check_space(added)?;
                let mut reopened = saved.clone();
                reopened.finished = None;
                reopened.paused = false;
                reopened.selected = selected;
                // Saved first: a crash after brings it back reopened.
                entry.root.save(&reopened)?;
                *saved = reopened.clone();
                entry.finish_unsaved = false;
                restart(entry, &session, &network, reopened).await;
                // Readers of its files find its new handle.
                shared.streams.cut(torrent);
                return Ok(());
            }
            entry.root.check_space(added)?;
            let mut deferred = None;
            if let Some(handle) = &entry.handle {
                if is_initializing(handle) {
                    deferred = Some(handle.clone());
                } else {
                    let set: HashSet<usize> = selected.iter().copied().collect();
                    session
                        .update_only_files(handle, &set)
                        .await
                        .map_err(engine_error)?;
                }
            }
            saved.selected = selected;
            entry.root.save(saved)?;
            drop(inner);
            if let Some(handle) = deferred {
                tokio::spawn(reconcile_after_check(shared.clone(), torrent, handle));
            }
            Ok(())
        })
    }

    fn pause(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            let session = inner.live_session()?;
            // The counts up to now, before librqbit drops its own.
            tick(&shared, &mut inner).await;
            let entry = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if entry.moving.is_some() {
                return Err(EngineError::Moving);
            }
            if entry.is_finished() {
                return Ok(());
            }
            let mut deferred = None;
            if let Some(handle) = &entry.handle {
                match handle.stats().state {
                    TorrentStatsState::Live => {
                        session.pause(handle).await.map_err(engine_error)?;
                    }
                    // Never told while it checks: see `reconcile_after_check`.
                    TorrentStatsState::Initializing { .. } => deferred = Some(handle.clone()),
                    _ => {}
                }
            }
            if let Some(saved) = entry.saved.as_mut() {
                saved.paused = true;
                entry.root.save(saved)?;
            }
            drop(inner);
            if let Some(handle) = deferred {
                tokio::spawn(reconcile_after_check(shared.clone(), torrent, handle));
            }
            Ok(())
        })
    }

    fn resume(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            let session = inner.live_session()?;
            let entry = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if entry.moving.is_some() {
                return Err(EngineError::Moving);
            }
            if entry.is_finished() {
                return Err(EngineError::Finished);
            }
            let Some(handle) = &entry.handle else {
                return Err(EngineError::Engine(
                    "a failed download cannot be resumed".to_owned(),
                ));
            };
            if let TorrentStatsState::Error = handle.stats().state {
                return Err(EngineError::Engine(
                    "a failed download cannot be resumed".to_owned(),
                ));
            }
            // Never told while it checks: see `reconcile_after_check`.
            let deferred = is_initializing(handle).then(|| handle.clone());
            if deferred.is_none() && is_stopped(handle) {
                session.unpause(handle).await.map_err(engine_error)?;
            }
            if let Some(saved) = entry.saved.as_mut() {
                saved.paused = false;
                entry.root.save(saved)?;
            }
            drop(inner);
            if let Some(handle) = deferred {
                tokio::spawn(reconcile_after_check(shared.clone(), torrent, handle));
            }
            Ok(())
        })
    }

    fn set_seeding(
        &self,
        torrent: InfoHash,
        limits: Option<SeedLimits>,
    ) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            inner.live_session()?;
            let entry = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if entry.moving.is_some() {
                return Err(EngineError::Moving);
            }
            let saved = entry.saved.as_mut().ok_or(EngineError::NotFound)?;
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
            saved.limits = limits;
            entry.root.save(saved)
        })
    }

    fn stop_seeding(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            let session = inner.live_session()?;
            tick(&shared, &mut inner).await;
            let default = inner.network.seeding;
            let entry = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            if entry.moving.is_some() {
                return Err(EngineError::Moving);
            }
            if entry.is_finished() {
                return Ok(());
            }
            let stats = entry_stats(torrent, entry, default);
            if !stats.is_finished()
                || !matches!(stats.state, TorrentState::Seeding | TorrentState::Paused)
            {
                return Err(EngineError::NotComplete);
            }
            finish(&shared, &session, entry, SeedEnd::Stopped).await
        })
    }

    fn remove(
        &self,
        torrent: InfoHash,
        data: RemoveData,
        root: RootKind,
    ) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                return Err(EngineError::Stopped);
            }
            // Its state and folders are the move's until it is in place.
            if inner
                .torrents
                .get(&torrent)
                .is_some_and(|e| e.moving.is_some())
            {
                return Err(EngineError::Moving);
            }
            // Its own root; one the engine no longer knows, only the root
            // the caller names, and nothing when the engine lacks it.
            let roots: Vec<Root> = match inner.torrents.get(&torrent) {
                Some(entry) => vec![entry.root.clone()],
                None => shared.roots.get(root).ok().cloned().into_iter().collect(),
            };
            // Saved state first, so a crash midway never brings the
            // torrent back; restored if librqbit refuses the delete.
            let mut removed = false;
            for root in &roots {
                removed |= root.forget(torrent)?;
                root.clear_move(torrent)?;
            }
            // Its streams go first: no response reads from what is
            // deleted below.
            shared.streams.close(torrent);
            let session = inner.session.clone();
            if let Some(entry) = inner.torrents.get(&torrent) {
                if let (Some(handle), Some(session)) = (&entry.handle, &session) {
                    // The files are ours to delete, below, by folder.
                    if let Err(e) = session
                        .delete(TorrentIdOrHash::Id(handle.id()), false)
                        .await
                    {
                        if let Some(saved) = &entry.saved {
                            let _ = entry.root.save(saved);
                        }
                        return Err(engine_error(e));
                    }
                }
                inner.torrents.remove(&torrent);
                removed = true;
            }
            if data == RemoveData::Delete {
                for root in &roots {
                    removed |= root.remove_folder(torrent)?;
                }
            }
            if removed {
                Ok(())
            } else {
                Err(EngineError::NotFound)
            }
        })
    }

    fn move_to(&self, torrent: InfoHash, to: RootKind) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            // Under the lock: the torrent let go of and marked as moving.
            let (from, dest, saved) = {
                let mut inner = shared.inner.lock().await;
                let session = inner.live_session()?;
                let dest = shared.roots.get(to)?.clone();
                // The counts up to now, saved with the state that moves.
                tick(&shared, &mut inner).await;
                let default = inner.network.seeding;
                let entry = inner
                    .torrents
                    .get_mut(&torrent)
                    .ok_or(EngineError::NotFound)?;
                if entry.moving.is_some() {
                    return Err(EngineError::Moving);
                }
                if entry.root.path() == dest.path() {
                    entry.kind = to;
                    return Ok(());
                }
                if entry.failure.is_some() {
                    return Err(EngineError::Engine(
                        "a failed download cannot be moved".to_owned(),
                    ));
                }
                let saved = entry.saved.clone().ok_or(EngineError::NotFound)?;
                let have = entry_stats(torrent, entry, default).have_bytes;
                // librqbit lets go of the files first; it takes them back
                // from wherever they are after.
                if let Some(handle) = entry.handle.take()
                    && let Err(e) = session
                        .delete(TorrentIdOrHash::Id(handle.id()), false)
                        .await
                {
                    entry.handle = Some(handle);
                    return Err(engine_error(e));
                }
                entry.moving = Some(have);
                // Readers waiting on the old handle wait for the move.
                shared.streams.cut(torrent);
                (entry.root.clone(), dest, saved)
            };
            // Without it: a copy of gigabytes holds up no other call.
            let transfer = shared.transfer();
            #[cfg(any(test, feature = "test-support"))]
            let gate = shared
                .move_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let job = {
                let (from, dest, saved) = (from.clone(), dest.clone(), saved.clone());
                tokio::task::spawn_blocking(move || {
                    #[cfg(any(test, feature = "test-support"))]
                    if let Some(gate) = gate {
                        gate.wait();
                    }
                    relocate(&from, &dest, to, &saved, transfer)
                })
            };
            let (committed, result) = match job.await {
                Ok(Ok(())) => (true, Ok(())),
                Ok(Err(m)) if m.committed => {
                    // In its new folder: the rest is settled now if it
                    // can be, else on the next start.
                    let _ = settle_now(&from, &dest, torrent);
                    (true, Err(m.error))
                }
                Ok(Err(m)) => (false, Err(m.error)),
                Err(_) => {
                    // Cut short anywhere: settled as the next start would,
                    // and the torrent goes on where that leaves it.
                    let _ = settle_now(&from, &dest, torrent);
                    (dest.has_state(torrent), Err(EngineError::Panicked))
                }
            };
            // Under the lock again: the torrent goes on from where it is.
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                // Shut down meanwhile: the disk says where it is.
                return result;
            }
            let session = inner.session.clone();
            let network = inner.network.clone();
            let Some(entry) = inner.torrents.get_mut(&torrent) else {
                return result;
            };
            entry.moving = None;
            if committed {
                entry.kind = to;
                entry.root = dest;
            }
            if saved.finished.is_none()
                && let Some(session) = &session
            {
                restart(entry, session, &network, saved).await;
            }
            // Readers waiting for the move look again, in its folder.
            shared.streams.cut(torrent);
            result
        })
    }

    fn stats(&self) -> Vec<Stats> {
        self.with_session(|shared| async move {
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                return Ok(Vec::new());
            }
            let seen = tick(&shared, &mut inner).await;
            Ok(snapshot(&inner, &seen))
        })
        .unwrap_or_default()
    }

    fn subscribe(&self) -> async_channel::Receiver<Vec<Stats>> {
        // The first snapshot at once, not at the next tick. Taken, and
        // the receiver added, under the engine's lock, as every tick
        // publishes: a tick's older snapshot cannot reach the new
        // receiver after this one.
        let added = self.with_session(|shared| async move {
            let mut inner = shared.inner.lock().await;
            let stats = if inner.stopped {
                Vec::new()
            } else {
                let seen = tick(&shared, &mut inner).await;
                snapshot(&inner, &seen)
            };
            let mut subscribers = shared
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let rx = subscribers.add();
            subscribers.publish(&stats);
            Ok(rx)
        });
        added.unwrap_or_else(|_| {
            self.shared
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .add()
        })
    }

    fn network(&self) -> NetworkSettings {
        self.with_session(|shared| async move { Ok(shared.inner.lock().await.network.clone()) })
            .unwrap_or_default()
    }

    fn set_network(&self, mut settings: NetworkSettings) -> Result<(), EngineError> {
        settings.check()?;
        settings.rate_limits = settings.rate_limits.raised();
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                return Err(EngineError::Stopped);
            }
            if !inner.network.needs_restart(&settings) {
                if let Some(session) = &inner.session {
                    apply_rate_limits(session, &settings);
                }
                inner.network = settings;
                return Ok(());
            }
            // The counts up to now: the new session's start from zero.
            tick(&shared, &mut inner).await;
            if let Some(old) = inner.session.take() {
                old.stop().await;
            }
            let previous = std::mem::replace(&mut inner.network, settings);
            let session = match build_session(shared.roots.first(), &inner.network, &shared.records)
                .await
            {
                Ok(session) => session,
                Err(e) => {
                    // Back to the settings that worked.
                    inner.network = previous;
                    match build_session(shared.roots.first(), &inner.network, &shared.records).await
                    {
                        Ok(session) => {
                            restore_all(&session, &mut inner).await;
                            inner.session = Some(session);
                            shared.streams.cut_all();
                        }
                        Err(_) => {
                            // No session at all: every torrent says so,
                            // rather than showing handles of the old one.
                            for entry in inner.torrents.values_mut() {
                                entry.handle = None;
                                entry.failure = Some(Failure::Engine(
                                    "the engine could not restart".to_owned(),
                                ));
                            }
                        }
                    }
                    return Err(e);
                }
            };
            restore_all(&session, &mut inner).await;
            inner.session = Some(session);
            shared.streams.cut_all();
            Ok(())
        })
    }

    fn stream(&self, torrent: InfoHash, file: usize) -> Result<StreamHandle, EngineError> {
        let (layout, folder) = self.with_session(move |shared| async move {
            let inner = shared.inner.lock().await;
            inner.live_session()?;
            let entry = inner.torrents.get(&torrent).ok_or(EngineError::NotFound)?;
            if entry.failure.is_some() {
                return Err(EngineError::Engine(
                    "a failed download cannot be streamed".to_owned(),
                ));
            }
            let saved = entry.saved.as_ref().ok_or(EngineError::NotFound)?;
            if !saved.selected.contains(&file) {
                return Err(EngineError::InvalidSelection);
            }
            let layout = Layout::new(&saved.metainfo, file).ok_or(EngineError::InvalidSelection)?;
            Ok((layout, entry.root.folder(torrent)))
        })?;
        let folder = Arc::new(Mutex::new(folder));
        let backend = Arc::new(SessionStream {
            shared: Arc::downgrade(&self.shared),
            runtime: self.handle.clone(),
            torrent,
            file,
            bytes: Arc::new(DiskBytes::new(folder.clone(), &layout)),
            layout: layout.clone(),
            folder,
        });
        self.shared
            .streams
            .open(&self.handle, torrent, file, layout, backend)
    }

    fn shutdown(&self) {
        let Some(runtime) = self
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        // Records being written give up: a sync can take seconds.
        self.shared
            .records
            .stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // Streams first: their responses end before librqbit does.
        self.shared.streams.shutdown();
        let shared = self.shared.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        runtime.spawn(async move {
            let mut inner = shared.inner.lock().await;
            if !inner.stopped {
                // The counts as they are now, for the next start.
                tick(&shared, &mut inner).await;
                // Finished ones too: a finish whose save failed gets one
                // more try.
                // Not one being moved: the move saves it where it lands.
                for entry in inner.torrents.values().filter(|e| e.moving.is_none()) {
                    if let Some(saved) = &entry.saved {
                        let _ = entry.root.save(saved);
                    }
                }
            }
            inner.stopped = true;
            if let Some(session) = inner.session.take() {
                stop_at_once(&session).await;
            }
            inner.torrents.clear();
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_secs(10));
        self.shared
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close();
        if Handle::try_current().is_ok() {
            runtime.shutdown_background();
        } else {
            runtime.shutdown_timeout(Duration::from_secs(5));
        }
    }
}

/// Stops `session` for good, as [`librqbit::Session::stop`] does (every
/// torrent paused, its tasks told to end) without the full second that
/// call then sleeps for them to wind down: the runtime's shutdown, right
/// after, ends what is left, and waits for a disk write under way. With
/// the sleep, a quit always took longer than the app may wait for it.
async fn stop_at_once(session: &librqbit::Session) {
    let torrents = session.with_torrents(|all| all.map(|(_, t)| Arc::clone(t)).collect::<Vec<_>>());
    for torrent in &torrents {
        let _ = session.pause(torrent).await;
    }
    session.cancellation_token().cancel();
}

impl Inner {
    fn live_session(&self) -> Result<Arc<librqbit::Session>, EngineError> {
        if self.stopped {
            return Err(EngineError::Stopped);
        }
        self.session.clone().ok_or(EngineError::Stopped)
    }
}

/// Re-adds every torrent after the session was rebuilt.
async fn restore_all(session: &Arc<librqbit::Session>, inner: &mut Inner) {
    let network = inner.network.clone();
    for (hash, entry) in &mut inner.torrents {
        // One being moved goes back to librqbit when the move is over.
        if entry.moving.is_some() {
            continue;
        }
        entry.handle = None;
        let Some(saved) = entry.saved.clone() else {
            continue;
        };
        if saved.finished.is_some() {
            continue;
        }
        let (kind, root) = (entry.kind, entry.root.clone());
        *entry = if root.verify_folder(*hash).is_ok() {
            resume_saved(kind, root, session, &network, saved).await
        } else {
            Entry::failed(kind, root, Some(saved), Failure::FolderMissing)
        };
    }
}

/// Paused in fact. librqbit's own paused flag follows the last start or
/// pause asked for, even one without effect, so the state is what counts.
fn is_stopped(handle: &ManagedTorrent) -> bool {
    matches!(handle.stats().state, TorrentStatsState::Paused)
}

/// How long a deferred start, pause or selection waits for the file check.
const RECONCILE_WAIT: Duration = Duration::from_hours(1);

fn is_initializing(handle: &ManagedTorrent) -> bool {
    matches!(handle.stats().state, TorrentStatsState::Initializing { .. })
}

/// A torrent is never started, paused or given a new selection while
/// librqbit checks its files on disk: once the check is over, this brings
/// it in line with what was saved meanwhile.
///
/// librqbit 9.1.0 ignores a new selection then, and a start too while the
/// check runs, but a start that comes after the check has marked itself
/// done and before the torrent leaves `Initializing` runs a second check,
/// over files the first one has already handed on to the torrent. That
/// check reads nothing and, when it ends first, its empty result is what
/// the torrent keeps: complete on disk, it sits downloading for good. A
/// pause during the check stops the check for good, so a start would be
/// needed after it, with the same race; so pauses wait too, the check
/// goes on to its end, and the torrent is paused right after (librqbit
/// itself checks a torrent added paused).
async fn reconcile_after_check(shared: Arc<Shared>, hash: InfoHash, handle: Arc<ManagedTorrent>) {
    // A check that never ends (a disk that stopped answering): give up
    // rather than wait forever.
    let waited = tokio::time::timeout(RECONCILE_WAIT, handle.wait_until_initialized()).await;
    if !matches!(waited, Ok(Ok(()))) {
        return;
    }
    let inner = shared.inner.lock().await;
    let (Ok(session), Some(entry)) = (inner.live_session(), inner.torrents.get(&hash)) else {
        return;
    };
    let (Some(current), Some(saved)) = (&entry.handle, &entry.saved) else {
        return;
    };
    if !Arc::ptr_eq(current, &handle) {
        return;
    }
    let mut current_files = handle.only_files().unwrap_or_default();
    current_files.sort_unstable();
    if current_files != saved.selected {
        let set: HashSet<usize> = saved.selected.iter().copied().collect();
        let _ = session.update_only_files(&handle, &set).await;
    }
    match (saved.paused, handle.stats().state) {
        (false, TorrentStatsState::Paused) => {
            let _ = session.unpause(&handle).await;
        }
        (true, TorrentStatsState::Live) => {
            let _ = session.pause(&handle).await;
        }
        _ => {}
    }
}

async fn resume_saved(
    kind: RootKind,
    root: Root,
    session: &Arc<librqbit::Session>,
    network: &NetworkSettings,
    saved: Saved,
) -> Entry {
    match add_to_session(&root, session, network, &saved, Vec::new()).await {
        Ok(handle) => Entry {
            kind,
            root,
            saved: Some(saved),
            handle: Some(handle),
            failure: None,
            meter: Meter::default(),
            run: Run::default(),
            finish_unsaved: false,
            moving: None,
            recorded: None,
        },
        Err(e) => {
            let failure = match e {
                EngineError::Engine(msg) => Failure::Engine(msg),
                other => Failure::Engine(other.to_string()),
            };
            Entry::failed(kind, root, Some(saved), failure)
        }
    }
}

/// Hands a torrent back to librqbit from its folder, as after a move:
/// librqbit checks the pieces there and goes on, seeding a complete one.
async fn restart(
    entry: &mut Entry,
    session: &Arc<librqbit::Session>,
    network: &NetworkSettings,
    saved: Saved,
) {
    let fresh = resume_saved(entry.kind, entry.root.clone(), session, network, saved).await;
    // The counts carry over; the meters start again, as after a pause.
    entry.handle = fresh.handle;
    entry.failure = fresh.failure;
    entry.run = Run::default();
}

async fn build_session(
    root: &Root,
    network: &NetworkSettings,
    records: &Arc<Records>,
) -> Result<Arc<librqbit::Session>, EngineError> {
    // librqbit reads its blocklist from a URL once, while the session
    // starts; the file is ours, in the state folder, and goes with it.
    let blocklist = if network.allow_lan {
        None
    } else {
        Some(root.write_blocklist(&crate::lan::blocklist())?)
    };
    let built = build_session_with(root.path(), network, blocklist.as_deref(), records).await;
    if blocklist.is_some() {
        root.remove_blocklist();
    }
    built
}

async fn build_session_with(
    root: &Path,
    network: &NetworkSettings,
    blocklist: Option<&Path>,
    records: &Arc<Records>,
) -> Result<Arc<librqbit::Session>, EngineError> {
    let blocklist_url = match blocklist {
        Some(path) => Some(crate::lan::file_url(path).ok_or(EngineError::Io(
            "read the blocklist",
            std::io::ErrorKind::InvalidInput,
        ))?),
        None => None,
    };
    let mut last = EngineError::Settings("listen ports");
    // A port found free can be taken before librqbit binds it: try again.
    for attempt in 0..4 {
        let listen = match &network.listen {
            Listen::Off => None,
            Listen::On { address, ports } => Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: SocketAddr::new(*address, free_port(*address, ports, attempt)?),
                enable_upnp_port_forwarding: network.upnp,
                ipv4_only: address.is_ipv4(),
                ..ListenerOptions::default()
            }),
        };
        let ipv4_only = matches!(
            network.listen,
            Listen::On {
                address: IpAddr::V4(_),
                ..
            }
        );
        // Ours, so the tracker hooks know which session asks.
        let peer_id = crate::trackers::new_peer_id();
        let options = SessionOptions {
            peer_id: Some(peer_id),
            dht: network.dht.then_some(DhtSessionConfig {
                bootstrap_addrs: None,
                port: None,
                persistence: None,
            }),
            disable_trackers: !network.trackers,
            fastresume: false,
            persistence: None,
            verified_bitfields: Some(records.clone()),
            runtime_worker_threads: Some(BLOCKING_PERMITS),
            listen,
            disable_local_service_discovery: true,
            ipv4_only,
            blocklist_url: blocklist_url.clone(),
            ratelimits: LimitsConfig {
                download_bps: network.rate_limits.download,
                upload_bps: network.rate_limits.upload,
            },
            ..SessionOptions::default()
        };
        let session = librqbit::Session::new_with_opts(root.to_owned(), options);
        match tokio::spawn(session).await {
            Ok(Ok(session)) => {
                // No torrent is added before this: none has announced.
                if let Err(e) = crate::trackers::register(peer_id, &session, network.allow_lan) {
                    session.stop().await;
                    return Err(engine_error(e));
                }
                return Ok(session);
            }
            Ok(Err(e)) => last = engine_error(e),
            Err(_) => last = EngineError::Panicked,
        }
        if matches!(network.listen, Listen::Off) {
            break;
        }
    }
    Err(last)
}

/// The first port of `ports` that binds now, skipping `skip` of them; a
/// `0..=0` range lets the system pick.
fn free_port(
    address: IpAddr,
    ports: &std::ops::RangeInclusive<u16>,
    skip: usize,
) -> Result<u16, EngineError> {
    if *ports == (0..=0) {
        let probe = TcpListener::bind((address, 0))
            .map_err(|e| EngineError::Io("find a free port", e.kind()))?;
        return probe
            .local_addr()
            .map(|a| a.port())
            .map_err(|e| EngineError::Io("find a free port", e.kind()));
    }
    ports
        .clone()
        .filter(|&port| TcpListener::bind((address, port)).is_ok())
        .nth(skip)
        .ok_or(EngineError::Settings("no free port in the listen range"))
}

fn v1_hash(metainfo: &Metainfo) -> Result<Id20, EngineError> {
    match metainfo.info_hashes.v1() {
        Some(InfoHash::V1(hash)) => Ok(Id20::new(hash)),
        _ => Err(EngineError::Unsupported("v2-only torrents")),
    }
}

async fn add_to_session(
    root: &Root,
    session: &Arc<librqbit::Session>,
    network: &NetworkSettings,
    saved: &Saved,
    peers: Vec<SocketAddr>,
) -> Result<Arc<ManagedTorrent>, EngineError> {
    let id = v1_hash(&saved.metainfo)?;
    let hash = saved.metainfo.info_hashes.primary();
    let folder = root.verify_folder(hash)?;
    let folder_str = folder
        .to_str()
        .ok_or(EngineError::UnsafeRoot("the folder's path is not UTF-8"))?
        .to_owned();
    let options = AddTorrentOptions {
        paused: saved.paused,
        only_files: Some(saved.selected.clone()),
        // The folder is ours and was created empty; resuming needs this
        // to reuse what is already on disk.
        overwrite: true,
        output_folder: Some(folder_str),
        disable_trackers: !network.trackers,
        initial_peers: (!peers.is_empty()).then_some(peers),
        ..AddTorrentOptions::default()
    };
    let torrent = AddTorrent::TorrentFileBytes(saved.metainfo.to_torrent().into());
    let session_for_task = session.clone();
    let response = tokio::spawn(async move {
        session_for_task
            .add_torrent(torrent, Some(options))
            .await
            .map_err(engine_error)
    })
    .await
    .map_err(|_| EngineError::Panicked)??;
    let handle = match response {
        AddTorrentResponse::Added(_, handle) => handle,
        AddTorrentResponse::AlreadyManaged(..) => return Err(EngineError::AlreadyAdded),
        AddTorrentResponse::ListOnly(_) => return Err(EngineError::Mismatch("add response")),
    };
    let checked = added_as_saved(
        handle.info_hash() == id,
        handle.output_folder() == folder.as_path(),
        handle
            .with_metadata(|m| {
                (
                    same_files(&m.info, &saved.metainfo),
                    m.info.info().private == saved.metainfo.private,
                )
            })
            .ok(),
    );
    if let Err(e) = checked {
        let _ = session
            .delete(TorrentIdOrHash::Id(handle.id()), false)
            .await;
        return Err(e);
    }
    Ok(handle)
}

/// Whether the torrent the engine added is the one saved: the same info
/// hash and folder, and, once its metadata is there, the same files and
/// private flag (`files_private`). Each mismatch names what differs.
fn added_as_saved(
    hash: bool,
    folder: bool,
    files_private: Option<(bool, bool)>,
) -> Result<(), EngineError> {
    if !hash {
        return Err(EngineError::Mismatch("info hash"));
    }
    if !folder {
        return Err(EngineError::Mismatch("folder"));
    }
    match files_private {
        None => Err(EngineError::Mismatch("metadata")),
        Some((false, _)) => Err(EngineError::Mismatch("file list")),
        // librqbit keeps a private torrent (BEP 27) off DHT, local
        // service discovery and peer exchange, and announces it only to
        // its own trackers, by the flag it read itself: it must be the
        // one we read.
        Some((true, false)) => Err(EngineError::PrivateMismatch),
        Some((true, true)) => Ok(()),
    }
}

async fn inspect(
    session: Arc<librqbit::Session>,
    network: NetworkSettings,
    source: Source,
    options: InspectOptions,
) -> Result<Metainfo, EngineError> {
    let (add, expected) = match &source {
        Source::Torrent(metainfo) => {
            v1_hash(metainfo)?;
            revalidate(metainfo)?;
            (
                AddTorrent::TorrentFileBytes(metainfo.to_torrent().into()),
                metainfo.info_hashes,
            )
        }
        Source::Magnet(magnet) => {
            if magnet.info_hashes().v1().is_none() {
                return Err(EngineError::Unsupported("v2-only magnet links"));
            }
            if !has_peer_source(magnet, &network, &options) {
                return Err(EngineError::NoPeerSource);
            }
            (AddTorrent::from_url(magnet.to_link()), magnet.info_hashes())
        }
    };
    let disable_trackers = !network.trackers;
    let peers = options.peers.clone();
    let add_options = move || AddTorrentOptions {
        list_only: true,
        disable_trackers,
        initial_peers: (!peers.is_empty()).then(|| peers.clone()),
        ..AddTorrentOptions::default()
    };
    let retries = matches!(source, Source::Magnet(_));
    let task = tokio::spawn(async move {
        loop {
            let attempt = session
                .add_torrent(clone_add(&add), Some(add_options()))
                .await;
            match attempt {
                Ok(response) => return Ok(response),
                // With only the given peers to ask, librqbit gives up once
                // they are all tried; ask them again until the deadline,
                // as it does by itself with trackers or DHT.
                Err(e) if retries && peers_ran_out(&e) => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(e) => return Err(engine_error(e)),
            }
        }
    });
    let abort = task.abort_handle();
    let deadline = tokio::time::sleep(options.timeout);
    tokio::pin!(deadline);
    tokio::pin!(task);
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    let response = loop {
        tokio::select! {
            joined = &mut task => break joined.map_err(|_| EngineError::Panicked)??,
            () = &mut deadline => {
                abort.abort();
                return Err(EngineError::MetadataTimeout);
            }
            _ = tick.tick() => {
                if options.cancel.is_cancelled() {
                    abort.abort();
                    return Err(EngineError::Cancelled);
                }
            }
        }
    };
    let AddTorrentResponse::ListOnly(list) = response else {
        return Err(EngineError::Mismatch("list response"));
    };
    let metainfo = match source {
        Source::Torrent(metainfo) => metainfo,
        Source::Magnet(magnet) => {
            // Fetched metadata is as untrusted as a file: validated by our
            // own pass, then held to the magnet's hashes. It is an info
            // dictionary (BEP 9) librqbit wrapped with the magnet's
            // trackers, so it never has `piece layers`.
            let mut metainfo =
                Metainfo::from_saved_with(&list.torrent_bytes[..], &Limits::DEFAULT)?;
            metainfo.trackers = magnet.trackers().to_vec();
            metainfo
        }
    };
    if !metainfo.info_hashes.matches(&expected) || v1_hash(&metainfo)? != list.info_hash {
        return Err(EngineError::Mismatch("info hash"));
    }
    if !same_files(&list.info, &metainfo) {
        return Err(EngineError::Mismatch("file list"));
    }
    Ok(metainfo)
}

/// librqbit 9.1.0's words when every known peer was tried without
/// getting the metadata; any other error is final.
fn peers_ran_out(e: &impl std::fmt::Display) -> bool {
    let text = format!("{e:#}");
    text.contains("address stream exhausted") || text.contains("no way to discover")
}

fn clone_add(add: &AddTorrent<'static>) -> AddTorrent<'static> {
    match add {
        AddTorrent::Url(url) => AddTorrent::Url(url.clone()),
        AddTorrent::TorrentFileBytes(bytes) => AddTorrent::TorrentFileBytes(bytes.clone()),
    }
}

/// Whether librqbit reads the same files as our validator: same count,
/// order, sizes, padding and path bytes. Our names are the checked ones,
/// so this is what keeps librqbit's paths inside the torrent's folder.
fn same_files<B: AsRef<[u8]>>(info: &ValidatedTorrentMetaV1Info<B>, metainfo: &Metainfo) -> bool {
    let mut ours = metainfo.files.iter();
    for theirs in info.iter_file_details() {
        let Some(file) = ours.next() else {
            return false;
        };
        let attrs = theirs.attrs();
        if theirs.len != file.length || attrs.padding != file.pad || attrs.symlink {
            return false;
        }
        if !theirs
            .filename
            .iter_components_bytes()
            .map(<[u8]>::to_vec)
            .eq(file.path.iter().map(|c| c.as_bytes().to_vec()))
        {
            return false;
        }
    }
    ours.next().is_none()
}

fn engine_error(e: impl std::fmt::Display) -> EngineError {
    EngineError::Engine(engine_message(&format!("{e:#}")))
}

/// Every torrent's stats, live ones from what the tick that came just
/// before saw (`seen`), not from a read of their own.
///
/// A second read could find librqbit in another state than the tick
/// did, as a check that ends in between and starts the torrent: the
/// snapshot would then say seeding while the tick, seeing it still
/// checking, did not start counting seeding time, and a clock that moves
/// on would not be counted until the next tick. A snapshot taken from the
/// tick's reads says nothing the counts do not stand for.
fn snapshot(inner: &Inner, seen: &Seen) -> Vec<Stats> {
    inner
        .torrents
        .iter()
        .map(|(hash, entry)| stats_from(*hash, entry, inner.network.seeding, seen.get(hash)))
        .collect()
}

/// librqbit's stats of the live torrents a tick read, by torrent.
type Seen = BTreeMap<InfoHash, TorrentStats>;

fn entry_stats(info_hash: InfoHash, entry: &Entry, default: SeedLimits) -> Stats {
    stats_from(info_hash, entry, default, None)
}

/// A torrent's stats, a live one's from `raw` when given (read under
/// the same lock, of its current handle), else read now.
fn stats_from(
    info_hash: InfoHash,
    entry: &Entry,
    default: SeedLimits,
    raw: Option<&TorrentStats>,
) -> Stats {
    let saved = entry.saved.as_ref();
    let selected = saved.map_or(0, |s| selected_bytes(&s.metainfo, &s.selected));
    let mut stats = Stats {
        info_hash,
        root: entry.kind,
        state: TorrentState::Failed(entry.failure.clone().unwrap_or(Failure::BadState)),
        selected_bytes: selected,
        have_bytes: 0,
        uploaded_bytes: saved.map_or(0, |s| s.uploaded),
        download_rate: 0,
        upload_rate: 0,
        peers: 0,
        seeders: 0,
        seeding_time: saved.map_or(Duration::ZERO, |s| s.seeding),
        seed_limits: saved.map_or(default, |s| s.limits_or(default)),
        private: saved.is_some_and(|s| s.metainfo.private),
        ratio_waived: saved.is_some_and(|s| s.ratio_waived(default)),
    };
    if let Some(have) = entry.moving {
        stats.state = TorrentState::Moving;
        stats.have_bytes = have;
        return stats;
    }
    if let Some(end) = saved.and_then(|s| s.finished)
        && entry.failure.is_none()
    {
        stats.state = TorrentState::Finished(end);
        stats.have_bytes = selected;
        return stats;
    }
    let (Some(handle), Some(saved)) = (&entry.handle, saved) else {
        return stats;
    };
    let read;
    let raw = if let Some(raw) = raw {
        raw
    } else {
        read = handle.stats();
        &read
    };
    (stats.state, stats.have_bytes) = read_live(raw, saved);
    if let Some(live) = &raw.live {
        stats.download_rate = mib_per_s_to_bytes(live.download_speed.mbps);
        stats.upload_rate = mib_per_s_to_bytes(live.upload_speed.mbps);
        stats.peers = live.snapshot.peer_stats.live;
        stats.seeders = live.snapshot.peer_stats.live_seeders;
    }
    stats
}

/// A torrent's state and the selected bytes it has, from librqbit's stats.
fn read_live(raw: &TorrentStats, saved: &Saved) -> (TorrentState, u64) {
    let selected = selected_bytes(&saved.metainfo, &saved.selected);
    let have = if raw.file_progress.is_empty() {
        // While checking, librqbit counts the bytes checked so far, of
        // every file: not progress.
        0
    } else if raw.finished {
        // Every selected piece is here, and so every selected byte. The
        // per-file counts may still fall short: librqbit 9.1.0 credits a
        // finished piece only to the files up to the first that does not
        // touch it, so a file after an empty one inside the same piece
        // never gets that piece's share while the torrent runs.
        selected
    } else {
        saved
            .selected
            .iter()
            .filter_map(|&i| raw.file_progress.get(i))
            .sum::<u64>()
            .min(selected)
    };
    let state = match raw.state {
        TorrentStatsState::Initializing { .. } => TorrentState::Checking,
        TorrentStatsState::Paused => TorrentState::Paused,
        TorrentStatsState::Live if raw.finished => TorrentState::Seeding,
        TorrentStatsState::Live => TorrentState::Downloading,
        TorrentStatsState::Error => TorrentState::Failed(Failure::Engine(engine_message(
            raw.error.as_deref().unwrap_or("unknown error"),
        ))),
    };
    (state, have)
}

/// A policy tick: brings every live torrent's upload and seeding counts
/// up to date, saves them when due, and finishes the torrents done
/// seeding. Returns what it read of the live ones, for a snapshot of
/// the same state ([`snapshot`]).
async fn tick(shared: &Shared, inner: &mut Inner) -> Seen {
    let now = shared.clock.now();
    let default = inner.network.seeding;
    let mut seen = Seen::new();
    let mut done = Vec::new();
    let mut to_record = Vec::new();
    for (hash, entry) in &mut inner.torrents {
        // Its state is the move's until it is in place.
        if entry.moving.is_some() {
            continue;
        }
        if entry.finish_unsaved {
            if let Some(saved) = &entry.saved {
                entry.finish_unsaved = entry.root.save(saved).is_err();
            }
            continue;
        }
        let (Some(handle), Some(saved)) = (&entry.handle, entry.saved.as_mut()) else {
            continue;
        };
        if saved.finished.is_some() {
            continue;
        }
        // The upload counter of the run it is from: librqbit starts a new
        // one, from zero, each time the torrent starts.
        let live = handle.live();
        let new_run = entry.run.changed(live.as_ref());
        let uploaded = live.as_ref().map_or(0, |l| l.get_uploaded_bytes());
        saved.uploaded = saved
            .uploaded
            .saturating_add(entry.meter.uploaded(uploaded, new_run));
        let raw = handle.stats();
        let (state, have) = read_live(&raw, saved);
        saved.seeding = saved
            .seeding
            .saturating_add(entry.meter.seeded(state == TorrentState::Seeding, now));
        let size = selected_bytes(&saved.metainfo, &saved.selected);
        let complete = size > 0 && have >= size;
        // Every selected piece held: librqbit writes to these files no
        // more, so what they are now is what the next start can trust.
        let held = complete && matches!(state, TorrentState::Seeding | TorrentState::Paused);
        let recorded = entry
            .recorded
            .as_ref()
            .is_some_and(|r| std::ptr::eq(r.as_ptr(), Arc::as_ptr(handle)));
        if !held {
            entry.recorded = None;
        } else if !recorded {
            entry.recorded = Some(Arc::downgrade(handle));
            to_record.push((
                entry.root.clone(),
                *hash,
                saved.metainfo.clone(),
                handle.id(),
            ));
        }
        let end = (complete && matches!(state, TorrentState::Seeding | TorrentState::Paused))
            .then(|| {
                let limits = saved.limits_or(default);
                seeding_done(&limits, saved.uploaded, size, saved.seeding)
            })
            .flatten();
        if let Some(end) = end {
            done.push((*hash, end));
        } else if entry.meter.save_due(now) {
            // A failed save keeps the counts in memory, for the next one.
            let _ = entry.root.save(saved);
        }
        seen.insert(*hash, raw);
    }
    let Some(session) = inner.session.clone() else {
        return seen;
    };
    record_verified(&session, &shared.records, to_record);
    for (hash, end) in done {
        if let Some(entry) = inner.torrents.get_mut(&hash) {
            let _ = finish(shared, &session, entry, end).await;
        }
    }
    #[cfg(test)]
    if shared
        .unpause_after_tick
        .swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        for handle in inner.torrents.values().filter_map(|e| e.handle.as_ref()) {
            if handle.is_paused() {
                let _ = session.unpause(handle).await;
            }
        }
    }
    seen
}

/// Records the pieces each of `torrents` holds as verified, off the
/// engine's threads: each file synced, then stamped
/// ([`crate::verified::record`]). Missed by a shutdown that comes first,
/// which costs the next start a full check, never a wrong piece.
fn record_verified(
    session: &Arc<librqbit::Session>,
    records: &Arc<Records>,
    torrents: Vec<(Root, InfoHash, Metainfo, usize)>,
) {
    if torrents.is_empty() {
        return;
    }
    let api = librqbit::Api::new(session.clone(), None);
    let jobs: Vec<_> = torrents
        .into_iter()
        .filter_map(|(root, hash, metainfo, id)| {
            let (bits, _) = api.api_dump_haves(TorrentIdOrHash::Id(id)).ok()?;
            Some((root, hash, metainfo, bits.as_raw_slice().to_vec()))
        })
        .collect();
    let records = records.clone();
    tokio::task::spawn_blocking(move || {
        for (root, hash, metainfo, bits) in jobs {
            let folder = root.folder(hash);
            if let Some(text) = crate::verified::record(&metainfo, &bits, &folder, &records.stop) {
                let _ = root.save_verified(hash, &text);
            }
        }
    });
}

/// Ends a torrent's seeding: saved as finished first, so a crash midway
/// never seeds it again, then taken out of librqbit with its files kept.
async fn finish(
    shared: &Shared,
    session: &Arc<librqbit::Session>,
    entry: &mut Entry,
    end: SeedEnd,
) -> Result<(), EngineError> {
    let Some(saved) = entry.saved.as_mut() else {
        return Err(EngineError::NotComplete);
    };
    saved.finished = Some(end);
    entry.meter.saved(shared.clock.now());
    let saved_ok = entry.root.save(saved);
    entry.finish_unsaved = saved_ok.is_err();
    if let Some(handle) = entry.handle.take()
        && session
            .delete(TorrentIdOrHash::Id(handle.id()), false)
            .await
            .is_err()
    {
        // Still in librqbit until the session ends: at least not
        // uploading.
        let _ = session.pause(&handle).await;
    }
    // Its streams read the files from now on.
    shared.streams.cut(saved.metainfo.info_hashes.primary());
    saved_ok
}

/// Sets librqbit's session-wide limiters to `network`'s caps.
fn apply_rate_limits(session: &librqbit::Session, network: &NetworkSettings) {
    session
        .ratelimits
        .set_download_bps(network.rate_limits.download);
    session
        .ratelimits
        .set_upload_bps(network.rate_limits.upload);
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a rate shown to the user; negative or huge values clamp"
)]
fn mib_per_s_to_bytes(mib: f64) -> u64 {
    if mib.is_finite() && mib > 0.0 {
        (mib * 1024.0 * 1024.0) as u64
    } else {
        0
    }
}

/// Runs [`tick_loop`], and starts it again after a panic, one interval
/// later: without it, snapshots and the seeding policy would stop for
/// good, with nothing to say so. Ends with the engine.
async fn supervise_ticks(shared: Arc<Shared>, every: Duration) {
    loop {
        match tokio::spawn(tick_loop(shared.clone(), every)).await {
            Err(e) if e.is_panic() => tokio::time::sleep(every).await,
            // Stopped, or the runtime is shutting down.
            _ => return,
        }
    }
}

async fn tick_loop(shared: Arc<Shared>, every: Duration) {
    let mut interval = tokio::time::interval(every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        {
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                return;
            }
            #[cfg(test)]
            if shared.panic_ticks.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                shared
                    .panic_ticks
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                panic!("a tick panicked, as the test asked");
            }
            let seen = tick(&shared, &mut inner).await;
            // Published under the engine's lock, as `subscribe` publishes
            // its first snapshot: readers get snapshots in the order they
            // were taken, never an older one last.
            let mut subscribers = shared
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !subscribers.is_empty() {
                subscribers.publish(&snapshot(&inner, &seen));
            }
        }
    }
}

/// A stream of one of the session's torrents ([`Engine::stream`]).
struct SessionStream {
    shared: Weak<Shared>,
    runtime: Handle,
    torrent: InfoHash,
    file: usize,
    layout: Layout,
    /// The torrent's folder, as the cursors last found it.
    folder: Arc<Mutex<PathBuf>>,
    bytes: Arc<DiskBytes>,
}

/// How many times a read looks for the torrent's handle again, after a
/// move, a restart or a finish replaced it under the read, before it
/// gives up.
const RESOLVE_TRIES: usize = 4;

impl Backend for SessionStream {
    fn cursor(&self) -> Box<dyn Cursor> {
        Box::new(EngineCursor {
            cut: self
                .shared
                .upgrade()
                .map(|shared| shared.streams.cuts(self.torrent)),
            shared: self.shared.clone(),
            torrent: self.torrent,
            file: self.file,
            folder: self.folder.clone(),
            mode: None,
        })
    }

    fn bytes(&self) -> Arc<dyn Bytes> {
        self.bytes.clone()
    }

    fn view(&self) -> View {
        let (shared, torrent, layout) = (self.shared.clone(), self.torrent, self.layout.clone());
        let view = async move {
            let Some(shared) = shared.upgrade() else {
                return View::gone();
            };
            let inner = shared.inner.lock().await;
            let Some(entry) = inner.torrents.get(&torrent).filter(|_| !inner.stopped) else {
                return View::gone();
            };
            let numbers = entry_stats(torrent, entry, inner.network.seeding);
            let resolving = entry
                .handle
                .as_ref()
                .is_some_and(|h| h.metadata.load().is_none());
            let state = match numbers.state {
                TorrentState::Finished(_) => ViewState::Finished,
                TorrentState::Failed(f) => ViewState::Failed(f),
                _ if resolving => ViewState::Metadata,
                TorrentState::Checking | TorrentState::Moving => ViewState::Checking,
                TorrentState::Paused => ViewState::Paused,
                TorrentState::Downloading | TorrentState::Seeding => ViewState::Live,
            };
            let have = match (&entry.handle, &inner.session) {
                (Some(handle), Some(session)) => {
                    have_pieces(session, handle, &layout).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            View {
                state,
                have,
                peers: numbers.peers,
                download_rate: numbers.download_rate,
            }
        };
        wait_on(&self.runtime, view, |_| None).unwrap_or_else(|_| View::gone())
    }

    fn prefetch(
        &self,
        permits: Arc<tokio::sync::Semaphore>,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>> {
        if self.layout.len == 0 {
            return None;
        }
        let permit = permits.try_acquire_owned().ok()?;
        let (shared, torrent, file, layout) = (
            self.shared.clone(),
            self.torrent,
            self.file,
            self.layout.clone(),
        );
        Some(Box::pin(async move {
            let _permit = permit;
            prefetch(shared, torrent, file, layout).await;
        }))
    }
}

/// Holds librqbit file streams on the head and the tail of a file until
/// both [`PREFETCH_SPAN`]s are in: librqbit fetches each stream's window
/// first (S3 finding 1). Ends early when the torrent goes or its handle
/// changes; the reads go on fetching their own windows.
async fn prefetch(shared: Weak<Shared>, torrent: InfoHash, file: usize, layout: Layout) {
    use tokio::io::AsyncSeekExt as _;
    let (handle, session) = {
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let inner = shared.inner.lock().await;
        let Some(handle) = inner.torrents.get(&torrent).and_then(|e| e.handle.clone()) else {
            return;
        };
        let Some(session) = inner.session.clone() else {
            return;
        };
        (handle, session)
    };
    let len = layout.len;
    let head_end = layout.piece_at(PREFETCH_SPAN.min(len) - 1);
    let tail_start = layout.piece_at(len.saturating_sub(PREFETCH_SPAN));
    let Ok(head) = handle.clone().stream(file).await else {
        return;
    };
    // A short file is all in the head's window.
    let tail = if len > ENGINE_WINDOW {
        let Ok(mut tail) = handle.clone().stream(file).await else {
            return;
        };
        if tail
            .seek(std::io::SeekFrom::Start(len - PREFETCH_SPAN))
            .await
            .is_err()
        {
            return;
        }
        Some(tail)
    } else {
        None
    };
    loop {
        tokio::time::sleep(crate::streaming::PREFETCH_POLL).await;
        let Some(have) = have_pieces(&session, &handle, &layout) else {
            return;
        };
        let pieces = have.len();
        let head_in = have.iter().take(head_end + 1).all(|&h| h);
        let tail_in = have.iter().skip(tail_start.min(pieces)).all(|&h| h);
        if head_in && tail_in {
            break;
        }
    }
    drop((head, tail));
}

/// The pieces of `layout`'s file `handle` holds, from the file's first;
/// `None` while it has no piece list (still checking).
fn have_pieces(
    session: &Arc<librqbit::Session>,
    handle: &ManagedTorrent,
    layout: &Layout,
) -> Option<Vec<bool>> {
    let api = librqbit::Api::new(session.clone(), None);
    let (bits, _) = api.api_dump_haves(TorrentIdOrHash::Id(handle.id())).ok()?;
    let first = usize::try_from(layout.first_piece()).ok()?;
    Some(
        (0..layout.pieces())
            .map(|rel| bits.get(first + rel).is_some_and(|b| *b))
            .collect(),
    )
}

/// What a response waits on.
enum Mode {
    /// Done seeding: every piece is on disk, and librqbit has let go.
    Present,
    /// librqbit's own stream of the file: it waits for the piece under
    /// its position, and its window gives the pieces ahead priority.
    Live(std::pin::Pin<Box<dyn LiveStream>>),
}

/// librqbit's file stream, whose type it does not export.
trait LiveStream: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send> LiveStream for T {}

/// The session's [`Cursor`]: librqbit's file stream of the torrent's
/// current handle, found again whenever the handle is replaced.
struct EngineCursor {
    shared: Weak<Shared>,
    torrent: InfoHash,
    file: usize,
    folder: Arc<Mutex<PathBuf>>,
    mode: Option<Mode>,
    cut: Option<tokio::sync::watch::Receiver<u64>>,
}

/// The torrent's handle now, and what a read waits on with it; notes
/// the torrent's folder for the reads, which follow it. `None` while it
/// is being moved: the move's end cuts the streams, and the read looks
/// again then.
async fn resolve(
    shared: Weak<Shared>,
    torrent: InfoHash,
    file: usize,
    folder: Arc<Mutex<PathBuf>>,
) -> std::io::Result<Option<Mode>> {
    let gone = || std::io::Error::other("the download is not running");
    let shared = shared.upgrade().ok_or_else(gone)?;
    let handle = {
        let inner = shared.inner.lock().await;
        let entry = inner
            .torrents
            .get(&torrent)
            .filter(|_| !inner.stopped)
            .ok_or_else(gone)?;
        if entry.moving.is_some() {
            return Ok(None);
        }
        *folder.lock().unwrap_or_else(PoisonError::into_inner) = entry.root.folder(torrent);
        if entry.is_finished() && entry.failure.is_none() {
            return Ok(Some(Mode::Present));
        }
        entry.handle.clone().ok_or_else(gone)?
    };
    drop(shared);
    let stream = handle
        .stream(file)
        .await
        .map_err(|_| std::io::Error::other("the engine refused the stream"))?;
    Ok(Some(Mode::Live(Box::pin(stream))))
}

impl Cursor for EngineCursor {
    fn ready(&mut self, pos: u64) -> Ready<'_> {
        Box::pin(async move {
            for _ in 0..RESOLVE_TRIES {
                while self.mode.is_none() {
                    if let Some(cut) = &mut self.cut {
                        cut.borrow_and_update();
                    }
                    let found = resolve(
                        self.shared.clone(),
                        self.torrent,
                        self.file,
                        self.folder.clone(),
                    );
                    if let Some(mode) = found.await? {
                        self.mode = Some(mode);
                    } else {
                        // Being moved: the move's end cuts the streams,
                        // after the moving mark is gone, so this wakes
                        // to find it in place.
                        let cut = self
                            .cut
                            .as_mut()
                            .ok_or_else(|| std::io::Error::other("the download is not running"))?;
                        cut.changed()
                            .await
                            .map_err(|_| std::io::Error::other("the download is not running"))?;
                    }
                }
                let Self { mode, cut, .. } = &mut *self;
                let Some(Mode::Live(stream)) = mode.as_mut() else {
                    return Ok(());
                };
                let piece = wait_piece(stream.as_mut(), pos);
                let waited = match cut {
                    Some(cut) => tokio::select! {
                        waited = piece => waited.is_ok(),
                        _ = cut.changed() => false,
                    },
                    None => piece.await.is_ok(),
                };
                if waited {
                    return Ok(());
                }
                *mode = None;
            }
            Err(std::io::Error::other(
                "the download changed under the stream",
            ))
        })
    }
}

/// Moves librqbit's stream to `pos` and waits until it holds the piece
/// there: it reads one byte, which it only does once the piece is in.
async fn wait_piece(
    mut stream: std::pin::Pin<&mut (dyn LiveStream + 'static)>,
    pos: u64,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
    stream.seek(std::io::SeekFrom::Start(pos)).await?;
    let mut one = [0u8; 1];
    if stream.read(&mut one).await? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::net::is_local_ip;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    /// An added torrent that is not the saved one says what differs: a
    /// private flag read otherwise is its own error, not the file list.
    #[test]
    fn an_added_torrent_names_what_differs_from_the_saved_one() {
        assert_eq!(added_as_saved(true, true, Some((true, true))), Ok(()));
        assert_eq!(
            added_as_saved(true, true, Some((true, false))),
            Err(EngineError::PrivateMismatch)
        );
        assert_eq!(
            added_as_saved(true, true, Some((false, true))),
            Err(EngineError::Mismatch("file list"))
        );
        assert_eq!(
            added_as_saved(true, true, Some((false, false))),
            Err(EngineError::Mismatch("file list"))
        );
        assert_eq!(
            added_as_saved(true, true, None),
            Err(EngineError::Mismatch("metadata"))
        );
        assert_eq!(
            added_as_saved(true, false, Some((true, true))),
            Err(EngineError::Mismatch("folder"))
        );
        assert_eq!(
            added_as_saved(false, true, Some((true, true))),
            Err(EngineError::Mismatch("info hash"))
        );
    }

    fn offline() -> NetworkSettings {
        NetworkSettings {
            listen: Listen::Off,
            trackers: false,
            ..NetworkSettings::default()
        }
    }

    /// A panic inside the tick loop does not stop it: snapshots keep
    /// coming, and the seeding policy keeps running.
    #[test]
    fn the_tick_loop_outlives_a_panic() {
        let temp = tempfile::tempdir().expect("temp");
        let engine = Session::start(SessionConfig {
            stats_interval: Duration::from_millis(50),
            network: offline(),
            ..SessionConfig::new(temp.path().join("engine"))
        })
        .expect("start");
        let rx = engine.subscribe();
        rx.recv_blocking().expect("first snapshot");
        engine.shared.panic_ticks.store(1, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.shared.panic_ticks.load(Ordering::SeqCst) > 0 {
            assert!(Instant::now() < deadline, "the loop never ticked");
            std::thread::sleep(Duration::from_millis(10));
        }
        while rx.try_recv().is_ok() {}
        let mut got = 0;
        while got < 2 && Instant::now() < deadline {
            if rx.try_recv().is_ok() {
                got += 1;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got, 2, "no snapshots after the panic");
        engine.shutdown();
    }

    /// A one-file torrent of `data`, its piece hash right.
    fn one_file(data: &[u8]) -> Metainfo {
        use sha1::Digest as _;
        let piece: [u8; 20] = sha1::Sha1::digest(data).into();
        let mut bytes = format!(
            "d4:infod6:lengthi{}e4:name20:Example Anime 01.mkv12:piece lengthi16384e6:pieces20:",
            data.len()
        )
        .into_bytes();
        bytes.extend_from_slice(&piece);
        bytes.extend_from_slice(b"ee");
        Metainfo::from_torrent(&bytes).expect("valid")
    }

    fn wait_state(engine: &Session, hash: InfoHash, root: RootKind, wanted: &TorrentState) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let all = engine.stats();
            if all
                .iter()
                .any(|s| s.info_hash == hash && s.root == root && s.state == *wanted)
            {
                return;
            }
            assert!(Instant::now() < deadline, "{all:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A snapshot tells the state the tick that took it counted by: one
    /// that says seeding has the seeding time running from then on, even
    /// when librqbit starts the torrent between the tick's reads and the
    /// snapshot (as when a check ends and starts it).
    #[test]
    fn a_snapshot_that_says_seeding_counts_seeding_time() {
        let temp = tempfile::tempdir().expect("temp");
        let clock = Arc::new(crate::seeding::ManualClock::new());
        let start = || {
            Session::start(SessionConfig {
                stats_interval: Duration::from_hours(1),
                network: NetworkSettings {
                    seeding: SeedLimits::UNLIMITED,
                    ..offline()
                },
                clock: clock.clone(),
                ..SessionConfig::new(temp.path().join("engine"))
            })
            .expect("start")
        };
        let data = b"Fictional episode bytes, not a real video.".repeat(9);
        let engine = start();
        let hash = engine
            .add(AddRequest {
                metainfo: one_file(&data),
                selected: vec![0],
                paused: true,
                peers: Vec::new(),
                seeding: None,
                root: RootKind::Manga,
            })
            .expect("add");
        let folder = engine
            .root(RootKind::Manga)
            .expect("manga")
            .join(hash.to_string());
        std::fs::write(folder.join("Example Anime 01.mkv"), &data).expect("write");
        engine.shutdown();
        let engine = start();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let all = engine.stats();
            if all
                .iter()
                .any(|s| s.info_hash == hash && s.state == TorrentState::Paused && s.is_finished())
            {
                break;
            }
            assert!(Instant::now() < deadline, "{all:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        // librqbit starts it right after the next tick has read it.
        engine
            .shared
            .unpause_after_tick
            .store(true, Ordering::SeqCst);
        loop {
            let all = engine.stats();
            if all
                .iter()
                .any(|s| s.info_hash == hash && s.state == TorrentState::Seeding)
            {
                break;
            }
            assert!(Instant::now() < deadline, "{all:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        clock.advance(Duration::from_mins(10));
        let seeded = engine
            .stats()
            .into_iter()
            .find(|s| s.info_hash == hash)
            .map(|s| s.seeding_time);
        assert_eq!(seeded, Some(Duration::from_mins(10)));
        engine.shutdown();
    }

    /// Between two file systems a move copies, reads the copy back, and
    /// only then deletes the original; librqbit takes the torrent back
    /// from the copy and seeds it without fetching anything.
    #[test]
    fn a_move_by_copy_seeds_from_the_copy() {
        let temp = tempfile::tempdir().expect("temp");
        let roots = Roots {
            anime: Some(temp.path().join("Anime/.engine")),
            cache: Some(temp.path().join("cache")),
            ..Roots::default()
        };
        let start = || {
            Session::start(SessionConfig {
                stats_interval: Duration::from_millis(50),
                network: offline(),
                ..SessionConfig::with_roots(roots.clone())
            })
            .expect("start")
        };
        let data = b"Fictional episode bytes, not a real video.".repeat(9);
        let engine = start();
        let hash = engine
            .add(AddRequest {
                metainfo: one_file(&data),
                selected: vec![0],
                paused: true,
                peers: Vec::new(),
                seeding: None,
                root: RootKind::Cache,
            })
            .expect("add");
        let cached = engine
            .root(RootKind::Cache)
            .expect("cache")
            .join(hash.to_string());
        std::fs::write(cached.join("Example Anime 01.mkv"), &data).expect("write");
        engine.shutdown();
        let engine = start();
        engine.resume(hash).expect("resume");
        wait_state(&engine, hash, RootKind::Cache, &TorrentState::Seeding);
        engine.shared.force_copy.store(true, Ordering::SeqCst);
        engine.move_to(hash, RootKind::Anime).expect("moved");
        wait_state(&engine, hash, RootKind::Anime, &TorrentState::Seeding);
        assert!(!cached.exists());
        let moved = engine
            .root(RootKind::Anime)
            .expect("anime")
            .join(hash.to_string());
        assert_eq!(
            std::fs::read(moved.join("Example Anime 01.mkv")).expect("read"),
            data
        );
        assert_eq!(
            engine.move_to(hash, RootKind::Manga),
            Err(EngineError::NoRoot(RootKind::Manga))
        );
        engine.shutdown();
    }

    /// A one-file torrent of `pieces` pieces whose hashes match nothing,
    /// so that checking its file, of that length, reads all of it.
    fn wrong_hashes(pieces: usize) -> Metainfo {
        let mut bytes = format!(
            "d4:infod6:lengthi{}e4:name20:Example Anime 01.mkv12:piece lengthi16384e6:pieces{}:",
            pieces * 16384,
            pieces * 20
        )
        .into_bytes();
        bytes.extend(std::iter::repeat_n(0u8, pieces * 20));
        bytes.extend_from_slice(b"ee");
        Metainfo::from_torrent(&bytes).expect("valid")
    }

    /// A torrent that is checking its files on a new start, of a file
    /// long enough for the check to take a while, saved paused or not.
    fn checking_on_start(temp: &Path, paused: bool) -> (Session, InfoHash) {
        // 256 MiB, sparse: about 150 ms of checking on a fast machine.
        const PIECES: usize = 16384;
        let start = || {
            Session::start(SessionConfig {
                stats_interval: Duration::from_millis(50),
                network: offline(),
                ..SessionConfig::new(temp.join("engine"))
            })
            .expect("start")
        };
        let engine = start();
        let hash = engine
            .add(AddRequest {
                metainfo: wrong_hashes(PIECES),
                selected: vec![0],
                paused,
                peers: Vec::new(),
                seeding: None,
                root: RootKind::Manga,
            })
            .expect("add");
        let file = engine
            .root(RootKind::Manga)
            .expect("manga")
            .join(hash.to_string())
            .join("Example Anime 01.mkv");
        engine.shutdown();
        std::fs::File::options()
            .write(true)
            .open(file)
            .and_then(|f| f.set_len((PIECES * 16384) as u64))
            .expect("length");
        let engine = start();
        assert!(
            is_initializing(&handle_of(&engine, hash)),
            "the check is over before the test could start"
        );
        (engine, hash)
    }

    fn handle_of(engine: &Session, hash: InfoHash) -> Arc<ManagedTorrent> {
        engine.shared.inner.blocking_lock().torrents[&hash]
            .handle
            .clone()
            .expect("a handle")
    }

    /// A resume while librqbit checks the files leaves librqbit alone
    /// (see `reconcile_after_check`), and starts the torrent once the
    /// check is over.
    #[test]
    fn a_resume_while_checking_waits_for_the_check() {
        let temp = tempfile::tempdir().expect("temp");
        let (engine, hash) = checking_on_start(temp.path(), true);
        let handle = handle_of(&engine, hash);
        engine.resume(hash).expect("resume");
        // In this order: librqbit leaves `Initializing` only once.
        let paused = handle.is_paused();
        if is_initializing(&handle) {
            assert!(paused, "librqbit was told to start during the check");
        }
        wait_state(&engine, hash, RootKind::Manga, &TorrentState::Downloading);
        engine.shutdown();
    }

    /// A pause while librqbit checks the files lets the check end, and
    /// pauses the torrent then; a resume starts it again.
    #[test]
    fn a_pause_while_checking_pauses_once_checked() {
        let temp = tempfile::tempdir().expect("temp");
        let (engine, hash) = checking_on_start(temp.path(), false);
        engine.pause(hash).expect("pause");
        wait_state(&engine, hash, RootKind::Manga, &TorrentState::Paused);
        engine.resume(hash).expect("resume");
        wait_state(&engine, hash, RootKind::Manga, &TorrentState::Downloading);
        engine.shutdown();
    }

    /// A small deterministic generator, for addresses spread over the
    /// whole space.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }
    }

    /// The blocklist as librqbit itself parses it agrees with
    /// `is_local_ip`, both ways: every `/16` boundary of IPv4, every
    /// first-segment boundary of IPv6, the IPv4 forms embedded in IPv6,
    /// and random addresses. Only the very last address of each family
    /// escapes: librqbit's list format ends ranges one past the last
    /// address, which saturates there. Neither can be a peer (the IPv4
    /// broadcast address and a reserved-scope IPv6 multicast address).
    #[test]
    fn librqbit_reads_the_blocklist_as_is_local_ip() {
        let temp = tempfile::tempdir().expect("temp");
        let root = Root::open(&temp.path().join("engine")).expect("root");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let session = runtime
            .block_on(build_session(&root, &offline(), &Arc::default()))
            .expect("session");
        let unblockable: [IpAddr; 2] = [
            Ipv4Addr::BROADCAST.into(),
            Ipv6Addr::from_bits(u128::MAX).into(),
        ];
        let mut checked = 0u32;
        let mut check = |ip: IpAddr| {
            let expected = is_local_ip(ip) && !unblockable.contains(&ip);
            assert_eq!(session.blocklist.has(ip), expected, "{ip}");
            checked += 1;
        };
        let mut v4 = Vec::new();
        for hi in 0..=u16::MAX {
            let [a, b] = hi.to_be_bytes();
            v4.push(Ipv4Addr::new(a, b, 0, 0));
            v4.push(Ipv4Addr::new(a, b, 255, 255));
        }
        let mut rng = Lcg(0x5eed);
        for _ in 0..200_000 {
            #[allow(clippy::cast_possible_truncation, reason = "the low 32 bits")]
            v4.push(Ipv4Addr::from_bits(rng.next() as u32));
        }
        for &ip in &v4 {
            check(ip.into());
            let [a, b, c, d] = ip.octets();
            let (hi, lo) = (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]));
            #[allow(clippy::cast_possible_truncation, reason = "a random segment")]
            let tail = rng.next() as u16;
            for v6 in [
                ip.to_ipv6_mapped(),
                Ipv6Addr::new(0, 0, 0, 0, 0, 0, hi, lo),
                Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, hi, lo),
                Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, hi, lo),
                Ipv6Addr::new(0x2002, hi, lo, 0, 0, 0, 0, 0),
                Ipv6Addr::new(0x2002, hi, lo, tail, 0, 0, 0, 0xffff),
                Ipv6Addr::new(0x2002, hi, lo, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff),
            ] {
                check(v6.into());
            }
        }
        for first in 0..=u16::MAX {
            check(Ipv6Addr::new(first, 0, 0, 0, 0, 0, 0, 0).into());
            check(
                Ipv6Addr::new(
                    first, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
                )
                .into(),
            );
        }
        for _ in 0..200_000 {
            let ip = Ipv6Addr::from_bits(u128::from(rng.next()) << 64 | u128::from(rng.next()));
            check(ip.into());
        }
        assert!(checked > 1_000_000);
        // And librqbit refuses those it holds, so the check means something.
        assert!(session.blocklist.has("192.168.1.1".parse().expect("ip")));
        assert!(!session.blocklist.has("192.0.2.1".parse().expect("ip")));
        runtime.block_on(session.stop());
    }

    /// A one-file torrent of `data` in pieces of 16 KiB, its hashes right.
    fn pieced(data: &[u8]) -> Metainfo {
        use sha1::Digest as _;
        let hashes: Vec<u8> = data
            .chunks(16 * 1024)
            .flat_map(|c| <[u8; 20]>::from(sha1::Sha1::digest(c)))
            .collect();
        let mut bytes = format!(
            "d4:infod6:lengthi{}e4:name20:Example Anime 02.mkv12:piece lengthi16384e6:pieces{}:",
            data.len(),
            hashes.len()
        )
        .into_bytes();
        bytes.extend_from_slice(&hashes);
        bytes.extend_from_slice(b"ee");
        Metainfo::from_torrent(&bytes).expect("valid")
    }

    fn episode_bytes() -> Vec<u8> {
        (0..40 * 16 * 1024u32)
            .map(|i| u8::try_from((i * 7 + i / 977) % 251).expect("fits"))
            .collect()
    }

    /// Waits for `path` to exist: a record is written off the engine's
    /// threads once the torrent is complete.
    fn wait_file(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < deadline, "{path:?} never came");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The torrent's stats once librqbit is done checking it.
    fn checked(engine: &Session, hash: InfoHash) -> Stats {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let all = engine.stats();
            if let Some(s) = all.iter().find(|s| s.info_hash == hash)
                && s.state != TorrentState::Checking
            {
                return s.clone();
            }
            assert!(Instant::now() < deadline, "{all:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    struct Restart {
        _temp: tempfile::TempDir,
        root: PathBuf,
        hash: InfoHash,
        file: PathBuf,
        record: PathBuf,
        len: u64,
    }

    impl Restart {
        fn start(&self) -> Session {
            Session::start(SessionConfig {
                stats_interval: Duration::from_millis(50),
                network: offline(),
                ..SessionConfig::new(self.root.clone())
            })
            .expect("start")
        }
    }

    /// A paused torrent with its whole file on disk, checked in full once,
    /// so its record is there.
    fn restart_setup() -> Restart {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().join("engine");
        let data = episode_bytes();
        let engine = Session::start(SessionConfig {
            stats_interval: Duration::from_millis(50),
            network: offline(),
            ..SessionConfig::new(root.clone())
        })
        .expect("start");
        let hash = engine
            .add(AddRequest {
                metainfo: pieced(&data),
                selected: vec![0],
                paused: true,
                peers: Vec::new(),
                seeding: None,
                root: RootKind::Manga,
            })
            .expect("add");
        checked(&engine, hash);
        let record = root.join(".state").join(format!("{hash}.verified"));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!record.exists(), "no piece held, nothing recorded");
        engine.shutdown();
        let file = root.join(hash.to_string()).join("Example Anime 02.mkv");
        std::fs::write(&file, &data).expect("write");
        let setup = Restart {
            _temp: temp,
            root,
            hash,
            file,
            record,
            len: data.len() as u64,
        };
        let engine = setup.start();
        assert_eq!(checked(&engine, hash).have_bytes, setup.len);
        assert_eq!(engine.shared.records.trusted.load(Ordering::SeqCst), 0);
        wait_file(&setup.record);
        engine.shutdown();
        setup
    }

    /// A restart hands the record to librqbit, which takes every piece
    /// without reading them all again. The record is gone as soon as the
    /// start has read it, and written again once the torrent is complete
    /// in the new run, with the files as librqbit left them.
    #[test]
    fn a_restart_takes_the_recorded_pieces() {
        let setup = restart_setup();
        let engine = setup.start();
        assert_eq!(checked(&engine, setup.hash).have_bytes, setup.len);
        assert_eq!(engine.shared.records.trusted.load(Ordering::SeqCst), 1);
        // Written while the engine runs, not at shutdown: a run that does
        // not end cleanly leaves it too.
        wait_file(&setup.record);
        engine.shutdown();
        let before = std::fs::read(&setup.record).expect("record");
        let engine = setup.start();
        // Deleted on start; written again, with new stamps, if the torrent
        // is complete already.
        assert_ne!(std::fs::read(&setup.record).ok(), Some(before));
        assert_eq!(checked(&engine, setup.hash).have_bytes, setup.len);
        assert_eq!(engine.shared.records.trusted.load(Ordering::SeqCst), 1);
        engine.shutdown();
    }

    /// A file written after the shutdown: the record is dropped, every
    /// piece checked, and the changed one is not held.
    #[cfg(unix)]
    #[test]
    fn a_file_changed_after_shutdown_is_checked_again() {
        use std::os::unix::fs::FileExt as _;
        let setup = restart_setup();
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&setup.file)
            .expect("open");
        f.write_all_at(b"x", 30 * 16 * 1024 + 5).expect("write");
        drop(f);
        let engine = setup.start();
        let stats = checked(&engine, setup.hash);
        assert_eq!(engine.shared.records.trusted.load(Ordering::SeqCst), 0);
        assert_eq!(stats.have_bytes, setup.len - 16 * 1024);
        engine.shutdown();
    }

    /// A torrent missing pieces is not recorded, paused or not: librqbit
    /// would write to its files again.
    #[test]
    fn an_incomplete_torrent_is_not_recorded() {
        let setup = restart_setup();
        let data = std::fs::read(&setup.file).expect("read");
        std::fs::write(&setup.file, &data[..data.len() / 2]).expect("cut");
        let engine = setup.start();
        let stats = checked(&engine, setup.hash);
        assert_eq!(stats.have_bytes, setup.len / 2);
        assert_eq!(stats.state, TorrentState::Paused);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!setup.record.exists());
        engine.shutdown();
    }

    /// A record cut short: not trusted, every piece checked.
    #[test]
    fn a_truncated_record_is_not_trusted() {
        let setup = restart_setup();
        let text = std::fs::read(&setup.record).expect("read");
        std::fs::write(&setup.record, &text[..text.len() / 2]).expect("cut");
        let engine = setup.start();
        assert_eq!(checked(&engine, setup.hash).have_bytes, setup.len);
        assert_eq!(engine.shared.records.trusted.load(Ordering::SeqCst), 0);
        // Deleted on start, perhaps written whole again since.
        assert_ne!(
            std::fs::read(&setup.record).ok(),
            Some(text[..text.len() / 2].to_vec())
        );
        engine.shutdown();
    }

    /// A record is for one start only: a torrent librqbit starts again in
    /// the same run (the session rebuilt for new network settings) is
    /// checked in full.
    #[test]
    fn a_record_serves_one_start_only() {
        let setup = restart_setup();
        let engine = setup.start();
        checked(&engine, setup.hash);
        let network = NetworkSettings {
            trackers: true,
            ..offline()
        };
        engine.set_network(network).expect("settings");
        assert_eq!(checked(&engine, setup.hash).have_bytes, setup.len);
        assert_eq!(engine.shared.records.trusted.load(Ordering::SeqCst), 1);
        engine.shutdown();
    }
}
