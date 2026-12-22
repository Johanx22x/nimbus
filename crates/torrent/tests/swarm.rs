// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A local swarm: librqbit sessions on 127.0.0.1 passing a generated,
//! fictional CBZ to each other. No DHT, no trackers, no other peer. The
//! tests are named `slow_` and must each finish within 30 s
//! (.config/nextest.toml enforces it).

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use domain::magnet::Magnet;
use torrent::metainfo::MetainfoError;
use torrent::names::NameError;
use torrent::{
    AddRequest, Engine, EngineError, InspectOptions, NetworkSettings, Session, Source, TorrentState,
};

use common::{fixture, session, tree, wait_for};

const WAIT: Duration = Duration::from_secs(20);

/// A seeder for `torrent`: added paused, its files written into the
/// folder the engine made, then restarted so it checks them.
fn seeder(root: &Path, torrent: &[u8], files: &[(Vec<&str>, Vec<u8>)]) -> Session {
    let hash;
    {
        let engine = session(root, NetworkSettings::local_only());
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
            })
            .expect("add");
        let folder = engine.root().join(hash.to_string());
        for (path, bytes) in files {
            let file = path.iter().fold(folder.clone(), |p, c| p.join(c));
            fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            fs::write(file, bytes).expect("write");
        }
        engine.shutdown();
    }
    let engine = session(root, NetworkSettings::local_only());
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

/// Metadata fetched for a magnet link goes through our validator, not
/// only librqbit's: a raw librqbit seeder offers a torrent with a newline
/// in a file name, which librqbit accepts (spike S3, finding 8).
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
