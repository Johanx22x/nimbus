// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The real [`Engine`], on librqbit 9.1.0 (spike S3, docs/spikes/s3.md).
//!
//! librqbit runs on a tokio runtime of its own, on two worker threads
//! named `teno-engine`, so it never shares a thread with the UI. Every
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
//!   ([the engine root](crate#the-engine-root));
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
    Source, Stats, TorrentState, added_bytes, check_selection, engine_message, has_peer_source,
    revalidate, selected_bytes,
};
use crate::metainfo::{Limits, Metainfo};
use crate::root::{Root, Saved};
use crate::seeding::{Clock, Meter, SeedEnd, SeedLimits, SystemClock, seeding_done};
use crate::subscribers::Subscribers;

/// How a [`Session`] starts.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// The engine root, `<downloads>/.engine` by ADR 0020. Created 0700
    /// when missing; refused when it is not ours or open to others.
    pub root: PathBuf,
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
    /// A config with the default settings and a one-second stats interval.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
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
    root: Root,
    clock: Arc<dyn Clock>,
    inner: tokio::sync::Mutex<Inner>,
    subscribers: Mutex<Subscribers>,
    /// Ticks of the tick loop left to panic in, for the test that it
    /// survives one.
    #[cfg(test)]
    panic_ticks: std::sync::atomic::AtomicU32,
}

struct Inner {
    session: Option<Arc<librqbit::Session>>,
    network: NetworkSettings,
    torrents: BTreeMap<InfoHash, Entry>,
    stopped: bool,
}

struct Entry {
    saved: Option<Saved>,
    handle: Option<Arc<ManagedTorrent>>,
    failure: Option<Failure>,
    meter: Meter,
    run: Run,
    /// Finished, but the save that says so failed: tried again on every
    /// tick and at shutdown, so the next start does not seed it again.
    finish_unsaved: bool,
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
        let root = Root::open(&config.root)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("teno-engine")
            .enable_all()
            .build()
            .map_err(|e| EngineError::Io("start the engine runtime", e.kind()))?;
        let handle = runtime.handle().clone();
        let shared = Arc::new(Shared {
            root,
            clock: config.clock,
            inner: tokio::sync::Mutex::new(Inner {
                session: None,
                network: config.network,
                torrents: BTreeMap::new(),
                stopped: false,
            }),
            subscribers: Mutex::new(Subscribers::default()),
            #[cfg(test)]
            panic_ticks: std::sync::atomic::AtomicU32::new(0),
        });
        let this = Self {
            runtime: Mutex::new(Some(runtime)),
            handle,
            shared,
        };
        let shared = this.shared.clone();
        this.block(async move {
            let mut inner = shared.inner.lock().await;
            let session = build_session(&shared.root, &inner.network).await?;
            inner.session = Some(session.clone());
            for loaded in shared.root.load()? {
                let entry = match loaded.saved {
                    None => Entry::failed(None, Failure::BadState),
                    Some(saved) if !loaded.folder_ok => {
                        Entry::failed(Some(saved), Failure::FolderMissing)
                    }
                    // Done seeding: never handed to librqbit again.
                    Some(saved) if saved.finished.is_some() => Entry::finished(saved),
                    Some(saved) => {
                        resume_saved(&shared.root, &session, &inner.network, saved).await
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

    /// The canonical engine root.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.shared.root.path()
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
    fn failed(saved: Option<Saved>, failure: Failure) -> Self {
        Self {
            saved,
            handle: None,
            failure: Some(failure),
            meter: Meter::default(),
            run: Run::default(),
            finish_unsaved: false,
        }
    }

    fn finished(saved: Saved) -> Self {
        Self {
            saved: Some(saved),
            handle: None,
            failure: None,
            meter: Meter::default(),
            run: Run::default(),
            finish_unsaved: false,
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
            shared
                .root
                .check_space(selected_bytes(&metainfo, &selected))?;
            shared.root.create_folder(hash)?;
            let saved = Saved::new(metainfo, selected, request.paused, request.seeding);
            let added = async {
                shared.root.save(&saved)?;
                add_to_session(
                    &shared.root,
                    &session,
                    &inner.network,
                    &saved,
                    request.peers,
                )
                .await
            }
            .await;
            match added {
                Ok(handle) => {
                    inner.torrents.insert(
                        hash,
                        Entry {
                            saved: Some(saved),
                            handle: Some(handle),
                            failure: None,
                            meter: Meter::default(),
                            run: Run::default(),
                            finish_unsaved: false,
                        },
                    );
                    Ok(hash)
                }
                Err(e) => {
                    let _ = shared.root.forget(hash);
                    let _ = shared.root.remove_folder(hash);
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
            let entry = inner
                .torrents
                .get_mut(&torrent)
                .ok_or(EngineError::NotFound)?;
            let saved = entry.saved.as_mut().ok_or(EngineError::NotFound)?;
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
            let selected = check_selection(&saved.metainfo, &files)?;
            shared
                .root
                .check_space(added_bytes(&saved.metainfo, &saved.selected, &selected))?;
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
            shared.root.save(saved)?;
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
            if entry.is_finished() {
                return Ok(());
            }
            if let Some(handle) = &entry.handle
                && matches!(
                    handle.stats().state,
                    TorrentStatsState::Live | TorrentStatsState::Initializing { .. }
                )
            {
                session.pause(handle).await.map_err(engine_error)?;
            }
            if let Some(saved) = entry.saved.as_mut() {
                saved.paused = true;
                shared.root.save(saved)?;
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
            let deferred = is_initializing(handle).then(|| handle.clone());
            if deferred.is_some() {
                // A pause during the check stops the check itself; only a
                // start runs it again. While a check still runs, librqbit
                // ignores the start, and the reconcile below applies it.
                let _ = session.unpause(handle).await;
            } else if is_stopped(handle) {
                session.unpause(handle).await.map_err(engine_error)?;
            }
            if let Some(saved) = entry.saved.as_mut() {
                saved.paused = false;
                shared.root.save(saved)?;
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
            let saved = entry.saved.as_mut().ok_or(EngineError::NotFound)?;
            if saved.finished.is_some() {
                return Err(EngineError::Finished);
            }
            saved.limits = limits;
            shared.root.save(saved)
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

    fn remove(&self, torrent: InfoHash, data: RemoveData) -> Result<(), EngineError> {
        self.with_session(move |shared| async move {
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                return Err(EngineError::Stopped);
            }
            // Saved state first, so a crash midway never brings the
            // torrent back; restored if librqbit refuses the delete.
            let mut removed = shared.root.forget(torrent)?;
            let session = inner.session.clone();
            if let Some(entry) = inner.torrents.get(&torrent) {
                if let (Some(handle), Some(session)) = (&entry.handle, &session) {
                    // The files are ours to delete, below, by folder.
                    if let Err(e) = session
                        .delete(TorrentIdOrHash::Id(handle.id()), false)
                        .await
                    {
                        if let Some(saved) = &entry.saved {
                            let _ = shared.root.save(saved);
                        }
                        return Err(engine_error(e));
                    }
                }
                inner.torrents.remove(&torrent);
                removed = true;
            }
            if data == RemoveData::Delete {
                removed |= shared.root.remove_folder(torrent)?;
            }
            if removed {
                Ok(())
            } else {
                Err(EngineError::NotFound)
            }
        })
    }

    fn stats(&self) -> Vec<Stats> {
        self.with_session(|shared| async move {
            let mut inner = shared.inner.lock().await;
            if inner.stopped {
                return Ok(Vec::new());
            }
            tick(&shared, &mut inner).await;
            Ok(snapshot(&inner))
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
                tick(&shared, &mut inner).await;
                snapshot(&inner)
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
            let session = match build_session(&shared.root, &inner.network).await {
                Ok(session) => session,
                Err(e) => {
                    // Back to the settings that worked.
                    inner.network = previous;
                    match build_session(&shared.root, &inner.network).await {
                        Ok(session) => {
                            restore_all(&shared.root, &session, &mut inner).await;
                            inner.session = Some(session);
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
            restore_all(&shared.root, &session, &mut inner).await;
            inner.session = Some(session);
            Ok(())
        })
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
        let shared = self.shared.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        runtime.spawn(async move {
            let mut inner = shared.inner.lock().await;
            if !inner.stopped {
                // The counts as they are now, for the next start.
                tick(&shared, &mut inner).await;
                // Finished ones too: a finish whose save failed gets one
                // more try.
                for saved in inner.torrents.values().filter_map(|e| e.saved.as_ref()) {
                    let _ = shared.root.save(saved);
                }
            }
            inner.stopped = true;
            if let Some(session) = inner.session.take() {
                session.stop().await;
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

impl Inner {
    fn live_session(&self) -> Result<Arc<librqbit::Session>, EngineError> {
        if self.stopped {
            return Err(EngineError::Stopped);
        }
        self.session.clone().ok_or(EngineError::Stopped)
    }
}

/// Re-adds every torrent after the session was rebuilt.
async fn restore_all(root: &Root, session: &Arc<librqbit::Session>, inner: &mut Inner) {
    let network = inner.network.clone();
    for (hash, entry) in &mut inner.torrents {
        entry.handle = None;
        let Some(saved) = entry.saved.clone() else {
            continue;
        };
        if saved.finished.is_some() {
            continue;
        }
        *entry = if root.verify_folder(*hash).is_ok() {
            resume_saved(root, session, &network, saved).await
        } else {
            Entry::failed(Some(saved), Failure::FolderMissing)
        };
    }
}

/// Paused in fact. librqbit's own paused flag follows the last start or
/// pause asked for, which a start during the file check sets without
/// effect, so the state is what counts.
fn is_stopped(handle: &ManagedTorrent) -> bool {
    matches!(handle.stats().state, TorrentStatsState::Paused)
}

/// How long a deferred start or selection waits for the file check.
const RECONCILE_WAIT: Duration = Duration::from_hours(1);

fn is_initializing(handle: &ManagedTorrent) -> bool {
    matches!(handle.stats().state, TorrentStatsState::Initializing { .. })
}

/// librqbit ignores a start or a new selection while it checks the files
/// on disk: once the check is over, bring the torrent in line with what
/// was saved meanwhile.
async fn reconcile_after_check(shared: Arc<Shared>, hash: InfoHash, handle: Arc<ManagedTorrent>) {
    // A check paused again never ends: give up rather than wait forever;
    // the next resume starts a new reconcile.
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
    if !saved.paused && is_stopped(&handle) {
        let _ = session.unpause(&handle).await;
    }
}

async fn resume_saved(
    root: &Root,
    session: &Arc<librqbit::Session>,
    network: &NetworkSettings,
    saved: Saved,
) -> Entry {
    match add_to_session(root, session, network, &saved, Vec::new()).await {
        Ok(handle) => Entry {
            saved: Some(saved),
            handle: Some(handle),
            failure: None,
            meter: Meter::default(),
            run: Run::default(),
            finish_unsaved: false,
        },
        Err(e) => {
            let failure = match e {
                EngineError::Engine(msg) => Failure::Engine(msg),
                other => Failure::Engine(other.to_string()),
            };
            Entry::failed(Some(saved), failure)
        }
    }
}

async fn build_session(
    root: &Root,
    network: &NetworkSettings,
) -> Result<Arc<librqbit::Session>, EngineError> {
    // librqbit reads its blocklist from a URL once, while the session
    // starts; the file is ours, in the state folder, and goes with it.
    let blocklist = if network.allow_lan {
        None
    } else {
        Some(root.write_blocklist(&crate::lan::blocklist())?)
    };
    let built = build_session_with(root.path(), network, blocklist.as_deref()).await;
    if blocklist.is_some() {
        root.remove_blocklist();
    }
    built
}

async fn build_session_with(
    root: &Path,
    network: &NetworkSettings,
    blocklist: Option<&Path>,
) -> Result<Arc<librqbit::Session>, EngineError> {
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
            listen,
            disable_local_service_discovery: true,
            ipv4_only,
            blocklist_url: blocklist.map(crate::lan::file_url),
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

fn snapshot(inner: &Inner) -> Vec<Stats> {
    inner
        .torrents
        .iter()
        .map(|(hash, entry)| entry_stats(*hash, entry, inner.network.seeding))
        .collect()
}

fn entry_stats(info_hash: InfoHash, entry: &Entry, default: SeedLimits) -> Stats {
    let saved = entry.saved.as_ref();
    let selected = saved.map_or(0, |s| selected_bytes(&s.metainfo, &s.selected));
    let mut stats = Stats {
        info_hash,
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
    let raw: TorrentStats = handle.stats();
    (stats.state, stats.have_bytes) = read_live(&raw, saved);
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
/// seeding.
async fn tick(shared: &Shared, inner: &mut Inner) {
    let now = shared.clock.now();
    let default = inner.network.seeding;
    let mut done = Vec::new();
    for (hash, entry) in &mut inner.torrents {
        if entry.finish_unsaved {
            if let Some(saved) = &entry.saved {
                entry.finish_unsaved = shared.root.save(saved).is_err();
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
            let _ = shared.root.save(saved);
        }
    }
    let Some(session) = inner.session.clone() else {
        return;
    };
    for (hash, end) in done {
        if let Some(entry) = inner.torrents.get_mut(&hash) {
            let _ = finish(shared, &session, entry, end).await;
        }
    }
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
    let saved_ok = shared.root.save(saved);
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
            tick(&shared, &mut inner).await;
            // Published under the engine's lock, as `subscribe` publishes
            // its first snapshot: readers get snapshots in the order they
            // were taken, never an older one last.
            let mut subscribers = shared
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !subscribers.is_empty() {
                subscribers.publish(&snapshot(&inner));
            }
        }
    }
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
            .block_on(build_session(&root, &offline()))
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
}
