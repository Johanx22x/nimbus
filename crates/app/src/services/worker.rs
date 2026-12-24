// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The background threads: the sync worker, which owns the [`Engine`],
//! and the scanner. Both take commands on a channel and send [`Event`]s
//! back; the UI reads those on GPUI's executor.
//!
//! The sync worker runs a pass on start, on demand, after a scan, and
//! [`DEBOUNCE`] after the last progress change, so reading a run of pages
//! sends one update. After a failure that may pass it tries again later,
//! as the engine says.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

use async_channel::Sender;
use domain::{
    library::{HashScheme, MediaKind, ScannedLibrary},
    time::Timestamp,
    tracker::TrackerKey,
};
use storage::Store;
use tracker::{AccessToken, PlannedMutation, UserId};

use super::{
    activity::{Download, Pass, Reach},
    model::{self, LocalSnapshot, RemoteSnapshot},
    scan,
    sync::{Ended, Engine, ListEdit, ListError, SyncStatus},
};

/// Quiet time after a progress change before a pass runs.
pub const DEBOUNCE: Duration = Duration::from_secs(5);

/// What the UI asks the sync worker.
pub enum Command {
    /// Run a pass now.
    SyncNow,
    /// The library changed on disk: link and sync it.
    ScanFinished,
    /// Progress was written; `queued` if a tracker update was queued.
    ProgressSaved {
        /// Whether a tracker update was queued.
        queued: bool,
    },
    /// Show what a list edit would send.
    PlanList(
        ListEdit,
        UserId,
        Sender<Result<Vec<PlannedMutation>, ListError>>,
    ),
    /// Make a list edit, if it still comes to the reviewed mutations.
    ApplyList(
        ListEdit,
        UserId,
        Vec<PlannedMutation>,
        Sender<Result<(), ListError>>,
    ),
    /// Keep a new token, already checked to be this account's; replies
    /// with where it went.
    SignIn(
        AccessToken,
        tracker::Viewer,
        super::session::SigningIn,
        Sender<Result<super::sync::SignedIn, super::sync::SignInRefused>>,
    ),
    /// Remove the token and end the session.
    SignOut(Sender<super::sync::SignOut>),
    /// Settle a sync conflict as the user chose (ADR 0016), if it is
    /// still as the user saw it.
    ResolveConflict(Box<domain::conflict::SyncConflict>, domain::conflict::Keep),
    /// Queue an entry edit, a removal, an undo or a favourite; the
    /// answer comes as [`Event::Entries`], and [`Event::EditRefused`]
    /// when it did not stay.
    Entry(Box<super::entry::EntryCommand>),
    /// Settle an entry question as the user chose, if it is still as the
    /// user saw it.
    ResolveEntryConflict(Box<domain::entry::EntryConflict>, domain::conflict::Keep),
    /// Queue adding a work to the lists, show it there and send it.
    AddToList(
        super::sync::ListAdd,
        Sender<Result<(), super::sync::AddError>>,
    ),
}

/// What the workers tell the UI.
#[derive(Debug, Clone)]
pub enum Event {
    /// The local library changed.
    Local(Arc<LocalSnapshot>),
    /// The lists were read or changed.
    Remote(Arc<RemoteSnapshot>),
    /// The sync state changed.
    Status(SyncStatus),
    /// A scan started (`true`) or ended.
    Scanning(bool),
    /// A catalogue read finished.
    Upstream,
    /// A scan finished; this many entries in the folders were skipped.
    Skipped(usize),
    /// A session ended. An [`Event::Remote`] with empty lists comes
    /// before it.
    Ended(Ended),
    /// A sync pass started or ended.
    Pass(Pass),
    /// The shared connection state changed; read it from
    /// [`super::Services::network`].
    Network,
    /// The downloads on their way, as the download service reports them
    /// ([`super::downloads`]).
    Downloads(Vec<Download>),
    /// The tracker refused an add: the work is off the lists again. An
    /// [`Event::Remote`] without it comes before.
    AddRefused(super::sync::AddRefused),
    /// The entry edits held for the account signed in, after a request
    /// or a pass.
    Entries(Arc<super::entry::EntryEdits>),
    /// An entry edit did not stay. An [`Event::Entries`] without it
    /// follows.
    EditRefused(super::entry::EditRefusal),
    /// The player was looked for: ready to play, or why not.
    Player(super::PlayerState),
    /// The file that look took, found or refused; sent just before its
    /// [`Event::Player`].
    MpvCandidate(Option<std::path::PathBuf>),
    /// What plays, after each change of the player's state.
    NowPlaying(Arc<super::playback::NowPlaying>),
    /// An episode could not be played.
    PlayFailed(Arc<super::playback::PlaybackError>),
    /// Keep could not move the episode playing to the library.
    KeepFailed(Arc<super::downloads::DownloadError>),
    /// Play found no mpv to start.
    MpvNeeded,
}

/// When the next pass is due, if one is.
#[derive(Debug, Default, Clone, Copy)]
pub struct Schedule {
    due: Option<Instant>,
}

impl Schedule {
    /// A pass at once.
    pub fn now(&mut self, now: Instant) {
        self.due = Some(now);
    }

    /// A pass after `delay` of quiet: a later call moves it back.
    pub fn debounce(&mut self, now: Instant, delay: Duration) {
        self.due = Some(now + delay);
    }

    /// A pass after `delay`, unless one is due sooner.
    pub fn retry(&mut self, now: Instant, delay: Duration) {
        let at = now + delay;
        self.due = Some(self.due.map_or(at, |d| d.min(at)));
    }

    /// How long to wait for a command before the pass is due; `None` to
    /// wait for ever.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.due.map(|d| d.saturating_duration_since(now))
    }

    /// Takes the pass if it is due.
    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|d| d <= now) {
            self.due = None;
            true
        } else {
            false
        }
    }
}

/// Starts the sync worker. It runs a first pass at once and stops when
/// every sender of `commands` is gone.
///
/// # Errors
///
/// The thread could not be started.
pub fn spawn_sync(
    mut engine: Engine,
    commands: mpsc::Receiver<Command>,
    events: Sender<Event>,
    debounce: Duration,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("sync-worker".into())
        .spawn(move || {
            warm_start(&mut engine, &events);
            let mut schedule = Schedule::default();
            schedule.now(Instant::now());
            loop {
                let now = Instant::now();
                if schedule.take_due(now) {
                    run_pass(&mut engine, &events, &mut schedule);
                    continue;
                }
                let command = match schedule.wait(now) {
                    Some(d) => match commands.recv_timeout(d) {
                        Ok(c) => c,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    },
                    None => match commands.recv() {
                        Ok(c) => c,
                        Err(_) => return,
                    },
                };
                handle(&mut engine, command, &events, &mut schedule, debounce);
            }
        })
}

fn handle(
    engine: &mut Engine,
    command: Command,
    events: &Sender<Event>,
    schedule: &mut Schedule,
    debounce: Duration,
) {
    let now = Instant::now();
    match command {
        Command::SyncNow => {
            engine.reset_session();
            schedule.now(now);
        }
        Command::ScanFinished => schedule.now(now),
        Command::ProgressSaved { queued } => {
            send_local(engine, events);
            if queued {
                schedule.debounce(now, debounce);
            }
        }
        Command::PlanList(edit, owner, reply) => {
            let _ = reply.send_blocking(engine.plan_list(&edit, owner, SystemTime::now()));
        }
        Command::ApplyList(edit, owner, reviewed, reply) => {
            let now = SystemTime::now();
            let result = engine
                .apply_list(&edit, owner, &reviewed, now)
                .map(|remote| {
                    let _ = events.send_blocking(Event::Remote(remote));
                });
            let _ = reply.send_blocking(result);
        }
        Command::SignIn(token, viewer, signing_in, reply) => {
            let signed_in = engine.sign_in(&token, &viewer, SystemTime::now());
            // Whose the reading is is known now: finish the sign-in before
            // anyone hears of it.
            drop(signing_in);
            // The old session's state goes first, so nothing reads it as
            // the new one's.
            send_ended(engine, events);
            let _ = events.send_blocking(Event::Status(engine.current_status()));
            let _ = reply.send_blocking(signed_in);
        }
        Command::ResolveConflict(shown, keep) => {
            match engine.resolve_shown_conflict(*shown, keep, SystemTime::now()) {
                // This device's values go out with the next pass.
                Ok(true) => schedule.now(now),
                Ok(false) => {}
                Err(e) => tracing::warn!("cannot settle the conflict: {e}"),
            }
            let _ = events.send_blocking(Event::Status(engine.current_status()));
        }
        Command::SignOut(reply) => {
            let removed = engine.sign_out();
            send_ended(engine, events);
            let _ = events.send_blocking(Event::Status(engine.current_status()));
            let _ = reply.send_blocking(removed);
        }
        Command::Entry(command) => {
            let request = command.request.clone();
            if let Err(refusal) = engine.queue_entry(&command, SystemTime::now()) {
                let _ = events.send_blocking(Event::EditRefused(refusal));
            }
            let _ = events.send_blocking(Event::Entries(engine.entry_edits(command.seq)));
            let _ = events.send_blocking(Event::Status(engine.current_status()));
            match request {
                // Steppers and typing come in bursts: one write for them.
                super::entry::EntryRequest::Edit { .. } => schedule.debounce(now, ENTRY_QUIET),
                // Sent once the undo window is over.
                super::entry::EntryRequest::Delete { .. } => {
                    schedule.retry(now, super::entry::UNDO_WINDOW + ENTRY_QUIET);
                }
                super::entry::EntryRequest::UndoDelete => {}
                super::entry::EntryRequest::Favourite(_) => schedule.retry(now, ENTRY_QUIET),
            }
        }
        Command::ResolveEntryConflict(shown, keep) => {
            match engine.resolve_entry_conflict(&shown, keep, SystemTime::now()) {
                Ok(true) => schedule.now(now),
                Ok(false) => {}
                Err(e) => tracing::warn!("cannot settle the entry question: {e}"),
            }
            let _ = events.send_blocking(Event::Entries(engine.entry_edits(0)));
            let _ = events.send_blocking(Event::Status(engine.current_status()));
        }
        Command::AddToList(add, reply) => {
            let result = engine.queue_add(&add, SystemTime::now()).map(|remote| {
                // Shown first, then counted, then sent with the next pass:
                // at once, and retried as every change is.
                let _ = events.send_blocking(Event::Remote(remote));
                let _ = events.send_blocking(Event::Status(engine.current_status()));
                schedule.now(now);
            });
            let _ = reply.send_blocking(result);
        }
    }
    // A list edit can find the token refused.
    send_ended(engine, events);
}

/// Shows the lists the last pass kept, and what waits for the user,
/// before the first pass: the screens need not wait for the tracker.
fn warm_start(engine: &mut Engine, events: &Sender<Event>) {
    if let Some(lists) = engine.warm_start() {
        let _ = events.send_blocking(Event::Remote(lists));
    }
    let _ = events.send_blocking(Event::Status(engine.current_status()));
}

/// Tells the screens a session ended, if one did: its lists go first,
/// and the library again, since its links may be gone.
fn send_ended(engine: &mut Engine, events: &Sender<Event>) {
    let Some(ended) = engine.take_ended() else {
        return;
    };
    let _ = events.send_blocking(Event::Remote(Arc::new(RemoteSnapshot::default())));
    if ended.account_gone {
        send_local(engine, events);
    }
    let _ = events.send_blocking(Event::Ended(ended));
}

fn send_local(engine: &Engine, events: &Sender<Event>) {
    match model::load_local(engine.store(), Some(engine.key())) {
        Ok(local) => {
            let _ = events.send_blocking(Event::Local(Arc::new(local)));
        }
        Err(e) => tracing::warn!("cannot read the library: {e}"),
    }
}

/// Tells the UI a pass ended even if it panicked, so the indicator never
/// shows a pass running for ever after the worker died.
struct PassGuard<'a> {
    events: &'a Sender<Event>,
    armed: bool,
}

impl<'a> PassGuard<'a> {
    fn start(events: &'a Sender<Event>) -> Self {
        let _ = events.send_blocking(Event::Pass(Pass::Started));
        Self {
            events,
            armed: true,
        }
    }

    fn end(mut self, pass: Pass) {
        self.armed = false;
        let _ = self.events.send_blocking(Event::Pass(pass));
    }
}

impl Drop for PassGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.events.send_blocking(Event::Pass(Pass::Ended {
                at: SystemTime::now(),
                ok: false,
                reach: Reach::NotTried,
                retry_in: None,
            }));
        }
    }
}

fn run_pass(engine: &mut Engine, events: &Sender<Event>, schedule: &mut Schedule) {
    let guard = PassGuard::start(events);
    let report = engine.cycle(SystemTime::now());
    // Ended well: the lists were read and nothing stopped the pass.
    let ok = report.remote.is_some() && report.status.last_error.is_none();
    // Before the new lists: an account that took over must not see the
    // last one's lists, even for a moment, nor have them cleared later.
    send_ended(engine, events);
    if let Some(remote) = report.remote {
        let _ = events.send_blocking(Event::Remote(remote));
    }
    if report.links_changed {
        send_local(engine, events);
    }
    for refused in report.refused_adds {
        let _ = events.send_blocking(Event::AddRefused(refused));
    }
    for refused in report.refused_edits {
        let _ = events.send_blocking(Event::EditRefused(refused));
    }
    let _ = events.send_blocking(Event::Entries(engine.entry_edits(0)));
    if let Some(e) = &report.status.last_error {
        tracing::info!("sync pass stopped: {e}");
    }
    let _ = events.send_blocking(Event::Status(report.status));
    guard.end(Pass::Ended {
        at: SystemTime::now(),
        ok,
        reach: report.reach,
        retry_in: report.retry_in,
    });
    if let Some(delay) = next_pass(report.retry_in, report.entries_due_in) {
        schedule.retry(Instant::now(), delay);
    }
}

/// When the next pass is due after one: the pass's own retry, or the end
/// of an undo window, but never sooner than the retry (a rate limit's
/// backoff, say).
fn next_pass(retry_in: Option<Duration>, entries_due_in: Option<Duration>) -> Option<Duration> {
    match (retry_in, entries_due_in) {
        (Some(r), Some(d)) => Some(r.max(d)),
        (r, d) => r.or(d),
    }
}

/// Quiet time after an entry edit before it is sent: ten clicks on a
/// stepper are one write.
pub const ENTRY_QUIET: Duration = Duration::from_millis(1_500);

/// Held while one library folder is read and merged, so the scan thread
/// and placement (`super::placement`), which scans the downloads folder
/// once it put files there, never merge one folder's listing over a newer
/// one.
static SCAN_LOCK: Mutex<()> = Mutex::new(());

fn scan_lock() -> MutexGuard<'static, ()> {
    SCAN_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Scans the one library folder `root` and merges it, on the calling
/// thread, as the scan thread does for each folder; the caller tells the
/// UI and sync. Unchanged files are not read again.
///
/// # Errors
///
/// The folder cannot be read, or the merge failed; the text is for the
/// log.
pub(crate) fn scan_folder(store: &Store, root: &Path) -> Result<storage::ScanReport, String> {
    let _one = scan_lock();
    let stored = stored_as(store, root);
    let known = known_files(store, &stored);
    let (mut library, _) = scan::scan_counted(root, &known).map_err(|e| e.to_string())?;
    library.folder = stored;
    store
        .upsert_library(library, Timestamp::from_system_time(SystemTime::now()))
        .map_err(|e| e.to_string())
}

/// The path the library folder `folder` is stored under ([`stored_as`]).
pub(crate) fn stored_folder(store: &Store, folder: &Path) -> PathBuf {
    stored_as(store, folder)
}

/// Stored digests of the files in `root`, so a scan does not read them
/// again.
fn known_files(store: &Store, root: &std::path::Path) -> scan::KnownFiles {
    let mut known = scan::KnownFiles::new();
    let Ok(folders) = store.folders() else {
        return known;
    };
    let Some(folder) = folders.iter().find(|f| f.path == root) else {
        return known;
    };
    for work in store.works(Some(folder.id)).unwrap_or_default() {
        for c in store.chapters(work.id).unwrap_or_default() {
            // Only episodes may hold another scheme than the whole-file
            // hash, so only theirs are read; one that cannot be read is
            // hashed again.
            let scheme = if work.kind == MediaKind::Anime {
                match store.chapter_extras(c.id) {
                    Ok(Some(extras)) => extras.hash_scheme,
                    _ => continue,
                }
            } else {
                HashScheme::Whole
            };
            known.insert(
                c.file.path.clone(),
                scan::Known {
                    size: c.file.size,
                    modified: c.file.modified,
                    hash: c.file.hash,
                    scheme,
                },
            );
        }
    }
    known
}

/// The scan queue: what the one scan thread does next. A newer request
/// replaces a queued one, so a burst of folder edits scans once, with
/// the last list. Removals carry over, unless the folder was listed
/// again since.
#[derive(Debug, Default)]
pub(crate) struct ScanQueue {
    queued: Option<Scan>,
    /// The folder list of the newest request: a running scan stores a
    /// folder only while it is still on it.
    listed: Vec<PathBuf>,
    running: bool,
    closed: bool,
}

impl ScanQueue {
    /// Queues `scan`, replacing whatever was waiting.
    pub(crate) fn push(&mut self, scan: Scan) {
        let mut retire = self.queued.take().map_or_default(|q| q.retire);
        for path in scan.retire {
            if !retire.contains(&path) {
                retire.push(path);
            }
        }
        retire.retain(|p| !scan.folders.contains(p));
        self.listed.clone_from(&scan.folders);
        self.queued = Some(Scan {
            retire,
            folders: scan.folders,
        });
    }

    /// Whether `folder` is on the newest list.
    pub(crate) fn listed(&self, folder: &Path) -> bool {
        self.listed.iter().any(|p| p == folder)
    }

    /// Whether nothing runs or waits.
    pub(crate) fn idle(&self) -> bool {
        !self.running && self.queued.is_none()
    }
}

type Shared = Arc<(Mutex<ScanQueue>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, ScanQueue> {
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The scan thread: one for the app's life, so scans never overlap and a
/// removal always runs after the scan that was running when it came.
pub struct Scanner {
    shared: Shared,
}

impl Scanner {
    /// Starts the thread.
    ///
    /// # Errors
    ///
    /// The thread could not be started.
    pub fn spawn(
        store: Store,
        tracker: Option<TrackerKey>,
        events: Sender<Event>,
        sync: Option<mpsc::Sender<Command>>,
    ) -> std::io::Result<Self> {
        let shared: Shared = Arc::default();
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("library-scan".into())
            .spawn(move || {
                loop {
                    let scan = {
                        let mut q = lock(&worker);
                        while q.queued.is_none() && !q.closed {
                            q = worker.1.wait(q).unwrap_or_else(PoisonError::into_inner);
                        }
                        if q.closed {
                            return;
                        }
                        q.running = true;
                        q.queued.take().unwrap_or_default()
                    };
                    let hooks = ScanHooks {
                        listed: &|p| lock(&worker).listed(p),
                        last: &|| lock(&worker).queued.is_none(),
                    };
                    // A scan that panics must not stop the ones after it.
                    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_scan_with(
                            &store,
                            tracker.as_ref(),
                            &scan,
                            &events,
                            sync.as_ref(),
                            &hooks,
                        );
                    }));
                    if ran.is_err() {
                        tracing::error!("a library scan failed");
                    }
                    lock(&worker).running = false;
                }
            })?;
        Ok(Self { shared })
    }

    /// Queues `scan` behind the one running, replacing any waiting one.
    pub fn push(&self, scan: Scan) {
        lock(&self.shared).push(scan);
        self.shared.1.notify_one();
    }

    /// Whether nothing runs or waits, for tests.
    #[must_use]
    pub fn idle(&self) -> bool {
        lock(&self.shared).idle()
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        lock(&self.shared).closed = true;
        self.shared.1.notify_one();
    }
}

/// What a running scan asks the queue.
pub(crate) struct ScanHooks<'a> {
    /// Whether a folder is still on the newest list.
    pub listed: &'a dyn Fn(&Path) -> bool,
    /// Whether this is the last scan for now, so the scanning state ends.
    pub last: &'a dyn Fn() -> bool,
}

/// What a scan does.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    /// Folders no longer in the library: their works are marked missing,
    /// as a rescan marks vanished files. Their progress, tracker links and
    /// unsent changes are kept, so adding the folder back restores them.
    pub retire: Vec<PathBuf>,
    /// Folders to scan.
    pub folders: Vec<PathBuf>,
}

/// The path `folder` is stored under: an older settings file may have
/// listed it through a link, and the stored records must be found again
/// when it is added back by its resolved path.
fn stored_as(store: &Store, folder: &Path) -> PathBuf {
    let Ok(stored) = store.folders() else {
        return folder.to_owned();
    };
    if stored.iter().any(|f| f.path == folder) {
        return folder.to_owned();
    }
    let Ok(resolved) = folder.canonicalize() else {
        return folder.to_owned();
    };
    stored
        .into_iter()
        .find(|f| f.path.canonicalize().is_ok_and(|p| p == resolved))
        .map_or_else(|| folder.to_owned(), |f| f.path)
}

/// Marks every work of the stored folder at `path` missing, keeping what
/// is stored for them. Nothing happens if the folder is not stored.
fn retire_folder(store: &Store, path: &std::path::Path) {
    let path = stored_as(store, path);
    let path = path.as_path();
    let Ok(folders) = store.folders() else {
        return;
    };
    if !folders.iter().any(|f| f.path == path) {
        return;
    }
    let empty = ScannedLibrary {
        folder: path.to_owned(),
        works: Vec::new(),
    };
    match store.upsert_library(empty, Timestamp::from_system_time(SystemTime::now())) {
        Ok(report) => tracing::info!(?report, "{} left the library", path.display()),
        Err(e) => tracing::warn!("cannot retire {}: {e}", path.display()),
    }
}

/// One library scan on the calling thread, with nothing else queued.
pub(crate) fn run_scan(
    store: &Store,
    tracker: Option<&TrackerKey>,
    scan: &Scan,
    events: &Sender<Event>,
    sync: Option<&mpsc::Sender<Command>>,
) {
    let hooks = ScanHooks {
        listed: &|p| scan.folders.iter().any(|f| f == p),
        last: &|| true,
    };
    run_scan_with(store, tracker, scan, events, sync, &hooks);
}

/// One library scan on the calling thread: what the scan thread runs.
pub(crate) fn run_scan_with(
    store: &Store,
    tracker: Option<&TrackerKey>,
    scan: &Scan,
    events: &Sender<Event>,
    sync: Option<&mpsc::Sender<Command>>,
    hooks: &ScanHooks<'_>,
) {
    let _ = events.send_blocking(Event::Scanning(true));
    // Sends `Scanning(false)` when the last queued scan ends, and however
    // a scan ends in a panic.
    let _done = ScanEnd(events, hooks.last);
    #[cfg(test)]
    assert!(
        !tests::PANIC_IN_SCAN.with(std::cell::Cell::get),
        "a scan that breaks"
    );
    for path in scan.retire.iter().filter(|p| !(hooks.listed)(p)) {
        retire_folder(store, path);
    }
    let folders = &scan.folders;
    // What is stored already shows while the scan runs.
    if let Ok(local) = model::load_local(store, tracker) {
        let _ = events.send_blocking(Event::Local(Arc::new(local)));
    }
    let mut skipped = 0;
    for root in folders.iter().filter(|p| p.is_absolute()) {
        let _one = scan_lock();
        let stored = stored_as(store, root);
        let known = known_files(store, &stored);
        let scanned = scan::scan_counted(root, &known).map(|(mut lib, n)| {
            lib.folder = stored;
            (lib, n)
        });
        // Removed while it was being read: storing it would bring it back.
        if !(hooks.listed)(root) {
            tracing::info!("{} was removed during its scan", root.display());
            continue;
        }
        let merged = scanned.map(|(lib, n)| {
            skipped += n;
            store.upsert_library(lib, Timestamp::from_system_time(SystemTime::now()))
        });
        match merged {
            Ok(Ok(report)) => tracing::info!(?report, "scanned {}", root.display()),
            Ok(Err(e)) => tracing::warn!("cannot store the scan of {}: {e}", root.display()),
            Err(e) => tracing::warn!("cannot scan {}: {e}", root.display()),
        }
    }
    if let Ok(local) = model::load_local(store, tracker) {
        let _ = events.send_blocking(Event::Local(Arc::new(local)));
    }
    let _ = events.send_blocking(Event::Skipped(skipped));
    if let Some(sync) = sync {
        let _ = sync.send(Command::ScanFinished);
    }
}

/// Ends the "scanning" state when dropped, unless another scan is
/// queued; a panic always ends it.
struct ScanEnd<'a>(&'a Sender<Event>, &'a dyn Fn() -> bool);

impl Drop for ScanEnd<'_> {
    fn drop(&mut self) {
        if thread::panicking() || (self.1)() {
            let _ = self.0.send_blocking(Event::Scanning(false));
        }
    }
}

/// The sync worker without its thread, for screen tests: GPUI's test
/// scheduler refuses wake-ups from other threads, so the test drives the
/// same handlers on its own thread.
#[cfg(test)]
pub(crate) struct Inline {
    engine: Engine,
    commands: mpsc::Receiver<Command>,
    events: Sender<Event>,
    schedule: Schedule,
}

#[cfg(test)]
impl Inline {
    pub(crate) fn new(
        mut engine: Engine,
        commands: mpsc::Receiver<Command>,
        events: Sender<Event>,
    ) -> Self {
        warm_start(&mut engine, &events);
        Self {
            engine,
            commands,
            events,
            schedule: Schedule::default(),
        }
    }

    /// Runs one sync pass.
    pub(crate) fn pass(&mut self) {
        run_pass(&mut self.engine, &self.events, &mut self.schedule);
    }

    /// Handles every command waiting; returns how many there were.
    pub(crate) fn pump(&mut self) -> usize {
        let mut n = 0;
        while let Ok(command) = self.commands.try_recv() {
            handle(
                &mut self.engine,
                command,
                &self.events,
                &mut self.schedule,
                Duration::ZERO,
            );
            n += 1;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::progress::ChapterProgress;

    #[test]
    fn stored_episodes_are_known_under_their_own_scheme() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir_all(root.join("Kite")).unwrap();
        std::fs::create_dir_all(root.join("Lantern")).unwrap();
        let mut episode = super::scan::video::tests::mkv();
        episode.extend([1, 2, 3]);
        std::fs::write(root.join("Kite/Kite - 01.mkv"), episode).unwrap();
        std::fs::write(root.join("Lantern/Lantern v01.cbz"), b"manga").unwrap();
        let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
        let report = scan_folder(&store, &root).unwrap();
        assert!(!report.is_unchanged());
        let known = known_files(&store, &root);
        assert_eq!(known.len(), 2);
        assert_eq!(
            known[Path::new("Kite/Kite - 01.mkv")].scheme,
            HashScheme::Partial
        );
        assert_eq!(
            known[Path::new("Lantern/Lantern v01.cbz")].scheme,
            HashScheme::Whole
        );
        // A second scan reads nothing new and changes nothing.
        assert!(scan_folder(&store, &root).unwrap().is_unchanged());
    }

    #[test]
    fn an_undo_window_never_brings_a_pass_before_the_backoff() {
        let s = Duration::from_secs;
        // A rate limit asks for a minute: a removal due in 3 s waits.
        assert_eq!(next_pass(Some(s(60)), Some(s(3))), Some(s(60)));
        assert_eq!(next_pass(None, Some(s(3))), Some(s(3)));
        assert_eq!(next_pass(Some(s(60)), None), Some(s(60)));
        assert_eq!(next_pass(None, None), None);
    }

    fn passes(rx: &async_channel::Receiver<Event>) -> Vec<Pass> {
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            if let Event::Pass(p) = e {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn a_pass_is_told_as_it_starts_and_ends_and_says_how_it_went() {
        use crate::services::sync::tests as fixtures;
        let f = fixtures::fixture();
        let mut engine = fixtures::engine(&f, true);
        let (tx, rx) = async_channel::unbounded();
        let mut schedule = Schedule::default();
        run_pass(&mut engine, &tx, &mut schedule);
        let first = rx.try_recv().expect("events");
        assert!(
            matches!(first, Event::Pass(Pass::Started)),
            "the start comes first: {first:?}"
        );
        let ends = passes(&rx);
        assert!(matches!(
            ends.as_slice(),
            [Pass::Ended {
                ok: true,
                reach: Reach::Answered,
                retry_in: None,
                ..
            }]
        ));

        f.fake.set_offline(true);
        run_pass(&mut engine, &tx, &mut schedule);
        let all = passes(&rx);
        assert!(matches!(
            all.as_slice(),
            [
                Pass::Started,
                Pass::Ended {
                    ok: false,
                    reach: Reach::Unreachable,
                    retry_in: Some(_),
                    ..
                }
            ]
        ));
    }

    #[test]
    fn a_pass_that_panics_still_ends() {
        let (tx, rx) = async_channel::unbounded();
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = PassGuard::start(&tx);
            panic!("the engine broke");
        }));
        assert!(died.is_err());
        assert!(matches!(
            passes(&rx).as_slice(),
            [Pass::Started, Pass::Ended { ok: false, .. }]
        ));
    }

    #[test]
    fn a_progress_change_waits_for_quiet_and_a_retry_never_delays_a_pass() {
        let t0 = Instant::now();
        let mut s = Schedule::default();
        assert_eq!(s.wait(t0), None);
        s.debounce(t0, Duration::from_secs(5));
        // Another change two seconds later moves the pass back.
        s.debounce(t0 + Duration::from_secs(2), Duration::from_secs(5));
        assert!(!s.take_due(t0 + Duration::from_secs(6)));
        assert_eq!(
            s.wait(t0 + Duration::from_secs(6)),
            Some(Duration::from_secs(1))
        );
        // A later retry does not push it further out.
        s.retry(t0 + Duration::from_secs(6), Duration::from_mins(1));
        assert!(s.take_due(t0 + Duration::from_secs(7)));
        assert!(!s.take_due(t0 + Duration::from_secs(8)));
        s.retry(t0, Duration::from_secs(30));
        assert!(s.take_due(t0 + Duration::from_secs(30)));
    }

    #[test]
    fn an_account_switch_clears_the_old_lists_before_the_new_ones_show() {
        use crate::services::sync::tests as fixtures;
        let f = fixtures::fixture();
        let mut engine = fixtures::engine(&f, true);
        let (tx, rx) = async_channel::unbounded();
        let mut schedule = Schedule::default();
        run_pass(&mut engine, &tx, &mut schedule);
        while rx.try_recv().is_ok() {}

        f.fake.switch_account(tracker::Viewer {
            id: tracker::UserId(8),
            name: "second-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        });
        fixtures::sign_in(&f, &mut engine);
        run_pass(&mut engine, &tx, &mut schedule);
        let mut order = Vec::new();
        while let Ok(e) = rx.try_recv() {
            match e {
                Event::Remote(r) => order.push(match r.owner {
                    None => "cleared",
                    Some(tracker::UserId(8)) => "new lists",
                    Some(_) => "old lists",
                }),
                Event::Ended(_) => order.push("ended"),
                _ => {}
            }
        }
        assert_eq!(order, ["cleared", "ended", "new lists"]);
    }

    #[test]
    fn a_sign_in_as_another_account_ends_the_old_session_before_its_status() {
        use crate::services::sync::tests as fixtures;
        let f = fixtures::fixture();
        let mut engine = fixtures::engine(&f, true);
        let (tx, rx) = async_channel::unbounded();
        let mut schedule = Schedule::default();
        run_pass(&mut engine, &tx, &mut schedule);
        while rx.try_recv().is_ok() {}

        let viewer = tracker::Viewer {
            id: tracker::UserId(8),
            name: "second-reader".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        };
        f.fake.switch_account(viewer.clone());
        let (reply, answer) = async_channel::bounded(1);
        let signing_in = engine.signed_in_account().begin_sign_in();
        handle(
            &mut engine,
            Command::SignIn(fixtures::token(), viewer, signing_in, reply),
            &tx,
            &mut schedule,
            Duration::ZERO,
        );
        assert!(matches!(answer.try_recv(), Ok(Ok(_))));
        let mut order = Vec::new();
        while let Ok(e) = rx.try_recv() {
            match e {
                Event::Remote(_) => order.push("cleared"),
                Event::Ended(_) => order.push("ended"),
                Event::Status(_) => order.push("status"),
                _ => {}
            }
        }
        assert_eq!(order, ["cleared", "ended", "status"]);
    }

    #[test]
    fn a_sign_in_dropped_unhandled_is_no_longer_under_way() {
        use crate::services::session::Signed;
        use crate::services::sync::tests as fixtures;
        let f = fixtures::fixture();
        let engine = fixtures::engine(&f, true);
        let signed = engine.signed_in_account();
        let viewer = tracker::Tracker::viewer(f.fake.as_ref(), &fixtures::token()).unwrap();
        let (reply, _answer) = async_channel::bounded(1);
        let command = Command::SignIn(fixtures::token(), viewer, signed.begin_sign_in(), reply);
        assert_eq!(signed.get(), Signed::SigningIn);
        // A worker that stopped, or panicked, drops what it had.
        drop(command);
        assert_ne!(signed.get(), Signed::SigningIn);
    }

    #[test]
    fn a_sign_in_is_under_way_until_the_worker_has_handled_it() {
        use crate::services::session::Signed;
        use crate::services::sync::tests as fixtures;
        let f = fixtures::fixture();
        let mut engine = fixtures::engine(&f, true);
        let signed = engine.signed_in_account();
        let (tx, _rx) = async_channel::unbounded();
        let mut schedule = Schedule::default();
        let viewer = tracker::Tracker::viewer(f.fake.as_ref(), &fixtures::token()).unwrap();
        let (reply, answer) = async_channel::bounded(1);
        handle(
            &mut engine,
            Command::SignIn(fixtures::token(), viewer, signed.begin_sign_in(), reply),
            &tx,
            &mut schedule,
            Duration::ZERO,
        );
        assert!(matches!(answer.try_recv(), Ok(Ok(_))));
        assert_eq!(
            signed.get(),
            Signed::Account(crate::services::sync::account_id(fixtures::OWNER))
        );
    }

    /// Waits up to five seconds for an event that `want` accepts.
    fn wait_for<T>(rx: &async_channel::Receiver<Event>, want: impl Fn(&Event) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(e) => {
                    if let Some(t) = want(&e) {
                        return t;
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("the event never came");
    }

    #[test]
    fn the_worker_syncs_on_start_and_pushes_progress_after_the_debounce() {
        use crate::services::sync::tests::{engine, fixture};
        let f = fixture();
        let (tx, commands) = mpsc::channel();
        let (events, rx) = async_channel::unbounded();
        let engine = engine(&f, true);
        let key = engine.key().clone();
        let _worker = spawn_sync(engine, commands, events, Duration::from_millis(50)).unwrap();
        let entries = wait_for(&rx, |e| match e {
            Event::Remote(r) => Some(r.entries.len()),
            _ => None,
        });
        assert_eq!(entries, 3);

        let works = f.store.works(None).unwrap();
        let atlas = works.iter().find(|w| w.title == "Lantern Atlas").unwrap();
        let last = f.store.chapters(atlas.id).unwrap().pop().unwrap();
        let read = ChapterProgress {
            page: 9,
            completed: true,
            updated_at: Timestamp::from_millis(5),
        };
        let signed = crate::services::session::SignedInAccount::default();
        let queued =
            crate::services::sync::record_progress(&f.store, &key, &signed, last.id, read).unwrap();
        assert!(queued);
        tx.send(Command::ProgressSaved { queued }).unwrap();
        // First the queued change shows, then the debounced pass sends it.
        wait_for(&rx, |e| match e {
            Event::Status(s) if s.pending == 0 && !f.fake.writes().is_empty() => Some(()),
            _ => None,
        });
        assert_eq!(f.fake.writes().len(), 1);
    }

    thread_local! {
        /// Makes `run_scan` panic on this thread.
        pub(super) static PANIC_IN_SCAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn a_scan_that_panics_still_ends_the_scanning_state() {
        let f = crate::services::sync::tests::fixture();
        let (tx, rx) = async_channel::unbounded();
        PANIC_IN_SCAN.with(|p| p.set(true));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_scan(&f.store, None, &Scan::default(), &tx, None);
        }));
        PANIC_IN_SCAN.with(|p| p.set(false));
        assert!(result.is_err(), "the hook made the scan panic");
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        assert!(matches!(events.first(), Some(Event::Scanning(true))));
        assert!(
            matches!(events.last(), Some(Event::Scanning(false))),
            "{events:?}"
        );
    }

    fn library() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let series = dir.path().join("Paper Kite");
        std::fs::create_dir(&series).unwrap();
        std::fs::write(series.join("Paper Kite c01.cbz"), b"x").unwrap();
        let path = dir.path().to_owned();
        (dir, path)
    }

    fn titles(store: &Store) -> Vec<String> {
        model::load_local(store, None)
            .unwrap()
            .works
            .into_iter()
            .map(|w| w.work.title)
            .collect()
    }

    #[test]
    fn a_newer_scan_request_replaces_a_queued_one_and_keeps_its_removals() {
        let (a, b, x) = (
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/x"),
        );
        let mut q = ScanQueue::default();
        q.push(Scan {
            retire: vec![x.clone()],
            folders: vec![a.clone()],
        });
        q.push(Scan {
            retire: Vec::new(),
            folders: vec![a.clone(), b.clone()],
        });
        let queued = q.queued.clone().unwrap();
        assert_eq!(
            queued.retire,
            std::slice::from_ref(&x),
            "the removal carried over"
        );
        assert_eq!(queued.folders, [a.clone(), b.clone()]);
        assert!(q.listed(&b) && !q.listed(&x));
        // Listed again before the removal ran: it is not removed.
        q.push(Scan {
            retire: Vec::new(),
            folders: vec![x.clone()],
        });
        assert_eq!(q.queued.as_ref().unwrap().retire, Vec::<PathBuf>::new());
    }

    #[test]
    fn a_folder_removed_during_its_scan_is_not_stored() {
        let f = crate::services::sync::tests::fixture();
        let (_dir, shelf) = library();
        let (tx, _rx) = async_channel::unbounded();
        let hooks = ScanHooks {
            listed: &|p| p != shelf.as_path(),
            last: &|| true,
        };
        let scan = Scan {
            retire: Vec::new(),
            folders: vec![shelf.clone()],
        };
        run_scan_with(&f.store, None, &scan, &tx, None, &hooks);
        assert!(!titles(&f.store).contains(&"Paper Kite".to_owned()));
    }

    #[test]
    fn the_scanning_state_lasts_until_the_last_queued_scan() {
        let f = crate::services::sync::tests::fixture();
        let (tx, rx) = async_channel::unbounded();
        let more = ScanHooks {
            listed: &|_| true,
            last: &|| false,
        };
        run_scan_with(&f.store, None, &Scan::default(), &tx, None, &more);
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        assert!(
            !events.iter().any(|e| matches!(e, Event::Scanning(false))),
            "another scan is queued: {events:?}"
        );
        run_scan(&f.store, None, &Scan::default(), &tx, None);
        let mut last = None;
        while let Ok(e) = rx.try_recv() {
            last = Some(e);
        }
        assert!(matches!(last, Some(Event::Scanning(false))));
    }

    #[test]
    fn a_removal_runs_after_the_scan_it_follows_on_one_thread() {
        let f = crate::services::sync::tests::fixture();
        let (_dir, shelf) = library();
        let (tx, _rx) = async_channel::unbounded();
        let scanner = Scanner::spawn(f.store.clone(), None, tx, None).unwrap();
        for _ in 0..5 {
            scanner.push(Scan {
                retire: Vec::new(),
                folders: vec![shelf.clone()],
            });
            scanner.push(Scan {
                retire: vec![shelf.clone()],
                folders: Vec::new(),
            });
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !scanner.idle() {
            assert!(Instant::now() < deadline, "the scans never finished");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !titles(&f.store).contains(&"Paper Kite".to_owned()),
            "the removed folder stayed out"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_stored_through_a_link_keeps_its_records_by_its_real_path() {
        let f = crate::services::sync::tests::fixture();
        let (_dir, shelf) = library();
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("shelf");
        std::os::unix::fs::symlink(&shelf, &link).unwrap();
        let (tx, _rx) = async_channel::unbounded();
        let scan = |folders: Vec<PathBuf>, retire: Vec<PathBuf>| {
            run_scan(&f.store, None, &Scan { retire, folders }, &tx, None);
        };
        let kite = || {
            f.store
                .works(None)
                .unwrap()
                .into_iter()
                .find(|w| w.title == "Paper Kite")
                .map(|w| w.id)
        };
        // An older settings file listed it through the link.
        scan(vec![link.clone()], Vec::new());
        let work = kite().expect("scanned");
        // Removed and added back by its resolved path.
        let real = shelf.canonicalize().unwrap();
        scan(Vec::new(), vec![real.clone()]);
        assert_eq!(kite(), None, "the resolved path retires it");
        scan(vec![real], Vec::new());
        assert_eq!(kite(), Some(work), "the same work, with its records");
        assert_eq!(f.store.folders().unwrap().len(), 2, "no third folder");
    }
}
