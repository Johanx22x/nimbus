// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A local swarm: librqbit sessions on 127.0.0.1 passing a generated,
//! fictional CBZ to each other. No DHT, no other peer, and no tracker
//! but a fake one on this machine. The
//! tests are named `slow_` and must each finish within 60 s
//! (.config/nextest.toml enforces it).

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use domain::magnet::Magnet;
use torrent::metainfo::MetainfoError;
#[cfg(unix)]
use torrent::names::NameError;
use torrent::{
    AddRequest, Engine, EngineError, InspectOptions, NetworkSettings, RateLimits, Ratio, RootKind,
    SeedEnd, SeedLimits, Session, Source, TorrentState,
};

use common::{fixture, session, tree, wait_for};

const WAIT: Duration = Duration::from_secs(20);

/// A seeder for `torrent`: added paused, its files written into the
/// folder the engine made, then restarted so it checks them.
fn seeder(root: &Path, torrent: &[u8], files: &[(Vec<&str>, Vec<u8>)]) -> Session {
    seeder_with(root, torrent, files, &NetworkSettings::local_only())
}

fn seeder_with(
    root: &Path,
    torrent: &[u8],
    files: &[(Vec<&str>, Vec<u8>)],
    network: &NetworkSettings,
) -> Session {
    let hash;
    {
        let engine = session(root, network.clone());
        let meta = engine
            .inspect(
                Source::from_torrent(torrent).expect("valid"),
                &InspectOptions::default(),
            )
            .expect("inspect");
        hash = meta.info_hashes.primary();
        let all: Vec<usize> = (0..meta.files.len()).collect();
        engine
            .add(AddRequest {
                metainfo: meta,
                selected: all,
                paused: true,
                peers: Vec::new(),
                seeding: None,
                root: RootKind::Manga,
            })
            .expect("add");
        let folder = engine
            .root(RootKind::Manga)
            .expect("root")
            .join(hash.to_string());
        for (path, bytes) in files {
            let file = path.iter().fold(folder.clone(), |p, c| p.join(c));
            fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            fs::write(file, bytes).expect("write");
        }
        engine.shutdown();
    }
    let engine = session(root, network.clone());
    engine.resume(hash).expect("resume");
    wait_for(&engine, hash, WAIT, "seeder seeding", |s| {
        s.state == TorrentState::Seeding
    });
    engine
}

#[test]
fn slow_a_magnet_link_downloads_the_selected_volume_and_resumes() {
    let temp = tempfile::tempdir().expect("temp");
    let fx = fixture(20);
    let seed = seeder(&temp.path().join("seeder"), &fx.torrent, &fx.files);
    let seed_addr = seed.listen_addr().expect("seeder listens");
    assert!(seed_addr.ip().is_loopback());

    let hash = Source::from_torrent(&fx.torrent)
        .expect("valid")
        .info_hash();
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hash}")).expect("magnet");
    let root = temp.path().join("leecher");
    {
        let leech = session(&root, NetworkSettings::local_only());
        let meta = leech
            .inspect(
                Source::Magnet(magnet),
                &InspectOptions {
                    peers: vec![seed_addr],
                    ..InspectOptions::default()
                },
            )
            .expect("metadata from the seeder");
        assert_eq!(meta.info_hashes.primary(), hash);
        assert_eq!(meta.files.len(), 3);
        assert_eq!(meta.files[1].path, ["Example Manga v02.cbz"]);
        assert_eq!(meta.trackers.len(), 0);

        leech
            .add(AddRequest {
                metainfo: meta,
                selected: vec![1],
                paused: false,
                peers: vec![seed_addr],
                seeding: None,
                root: RootKind::Manga,
            })
            .expect("add");
        let done = wait_for(&leech, hash, WAIT, "download", |s| {
            s.state == TorrentState::Seeding
        });
        assert_eq!(done.have_bytes, fx.files[1].1.len() as u64);
        assert!(done.is_finished());

        let folder = root.join(hash.to_string());
        assert_eq!(
            fs::read(folder.join("Example Manga v02.cbz")).expect("volume"),
            fx.files[1].1
        );
        // Every file it wrote is in the torrent's folder or our state.
        let state = root.join(".state");
        for path in tree(&root) {
            assert!(
                path.starts_with(&folder) || path.starts_with(&state),
                "{path:?} is outside the torrent's folder"
            );
            let meta = fs::symlink_metadata(&path).expect("lstat");
            assert!(!meta.file_type().is_symlink(), "{path:?} is a link");
        }
        // The first volume was not selected: at most the piece it shares
        // with the second was fetched, never the whole of it.
        let first = fs::read(folder.join("Example Manga v01.cbz")).unwrap_or_default();
        assert_ne!(first, fx.files[0].1);
        leech.shutdown();
    }

    // Restarted with no peer at all, it finds its data on disk again.
    seed.shutdown();
    let leech = session(&root, NetworkSettings::local_only());
    let resumed = wait_for(&leech, hash, WAIT, "resume from disk", |s| {
        s.state == TorrentState::Seeding
    });
    assert_eq!(resumed.have_bytes, fx.files[1].1.len() as u64);
}

/// A fake HTTP tracker on 127.0.0.1 that answers every announce with
/// `peer`, sending each request's first line to `seen`.
fn http_tracker(peer: SocketAddr, seen: mpsc::Sender<String>) -> SocketAddr {
    let SocketAddr::V4(v4) = peer else {
        panic!("an IPv4 seeder")
    };
    let mut body = b"d8:intervali1800e5:peers6:".to_vec();
    body.extend_from_slice(&v4.ip().octets());
    body.extend_from_slice(&v4.port().to_be_bytes());
    body.push(b'e');
    http_tracker_answering(body, seen)
}

/// A fake HTTP tracker on 127.0.0.1 that answers every announce with
/// `body`, sending each request's first line to `seen`.
fn http_tracker_answering(body: Vec<u8>, seen: mpsc::Sender<String>) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let _ = seen.send(first);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    addr
}

/// A magnet link whose only peer source is an HTTP tracker: the announce
/// goes through our own client (`torrent::trackers`), by a tracker name
/// that resolves to this machine, and the peer it returns serves the
/// metadata. With LAN peers allowed, as a tracker on this machine needs.
#[test]
fn slow_a_magnet_link_finds_its_seeder_through_an_http_tracker() {
    let temp = tempfile::tempdir().expect("temp");
    let fx = fixture(4);
    let seed = seeder(&temp.path().join("seeder"), &fx.torrent, &fx.files);
    let seed_addr = seed.listen_addr().expect("seeder listens");
    let (tx, announces) = mpsc::channel();
    let tracker = http_tracker(seed_addr, tx);
    torrent::trackers::resolve_tracker_name_for_tests(
        "tracker.example.test",
        vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
    );

    let hash = Source::from_torrent(&fx.torrent)
        .expect("valid")
        .info_hash();
    let magnet = Magnet::parse(&format!(
        "magnet:?xt=urn:btih:{hash}&tr=http%3A%2F%2Ftracker.example.test%3A{}%2Fannounce",
        tracker.port()
    ))
    .expect("magnet");
    assert_eq!(magnet.trackers().len(), 1);
    let leech = session(
        &temp.path().join("leecher"),
        NetworkSettings {
            trackers: true,
            ..NetworkSettings::local_only()
        },
    );
    let meta = leech
        .inspect(Source::Magnet(magnet), &InspectOptions::default())
        .expect("metadata through the tracker's peer");
    assert_eq!(meta.info_hashes.primary(), hash);
    let first = announces.recv_timeout(WAIT).expect("an announce");
    assert!(first.starts_with("GET /announce?info_hash="), "{first}");
    assert!(first.contains("&peer_id=-rQ9100-"), "{first}");
    leech.shutdown();
    seed.shutdown();
}

/// A tracker answering an interval of 0 is announced to again only a
/// minute later: the patched tracker crate's floor (ADR 0029), without
/// which the engine would announce in a loop.
#[test]
fn slow_a_tracker_asking_for_no_interval_is_not_announced_to_in_a_loop() {
    let temp = tempfile::tempdir().expect("temp");
    let (tx, announces) = mpsc::channel();
    let tracker = http_tracker_answering(b"d8:intervali0e5:peers0:e".to_vec(), tx);
    torrent::trackers::resolve_tracker_name_for_tests(
        "eager-tracker.example.test",
        vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
    );
    let magnet = Magnet::parse(&format!(
        "magnet:?xt=urn:btih:{}&tr=http%3A%2F%2Feager-tracker.example.test%3A{}%2Fannounce",
        "ab".repeat(20),
        tracker.port()
    ))
    .expect("magnet");
    let leech = session(
        &temp.path().join("leecher"),
        NetworkSettings {
            trackers: true,
            ..NetworkSettings::local_only()
        },
    );
    let options = InspectOptions {
        timeout: Duration::from_secs(4),
        ..InspectOptions::default()
    };
    assert!(leech.inspect(Source::Magnet(magnet), &options).is_err());
    leech.shutdown();
    let first = announces.recv_timeout(WAIT).expect("an announce");
    assert!(first.starts_with("GET /announce?info_hash="), "{first}");
    let again = announces.try_iter().count();
    assert_eq!(again, 0, "announced {again} more times in 4 s");
}

/// A download whose last selected file shares a piece with an empty file
/// before it reaches 100%. librqbit 9.1.0 credits a finished piece only
/// to the files up to the first one that does not touch it, so an empty
/// file in the middle of a piece leaves the next file short of that
/// piece in its per-file counts for as long as the torrent runs: the
/// download sat just under 100% for good, though every piece was there.
#[test]
fn slow_a_volume_after_an_empty_file_counts_in_full() {
    let temp = tempfile::tempdir().expect("temp");
    // 16 KiB pieces: the first volume ends inside the second piece, the
    // empty file sits there too, and the second volume starts there.
    let first = common::noise(60, 20_000);
    let second = common::noise(61, 30_000);
    let files: Vec<(Vec<&str>, Vec<u8>)> = vec![
        (vec!["Example Manga v01.cbz"], first.clone()),
        (vec!["empty.txt"], Vec::new()),
        (vec!["Example Manga v02.cbz"], second.clone()),
    ];
    let refs: Vec<(&[&str], &[u8])> = files
        .iter()
        .map(|(p, b)| (p.as_slice(), b.as_slice()))
        .collect();
    let torrent = common::v1_multi("Example Manga", &refs);
    let seed = seeder(&temp.path().join("seeder"), &torrent, &files);
    let seed_addr = seed.listen_addr().expect("seeder listens");

    let leech = session(&temp.path().join("leecher"), NetworkSettings::local_only());
    let meta = leech
        .inspect(
            Source::from_torrent(&torrent).expect("valid"),
            &InspectOptions::default(),
        )
        .expect("inspect");
    let hash = meta.info_hashes.primary();
    leech
        .add(AddRequest {
            metainfo: meta,
            selected: vec![0, 2],
            paused: false,
            peers: vec![seed_addr],
            seeding: None,
            root: RootKind::Manga,
        })
        .expect("add");
    let done = wait_for(&leech, hash, WAIT, "download", |s| {
        s.state == TorrentState::Seeding
    });
    let folder = leech
        .root(RootKind::Manga)
        .expect("root")
        .join(hash.to_string());
    assert_eq!(
        fs::read(folder.join("Example Manga v02.cbz")).expect("volume"),
        second
    );
    assert_eq!(done.selected_bytes, (first.len() + second.len()) as u64);
    assert_eq!(done.have_bytes, done.selected_bytes, "{done:?}");
    assert!(done.is_finished());
    leech.shutdown();
    seed.shutdown();
}

/// Metadata fetched for a magnet link goes through our validator, not
/// only librqbit's: a raw librqbit seeder offers a torrent with a newline
/// in a file name, which librqbit accepts (spike S3, finding 8). Not on
/// Windows, where the seeder cannot make a file of that name.
#[cfg(unix)]
#[test]
fn slow_fetched_metadata_is_validated() {
    let temp = tempfile::tempdir().expect("temp");
    let data = common::cbz(30, 2);
    let bad = common::v1_multi("Example Manga", &[(&["bad\nname.cbz"], &data)]);
    assert!(Source::from_torrent(&bad).is_err(), "our check refuses it");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let raw_dir = temp.path().join("raw");
    fs::create_dir(&raw_dir).expect("mkdir");
    let (raw, addr, hash) = runtime.block_on(async {
        let raw = librqbit::Session::new_with_opts(
            raw_dir.clone(),
            librqbit::SessionOptions {
                dht: None,
                disable_trackers: true,
                persistence: None,
                listen: Some(librqbit::ListenerOptions {
                    mode: librqbit::ListenerMode::TcpOnly,
                    listen_addr: "127.0.0.1:0".parse().expect("addr"),
                    ipv4_only: true,
                    ..Default::default()
                }),
                disable_local_service_discovery: true,
                ipv4_only: true,
                ..Default::default()
            },
        )
        .await
        .expect("raw session");
        let handle = raw
            .add_torrent(
                librqbit::AddTorrent::TorrentFileBytes(bad.clone().into()),
                Some(librqbit::AddTorrentOptions {
                    output_folder: Some(raw_dir.join("t").to_string_lossy().into_owned()),
                    disable_trackers: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .expect("raw add")
            .into_handle()
            .expect("handle");
        handle.wait_until_initialized().await.expect("initialised");
        let addr = raw.listen_addr().expect("raw listens");
        (Arc::clone(&raw), addr, handle.info_hash().as_string())
    });

    let leech = session(&temp.path().join("leecher"), NetworkSettings::local_only());
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hash}")).expect("magnet");
    let result = leech.inspect(
        Source::Magnet(magnet),
        &InspectOptions {
            peers: vec![addr],
            timeout: WAIT,
            ..InspectOptions::default()
        },
    );
    assert_eq!(
        result.map(|_| ()),
        Err(EngineError::Metainfo(MetainfoError::Name(
            NameError::Control
        )))
    );
    assert_eq!(leech.stats().len(), 0);
    leech.shutdown();
    runtime.block_on(raw.stop());
}

/// One fictional volume large enough for a rate cap to show: about
/// 400 KiB, or six seconds at 64 KiB/s.
fn big_volume() -> common::Fixture {
    let data = common::cbz(50, 20);
    common::Fixture {
        torrent: common::v1_single("Example Manga v10.cbz", &data),
        files: vec![(vec!["Example Manga v10.cbz"], data)],
    }
}

const CAP: u32 = 64 * 1024;

/// Seconds the cap allows for `bytes`, less the one-second burst
/// librqbit's limiter starts with, and some slack.
#[allow(clippy::cast_precision_loss, reason = "a rough bound")]
fn least_time(bytes: usize) -> Duration {
    let secs = (bytes as f64 / f64::from(CAP) - 1.0) * 0.8;
    Duration::from_secs_f64(secs.max(0.0))
}

/// Downloads the big volume from `seed` into a new session on `root`
/// and returns how long it took.
fn download(root: &Path, seed: &Session, network: NetworkSettings, torrent: &[u8]) -> Duration {
    let leech = session(root, network);
    let meta = leech
        .inspect(
            Source::from_torrent(torrent).expect("valid"),
            &InspectOptions::default(),
        )
        .expect("inspect");
    let hash = meta.info_hashes.primary();
    let peers = vec![seed.listen_addr().expect("seeder listens")];
    // Taken before the add, not after: nothing moves before it, but a
    // loaded machine may run the transfer for a while before this
    // thread sees the add return, which would shorten the time measured
    // and fail the caps' lower bounds.
    let started = Instant::now();
    leech
        .add(AddRequest {
            metainfo: meta,
            selected: vec![0],
            paused: false,
            peers,
            seeding: Some(SeedLimits::UNLIMITED),
            root: RootKind::Manga,
        })
        .expect("add");
    // A capped transfer takes its time on top of the usual wait.
    wait_for(&leech, hash, WAIT * 2, "download", |s| {
        s.state == TorrentState::Seeding
    });
    let took = started.elapsed();
    leech.shutdown();
    took
}

/// A hybrid torrent with a file larger than a piece: added from its file
/// (which has its `piece layers`), restarted from the copy the engine
/// saved without them, and fetched by magnet link, whose metadata never
/// has them. librqbit checks the v1 pieces, so the data is still checked:
/// a leecher ends with the seeder's bytes.
#[test]
fn slow_a_hybrid_torrent_seeds_restarts_and_downloads_by_magnet() {
    let temp = tempfile::tempdir().expect("temp");
    let data = common::cbz(40, 6);
    assert!(data.len() > 2 * common::PIECE);
    let name = "Example Manga v03.cbz";
    let torrent = common::hybrid_single(name, &data, true);
    // Strict where a file comes from outside: no layers, no torrent.
    assert_eq!(
        Source::from_torrent(&common::hybrid_single(name, &data, false)).err(),
        Some(EngineError::Metainfo(MetainfoError::Missing(
            "piece layers"
        )))
    );
    let seed = seeder(
        &temp.path().join("seeder"),
        &torrent,
        &[(vec![name], data.clone())],
    );
    let seed_addr = seed.listen_addr().expect("seeder listens");
    let hash = Source::from_torrent(&torrent).expect("valid").info_hash();
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hash}")).expect("magnet");

    let root = temp.path().join("leecher");
    let leech = session(&root, NetworkSettings::local_only());
    let meta = leech
        .inspect(
            Source::Magnet(magnet),
            &InspectOptions {
                peers: vec![seed_addr],
                ..InspectOptions::default()
            },
        )
        .expect("metadata from the seeder");
    assert!(meta.info_hashes.v2().is_some());
    leech
        .add(AddRequest {
            metainfo: meta,
            selected: vec![0],
            paused: false,
            peers: vec![seed_addr],
            seeding: None,
            root: RootKind::Manga,
        })
        .expect("add");
    wait_for(&leech, hash, WAIT, "download", |s| {
        s.state == TorrentState::Seeding
    });
    assert_eq!(
        fs::read(root.join(hash.to_string()).join(name)).expect("volume"),
        data
    );
}

/// An upload cap set on a running seeder holds its upload, with no
/// restart; then a ratio limit given to it live ends its seeding, the
/// file left where it is.
#[test]
fn slow_an_upload_cap_applies_live_and_a_ratio_ends_seeding() {
    let temp = tempfile::tempdir().expect("temp");
    let common::Fixture { torrent, files } = big_volume();
    let unlimited = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..NetworkSettings::local_only()
    };
    let seed = seeder_with(&temp.path().join("seeder"), &torrent, &files, &unlimited);
    let addr = seed.listen_addr();
    seed.set_network(NetworkSettings {
        rate_limits: RateLimits::from_bytes_per_second(0, CAP),
        ..unlimited.clone()
    })
    .expect("cap");
    assert_eq!(seed.listen_addr(), addr, "applied without a restart");

    let took = download(
        &temp.path().join("leecher"),
        &seed,
        unlimited.clone(),
        &torrent,
    );
    let size = files[0].1.len();
    assert!(took >= least_time(size), "{took:?} for {size} bytes");

    let hash = Source::from_torrent(&torrent).expect("valid").info_hash();
    let stats = wait_for(&seed, hash, WAIT, "counted", |s| {
        s.uploaded_bytes >= size as u64
    });
    assert!(stats.ratio() >= 1.0, "{}", stats.ratio());
    assert_eq!(stats.state, TorrentState::Seeding, "unlimited so far");
    seed.set_seeding(
        hash,
        Some(SeedLimits {
            ratio: Some(Ratio::from_hundredths(100)),
            time: None,
        }),
    )
    .expect("limit");
    let done = wait_for(&seed, hash, WAIT, "ratio reached", |s| {
        s.state == TorrentState::Finished(SeedEnd::Ratio)
    });
    assert_eq!(done.peers, 0);
    let file = seed
        .root(RootKind::Manga)
        .expect("root")
        .join(hash.to_string())
        .join("Example Manga v10.cbz");
    assert_eq!(fs::read(file).expect("kept"), files[0].1);
    seed.shutdown();
}

/// A download cap set live on the leecher holds its download.
#[test]
fn slow_a_download_cap_holds() {
    let temp = tempfile::tempdir().expect("temp");
    let common::Fixture { torrent, files } = big_volume();
    let unlimited = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..NetworkSettings::local_only()
    };
    let seed = seeder_with(&temp.path().join("seeder"), &torrent, &files, &unlimited);
    let capped = NetworkSettings {
        rate_limits: RateLimits::from_bytes_per_second(CAP, 0),
        ..unlimited
    };
    let took = download(&temp.path().join("leecher"), &seed, capped, &torrent);
    let size = files[0].1.len();
    assert!(took >= least_time(size), "{took:?} for {size} bytes");
    seed.shutdown();
}

/// Uploads before and after a pause both count, even when the torrent
/// was paused and started again between two policy ticks and its new
/// run uploaded more than the old one before the next tick.
#[test]
fn slow_uploads_count_across_a_quick_pause() {
    let temp = tempfile::tempdir().expect("temp");
    let common::Fixture { torrent, files } = big_volume();
    let unlimited = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..NetworkSettings::local_only()
    };
    let seed_root = temp.path().join("seeder");
    seeder_with(&seed_root, &torrent, &files, &unlimited).shutdown();
    // Ticks only when asked: none runs on its own during the test.
    let seed = Session::start(torrent::SessionConfig {
        roots: torrent::Roots::manga(seed_root),
        network: unlimited.clone(),
        stats_interval: Duration::from_secs(3600),
        clock: Arc::new(torrent::SystemClock::new()),
    })
    .expect("seeder starts");
    let hash = Source::from_torrent(&torrent).expect("valid").info_hash();
    wait_for(&seed, hash, WAIT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    let size = files[0].1.len() as u64;
    download(&temp.path().join("one"), &seed, unlimited.clone(), &torrent);
    let first = wait_for(&seed, hash, WAIT, "first upload", |s| {
        s.uploaded_bytes >= size
    })
    .uploaded_bytes;
    seed.pause(hash).expect("pause");
    seed.resume(hash).expect("resume");
    download(&temp.path().join("two"), &seed, unlimited, &torrent);
    let stats = seed
        .stats()
        .into_iter()
        .find(|s| s.info_hash == hash)
        .expect("listed");
    assert!(
        stats.uploaded_bytes >= first + size,
        "{} after {first} and another {size}",
        stats.uploaded_bytes
    );
    seed.shutdown();
}
