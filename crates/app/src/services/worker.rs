// SPDX-FileCopyrightText: 2026 The Teno contributors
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
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

use async_channel::Sender;
use domain::{
    ids::ChapterId, library::ScannedLibrary, progress::ChapterProgress, time::Timestamp,
    tracker::TrackerKey,
};
use storage::Store;
use tracker::{
    AccessToken, PlannedMutation, UserId,
    secret::{StoreError, StoreStatus},
};

use super::{
    model::{self, LocalSnapshot, RemoteSnapshot},
    scan,
    sync::{Engine, ListEdit, ListError, SyncStatus},
};

/// Quiet time after a progress change before a pass runs.
pub const DEBOUNCE: Duration = Duration::from_secs(5);

/// What the UI asks the sync worker.
pub enum Command {
    /// Run a pass now.
    SyncNow,
    /// The library changed on disk: link and sync it.
    ScanFinished,
    /// The reader recorded progress in a chapter.
    Progress(ChapterId, ChapterProgress),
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
    /// Keep a new, already checked token; replies with where it went.
    SignIn(AccessToken, Sender<StoreStatus>),
    /// Remove the token and end the session.
    SignOut(Sender<Result<(), StoreError>>),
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
    /// A scan finished; this many entries in the folders were skipped.
    Skipped(usize),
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
        Command::Progress(chapter, progress) => match engine.record_progress(chapter, progress) {
            Ok(queued) => {
                send_local(engine, events);
                if queued {
                    schedule.debounce(now, debounce);
                }
            }
            Err(e) => tracing::warn!("cannot record progress: {e}"),
        },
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
        Command::SignIn(token, reply) => {
            let _ = reply.send_blocking(engine.sign_in(&token));
        }
        Command::SignOut(reply) => {
            let removed = engine.sign_out();
            let _ = events.send_blocking(Event::Status(engine.current_status()));
            let _ = reply.send_blocking(removed);
        }
    }
}

fn send_local(engine: &Engine, events: &Sender<Event>) {
    match model::load_local(engine.store(), Some(engine.key())) {
        Ok(local) => {
            let _ = events.send_blocking(Event::Local(Arc::new(local)));
        }
        Err(e) => tracing::warn!("cannot read the library: {e}"),
    }
}

fn run_pass(engine: &mut Engine, events: &Sender<Event>, schedule: &mut Schedule) {
    let report = engine.cycle(SystemTime::now());
    if let Some(remote) = report.remote {
        let _ = events.send_blocking(Event::Remote(remote));
    }
    if report.links_changed {
        send_local(engine, events);
    }
    if let Some(e) = &report.status.last_error {
        tracing::info!("sync pass stopped: {e}");
    }
    let _ = events.send_blocking(Event::Status(report.status));
    if let Some(delay) = report.retry_in {
        schedule.retry(Instant::now(), delay);
    }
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
            known.insert(
                c.file.path.clone(),
                scan::Known {
                    size: c.file.size,
                    modified: c.file.modified,
                    hash: c.file.hash,
                },
            );
        }
    }
    known
}

/// Scans `folders` on a thread of its own, merges each into `store`,
/// sends the new local snapshot, then tells the sync worker.
///
/// # Errors
///
/// The thread could not be started.
pub fn spawn_scan(
    store: Store,
    tracker: Option<TrackerKey>,
    scan: Scan,
    events: Sender<Event>,
    sync: Option<mpsc::Sender<Command>>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("library-scan".into())
        .spawn(move || run_scan(&store, tracker.as_ref(), &scan, &events, sync.as_ref()))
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

/// Marks every work of the stored folder at `path` missing, keeping what
/// is stored for them. Nothing happens if the folder is not stored.
fn retire_folder(store: &Store, path: &std::path::Path) {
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

/// One library scan, on the calling thread: what [`spawn_scan`] runs.
pub(crate) fn run_scan(
    store: &Store,
    tracker: Option<&TrackerKey>,
    scan: &Scan,
    events: &Sender<Event>,
    sync: Option<&mpsc::Sender<Command>>,
) {
    let _ = events.send_blocking(Event::Scanning(true));
    // Sends `Scanning(false)` however the scan ends, a panic included.
    let _done = ScanEnd(events);
    #[cfg(test)]
    assert!(
        !tests::PANIC_IN_SCAN.with(std::cell::Cell::get),
        "a scan that breaks"
    );
    for path in &scan.retire {
        retire_folder(store, path);
    }
    let folders = &scan.folders;
    // What is stored already shows while the scan runs.
    if let Ok(local) = model::load_local(store, tracker) {
        let _ = events.send_blocking(Event::Local(Arc::new(local)));
    }
    let mut skipped = 0;
    for root in folders.iter().filter(|p| p.is_absolute()) {
        let known = known_files(store, root);
        let merged = scan::scan_counted(root, &known).map(|(lib, n)| {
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

/// Ends the "scanning" state when dropped.
struct ScanEnd<'a>(&'a Sender<Event>);

impl Drop for ScanEnd<'_> {
    fn drop(&mut self) {
        let _ = self.0.send_blocking(Event::Scanning(false));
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
        engine: Engine,
        commands: mpsc::Receiver<Command>,
        events: Sender<Event>,
    ) -> Self {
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
        let _worker = spawn_sync(
            engine(&f, true),
            commands,
            events,
            Duration::from_millis(50),
        )
        .unwrap();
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
        tx.send(Command::Progress(last.id, read)).unwrap();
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
}
