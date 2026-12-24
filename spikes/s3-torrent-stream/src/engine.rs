// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! librqbit sessions and the seeder child process.

use std::{
    net::SocketAddr,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use librqbit::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, ListenerOptions,
    PeerConnectionOptions, Session, SessionOptions, limits::LimitsConfig,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

pub enum Listen {
    /// No incoming connections at all (outgoing only).
    None,
    /// TCP on 127.0.0.1, ephemeral port.
    Loopback,
    /// librqbit's default: `[::]:0`, dual stack, every interface.
    Default,
}

pub struct EngineOpts {
    pub listen: Listen,
    pub upload_bps: Option<u32>,
    pub request_window: Option<usize>,
    /// Blocking permits; every open stream holds one (librqbit default 8).
    pub blocking_permits: Option<usize>,
    /// Local service discovery (multicast); librqbit enables it by default.
    pub lsd: bool,
}

pub async fn session(dir: &Path, o: EngineOpts) -> anyhow::Result<Arc<Session>> {
    std::fs::create_dir_all(dir)?;
    let listen = match o.listen {
        Listen::None => None,
        Listen::Loopback => Some(ListenerOptions {
            mode: ListenerMode::TcpOnly,
            listen_addr: "127.0.0.1:0".parse()?,
            ipv4_only: true,
            ..Default::default()
        }),
        Listen::Default => Some(ListenerOptions::default()),
    };
    let s = Session::new_with_opts(
        dir.to_owned(),
        SessionOptions {
            // No DHT, no trackers, no persistence: nothing leaves the
            // machine and nothing is written outside `dir`.
            dht: None,
            disable_trackers: true,
            persistence: None,
            fastresume: false,
            listen,
            disable_local_service_discovery: !o.lsd,
            ipv4_only: true,
            runtime_worker_threads: o.blocking_permits,
            connect: Some(librqbit::ConnectionOptions {
                peer_opts: Some(PeerConnectionOptions {
                    max_request_window: o.request_window,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ratelimits: LimitsConfig {
                upload_bps: o.upload_bps.and_then(NonZeroU32::new),
                download_bps: None,
            },
            ..Default::default()
        },
    )
    .await?;
    Ok(s)
}

/// Child process: seeds both encodes and prints one JSON line with its
/// address and the .torrent paths, then seeds until stdin closes.
pub async fn run_seeder(
    work: &Path,
    upload_bps: u32,
    piece_kib: u32,
    seconds: u32,
) -> anyhow::Result<()> {
    let media = work.join("media");
    let sess = session(
        &work.join("seed-state"),
        EngineOpts {
            listen: Listen::Loopback,
            upload_bps: Some(upload_bps),
            request_window: None,
            blocking_permits: None,
            lsd: false,
        },
    )
    .await?;
    let mut torrents = vec![];
    for e in &crate::media::ENCODES {
        let dir = crate::media::torrent_dir(&media, e.label, seconds);
        let (res, handle) = sess
            .create_and_serve_torrent(
                &dir,
                CreateTorrentOptions {
                    name: None,
                    trackers: vec![],
                    piece_length: Some(piece_kib * 1024),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        handle.wait_until_initialized().await?;
        let tpath = work.join(format!("clip-{}.torrent", e.label));
        std::fs::write(&tpath, res.as_bytes()?)?;
        torrents.push(json!({
            "label": e.label,
            "torrent": tpath,
            "magnet": res.as_magnet().to_string(),
        }));
    }
    let addr = sess.listen_addr().context("seeder has no listener")?;
    println!(
        "{}",
        json!({"listen": addr.to_string(), "torrents": torrents})
    );
    // Seed until the parent goes away.
    let mut sink = [0u8; 64];
    let _ = tokio::io::stdin().read(&mut sink).await;
    sess.stop().await;
    Ok(())
}

pub struct Seeder {
    pub child: tokio::process::Child,
    pub addr: SocketAddr,
    pub torrents: Vec<(String, PathBuf, String)>,
}

pub async fn spawn_seeder(
    work: &Path,
    upload_bps: u32,
    piece_kib: u32,
    seconds: u32,
) -> anyhow::Result<Seeder> {
    let exe = std::env::current_exe()?;
    let mut child = tokio::process::Command::new(exe)
        .arg("seed")
        .arg(work)
        .arg(upload_bps.to_string())
        .arg(piece_kib.to_string())
        .arg(seconds.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let out = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(out).read_line(&mut line).await?;
    let v: serde_json::Value = serde_json::from_str(&line).context("seeder output")?;
    let addr = v["listen"].as_str().context("listen")?.parse()?;
    let torrents = v["torrents"]
        .as_array()
        .context("torrents")?
        .iter()
        .map(|t| {
            (
                t["label"].as_str().unwrap_or("").to_owned(),
                PathBuf::from(t["torrent"].as_str().unwrap_or("")),
                t["magnet"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    Ok(Seeder {
        child,
        addr,
        torrents,
    })
}

/// Adds a torrent selecting only its `.mkv`, with the seeder as the only
/// peer. Returns the handle and the video file's id and length.
pub async fn add_video(
    sess: &Arc<Session>,
    add: AddTorrent<'static>,
    peer: SocketAddr,
    out: &Path,
) -> anyhow::Result<(Arc<librqbit::ManagedTorrent>, usize, u64)> {
    // First pass: list only, to pick the file without touching the disk.
    // For a magnet this fetches the metadata from the peer; the second pass
    // reuses it as torrent bytes instead of fetching it again.
    let list = sess
        .add_torrent(
            add,
            Some(AddTorrentOptions {
                list_only: true,
                initial_peers: Some(vec![peer]),
                disable_trackers: true,
                ..Default::default()
            }),
        )
        .await?;
    let librqbit::AddTorrentResponse::ListOnly(list) = list else {
        anyhow::bail!("expected list-only response");
    };
    let (file_id, len) = pick_video(&list.info)?;
    let handle = sess
        .add_torrent(
            AddTorrent::TorrentFileBytes(list.torrent_bytes.clone()),
            Some(AddTorrentOptions {
                only_files: Some(vec![file_id]),
                initial_peers: Some(vec![peer]),
                disable_trackers: true,
                output_folder: Some(out.to_str().context("utf-8")?.to_owned()),
                overwrite: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("no handle")?;
    Ok((handle, file_id, len))
}

/// What our wrapper must check on untrusted metadata before streaming:
/// exactly one candidate video, by extension, with a sane size. The name is
/// only used for this choice; it never reaches a URL, a path we build, or
/// a command line.
pub fn pick_video<B: AsRef<[u8]>>(
    info: &librqbit::ValidatedTorrentMetaV1Info<B>,
) -> anyhow::Result<(usize, u64)> {
    let mut found = None;
    for (i, fd) in info.iter_file_details().enumerate() {
        if fd.attrs().padding || fd.attrs().symlink {
            continue;
        }
        let name = fd.filename.to_pathbuf();
        let ext = name
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(ext.as_deref(), Some("mkv" | "mp4" | "webm")) {
            anyhow::ensure!(
                found.is_none(),
                "more than one video file; the user must choose"
            );
            found = Some((i, fd.len));
        }
    }
    let (i, len) = found.context("no video file")?;
    anyhow::ensure!(len > 0 && len < 256 << 30, "implausible video size {len}");
    Ok((i, len))
}

/// mpv detects formats by content, not by our Content-Type or the name, so
/// a torrent's ".mkv" could hold a playlist that sends mpv to any host.
/// Accept only Matroska/WebM (EBML magic) or MP4 (`ftyp` box), read from
/// the verified first piece, before the URL is given to mpv.
pub async fn check_container(
    torrent: Arc<librqbit::ManagedTorrent>,
    file_id: usize,
) -> anyhow::Result<&'static str> {
    use tokio::io::AsyncReadExt;
    let stream = torrent.stream(file_id).await?;
    let mut stream = Box::pin(stream);
    let mut head = [0u8; 12];
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        stream.read_exact(&mut head),
    )
    .await
    .context("timeout reading the file header")??;
    container_of(&head).context("not a Matroska, WebM or MP4 file")
}

pub fn container_of(head: &[u8; 12]) -> Option<&'static str> {
    if head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        Some("matroska")
    } else if &head[4..8] == b"ftyp" {
        Some("mp4")
    } else {
        None
    }
}
