// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The stream cache (ADR 0026) on the in-memory engine with manga, anime
//! and cache roots, and a temporary database. Fictional names only.

use domain::download::{AnimeFile, CacheEntry, FileRole};
use domain::episode::Watched;
use domain::playback::EpisodeProgress;

use super::*;

/// Makes an engine root as the service does: 0700.
fn private_dir(path: &Path) {
    use platform::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

/// Where the cache root is, in the temporary folder.
const CACHE_AT: &str = "cache/stream";

/// A cap no test reaches by itself.
const ROOMY: u64 = 1 << 40;

impl Fixture {
    /// A service with anime and cache roots, the cache capped at `cap`.
    fn with_cache(cap: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        Self::build(dir, store, Arc::new(NoLibrary), Some((cap, CACHE_AT)))
    }

    fn cache_root(&self) -> PathBuf {
        self.dir.path().join(CACHE_AT)
    }

    fn anime_root(&self) -> PathBuf {
        self.dir.path().join("Anime").join(".engine")
    }

    /// A cached episode: an anime torrent of one video and its
    /// subtitles, recorded and handed to the engine as a start does.
    fn cache(&self, seed: u8) -> DownloadId {
        let bytes = torrent_bytes(
            "Example Anime",
            &[
                ("Example Anime - 01.mkv", 4 * PIECE),
                ("Example Anime - 01.ass", 100),
                ("Example Anime - 02.mkv", 4 * PIECE),
            ],
            seed,
        );
        let meta = Metainfo::from_torrent(&bytes).unwrap();
        let role = |role, companion_of| {
            Some(AnimeFile {
                role,
                companion_of,
                season: None,
                episodes: None,
            })
        };
        let files = vec![
            NewFile {
                index: 0,
                rel_path: "Example Anime - 01.mkv".into(),
                size: 4 * PIECE as u64,
                selected: true,
                volumes: None,
                anime: role(FileRole::Video, None),
            },
            NewFile {
                index: 1,
                rel_path: "Example Anime - 01.ass".into(),
                size: 100,
                selected: true,
                volumes: None,
                anime: role(FileRole::Subtitle, Some(0)),
            },
            NewFile {
                index: 2,
                rel_path: "Example Anime - 02.mkv".into(),
                size: 4 * PIECE as u64,
                selected: false,
                volumes: None,
                anime: role(FileRole::Video, None),
            },
        ];
        let new = NewDownload {
            info_hash: meta.info_hashes.primary(),
            kind: MediaKind::Anime,
            name: "Example Anime".into(),
            release_title: "Example Anime - 01".into(),
            source: DownloadSource::Torrent(meta.to_torrent()),
            feed: None,
            target: None,
            work: None,
            work_title: None,
            added_at: self.clock.wall(),
            purpose: DownloadPurpose::Cache,
        };
        let id = self.store.download_add(&new, files).unwrap().id;
        if self.service.engine_running() {
            // Handed to the engine, as a start does (PR 20).
            self.launcher
                .engine()
                .add(AddRequest {
                    metainfo: meta,
                    selected: vec![0, 1],
                    paused: false,
                    peers: Vec::new(),
                    seeding: None,
                    root: RootKind::Cache,
                })
                .unwrap();
            self.store
                .download_set_state(id, DownloadState::Downloading, None, self.clock.wall())
                .unwrap();
        }
        // Read again; with no engine yet, a start cut short before the
        // engine, which the reconcile finishes.
        self.service.reconcile().unwrap();
        id
    }

    /// Completes a cached episode in the engine, as its last piece does.
    fn complete(&self, id: DownloadId) {
        let folder = self.cache_root().join(self.hash(id).to_string());
        for file in self.store.download_files(id).unwrap() {
            if file.selected {
                fs::File::create(folder.join(&file.rel_path))
                    .unwrap()
                    .set_len(file.size)
                    .unwrap();
            }
        }
        self.launcher.engine().complete(self.hash(id)).unwrap();
        self.service.pump_now();
    }

    /// Records that the video of `id` was played `at` ms in, watched or
    /// not.
    fn played(&self, id: DownloadId, at: i64, watched: bool) {
        let at = Timestamp::from_millis(1_800_000_000_000 + at);
        self.store
            .download_record_playback(
                id,
                0,
                EpisodeProgress {
                    position: None,
                    played_ms: None,
                    watched: watched.then_some(Watched { at }),
                    updated_at: at,
                },
            )
            .unwrap();
    }

    fn root_in_engine(&self, id: DownloadId) -> Option<RootKind> {
        let hash = self.hash(id);
        self.launcher
            .engine()
            .stats()
            .into_iter()
            .find(|s| s.info_hash == hash)
            .map(|s| s.root)
    }

    fn gone(&self, id: DownloadId) -> bool {
        self.store.download(id).unwrap().is_none()
    }
}

/// A played episode goes to the cache root, never placed: complete, it
/// seeds from there, and placement is never asked.
#[test]
fn a_cached_episode_seeds_from_the_cache_and_is_never_placed() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(1);
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Cache));
    let hash = fx.hash(id).to_string();
    assert!(fx.cache_root().join(&hash).is_dir());
    assert!(!fx.root().join(&hash).exists());
    assert!(!fx.anime_root().join(&hash).exists());
    fx.complete(id);
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Seeding, "{:?}", fx.service.rows());
    assert_eq!(d.downloaded, d.selected_bytes);
    assert_eq!(
        *fx.recorder.complete.lock().unwrap(),
        Vec::<DownloadId>::new()
    );
    // Done seeding, the episode stays to be played again.
    fx.launcher.engine().stop_seeding(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert!(fx.cache_root().join(&hash).is_dir());
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert!(fx.cache_root().join(&hash).is_dir());
    // An engine started for something else keeps it too.
    fx.start(2);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Cache));
    assert_eq!(fx.stored(id).state, DownloadState::Done);
}

/// Over the cap, watched episodes go first, then the ones played
/// longest ago; the one playing never does, and each goes with its
/// engine copy.
#[test]
fn eviction_takes_watched_then_oldest_and_never_the_one_playing() {
    let fx = Fixture::with_cache(ROOMY);
    let ids: Vec<DownloadId> = (1..=4).map(|seed| fx.cache(seed * 10)).collect();
    for &id in &ids {
        fx.complete(id);
    }
    let [newest, watched, oldest, playing] = ids[..] else {
        unreachable!()
    };
    fx.played(newest, 4_000, false);
    fx.played(watched, 3_000, true);
    fx.played(oldest, 1_000, false);
    fx.played(playing, 500, false);
    fx.service.set_playing(playing, true);
    let each = fx.stored(newest).selected_bytes;
    assert_eq!(fx.service.cache_size().unwrap(), 4 * each);
    // Room for two: the watched one, then the oldest not playing.
    let evicted = fx.service.set_cache_cap(2 * each).unwrap();
    assert_eq!(evicted.downloads, vec![watched, oldest]);
    assert_eq!(evicted.bytes, 2 * each);
    for id in [watched, oldest] {
        assert!(fx.gone(id));
    }
    assert_eq!(fx.service.cache_size().unwrap(), 2 * each);
    let in_engine: Vec<InfoHash> = fx
        .launcher
        .engine()
        .stats()
        .iter()
        .map(|s| s.info_hash)
        .collect();
    assert_eq!(in_engine.len(), 2);
    let folders = fs::read_dir(fx.cache_root())
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name() != ".state")
        .count();
    assert_eq!(folders, 2);
    // Below what the one playing holds, it alone is left.
    let evicted = fx.service.set_cache_cap(1).unwrap();
    assert_eq!(evicted.downloads, vec![newest]);
    assert!(!fx.gone(playing));
    // Once it stops, the next check takes it.
    fx.service.set_playing(playing, false);
    assert_eq!(fx.service.enforce_cache().unwrap().downloads, vec![playing]);
    assert_eq!(fx.service.cache_size().unwrap(), 0);
}

/// A cached episode that completes over the cap makes room at once, and
/// so does every start.
#[test]
fn completing_and_starting_keep_the_cache_to_its_cap() {
    let fx = Fixture::with_cache(ROOMY);
    let first = fx.cache(1);
    fx.complete(first);
    let each = fx.stored(first).selected_bytes;
    fx.service.shutdown();
    let Fixture { dir, store, .. } = fx;
    // Restarted with a smaller cap: the start evicts.
    let fx = Fixture::build(dir, store, Arc::new(NoLibrary), Some((each, CACHE_AT)));
    fx.service.reconcile().unwrap();
    assert!(!fx.gone(first), "it fits");
    let second = fx.cache(2);
    fx.played(first, 10, false);
    fx.played(second, 20, false);
    fx.complete(second);
    // The older one went when the newer one completed.
    assert!(fx.gone(first));
    assert!(!fx.gone(second));
    let Fixture { dir, store, .. } = fx;
    let fx = Fixture::build(dir, store, Arc::new(NoLibrary), Some((1, CACHE_AT)));
    fx.service.reconcile().unwrap();
    assert!(fx.gone(second));
}

/// "Clear cache" empties it but for the one playing.
#[test]
fn clear_cache_keeps_only_the_one_playing() {
    let fx = Fixture::with_cache(ROOMY);
    let ids: Vec<DownloadId> = (1..=3).map(|seed| fx.cache(seed)).collect();
    // One complete, one still coming, one playing.
    fx.complete(ids[0]);
    fx.service.set_playing(ids[2], true);
    let evicted = fx.service.clear_cache().unwrap();
    assert_eq!(evicted.downloads.len(), 2);
    assert!(fx.gone(ids[0]) && fx.gone(ids[1]));
    assert!(!fx.gone(ids[2]));
    assert_eq!(fx.root_in_engine(ids[2]), Some(RootKind::Cache));
}

/// "Keep": the cached episode moves to the anime root, renamed or
/// copied, nothing fetched again, becomes a download and goes to
/// placement; a download is left as it is.
#[test]
fn keep_moves_a_cached_episode_to_the_library_without_fetching_it() {
    for copy in [false, true] {
        let fx = Fixture::with_cache(ROOMY);
        fx.launcher.copy_moves.store(copy, Ordering::SeqCst);
        fx.service.reconcile().unwrap();
        let id = fx.cache(7);
        fx.complete(id);
        fx.played(id, 100, true);
        let hash = fx.hash(id).to_string();
        assert!(
            !fx.anime_root().exists(),
            "made by the first anime download"
        );
        fx.service.promote(id).unwrap();
        let d = fx.stored(id);
        assert_eq!(d.purpose, DownloadPurpose::Download);
        assert_eq!(d.state, DownloadState::Placing);
        assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
        assert!(
            fx.anime_root()
                .join(&hash)
                .join("Example Anime - 01.mkv")
                .is_file()
        );
        assert!(!fx.cache_root().join(&hash).exists());
        let stats = fx.launcher.engine().stats();
        let s = stats.iter().find(|s| s.info_hash == fx.hash(id)).unwrap();
        assert!(s.is_finished(), "nothing to fetch again");
        assert_eq!(*fx.recorder.complete.lock().unwrap(), vec![id]);
        // Its playback stays with it.
        let files = fx.store.download_files(id).unwrap();
        assert!(files[0].playback.is_some_and(|p| p.watched.is_some()));
        // No longer the cache's: eviction never touches it.
        assert_eq!(fx.service.cache_size().unwrap(), 0);
        assert_eq!(fx.service.clear_cache().unwrap(), Evicted::default());
        // Keeping a download again does nothing.
        fx.service.promote(id).unwrap();
        assert_eq!(*fx.recorder.complete.lock().unwrap(), vec![id]);
        let fx = fx.restart();
        assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
        assert_eq!(fx.stored(id).purpose, DownloadPurpose::Download);
    }
}

/// Keep hands the cached episode to placement, which puts it in the
/// anime folder as any download, its subtitles beside it, and moves its
/// playback to the chapter the scan made.
#[test]
fn a_kept_episode_is_placed_with_its_playback() {
    use crate::services::placement::{AnimeFolders, Placement, PlacementSetup};
    let fx = Fixture::with_cache(ROOMY);
    fx.service.reconcile().unwrap();
    let id = fx.cache(8);
    fx.complete(id);
    fx.played(id, 100, true);
    fx.service.promote(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Placing);
    // What the engine received, with headers placement recognises.
    let folder = fx.anime_root().join(fx.hash(id).to_string());
    let write = |name: &str, head: &[u8]| {
        let path = folder.join(name);
        let len = fs::metadata(&path).unwrap().len();
        fs::write(&path, head).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len)
            .unwrap();
    };
    write(
        "Example Anime - 01.mkv",
        &crate::services::scan::video::tests::mkv(),
    );
    let mut ass = b"[Script Info]\nTitle: Example Anime\n".to_vec();
    ass.resize(100, b' ');
    write("Example Anime - 01.ass", &ass);
    let anime = fx.dir.path().join("Anime");
    let placement = Placement::new(PlacementSetup {
        store: fx.store.clone(),
        downloads_folder: fx.manga(),
        engine_root: fx.root(),
        anime: Some(AnimeFolders {
            downloads: anime.clone(),
            engine_root: fx.anime_root(),
        }),
        disk: Arc::new(Roomy),
        scanned: Arc::new(|| {}),
        repackers: Arc::new(|| None),
    });
    placement.attach(&fx.service);
    // What the hook's thread runs, here on the test's own.
    let placed = placement.place(id).unwrap();
    assert_eq!(placed.placed, 2);
    let files = fx.store.download_files(id).unwrap();
    let video = &files[0].placed.as_ref().unwrap().path;
    assert_eq!(file_name_of(video), "Download 1 - E01.mkv");
    assert_eq!(
        file_name_of(&files[1].placed.as_ref().unwrap().path),
        "Download 1 - E01.ass"
    );
    assert!(anime.join(video).is_file());
    let chapter = fx
        .store
        .chapters(placed.work.unwrap())
        .unwrap()
        .into_iter()
        .find(|c| &c.file.path == video)
        .unwrap();
    let progress = fx.store.episode_progress(chapter.id).unwrap().unwrap();
    assert!(progress.watched.is_some(), "watched while it was cached");
    assert!(files[0].playback.is_none(), "moved to the chapter");
    placement.run(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
}

fn file_name_of(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// A Keep cut short after the engine moved the torrent, before the
/// database heard: the next start finishes it, and eviction never
/// deletes a torrent the engine has in a library root.
#[test]
fn a_keep_cut_short_is_finished_and_never_evicted() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(3);
    fx.complete(id);
    private_dir(&fx.anime_root());
    // The engine (restarted with the anime root) moves it; the database
    // does not hear.
    let fx = fx.restart();
    fx.launcher
        .engine()
        .move_to(fx.hash(id), RootKind::Anime)
        .unwrap();
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Cache);
    // Evicting it now would delete a library copy: it is promoted instead.
    let evicted = fx.service.clear_cache().unwrap();
    assert_eq!(evicted, Evicted::default());
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Download);
    assert_eq!(fx.stored(id).state, DownloadState::Placing);
    assert!(fx.anime_root().join(fx.hash(id).to_string()).is_dir());

    // The same, found by a start.
    let other = fx.cache(4);
    fx.complete(other);
    fx.launcher
        .engine()
        .move_to(fx.hash(other), RootKind::Anime)
        .unwrap();
    let fx = fx.restart();
    let d = fx.stored(other);
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(d.state, DownloadState::Placing);
    assert!(fx.recorder.complete.lock().unwrap().contains(&other));
}

/// On start, a cached torrent no download names is deleted with its
/// files; one in a library root is kept, paused, and shown.
#[test]
fn a_cached_stray_is_deleted_and_a_library_one_kept() {
    let fx = Fixture::with_cache(ROOMY);
    let kept = fx.cache(1);
    // Complete, it seeds, so the engine starts with the app.
    fx.complete(kept);
    private_dir(&fx.root());
    let fx = fx.restart();
    let engine = fx.launcher.engine();
    let add = |seed, root| {
        let meta = metainfo(seed);
        engine
            .add(AddRequest {
                metainfo: meta,
                selected: vec![0],
                paused: false,
                peers: Vec::new(),
                seeding: None,
                root,
            })
            .unwrap()
    };
    let cached = add(60, RootKind::Cache);
    let library = add(61, RootKind::Manga);
    let fx = fx.restart();
    assert!(!fx.cache_root().join(cached.to_string()).exists());
    assert!(fx.root().join(library.to_string()).is_dir());
    assert_eq!(fx.service.strays(), vec![library]);
    assert_eq!(fx.root_in_engine(kept), Some(RootKind::Cache));
}

/// A download whose library root is away waits rather than failing,
/// while the cache goes on.
#[test]
fn a_library_root_that_is_away_holds_its_downloads_only() {
    let fx = Fixture::with_cache(ROOMY);
    let cached = fx.cache(1);
    let manga = fx.start(2);
    fx.service.shutdown();
    fx.unmount();
    let Fixture { dir, store, .. } = fx;
    let fx = Fixture::build(dir, store, Arc::new(NoLibrary), Some((ROOMY, CACHE_AT)));
    fx.service.reconcile().unwrap();
    let rows = fx.service.rows();
    let row = |id| rows.iter().find(|r| r.download.id == id).unwrap();
    assert_eq!(row(manga).held, Some(FailureReason::FolderUnavailable));
    assert_eq!(row(manga).download.state, DownloadState::Downloading);
    assert_eq!(row(cached).held, None);
    assert_eq!(fx.root_in_engine(cached), Some(RootKind::Cache));
    assert!(fx.service.folder_unavailable());
    // Back, the next start picks it up.
    fx.remount();
    let fx = fx.restart();
    assert_eq!(fx.root_in_engine(manga), Some(RootKind::Manga));
    assert_eq!(fx.stored(manga).state, DownloadState::Downloading);
}

/// The store's order is what eviction follows.
#[test]
fn the_eviction_order_is_the_stores() {
    let fx = Fixture::with_cache(ROOMY);
    let a = fx.cache(1);
    let b = fx.cache(2);
    fx.played(a, 50, false);
    fx.played(b, 40, true);
    let order: Vec<DownloadId> = fx
        .store
        .cache_eviction_order(&[])
        .unwrap()
        .iter()
        .map(|e: &CacheEntry| e.id)
        .collect();
    assert_eq!(order, vec![b, a]);
}

/// A download the database promoted while its torrent stayed in the
/// cache root moves to the library on the next start: the cache never
/// holds a download.
#[test]
fn a_download_left_in_the_cache_moves_to_the_library() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(5);
    fx.complete(id);
    private_dir(&fx.anime_root());
    fx.store.download_promote(id).unwrap();
    let fx = fx.restart();
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
    assert!(fx.anime_root().join(fx.hash(id).to_string()).is_dir());
    assert!(!fx.cache_root().join(fx.hash(id).to_string()).exists());
}

/// Keep never makes the anime root again while another anime download
/// needs the one that is away.
#[test]
fn keep_waits_for_an_anime_folder_that_is_away() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(8);
    fx.complete(id);
    let bytes = torrent_bytes(
        "Example Anime S2",
        &[("Example Anime S2 - 01.mkv", PIECE)],
        9,
    );
    let meta = Metainfo::from_torrent(&bytes).unwrap();
    fx.store
        .download_add(
            &NewDownload {
                info_hash: meta.info_hashes.primary(),
                kind: MediaKind::Anime,
                name: "Example Anime S2".into(),
                release_title: "Example Anime S2 - 01".into(),
                source: DownloadSource::Torrent(bytes),
                feed: None,
                target: None,
                work: None,
                work_title: None,
                added_at: fx.clock.wall(),
                purpose: DownloadPurpose::Download,
            },
            new_files(&meta, &[0]).unwrap(),
        )
        .unwrap();
    assert!(matches!(
        fx.service.promote(id),
        Err(DownloadError::FolderUnavailable)
    ));
    assert!(!fx.anime_root().exists());
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Cache);
}

/// A cache inside a library folder is left out; downloads go on.
#[test]
fn a_cache_inside_a_library_folder_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    let fx = Fixture::build(
        dir,
        store,
        Arc::new(NoLibrary),
        Some((ROOMY, "Manga/cache")),
    );
    let id = fx.start(3);
    assert_eq!(fx.service.engine_error(), None);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Manga));
    assert!(!fx.dir.path().join("Manga/cache").exists());
}

/// A cache folder the engine refuses, here one open to others, is left
/// out as well: a broken cache never stops the library's downloads.
#[cfg(unix)]
#[test]
fn a_cache_folder_the_engine_refuses_is_left_out() {
    use platform::fs::DirBuilderExt as _;
    let dir = tempfile::tempdir().unwrap();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir.path().join(CACHE_AT))
        .unwrap();
    fs::set_permissions(
        dir.path().join(CACHE_AT),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    let fx = Fixture::build(dir, store, Arc::new(NoLibrary), Some((ROOMY, CACHE_AT)));
    let id = fx.start(3);
    assert_eq!(fx.service.engine_error(), None);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Manga));
}

/// The default cap is 20 GiB, the settings' default.
#[test]
fn the_default_cap_is_twenty_gib() {
    assert_eq!(DEFAULT_CACHE_CAP, 20 << 30);
    assert_eq!(
        crate::settings::StreamCacheSettings::default().cap_bytes(),
        DEFAULT_CACHE_CAP
    );
    assert!(crate::settings::stream_cache_root().is_some_and(|p| p.ends_with("stream")));
}

impl Fixture {
    /// Starts an anime episode as Play or Download does: one video and
    /// its subtitles of a two-episode batch, with their roles.
    fn start_anime(&self, seed: u8, purpose: DownloadPurpose) -> DownloadId {
        self.service
            .start(anime_request(seed, purpose))
            .expect("started")
    }
}

/// A two-episode anime batch, episode 1 and its subtitles chosen.
fn anime_request(seed: u8, purpose: DownloadPurpose) -> StartRequest {
    let bytes = torrent_bytes(
        "Example Anime",
        &[
            ("Example Anime - 01.mkv", 4 * PIECE),
            ("Example Anime - 01.ass", 100),
            ("Example Anime - 02.mkv", 4 * PIECE),
        ],
        seed,
    );
    let m = Metainfo::from_torrent(&bytes).unwrap();
    let file = |role, companion_of, episode: u32| AnimeFile {
        role,
        companion_of,
        season: Some(domain::episode::Season::new(1)),
        episodes: domain::episode::EpisodeNumber::whole(episode)
            .map(domain::episode::EpisodeRange::single),
    };
    StartRequest {
        source: Source::Torrent(m.clone()),
        metainfo: m,
        selected: vec![0, 1],
        work: Some(WorkKey {
            kind: RemoteKind::Anime,
            id: RemoteId(777),
        }),
        local_work: None,
        work_title: Some("Example Anime".into()),
        feed: None,
        release_title: "Example Anime - 01".into(),
        purpose,
        anime: BTreeMap::from([
            (0, file(FileRole::Video, None, 1)),
            (1, file(FileRole::Subtitle, Some(0), 1)),
            (2, file(FileRole::Video, None, 2)),
        ]),
        entries: BTreeMap::new(),
    }
}

/// Play on an episode not on disk: recorded as cached, fetched into
/// the cache root, the roles kept for each file.
#[test]
fn play_starts_a_cached_episode_with_its_roles() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.start_anime(1, DownloadPurpose::Cache);
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Cache);
    assert_eq!(d.kind, MediaKind::Anime);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Cache));
    let files = fx.store.download_files(id).unwrap();
    let roles: Vec<_> = files
        .iter()
        .map(|f| f.anime.map(|a| (a.role, a.companion_of)))
        .collect();
    assert_eq!(
        roles,
        vec![
            Some((FileRole::Video, None)),
            Some((FileRole::Subtitle, Some(0))),
            Some((FileRole::Video, None)),
        ]
    );
    assert!(files.iter().all(|f| f.volumes.is_none()));
    assert!(!fx.anime_root().join(fx.hash(id).to_string()).exists());
}

/// Download goes to the anime folder, never through the cache, and
/// makes that root for the first anime download.
#[test]
fn download_of_an_episode_goes_to_the_anime_root() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.start_anime(2, DownloadPurpose::Download);
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Download);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
    assert!(fx.anime_root().join(fx.hash(id).to_string()).is_dir());
    assert!(!fx.cache_root().join(fx.hash(id).to_string()).exists());
}

/// A new anime folder takes the anime downloads started after it, under
/// the manga root's rule, and placement is told; the manga root stays.
#[test]
fn the_anime_root_moves_only_while_nothing_uses_it() {
    let fx = Fixture::with_cache(ROOMY);
    let other = fx.dir.path().join("Shows").join(".engine");
    assert!(
        matches!(
            fx.service.set_anime_engine_root(other.clone()),
            Err(DownloadError::RootInUse)
        ),
        "not before the downloads are loaded"
    );
    assert!(fx.recorder.anime_moved.lock().unwrap().is_empty());
    fx.service.reconcile().unwrap();
    // As Settings -> Network and downloads moves it.
    let control: &dyn NetworkControl = &*fx.service;
    control.set_anime_engine_root(other.clone()).unwrap();
    assert_eq!(control.anime_engine_root(), Some(other.clone()));
    assert_eq!(
        *fx.recorder.anime_moved.lock().unwrap(),
        std::slice::from_ref(&other)
    );
    assert!(fx.recorder.moved.lock().unwrap().is_empty());
    assert_eq!(fx.service.engine_root(), fx.root(), "manga unchanged");

    let id = fx.start_anime(6, DownloadPurpose::Download);
    assert!(
        other.join(fx.hash(id).to_string()).is_dir(),
        "the new download is in the new root"
    );
    assert!(!fx.anime_root().join(fx.hash(id).to_string()).exists());
    assert!(
        matches!(
            control.set_anime_engine_root(fx.anime_root()),
            Err(DownloadError::RootInUse)
        ),
        "and holds it there"
    );
    assert_eq!(fx.service.anime_engine_root(), Some(other));
}

/// The cache holds episodes only: a manga start into it is refused,
/// and so are anime roles on a manga download.
#[test]
fn the_cache_holds_no_manga() {
    let fx = Fixture::with_cache(ROOMY);
    let mut manga = anime_request(3, DownloadPurpose::Cache);
    manga.work = None;
    manga.anime.clear();
    assert!(matches!(
        fx.service.start(manga),
        Err(DownloadError::InvalidSelection)
    ));
    let mut roles = anime_request(4, DownloadPurpose::Download);
    roles.work = None;
    assert!(matches!(
        fx.service.start(roles),
        Err(DownloadError::InvalidSelection)
    ));
    assert!(fx.store.downloads().unwrap().is_empty(), "nothing kept");
}

/// Without a cache the engine accepts, Play is refused in our words
/// and nothing is kept; downloads still work.
#[cfg(unix)]
#[test]
fn play_without_a_cache_is_refused_and_keeps_nothing() {
    use platform::fs::DirBuilderExt as _;
    let dir = tempfile::tempdir().unwrap();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir.path().join(CACHE_AT))
        .unwrap();
    fs::set_permissions(
        dir.path().join(CACHE_AT),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    let fx = Fixture::build(dir, store, Arc::new(NoLibrary), Some((ROOMY, CACHE_AT)));
    let err = fx
        .service
        .start(anime_request(5, DownloadPurpose::Cache))
        .unwrap_err();
    // Refused either way: the engine started without the cache, or,
    // with no library root yet to start for, refused the folder itself.
    assert!(
        matches!(
            err,
            DownloadError::FolderUnavailable | DownloadError::Engine(EngineError::UnsafeRoot(_))
        ),
        "{err:?}"
    );
    assert!(fx.store.downloads().unwrap().is_empty(), "nothing kept");
    let id = fx.start_anime(6, DownloadPurpose::Download);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
}

/// An episode left unfinished is not fetched in the background after
/// a restart: it waits, paused, until it is played again, and pauses
/// again when playing stops.
#[test]
fn an_unfinished_cached_episode_waits_to_be_played_again() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.start_anime(7, DownloadPurpose::Cache);
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    assert!(
        !fx.service.engine_running(),
        "nothing else needs the engine, so it does not start"
    );
    fx.service.play_cached(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    let hash = fx.hash(id);
    let running = |fx: &Fixture| {
        fx.launcher
            .engine()
            .stats()
            .into_iter()
            .find(|s| s.info_hash == hash)
            .map(|s| s.state)
    };
    assert_eq!(running(&fx), Some(torrent::TorrentState::Downloading));
    fx.service.stop_playing(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    // Paused in the engine, or the engine stopped, nothing else needing it.
    assert_ne!(running(&fx), Some(torrent::TorrentState::Downloading));
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
}

/// A cached episode playing is never evicted; once it stops, the cap
/// holds again and a watched one goes.
#[test]
fn stopping_play_lets_the_cap_hold_again() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(8);
    fx.complete(id);
    fx.played(id, 10, true);
    fx.service.play_cached(id).unwrap();
    fx.service.set_cache_cap(1).unwrap();
    assert!(!fx.gone(id), "the one playing stays");
    let evicted = fx.service.stop_playing(id).unwrap();
    assert_eq!(evicted.downloads, vec![id]);
    assert!(fx.gone(id) || fx.stored(id).state == DownloadState::Removed);
}

/// Play and stop on a download that is not cached change nothing.
#[test]
fn play_hooks_leave_a_download_as_it_is() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.start_anime(9, DownloadPurpose::Download);
    fx.service.play_cached(id).unwrap();
    fx.service.stop_playing(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    assert!(matches!(
        fx.service.play_cached(DownloadId::from_raw(9999)),
        Err(DownloadError::NotFound)
    ));
}

/// Play on another episode of a cached batch adds its files to the
/// same cached download, which fetches them and then seeds again, never
/// failing as files missing.
#[test]
fn another_episode_of_a_cached_batch_joins_the_same_download() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(10);
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    let before = fx.stored(id).selected_bytes;
    fx.service.play_more(id, &[2]).unwrap();
    let d = fx.stored(id);
    assert_eq!(d.state, DownloadState::Downloading);
    assert_eq!(d.selected_bytes, before + 4 * PIECE as u64);
    let files = fx.store.download_files(id).unwrap();
    assert!(files.iter().all(|f| f.selected), "{files:?}");
    fx.service.pump_now();
    assert_eq!(
        fx.stored(id).state,
        DownloadState::Downloading,
        "the engine fetching again is not files missing"
    );
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    assert_eq!(fx.store.downloads().unwrap().len(), 1, "one download");
    // Asking again for files it has changes nothing.
    fx.service.play_more(id, &[0, 2]).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
}

/// Only a cached download takes more files, and only ones it has.
#[test]
fn play_more_takes_only_a_cached_download_and_its_own_files() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(11);
    assert!(matches!(
        fx.service.play_more(id, &[9]),
        Err(DownloadError::InvalidSelection)
    ));
    assert_eq!(fx.stored(id).selected_bytes, 4 * PIECE as u64 + 100);
    let download = fx.start_anime(12, DownloadPurpose::Download);
    assert!(matches!(
        fx.service.play_more(download, &[2]),
        Err(DownloadError::InvalidSelection)
    ));
    // Done seeding, it is reopened for the new episode, fetches it, and
    // seeds again.
    fx.complete(id);
    fx.launcher.engine().stop_seeding(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    fx.service.play_more(id, &[2]).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    let hash = fx.hash(id);
    let state = |fx: &Fixture| {
        fx.launcher
            .engine()
            .stats()
            .into_iter()
            .find(|s| s.info_hash == hash)
            .map(|s| s.state)
    };
    assert_eq!(state(&fx), Some(torrent::TorrentState::Downloading));
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    // Failed, it takes none.
    fx.launcher
        .engine()
        .fail(hash, torrent::Failure::FolderMissing)
        .unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Failed);
    assert!(matches!(
        fx.service.play_more(id, &[0]),
        Err(DownloadError::NotResumable)
    ));
}

/// A paused cached episode, as one left unfinished is after a restart,
/// comes again in the engine when another of its episodes is played.
#[test]
fn play_more_resumes_a_paused_cached_batch() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.start_anime(13, DownloadPurpose::Cache);
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    fx.service.play_more(id, &[2]).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    let hash = fx.hash(id);
    let state = fx
        .launcher
        .engine()
        .stats()
        .into_iter()
        .find(|s| s.info_hash == hash)
        .map(|s| s.state);
    assert_eq!(state, Some(torrent::TorrentState::Downloading));
}

/// Runs `f` on a thread of its own and waits for it: a call that waits
/// on a Keep's copy fails the test rather than hanging it.
fn within<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} waited for the Keep's copy"))
}

impl Fixture {
    /// Waits until the engine says `id` is being moved.
    fn wait_moving(&self, id: DownloadId) {
        let hash = self.hash(id);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self
            .launcher
            .engine()
            .stats()
            .iter()
            .any(|s| s.info_hash == hash && s.state == torrent::TorrentState::Moving)
        {
            assert!(Instant::now() < deadline, "the Keep never started moving");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A Keep held at its copy, as across disks, holds up nothing: the
/// rows, the engine's numbers and the cache answer meanwhile, and the
/// row says it is moving. Removing it is refused and eviction leaves it,
/// so the copy is never deleted; the Keep then finishes.
#[test]
fn a_slow_keep_holds_up_nothing_and_nothing_deletes_it() {
    let fx = Fixture::with_cache(ROOMY);
    fx.launcher.copy_moves.store(true, Ordering::SeqCst);
    private_dir(&fx.anime_root());
    fx.service.reconcile().unwrap();
    let id = fx.cache(15);
    fx.complete(id);
    fx.played(id, 100, true);
    let hold = fx.launcher.engine().hold_moves();
    let keep = {
        let service = Arc::clone(&fx.service);
        std::thread::spawn(move || service.promote(id))
    };
    fx.wait_moving(id);
    let service = Arc::clone(&fx.service);
    let rows = within("the rows", move || {
        service.pump_now();
        service.rows()
    });
    let row = rows.iter().find(|r| r.download.id == id).unwrap();
    assert!(row.moving, "the row says it is moving");
    assert_eq!(row.download.purpose, DownloadPurpose::Cache);
    let service = Arc::clone(&fx.service);
    let (removed, cleared, capped) = within("removal and eviction", move || {
        (
            service.remove(id, false),
            service.clear_cache(),
            service.set_cache_cap(1),
        )
    });
    assert!(
        matches!(removed, Err(DownloadError::Engine(EngineError::Moving))),
        "{removed:?}"
    );
    assert_eq!(cleared.unwrap(), Evicted::default());
    assert_eq!(capped.unwrap(), Evicted::default());
    assert_eq!(fx.stored(id).state, DownloadState::Seeding, "not removed");
    let service = Arc::clone(&fx.service);
    within("stopping play", move || service.stop_playing(id)).unwrap();
    drop(hold);
    keep.join().unwrap().unwrap();
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(d.state, DownloadState::Placing);
    assert!(!fx.service.rows().iter().any(|r| r.moving));
    let hash = fx.hash(id).to_string();
    assert!(
        fx.anime_root()
            .join(&hash)
            .join("Example Anime - 01.mkv")
            .is_file()
    );
    assert!(!fx.cache_root().join(&hash).exists());
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
}

/// Keep on an episode done seeding starts the engine for the move, and
/// nothing stops it before the move is over, though nothing else needs
/// it meanwhile.
#[test]
fn the_engine_runs_until_a_keep_is_over() {
    let fx = Fixture::with_cache(ROOMY);
    private_dir(&fx.anime_root());
    fx.service.reconcile().unwrap();
    let id = fx.cache(16);
    fx.complete(id);
    fx.launcher.engine().stop_seeding(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert!(!fx.service.engine_running(), "nothing needs it");
    fx.launcher.hold_moves.store(true, Ordering::SeqCst);
    let keep = {
        let service = Arc::clone(&fx.service);
        std::thread::spawn(move || service.promote(id))
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while fx.launcher.held.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no engine started");
        std::thread::sleep(Duration::from_millis(5));
    }
    fx.wait_moving(id);
    // Calls that stop an idle engine: this one is not idle.
    let service = Arc::clone(&fx.service);
    within("eviction", move || service.clear_cache()).unwrap();
    assert!(fx.service.engine_running());
    fx.launcher.held.lock().unwrap().clear();
    keep.join().unwrap().unwrap();
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(d.state, DownloadState::Placing);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
}

impl Fixture {
    /// The app started again, before its reconcile has run.
    fn reopen_unreconciled(self) -> Self {
        self.service.shutdown();
        let Self {
            dir, store, cache, ..
        } = self;
        Self::build(dir, store, Arc::new(NoLibrary), cache)
    }
}

/// Numbers the engine took before another episode was added reach the
/// service after: they say the batch is complete, which it no longer
/// is. They are not taken for a finish, and the batch, fetching again,
/// never fails as files missing.
#[test]
fn numbers_from_before_another_episode_finish_nothing() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.cache(17);
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    let stale = fx.launcher.engine().stats();
    fx.service.play_more(id, &[2]).unwrap();
    let generation = fx.service.lock().generation;
    fx.service.ingest(generation, &stale);
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
}

/// Play and stop on a cached episode before the start's reconcile has
/// run find it all the same.
#[test]
fn play_hooks_before_the_reconcile_find_the_episode() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx.start_anime(18, DownloadPurpose::Cache);
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    let fx = fx.reopen_unreconciled();
    fx.service.play_cached(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    let fx = fx.reopen_unreconciled();
    fx.service.stop_playing(id).unwrap();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
}

/// A Keep of an unfinished episode cut short after the engine moved it,
/// before the database heard: on the next start its folder is in the
/// library root, not missing, and the engine's next start records the
/// Keep.
#[test]
fn a_paused_episode_kept_halfway_is_not_missing() {
    let fx = Fixture::with_cache(ROOMY);
    private_dir(&fx.anime_root());
    let id = fx.start_anime(19, DownloadPurpose::Cache);
    fx.launcher
        .engine()
        .move_to(fx.hash(id), RootKind::Anime)
        .unwrap();
    fx.service.pause(id).unwrap();
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Cache);
    let fx = fx.restart();
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    fx.service.resume(id).unwrap();
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(d.state, DownloadState::Downloading);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
}

/// A Keep the engine fails before the move leaves the episode cached;
/// one it fails after the move, its state not saved in the library root
/// yet, is a Keep all the same, and the next start finishes it.
#[cfg(unix)]
#[test]
fn a_keep_failed_before_its_move_stays_cached_and_after_it_is_kept() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::with_cache(ROOMY);
    private_dir(&fx.anime_root());
    fx.service.reconcile().unwrap();
    let id = fx.cache(20);
    fx.complete(id);
    fx.launcher.engine().fail_next(EngineError::Io(
        "move the download's folder",
        std::io::ErrorKind::PermissionDenied,
    ));
    assert!(matches!(
        fx.service.promote(id),
        Err(DownloadError::Engine(EngineError::Io(..)))
    ));
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Cache);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Cache));

    let state = fx.anime_root().join(".state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).unwrap();
    let kept = fx.service.promote(id);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    kept.unwrap();
    assert_eq!(fx.stored(id).purpose, DownloadPurpose::Download);
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
    let fx = fx.restart();
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
    assert!(state.join(format!("{}.state", fx.hash(id))).is_file());
}

/// [`anime_request`] asking for `selected`, with only their roles, as
/// the file selection records them.
fn pick(seed: u8, purpose: DownloadPurpose, selected: &[usize]) -> StartRequest {
    let mut r = anime_request(seed, purpose);
    r.selected = selected.to_vec();
    r.anime.retain(|i, _| selected.contains(i));
    r
}

/// The bytes the engine fetches of `id`.
fn engine_selected(fx: &Fixture, id: DownloadId) -> Option<u64> {
    let hash = fx.hash(id);
    fx.launcher
        .engine()
        .stats()
        .into_iter()
        .find(|s| s.info_hash == hash)
        .map(|s| s.selected_bytes)
}

/// Play on episode 2 of a batch cached for episode 1 joins its
/// download: one download, the new video and its role recorded, fetched
/// from where it is.
#[test]
fn play_on_another_episode_of_a_cached_batch_starts_nothing_new() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx
        .service
        .start(pick(30, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
    assert_eq!(fx.store.download_files(id).unwrap()[2].anime, None);
    let joined = fx
        .service
        .start(pick(30, DownloadPurpose::Cache, &[2]))
        .unwrap();
    assert_eq!(joined, id, "the same download");
    assert_eq!(fx.store.downloads().unwrap().len(), 1);
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Cache);
    assert_eq!(d.state, DownloadState::Downloading);
    assert_eq!(d.selected_bytes, 8 * PIECE as u64 + 100);
    assert_eq!(engine_selected(&fx, id), Some(8 * PIECE as u64 + 100));
    let files = fx.store.download_files(id).unwrap();
    assert!(files.iter().all(|f| f.selected), "{files:?}");
    let two = files[2].anime.expect("its role recorded");
    assert_eq!(two.role, FileRole::Video);
    assert_eq!(
        two.episodes,
        domain::episode::EpisodeNumber::whole(2).map(domain::episode::EpisodeRange::single)
    );
    // The roles recorded at the start stay as they were.
    assert_eq!(
        files[1].anime.map(|a| (a.role, a.companion_of)),
        Some((FileRole::Subtitle, Some(0)))
    );
    fx.complete(id);
    assert_eq!(fx.stored(id).state, DownloadState::Seeding);
}

/// Play on a cached episode again plays what is there: nothing is
/// selected, fetched or started again, and a paused one comes again.
#[test]
fn play_on_a_cached_episode_again_reuses_it() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx
        .service
        .start(pick(31, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    fx.complete(id);
    let before = fx.stored(id);
    let again = fx
        .service
        .start(pick(31, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    assert_eq!(again, id);
    let after = fx.stored(id);
    assert_eq!(after.state, DownloadState::Seeding);
    assert_eq!(after.selected_bytes, before.selected_bytes);
    assert_eq!(fx.store.downloads().unwrap().len(), 1);
    // Done seeding, it is played from its files as they are.
    fx.launcher.engine().stop_seeding(fx.hash(id)).unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    assert_eq!(
        fx.service
            .start(pick(31, DownloadPurpose::Cache, &[0]))
            .unwrap(),
        id
    );
    assert_eq!(fx.stored(id).state, DownloadState::Done);
    // Left unfinished and paused at a restart: played again, it comes.
    let other = fx
        .service
        .start(pick(32, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    let fx = fx.restart();
    assert_eq!(fx.stored(other).state, DownloadState::Paused);
    assert_eq!(
        fx.service
            .start(pick(32, DownloadPurpose::Cache, &[0, 1]))
            .unwrap(),
        other
    );
    assert_eq!(fx.stored(other).state, DownloadState::Downloading);
}

/// Download on a cached torrent keeps it: the files chosen are added,
/// and the download moves to the library, nothing fetched again.
#[test]
fn download_of_a_cached_torrent_keeps_it_with_the_files_chosen() {
    let fx = Fixture::with_cache(ROOMY);
    fx.service.reconcile().unwrap();
    let id = fx
        .service
        .start(pick(33, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    fx.complete(id);
    let kept = fx
        .service
        .start(pick(33, DownloadPurpose::Download, &[2]))
        .unwrap();
    assert_eq!(kept, id);
    assert_eq!(fx.store.downloads().unwrap().len(), 1);
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(
        d.state,
        DownloadState::Downloading,
        "episode 2 still to come"
    );
    assert_eq!(fx.root_in_engine(id), Some(RootKind::Anime));
    let files = fx.store.download_files(id).unwrap();
    assert!(files.iter().all(|f| f.selected), "{files:?}");
    assert_eq!(files[2].anime.map(|a| a.role), Some(FileRole::Video));
    // Nothing new to choose: kept as it is.
    let fx2 = Fixture::with_cache(ROOMY);
    fx2.service.reconcile().unwrap();
    let id = fx2
        .service
        .start(pick(34, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    fx2.complete(id);
    assert_eq!(
        fx2.service
            .start(pick(34, DownloadPurpose::Download, &[0, 1]))
            .unwrap(),
        id
    );
    let d = fx2.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Download);
    assert_eq!(d.state, DownloadState::Placing);
}

/// Play on an episode of a library download joins it, which places it
/// as before; one the user paused stays paused for a Download, and
/// comes again for a Play.
#[test]
fn play_on_a_library_download_joins_it() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx
        .service
        .start(pick(35, DownloadPurpose::Download, &[0, 1]))
        .unwrap();
    fx.service.pause(id).unwrap();
    assert_eq!(
        fx.service
            .start(pick(35, DownloadPurpose::Download, &[0]))
            .unwrap(),
        id
    );
    assert_eq!(fx.stored(id).state, DownloadState::Paused);
    assert_eq!(
        fx.service
            .start(pick(35, DownloadPurpose::Cache, &[0, 1]))
            .unwrap(),
        id
    );
    assert_eq!(fx.stored(id).state, DownloadState::Downloading);
    fx.service.pause(id).unwrap();
    assert_eq!(
        fx.service
            .start(pick(35, DownloadPurpose::Download, &[2]))
            .unwrap(),
        id
    );
    let d = fx.stored(id);
    assert_eq!(d.purpose, DownloadPurpose::Download, "never cached");
    assert_eq!(d.state, DownloadState::Downloading);
    assert_eq!(engine_selected(&fx, id), Some(8 * PIECE as u64 + 100));
}

/// A download done is in the library only: Play and more files say so,
/// and a failed one takes nothing; neither is started again.
#[test]
fn a_done_or_failed_download_is_not_joined() {
    let fx = Fixture::with_cache(ROOMY);
    let id = fx
        .service
        .start(pick(36, DownloadPurpose::Download, &[0, 1]))
        .unwrap();
    fx.store
        .download_set_state(id, DownloadState::Done, None, fx.clock.wall())
        .unwrap();
    let fx = fx.restart();
    assert!(matches!(
        fx.service.start(pick(36, DownloadPurpose::Cache, &[0])),
        Err(DownloadError::InLibrary(found)) if found == id
    ));
    assert!(matches!(
        fx.service.start(pick(36, DownloadPurpose::Download, &[2])),
        Err(DownloadError::InLibrary(_))
    ));
    // Nothing new to download: it is there.
    assert_eq!(
        fx.service
            .start(pick(36, DownloadPurpose::Download, &[0]))
            .unwrap(),
        id
    );
    assert_eq!(fx.store.downloads().unwrap().len(), 1);
    let cached = fx
        .service
        .start(pick(37, DownloadPurpose::Cache, &[0, 1]))
        .unwrap();
    fx.launcher
        .engine()
        .fail(fx.hash(cached), torrent::Failure::FolderMissing)
        .unwrap();
    fx.service.pump_now();
    assert_eq!(fx.stored(cached).state, DownloadState::Failed);
    for files in [&[0][..], &[2]] {
        assert!(matches!(
            fx.service.start(pick(37, DownloadPurpose::Cache, files)),
            Err(DownloadError::NotResumable)
        ));
    }
    assert_eq!(fx.store.downloads().unwrap().len(), 2);
    let english = I18n::new("en");
    assert_eq!(
        DownloadError::InLibrary(id).message(&english),
        "This torrent is done and in your library: play it from there."
    );
}

/// A batch of two seasons, `S01E01` and `S02E01`, file `index` chosen
/// from the page of entry `page`, which the file selection matched to
/// entry `entry` on the season chain.
fn two_seasons(index: usize, page: u64, entry: u64) -> StartRequest {
    let bytes = torrent_bytes(
        "Example Anime",
        &[
            ("Example Anime S01E01.mkv", 4 * PIECE),
            ("Example Anime S02E01.mkv", 4 * PIECE),
        ],
        40,
    );
    let m = Metainfo::from_torrent(&bytes).unwrap();
    let season = u32::try_from(index + 1).unwrap();
    StartRequest {
        source: Source::Torrent(m.clone()),
        metainfo: m,
        selected: vec![index],
        work: Some(WorkKey {
            kind: RemoteKind::Anime,
            id: RemoteId(page),
        }),
        local_work: None,
        work_title: Some("Example Anime".into()),
        feed: None,
        release_title: "Example Anime S01-S02".into(),
        purpose: DownloadPurpose::Cache,
        anime: BTreeMap::from([(
            index,
            AnimeFile {
                role: FileRole::Video,
                companion_of: None,
                season: Some(domain::episode::Season::new(season)),
                episodes: domain::episode::EpisodeNumber::whole(1)
                    .map(domain::episode::EpisodeRange::single),
            },
        )]),
        entries: BTreeMap::from([(index, RemoteId(entry))]),
    }
}

/// Episode 1 of each season of a cached batch, each played from its
/// season's page: each page finds its own episode 1 only, though the
/// batch was picked for the first season, and the second was joined to
/// it from the other page.
#[test]
fn each_season_finds_only_its_own_cached_episodes() {
    use crate::services::model::load_cached;
    let fx = Fixture::with_cache(ROOMY);
    let (first, second) = (RemoteId(501), RemoteId(502));
    let id = fx.service.start(two_seasons(0, 501, 501)).unwrap();
    assert_eq!(fx.service.start(two_seasons(1, 502, 502)).unwrap(), id);
    let files = |entry| {
        load_cached(&fx.store, entry)
            .iter()
            .map(|c| (c.download, c.file, c.number))
            .collect::<Vec<_>>()
    };
    assert_eq!(files(first), [(id, 0, 1)], "season 1's episode 1 only");
    assert_eq!(
        files(second),
        [(id, 1, 1)],
        "season 2's, joined from its page"
    );
    assert_eq!(files(RemoteId(503)), Vec::new());
    // A video recorded with no entry is the download's own entry's.
    let fx = Fixture::with_cache(ROOMY);
    let mut request = two_seasons(0, 501, 501);
    request.entries.clear();
    let id = fx.service.start(request).unwrap();
    let cached = load_cached(&fx.store, first);
    assert_eq!(cached.iter().map(|c| c.file).collect::<Vec<_>>(), [0]);
    assert_eq!(cached[0].download, id);
    assert_eq!(load_cached(&fx.store, second), Vec::new());
}

/// A video's companions go with it, and with it only.
#[test]
fn a_cached_episode_takes_its_own_companions() {
    use crate::services::model::load_cached;
    let fx = Fixture::with_cache(ROOMY);
    let mut request = anime_request(41, DownloadPurpose::Cache);
    request.selected = vec![0, 1, 2];
    let id = fx.service.start(request).unwrap();
    let cached = load_cached(&fx.store, RemoteId(777));
    let by_file: Vec<(u32, Vec<usize>)> = cached
        .iter()
        .map(|c| (c.file, c.companions.iter().map(|s| s.file).collect()))
        .collect();
    assert_eq!(by_file, [(0, vec![1]), (2, vec![])]);
    assert!(cached.iter().all(|c| c.download == id));
}

/// A video keeps the episodes its first start recorded; an entry a later
/// start names for them is recorded only when that start read the same
/// episodes, so the page of that entry never lists a number of another
/// reading (an absolute 16 as season 2's episode 16).
#[test]
fn an_entry_is_recorded_only_with_the_episodes_it_was_read_with() {
    use crate::services::model::load_cached;
    let fx = Fixture::with_cache(ROOMY);
    // Season 1's page with no chain known: "16" read as absolute, and
    // no entry named for it.
    let mut first = two_seasons(1, 501, 501);
    first.entries.clear();
    if let Some(a) = first.anime.get_mut(&1) {
        a.season = None;
        a.episodes =
            domain::episode::EpisodeNumber::whole(16).map(domain::episode::EpisodeRange::single);
    }
    let id = fx.service.start(first).unwrap();
    // Season 2's page on its chain reads it as its episode 1.
    assert_eq!(fx.service.start(two_seasons(1, 502, 502)).unwrap(), id);
    assert_eq!(
        load_cached(&fx.store, RemoteId(502)),
        Vec::new(),
        "never season 2's episode 16"
    );
    let own = load_cached(&fx.store, RemoteId(501));
    assert_eq!(
        own.iter().map(|c| (c.file, c.number)).collect::<Vec<_>>(),
        [(1, 16)]
    );
    // Read the same way, the entry is recorded.
    let fx = Fixture::with_cache(ROOMY);
    let mut first = two_seasons(1, 501, 502);
    first.entries.clear();
    let id = fx.service.start(first).unwrap();
    assert_eq!(fx.service.start(two_seasons(1, 502, 502)).unwrap(), id);
    let joined = load_cached(&fx.store, RemoteId(502));
    assert_eq!(
        joined
            .iter()
            .map(|c| (c.file, c.number))
            .collect::<Vec<_>>(),
        [(1, 1)]
    );
    assert_eq!(load_cached(&fx.store, RemoteId(501)), Vec::new());
}
