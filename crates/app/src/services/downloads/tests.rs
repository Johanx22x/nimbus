// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The download service on the in-memory engine and a temporary
//! database. Torrents are built here with fictional names and no real
//! content; nothing touches the network.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use domain::download::InfoHash;
use sources::fake::{FakeFeed, torrent_release};
use torrent::SeedEnd;
use torrent::fake::FakeEngine;
use tracker::{MediaKind as RemoteKind, RemoteId};

use super::*;

mod cache;
mod stream;

const PIECE: usize = 16 * 1024;

fn bencode_str(out: &mut Vec<u8>, s: &[u8]) {
    out.extend(format!("{}:", s.len()).bytes());
    out.extend(s);
}

/// A fictional multi-file .torrent: `files` as (path, size), a `/` between
/// folders, pieces of 16 KiB with made-up hashes.
pub(crate) fn torrent_bytes(name: &str, files: &[(&str, usize)], seed: u8) -> Vec<u8> {
    let total: usize = files.iter().map(|(_, n)| n).sum();
    let mut info = b"d5:filesl".to_vec();
    for (path, size) in files {
        info.extend(format!("d6:lengthi{size}e4:pathl").bytes());
        for part in path.split('/') {
            bencode_str(&mut info, part.as_bytes());
        }
        info.extend(b"ee");
    }
    info.push(b'e');
    bencode_str(&mut info, b"name");
    bencode_str(&mut info, name.as_bytes());
    bencode_str(&mut info, b"piece length");
    info.extend(format!("i{PIECE}e").bytes());
    bencode_str(&mut info, b"pieces");
    let pieces: Vec<u8> = (0..total.div_ceil(PIECE) * 20)
        .map(|i| seed.wrapping_add(u8::try_from(i % 251).unwrap()))
        .collect();
    bencode_str(&mut info, &pieces);
    info.push(b'e');
    let mut out = b"d4:info".to_vec();
    out.extend(info);
    out.push(b'e');
    out
}

fn metainfo(seed: u8) -> Metainfo {
    Metainfo::from_torrent(&torrent_bytes(
        "Example Manga",
        &[
            ("Example Manga v01.cbz", 3 * PIECE),
            ("Example Manga v02.cbz", 2 * PIECE),
            ("notes.txt", 100),
        ],
        seed,
    ))
    .unwrap()
}

/// A clock that moves only when told.
pub(crate) struct ManualClock {
    start: Instant,
    offset: Mutex<Duration>,
}

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            offset: Mutex::new(Duration::ZERO),
        })
    }

    pub(crate) fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + *self.offset.lock().unwrap()
    }

    fn wall(&self) -> Timestamp {
        let ms = i64::try_from(self.offset.lock().unwrap().as_millis()).unwrap();
        Timestamp::from_millis(1_800_000_000_000 + ms)
    }
}

/// Starts fake engines on one root, as the real one restarts on its
/// saved state.
pub(crate) struct FakeLauncher {
    launches: AtomicUsize,
    current: Mutex<Option<Arc<FakeEngine>>>,
    /// The next launch fails with this; then the scripted engine call.
    fail_launch: Mutex<Option<EngineError>>,
    fail_next_call: Mutex<Option<EngineError>>,
    /// Metadata each engine can fetch by magnet link.
    swarm: Mutex<Vec<Metainfo>>,
    /// Each engine moves between roots by copying, as across disks.
    copy_moves: std::sync::atomic::AtomicBool,
    /// Each engine holds its moves before they copy, as a slow disk
    /// would, until `held` is emptied.
    pub(crate) hold_moves: std::sync::atomic::AtomicBool,
    pub(crate) held: Mutex<Vec<torrent::fake::MoveHold>>,
}

impl FakeLauncher {
    pub(crate) fn engine(&self) -> Arc<FakeEngine> {
        self.current.lock().unwrap().clone().expect("an engine ran")
    }
}

impl Launch for FakeLauncher {
    fn launch(
        &self,
        roots: &torrent::Roots,
        network: &NetworkSettings,
    ) -> Result<Arc<dyn Engine>, EngineError> {
        if let Some(e) = self.fail_launch.lock().unwrap().take() {
            return Err(e);
        }
        self.launches.fetch_add(1, Ordering::SeqCst);
        let mut engine = FakeEngine::with_roots(roots)?;
        if self.copy_moves.load(Ordering::SeqCst) {
            engine = engine.copying_moves();
        }
        if self.hold_moves.load(Ordering::SeqCst) {
            self.held.lock().unwrap().push(engine.hold_moves());
        }
        let engine = Arc::new(engine);
        engine.set_network(network.clone())?;
        for m in self.swarm.lock().unwrap().iter() {
            engine.publish(m.clone());
        }
        if let Some(e) = self.fail_next_call.lock().unwrap().take() {
            engine.fail_next(e);
        }
        *self.current.lock().unwrap() = Some(Arc::clone(&engine));
        Ok(engine)
    }
}

#[derive(Default)]
struct Recorder {
    complete: Mutex<Vec<DownloadId>>,
    lists: Mutex<Vec<Vec<activity::Download>>>,
    moved: Mutex<Vec<PathBuf>>,
    anime_moved: Mutex<Vec<PathBuf>>,
    /// Calls of the service's `links_changed`.
    links: AtomicUsize,
}

impl Hooks for Recorder {
    fn files_complete(&self, download: DownloadId) {
        self.complete.lock().unwrap().push(download);
    }

    fn root_moved(&self, engine_root: &Path) {
        self.moved.lock().unwrap().push(engine_root.to_path_buf());
    }

    fn anime_root_moved(&self, engine_root: &Path) {
        self.anime_moved
            .lock()
            .unwrap()
            .push(engine_root.to_path_buf());
    }
}

pub(crate) struct Fixture {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) store: Store,
    pub(crate) launcher: Arc<FakeLauncher>,
    pub(crate) clock: Arc<ManualClock>,
    recorder: Arc<Recorder>,
    pub(crate) service: Arc<DownloadService>,
    /// With anime and cache roots: the cache cap, and the cache root
    /// within the temporary folder.
    cache: Option<(u64, &'static str)>,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        Self::on(dir, store)
    }

    fn on(dir: tempfile::TempDir, store: Store) -> Self {
        Self::on_with(dir, store, Arc::new(NoLibrary))
    }

    /// With `library` deleting library copies.
    fn on_with(dir: tempfile::TempDir, store: Store, library: Arc<dyn LibraryCopy>) -> Self {
        Self::build(dir, store, library, None)
    }

    pub(crate) fn build(
        dir: tempfile::TempDir,
        store: Store,
        library: Arc<dyn LibraryCopy>,
        cache: Option<(u64, &'static str)>,
    ) -> Self {
        let root = dir.path().join("Manga").join(".engine");
        let launcher = Arc::new(FakeLauncher {
            launches: AtomicUsize::new(0),
            current: Mutex::new(None),
            fail_launch: Mutex::new(None),
            fail_next_call: Mutex::new(None),
            swarm: Mutex::new(Vec::new()),
            copy_moves: std::sync::atomic::AtomicBool::new(false),
            hold_moves: std::sync::atomic::AtomicBool::new(false),
            held: Mutex::new(Vec::new()),
        });
        let clock = ManualClock::new();
        let recorder = Arc::new(Recorder::default());
        let lists = Arc::clone(&recorder);
        let notify: Notify = Arc::new(move |list| lists.lists.lock().unwrap().push(list));
        let mut setup = Setup::new(store.clone(), root, notify);
        setup.launcher = Arc::clone(&launcher) as Arc<dyn Launch>;
        setup.hooks = Arc::clone(&recorder) as Arc<dyn Hooks>;
        setup.library = library;
        setup.clock = Arc::clone(&clock) as Arc<dyn Clock>;
        setup.tracker = Some(TrackerKey::new("example-tracker").unwrap());
        if let Some((cap, at)) = cache {
            setup.anime_engine_root = Some(dir.path().join("Anime").join(".engine"));
            setup.cache_root = Some(dir.path().join(at));
            setup.cache_cap = cap;
        }
        let links = Arc::clone(&recorder);
        setup.links_changed = Arc::new(move || {
            links.links.fetch_add(1, Ordering::SeqCst);
        });
        let service = DownloadService::new(setup);
        Self {
            dir,
            store,
            launcher,
            clock,
            recorder,
            service,
            cache,
        }
    }

    /// The service as a new app start finds it: the old one shut down,
    /// a new one on the same database and engine root.
    pub(crate) fn restart(self) -> Self {
        self.service.shutdown();
        let Self {
            dir,
            store,
            cache,
            launcher,
            ..
        } = self;
        let next = Self::build(dir, store, Arc::new(NoLibrary), cache);
        let copy = launcher.copy_moves.load(Ordering::SeqCst);
        next.launcher.copy_moves.store(copy, Ordering::SeqCst);
        next.service.reconcile().unwrap();
        next
    }

    pub(crate) fn root(&self) -> PathBuf {
        self.dir.path().join("Manga").join(".engine")
    }

    /// The downloads folder's disk goes away, as when it is unmounted.
    fn unmount(&self) {
        fs::rename(self.dir.path().join("Manga"), self.dir.path().join("away")).unwrap();
    }

    /// And comes back.
    fn remount(&self) {
        fs::rename(self.dir.path().join("away"), self.dir.path().join("Manga")).unwrap();
    }

    /// Writes the selected files of `id` in its engine folder, at their
    /// sizes, as the engine leaves a complete download.
    pub(crate) fn write_files(&self, id: DownloadId) {
        let folder = self.root().join(self.hash(id).to_string());
        for file in self.store.download_files(id).unwrap() {
            if file.selected {
                let path = folder.join(&file.rel_path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::File::create(&path).unwrap().set_len(file.size).unwrap();
            }
        }
    }

    /// The path of the first selected file of `id`.
    fn first_file(&self, id: DownloadId) -> PathBuf {
        let file = self.store.download_files(id).unwrap().remove(0);
        self.root()
            .join(self.hash(id).to_string())
            .join(file.rel_path)
    }

    pub(crate) fn manga(&self) -> PathBuf {
        self.dir.path().join("Manga")
    }

    fn launches(&self) -> usize {
        self.launcher.launches.load(Ordering::SeqCst)
    }

    pub(crate) fn start(&self, seed: u8) -> DownloadId {
        let m = metainfo(seed);
        self.service
            .start(StartRequest {
                source: Source::Torrent(m.clone()),
                metainfo: m,
                selected: vec![0, 1],
                work: Some(WorkKey {
                    kind: RemoteKind::Manga,
                    id: RemoteId(4242),
                }),
                local_work: None,
                work_title: Some("Example Manga".into()),
                feed: Some("feed-example".into()),
                release_title: "Example Manga v01-02".into(),
                purpose: DownloadPurpose::Download,
                anime: BTreeMap::new(),
                entries: BTreeMap::new(),
            })
            .unwrap()
    }

    pub(crate) fn stored(&self, id: DownloadId) -> Download {
        self.store.download(id).unwrap().unwrap()
    }

    pub(crate) fn hash(&self, id: DownloadId) -> InfoHash {
        self.stored(id).info_hash
    }
}

fn reason(download: &Download) -> Option<FailureReason> {
    download.error.as_deref().map(FailureReason::from_stored)
}

fn english() -> I18n {
    I18n::new("en")
}

#[test]
fn a_download_is_written_from_start_to_completion() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let id = fx.start(1);
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Downloading);
    assert_eq!(d.feed.as_deref(), Some("feed-example"), "the feed is kept");
    assert_eq!(d.release_title, "Example Manga v01-02");
    assert_eq!(d.name, "Example Manga");
    assert_eq!(d.selected_bytes, 5 * PIECE as u64);
    let target = d.target.clone().unwrap();
    assert_eq!(target.tracker.as_str(), "example-tracker");
    assert_eq!(target.remote_id.as_str(), "4242");
    assert!(d.has_torrent, "the torrent is kept for the next start");
    let files = fx.store.download_files(id).unwrap();
    assert_eq!(files.len(), 3);
    assert!(files[0].selected && files[1].selected && !files[2].selected);
    assert_eq!(files[1].status, FileStatus::Pending);
    assert_eq!(files[2].status, FileStatus::Skipped);
    assert_eq!(
        files[1].volumes.map(VolumeRange::from),
        Some(Number::from_thousandths(2000))
    );

    let engine = fx.launcher.engine();
    let hash = fx.hash(id);
    engine.set_have(hash, PIECE as u64).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).downloaded, PIECE as u64);

    engine.set_have(hash, 2 * PIECE as u64).unwrap();
    fx.service.pump_now();
    assert_eq!(
        fx.stored(id).downloaded,
        PIECE as u64,
        "not written again within the interval"
    );
    let live = fx.service.rows()[0].live.unwrap();
    assert_eq!(live.have_bytes, 2 * PIECE as u64, "shown at once");

    fx.clock.advance(WRITE_INTERVAL);
    fx.service.pump_now();
    assert_eq!(fx.stored(id).downloaded, 2 * PIECE as u64);

    engine.complete(hash).unwrap();
    fx.service.pump_now();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Placing, "written at once");
    assert_eq!(d.downloaded, 5 * PIECE as u64);
    assert!(d.completed_at.is_some());
    assert_eq!(*fx.recorder.complete.lock().unwrap(), vec![id]);
    assert!(fx.service.engine_running(), "it seeds");

    // A complete download stays complete on the engine's later words.
    fx.service.pump_now();
    assert_eq!(fx.recorder.complete.lock().unwrap().len(), 1, "once");
}

#[test]
fn byte_counts_are_written_at_most_once_an_interval() {
    let fx = Fixture::new();
    let id = fx.start(2);
    let engine = fx.launcher.engine();
    let hash = fx.hash(id);
    let before = fx.service.transfer_writes();
    // 100 reports over 2.5 s, every one with new bytes.
    for i in 1..=100u64 {
        engine.set_have(hash, i * 40).unwrap();
        engine.add_uploaded(hash, 7).unwrap();
        fx.service.pump_now();
        fx.clock.advance(Duration::from_millis(25));
    }
    let writes = fx.service.transfer_writes() - before;
    assert!(
        (2..=3).contains(&writes),
        "{writes} writes in 2.5 s of reports"
    );
    assert!(fx.stored(id).downloaded < 4000, "the last value waits");
    fx.service.shutdown();
    let d = fx.stored(id);
    assert_eq!(d.downloaded, 4000, "written when the engine stops");
    assert_eq!(d.uploaded, 700);
}

#[test]
fn the_ui_hears_at_most_once_an_interval_and_at_once_on_a_change() {
    let fx = Fixture::new();
    let id = fx.start(3);
    let engine = fx.launcher.engine();
    let hash = fx.hash(id);
    let heard = || fx.recorder.lists.lock().unwrap().len();
    let after_start = heard();
    assert!(after_start >= 1, "the start is told");
    let last = fx.recorder.lists.lock().unwrap().last().unwrap().clone();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].name, "Example Manga");
    assert!(!last[0].paused);

    for i in 1..=10u64 {
        engine.set_have(hash, i * 100).unwrap();
        fx.service.pump_now();
    }
    // The stats thread may have taken some of these, at the same
    // instant: none was due.
    assert_eq!(heard(), after_start, "nothing new within the interval");
    fx.clock.advance(WRITE_INTERVAL);
    fx.service.pump_now();
    assert_eq!(heard(), after_start + 1);

    fx.service.pause(id).unwrap();
    let last = fx.recorder.lists.lock().unwrap().last().unwrap().clone();
    assert!(last[0].paused, "a change is told at once");
}

#[test]
fn the_engine_runs_only_while_a_download_needs_it() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    assert_eq!(fx.launches(), 0, "no downloads, no engine at start");
    assert!(!fx.service.engine_running());
    assert!(!fx.root().exists(), "nothing created either");

    let id = fx.start(4);
    assert_eq!(fx.launches(), 1);
    assert!(fx.service.engine_running());

    fx.service.pause(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    assert!(!fx.service.engine_running(), "only a paused one left");

    fx.service.resume(id).unwrap();
    assert_eq!(fx.launches(), 2);
    assert!(fx.service.engine_running());
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    let hash = fx.hash(id);
    let engine = fx.launcher.engine();
    assert!(
        engine
            .stats()
            .iter()
            .any(|s| s.info_hash == hash && s.state == TorrentState::Downloading),
        "resumed in the engine too"
    );

    fx.service.remove(id, false).unwrap();
    assert!(!fx.service.engine_running(), "none left");
    assert!(fx.store.download(id).unwrap().is_none(), "purged");
    assert!(
        !fx.root().join(hash.to_string()).exists(),
        "engine copy gone"
    );
    assert_eq!(fx.service.rows(), Vec::new());
}

#[test]
fn a_paused_download_stays_paused_on_the_engines_word() {
    let fx = Fixture::new();
    let a = fx.start(5);
    let b = fx.start(6);
    fx.service.pause(a).unwrap();
    assert!(fx.service.engine_running(), "b still downloads");
    // A report from before the pause, arriving after it.
    let engine = fx.launcher.engine();
    engine.resume(fx.hash(a)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(a).state, DownloadState::Paused);
    assert_eq!(fx.stored(b).state, DownloadState::Downloading);
    assert!(matches!(
        fx.service.pause(a),
        Err(DownloadError::NotPausable)
    ));
    assert!(matches!(
        fx.service.resume(b),
        Err(DownloadError::NotResumable)
    ));
}

#[test]
fn a_deleted_folder_fails_on_restart_and_is_not_downloaded_again() {
    let fx = Fixture::new();
    let id = fx.start(7);
    let hash = fx.hash(id);
    let folder = fx.root().join(hash.to_string());
    assert!(folder.is_dir());
    fs::remove_dir_all(&folder).unwrap();

    let fx = fx.restart();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::FolderMissing));
    assert!(!folder.exists(), "not created again");
    assert!(!fx.service.engine_running(), "nothing left for it to do");
    let message = reason(&d).unwrap().message(&english());
    assert!(message.contains("not downloaded again"), "{message}");

    // Still not downloaded on the start after.
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Failed);
    assert!(!folder.exists());
}

#[test]
fn a_paused_download_whose_folder_went_fails_without_starting_the_engine() {
    let fx = Fixture::new();
    let id = fx.start(8);
    fx.service.pause(id).unwrap();
    fs::remove_dir_all(fx.root().join(fx.hash(id).to_string())).unwrap();
    let fx = fx.restart();
    assert_eq!(fx.launches(), 0, "a paused download needs no engine");
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::FolderMissing));
}

#[test]
fn a_paused_download_resumes_after_a_restart() {
    let fx = Fixture::new();
    let id = fx.start(9);
    fx.service.pause(id).unwrap();
    let fx = fx.restart();
    assert_eq!(fx.launches(), 0);
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    fx.service.resume(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    assert!(fx.service.engine_running());
}

#[test]
fn unreadable_engine_state_fails_on_restart() {
    let fx = Fixture::new();
    let id = fx.start(10);
    let hash = fx.hash(id);
    fx.service.shutdown();
    fs::write(
        fx.root().join(".state").join(format!("{hash}.torrent")),
        b"not a torrent",
    )
    .unwrap();
    let fx = fx.restart();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::BadState));
}

#[test]
fn a_download_the_engine_forgot_fails_as_lost() {
    let fx = Fixture::new();
    let id = fx.start(11);
    let hash = fx.hash(id);
    fx.service.shutdown();
    for ext in ["state", "torrent"] {
        fs::remove_file(fx.root().join(".state").join(format!("{hash}.{ext}"))).unwrap();
    }
    let fx = fx.restart();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::Lost));
    assert!(
        fx.launcher
            .current
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|e| e.stats().is_empty()),
        "not added again"
    );
}

#[test]
fn a_start_cut_short_before_the_engine_got_it_finishes() {
    let fx = Fixture::new();
    // A start creates the engine root before it records the download.
    fs::create_dir(fx.manga()).unwrap();
    platform::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .create(fx.root())
        .unwrap();
    let m = metainfo(12);
    let hash = m.info_hashes.primary();
    let files = new_files(&m, &[0]).unwrap();
    let added = fx
        .store
        .download_add(
            &NewDownload {
                info_hash: hash,
                kind: MediaKind::Manga,
                name: "Example Manga".into(),
                source: DownloadSource::Torrent(m.to_torrent()),
                feed: None,
                release_title: "Example Manga v01".into(),
                target: None,
                work: None,
                work_title: None,
                added_at: Timestamp::from_millis(1),
                purpose: DownloadPurpose::Download,
            },
            files,
        )
        .unwrap();
    let fx = fx.restart();
    let d = fx.stored(added.id);
    assert_eq!(d.state, DownloadState::Downloading);
    let stats = fx.launcher.engine().stats();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].selected_bytes, 3 * PIECE as u64, "its selection");
}

#[test]
fn a_removal_cut_short_finishes_on_the_next_start() {
    let fx = Fixture::new();
    let id = fx.start(13);
    let hash = fx.hash(id);
    fx.service.shutdown();
    fx.store.download_remove(id, false).unwrap();
    let fx = fx.restart();
    assert!(fx.store.download(id).unwrap().is_none(), "purged");
    assert!(!fx.root().join(hash.to_string()).exists());
    assert!(!fx.service.engine_running());
}

/// A database that lost a download, or could not read it, must not cost
/// the user its files: the engine's torrent is kept, paused, and shown.
#[test]
fn a_torrent_no_download_names_is_kept_paused_and_shown() {
    let fx = Fixture::new();
    let kept = fx.start(14);
    let stray = fx.start(15);
    let stray_hash = fx.hash(stray);
    fx.launcher
        .engine()
        .set_have(stray_hash, PIECE as u64)
        .unwrap();
    fx.service.shutdown();
    // The database lost it, the engine did not.
    fx.store.download_remove(stray, false).unwrap();
    fx.store.download_purge(stray).unwrap();
    let fx = fx.restart();
    let stats = fx.launcher.engine().stats();
    let engine_state = |hash: InfoHash| {
        stats
            .iter()
            .find(|s| s.info_hash == hash)
            .map(|s| s.state.clone())
    };
    assert_eq!(
        engine_state(stray_hash),
        Some(TorrentState::Paused),
        "kept, paused"
    );
    assert_eq!(engine_state(fx.hash(kept)), Some(TorrentState::Downloading));
    assert!(
        fx.root().join(stray_hash.to_string()).is_dir(),
        "its files stay"
    );
    assert_eq!(fx.service.strays(), vec![stray_hash], "and it is shown");
    // Still there, and still shown, on the start after.
    let fx = fx.restart();
    assert!(fx.root().join(stray_hash.to_string()).is_dir());
    assert_eq!(fx.service.strays(), vec![stray_hash]);
}

/// The owner's test run: a download paused, so with the engine stopped,
/// then removed. The removal starts the engine, which finds the torrent
/// of a download already dropped from the rows: it is the removal's to
/// delete, not a stray to keep.
#[test]
fn removing_a_paused_download_deletes_it_and_leaves_no_stray() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let id = fx.start(18);
    let hash = fx.hash(id);
    fx.service.pause(id).unwrap();
    assert!(!fx.service.engine_running(), "nothing needs the engine");
    fx.service.remove(id, false).unwrap();
    assert!(fx.store.download(id).unwrap().is_none(), "purged");
    assert!(!fx.root().join(hash.to_string()).exists(), "its files went");
    assert_eq!(fx.service.strays(), Vec::<InfoHash>::new());
    let fx = fx.restart();
    assert_eq!(fx.service.strays(), Vec::<InfoHash>::new());
}

#[test]
fn a_download_still_placing_runs_the_hook_again_on_restart() {
    let fx = Fixture::new();
    let id = fx.start(16);
    fx.write_files(id);
    fx.launcher.engine().complete(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Placing);
    let fx = fx.restart();
    assert_eq!(*fx.recorder.complete.lock().unwrap(), vec![id]);
    assert!(fx.service.engine_running(), "it seeds meanwhile");
    assert_eq!(fx.stored(id).state, DownloadState::Placing);
}

#[test]
fn bytes_sent_add_up_across_runs() {
    let fx = Fixture::new();
    let id = fx.start(17);
    fx.launcher.engine().add_uploaded(fx.hash(id), 100).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).uploaded, 100);
    let fx = fx.restart();
    fx.launcher.engine().add_uploaded(fx.hash(id), 50).unwrap();
    fx.clock.advance(WRITE_INTERVAL);
    fx.service.pump_now();
    assert_eq!(
        fx.stored(id).uploaded,
        150,
        "the engine's total, kept over the restart"
    );
}

#[test]
fn an_engine_failure_is_kept_but_shown_in_our_words_and_stops_the_engine() {
    let fx = Fixture::new();
    let id = fx.start(18);
    let engine = fx.launcher.engine();
    engine
        .fail(fx.hash(id), Failure::Engine("write failed".into()))
        .unwrap();
    fx.service.pump_now();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(
        reason(&d),
        Some(FailureReason::Engine("write failed".into()))
    );
    assert!(!fx.service.engine_running());
    // The engine's words stay in the database, never on screen.
    let message = reason(&d).unwrap().message(&english());
    assert_eq!(message, "The download engine stopped it.");
}

#[test]
fn no_space_refuses_the_start_in_our_own_words_and_keeps_nothing() {
    let fx = Fixture::new();
    *fx.launcher.fail_next_call.lock().unwrap() = Some(EngineError::NoSpace {
        needed: 5 * 1024 * 1024 * 1024,
        available: 3 * 1024 * 1024 * 1024 / 2,
    });
    let m = metainfo(19);
    let err = fx
        .service
        .start(StartRequest {
            source: Source::Torrent(m.clone()),
            metainfo: m,
            selected: vec![0],
            work: None,
            local_work: None,
            work_title: None,
            feed: None,
            release_title: "Example Manga v01".into(),
            purpose: DownloadPurpose::Download,
            anime: BTreeMap::new(),
            entries: BTreeMap::new(),
        })
        .unwrap_err();
    assert!(
        matches!(err, DownloadError::NoSpace { needed, .. } if needed == 5 << 30),
        "{err:?}"
    );
    assert!(fx.store.downloads().unwrap().is_empty(), "nothing kept");
    assert!(!fx.service.engine_running());

    let en = err.message(&english());
    assert_eq!(
        en,
        "Not enough free space: it needs 5.0 GiB and 1.5 GiB is free, and 1.0 GiB must stay free."
    );
    let es = err.message(&I18n::new("es"));
    assert!(es.starts_with("No hay espacio libre suficiente"), "{es}");
    assert!(es.contains("5.0 GiB") && es.contains("1.5 GiB"), "{es}");
    assert!(
        !FailureReason::NoSpace.message(&I18n::new("es")).is_empty()
            && FailureReason::NoSpace.message(&english()) != "download-failed-no-space"
    );
}

#[test]
fn a_source_and_metadata_that_disagree_are_refused() {
    let fx = Fixture::new();
    let err = fx
        .service
        .start(StartRequest {
            source: Source::Torrent(metainfo(20)),
            metainfo: metainfo(21),
            selected: vec![0],
            work: None,
            local_work: None,
            work_title: None,
            feed: None,
            release_title: "Example Manga".into(),
            purpose: DownloadPurpose::Download,
            anime: BTreeMap::new(),
            entries: BTreeMap::new(),
        })
        .unwrap_err();
    assert!(matches!(err, DownloadError::Mismatch), "{err:?}");
    let m = metainfo(22);
    for selected in [vec![], vec![9]] {
        let err = fx
            .service
            .start(StartRequest {
                source: Source::Torrent(m.clone()),
                metainfo: m.clone(),
                selected,
                work: None,
                local_work: None,
                work_title: None,
                feed: None,
                release_title: "Example Manga".into(),
                purpose: DownloadPurpose::Download,
                anime: BTreeMap::new(),
                entries: BTreeMap::new(),
            })
            .unwrap_err();
        assert!(matches!(err, DownloadError::InvalidSelection), "{err:?}");
    }
    assert_eq!(fx.launches(), 0);
}

#[test]
fn the_same_torrent_twice_is_one_download() {
    let fx = Fixture::new();
    let id = fx.start(23);
    let m = metainfo(23);
    let err = fx
        .service
        .start(StartRequest {
            source: Source::Torrent(m.clone()),
            metainfo: m,
            selected: vec![0],
            work: None,
            local_work: None,
            work_title: None,
            feed: None,
            release_title: "Example Manga".into(),
            purpose: DownloadPurpose::Download,
            anime: BTreeMap::new(),
            entries: BTreeMap::new(),
        })
        .unwrap_err();
    assert!(matches!(err, DownloadError::AlreadyAdded(found) if found == id));
}

#[test]
fn an_engine_that_cannot_start_leaves_the_downloads_as_they_were() {
    let fx = Fixture::new();
    let id = fx.start(24);
    fx.service.shutdown();
    let dir_store = (fx.dir, fx.store);
    let fx = Fixture::on(dir_store.0, dir_store.1);
    *fx.launcher.fail_launch.lock().unwrap() = Some(EngineError::UnsafeRoot("not ours"));
    fx.service.reconcile().unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    assert!(matches!(
        fx.service.engine_error(),
        Some(EngineError::UnsafeRoot(_))
    ));
    fx.service.pause(id).unwrap();
    fx.service.resume(id).unwrap();
    assert!(fx.service.engine_error().is_none(), "it started this time");
}

#[test]
fn a_torrent_link_is_fetched_through_the_feed_that_returned_it() {
    let url = "https://feed.example.test/dl/1.torrent";
    let bytes = torrent_bytes("Example Manga", &[("Example Manga v01.cbz", PIECE)], 30);
    let other = torrent_bytes("Another Example", &[("Another Example v01.cbz", PIECE)], 31);
    let mine = FakeFeed::new("feed-a", "Feed A");
    mine.put_torrent(url, TorrentFile::Bytes(bytes.clone()));
    let theirs = FakeFeed::new("feed-b", "Feed B");
    theirs.put_torrent(url, TorrentFile::Bytes(other));
    let feeds: Vec<Arc<dyn Feed>> = vec![Arc::new(theirs), Arc::new(mine)];

    let pick = Pick::of(&torrent_release("feed-a", "Example Manga v01", url));
    assert_eq!(pick.feed, "feed-a");
    let Source::Torrent(got) = fetch_source(&pick, &feeds).unwrap() else {
        panic!("a torrent");
    };
    assert_eq!(got, Metainfo::from_torrent(&bytes).unwrap());

    let gone = Pick::of(&torrent_release("feed-c", "Example Manga v01", url));
    assert!(matches!(
        fetch_source(&gone, &feeds),
        Err(DownloadError::FeedGone)
    ));
    let off: Vec<Arc<dyn Feed>> = vec![Arc::new(FakeFeed::new("feed-a", "Feed A").disabled())];
    assert!(matches!(
        fetch_source(&pick, &off),
        Err(DownloadError::FeedGone)
    ));
    let msg = DownloadError::FeedGone.message(&english());
    assert!(msg.contains("feed"), "{msg}");
}

#[test]
fn a_magnet_pick_needs_no_feed() {
    let release = sources::fake::release("feed-a", "Example Manga v01", 7);
    let pick = Pick::of(&release);
    assert!(matches!(fetch_source(&pick, &[]), Ok(Source::Magnet(_))));
}

#[test]
fn a_magnet_download_keeps_its_link_and_its_metadata() {
    let fx = Fixture::new();
    let m = metainfo(25);
    let magnet =
        domain::magnet::Magnet::parse(&format!("magnet:?xt=urn:btih:{}", m.info_hashes.primary()))
            .unwrap();
    let id = fx
        .service
        .start(StartRequest {
            source: Source::Magnet(magnet),
            metainfo: m,
            selected: vec![1],
            work: None,
            local_work: None,
            work_title: None,
            feed: Some("feed-example".into()),
            release_title: "Example Manga v02".into(),
            purpose: DownloadPurpose::Download,
            anime: BTreeMap::new(),
            entries: BTreeMap::new(),
        })
        .unwrap();
    let d = fx.stored(id);
    assert!(d.magnet.is_some());
    assert!(d.has_torrent);
    assert_eq!(d.state, DownloadState::Downloading);
    assert_eq!(d.kind, MediaKind::Manga);
    assert!(d.target.is_none());
}

#[test]
fn stored_reasons_read_back() {
    for r in [
        FailureReason::FolderMissing,
        FailureReason::BadState,
        FailureReason::Lost,
        FailureReason::NoSpace,
        FailureReason::FilesMissing,
        FailureReason::Engine("a piece failed its check".into()),
    ] {
        assert_eq!(FailureReason::from_stored(&r.to_stored()), r);
    }
    assert_eq!(
        FailureReason::from_stored("reason:unknown-code"),
        FailureReason::Engine("reason:unknown-code".into())
    );
    for lang in ["en", "es"] {
        let i18n = I18n::new(lang);
        for r in [
            FailureReason::FolderMissing,
            FailureReason::BadState,
            FailureReason::Lost,
            FailureReason::NoSpace,
            FailureReason::FilesMissing,
        ] {
            let text = r.message(&i18n);
            assert!(!text.starts_with("download-"), "{lang}: {text}");
        }
    }
}

#[test]
fn engine_states_map_to_download_states() {
    use DownloadState as D;
    use TorrentState as T;
    let missing = T::Failed(Failure::FolderMissing);
    assert_eq!(
        next_state(D::Queued, &T::Downloading),
        Some((D::Downloading, None))
    );
    assert_eq!(next_state(D::Downloading, &T::Downloading), None);
    assert_eq!(
        next_state(D::Downloading, &T::Checking),
        Some((D::Verifying, None))
    );
    assert_eq!(
        next_state(D::Verifying, &T::Seeding),
        Some((D::Placing, None))
    );
    assert_eq!(
        next_state(D::Downloading, &T::Paused),
        None,
        "the user's word"
    );
    assert_eq!(
        next_state(D::Paused, &T::Downloading),
        None,
        "the user's word"
    );
    assert_eq!(
        next_state(D::Placing, &T::Checking),
        None,
        "complete stays complete"
    );
    for complete in [D::Placing, D::Seeding] {
        assert_eq!(
            next_state(complete, &T::Downloading),
            Some((D::Failed, Some(FailureReason::FilesMissing))),
            "a complete download is not downloaded again"
        );
    }
    assert_eq!(
        next_state(D::Paused, &missing),
        Some((D::Failed, Some(FailureReason::FolderMissing)))
    );
    assert_eq!(
        next_state(D::Seeding, &missing),
        Some((D::Failed, Some(FailureReason::FolderMissing)))
    );
    for end in [D::Done, D::Failed, D::Removed] {
        assert_eq!(next_state(end, &missing), None);
        assert_eq!(next_state(end, &T::Downloading), None);
    }
    assert!(!needs_engine(D::Paused) && !needs_engine(D::Failed) && !needs_engine(D::Done));
    assert!(needs_engine(D::Seeding) && needs_engine(D::Placing) && needs_engine(D::Queued));
}

#[test]
fn an_engine_done_seeding_maps_by_how_far_the_download_got() {
    use DownloadState as D;
    use TorrentState as T;
    for end in [SeedEnd::Ratio, SeedEnd::Time, SeedEnd::Stopped] {
        let finished = T::Finished(end);
        for receiving in [D::Metadata, D::Queued, D::Downloading, D::Verifying] {
            assert_eq!(
                next_state(receiving, &finished),
                Some((D::Placing, None)),
                "every file was received"
            );
        }
        assert_eq!(
            next_state(D::Placing, &finished),
            None,
            "placement moves it on"
        );
        assert_eq!(next_state(D::Seeding, &finished), Some((D::Done, None)));
        for stays in [D::Paused, D::Done, D::Failed, D::Removed] {
            assert_eq!(next_state(stays, &finished), None);
        }
    }
}

/// Moves a complete download to `seeding` behind the service's back, as
/// placement (PR 12) will, and starts the app again.
pub(crate) fn seeding_download(fx: Fixture, seed: u8) -> (Fixture, DownloadId) {
    let id = complete_download(&fx, seed);
    fx.service.shutdown();
    fx.store.download_set_library_root(id, &fx.manga()).unwrap();
    fx.store
        .download_set_state(id, DownloadState::Seeding, None, Timestamp::from_millis(2))
        .unwrap();
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    (fx, id)
}

#[test]
fn a_download_done_seeding_is_done_and_leaves_the_engine() {
    let (fx, id) = seeding_download(Fixture::new(), 70);
    assert!(fx.service.engine_running(), "it seeds");
    let hash = fx.hash(id);
    fx.launcher.engine().stop_seeding(hash).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert!(
        !fx.root().join(hash.to_string()).exists(),
        "engine copy gone"
    );
    assert!(!fx.service.engine_running(), "nothing left to do");
}

#[test]
fn stopping_seeding_makes_it_done_at_once_and_drops_the_engine_copy() {
    let (fx, id) = seeding_download(Fixture::new(), 75);
    let hash = fx.hash(id);
    fx.service.stop_seeding(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    let row = fx.service.rows().remove(0);
    assert_eq!(row.download.state, DownloadState::Done);
    assert_eq!(row.live, None, "no engine numbers on a done download");
    assert!(
        !fx.root().join(hash.to_string()).exists(),
        "engine copy gone"
    );
    assert!(!fx.service.engine_running(), "nothing left to do");
    assert!(
        matches!(fx.service.stop_seeding(id), Err(DownloadError::NotPausable)),
        "only a seeding download"
    );
}

#[test]
fn a_link_conflict_shows_until_the_user_keeps_the_link() {
    let (fx, id) = seeding_download(Fixture::new(), 76);
    assert!(!fx.service.rows()[0].download.link_conflict);
    let lists = fx.recorder.lists.lock().unwrap().len();
    fx.service.note_conflict(id);
    assert!(fx.service.rows()[0].download.link_conflict);
    assert!(
        fx.recorder.lists.lock().unwrap().len() > lists,
        "the screens hear of it"
    );
    fx.service.keep_link(id).unwrap();
    assert!(!fx.service.rows()[0].download.link_conflict);
    assert!(matches!(
        fx.service.keep_link(DownloadId::from_raw(9999)),
        Err(DownloadError::NotFound)
    ));
}

/// A conflicted download whose files went into a work linked to the
/// tracker's entry 9, while it was picked for entry 4242.
fn conflicted(seed: u8) -> (Fixture, DownloadId, WorkId, TrackerKey) {
    use domain::library::{ChapterFile, ContentHash, ScannedChapter, ScannedLibrary, ScannedWork};
    let (fx, id) = seeding_download(Fixture::new(), seed);
    fx.store
        .upsert_library(
            ScannedLibrary {
                folder: fx.manga(),
                works: vec![ScannedWork {
                    path: PathBuf::from("Example Manga"),
                    title: "Example Manga".into(),
                    kind: MediaKind::Manga,
                    chapters: vec![ScannedChapter {
                        volume: Number::whole(1),
                        number: Number::whole(1),
                        title: None,
                        file: ChapterFile {
                            path: PathBuf::from("Example Manga/Example Manga v01.cbz"),
                            size: 10,
                            modified: Timestamp::from_millis(1),
                            hash: ContentHash::from_bytes([seed; 32]),
                        },
                        video: None,
                    }],
                }],
            },
            Timestamp::from_millis(3),
        )
        .unwrap();
    let work = fx.store.works(None).unwrap()[0].id;
    fx.store.download_set_work(id, work).unwrap();
    let tracker = TrackerKey::new("example-tracker").unwrap();
    fx.store
        .set_link(domain::tracker::TrackerLink {
            work,
            tracker: tracker.clone(),
            remote_id: convert::to_domain_remote(RemoteId(9)),
            status: Some(domain::tracker::ListStatus::Current),
            score: None,
            remote_progress: Some(3),
            synced_at: None,
        })
        .unwrap();
    fx.service.note_conflict(id);
    (fx, id, work, tracker)
}

#[test]
fn a_link_conflict_can_link_the_work_to_the_picked_entry() {
    let (fx, id, work, tracker) = conflicted(78);
    // Through the trait the Downloads screen calls.
    let control: &dyn DownloadControl = &*fx.service;
    control.settle_link(id, LinkChoice::Picked).unwrap();
    let link = fx.store.link(work, &tracker).unwrap().expect("linked");
    assert_eq!(link.remote_id, convert::to_domain_remote(RemoteId(4242)));
    assert_eq!(
        (link.status, link.remote_progress),
        (None, None),
        "the old entry's state does not carry over"
    );
    assert!(!fx.stored(id).link_conflict);
    assert_eq!(
        fx.recorder.links.load(Ordering::SeqCst),
        1,
        "library read again"
    );
}

#[test]
fn a_link_conflict_can_unlink_the_work_or_keep_it() {
    let (fx, id, work, tracker) = conflicted(79);
    fx.service.settle_link(id, LinkChoice::Keep).unwrap();
    assert_eq!(
        fx.store.link(work, &tracker).unwrap().map(|l| l.remote_id),
        Some(convert::to_domain_remote(RemoteId(9))),
        "kept"
    );
    assert!(!fx.stored(id).link_conflict);
    assert_eq!(
        fx.recorder.links.load(Ordering::SeqCst),
        0,
        "nothing changed"
    );
    fx.service.note_conflict(id);
    fx.service.settle_link(id, LinkChoice::Unlink).unwrap();
    assert_eq!(fx.store.link(work, &tracker).unwrap(), None);
    assert!(
        fx.store.auto_link_off(&tracker).unwrap().contains(&work),
        "sync does not link it again by title"
    );
    assert!(!fx.stored(id).link_conflict);
    assert_eq!(fx.recorder.links.load(Ordering::SeqCst), 1);
    // Without a work there is nothing to link.
    let (fx, other) = seeding_download(Fixture::new(), 80);
    fx.service.note_conflict(other);
    assert!(matches!(
        fx.service.settle_link(other, LinkChoice::Picked),
        Err(DownloadError::NotFound)
    ));
    assert!(fx.stored(other).link_conflict, "still shown");
}

/// Placement does not run again for a placed download, so the conflict
/// it found is kept with the download, and so is the user's answer.
#[test]
fn a_link_conflict_is_still_shown_after_a_restart_until_kept() {
    let (fx, id) = seeding_download(Fixture::new(), 77);
    fx.service.note_conflict(id);
    assert!(fx.stored(id).link_conflict, "stored");
    let fx = fx.restart();
    assert!(fx.service.rows()[0].download.link_conflict, "shown again");
    fx.service.keep_link(id).unwrap();
    assert!(!fx.stored(id).link_conflict);
    let fx = fx.restart();
    assert!(
        !fx.service.rows()[0].download.link_conflict,
        "kept for good"
    );
}

#[test]
fn a_moved_engine_root_is_told_to_the_hooks() {
    let fx = Fixture::new();
    let other = fx.dir.path().join("Other").join(".engine");
    assert!(fx.service.set_engine_root(other.clone()).is_err());
    assert!(
        fx.recorder.moved.lock().unwrap().is_empty(),
        "a refused move tells nothing"
    );
    fx.service.reconcile().unwrap();
    fx.service.set_engine_root(other.clone()).unwrap();
    assert_eq!(*fx.recorder.moved.lock().unwrap(), [other]);
}

/// A new downloads folder takes the downloads started after it, and only
/// once nothing lives in the old engine root (ADR 0020).
#[test]
fn the_engine_root_moves_only_while_nothing_uses_it() {
    let fx = Fixture::new();
    let other = fx.dir.path().join("Other").join(".engine");
    assert!(
        matches!(
            fx.service.set_engine_root(other.clone()),
            Err(DownloadError::RootInUse)
        ),
        "not before the downloads are loaded"
    );
    fx.service.reconcile().unwrap();
    let (fx, id) = seeding_download(fx, 73);
    assert!(matches!(
        fx.service.set_engine_root(other.clone()),
        Err(DownloadError::RootInUse)
    ));
    assert_eq!(fx.service.engine_root(), fx.root(), "unchanged");
    let hash = fx.hash(id);
    fx.launcher.engine().stop_seeding(hash).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    fx.service.set_engine_root(other.clone()).unwrap();
    assert_eq!(fx.service.engine_root(), other);

    let next = fx.start(74);
    assert!(
        other.join(fx.hash(next).to_string()).is_dir(),
        "the new download is in the new root"
    );
    assert!(
        matches!(
            fx.service.set_engine_root(fx.root()),
            Err(DownloadError::RootInUse)
        ),
        "and holds it there"
    );
}

/// The caps the service reports are the ones the engine applies, raised
/// to the smallest that works, whether or not the engine runs.
#[test]
fn the_service_reports_raised_caps() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let low = NetworkSettings {
        rate_limits: torrent::RateLimits::from_bytes_per_second(1024, 0),
        ..NetworkSettings::default()
    };
    fx.service.set_network(low.clone()).unwrap();
    let raised = torrent::RateLimits::from_bytes_per_second(torrent::MIN_RATE_LIMIT, 0);
    assert_eq!(fx.service.network().rate_limits, raised, "stopped");
    let (fx, _) = seeding_download(fx, 75);
    fx.service.set_network(low).unwrap();
    assert!(fx.service.engine_running());
    assert_eq!(fx.service.network().rate_limits, raised, "running");
    assert_eq!(fx.launcher.engine().network().rate_limits, raised);
}

/// A paused or failed download keeps its files in the engine root, with
/// the engine stopped: the root stays where it is.
#[test]
fn a_paused_or_failed_download_holds_the_engine_root() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let other = fx.dir.path().join("Other").join(".engine");
    let id = fx.start(77);
    fx.service.pause(id).unwrap();
    assert!(!fx.service.engine_running(), "nothing needs it");
    assert!(matches!(
        fx.service.set_engine_root(other.clone()),
        Err(DownloadError::RootInUse)
    ));
    fs::remove_dir_all(fx.root().join(fx.hash(id).to_string())).unwrap();
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Failed);
    assert!(!fx.service.engine_running());
    assert!(matches!(
        fx.service.set_engine_root(other),
        Err(DownloadError::RootInUse)
    ));
    assert_eq!(fx.service.engine_root(), fx.root(), "unchanged");
}

/// Settings the running engine refused are not the ones the next engine
/// starts with: that one would fail to start the same way.
#[test]
fn network_settings_the_engine_refuses_are_not_kept() {
    let (fx, id) = seeding_download(Fixture::new(), 76);
    let refused = NetworkSettings {
        dht: true,
        ..NetworkSettings::default()
    };
    fx.launcher.engine().fail_next(EngineError::Cancelled);
    assert!(fx.service.set_network(refused).is_err());
    assert!(!fx.service.network().dht, "the running engine's");
    let hash = fx.hash(id);
    fx.launcher.engine().stop_seeding(hash).unwrap();
    fx.service.pump_now();
    assert!(!fx.service.engine_running());
    assert!(
        !fx.service.network().dht,
        "the next engine starts with the settings that worked"
    );
}

#[test]
fn a_done_download_still_in_the_engine_leaves_it_on_the_next_start() {
    let (fx, id) = seeding_download(Fixture::new(), 71);
    let hash = fx.hash(id);
    fx.launcher.engine().stop_seeding(hash).unwrap();
    // The app stops before it hears of it, and the row is marked done
    // as if the removal had failed.
    fx.service.shutdown();
    fx.store
        .download_set_state(id, DownloadState::Done, None, Timestamp::from_millis(3))
        .unwrap();
    let fx = fx.restart();
    // Something else needs the engine.
    let other = fx.start(72);
    assert!(fx.service.engine_running());
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert!(!fx.root().join(hash.to_string()).exists());
    assert!(
        fx.launcher
            .engine()
            .stats()
            .iter()
            .all(|s| s.info_hash != hash)
    );
    assert_eq!(fx.stored(other).state, DownloadState::Downloading);
}

#[test]
fn bytes_sent_are_the_engines_total_and_never_go_backwards() {
    let fx = Fixture::new();
    let id = fx.start(73);
    let hash = fx.hash(id);
    fx.launcher.engine().add_uploaded(hash, 100).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).uploaded, 100);
    // The same total reported again, as on every report, is not added.
    for _ in 0..5 {
        fx.clock.advance(WRITE_INTERVAL);
        fx.service.pump_now();
    }
    assert_eq!(fx.stored(id).uploaded, 100, "not counted twice");
    // A stored count above the engine's, as from before it kept one,
    // stays.
    fx.service.shutdown();
    fx.store.download_record_transfer(id, 0, 500).unwrap();
    let fx = fx.restart();
    fx.launcher.engine().add_uploaded(hash, 50).unwrap();
    fx.clock.advance(WRITE_INTERVAL);
    fx.service.pump_now();
    assert_eq!(fx.stored(id).uploaded, 500);
    fx.service.shutdown();
    assert_eq!(fx.stored(id).uploaded, 500);
}

#[test]
fn sizes_read_as_people_write_them() {
    assert_eq!(size_text(0), "0 B");
    assert_eq!(size_text(1023), "1023 B");
    assert_eq!(size_text(1536), "1.5 KiB");
    assert_eq!(size_text(FREE_SPACE_MARGIN), "1.0 GiB");
}

#[test]
fn names_are_cleaned_and_never_empty() {
    assert_eq!(
        display_text("Example\u{202e} Manga\n v01", "x"),
        "Example Manga v01"
    );
    assert_eq!(display_text("\u{200b}  ", "fallback"), "fallback");
}

/// Placement is not here yet: a removal that must delete library files
/// waits for it, and is not purged.
#[test]
fn a_removal_that_must_delete_placed_files_waits_for_placement() {
    let fx = Fixture::new();
    let id = fx.start(26);
    fx.store
        .download_intend_placement(id, 0, Path::new("Example Manga/Example Manga v01.cbz"))
        .unwrap();
    fx.service.remove(id, true).unwrap();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Removed);
    assert!(d.delete_library_copy);
    assert!(
        !fx.root().join(d.info_hash.to_string()).exists(),
        "engine copy gone"
    );
    assert!(!fx.service.engine_running());
}

#[test]
fn bytes_sent_add_up_when_the_engine_stops_and_starts_in_one_run() {
    let fx = Fixture::new();
    let id = fx.start(27);
    fx.launcher.engine().add_uploaded(fx.hash(id), 100).unwrap();
    fx.service.pump_now();
    fx.service.pause(id).unwrap();
    assert!(!fx.service.engine_running());
    fx.service.resume(id).unwrap();
    fx.launcher.engine().add_uploaded(fx.hash(id), 50).unwrap();
    fx.clock.advance(WRITE_INTERVAL);
    fx.service.pump_now();
    assert_eq!(fx.stored(id).uploaded, 150);
}

/// The engine removes every torrent no download names when it starts:
/// a start before the downloads were loaded must not take the others for
/// strays.
#[test]
fn a_start_before_the_downloads_are_loaded_keeps_the_others() {
    let fx = Fixture::new();
    let first = fx.start(40);
    let hash = fx.hash(first);
    fx.service.shutdown();
    let Fixture { dir, store, .. } = fx;
    // A new app start, with no reconcile yet.
    let fx = Fixture::on(dir, store);
    let second = fx.start(41);
    assert!(fx.root().join(hash.to_string()).is_dir(), "its files stay");
    let engine = fx.launcher.engine();
    assert!(
        engine.stats().iter().any(|s| s.info_hash == hash),
        "still in the engine"
    );
    assert_eq!(fx.stored(first).state, DownloadState::Downloading);
    assert_eq!(fx.stored(second).state, DownloadState::Downloading);
    let ids: Vec<DownloadId> = fx.service.rows().iter().map(|r| r.download.id).collect();
    assert_eq!(ids, vec![first, second], "both are followed");
}

fn request(seed: u8) -> StartRequest {
    let m = metainfo(seed);
    StartRequest {
        source: Source::Torrent(m.clone()),
        metainfo: m,
        selected: vec![0],
        work: None,
        local_work: None,
        work_title: None,
        feed: None,
        release_title: "Example Manga".into(),
        purpose: DownloadPurpose::Download,
        anime: BTreeMap::new(),
        entries: BTreeMap::new(),
    }
}

#[test]
fn a_missing_downloads_folder_starts_no_engine_and_fails_nothing() {
    let fx = Fixture::new();
    let id = fx.start(42);
    fx.service.shutdown();
    fx.unmount();
    let fx = fx.restart();
    assert_eq!(fx.launches(), 0, "no engine on a missing folder");
    assert!(!fx.manga().exists(), "the downloads folder is not created");
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Downloading, "not failed");
    assert_eq!(d.error, None);
    let rows = fx.service.rows();
    assert_eq!(rows[0].held, Some(FailureReason::FolderUnavailable));
    assert!(fx.service.folder_unavailable());

    let err = fx.service.start(request(43)).unwrap_err();
    assert!(matches!(err, DownloadError::FolderUnavailable), "{err:?}");
    assert_eq!(fx.store.downloads().unwrap().len(), 1, "nothing kept");
    assert!(!fx.manga().exists());
    for lang in ["en", "es"] {
        let i18n = I18n::new(lang);
        for text in [
            err.message(&i18n),
            FailureReason::FolderUnavailable.message(&i18n),
        ] {
            assert!(!text.starts_with("download-"), "{lang}: {text}");
        }
    }

    // Still waiting on the next start, then back once the disk is.
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    fx.remount();
    let fx = fx.restart();
    assert_eq!(fx.launches(), 1);
    assert!(fx.service.engine_running());
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    assert_eq!(fx.service.rows()[0].held, None);
    assert!(!fx.service.folder_unavailable());
}

/// An unmounted disk often leaves its mount point behind, empty.
#[test]
fn an_empty_downloads_folder_without_the_engine_root_is_unavailable() {
    let fx = Fixture::new();
    let id = fx.start(44);
    fx.service.shutdown();
    fx.unmount();
    fs::create_dir(fx.manga()).unwrap();
    let fx = fx.restart();
    assert_eq!(fx.launches(), 0);
    assert!(!fx.root().exists(), "the engine root is not created");
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    assert_eq!(
        fx.service.rows()[0].held,
        Some(FailureReason::FolderUnavailable)
    );
}

#[test]
fn a_paused_download_cannot_resume_while_the_folder_is_missing() {
    let fx = Fixture::new();
    let id = fx.start(45);
    fx.service.pause(id).unwrap();
    // The folder goes while the app is closed: a running engine holds
    // files in it, which Windows will not let a rename move.
    fx.service.shutdown();
    fx.unmount();
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Paused, "not failed");
    let err = fx.service.resume(id).unwrap_err();
    assert!(matches!(err, DownloadError::FolderUnavailable), "{err:?}");
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    assert_eq!(fx.launches(), 0);
    assert!(!fx.manga().exists());
    fx.remount();
    fx.service.resume(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
}

/// Removing needs no engine when its root is not there; the files left
/// on the disk go when it is back.
#[test]
fn a_download_removed_while_the_folder_is_missing_is_cleaned_up_later() {
    let fx = Fixture::new();
    let id = fx.start(46);
    let hash = fx.hash(id);
    fx.service.shutdown();
    fx.unmount();
    let fx = fx.restart();
    fx.service.remove(id, false).unwrap();
    assert_eq!(
        fx.stored(id).state,
        DownloadState::Removed,
        "kept until its engine copy can go"
    );
    assert!(fx.service.rows().is_empty(), "and no longer shown");
    assert_eq!(fx.launches(), 0);
    assert!(!fx.manga().exists());
    fx.remount();
    let fx = fx.restart();
    assert!(fx.store.download(id).unwrap().is_none(), "purged");
    assert!(!fx.root().join(hash.to_string()).exists(), "its files went");
    assert_eq!(fx.service.strays(), Vec::<InfoHash>::new());
}

/// A complete download, as the engine leaves it on disk, and placing.
pub(crate) fn complete_download(fx: &Fixture, seed: u8) -> DownloadId {
    let id = fx.start(seed);
    fx.write_files(id);
    fx.launcher.engine().complete(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Placing);
    id
}

#[test]
fn a_complete_download_whose_file_was_deleted_fails_and_is_not_downloaded_again() {
    let fx = Fixture::new();
    let id = complete_download(&fx, 50);
    let kept = complete_download(&fx, 51);
    fx.service.shutdown();
    fs::remove_file(fx.first_file(id)).unwrap();
    let fx = fx.restart();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::FilesMissing));
    assert_eq!(fx.stored(kept).state, DownloadState::Placing, "intact");
    let engine = fx.launcher.engine();
    let hash = fx.hash(id);
    assert!(
        engine
            .stats()
            .iter()
            .any(|s| s.info_hash == hash && s.state == TorrentState::Paused),
        "stopped in the engine"
    );
    assert_eq!(
        *fx.recorder.complete.lock().unwrap(),
        vec![kept],
        "no placement for it"
    );
    let message = reason(&d).unwrap().message(&english());
    assert!(message.contains("not downloaded again"), "{message}");
}

#[test]
fn a_complete_download_whose_file_was_cut_short_fails() {
    let fx = Fixture::new();
    let id = complete_download(&fx, 52);
    fx.service.shutdown();
    let file = fx.first_file(id);
    let size = fs::metadata(&file).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(size - 1)
        .unwrap();
    let fx = fx.restart();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::FilesMissing));
    assert!(!fx.service.engine_running(), "nothing left for it to do");
}

/// What the file check cannot see, the engine's own check can: pieces
/// it finds missing on a complete download.
#[test]
fn a_complete_download_the_engine_starts_downloading_again_fails() {
    let fx = Fixture::new();
    let id = complete_download(&fx, 53);
    let engine = fx.launcher.engine();
    engine.set_have(fx.hash(id), PIECE as u64).unwrap();
    fx.service.pump_now();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Failed);
    assert_eq!(reason(&d), Some(FailureReason::FilesMissing));
}

/// What the service logs while `f` runs on this thread, at every level.
fn logged(f: impl FnOnce()) -> String {
    use tracing_subscriber::layer::SubscriberExt as _;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("trace"))
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish()
        .with(tracing_subscriber::filter::LevelFilter::TRACE);
    tracing::subscriber::with_default(subscriber, f);
    String::from_utf8(sink.0.lock().unwrap().clone()).unwrap()
}

/// The engine's own words can quote a torrent's file names or a
/// tracker's address: they stay out of the log.
#[test]
fn the_engines_own_words_never_reach_the_log() {
    let words = "FICTIONAL /srv/example/Example Manga v01.cbz https://tracker.example.test/a?key=1";
    let fx = Fixture::new();
    let id = fx.start(60);
    fx.service.shutdown();
    let Fixture { dir, store, .. } = fx;
    let fx = Fixture::on(dir, store);
    *fx.launcher.fail_launch.lock().unwrap() = Some(EngineError::Engine(words.into()));
    let log = logged(|| fx.service.reconcile().unwrap());
    assert!(log.contains("cannot start the download engine"), "{log}");

    fx.store.download_remove(id, false).unwrap();
    *fx.launcher.fail_next_call.lock().unwrap() = Some(EngineError::Engine(words.into()));
    let log = log + &logged(|| fx.service.reconcile().unwrap());
    assert!(log.contains("cannot finish removing"), "{log}");
    assert!(!log.contains("FICTIONAL"), "{log}");
}

/// A fake engine whose shutdown waits for the test, as the real one
/// can take seconds.
struct SlowStop {
    engine: Arc<FakeEngine>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl Engine for SlowStop {
    fn inspect(
        &self,
        source: Source,
        options: &torrent::InspectOptions,
    ) -> Result<Metainfo, EngineError> {
        self.engine.inspect(source, options)
    }
    fn add(&self, request: AddRequest) -> Result<InfoHash, EngineError> {
        self.engine.add(request)
    }
    fn select(&self, torrent: InfoHash, files: &[usize]) -> Result<(), EngineError> {
        self.engine.select(torrent, files)
    }
    fn pause(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.engine.pause(torrent)
    }
    fn resume(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.engine.resume(torrent)
    }
    fn set_seeding(
        &self,
        torrent: InfoHash,
        limits: Option<torrent::SeedLimits>,
    ) -> Result<(), EngineError> {
        self.engine.set_seeding(torrent, limits)
    }
    fn stop_seeding(&self, torrent: InfoHash) -> Result<(), EngineError> {
        self.engine.stop_seeding(torrent)
    }
    fn remove(
        &self,
        torrent: InfoHash,
        data: RemoveData,
        root: torrent::RootKind,
    ) -> Result<(), EngineError> {
        self.engine.remove(torrent, data, root)
    }
    fn move_to(&self, torrent: InfoHash, to: torrent::RootKind) -> Result<(), EngineError> {
        self.engine.move_to(torrent, to)
    }
    fn stats(&self) -> Vec<Stats> {
        self.engine.stats()
    }
    fn subscribe(&self) -> async_channel::Receiver<Vec<Stats>> {
        self.engine.subscribe()
    }
    fn network(&self) -> NetworkSettings {
        self.engine.network()
    }
    fn set_network(&self, settings: NetworkSettings) -> Result<(), EngineError> {
        self.engine.set_network(settings)
    }
    fn stream(&self, torrent: InfoHash, file: usize) -> Result<torrent::StreamHandle, EngineError> {
        self.engine.stream(torrent, file)
    }
    fn shutdown(&self) {
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        self.engine.shutdown();
        self.stopped.store(true, Ordering::SeqCst);
    }
}

struct SlowLauncher {
    root: PathBuf,
    releases: Mutex<Vec<std::sync::mpsc::Receiver<()>>>,
    last_stopped: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// For each launch, whether the engine before it had stopped.
    before: Mutex<Vec<bool>>,
}

impl Launch for SlowLauncher {
    fn launch(
        &self,
        _: &torrent::Roots,
        _: &NetworkSettings,
    ) -> Result<Arc<dyn Engine>, EngineError> {
        let mut last = self.last_stopped.lock().unwrap();
        let before = last.as_ref().is_none_or(|s| s.load(Ordering::SeqCst));
        self.before.lock().unwrap().push(before);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *last = Some(Arc::clone(&stopped));
        Ok(Arc::new(SlowStop {
            engine: Arc::new(FakeEngine::with_root(&self.root)?),
            release: Mutex::new(self.releases.lock().unwrap().remove(0)),
            stopped,
        }))
    }
}

/// Stopping the engine can take seconds: the call that stops it does not
/// wait, and no other call waits but the one that starts it again,
/// which waits for the stop to end, so two engines never share a root.
#[test]
fn a_slow_engine_stop_holds_up_only_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    let root = dir.path().join("Manga").join(".engine");
    let (first_tx, first_rx) = std::sync::mpsc::channel();
    let (second_tx, second_rx) = std::sync::mpsc::channel();
    let launcher = Arc::new(SlowLauncher {
        root: root.clone(),
        releases: Mutex::new(vec![first_rx, second_rx]),
        last_stopped: Mutex::new(None),
        before: Mutex::new(Vec::new()),
    });
    let mut setup = Setup::new(store, root, Arc::new(|_| {}));
    setup.launcher = Arc::clone(&launcher) as Arc<dyn Launch>;
    let service = DownloadService::new(setup);
    let id = service.start(request(61)).unwrap();

    let started = Instant::now();
    service.pause(id).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the pause did not wait for the stop"
    );
    assert!(!service.engine_running());
    assert_eq!(service.rows().len(), 1, "others are not held up");

    let resuming = {
        let service = Arc::clone(&service);
        std::thread::spawn(move || service.resume(id))
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(!resuming.is_finished(), "the start waits for the stop");
    first_tx.send(()).unwrap();
    resuming.join().unwrap().unwrap();
    assert_eq!(*launcher.before.lock().unwrap(), vec![true, true]);

    second_tx.send(()).unwrap();
    service.shutdown();
    let stopped = launcher.last_stopped.lock().unwrap().clone().unwrap();
    assert!(
        stopped.load(Ordering::SeqCst),
        "shutdown waits for the stop"
    );
}

/// A crash inside the engine's add can leave the torrent's folder,
/// created empty, with nothing saved: the start finishes all the same.
#[test]
fn a_start_cut_short_inside_the_engine_finishes() {
    let fx = Fixture::new();
    let m = metainfo(62);
    let hash = m.info_hashes.primary();
    fs::create_dir(fx.manga()).unwrap();
    let mut builder = fs::DirBuilder::new();
    platform::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(fx.root()).unwrap();
    builder.create(fx.root().join(hash.to_string())).unwrap();
    let added = fx
        .store
        .download_add(
            &NewDownload {
                info_hash: hash,
                kind: MediaKind::Manga,
                name: "Example Manga".into(),
                source: DownloadSource::Torrent(m.to_torrent()),
                feed: None,
                release_title: "Example Manga v01".into(),
                target: None,
                work: None,
                work_title: None,
                added_at: Timestamp::from_millis(1),
                purpose: DownloadPurpose::Download,
            },
            new_files(&m, &[0]).unwrap(),
        )
        .unwrap();
    let fx = fx.restart();
    let d = fx.stored(added.id);
    assert_eq!(d.state, DownloadState::Downloading, "{:?}", d.error);
    assert_eq!(fx.launcher.engine().stats().len(), 1);
}

#[test]
fn a_placed_download_seeds() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let id = complete_download(&fx, 80);
    fx.service.hold(id, FailureReason::NoSpaceToPlace);
    assert_eq!(
        fx.service.rows()[0].held,
        Some(FailureReason::NoSpaceToPlace)
    );
    fx.service.placed(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    assert_eq!(fx.service.rows()[0].held, None, "no longer held");
    assert!(fx.service.engine_running(), "it seeds");
    // Placed again, as a late second run would: nothing changes.
    fx.service.placed(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
}

#[test]
fn a_download_the_engine_finished_while_placing_is_done_once_placed() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let id = complete_download(&fx, 81);
    let hash = fx.hash(id);
    fx.launcher.engine().stop_seeding(hash).unwrap();
    fx.service.pump_now();
    assert_eq!(
        fx.stored(id).state,
        DownloadState::Placing,
        "placement not over"
    );
    fx.service.placed(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert!(
        !fx.root().join(hash.to_string()).exists(),
        "engine copy gone"
    );
    assert!(!fx.service.engine_running(), "nothing left to do");
}

#[test]
fn a_held_placement_runs_again_on_a_retry() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let id = complete_download(&fx, 82);
    fx.service.hold(id, FailureReason::NotPlaced);
    fx.service.retry_placement(id).unwrap();
    assert_eq!(fx.service.rows()[0].held, None);
    assert_eq!(*fx.recorder.complete.lock().unwrap(), vec![id, id]);
    fx.service.placed(id).unwrap();
    assert!(matches!(
        fx.service.retry_placement(id),
        Err(DownloadError::NotResumable)
    ));
}

#[test]
fn held_reasons_are_never_stored_but_are_worded() {
    let i18n = english();
    for reason in [FailureReason::NoSpaceToPlace, FailureReason::NotPlaced] {
        assert_eq!(FailureReason::from_stored(&reason.to_stored()), reason);
        let text = reason.message(&i18n);
        assert!(
            !text.is_empty() && !text.contains("download-held"),
            "{text}"
        );
    }
}

#[test]
fn a_done_downloads_engine_copy_is_removed_again_on_a_timer() {
    let fx = Fixture::new();
    fx.service.reconcile().unwrap();
    let id = complete_download(&fx, 83);
    // Something else keeps the engine running.
    let _other = fx.start(84);
    let hash = fx.hash(id);
    let engine = fx.launcher.engine();
    engine.stop_seeding(hash).unwrap();
    fx.service.pump_now();
    engine.fail_next(EngineError::Io(
        "delete the download's folder",
        io::ErrorKind::Other,
    ));
    fx.service.placed(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    let folder = fx.root().join(hash.to_string());
    assert!(folder.exists(), "the removal failed");
    fx.service.pump_now();
    assert!(folder.exists(), "not before the interval");
    fx.clock.advance(REMOVAL_RETRY);
    fx.service.pump_now();
    assert!(!folder.exists(), "tried again while the engine runs");
    fx.clock.advance(REMOVAL_RETRY);
    fx.service.pump_now();
    assert!(fx.service.engine_running());
}

/// A disk with room to spare.
struct Roomy;

impl crate::services::placement::Disk for Roomy {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(u64::MAX / 2)
    }
}

#[test]
fn a_download_goes_from_the_engine_into_the_library_and_out_again() {
    use crate::services::placement::{Link, Placement, PlacementSetup};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    let placement = Placement::new(PlacementSetup {
        store: store.clone(),
        downloads_folder: dir.path().join("Manga"),
        engine_root: dir.path().join("Manga/.engine"),
        anime: None,
        disk: Arc::new(Roomy),
        scanned: Arc::new(|| {}),
        repackers: Arc::new(|| None),
    });
    let fx = Fixture::on_with(dir, store, Arc::clone(&placement) as Arc<dyn LibraryCopy>);
    placement.attach(&fx.service);
    fx.service.reconcile().unwrap();
    let scratch = fx.dir.path().join("book.cbz");
    crate::cbz::write_cbz(&scratch, 2, 20, 30, None);
    let book = fs::read(&scratch).unwrap();
    let m = Metainfo::from_torrent(&torrent_bytes(
        "Example Manga",
        &[("Example Manga v01.cbz", book.len()), ("readme.txt", 10)],
        85,
    ))
    .unwrap();
    let id = fx
        .service
        .start(StartRequest {
            source: Source::Torrent(m.clone()),
            metainfo: m,
            selected: vec![0, 1],
            work: Some(WorkKey {
                kind: RemoteKind::Manga,
                id: RemoteId(4242),
            }),
            local_work: None,
            work_title: Some("Example Manga".into()),
            feed: None,
            release_title: "Example Manga v01".into(),
            purpose: DownloadPurpose::Download,
            anime: BTreeMap::new(),
            entries: BTreeMap::new(),
        })
        .unwrap();
    let folder = fx.root().join(fx.hash(id).to_string());
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("Example Manga v01.cbz"), &book).unwrap();
    fs::write(folder.join("readme.txt"), b"0123456789").unwrap();
    fx.launcher.engine().complete(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Placing);

    // What the hook's thread runs, here on the test's own.
    let placed = placement.place(id).unwrap();
    assert_eq!(placed.link, Link::Linked);
    placement.run(id);
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Seeding);
    assert_eq!(d.work, placed.work);
    let library = fx.manga().join("Example Manga/Example Manga v01.cbz");
    assert_eq!(fs::read(&library).unwrap(), book);
    let link = fx
        .store
        .link(
            placed.work.unwrap(),
            &TrackerKey::new("example-tracker").unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(link.remote_id.as_str(), "4242");

    fx.service.remove(id, true).unwrap();
    assert!(!library.exists(), "the library copy went");
    assert!(
        !fx.manga().join("Example Manga").exists(),
        "and the folder Nimbus made"
    );
    assert!(!folder.exists(), "and the engine copy");
    assert!(fx.store.download(id).unwrap().is_none(), "purged");
}

/// A magnet link for `m`, naming no tracker.
fn magnet_of(m: &Metainfo) -> domain::magnet::Magnet {
    domain::magnet::Magnet::parse(&format!("magnet:?xt=urn:btih:{}", m.info_hashes.primary()))
        .unwrap()
}

#[test]
fn a_torrent_file_is_inspected_without_the_engine() {
    let fx = Fixture::new();
    let m = metainfo(30);
    let read = fx
        .service
        .inspect(Source::Torrent(m.clone()), &Cancel::new())
        .unwrap();
    assert_eq!(read, m);
    assert_eq!(fx.launches(), 0, "no engine for a file already read");
    assert!(!fx.root().exists(), "nothing created");
}

#[test]
fn a_magnet_link_runs_the_engine_only_while_its_metadata_is_awaited() {
    let fx = Fixture::new();
    let m = metainfo(31);
    fx.launcher.swarm.lock().unwrap().push(m.clone());
    fx.service
        .set_network(NetworkSettings {
            dht: true,
            ..NetworkSettings::default()
        })
        .unwrap();
    let read = fx
        .service
        .inspect(Source::Magnet(magnet_of(&m)), &Cancel::new())
        .unwrap();
    assert_eq!(read.info_hashes, m.info_hashes);
    assert_eq!(read.files, m.files);
    assert_eq!(fx.launches(), 1);
    assert!(
        !fx.service.engine_running(),
        "stopped once nothing needs it"
    );
    assert!(fx.root().is_dir(), "the first download's folders are made");

    // The metadata starts the download as read.
    let id = fx
        .service
        .start(StartRequest {
            source: Source::Magnet(magnet_of(&m)),
            metainfo: read,
            selected: vec![1],
            work: None,
            local_work: None,
            work_title: None,
            feed: None,
            release_title: "Example Manga v02".into(),
            purpose: DownloadPurpose::Download,
            anime: BTreeMap::new(),
            entries: BTreeMap::new(),
        })
        .unwrap();
    let files = fx.store.download_files(id).unwrap();
    assert_eq!(
        files.iter().map(|f| f.selected).collect::<Vec<_>>(),
        [false, true, false]
    );
}

#[test]
fn a_metadata_wait_ends_when_cancelled_and_without_a_way_to_peers() {
    let fx = Fixture::new();
    let m = metainfo(32);
    // No tracker, no DHT: nowhere to ask.
    let err = fx
        .service
        .inspect(Source::Magnet(magnet_of(&m)), &Cancel::new())
        .unwrap_err();
    assert!(
        matches!(err, DownloadError::Engine(EngineError::NoPeerSource)),
        "{err:?}"
    );
    assert!(err.message(&english()).contains("DHT"));
    assert!(!fx.service.engine_running());

    fx.service
        .set_network(NetworkSettings {
            dht: true,
            ..NetworkSettings::default()
        })
        .unwrap();
    let cancel = Cancel::new();
    let service = Arc::clone(&fx.service);
    let (waiting, stop) = (cancel.clone(), cancel.clone());
    let wait = std::thread::spawn(move || service.inspect(Source::Magnet(magnet_of(&m)), &waiting));
    // The engine runs for the wait, and is not stopped under it.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fx.service.engine_running() {
        assert!(Instant::now() < deadline, "the engine never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    stop.cancel();
    let err = wait.join().unwrap().unwrap_err();
    assert!(
        matches!(err, DownloadError::Engine(EngineError::Cancelled)),
        "{err:?}"
    );
    assert!(!fx.service.engine_running(), "stopped after the wait");
}

#[test]
fn the_engine_runs_until_the_last_metadata_wait_ends() {
    let fx = Fixture::new();
    fx.service
        .set_network(NetworkSettings {
            dht: true,
            ..NetworkSettings::default()
        })
        .unwrap();
    // Never published: each wait lasts until it is cancelled.
    let wait = |m: Metainfo| {
        let cancel = Cancel::new();
        let (service, waiting) = (Arc::clone(&fx.service), cancel.clone());
        let thread =
            std::thread::spawn(move || service.inspect(Source::Magnet(magnet_of(&m)), &waiting));
        (cancel, thread)
    };
    let (stop_a, wait_a) = wait(metainfo(34));
    let (stop_b, wait_b) = wait(metainfo(35));
    let deadline = Instant::now() + Duration::from_secs(5);
    while fx.service.lock().inspecting < 2 {
        assert!(Instant::now() < deadline, "the waits never began");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Any other action stops an idle engine: not one a wait needs.
    let missing = DownloadId::from_raw(999);
    assert!(fx.service.pause(missing).is_err());
    assert!(fx.service.engine_running(), "kept for the waits");
    stop_a.cancel();
    assert!(matches!(
        wait_a.join().unwrap(),
        Err(DownloadError::Engine(EngineError::Cancelled))
    ));
    assert!(fx.service.engine_running(), "kept for the other wait");
    assert!(fx.service.pause(missing).is_err());
    assert!(fx.service.engine_running());
    stop_b.cancel();
    assert!(wait_b.join().unwrap().is_err());
    assert!(!fx.service.engine_running(), "stopped after the last one");
    assert_eq!(fx.launches(), 1, "one engine for both");
}

#[test]
fn a_v2_only_torrent_is_refused_before_the_file_list() {
    let fx = Fixture::new();
    let mut m = metainfo(33);
    // Only a v1 hash makes it one the engine can download.
    m.info_hashes = domain::download::InfoHashes::from_v2([7; 32]);
    let err = fx
        .service
        .inspect(Source::Torrent(m), &Cancel::new())
        .unwrap_err();
    assert!(
        matches!(err, DownloadError::Engine(EngineError::Unsupported(_))),
        "{err:?}"
    );
    assert_eq!(fx.launches(), 0);
}

#[test]
fn the_engines_own_words_never_reach_the_user() {
    let words = "secret-file v01.cbz at tracker.example.test";
    let engine_errors = [
        EngineError::Metainfo(torrent::metainfo::MetainfoError::TooLarge),
        EngineError::Unsupported("v2-only torrents"),
        EngineError::NoPeerSource,
        EngineError::MetadataTimeout,
        EngineError::Cancelled,
        EngineError::Mismatch("metainfo"),
        EngineError::PrivateMismatch,
        EngineError::AlreadyAdded,
        EngineError::NotFound,
        EngineError::InvalidSelection,
        EngineError::FolderExists,
        EngineError::Finished,
        EngineError::NotComplete,
        EngineError::NoSpace {
            needed: 2 << 30,
            available: 1 << 30,
        },
        EngineError::UnsafeRoot("not ours"),
        EngineError::Io("write the state", std::io::ErrorKind::PermissionDenied),
        EngineError::Settings("listen ports"),
        EngineError::Engine(words.into()),
        EngineError::Panicked,
        EngineError::Stopped,
    ];
    for lang in ["en", "es"] {
        let i18n = I18n::new(lang);
        let mut errors: Vec<DownloadError> = engine_errors
            .iter()
            .cloned()
            .map(DownloadError::Engine)
            .collect();
        errors.extend([
            DownloadError::RootInUse,
            DownloadError::Mismatch,
            DownloadError::InvalidSelection,
            DownloadError::Feed(SearchError::Status(500)),
            DownloadError::Store(storage::Error::NotFound {
                what: "work",
                id: 1,
            }),
        ]);
        for e in &errors {
            let text = e.message(&i18n);
            assert!(
                !text.starts_with("download-"),
                "{lang}: {e:?} has no message"
            );
            assert!(!text.contains("secret"), "{lang}: {text}");
            assert!(!text.contains('{'), "{lang}: {text}");
            if !matches!(e, DownloadError::Engine(EngineError::Engine(_))) {
                assert!(!text.contains(&e.to_string()), "{lang}: {text}");
            }
        }
        let failed = FailureReason::Engine(words.into()).message(&i18n);
        assert!(
            !failed.contains("secret") && !failed.contains('{'),
            "{lang}: {failed}"
        );
        assert!(!failed.starts_with("download-"), "{lang}: {failed}");
    }
    // Each error says its own thing.
    let en = english();
    let timeout = DownloadError::Engine(EngineError::MetadataTimeout).message(&en);
    let no_peers = DownloadError::Engine(EngineError::NoPeerSource).message(&en);
    assert_ne!(timeout, no_peers);
    // A private flag read wrongly is not a damaged torrent.
    assert_ne!(
        DownloadError::Engine(EngineError::PrivateMismatch).message(&en),
        DownloadError::Engine(EngineError::Mismatch("file list")).message(&en)
    );
    assert!(
        DownloadError::Engine(EngineError::NoSpace {
            needed: 2 << 30,
            available: 1 << 30,
        })
        .message(&en)
        .contains("2.0 GiB")
    );
}

/// A complete download with its first file recorded as placed in
/// `<root>/<folder>/v01.cbz`, as placement leaves it.
#[cfg(unix)]
fn placed_in(fx: &Fixture, seed: u8, root: &Path, folder: &str) -> DownloadId {
    let id = complete_download(fx, seed);
    fx.store.download_set_library_root(id, root).unwrap();
    let path = Path::new(folder).join("v01.cbz");
    fx.store.download_intend_placement(id, 0, &path).unwrap();
    fx.store
        .download_mark_file(
            id,
            0,
            domain::download::Placement::Placed(domain::download::PlacedFile {
                path,
                modified: domain::time::Timestamp::from_millis(1),
                hash: domain::library::ContentHash::from_bytes([7; 32]),
            }),
        )
        .unwrap();
    id
}

/// Open folder opens a folder of ours: under the recorded library root,
/// as the disk has it now, never where a link put in its place points.
#[cfg(unix)]
#[test]
fn the_library_folder_stays_inside_the_recorded_root() {
    let fx = Fixture::new();
    let manga = fx.manga();
    let id = placed_in(&fx, 80, &manga, "Example Manga");
    assert_eq!(fx.service.library_folder(id).unwrap(), None, "not made yet");
    fs::create_dir_all(manga.join("Example Manga")).unwrap();
    let real = fs::canonicalize(manga.join("Example Manga")).unwrap();
    assert_eq!(fx.service.library_folder(id).unwrap(), Some(real));

    // The work folder replaced by a link to somewhere else.
    let outside = fx.dir.path().join("Elsewhere");
    fs::create_dir_all(&outside).unwrap();
    fs::remove_dir(manga.join("Example Manga")).unwrap();
    std::os::unix::fs::symlink(&outside, manga.join("Example Manga")).unwrap();
    assert_eq!(
        fx.service.library_folder(id).unwrap(),
        None,
        "a link out of the root is refused"
    );

    // A root that is itself a link, as a library on another disk, is
    // read where it really is.
    let disk = fx.dir.path().join("Disk");
    fs::create_dir_all(disk.join("Example Other")).unwrap();
    let linked = fx.dir.path().join("Linked");
    std::os::unix::fs::symlink(&disk, &linked).unwrap();
    let other = placed_in(&fx, 81, &linked, "Example Other");
    assert_eq!(
        fx.service.library_folder(other).unwrap(),
        Some(fs::canonicalize(disk.join("Example Other")).unwrap())
    );
}
