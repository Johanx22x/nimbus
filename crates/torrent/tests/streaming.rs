// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `Engine::stream` against a plain HTTP client: the fake with scripted
//! pieces, and the librqbit session fed by a local seeder on 127.0.0.1.
//! Every file is generated here, with made-up names; no player, no
//! network beyond this machine. Tests that move data between sessions
//! are named `slow_` and must finish within 30 s (60 s for `_cap_`).

// The engine's roots, streams and files are Unix only for now.
#![cfg(unix)]

mod common;

use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use domain::download::InfoHash;
use domain::media::Container;
use torrent::fake::FakeEngine;
use torrent::metainfo::Metainfo;
use torrent::{
    AddRequest, Cancel, Engine, EngineError, InspectOptions, NetworkSettings, RateLimits,
    RemoveData, RootKind, Roots, SeedLimits, Session, SessionConfig, Source, StreamHandle,
    StreamPhase, TorrentState,
};

use common::{PIECE, noise, offline, session, v1_multi, wait_for};

const WAIT: Duration = Duration::from_secs(20);

/// A fictional episode: the smallest Matroska header the container
/// check takes, then noise.
fn episode(seed: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0x1A, 0x45, 0xDF, 0xA3, 0x8B, 0x42, 0x82, 0x88];
    out.extend(b"matroska");
    out.extend([0x18, 0x53, 0x80, 0x67, 0xFF]);
    out.extend([0x1F, 0x43, 0xB6, 0x75, 0x80]);
    out.extend(noise(seed, len - out.len()));
    out
}

/// Subtitles, then the episode: the episode starts inside the
/// subtitles' last piece, so its first piece spans both files.
struct Batch {
    torrent: Vec<u8>,
    subs: Vec<u8>,
    video: Vec<u8>,
}

impl Batch {
    fn new(seed: u64, video_len: usize) -> Self {
        let subs = noise(seed + 1, 5000);
        let video = episode(seed, video_len);
        let torrent = v1_multi(
            "Example Anime",
            &[
                (&["Example Anime 01.ass"], &subs),
                (&["Example Anime 01.mkv"], &video),
            ],
        );
        Self {
            torrent,
            subs,
            video,
        }
    }

    fn metainfo(&self) -> Metainfo {
        Metainfo::from_torrent(&self.torrent).expect("valid")
    }

    fn all(&self) -> Vec<u8> {
        [self.subs.as_slice(), &self.video].concat()
    }
}

fn request(metainfo: Metainfo, selected: &[usize], root: RootKind) -> AddRequest {
    AddRequest {
        metainfo,
        selected: selected.to_vec(),
        paused: false,
        peers: Vec::new(),
        seeding: None,
        root,
    }
}

/// An HTTP answer.
struct Answer {
    status: u16,
    content_length: Option<u64>,
    body: Vec<u8>,
}

/// One request, read to the end. `host` defaults to the server's own.
fn get_with(addr: SocketAddr, path: &str, host: Option<&str>, range: Option<(u64, u64)>) -> Answer {
    let mut socket = TcpStream::connect(addr).expect("connect");
    socket.set_read_timeout(Some(WAIT)).expect("timeout");
    let host = host.map_or_else(|| addr.to_string(), str::to_owned);
    let range = range.map_or_else(String::new, |(a, b)| format!("Range: bytes={a}-{b}\r\n"));
    write!(socket, "GET {path} HTTP/1.1\r\nHost: {host}\r\n{range}\r\n").expect("send");
    let mut raw = Vec::new();
    let _ = socket.read_to_end(&mut raw);
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a whole head");
    let head = String::from_utf8_lossy(&raw[..end]).to_string();
    let status = head[9..12].parse().expect("status");
    let content_length = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .map(|v| v.parse().expect("length"));
    Answer {
        status,
        content_length,
        body: raw[end + 4..].to_vec(),
    }
}

fn path(handle: &StreamHandle) -> String {
    let prefix = format!("http://{}", handle.server_addr());
    handle
        .url()
        .for_player()
        .strip_prefix(&prefix)
        .expect("our server")
        .to_owned()
}

fn get(handle: &StreamHandle, range: (u64, u64)) -> Answer {
    get_with(handle.server_addr(), &path(handle), None, Some(range))
}

/// `get` on another thread, for reads that wait.
fn get_later(handle: &StreamHandle, range: (u64, u64)) -> mpsc::Receiver<Answer> {
    let (addr, path) = (handle.server_addr(), path(handle));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(get_with(addr, &path, None, Some(range)));
    });
    rx
}

fn assert_range(handle: &StreamHandle, source: &[u8], first: u64, last: u64) {
    let answer = get(handle, (first, last));
    assert_eq!(answer.status, 206);
    let (a, b) = (
        usize::try_from(first).unwrap(),
        usize::try_from(last).unwrap(),
    );
    assert_eq!(answer.body.len(), b - a + 1, "range {first}-{last}");
    assert!(answer.body == source[a..=b], "range {first}-{last} differs");
}

fn wait_phase(handle: &StreamHandle, phase: &StreamPhase) {
    let end = Instant::now() + WAIT;
    loop {
        let status = handle.status();
        if status.phase == *phase {
            return;
        }
        assert!(Instant::now() < end, "{status:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A fake with one batch added, only its episode selected.
fn fake_with(batch: &Batch) -> (FakeEngine, InfoHash) {
    let fake = FakeEngine::new();
    let hash = fake
        .add(request(batch.metainfo(), &[1], RootKind::Cache))
        .expect("add");
    (fake, hash)
}

#[test]
fn fake_reads_wait_for_pieces_and_come_back_right_out_of_order() {
    let batch = Batch::new(1, 200 * 1024);
    let (fake, hash) = fake_with(&batch);
    fake.set_data(hash, batch.all()).expect("data");
    let stream = fake.stream(hash, 1).expect("stream");
    assert_eq!(stream.len(), batch.video.len() as u64);
    assert_eq!(stream.status().phase, StreamPhase::Connecting);
    fake.set_peers(hash, 2).expect("peers");
    assert_eq!(stream.status().phase, StreamPhase::Buffering);

    let len = stream.len();
    let tail = get_later(&stream, (len - 100, len - 1));
    assert!(
        tail.recv_timeout(Duration::from_millis(300)).is_err(),
        "served before its piece arrived"
    );
    fake.receive(hash, 1, len - 100..len).expect("tail");
    let answer = tail.recv_timeout(WAIT).expect("served once in");
    assert_eq!(answer.body, batch.video[batch.video.len() - 100..]);
    let status = stream.status();
    assert_eq!(status.downloaded.len(), 1);
    assert_eq!(status.downloaded[0].end, len);

    fake.complete(hash).expect("all in");
    // The first piece spans both files; ranges across piece edges.
    for (first, last) in [
        (150_000, 160_000),
        (0, 99),
        (16_000, 40_000),
        (len - 1, len - 1),
        (PIECE as u64 - 5000, PIECE as u64 * 3),
    ] {
        assert_range(&stream, &batch.video, first, last);
    }
    let whole = get_with(stream.server_addr(), &path(&stream), None, None);
    assert_eq!(whole.status, 200);
    assert!(whole.body == batch.video);
    let status = stream.status();
    assert_eq!(status.phase, StreamPhase::Complete);
    assert_eq!(status.downloaded, vec![0..len]);
    assert_eq!(
        stream
            .check_container(WAIT, &Cancel::new())
            .expect("container"),
        Container::Matroska
    );
}

#[test]
fn fake_never_serves_bytes_that_fail_their_hash() {
    let batch = Batch::new(2, 100 * 1024);
    let (fake, hash) = fake_with(&batch);
    let mut bad = batch.all();
    // A byte of the episode's fourth piece of the torrent.
    bad[3 * PIECE + 10] ^= 0xFF;
    fake.set_data(hash, bad).expect("data");
    fake.complete(hash).expect("all in");
    let stream = fake.stream(hash, 1).expect("stream");
    let offset = 5000u64;
    let piece = |n: u64| n * PIECE as u64 - offset;
    // Pieces before it are served.
    assert_range(&stream, &batch.video, 0, piece(3) - 1);
    // A range reaching into it stops at its edge: short, never wrong.
    let answer = get(&stream, (piece(2), piece(4)));
    assert_eq!(answer.content_length, Some(piece(4) - piece(2) + 1));
    assert_eq!(answer.body.len() as u64, piece(3) - piece(2));
    let start = usize::try_from(piece(2)).unwrap();
    assert!(answer.body == batch.video[start..start + answer.body.len()]);
    let inside = get(&stream, (piece(3) + 1, piece(3) + 20));
    assert_eq!(inside.body.len(), 0);
    // And never later either.
    assert_eq!(get(&stream, (piece(3), piece(3))).body.len(), 0);
}

#[test]
fn fake_closing_a_stream_cuts_its_reads_off() {
    let batch = Batch::new(3, 100 * 1024);
    let (fake, hash) = fake_with(&batch);
    fake.set_data(hash, batch.all()).expect("data");
    let stream = fake.stream(hash, 1).expect("stream");
    let (addr, route) = (stream.server_addr(), path(&stream));
    let waiting = get_later(&stream, (50_000, 60_000));
    std::thread::sleep(Duration::from_millis(200));
    let closed_at = Instant::now();
    stream.close();
    let answer = waiting.recv_timeout(WAIT).expect("answered");
    assert!(closed_at.elapsed() < Duration::from_secs(2));
    assert_eq!(answer.status, 206);
    assert_eq!(answer.body.len(), 0);
    assert_eq!(get_with(addr, &route, None, None).status, 404);

    // Removing the torrent closes its routes.
    let again = fake.stream(hash, 1).expect("stream");
    let waiting = get_later(&again, (50_000, 60_000));
    std::thread::sleep(Duration::from_millis(200));
    fake.remove(hash, RemoveData::Delete, RootKind::Cache)
        .expect("remove");
    assert_eq!(waiting.recv_timeout(WAIT).expect("answered").body.len(), 0);
    assert!(!again.is_open());
    assert_eq!(again.status().phase, StreamPhase::Closed);
    assert_eq!(get_with(addr, &path(&again), None, None).status, 404);
    assert_eq!(
        again.check_container(WAIT, &Cancel::new()),
        Err(EngineError::StreamClosed)
    );
}

#[test]
fn fake_routes_keep_the_servers_token_and_host_rules() {
    let batch = Batch::new(4, 50 * 1024);
    let (fake, hash) = fake_with(&batch);
    fake.set_data(hash, batch.all()).expect("data");
    fake.complete(hash).expect("all in");
    let stream = fake.stream(hash, 1).expect("stream");
    let addr = stream.server_addr();
    assert!(addr.ip().is_loopback());
    let route = path(&stream);
    // `/<32 hex>/stream.mkv`: our name, the torrent's nowhere.
    assert_eq!(route.len(), 1 + 32 + 1 + "stream.mkv".len());
    assert!(route.ends_with("/stream.mkv"));
    assert!(!stream.url().for_player().contains("Example"));
    let token = &route[1..33];
    let debug = format!("{stream:?} {:?}", stream.url());
    assert!(!debug.contains(token), "{debug}");
    assert!(!debug.contains("127.0.0.1"), "{debug}");

    assert_eq!(get_with(addr, &route, None, None).status, 200);
    assert_eq!(get_with(addr, &route, Some("localhost"), None).status, 403);
    let wrong = format!("/{}/stream.mkv", "0".repeat(32));
    assert_eq!(get_with(addr, &wrong, None, None).status, 404);
    // Two streams, two tokens.
    let other = fake.stream(hash, 1).expect("stream");
    assert_ne!(path(&other), route);
}

#[test]
fn fake_container_check_and_errors() {
    let batch = Batch::new(5, 50 * 1024);
    let (fake, hash) = fake_with(&batch);
    fake.set_data(hash, batch.all()).expect("data");
    let stream = fake.stream(hash, 1).expect("stream");
    assert_eq!(
        stream.check_container(Duration::from_millis(200), &Cancel::new()),
        Err(EngineError::StreamTimeout)
    );
    let cancel = Cancel::new();
    cancel.cancel();
    assert_eq!(
        stream.check_container(WAIT, &cancel),
        Err(EngineError::Cancelled)
    );
    fake.receive(hash, 1, 0..1).expect("head");
    assert_eq!(
        stream.check_container(WAIT, &Cancel::new()),
        Ok(Container::Matroska)
    );

    // A playlist posing as an episode.
    let playlist = b"#EXTM3U\nhttp://127.0.0.1:9/x\n".repeat(400);
    let torrent = v1_multi("Example Anime", &[(&["Example Anime 02.mkv"], &playlist)]);
    let trap = fake
        .add(request(
            Metainfo::from_torrent(&torrent).expect("valid"),
            &[0],
            RootKind::Cache,
        ))
        .expect("add");
    fake.set_data(trap, playlist).expect("data");
    fake.complete(trap).expect("all in");
    let trap_stream = fake.stream(trap, 0).expect("stream");
    assert_eq!(
        trap_stream.check_container(WAIT, &Cancel::new()),
        Err(EngineError::NotPlayable)
    );

    assert_eq!(
        fake.stream(hash, 0).unwrap_err(),
        EngineError::InvalidSelection
    );
    assert_eq!(
        fake.stream(hash, 7).unwrap_err(),
        EngineError::InvalidSelection
    );
    assert_eq!(fake.stream(trap_stream.torrent(), 0).map(|_| ()), Ok(()));
    fake.fail_next(EngineError::Panicked);
    assert_eq!(fake.stream(hash, 1).unwrap_err(), EngineError::Panicked);
    assert_eq!(
        fake.set_data(hash, vec![0; 3]),
        Err(EngineError::Mismatch("content length"))
    );
    fake.set_metadata_pending(hash, true).expect("pending");
    assert_eq!(stream.status().phase, StreamPhase::Metadata);
    fake.set_metadata_pending(hash, false).expect("pending");
    fake.pause(hash).expect("pause");
    assert_eq!(stream.status().phase, StreamPhase::Paused);
    fake.shutdown();
    assert!(!stream.is_open());
    assert_eq!(fake.stream(hash, 1).unwrap_err(), EngineError::Stopped);
}

/// A seeder of `torrent` with `files` written in its folder. It seeds
/// without limit: on the default ratio of 1 it would be done seeding,
/// and out of the swarm, once it had sent the whole torrent once
/// (ADR 0019).
fn seeder(root: &Path, torrent: &[u8], files: &[(&str, &[u8])]) -> Session {
    let network = NetworkSettings {
        seeding: SeedLimits::UNLIMITED,
        ..NetworkSettings::local_only()
    };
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
        let mut add = request(meta, &all, RootKind::Manga);
        add.paused = true;
        engine.add(add).expect("add");
        let folder = engine
            .root(RootKind::Manga)
            .expect("root")
            .join(hash.to_string());
        for (name, bytes) in files {
            fs::write(folder.join(name), bytes).expect("write");
        }
        engine.shutdown();
    }
    let engine = session(root, network);
    engine.resume(hash).expect("resume");
    wait_for(&engine, hash, WAIT, "seeder seeding", |s| {
        s.state == TorrentState::Seeding
    });
    engine
}

fn seed_batch(root: &Path, batch: &Batch) -> Session {
    seeder(
        root,
        &batch.torrent,
        &[
            ("Example Anime 01.ass", &batch.subs),
            ("Example Anime 01.mkv", &batch.video),
        ],
    )
}

/// A leecher with a library root and the stream cache.
fn leecher(base: &Path, network: NetworkSettings) -> Session {
    Session::start(SessionConfig {
        roots: Roots {
            anime: Some(base.join("Anime/.engine")),
            cache: Some(base.join("cache")),
            ..Roots::default()
        },
        network,
        stats_interval: Duration::from_millis(50),
        clock: std::sync::Arc::new(torrent::SystemClock::new()),
    })
    .expect("leecher starts")
}

#[test]
fn slow_stream_from_a_seeder_in_the_cache_and_the_library() {
    let temp = tempfile::tempdir().expect("temp");
    let leech = leecher(&temp.path().join("leecher"), NetworkSettings::local_only());
    // One batch and seeder each.
    for (seed_no, root, files) in [
        (10, RootKind::Cache, vec![1]),
        (20, RootKind::Anime, vec![0, 1]),
    ] {
        let batch = Batch::new(seed_no, 3 * 1024 * 1024 + 777);
        let seed = seed_batch(&temp.path().join(format!("seeder{seed_no}")), &batch);
        let peer = seed.listen_addr().expect("seeder listens");
        let mut add = request(batch.metainfo(), &files, root);
        add.peers = vec![peer];
        let hash = leech.add(add).expect("add");
        let video = leech.stream(hash, 1).expect("stream");
        assert_eq!(
            video.check_container(WAIT, &Cancel::new()),
            Ok(Container::Matroska),
            "{root}: {:?} {:?}",
            video.status(),
            leech.stats()
        );
        let len = video.len();
        for (first, last) in [
            (len - 4096, len - 1),
            (0, 1023),
            (len / 2, len / 2 + 300_000),
            (PIECE as u64 - 5000 - 1, PIECE as u64 - 5000),
            (1_000_000, 1_000_000),
        ] {
            assert_range(&video, &batch.video, first, last);
        }
        let whole = get_with(video.server_addr(), &path(&video), None, None);
        assert!(whole.body == batch.video);
        wait_phase(&video, &StreamPhase::Complete);
        if files.contains(&0) {
            let subs = leech.stream(hash, 0).expect("subs");
            assert!(path(&subs).ends_with("/stream.ass"));
            let all = get_with(subs.server_addr(), &path(&subs), None, None);
            assert!(all.body == batch.subs);
            assert_ne!(subs.server_addr().port(), 0);
            assert_eq!(subs.server_addr(), video.server_addr());
        } else {
            assert_eq!(
                leech.stream(hash, 0).unwrap_err(),
                EngineError::InvalidSelection
            );
        }
        // Removed under the stream: the route goes with it.
        leech
            .remove(hash, RemoveData::Delete, root)
            .expect("remove");
        assert!(!video.is_open());
        assert_eq!(video.status().phase, StreamPhase::Closed);
        seed.shutdown();
    }
    leech.shutdown();
}

#[test]
fn slow_stream_cap_follows_a_seek_far_ahead() {
    let temp = tempfile::tempdir().expect("temp");
    let mib = 1024 * 1024;
    let batch = Batch::new(11, 48 * mib);
    let seed = seed_batch(&temp.path().join("seeder"), &batch);
    let peer = seed.listen_addr().expect("seeder listens");
    let network = NetworkSettings {
        rate_limits: RateLimits::from_bytes_per_second(1536 * 1024, 0),
        ..NetworkSettings::local_only()
    };
    let leech = leecher(&temp.path().join("leecher"), network);
    let mut add = request(batch.metainfo(), &[1], RootKind::Cache);
    add.peers = vec![peer];
    let hash = leech.add(add).expect("add");
    let video = leech.stream(hash, 1).expect("stream");

    // A read far past the head's window and before the tail's span.
    let at = 40 * mib as u64;
    assert_range(&video, &batch.video, at, at + 100_000);
    let numbers = wait_for(&leech, hash, WAIT, "stats", |_| true);
    assert!(
        numbers.have_bytes < numbers.selected_bytes / 2,
        "the seek waited for the file in order: {numbers:?}"
    );
    let status = video.status();
    assert!(
        status.downloaded.iter().any(|r| r.contains(&at)),
        "{:?}",
        status.downloaded
    );
    // The head and the tail came first.
    let len = video.len();
    let end = Instant::now() + WAIT;
    loop {
        let status = video.status();
        let head = status.downloaded.first().is_some_and(|r| r.start == 0);
        let tail = status.downloaded.last().is_some_and(|r| r.end == len);
        if head && tail {
            break;
        }
        assert!(Instant::now() < end, "{:?}", status.downloaded);
        std::thread::sleep(Duration::from_millis(50));
    }
    let numbers = wait_for(&leech, hash, WAIT, "stats", |_| true);
    assert!(
        numbers.have_bytes < numbers.selected_bytes * 3 / 4,
        "{numbers:?}"
    );

    // A read waiting for its piece is cut off when the stream closes.
    let waiting = get_later(&video, (30 * mib as u64, 31 * mib as u64));
    std::thread::sleep(Duration::from_millis(100));
    let closed_at = Instant::now();
    drop(video);
    let answer = waiting.recv_timeout(WAIT).expect("answered");
    assert!(closed_at.elapsed() < Duration::from_secs(3));
    assert!((answer.body.len() as u64) < mib as u64);
    leech.shutdown();
    seed.shutdown();
}

#[test]
fn a_finished_torrent_streams_from_disk_and_bad_bytes_are_cut() {
    let temp = tempfile::tempdir().expect("temp");
    let batch = Batch::new(12, 200 * 1024);
    let base = temp.path().join("engine");
    let hash;
    let file;
    {
        let engine = leecher(&base, offline());
        let mut add = request(batch.metainfo(), &[0, 1], RootKind::Cache);
        add.paused = true;
        hash = engine.add(add).expect("add");
        let folder = engine
            .root(RootKind::Cache)
            .expect("cache")
            .join(hash.to_string());
        fs::write(folder.join("Example Anime 01.ass"), &batch.subs).expect("write");
        file = folder.join("Example Anime 01.mkv");
        fs::write(&file, &batch.video).expect("write");
        engine.shutdown();
    }
    let engine = leecher(&base, offline());
    engine.resume(hash).expect("resume");
    wait_for(&engine, hash, WAIT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    let stream = engine.stream(hash, 1).expect("stream");
    assert_eq!(stream.status().phase, StreamPhase::Complete);
    assert_range(&stream, &batch.video, 0, 50_000);

    // librqbit does not look at its pieces again: changed on disk, a
    // piece not served yet is refused.
    let at = 150_000u64;
    let mut byte = [0u8; 1];
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&file)
        .expect("open");
    f.read_exact_at(&mut byte, at).expect("read");
    f.write_all_at(&[byte[0] ^ 0xFF], at).expect("write");
    let answer = get(&stream, (at - 10, at + 10));
    assert_eq!(answer.content_length, Some(21));
    assert_eq!(answer.body.len(), 0);
    f.write_all_at(&byte, at).expect("write back");
    drop(stream);

    // Done seeding: out of librqbit, streamed from the files.
    engine.stop_seeding(hash).expect("stop");
    wait_for(&engine, hash, WAIT, "finished", |s| {
        matches!(s.state, TorrentState::Finished(_))
    });
    let stream = engine.stream(hash, 1).expect("stream");
    assert_eq!(stream.status().phase, StreamPhase::Complete);
    let whole = get_with(stream.server_addr(), &path(&stream), None, None);
    assert!(whole.body == batch.video);
    assert_eq!(
        stream.check_container(WAIT, &Cancel::new()),
        Ok(Container::Matroska)
    );
    engine.shutdown();
    assert!(!stream.is_open());
}

/// The verified-pieces record (`crate::verified`) forged after a file
/// changed, its stamp and digest made to match, as someone who can write
/// the engine root could: whatever librqbit then makes of the torrent,
/// the changed bytes are never served. Either its sample check reads the
/// changed piece and everything is checked again, so the piece is not
/// held, or it takes the record, and the stream server's own hash check
/// cuts the response off.
#[test]
fn a_forged_verified_record_never_serves_changed_bytes() {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    use std::os::unix::fs::MetadataExt as _;
    let temp = tempfile::tempdir().expect("temp");
    let batch = Batch::new(14, 200 * 1024);
    let base = temp.path().join("engine");
    let (hash, file, record);
    {
        let engine = leecher(&base, offline());
        let mut add = request(batch.metainfo(), &[0, 1], RootKind::Cache);
        add.paused = true;
        hash = engine.add(add).expect("add");
        let root = engine.root(RootKind::Cache).expect("cache");
        let folder = root.join(hash.to_string());
        record = root.join(".state").join(format!("{hash}.verified"));
        fs::write(folder.join("Example Anime 01.ass"), &batch.subs).expect("write");
        file = folder.join("Example Anime 01.mkv");
        fs::write(&file, &batch.video).expect("write");
        engine.shutdown();
    }
    // Checked in full once; complete, it is recorded.
    {
        let engine = leecher(&base, offline());
        wait_for(&engine, hash, WAIT, "checked", |s| {
            s.state != TorrentState::Checking && s.is_finished()
        });
        let end = Instant::now() + WAIT;
        while !record.exists() {
            assert!(Instant::now() < end, "never recorded");
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.shutdown();
    }
    let at = 150_000u64;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&file)
        .expect("open");
    let mut byte = [0u8; 1];
    f.read_exact_at(&mut byte, at).expect("read");
    f.write_all_at(&[byte[0] ^ 0xFF], at).expect("write");
    drop(f);
    let meta = fs::metadata(&file).expect("stat");
    let stamp = format!(
        "file 1 {} {} {} {} {} {} {}",
        meta.len(),
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    );
    let text = fs::read_to_string(&record).expect("a record");
    let mut body: String = text
        .lines()
        .filter(|l| !l.starts_with("sha256 "))
        .map(|l| {
            if l.starts_with("file 1 ") {
                format!("{stamp}\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    let digest = sha2::Sha256::digest(body.as_bytes());
    body.push_str("sha256 ");
    for b in digest {
        write!(body, "{b:02x}").expect("hex");
    }
    body.push('\n');
    fs::write(&record, body).expect("forge");

    let engine = leecher(&base, offline());
    engine.resume(hash).expect("resume");
    let stats = wait_for(&engine, hash, WAIT, "checked", |s| {
        s.state != TorrentState::Checking
    });
    let selected = (batch.subs.len() + batch.video.len()) as u64;
    if stats.have_bytes < selected {
        // Caught by the sample: the changed piece is not held.
        assert_eq!(stats.have_bytes, selected - PIECE as u64);
    } else {
        let stream = engine.stream(hash, 1).expect("stream");
        let answer = get(&stream, (at - 10, at + 10));
        assert_eq!(answer.content_length, Some(21));
        assert_eq!(answer.body.len(), 0, "a changed byte was served");
        assert_range(&stream, &batch.video, 0, 50_000);
    }
    engine.shutdown();
}

/// Keep while playing: a read of a piece not served yet waits out the
/// move, held at its copy, and is then served from the new folder; the
/// stream stays open through it.
#[test]
fn a_read_waits_out_a_move_and_reads_from_the_new_folder() {
    let temp = tempfile::tempdir().expect("temp");
    let batch = Batch::new(13, 200 * 1024);
    let base = temp.path().join("engine");
    let hash;
    {
        let engine = leecher(&base, offline());
        let mut add = request(batch.metainfo(), &[0, 1], RootKind::Cache);
        add.paused = true;
        hash = engine.add(add).expect("add");
        let folder = engine
            .root(RootKind::Cache)
            .expect("cache")
            .join(hash.to_string());
        fs::write(folder.join("Example Anime 01.ass"), &batch.subs).expect("write");
        fs::write(folder.join("Example Anime 01.mkv"), &batch.video).expect("write");
        engine.shutdown();
    }
    let engine = std::sync::Arc::new(leecher(&base, offline()));
    engine.resume(hash).expect("resume");
    wait_for(&*engine, hash, WAIT, "seeding", |s| {
        s.state == TorrentState::Seeding
    });
    let stream = engine.stream(hash, 1).expect("stream");
    assert_range(&stream, &batch.video, 0, 10_000);
    let hold = engine.hold_moves();
    let keep = {
        let engine = std::sync::Arc::clone(&engine);
        std::thread::spawn(move || engine.move_to(hash, RootKind::Anime))
    };
    wait_for(&*engine, hash, WAIT, "moving", |s| {
        s.state == TorrentState::Moving
    });
    let last = u64::try_from(batch.video.len()).expect("len") - 1;
    let later = get_later(&stream, (last - 1000, last));
    assert!(
        later.recv_timeout(Duration::from_millis(500)).is_err(),
        "served while its folder moves"
    );
    drop(hold);
    keep.join().expect("keep").expect("moved");
    let answer = later.recv_timeout(WAIT).expect("served after the move");
    assert_eq!(answer.status, 206);
    let tail = usize::try_from(last - 1000).expect("at");
    assert!(answer.body == batch.video[tail..], "the tail differs");
    assert!(
        !engine
            .root(RootKind::Cache)
            .expect("cache")
            .join(hash.to_string())
            .exists()
    );
    assert_range(&stream, &batch.video, 100_000, 120_000);
    drop(stream);
    engine.shutdown();
}

/// A torrent removed and added again at once, as an evicted episode
/// played again, comes back from the same seeder.
#[test]
fn a_torrent_added_again_at_once_comes_back_from_the_same_seeder() {
    let temp = tempfile::tempdir().expect("temp");
    let leech = leecher(&temp.path().join("leecher"), NetworkSettings::local_only());
    let batch = Batch::new(40, 1024 * 1024 + 99);
    let seed = seed_batch(&temp.path().join("seeder"), &batch);
    let peer = seed.listen_addr().expect("seeder listens");
    for _ in 0..2 {
        let mut add = request(batch.metainfo(), &[1], RootKind::Cache);
        add.peers = vec![peer];
        let hash = leech.add(add).expect("add");
        wait_for(&leech, hash, WAIT, "fetched", torrent::Stats::is_finished);
        leech
            .remove(hash, RemoveData::Delete, RootKind::Cache)
            .expect("remove");
    }
    seed.shutdown();
    leech.shutdown();
}
