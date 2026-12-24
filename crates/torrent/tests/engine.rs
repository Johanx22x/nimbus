// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine contract, run against the in-memory fake and the librqbit
//! session alike. No test here reaches the network: DHT and trackers are
//! off, nothing listens, and the only peers named are closed ports on
//! 127.0.0.1.

// The engine's roots, streams and files are Unix only for now.
#![cfg(unix)]

mod common;

use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use domain::magnet::Magnet;
use torrent::fake::FakeEngine;
use torrent::metainfo::MetainfoError;
use torrent::names::NameError;
use torrent::seeding::ManualClock;
use torrent::{
    AddRequest, Cancel, Clock, Engine, EngineError, Failure, InspectOptions, Listen,
    NetworkSettings, RateLimits, Ratio, RemoveData, RootKind, Roots, SeedEnd, SeedLimits, Session,
    SessionConfig, Source, TorrentState,
};

use common::{
    B, PIECE, d, enc, fixture, fixture_with, offline, s, tree, v1_single, v2_single, wait_for,
};

#[derive(Clone, Copy)]
enum Kind {
    Fake,
    Session,
}

fn open(kind: Kind, root: &Path) -> Box<dyn Engine> {
    match kind {
        Kind::Fake => {
            let fake = FakeEngine::with_root(root).expect("fake engine");
            fake.set_network(offline()).expect("settings");
            Box::new(fake)
        }
        Kind::Session => Box::new(common::session(root, offline())),
    }
}

/// An engine on `root` with its own clock and settings.
fn open_with(
    kind: Kind,
    root: &Path,
    network: &NetworkSettings,
    clock: &Arc<ManualClock>,
) -> Box<dyn Engine> {
    let clock: Arc<dyn Clock> = clock.clone();
    match kind {
        Kind::Fake => {
            let fake = FakeEngine::with_root(root)
                .expect("fake engine")
                .with_clock(clock);
            fake.set_network(network.clone()).expect("settings");
            Box::new(fake)
        }
        Kind::Session => Box::new(common::session_with_clock(root, network.clone(), clock)),
    }
}

/// Torrents of fixtures `seeds`, every file selected, whole on disk and
/// paused, with their own seeding limits: added, their files written
/// into the folders the engine made, then the engine restarted so it
/// checks them. The fake is told they are complete.
fn complete_torrents(
    kind: Kind,
    root: &Path,
    network: &NetworkSettings,
    clock: &Arc<ManualClock>,
    seeds: &[(u64, Option<SeedLimits>)],
) -> (Box<dyn Engine>, Vec<torrent::metainfo::Metainfo>) {
    let mut metas = Vec::new();
    {
        let engine = open_with(kind, root, network, clock);
        for &(seed, seeding) in seeds {
            let fx = fixture(seed);
            let meta = inspect(&*engine, &fx.torrent);
            let hash = meta.info_hashes.primary();
            let all: Vec<usize> = (0..meta.files.len()).collect();
            engine
                .add(AddRequest {
                    seeding,
                    ..request(meta.clone(), &all, true)
                })
                .expect("add");
            let folder = root.join(hash.to_string());
            for (path, bytes) in &fx.files {
                let file = path.iter().fold(folder.clone(), |p, c| p.join(c));
                fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
                fs::write(file, bytes).expect("write");
            }
            metas.push(meta);
        }
        engine.shutdown();
    }
    let engine = match kind {
        Kind::Fake => {
            let clock: Arc<dyn Clock> = clock.clone();
            let fake = FakeEngine::with_root(root)
                .expect("fake engine")
                .with_clock(clock);
            fake.set_network(network.clone()).expect("settings");
            for meta in &metas {
                fake.complete(meta.info_hashes.primary()).expect("complete");
            }
            Box::new(fake) as Box<dyn Engine>
        }
        Kind::Session => open_with(kind, root, network, clock),
    };
    for meta in &metas {
        wait_for(
            &*engine,
            meta.info_hashes.primary(),
            SHORT,
            "complete",
            |s| s.is_finished() && s.state != TorrentState::Checking,
        );
    }
    (engine, metas)
}

const HOUR: Duration = Duration::from_hours(1);

/// Inspects a .torrent the way the app will, before adding it.
fn inspect(engine: &dyn Engine, bytes: &[u8]) -> torrent::metainfo::Metainfo {
    let source = Source::from_torrent(bytes).expect("valid torrent");
    engine
        .inspect(source, &InspectOptions::default())
        .expect("inspect")
}

fn request(metainfo: torrent::metainfo::Metainfo, selected: &[usize], paused: bool) -> AddRequest {
    AddRequest {
        metainfo,
        selected: selected.to_vec(),
        paused,
        peers: Vec::new(),
        seeding: None,
        root: RootKind::Manga,
    }
}

/// A port on 127.0.0.1 with nothing listening: bound, then closed.
fn closed_port() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    addr
}

const SHORT: Duration = Duration::from_secs(10);

fn inspect_lists_the_files(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let engine = open(kind, &temp.path().join("engine"));
    let fx = fixture(1);
    let meta = inspect(&*engine, &fx.torrent);
    let paths: Vec<Vec<&str>> = meta
        .files
        .iter()
        .map(|f| f.path.iter().map(String::as_str).collect())
        .collect();
    let expected: Vec<Vec<&str>> = fx.files.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(paths, expected);
    assert_eq!(meta.name, "Example Manga");
    // Inspecting adds nothing and writes no folder.
    assert_eq!(engine.stats().len(), 0);
    let entries: Vec<_> = fs::read_dir(temp.path().join("engine"))
        .expect("read")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(entries, [".state"]);
}

fn magnets_need_a_peer_source_and_time_out(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let engine = open(kind, &temp.path().join("engine"));
    let magnet =
        Magnet::parse(&format!("magnet:?xt=urn:btih:{}", "ab".repeat(20))).expect("magnet");
    assert_eq!(
        engine.inspect(Source::Magnet(magnet.clone()), &InspectOptions::default()),
        Err(EngineError::NoPeerSource)
    );

    let started = Instant::now();
    let options = InspectOptions {
        timeout: Duration::from_millis(300),
        peers: vec![closed_port()],
        cancel: Cancel::new(),
    };
    assert_eq!(
        engine.inspect(Source::Magnet(magnet.clone()), &options),
        Err(EngineError::MetadataTimeout)
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    let cancel = Cancel::new();
    let options = InspectOptions {
        timeout: Duration::from_secs(30),
        peers: vec![closed_port()],
        cancel: cancel.clone(),
    };
    let started = Instant::now();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        cancel.cancel();
    });
    assert_eq!(
        engine.inspect(Source::Magnet(magnet), &options),
        Err(EngineError::Cancelled)
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    canceller.join().expect("canceller");
}

fn v2_only_is_refused(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let engine = open(kind, &temp.path().join("engine"));
    let source = Source::from_torrent(&v2_single("Example Manga v01.cbz", 10)).expect("valid v2");
    let Source::Torrent(meta) = source.clone() else {
        unreachable!()
    };
    assert_eq!(
        engine.inspect(source, &InspectOptions::default()),
        Err(EngineError::Unsupported("v2-only torrents"))
    );
    assert_eq!(
        engine.add(request(meta, &[0], true)),
        Err(EngineError::Unsupported("v2-only torrents"))
    );
    assert_eq!(
        fs::read_dir(temp.path().join("engine"))
            .expect("read")
            .count(),
        1
    );
}

fn add_select_pause_resume_remove(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let engine = open(kind, &root);
    let fx = fixture(2);
    let meta = inspect(&*engine, &fx.torrent);
    let hash = meta.info_hashes.primary();
    let size = |i: usize| fx.files[i].1.len() as u64;

    for bad in [&[][..], &[3], &[0, 9]] {
        assert_eq!(
            engine.add(request(meta.clone(), bad, true)),
            Err(EngineError::InvalidSelection),
            "{bad:?}"
        );
    }
    assert!(
        !root.join(hash.to_string()).exists(),
        "refused adds leave no folder"
    );

    assert_eq!(
        engine.add(request(meta.clone(), &[1, 0, 0], true)),
        Ok(hash)
    );
    let stats = wait_for(&*engine, hash, SHORT, "paused", |s| {
        s.state == TorrentState::Paused
    });
    assert_eq!(stats.selected_bytes, size(0) + size(1));
    assert_eq!(stats.have_bytes, 0);
    assert!(!stats.is_finished());

    // Its own folder, named by the info hash, and nothing else but state.
    let folder = root.join(hash.to_string());
    assert!(fs::symlink_metadata(&folder).expect("folder").is_dir());
    let mut names: Vec<_> = fs::read_dir(&root)
        .expect("read")
        .map(|e| e.expect("entry").file_name().into_string().expect("utf-8"))
        .collect();
    names.sort();
    assert_eq!(names, [".state".to_owned(), hash.to_string()]);

    assert_eq!(
        engine.add(request(meta.clone(), &[0], true)),
        Err(EngineError::AlreadyAdded)
    );

    engine.select(hash, &[2]).expect("select");
    wait_for(&*engine, hash, SHORT, "new selection", |s| {
        s.selected_bytes == size(2)
    });
    assert_eq!(engine.select(hash, &[]), Err(EngineError::InvalidSelection));
    assert_eq!(
        engine.select(hash, &[7]),
        Err(EngineError::InvalidSelection)
    );

    engine.resume(hash).expect("resume");
    wait_for(&*engine, hash, SHORT, "downloading", |s| {
        s.state == TorrentState::Downloading
    });
    engine.resume(hash).expect("resume twice is fine");
    engine.pause(hash).expect("pause");
    wait_for(&*engine, hash, SHORT, "paused again", |s| {
        s.state == TorrentState::Paused
    });
    engine.pause(hash).expect("pause twice is fine");

    // Removing keeps the folder unless asked.
    engine
        .remove(hash, RemoveData::Keep, RootKind::Manga)
        .expect("remove");
    assert_eq!(engine.stats().len(), 0);
    assert!(folder.is_dir());
    // A leftover folder blocks a new add until it is deleted.
    assert_eq!(
        engine.add(request(meta.clone(), &[0], true)),
        Err(EngineError::FolderExists)
    );
    engine
        .remove(hash, RemoveData::Delete, RootKind::Manga)
        .expect("delete the leftover");
    assert!(!folder.exists());
    assert_eq!(
        engine.remove(hash, RemoveData::Delete, RootKind::Manga),
        Err(EngineError::NotFound)
    );
    for call in [
        engine.pause(hash),
        engine.resume(hash),
        engine.select(hash, &[0]),
    ] {
        assert_eq!(call, Err(EngineError::NotFound));
    }

    // Removed with its data in one go.
    engine.add(request(meta, &[0], false)).expect("add again");
    assert!(folder.is_dir());
    engine
        .remove(hash, RemoveData::Delete, RootKind::Manga)
        .expect("remove");
    assert!(!folder.exists());
    assert_eq!(fs::read_dir(root.join(".state")).expect("read").count(), 0);
}

fn stats_stream(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let engine = open(kind, &temp.path().join("engine"));
    let rx = engine.subscribe();
    let first = rx.recv_blocking().expect("first snapshot");
    assert_eq!(first.len(), 0);
    let meta = inspect(&*engine, &fixture(3).torrent);
    let hash = engine.add(request(meta, &[0], true)).expect("add");
    let end = Instant::now() + SHORT;
    loop {
        assert!(Instant::now() < end, "no snapshot with the torrent");
        if let Ok(snapshot) = rx.try_recv()
            && snapshot.iter().any(|s| s.info_hash == hash)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    engine.shutdown();
    assert_eq!(engine.stats().len(), 0);
    // A stream asked for after shutdown has already ended.
    assert!(engine.subscribe().recv_blocking().is_err());
    // The stream ends with the engine.
    let end = Instant::now() + SHORT;
    while rx.recv_blocking().is_ok() {
        assert!(Instant::now() < end, "stream never ended");
    }
    assert_eq!(engine.pause(hash), Err(EngineError::Stopped));
}

fn network_settings(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let engine = open(kind, &temp.path().join("engine"));
    assert_eq!(engine.network(), offline());
    let empty = NetworkSettings {
        listen: Listen::On {
            address: [127, 0, 0, 1].into(),
            #[allow(clippy::reversed_empty_ranges, reason = "the point")]
            ports: 7000..=6999,
        },
        ..offline()
    };
    assert_eq!(
        engine.set_network(empty),
        Err(EngineError::Settings("listen ports"))
    );
    let listening = NetworkSettings::local_only();
    let meta = inspect(&*engine, &fixture(4).torrent);
    let hash = engine.add(request(meta, &[0], true)).expect("add");
    engine.set_network(listening.clone()).expect("apply");
    assert_eq!(engine.network(), listening);
    // The torrent survives the change.
    wait_for(&*engine, hash, SHORT, "kept", |s| {
        s.state == TorrentState::Paused
    });
}

fn restart_resumes_and_reports(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let (kept, gone, broken);
    {
        let engine = open(kind, &root);
        let a = inspect(&*engine, &fixture(5).torrent);
        let b = inspect(&*engine, &fixture(6).torrent);
        let c = inspect(
            &*engine,
            &v1_single("Example Manga v09.cbz", &common::cbz(7, 2)),
        );
        kept = engine.add(request(a, &[0, 2], true)).expect("add a");
        gone = engine.add(request(b, &[1], false)).expect("add b");
        broken = engine.add(request(c, &[0], true)).expect("add c");
        engine.shutdown();
    }
    fs::remove_dir_all(root.join(gone.to_string())).expect("remove by hand");
    fs::write(
        root.join(".state").join(format!("{broken}.state")),
        "garbage",
    )
    .expect("corrupt");

    let engine = open(kind, &root);
    let kept_stats = wait_for(&*engine, kept, SHORT, "kept resumes paused", |s| {
        s.state == TorrentState::Paused
    });
    let fx = fixture(5);
    assert_eq!(
        kept_stats.selected_bytes,
        (fx.files[0].1.len() + fx.files[2].1.len()) as u64
    );
    wait_for(&*engine, gone, SHORT, "missing folder", |s| {
        s.state == TorrentState::Failed(Failure::FolderMissing)
    });
    wait_for(&*engine, broken, SHORT, "bad state", |s| {
        s.state == TorrentState::Failed(Failure::BadState)
    });
    // Not downloaded again behind the user's back.
    assert!(!root.join(gone.to_string()).exists());
    assert!(engine.resume(gone).is_err());
    assert!(engine.resume(broken).is_err());
    // Pausing them is harmless, in both engines.
    engine.pause(broken).expect("pause broken");
    // A failed one can still be removed.
    engine
        .remove(gone, RemoveData::Delete, RootKind::Manga)
        .expect("remove gone");
    engine
        .remove(broken, RemoveData::Delete, RootKind::Manga)
        .expect("remove broken");
    assert_eq!(engine.stats().len(), 1);
}

/// Stopping takes well under a second, seeding torrents and all, so the
/// app's quit can wait for it; what was seeded comes back complete, with
/// its upload counted.
fn a_stop_is_quick_and_keeps_the_counts(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..offline()
    };
    let (engine, metas) =
        complete_torrents(kind, &root, &network, &clock, &[(51, None), (52, None)]);
    for meta in &metas {
        let hash = meta.info_hashes.primary();
        engine.resume(hash).expect("resume");
        wait_for(&*engine, hash, SHORT, "seeding", |s| {
            s.state == TorrentState::Seeding
        });
    }
    clock.advance(2 * HOUR);
    let started = Instant::now();
    engine.shutdown();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(1), "the stop took {took:?}");
    drop(engine);
    let hash = metas[0].info_hashes.primary();
    let engine = reopen_complete(kind, &root, &network, &clock, hash);
    let stats = wait_for(&*engine, hash, SHORT, "back complete", |s| {
        s.is_finished() && s.state != TorrentState::Checking
    });
    assert!(stats.seeding_time >= HOUR, "{stats:?}");
    engine.shutdown();
}

/// A symlink where a torrent's folder goes is refused, and deleting it
/// removes the link, never what it points to.
fn symlinked_folder_is_not_followed(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let engine = open(kind, &root);
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).expect("mkdir");
    fs::write(outside.join("keep.txt"), "the user's").expect("write");
    let meta = inspect(&*engine, &fixture(8).torrent);
    let hash = meta.info_hashes.primary();
    std::os::unix::fs::symlink(&outside, root.join(hash.to_string())).expect("symlink");
    assert_eq!(
        engine.add(request(meta, &[0], false)),
        Err(EngineError::FolderExists)
    );
    engine
        .remove(hash, RemoveData::Delete, RootKind::Manga)
        .expect("remove link");
    assert!(!root.join(hash.to_string()).exists());
    assert_eq!(tree(&outside), [outside.join("keep.txt")]);

    // A saved torrent whose folder is swapped for a symlink before a
    // restart is not resumed into it.
    let meta = inspect(&*engine, &fixture(8).torrent);
    engine.add(request(meta, &[0], false)).expect("add");
    engine.shutdown();
    drop(engine);
    let folder = root.join(hash.to_string());
    fs::remove_dir_all(&folder).expect("remove");
    std::os::unix::fs::symlink(&outside, &folder).expect("symlink");
    let engine = open(kind, &root);
    wait_for(&*engine, hash, SHORT, "refused folder", |s| {
        s.state == TorrentState::Failed(Failure::FolderMissing)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(tree(&outside), [outside.join("keep.txt")]);
}

/// Metainfo changed after validation (its fields are public) is caught
/// before anything is written.
fn altered_metainfo_is_refused(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let engine = open(kind, &root);
    let meta = inspect(&*engine, &fixture(9).torrent);
    let mut escape = meta.clone();
    escape.files[0].path = vec!["..".to_owned(), "evil.cbz".to_owned()];
    let mut renamed = meta.clone();
    renamed.info_hashes = domain::download::InfoHashes::from_v1([3; 20]);
    // A tracker the validator would have dropped: one on the LAN.
    let mut lan_tracker = meta.clone();
    lan_tracker
        .trackers
        .push("http://192.168.0.1:6969/announce".to_owned());
    for altered in [escape, renamed, lan_tracker] {
        assert_eq!(
            engine.inspect(Source::Torrent(altered.clone()), &InspectOptions::default()),
            Err(EngineError::Mismatch("metainfo"))
        );
        assert_eq!(
            engine.add(request(altered, &[0], false)),
            Err(EngineError::Mismatch("metainfo"))
        );
    }
    assert_eq!(fs::read_dir(&root).expect("read").count(), 1, "only .state");
    assert_eq!(
        fs::read_dir(temp.path()).expect("read").count(),
        1,
        "only the root"
    );
}

/// A selection that would leave less than the margin free is refused,
/// on add and when a selection grows, before anything is written.
fn no_space_is_refused(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let engine = open(kind, &root);
    let stat = rustix::fs::statvfs(temp.path()).expect("statvfs");
    let free = stat.f_bavail * stat.f_frsize;
    // More than is free, yet within the validator's 256 GiB cap.
    let huge = free + 2 * torrent::FREE_SPACE_MARGIN;
    let cap = torrent::metainfo::Limits::DEFAULT.max_total_size - 1024;
    assert!(
        huge <= cap,
        "this test needs a temp folder with less than 254 GiB free; set TMPDIR"
    );
    let piece = 64 * 1024 * 1024;
    let total = huge + 10;
    let pieces = usize::try_from(total.div_ceil(piece)).expect("fits") * 20;
    let file = |path: &str, length: u64| {
        d(vec![
            ("length", B::I(i64::try_from(length).expect("fits"))),
            ("path", B::L(vec![s(path)])),
        ])
    };
    let bytes = enc(&d(vec![(
        "info",
        d(vec![
            (
                "files",
                B::L(vec![
                    file("Example Manga v01.cbz", 10),
                    file("Example Manga v02.cbz", huge),
                ]),
            ),
            ("name", s("Example Manga")),
            ("piece length", B::I(i64::try_from(piece).expect("fits"))),
            ("pieces", B::S(vec![0; pieces])),
        ]),
    )]));
    let meta = inspect(&*engine, &bytes);
    let hash = meta.info_hashes.primary();
    let refused = engine.add(request(meta.clone(), &[1], true));
    assert!(
        matches!(refused, Err(EngineError::NoSpace { needed, .. }) if needed == huge),
        "{refused:?}"
    );
    assert!(!root.join(hash.to_string()).exists(), "no folder");
    assert_eq!(fs::read_dir(root.join(".state")).expect("read").count(), 0);

    engine
        .add(request(meta, &[0], true))
        .expect("the small file fits");
    let grown = engine.select(hash, &[0, 1]);
    assert!(
        matches!(grown, Err(EngineError::NoSpace { needed, .. }) if needed == huge),
        "{grown:?}"
    );
    // The old selection stands.
    wait_for(&*engine, hash, SHORT, "unchanged", |s| {
        s.selected_bytes == 10
    });
}

fn unsafe_roots_are_refused(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    fs::create_dir(&root).expect("mkdir");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o750)).expect("chmod");
    let opened = match kind {
        Kind::Fake => FakeEngine::with_root(&root).map(|_| ()),
        Kind::Session => {
            torrent::Session::start(torrent::SessionConfig::new(root.clone())).map(|_| ())
        }
    };
    assert_eq!(opened, Err(EngineError::UnsafeRoot("open to other users")));
}

/// Seeding stops at the time limit; the time counts only while seeding,
/// carries over a restart, and a finished torrent stays finished, files
/// kept, until it is removed.
fn seeding_ends_by_time_and_survives_restarts(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits {
            ratio: None,
            time: Some(HOUR),
        },
        ..offline()
    };
    let (engine, metas) = complete_torrents(kind, &root, &network, &clock, &[(40, None)]);
    let hash = metas[0].info_hashes.primary();
    engine.resume(hash).expect("resume");
    let seeding = |s: &torrent::Stats| s.state == TorrentState::Seeding;
    wait_for(&*engine, hash, SHORT, "seeding", seeding);
    let stats = wait_for(&*engine, hash, SHORT, "limits", seeding);
    assert_eq!(stats.seed_limits, network.seeding);
    assert_eq!(stats.seeding_time, Duration::ZERO);

    clock.advance(Duration::from_mins(40));
    wait_for(&*engine, hash, SHORT, "40 minutes", |s| {
        seeding(s) && s.seeding_time == Duration::from_mins(40)
    });

    // Paused time is not seeding time.
    engine.pause(hash).expect("pause");
    wait_for(&*engine, hash, SHORT, "paused", |s| {
        s.state == TorrentState::Paused
    });
    clock.advance(5 * HOUR);
    engine.resume(hash).expect("resume");
    let stats = wait_for(&*engine, hash, SHORT, "seeding again", seeding);
    assert_eq!(stats.seeding_time, Duration::from_mins(40));

    // A restart keeps the count, even the part too recent for a periodic
    // save: shutting down saves it.
    let saved = Duration::from_mins(42);
    clock.advance(Duration::from_mins(2));
    wait_for(&*engine, hash, SHORT, "saved", |s| s.seeding_time == saved);
    let kept = saved + Duration::from_secs(30);
    clock.advance(Duration::from_secs(30));
    wait_for(&*engine, hash, SHORT, "30 s more", |s| {
        s.seeding_time == kept
    });
    engine.shutdown();
    drop(engine);
    let engine = reopen_complete(kind, &root, &network, &clock, hash);
    let stats = wait_for(&*engine, hash, SHORT, "seeding after restart", seeding);
    assert_eq!(stats.seeding_time, kept);

    clock.advance(Duration::from_mins(18));
    let stats = wait_for(&*engine, hash, SHORT, "finished", |s| {
        s.state == TorrentState::Finished(SeedEnd::Time)
    });
    assert!(stats.seeding_time >= HOUR);
    assert!(stats.is_finished(), "{stats:?}");
    let folder = root.join(hash.to_string());
    let fx = fixture(40);
    assert_eq!(
        fs::read(folder.join("Example Manga v01.cbz")).expect("kept"),
        fx.files[0].1
    );

    // Final: nothing starts it again, but files added to it
    // ([`a_finished_torrent_reopens_for_more_files`]); a selection that
    // adds none leaves it as it is.
    assert_eq!(engine.resume(hash), Err(EngineError::Finished));
    assert_eq!(engine.select(hash, &[0]), Ok(()));
    assert_eq!(
        engine
            .stats()
            .iter()
            .find(|s| s.info_hash == hash)
            .map(|s| s.state.clone()),
        Some(TorrentState::Finished(SeedEnd::Time))
    );
    assert_eq!(
        engine.set_seeding(hash, Some(SeedLimits::UNLIMITED)),
        Err(EngineError::Finished)
    );
    engine
        .pause(hash)
        .expect("pausing a finished torrent is harmless");
    engine.stop_seeding(hash).expect("already stopped");
    engine.shutdown();
    drop(engine);
    let engine = open_with(kind, &root, &network, &clock);
    std::thread::sleep(Duration::from_millis(300));
    let stats = wait_for(&*engine, hash, SHORT, "still finished", |s| {
        s.state == TorrentState::Finished(SeedEnd::Time)
    });
    assert_eq!(stats.have_bytes, stats.selected_bytes);
    assert_eq!(engine.resume(hash), Err(EngineError::Finished));
    engine
        .remove(hash, RemoveData::Delete, RootKind::Manga)
        .expect("remove");
    assert!(!folder.exists());
    assert_eq!(engine.stats().len(), 0);
}

/// Files added to a torrent done seeding (another episode of a cached
/// batch) reopen it: no longer finished, after a restart included, it
/// fetches them, keeping what it has. A selection it cannot take leaves
/// it finished.
fn a_finished_torrent_reopens_for_more_files(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = offline();
    let fx = fixture(46);
    let hash;
    {
        let engine = open_with(kind, &root, &network, &clock);
        let meta = inspect(&*engine, &fx.torrent);
        hash = engine.add(request(meta, &[0], true)).expect("add");
        // The first file whole, and of the second only what shares its
        // last piece, so the first checks complete and the second does
        // not.
        let len = fx.files[0].1.len();
        let shared = (len.div_ceil(PIECE) * PIECE - len).min(fx.files[1].1.len() - 1);
        for (i, upto) in [(0, len), (1, shared)] {
            let (path, bytes) = &fx.files[i];
            let file = path
                .iter()
                .fold(root.join(hash.to_string()), |p, c| p.join(c));
            fs::write(file, &bytes[..upto]).expect("write");
        }
        engine.shutdown();
    }
    let engine = reopen_complete(kind, &root, &network, &clock, hash);
    engine.resume(hash).expect("resume");
    wait_for(&*engine, hash, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    engine.stop_seeding(hash).expect("stop");
    let finished = |s: &torrent::Stats| s.state == TorrentState::Finished(SeedEnd::Stopped);
    wait_for(&*engine, hash, SHORT, "finished", finished);
    assert_eq!(
        engine.select(hash, &[0, 9]),
        Err(EngineError::InvalidSelection)
    );
    wait_for(&*engine, hash, SHORT, "still finished", finished);

    engine.select(hash, &[0, 1]).expect("reopened");
    let wanted = u64::try_from(fx.files[0].1.len() + fx.files[1].1.len()).expect("size");
    let stats = wait_for(&*engine, hash, SHORT, "fetching the new file", |s| {
        s.state == TorrentState::Downloading
    });
    assert_eq!(stats.selected_bytes, wanted);
    assert!(!stats.is_finished());
    assert_eq!(engine.resume(hash), Ok(()), "a torrent like any other");
    engine.shutdown();
    drop(engine);
    let engine = open_with(kind, &root, &network, &clock);
    let stats = wait_for(&*engine, hash, SHORT, "fetching after a restart", |s| {
        s.state == TorrentState::Downloading
    });
    assert_eq!(stats.selected_bytes, wanted);
    engine.shutdown();
}

/// Opens the engine again on `root`. The fake forgets what it has across
/// a restart, as it never reads the files, so it is told; the session
/// checks them. Either way the torrent comes back complete.
fn reopen_complete(
    kind: Kind,
    root: &Path,
    network: &NetworkSettings,
    clock: &Arc<ManualClock>,
    hash: domain::download::InfoHash,
) -> Box<dyn Engine> {
    match kind {
        Kind::Session => open_with(kind, root, network, clock),
        Kind::Fake => {
            let clock: Arc<dyn Clock> = clock.clone();
            let fake = FakeEngine::with_root(root)
                .expect("fake engine")
                .with_clock(clock);
            fake.set_network(network.clone()).expect("settings");
            fake.complete(hash).expect("complete");
            Box::new(fake)
        }
    }
}

/// A torrent's own limits win over the default, the default applies
/// live, and the user can stop seeding at any time once complete.
fn seeding_overrides_and_stop(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..offline()
    };
    let (engine, metas) = complete_torrents(
        kind,
        &root,
        &network,
        &clock,
        &[(41, None), (42, Some(SeedLimits::UNLIMITED)), (43, None)],
    );
    let [a, b, c] = [0, 1, 2].map(|i| metas[i].info_hashes.primary());
    for hash in [a, b, c] {
        engine.resume(hash).expect("resume");
        wait_for(&*engine, hash, SHORT, "seeding", |s| {
            s.state == TorrentState::Seeding
        });
    }

    // No seeding by default from now on: a and c finish, b has its own.
    let no_seeding = NetworkSettings {
        seeding: SeedLimits::NONE,
        ..network.clone()
    };
    engine.set_network(no_seeding.clone()).expect("live");
    for hash in [a, c] {
        wait_for(&*engine, hash, SHORT, "finished by the default", |s| {
            s.state == TorrentState::Finished(SeedEnd::Ratio)
        });
    }
    std::thread::sleep(Duration::from_millis(300));
    clock.advance(1000 * HOUR);
    let stats = wait_for(&*engine, b, SHORT, "b keeps seeding", |s| {
        s.state == TorrentState::Seeding
    });
    assert_eq!(stats.seed_limits, SeedLimits::UNLIMITED);

    // Back on the default: b finishes too.
    engine.set_seeding(b, None).expect("default");
    wait_for(&*engine, b, SHORT, "b on the default", |s| {
        s.state == TorrentState::Finished(SeedEnd::Ratio)
    });

    // An incomplete torrent cannot stop seeding; a seeding one can.
    let meta = inspect(&*engine, &fixture(44).torrent);
    let partial = engine.add(request(meta, &[0], true)).expect("add");
    assert_eq!(engine.stop_seeding(partial), Err(EngineError::NotComplete));
    let ratio = Ratio::from_hundredths(250);
    let own = SeedLimits {
        ratio: Some(ratio),
        time: None,
    };
    engine.set_seeding(partial, Some(own)).expect("own limits");
    // Added paused, the session still checks its files first: Checking
    // for a moment, longer on a busy machine, then Paused.
    let stats = wait_for(&*engine, partial, SHORT, "own limits", |s| {
        s.seed_limits == own && s.state != TorrentState::Checking
    });
    assert_eq!(stats.state, TorrentState::Paused);
    assert_eq!(engine.set_seeding(a, None), Err(EngineError::Finished));

    // stop_seeding, on the paused but complete seeder from a fresh set.
    engine
        .set_network(network.clone())
        .expect("unlimited again");
    let temp2 = tempfile::tempdir().expect("temp");
    let root2 = temp2.path().join("engine");
    let (engine2, metas2) = complete_torrents(kind, &root2, &network, &clock, &[(45, None)]);
    let other = metas2[0].info_hashes.primary();
    engine2.resume(other).expect("resume");
    wait_for(&*engine2, other, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    engine2.stop_seeding(other).expect("stop");
    wait_for(&*engine2, other, SHORT, "stopped", |s| {
        s.state == TorrentState::Finished(SeedEnd::Stopped)
    });
    assert!(root2.join(other.to_string()).is_dir(), "files kept");
    for hash in [a, b, c, partial] {
        engine
            .remove(hash, RemoveData::Delete, RootKind::Manga)
            .expect("remove");
    }
}

/// A private torrent (BEP 27) is read as private, reaches the engine as
/// private, and has no ratio limit by default while the time limit
/// stays; its own limits and a default of no seeding still apply.
fn private_torrents_have_no_ratio_limit_by_default(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits::DEFAULT,
        ..offline()
    };
    let engine = open_with(kind, &root, &network, &clock);
    let private = inspect(&*engine, &fixture_with(46, true).torrent);
    let public = inspect(&*engine, &fixture(47).torrent);
    assert!(private.private);
    assert!(!public.private);
    let own = SeedLimits {
        ratio: Some(Ratio::from_hundredths(300)),
        time: None,
    };
    let mut hashes = Vec::new();
    for (meta, seeding) in [
        (private.clone(), None),
        (public, None),
        (private, Some(own)),
    ] {
        if seeding.is_some() {
            // The same private torrent again, now with its own limits.
            engine
                .remove(hashes[0], RemoveData::Delete, RootKind::Manga)
                .expect("remove");
        }
        let all: Vec<usize> = (0..meta.files.len()).collect();
        hashes.push(
            engine
                .add(AddRequest {
                    seeding,
                    ..request(meta, &all, true)
                })
                .expect("add"),
        );
    }
    let stats = |hash| wait_for(&*engine, hash, SHORT, "listed", |_| true);
    let p = stats(hashes[2]);
    assert!(p.private);
    assert_eq!(p.seed_limits, own, "its own limits win");
    assert!(!p.ratio_waived);
    let q = stats(hashes[1]);
    assert!(!q.private);
    assert_eq!(q.seed_limits, SeedLimits::DEFAULT);
    assert!(!q.ratio_waived);
    engine.set_seeding(hashes[2], None).expect("default");
    let p = wait_for(&*engine, hashes[2], SHORT, "private default", |s| {
        s.seed_limits.ratio.is_none()
    });
    assert_eq!(p.seed_limits.time, SeedLimits::DEFAULT.time);
    assert!(p.ratio_waived, "the private default took the ratio away");
    // Its own limits with no ratio are not the private default's doing.
    let no_ratio = SeedLimits {
        ratio: None,
        time: Some(HOUR),
    };
    engine
        .set_seeding(hashes[2], Some(no_ratio))
        .expect("own limits");
    let p = wait_for(&*engine, hashes[2], SHORT, "own limits", |s| {
        s.seed_limits == no_ratio
    });
    assert!(!p.ratio_waived);
    engine.set_seeding(hashes[2], None).expect("default again");

    // A default of no seeding is not overridden.
    engine
        .set_network(NetworkSettings {
            seeding: SeedLimits::NONE,
            ..network.clone()
        })
        .expect("live");
    wait_for(&*engine, hashes[2], SHORT, "no seeding", |s| {
        s.seed_limits == SeedLimits::NONE
    });
    engine.shutdown();
}

/// Rate caps: 0 is no cap, a cap below one block is raised to one, and
/// caps apply without restarting anything.
fn rate_limits_are_checked_and_apply_live(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let engine = open(kind, &temp.path().join("engine"));
    assert_eq!(
        RateLimits::from_bytes_per_second(0, 0),
        RateLimits::default()
    );
    // A cap below one block is raised to one block, and reads back so.
    let small = NetworkSettings {
        rate_limits: RateLimits::from_bytes_per_second(1, 16 * 1024 - 1),
        ..offline()
    };
    engine.set_network(small).expect("rounded up");
    assert_eq!(
        engine.network().rate_limits,
        RateLimits::from_bytes_per_second(torrent::MIN_RATE_LIMIT, torrent::MIN_RATE_LIMIT)
    );
    engine.set_network(offline()).expect("no caps");
    assert_eq!(engine.network(), offline());
    let meta = inspect(&*engine, &fixture(46).torrent);
    let hash = engine.add(request(meta, &[0], false)).expect("add");
    let capped = NetworkSettings {
        rate_limits: RateLimits::from_bytes_per_second(64 * 1024, torrent::MIN_RATE_LIMIT),
        ..offline()
    };
    assert!(!offline().needs_restart(&capped));
    engine.set_network(capped.clone()).expect("caps");
    assert_eq!(engine.network(), capped);
    wait_for(&*engine, hash, SHORT, "kept", |s| {
        s.state == TorrentState::Downloading
    });
}

/// Saved counts at their largest, as a damaged or hostile state file may
/// hold, saturate instead of overflowing on the next tick.
fn huge_saved_counts_saturate(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..offline()
    };
    let (engine, metas) = complete_torrents(kind, &root, &network, &clock, &[(48, None)]);
    let hash = metas[0].info_hashes.primary();
    engine.shutdown();
    drop(engine);
    let state_file = root.join(".state").join(format!("{hash}.state"));
    let text = fs::read_to_string(&state_file).expect("state");
    let text: String = text
        .lines()
        .map(|line| match line.split_once(' ') {
            Some(("uploaded" | "seeding", _)) => {
                format!("{} {}\n", line.split(' ').next().expect("key"), u64::MAX)
            }
            _ => format!("{line}\n"),
        })
        .collect();
    fs::write(&state_file, text).expect("write");

    let engine = reopen_complete(kind, &root, &network, &clock, hash);
    engine.resume(hash).expect("resume");
    wait_for(&*engine, hash, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    clock.advance(HOUR);
    std::thread::sleep(Duration::from_millis(200));
    clock.advance(HOUR);
    // Each call ticks: one that overflowed would fail here.
    engine.pause(hash).expect("pause");
    let stats = wait_for(&*engine, hash, SHORT, "paused", |s| {
        s.state == TorrentState::Paused
    });
    assert!(stats.seeding_time >= Duration::from_secs(u64::MAX));
    assert_eq!(stats.uploaded_bytes, u64::MAX);
}

/// A torrent finished while its state could not be saved is still saved
/// as finished later, so the next start does not seed it again.
fn a_finish_saved_late_is_still_final(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..offline()
    };
    let (engine, metas) = complete_torrents(kind, &root, &network, &clock, &[(49, None)]);
    let hash = metas[0].info_hashes.primary();
    engine.resume(hash).expect("resume");
    wait_for(&*engine, hash, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    let state_dir = root.join(".state");
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o500)).expect("chmod");
    let probe = state_dir.join("probe");
    if fs::File::create(&probe).is_ok() {
        // Running as root: the mode does not stop the save.
        fs::remove_file(probe).expect("rm");
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
        return;
    }
    assert!(
        matches!(engine.stop_seeding(hash), Err(EngineError::Io(..))),
        "the save fails"
    );
    wait_for(&*engine, hash, SHORT, "finished anyway", |s| {
        s.state == TorrentState::Finished(SeedEnd::Stopped)
    });
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    if matches!(kind, Kind::Session) {
        // The real engine tries again on its next ticks, not only at
        // shutdown: a crash now would not seed it again either.
        let file = state_dir.join(format!("{hash}.state"));
        let deadline = Instant::now() + SHORT;
        while !fs::read_to_string(&file)
            .expect("state")
            .contains("finished stopped")
        {
            assert!(Instant::now() < deadline, "never saved as finished");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    engine.shutdown();
    drop(engine);
    let engine = reopen_complete(kind, &root, &network, &clock, hash);
    wait_for(&*engine, hash, SHORT, "still finished", |s| {
        s.state == TorrentState::Finished(SeedEnd::Stopped)
    });
    assert_eq!(engine.resume(hash), Err(EngineError::Finished));
}

/// Every root an app has: manga, anime and the stream cache.
fn all_roots(base: &Path) -> Roots {
    Roots {
        manga: Some(base.join("Manga/.engine")),
        anime: Some(base.join("Anime/.engine")),
        cache: Some(base.join("cache/stream")),
    }
}

/// An engine on `roots`; the fake moves by copying when `copy` is set.
fn open_roots(kind: Kind, roots: &Roots, copy: bool) -> Box<dyn Engine> {
    match kind {
        Kind::Fake => {
            let mut fake = FakeEngine::with_roots(roots).expect("fake engine");
            if copy {
                fake = fake.copying_moves();
            }
            fake.set_network(offline()).expect("settings");
            Box::new(fake)
        }
        Kind::Session => Box::new(
            Session::start(SessionConfig {
                network: offline(),
                stats_interval: Duration::from_millis(50),
                ..SessionConfig::with_roots(roots.clone())
            })
            .expect("engine starts"),
        ),
    }
}

fn root_of(engine: &dyn Engine, hash: domain::download::InfoHash) -> Option<RootKind> {
    engine
        .stats()
        .into_iter()
        .find(|s| s.info_hash == hash)
        .map(|s| s.root)
}

/// Each torrent's folder is made in the root it asks for, and the next
/// start finds it there; a root the engine lacks is refused, and what is
/// saved in it waits, unseen, for a start that has it.
fn each_kind_has_its_root(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let roots = all_roots(temp.path());
    let mut hashes = Vec::new();
    {
        let engine = open_roots(kind, &roots, false);
        for (seed, root) in [
            (21, RootKind::Manga),
            (22, RootKind::Anime),
            (23, RootKind::Cache),
        ] {
            let meta = inspect(&*engine, &fixture(seed).torrent);
            let hash = engine
                .add(AddRequest {
                    root,
                    ..request(meta, &[0], true)
                })
                .expect("add");
            for (other, path) in roots.iter() {
                assert_eq!(
                    path.join(hash.to_string()).is_dir(),
                    other == root,
                    "{root} in {other}"
                );
            }
            assert_eq!(root_of(&*engine, hash), Some(root));
            hashes.push((hash, root));
        }
        engine.shutdown();
    }
    let engine = open_roots(kind, &roots, false);
    for &(hash, root) in &hashes {
        assert_eq!(root_of(&*engine, hash), Some(root));
    }
    engine.shutdown();
    // Only the manga root this time.
    let engine = open(kind, roots.manga.as_deref().expect("manga"));
    assert_eq!(engine.stats().len(), 1);
    assert_eq!(root_of(&*engine, hashes[0].0), Some(RootKind::Manga));
    let meta = inspect(&*engine, &fixture(24).torrent);
    assert_eq!(
        engine.add(AddRequest {
            root: RootKind::Cache,
            ..request(meta, &[0], true)
        }),
        Err(EngineError::NoRoot(RootKind::Cache))
    );
    assert_eq!(
        engine.move_to(hashes[0].0, RootKind::Anime),
        Err(EngineError::NoRoot(RootKind::Anime))
    );
    engine.shutdown();
    let engine = open_roots(kind, &roots, false);
    assert_eq!(engine.stats().len(), 3);
}

/// "Keep": a complete cached torrent moves to the anime root, renamed or
/// copied, nothing fetched again (there are no peers), and seeds from
/// there; the next start finds it there. A paused one stays paused.
fn a_cached_torrent_moves_to_the_library_and_seeds_there(kind: Kind) {
    let copies: &[bool] = match kind {
        Kind::Fake => &[false, true],
        Kind::Session => &[false],
    };
    for &copy in copies {
        let temp = tempfile::tempdir().expect("temp");
        let roots = all_roots(temp.path());
        let fx = fixture(31);
        let hash;
        {
            let engine = open_roots(kind, &roots, copy);
            let meta = inspect(&*engine, &fx.torrent);
            let all: Vec<usize> = (0..meta.files.len()).collect();
            hash = engine
                .add(AddRequest {
                    root: RootKind::Cache,
                    ..request(meta, &all, true)
                })
                .expect("add");
            let folder = roots.cache.as_ref().expect("cache").join(hash.to_string());
            for (path, bytes) in &fx.files {
                let file = path.iter().fold(folder.clone(), |p, c| p.join(c));
                fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
                fs::write(file, bytes).expect("write");
            }
            engine.shutdown();
        }
        let engine = open_roots(kind, &roots, copy);
        if let Kind::Fake = kind {
            // The fake reads only sizes; its check finds them all.
            wait_for(
                &*engine,
                hash,
                SHORT,
                "complete",
                torrent::Stats::is_finished,
            );
        }
        engine.resume(hash).expect("resume");
        wait_for(&*engine, hash, SHORT, "seeding", |s| {
            s.state == TorrentState::Seeding
        });
        engine.move_to(hash, RootKind::Anime).expect("moved");
        assert_eq!(root_of(&*engine, hash), Some(RootKind::Anime));
        let stats = wait_for(&*engine, hash, SHORT, "seeding again", |s| {
            s.state == TorrentState::Seeding
        });
        assert_eq!(stats.root, RootKind::Anime);
        assert!(stats.is_finished());
        let moved = roots.anime.as_ref().expect("anime").join(hash.to_string());
        for (path, bytes) in &fx.files {
            let file = path.iter().fold(moved.clone(), |p, c| p.join(c));
            assert_eq!(&fs::read(file).expect("read"), bytes);
        }
        let cache = roots.cache.as_ref().expect("cache");
        assert!(!cache.join(hash.to_string()).exists());
        assert!(!cache.join(".state").join(format!("{hash}.state")).exists());
        // Moving it where it is does nothing; a torrent the engine does
        // not know is not found.
        engine.move_to(hash, RootKind::Anime).expect("no-op");
        engine.pause(hash).expect("pause");
        engine.shutdown();
        let engine = open_roots(kind, &roots, copy);
        let stats = wait_for(&*engine, hash, SHORT, "paused in anime", |s| {
            s.state == TorrentState::Paused
        });
        assert_eq!(stats.root, RootKind::Anime);
        let other = inspect(&*engine, &fixture(32).torrent)
            .info_hashes
            .primary();
        assert_eq!(
            engine.move_to(other, RootKind::Anime),
            Err(EngineError::NotFound)
        );
    }
}

/// Runs `f` on a thread of its own and waits [`SHORT`] for it: a call
/// that waits on a held move fails the test rather than hanging it.
fn within<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(SHORT)
        .unwrap_or_else(|_| panic!("{what} waited for the move"))
}

/// An engine on `roots` whose moves wait before they copy until the hold
/// is dropped.
fn open_held(kind: Kind, roots: &Roots) -> (Arc<dyn Engine>, torrent::fake::MoveHold) {
    match kind {
        Kind::Fake => {
            let fake = FakeEngine::with_roots(roots)
                .expect("fake engine")
                .copying_moves();
            fake.set_network(offline()).expect("settings");
            let hold = fake.hold_moves();
            (Arc::new(fake), hold)
        }
        Kind::Session => {
            let session = Session::start(SessionConfig {
                network: offline(),
                stats_interval: Duration::from_millis(50),
                ..SessionConfig::with_roots(roots.clone())
            })
            .expect("engine starts");
            let hold = session.hold_moves();
            (Arc::new(session), hold)
        }
    }
}

/// A move held at its copy, as a slow disk holds it, holds up nothing
/// else: the engine answers and takes other torrents, and the torrent is
/// moving, in the root it leaves with what it had, every call on it
/// refused until it is in place, where it then seeds.
fn a_slow_move_holds_up_nothing_else(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let roots = all_roots(temp.path());
    let fx = fixture(33);
    let hash;
    {
        let engine = open_roots(kind, &roots, false);
        let meta = inspect(&*engine, &fx.torrent);
        let all: Vec<usize> = (0..meta.files.len()).collect();
        hash = engine
            .add(AddRequest {
                root: RootKind::Cache,
                ..request(meta, &all, true)
            })
            .expect("add");
        let folder = roots.cache.as_ref().expect("cache").join(hash.to_string());
        for (path, bytes) in &fx.files {
            let file = path.iter().fold(folder.clone(), |p, c| p.join(c));
            fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            fs::write(file, bytes).expect("write");
        }
        engine.shutdown();
    }
    let (engine, hold) = open_held(kind, &roots);
    wait_for(
        &*engine,
        hash,
        SHORT,
        "complete",
        torrent::Stats::is_finished,
    );
    engine.resume(hash).expect("resume");
    let before = wait_for(&*engine, hash, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    let keep = {
        let engine = Arc::clone(&engine);
        std::thread::spawn(move || engine.move_to(hash, RootKind::Anime))
    };
    let deadline = Instant::now() + SHORT;
    let moving = loop {
        let engine = Arc::clone(&engine);
        let stats = within("stats", move || engine.stats());
        if let Some(s) = stats
            .into_iter()
            .find(|s| s.info_hash == hash && s.state == TorrentState::Moving)
        {
            break s;
        }
        assert!(Instant::now() < deadline, "never moving");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(moving.root, RootKind::Cache);
    assert_eq!(moving.have_bytes, before.selected_bytes);
    // Calls on it wait for nothing: refused.
    let e = Arc::clone(&engine);
    let refused = within("calls on it", move || {
        [
            e.select(hash, &[0]),
            e.pause(hash),
            e.resume(hash),
            e.stop_seeding(hash),
            e.set_seeding(hash, None),
            e.move_to(hash, RootKind::Manga),
            e.remove(hash, RemoveData::Delete, RootKind::Cache),
        ]
    });
    for result in refused {
        assert_eq!(result, Err(EngineError::Moving));
    }
    // Another torrent comes and goes meanwhile.
    let e = Arc::clone(&engine);
    let other = inspect(&*engine, &fixture(34).torrent);
    within("another torrent", move || {
        let other = e.add(request(other, &[0], true)).expect("add");
        e.remove(other, RemoveData::Delete, RootKind::Manga)
            .expect("remove");
    });
    assert!(
        roots
            .cache
            .as_ref()
            .expect("cache")
            .join(hash.to_string())
            .is_dir()
    );
    drop(hold);
    keep.join().expect("keep").expect("moved");
    let stats = wait_for(&*engine, hash, SHORT, "seeding in anime", |s| {
        s.state == TorrentState::Seeding && s.root == RootKind::Anime
    });
    assert!(stats.is_finished());
    let moved = roots.anime.as_ref().expect("anime").join(hash.to_string());
    for (path, bytes) in &fx.files {
        let file = path.iter().fold(moved.clone(), |p, c| p.join(c));
        assert_eq!(&fs::read(file).expect("read"), bytes);
    }
    engine.shutdown();
}

/// On start, whatever no saved torrent names goes from the cache root,
/// and stays in a library root; a move an earlier run journalled and
/// committed is finished.
fn the_cache_is_swept_and_moves_are_settled_on_start(kind: Kind) {
    let temp = tempfile::tempdir().expect("temp");
    let roots = all_roots(temp.path());
    let (cached, kept, moving);
    {
        let engine = open_roots(kind, &roots, false);
        let add = |seed, root| {
            let meta = inspect(&*engine, &fixture(seed).torrent);
            engine
                .add(AddRequest {
                    root,
                    ..request(meta, &[0], true)
                })
                .expect("add")
        };
        cached = add(41, RootKind::Cache);
        kept = add(42, RootKind::Manga);
        moving = add(43, RootKind::Cache);
        engine.shutdown();
    }
    let (cache, manga, anime) = (
        roots.cache.clone().expect("cache"),
        roots.manga.clone().expect("manga"),
        roots.anime.clone().expect("anime"),
    );
    // Left by hand, or by a run cut short: a folder without a state, and
    // a file of no torrent, in the cache and in the library root.
    let orphan = inspect(
        &*open(kind, &temp.path().join("other")),
        &fixture(44).torrent,
    )
    .info_hashes
    .primary();
    for root in [&cache, &manga] {
        fs::create_dir(root.join(orphan.to_string())).expect("mkdir");
        fs::write(root.join(orphan.to_string()).join("a.cbz"), b"a").expect("write");
        fs::write(root.join("stray.cbz"), b"s").expect("write");
    }
    // A move to the anime root committed (renamed) but not saved there.
    fs::rename(
        cache.join(moving.to_string()),
        anime.join(moving.to_string()),
    )
    .expect("rename");
    // The journal names the kind and the folder, canonical, in hex.
    let mut folder = String::new();
    for b in fs::canonicalize(&anime)
        .expect("canonical")
        .as_os_str()
        .as_encoded_bytes()
    {
        let _ = std::fmt::Write::write_fmt(&mut folder, format_args!("{b:02x}"));
    }
    fs::write(
        cache.join(".state").join(format!("{moving}.move")),
        format!("teno-engine-move 2\nanime\n{folder}\n"), // Format tag: keeps the former name (ADR 0036).
    )
    .expect("journal");
    let engine = open_roots(kind, &roots, false);
    assert_eq!(root_of(&*engine, cached), Some(RootKind::Cache));
    assert_eq!(root_of(&*engine, kept), Some(RootKind::Manga));
    let stats = wait_for(&*engine, moving, SHORT, "moved", |s| {
        s.state == TorrentState::Paused
    });
    assert_eq!(stats.root, RootKind::Anime);
    assert!(!cache.join(orphan.to_string()).exists());
    assert!(!cache.join("stray.cbz").exists());
    assert!(!cache.join(".state").join(format!("{moving}.move")).exists());
    assert!(
        !cache
            .join(".state")
            .join(format!("{moving}.state"))
            .exists()
    );
    assert!(
        anime
            .join(".state")
            .join(format!("{moving}.state"))
            .exists()
    );
    // The library root's leftovers are never deleted on their own.
    assert!(manga.join(orphan.to_string()).join("a.cbz").exists());
    assert!(manga.join("stray.cbz").exists());
}

/// A torrent the engine no longer has is looked for only in the root
/// named: a folder of its name in another root, a library root above
/// all, is not that root's to lose (ADR 0026).
fn a_leftover_goes_only_from_the_root_named(kind: Kind) {
    use std::os::unix::fs::DirBuilderExt as _;
    let temp = tempfile::tempdir().expect("temp");
    let roots = all_roots(temp.path());
    let engine = open_roots(kind, &roots, false);
    let meta = inspect(&*engine, &fixture(41).torrent);
    let hash = meta.info_hashes.primary();
    let leftover = |path: &Option<std::path::PathBuf>| {
        let folder = path.as_ref().expect("root").join(hash.to_string());
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .expect("mkdir");
        fs::write(folder.join("Example Anime - 01.mkv"), b"fictional").expect("write");
        folder
    };
    let (anime, cache) = (leftover(&roots.anime), leftover(&roots.cache));
    engine
        .remove(hash, RemoveData::Delete, RootKind::Cache)
        .expect("the cache's leftover");
    assert!(!cache.exists());
    assert_eq!(
        fs::read(anime.join("Example Anime - 01.mkv")).expect("kept"),
        b"fictional"
    );
    // An add to the cache that finds its folder taken, as an add cut
    // short leaves it, deletes that one only.
    let cache = leftover(&roots.cache);
    assert_eq!(
        engine.add(AddRequest {
            root: RootKind::Cache,
            ..request(meta.clone(), &[0], true)
        }),
        Err(EngineError::FolderExists)
    );
    engine
        .remove(hash, RemoveData::Delete, RootKind::Cache)
        .expect("the cache's leftover");
    assert!(!cache.exists());
    assert!(anime.is_dir());
    // Named, the anime root's goes too.
    engine
        .remove(hash, RemoveData::Delete, RootKind::Anime)
        .expect("the anime leftover");
    assert!(!anime.exists());
    assert_eq!(
        engine.remove(hash, RemoveData::Delete, RootKind::Manga),
        Err(EngineError::NotFound)
    );
    // A saved state alone, left by another run, goes from the root named
    // and nowhere else.
    let state = |root: RootKind| {
        roots
            .get(root)
            .expect("root")
            .join(".state")
            .join(format!("{hash}.state"))
    };
    for root in [RootKind::Anime, RootKind::Cache] {
        let saved = FakeEngine::with_roots(&Roots {
            manga: None,
            anime: (root == RootKind::Anime).then(|| roots.anime.clone().expect("anime")),
            cache: (root == RootKind::Cache).then(|| roots.cache.clone().expect("cache")),
        })
        .expect("one root");
        saved
            .add(AddRequest {
                root,
                ..request(meta.clone(), &[0], true)
            })
            .expect("saved");
        saved.shutdown();
        fs::remove_dir(roots.get(root).expect("root").join(hash.to_string())).expect("rmdir");
    }
    assert!(state(RootKind::Anime).exists() && state(RootKind::Cache).exists());
    engine
        .remove(hash, RemoveData::Keep, RootKind::Cache)
        .expect("the cache's state");
    assert!(!state(RootKind::Cache).exists());
    assert!(state(RootKind::Anime).exists());
    engine.shutdown();
}

macro_rules! contract {
    ($($name:ident),* $(,)?) => {
        mod fake {
            $(#[test] fn $name() { super::$name(super::Kind::Fake) })*
        }
        mod session {
            $(#[test] fn $name() { super::$name(super::Kind::Session) })*
        }
    };
}

contract!(
    inspect_lists_the_files,
    magnets_need_a_peer_source_and_time_out,
    v2_only_is_refused,
    add_select_pause_resume_remove,
    stats_stream,
    network_settings,
    restart_resumes_and_reports,
    symlinked_folder_is_not_followed,
    altered_metainfo_is_refused,
    no_space_is_refused,
    unsafe_roots_are_refused,
    seeding_ends_by_time_and_survives_restarts,
    seeding_overrides_and_stop,
    a_stop_is_quick_and_keeps_the_counts,
    rate_limits_are_checked_and_apply_live,
    huge_saved_counts_saturate,
    a_finish_saved_late_is_still_final,
    a_finished_torrent_reopens_for_more_files,
    each_kind_has_its_root,
    a_cached_torrent_moves_to_the_library_and_seeds_there,
    a_slow_move_holds_up_nothing_else,
    the_cache_is_swept_and_moves_are_settled_on_start,
    private_torrents_have_no_ratio_limit_by_default,
    a_leftover_goes_only_from_the_root_named,
);

/// Snapshots published from several threads at once reach a reader in
/// the order they were taken: the upload count, which only grows, never
/// goes back. A reader given an older snapshot last would apply a stale
/// state, as a download service failing a complete download for a
/// "downloading" taken before it completed.
#[test]
fn fake_snapshots_from_many_threads_never_go_back() {
    let fake = FakeEngine::new();
    let meta = inspect(&fake, &fixture(49).torrent);
    let hash = fake.add(request(meta, &[0], false)).expect("add");
    let rx = fake.subscribe();
    let total = 4 * 2000;
    std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let mut last = 0;
            let mut seen = 0_usize;
            // Until the newest count arrives.
            while last < total {
                let Ok(stats) = rx.recv_blocking() else { break };
                let Some(now) = stats.iter().find(|s| s.info_hash == hash) else {
                    continue;
                };
                assert!(
                    now.uploaded_bytes >= last,
                    "an older snapshot came last: {} after {last}",
                    now.uploaded_bytes
                );
                last = now.uploaded_bytes;
                seen += 1;
            }
            (last, seen)
        });
        let writers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    for _ in 0..2000 {
                        fake.add_uploaded(hash, 1).expect("upload");
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().expect("writer");
        }
        // One more snapshot, the newest, so the reader always ends.
        fake.set_rates(hash, 0, 0).expect("rates");
        let (last, seen) = reader.join().expect("reader");
        assert!(seen > 0, "nothing was read");
        assert_eq!(last, total, "the last snapshot is the newest");
    });
}

/// A private torrent seeds past the default ratio and stops at the
/// default time instead.
#[test]
fn fake_private_torrent_seeds_past_the_ratio_until_the_time() {
    let temp = tempfile::tempdir().expect("temp");
    let clock = Arc::new(ManualClock::new());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let fake = FakeEngine::with_root(&temp.path().join("engine"))
        .expect("fake")
        .with_clock(dyn_clock);
    fake.set_network(NetworkSettings {
        seeding: SeedLimits::DEFAULT,
        ..offline()
    })
    .expect("settings");
    let meta = inspect(&fake, &fixture_with(48, true).torrent);
    let hash = fake.add(request(meta, &[0], false)).expect("add");
    fake.complete(hash).expect("complete");
    let size = wait_for(&fake, hash, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    })
    .selected_bytes;
    fake.add_uploaded(hash, size * 5).expect("upload");
    std::thread::sleep(Duration::from_millis(300));
    let stats = wait_for(&fake, hash, SHORT, "counted", |s| {
        s.uploaded_bytes == size * 5
    });
    assert_eq!(
        stats.state,
        TorrentState::Seeding,
        "ratio 5 does not end it"
    );
    clock.advance(SeedLimits::DEFAULT.time.expect("a time limit"));
    wait_for(&fake, hash, SHORT, "time reached", |s| {
        s.state == TorrentState::Finished(SeedEnd::Time)
    });
    fake.shutdown();
}

/// The ratio counts uploads over every run, and the fake's rates are
/// held to the caps (the real engine's caps are in the swarm tests).
#[test]
fn fake_ratio_counts_uploads_over_restarts() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let clock = Arc::new(ManualClock::new());
    let network = NetworkSettings {
        seeding: SeedLimits {
            ratio: Some(Ratio::from_hundredths(100)),
            time: None,
        },
        rate_limits: RateLimits::from_bytes_per_second(32 * 1024, 20 * 1024),
        ..offline()
    };
    let as_fake = |root: &Path| {
        let clock: Arc<dyn Clock> = clock.clone();
        let fake = FakeEngine::with_root(root).expect("fake").with_clock(clock);
        fake.set_network(network.clone()).expect("settings");
        fake
    };
    let fake = as_fake(&root);
    let meta = inspect(&fake, &fixture(47).torrent);
    let hash = fake.add(request(meta, &[0], false)).expect("add");
    fake.set_rates(hash, 1_000_000, 1_000_000).expect("rates");
    let stats = wait_for(&fake, hash, SHORT, "downloading", |s| {
        s.state == TorrentState::Downloading
    });
    assert_eq!(
        (stats.download_rate, stats.upload_rate),
        (32 * 1024, 20 * 1024)
    );
    fake.complete(hash).expect("complete");
    let size = stats.selected_bytes;
    fake.add_uploaded(hash, size / 2).expect("upload");
    let stats = wait_for(&fake, hash, SHORT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    assert_eq!(stats.download_rate, 0, "nothing to receive");
    assert!((stats.ratio() - 0.5).abs() < 0.01, "{}", stats.ratio());
    fake.shutdown();
    drop(fake);

    let fake = as_fake(&root);
    let stats = wait_for(&fake, hash, SHORT, "back", |_| true);
    assert_eq!(stats.uploaded_bytes, size / 2);
    fake.complete(hash).expect("complete");
    fake.add_uploaded(hash, size - size / 2 - 1)
        .expect("upload");
    wait_for(&fake, hash, SHORT, "just short", |s| {
        s.state == TorrentState::Seeding
    });
    fake.add_uploaded(hash, 1).expect("upload");
    let stats = wait_for(&fake, hash, SHORT, "ratio reached", |s| {
        s.state == TorrentState::Finished(SeedEnd::Ratio)
    });
    assert_eq!(stats.uploaded_bytes, size);
    assert!((stats.ratio() - 1.0).abs() < f64::EPSILON);
    assert_eq!(stats.upload_rate, 0);
}

/// Torrents whose paths would leave their folder, or break on disk, are
/// refused before any engine sees them: `Source` only holds validated
/// metainfo. The v2 cases include the `..` beside a single-file leaf that
/// a past review found.
#[test]
fn hostile_paths_never_reach_an_engine() {
    let multi = |path: Vec<B>| {
        enc(&d(vec![(
            "info",
            d(vec![
                (
                    "files",
                    B::L(vec![d(vec![("length", B::I(10)), ("path", B::L(path))])]),
                ),
                ("name", s("Example Manga")),
                ("piece length", common::len(PIECE)),
                ("pieces", B::S(vec![1; 20])),
            ]),
        )]))
    };
    let raw = |v: &[u8]| B::S(v.to_vec());
    let cases: Vec<(&str, Vec<u8>, NameError)> = vec![
        (
            "dot-dot",
            multi(vec![s(".."), s("evil.cbz")]),
            NameError::Dots,
        ),
        (
            "absolute",
            multi(vec![s("/etc/evil.cbz")]),
            NameError::Separator,
        ),
        (
            "empty first",
            multi(vec![s(""), s("etc"), s("x.cbz")]),
            NameError::Empty,
        ),
        (
            "backslash",
            multi(vec![s("..\\evil.cbz")]),
            NameError::Separator,
        ),
        ("nul", multi(vec![raw(b"a\0b.cbz")]), NameError::Control),
        (
            "device name",
            multi(vec![s("CON.cbz")]),
            NameError::DeviceName,
        ),
        ("reserved", multi(vec![s("a:b.cbz")]), NameError::Reserved),
    ];
    for (what, bytes, expected) in cases {
        assert_eq!(
            Source::from_torrent(&bytes).map(|_| ()),
            Err(EngineError::Metainfo(MetainfoError::Name(expected))),
            "{what}"
        );
    }

    // v2: a `..` folder in the tree, and one beside a single file's leaf.
    let leaf = |len: i64| {
        d(vec![(
            "",
            d(vec![
                ("length", B::I(len)),
                ("pieces root", B::S(vec![7; 32])),
            ]),
        )])
    };
    let v2 = |name: &str, tree: B| {
        enc(&d(vec![(
            "info",
            d(vec![
                ("file tree", tree),
                ("meta version", B::I(2)),
                ("name", s(name)),
                ("piece length", common::len(PIECE)),
            ]),
        )]))
    };
    let dotdot = v2(
        "Example Manga",
        d(vec![("..", d(vec![("x.cbz", leaf(10))]))]),
    );
    assert_eq!(
        Source::from_torrent(&dotdot).map(|_| ()),
        Err(EngineError::Metainfo(MetainfoError::Name(NameError::Dots)))
    );
    let B::D(mut escape) = leaf(10) else {
        unreachable!()
    };
    escape.insert(b"..".to_vec(), d(vec![("evil.cbz", leaf(10))]));
    let beside = v2("x.cbz", d(vec![("x.cbz", B::D(escape))]));
    assert!(Source::from_torrent(&beside).is_err());
}

/// Whether the engine calls `peer`, a listener on 127.0.0.1 standing in
/// for a host on the user's network, within `within`.
fn calls_peer(allow_lan: bool, within: Duration) -> bool {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let peer = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    peer.set_nonblocking(true).expect("nonblocking");
    let engine = common::session(
        &root,
        NetworkSettings {
            allow_lan,
            ..offline()
        },
    );
    let meta = inspect(&engine, &fixture(11).torrent);
    engine
        .add(AddRequest {
            peers: vec![peer.local_addr().expect("addr")],
            ..request(meta, &[0], false)
        })
        .expect("add");
    // The blocklist file is read at start and gone afterwards.
    assert_eq!(
        fs::read_dir(root.join(".state"))
            .expect("read")
            .filter_map(Result::ok)
            .filter(|e| e.file_name() == "blocked-networks")
            .count(),
        0
    );
    let end = Instant::now() + within;
    while Instant::now() < end {
        if peer.accept().is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Peers on local or private addresses are never called unless the user
/// allows the LAN, wherever the address came from; the same peer is
/// called once allowed, so the refusal is the blocklist's doing.
#[test]
fn lan_peers_are_refused_unless_allowed() {
    assert!(calls_peer(true, SHORT), "allowed: the peer is called");
    assert!(
        !calls_peer(false, Duration::from_secs(3)),
        "refused: the peer is never called"
    );
}

/// Whether a peer at `from` that knows the torrent gets the engine's
/// handshake back from a listener on every interface of `listen`'s
/// family, within `within`. librqbit answers a handshake for a torrent
/// it has and closes the connection otherwise.
fn answers_inbound(
    allow_lan: bool,
    listen: std::net::IpAddr,
    from: std::net::IpAddr,
    within: Duration,
) -> bool {
    use std::io::{Read as _, Write as _};
    let temp = tempfile::tempdir().expect("temp");
    let port = std::net::TcpListener::bind((listen, 0))
        .and_then(|l| l.local_addr())
        .expect("a free port")
        .port();
    let engine = common::session(
        &temp.path().join("engine"),
        NetworkSettings {
            listen: Listen::On {
                address: listen,
                ports: port..=port,
            },
            allow_lan,
            ..offline()
        },
    );
    let meta = inspect(&engine, &fixture(12).torrent);
    let Some(domain::download::InfoHash::V1(hash)) = meta.info_hashes.v1() else {
        unreachable!("the fixture is v1")
    };
    engine.add(request(meta, &[0], false)).expect("add");
    let mut hello = vec![19];
    hello.extend_from_slice(b"BitTorrent protocol");
    hello.extend_from_slice(&[0; 8]);
    hello.extend_from_slice(&hash);
    hello.extend_from_slice(b"-XX0000-000000000000");
    let end = Instant::now() + within;
    while Instant::now() < end {
        if let Ok(mut peer) =
            std::net::TcpStream::connect_timeout(&SocketAddr::new(from, port), SHORT)
        {
            peer.set_read_timeout(Some(Duration::from_secs(1)))
                .expect("timeout");
            let mut answer = [0; 68];
            if peer.write_all(&hello).is_ok()
                && peer.read_exact(&mut answer).is_ok()
                && answer[28..48] == hash
            {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// A listener on every interface takes the LAN rule with it: a peer on
/// a local address gets no answer unless the LAN is allowed, through an
/// IPv4 listener, and through the dual-stack one, where an IPv4 peer
/// arrives as an IPv4-mapped IPv6 address. The same peer is answered
/// once allowed, so the refusal is the blocklist's doing.
#[test]
fn lan_peers_cannot_connect_in_unless_allowed() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let v4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert!(answers_inbound(true, v4, loopback, SHORT), "allowed, IPv4");
    assert!(
        !answers_inbound(false, v4, loopback, Duration::from_secs(3)),
        "refused, IPv4"
    );
    if std::net::TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)).is_err() {
        return;
    }
    let both = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
    assert!(
        answers_inbound(true, both, loopback, SHORT),
        "allowed, mapped"
    );
    assert!(
        !answers_inbound(false, both, loopback, Duration::from_secs(3)),
        "refused, mapped"
    );
    let v6_loopback = IpAddr::V6(Ipv6Addr::LOCALHOST);
    if answers_inbound(true, both, v6_loopback, SHORT) {
        assert!(
            !answers_inbound(false, both, v6_loopback, Duration::from_secs(3)),
            "refused, IPv6"
        );
    }
}
