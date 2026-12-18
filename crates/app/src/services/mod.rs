// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's services: storage, the library scanner, the tracker session
//! and the sync worker, wired together. Everything slow runs on worker
//! threads; [`Services`] is the GPUI entity the screens read.

pub mod convert;
pub mod home;
pub mod library;
pub mod model;
pub mod scan;
pub mod search;
pub mod session;
pub mod sync;
pub mod upstream;
pub mod worker;

use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

use async_channel::Receiver;
use domain::{ids::ChapterId, progress::ChapterProgress, tracker::TrackerKey};
use gpui::{Context, EventEmitter, Task};
use storage::Store;
use tracker::{PlannedMutation, Tracker, UserId};

use model::{LocalSnapshot, RemoteSnapshot};
use session::TokenSource;
use sync::{Engine, ListEdit, ListError, SyncStatus};
use worker::{Command, Event};

/// What [`Services::start`] needs. The shell builds it from the real
/// store, tracker and keyring; tests from temporary ones and the fake.
pub struct Config {
    /// The library database, if it opened.
    pub store: Option<Store>,
    /// The tracker adapter, if one is configured.
    pub tracker: Option<Arc<dyn Tracker>>,
    /// Where the token comes from.
    pub tokens: Box<dyn TokenSource>,
    /// Library folders to scan, absolute.
    pub folders: Vec<PathBuf>,
    /// Where list edits keep their backups.
    pub backup_dir: PathBuf,
    /// Quiet time after a progress change before a sync pass.
    pub debounce: Duration,
}

/// Something changed that screens may want to redraw for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// The library or the lists.
    Library,
    /// The sync state.
    Status,
}

/// The services entity: the latest snapshots and the sync state, and the
/// handles to the workers.
pub struct Services {
    local: Arc<LocalSnapshot>,
    remote: Arc<RemoteSnapshot>,
    status: SyncStatus,
    scanning: bool,
    store: Option<Store>,
    tracker_key: Option<TrackerKey>,
    sync: Option<mpsc::Sender<Command>>,
    events: Option<async_channel::Sender<Event>>,
    /// Whether scans run on their own thread; screen tests run them inline.
    threaded: bool,
    listener: Option<Task<()>>,
}

impl EventEmitter<Changed> for Services {}

impl Services {
    /// Services with no workers: nothing loads by itself. For tests and
    /// previews, which feed it with [`Services::apply`].
    #[must_use]
    pub fn detached() -> Self {
        Self {
            local: Arc::default(),
            remote: Arc::default(),
            status: SyncStatus::default(),
            scanning: false,
            store: None,
            tracker_key: None,
            sync: None,
            events: None,
            threaded: true,
            listener: None,
        }
    }

    /// Starts the workers: a first scan and a first sync pass.
    pub fn start(config: Config, cx: &mut Context<Self>) -> Self {
        let folders = config.folders.clone();
        let debounce = config.debounce;
        let (mut this, worker) = Self::prepare(config, cx);
        if let Some((engine, commands, events)) = worker
            && let Err(e) = worker::spawn_sync(engine, commands, events, debounce)
        {
            tracing::error!("cannot start the sync worker: {e}");
            this.sync = None;
        }
        this.rescan(folders);
        this
    }

    /// Like [`Services::start`], with the sync worker and scans run on
    /// the test's thread.
    #[cfg(test)]
    pub(crate) fn start_inline(
        config: Config,
        cx: &mut Context<Self>,
    ) -> (Self, Option<worker::Inline>) {
        let folders = config.folders.clone();
        let (mut this, worker) = Self::prepare(config, cx);
        this.threaded = false;
        this.rescan(folders);
        let inline =
            worker.map(|(engine, commands, events)| worker::Inline::new(engine, commands, events));
        (this, inline)
    }

    #[allow(clippy::type_complexity)]
    fn prepare(
        config: Config,
        cx: &mut Context<Self>,
    ) -> (
        Self,
        Option<(
            Engine,
            mpsc::Receiver<Command>,
            async_channel::Sender<Event>,
        )>,
    ) {
        let mut this = Self::detached();
        let (events, rx) = async_channel::unbounded::<Event>();
        this.listener = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this.update(cx, |s, cx| s.apply(event, cx)).is_err() {
                    break;
                }
            }
        }));
        let Some(store) = config.store else {
            return (this, None);
        };
        this.store = Some(store.clone());
        this.events = Some(events.clone());
        let Some(tracker) = config.tracker else {
            return (this, None);
        };
        this.tracker_key = Some(sync::tracker_key(tracker.as_ref()));
        let engine = Engine::new(store, tracker, config.tokens, config.backup_dir);
        let (tx, commands) = mpsc::channel();
        this.sync = Some(tx);
        (this, Some((engine, commands, events)))
    }

    /// Takes one worker event. The listener calls it; tests call it to
    /// feed snapshots in.
    pub fn apply(&mut self, event: Event, cx: &mut Context<Self>) {
        let changed = match event {
            Event::Local(local) => {
                self.local = local;
                Changed::Library
            }
            Event::Remote(remote) => {
                self.remote = remote;
                Changed::Library
            }
            Event::Status(status) => {
                self.status = status;
                Changed::Status
            }
            Event::Scanning(on) => {
                self.scanning = on;
                Changed::Status
            }
        };
        cx.emit(changed);
        cx.notify();
    }

    /// The local library.
    #[must_use]
    pub fn local(&self) -> &LocalSnapshot {
        &self.local
    }

    /// The user's lists.
    #[must_use]
    pub fn remote(&self) -> &RemoteSnapshot {
        &self.remote
    }

    /// The sync state.
    #[must_use]
    pub fn status(&self) -> &SyncStatus {
        &self.status
    }

    /// Whether a scan is running.
    #[must_use]
    pub fn scanning(&self) -> bool {
        self.scanning
    }

    /// The store, for reads off the UI thread.
    #[must_use]
    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    fn send(&self, command: Command) -> bool {
        self.sync.as_ref().is_some_and(|s| s.send(command).is_ok())
    }

    /// Runs a sync pass now, loading the token again first.
    pub fn sync_now(&self) {
        self.send(Command::SyncNow);
    }

    /// Records reading progress: the sync worker writes it, with the
    /// tracker update it calls for, and sends that after a quiet moment.
    /// Without a sync worker it is written here, so reading is never lost
    /// for want of a tracker.
    pub fn record_progress(&self, chapter: ChapterId, progress: ChapterProgress) {
        if !self.send(Command::Progress(chapter, progress)) {
            self.save_progress_now(chapter, progress);
        }
    }

    /// Writes reading progress on this thread, with its tracker update,
    /// instead of handing it to the worker: for the last progress of a
    /// session as the app quits, when the worker may not get to it. The
    /// next sync pass sends what was queued.
    pub fn save_progress_now(&self, chapter: ChapterId, progress: ChapterProgress) {
        let Some(store) = &self.store else {
            return;
        };
        let written = match &self.tracker_key {
            Some(key) => sync::record_progress(store, key, chapter, progress).map(|_| ()),
            None => store.set_progress(chapter, progress).map(|_| ()),
        };
        if let Err(e) = written {
            tracing::warn!("cannot record progress: {e}");
        }
    }

    /// Scans `folders` again in the background. For the settings screen
    /// (phase 2), which edits the folder list.
    pub fn rescan(&self, folders: Vec<PathBuf>) {
        let (Some(store), Some(events)) = (&self.store, &self.events) else {
            return;
        };
        if !self.threaded {
            worker::run_scan(
                store,
                self.tracker_key.as_ref(),
                &folders,
                events,
                self.sync.as_ref(),
            );
            return;
        }
        if let Err(e) = worker::spawn_scan(
            store.clone(),
            self.tracker_key.clone(),
            folders,
            events.clone(),
            self.sync.clone(),
        ) {
            tracing::error!("cannot start the library scan: {e}");
        }
    }

    /// Asks what `edit` would send to the lists of `owner` (the
    /// [`RemoteSnapshot::owner`] the edit was built from), without sending
    /// it. `None` without a tracker.
    #[must_use]
    pub fn plan_list(
        &self,
        edit: ListEdit,
        owner: UserId,
    ) -> Option<Receiver<Result<Vec<PlannedMutation>, ListError>>> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Command::PlanList(edit, owner, tx)).then_some(rx)
    }

    /// Makes the list edit `edit` if it still comes to exactly the
    /// `reviewed` mutations of [`Services::plan_list`]. `None` without a
    /// tracker.
    #[must_use]
    pub fn apply_list(
        &self,
        edit: ListEdit,
        owner: UserId,
        reviewed: Vec<PlannedMutation>,
    ) -> Option<Receiver<Result<(), ListError>>> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Command::ApplyList(edit, owner, reviewed, tx))
            .then_some(rx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use domain::{progress::ChapterProgress, time::Timestamp};
    use gpui::{AppContext as _, TestAppContext};
    use tracker::{EntryUpdate, Progress, fake::FakeWrite};

    use super::*;
    use crate::services::{
        session::{Fixed, SessionState},
        sync::tests as fixtures,
    };

    #[gpui::test]
    fn the_entity_shows_what_the_worker_finds_and_forwards_progress(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let fake = f.fake.clone();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        cx.run_until_parked();
        services.read_with(cx, |s, _| {
            assert_eq!(s.local().works.len(), 2, "the stored library shows at once");
            assert!(!s.scanning());
        });

        worker.pump();
        worker.pass();
        cx.run_until_parked();
        let work = services.read_with(cx, |s, _| {
            assert!(matches!(s.status().session, SessionState::SignedIn { .. }));
            assert_eq!(s.remote().entries.len(), 3);
            s.local()
                .works
                .iter()
                .find(|w| w.work.title == "Lantern Atlas")
                .map(|w| w.work.id)
                .unwrap()
        });
        let chapters = f.store.chapters(work).unwrap();
        let progress = ChapterProgress {
            page: 20,
            completed: true,
            updated_at: Timestamp::from_millis(5),
        };
        services.read_with(cx, |s, _| {
            s.record_progress(chapters[0].id, progress);
            s.record_progress(chapters[1].id, progress);
        });
        assert_eq!(worker.pump(), 2);
        cx.run_until_parked();
        worker.pass();
        cx.run_until_parked();
        let writes = fake.writes();
        assert!(
            matches!(
                writes.as_slice(),
                [FakeWrite::UpdateEntry(EntryUpdate {
                    progress: Some(Progress { count: 2, .. }),
                    ..
                })]
            ),
            "{writes:?}"
        );
    }

    #[gpui::test]
    fn progress_is_kept_without_a_tracker(cx: &mut TestAppContext) {
        let f = fixtures::fixture();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: None,
            tokens: Box::new(Fixed(None)),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: Duration::ZERO,
        };
        let services = cx.new(|cx| Services::start_inline(config, cx).0);
        let work = f.store.works(None).unwrap()[0].id;
        let chapter = f.store.chapters(work).unwrap()[0].id;
        let progress = ChapterProgress {
            page: 3,
            completed: false,
            updated_at: Timestamp::from_millis(5),
        };
        services.read_with(cx, |s, _| s.record_progress(chapter, progress));
        assert_eq!(f.store.progress(chapter).unwrap(), Some(progress));
    }
}
