// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a restart costs with large torrents on disk (M3 plan, PR 12): the
//! engine re-checks every piece of every resumed torrent before it can
//! seed or stream it. Ignored, as it writes gigabytes; run it by hand,
//! release build, on the disk the engine root lives on:
//!
//! ```text
//! TMPDIR=/var/tmp/<dir> cargo test --release -p torrent --test engine_start \
//!     -- --ignored --nocapture
//! ```
//!
//! `NIMBUS_BENCH_TORRENTS` (default 10) and `NIMBUS_BENCH_MIB` (default 750,
//! per torrent) set the size. Each torrent is one generated, fictional
//! episode with 1 MiB pieces. The cold run first drops the files from the
//! page cache (`posix_fadvise(DONTNEED)`, no root needed); the warm run
//! starts again straight after. Each is run twice: with every piece
//! checked (no record, or the one written removed), then from the
//! verified-pieces records the runs before left (`src/verified.rs`, where
//! the numbers are).

// The engine's roots, streams and files are Unix only for now.
#![cfg(unix)]

mod common;

use std::fs::{self, File};
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use common::{B, d, enc, len, offline, s};
use domain::download::InfoHash;
use sha1::{Digest as _, Sha1};
use torrent::{AddRequest, Engine, InspectOptions, RootKind, Source, TorrentState};

const PIECE: usize = 1024 * 1024;

fn env_or(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Writes `mib` MiB of incompressible bytes to `path` and returns the
/// pieces' SHA-1 hashes, concatenated.
fn generate(path: &Path, seed: u64, mib: usize) -> Vec<u8> {
    let mut out = BufWriter::new(File::create(path).expect("create"));
    let mut hashes = Vec::with_capacity(mib * 20);
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut piece = vec![0u8; PIECE];
    for _ in 0..mib {
        for word in piece.as_chunks_mut::<8>().0 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            word.copy_from_slice(&x.to_le_bytes());
        }
        hashes.extend_from_slice(&Sha1::digest(&piece));
        out.write_all(&piece).expect("write");
    }
    out.into_inner().expect("flush").sync_all().expect("sync");
    hashes
}

fn single(name: &str, length: usize, pieces: Vec<u8>) -> Vec<u8> {
    enc(&d(vec![(
        "info",
        d(vec![
            ("length", len(length)),
            ("name", s(name)),
            ("piece length", len(PIECE)),
            ("pieces", B::S(pieces)),
        ]),
    )]))
}

/// Drops `path` from the page cache: clean pages only, so it is synced
/// first.
fn evict(path: &Path) {
    let file = File::open(path).expect("open");
    file.sync_all().expect("sync");
    rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::DontNeed).expect("fadvise");
}

struct Timing {
    started: Duration,
    first_ready: Duration,
    last_ready: Duration,
}

/// Starts the engine on `root` and times it until no torrent is checking
/// and every one holds all its bytes.
fn time_start(root: &Path, hashes: &[InfoHash], selected: u64) -> Timing {
    let begin = Instant::now();
    let engine = common::session(root, offline());
    let started = begin.elapsed();
    let mut ready: Vec<Option<Duration>> = vec![None; hashes.len()];
    let deadline = begin + Duration::from_secs(600);
    while ready.iter().any(Option::is_none) {
        assert!(Instant::now() < deadline, "the check never ended");
        let stats = engine.stats();
        for (slot, hash) in ready.iter_mut().zip(hashes) {
            if slot.is_none()
                && let Some(s) = stats.iter().find(|s| s.info_hash == *hash)
                && s.state != TorrentState::Checking
            {
                assert_eq!(s.have_bytes, selected, "every piece verified");
                *slot = Some(begin.elapsed());
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Not timed: the records written once each torrent is complete, for
    // the next start.
    let state = root.join(".state");
    let records = || {
        hashes
            .iter()
            .filter(|h| state.join(format!("{h}.verified")).exists())
            .count()
    };
    while records() < hashes.len() {
        assert!(Instant::now() < deadline, "never recorded");
        std::thread::sleep(Duration::from_millis(10));
    }
    engine.shutdown();
    let ready: Vec<Duration> = ready.into_iter().flatten().collect();
    Timing {
        started,
        first_ready: ready.iter().copied().min().unwrap_or_default(),
        last_ready: ready.iter().copied().max().unwrap_or_default(),
    }
}

#[test]
#[ignore = "writes gigabytes; run by hand with --release"]
fn restart_check_cost() {
    let count = env_or("NIMBUS_BENCH_TORRENTS", 10);
    let mib = env_or("NIMBUS_BENCH_MIB", 750);
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("engine");
    let staging = temp.path().join("staging");
    fs::create_dir_all(&staging).expect("staging");

    let generating = Instant::now();
    let mut torrents = Vec::new();
    for i in 0..count {
        let name = format!("Example Show - {:02}.mkv", i + 1);
        let path = staging.join(&name);
        let pieces = generate(&path, 1000 + i as u64, mib);
        let torrent = single(&name, mib * PIECE, pieces);
        torrents.push((name, path, torrent));
    }
    eprintln!(
        "generated {count} x {mib} MiB in {:?}",
        generating.elapsed()
    );

    let mut hashes = Vec::new();
    {
        let engine = common::session(&root, offline());
        for (name, path, bytes) in &torrents {
            let source = Source::from_torrent(bytes).expect("valid torrent");
            let metainfo = engine
                .inspect(source, &InspectOptions::default())
                .expect("inspect");
            let hash = engine
                .add(AddRequest {
                    metainfo,
                    selected: vec![0],
                    paused: true,
                    peers: Vec::new(),
                    seeding: None,
                    root: RootKind::Manga,
                })
                .expect("add");
            common::wait_for(&engine, hash, Duration::from_secs(60), "first check", |s| {
                s.state != TorrentState::Checking
            });
            hashes.push((hash, name.clone(), path.clone()));
        }
        engine.shutdown();
    }
    let mut files = Vec::new();
    for (hash, name, path) in &hashes {
        let target = root.join(hash.to_string()).join(name);
        fs::rename(path, &target).expect("move into the engine folder");
        files.push(target);
    }
    let hashes: Vec<InfoHash> = hashes.into_iter().map(|(h, _, _)| h).collect();
    let selected = (mib * PIECE) as u64;
    let total_mib = count * mib;

    let evict_all = || files.iter().for_each(|f| evict(f));
    let state = root.join(".state");
    let drop_records = || {
        for entry in fs::read_dir(&state).expect("state").flatten() {
            if entry.path().extension().is_some_and(|e| e == "verified") {
                fs::remove_file(entry.path()).expect("rm record");
            }
        }
    };

    // Every piece checked: no record yet, then the one written removed.
    evict_all();
    let full_cold = time_start(&root, &hashes, selected);
    drop_records();
    let full_warm = time_start(&root, &hashes, selected);
    // From the records each clean shutdown leaves.
    evict_all();
    let record_cold = time_start(&root, &hashes, selected);
    let record_warm = time_start(&root, &hashes, selected);
    for (what, t) in [
        ("full check, cold", &full_cold),
        ("full check, warm", &full_warm),
        ("record, cold", &record_cold),
        ("record, warm", &record_warm),
    ] {
        eprintln!(
            "{what}: {count} torrents, {total_mib} MiB: start returned {:?}, \
             first ready {:?}, all ready {:?}",
            t.started, t.first_ready, t.last_ready,
        );
    }
}
