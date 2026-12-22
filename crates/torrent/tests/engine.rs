// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine contract, run against the in-memory fake and the librqbit
//! session alike. No test here reaches the network: DHT and trackers are
//! off, nothing listens, and the only peers named are closed ports on
//! 127.0.0.1.

mod common;

use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use domain::magnet::Magnet;
use torrent::fake::FakeEngine;
use torrent::metainfo::MetainfoError;
use torrent::names::NameError;
use torrent::{
    AddRequest, Cancel, Engine, EngineError, Failure, InspectOptions, Listen, NetworkSettings,
    RemoveData, Source, TorrentState,
};

use common::{B, PIECE, d, enc, fixture, offline, s, tree, v1_single, v2_single, wait_for};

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
    engine.remove(hash, RemoveData::Keep).expect("remove");
    assert_eq!(engine.stats().len(), 0);
    assert!(folder.is_dir());
    // A leftover folder blocks a new add until it is deleted.
    assert_eq!(
        engine.add(request(meta.clone(), &[0], true)),
        Err(EngineError::FolderExists)
    );
    engine
        .remove(hash, RemoveData::Delete)
        .expect("delete the leftover");
    assert!(!folder.exists());
    assert_eq!(
        engine.remove(hash, RemoveData::Delete),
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
    engine.remove(hash, RemoveData::Delete).expect("remove");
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
        .remove(gone, RemoveData::Delete)
        .expect("remove gone");
    engine
        .remove(broken, RemoveData::Delete)
        .expect("remove broken");
    assert_eq!(engine.stats().len(), 1);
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
        .remove(hash, RemoveData::Delete)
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
);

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
