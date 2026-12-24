// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S3: stream a torrent's video file into an external mpv through our
//! own loopback HTTP server, then measure start, seeks and a quality switch.
//! See docs/spikes/s3.md.

mod engine;
mod hostile;
mod http;
mod media;
mod mpv;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use librqbit::{AddTorrent, ManagedTorrent, Session};
use serde_json::{Value, json};

use crate::{
    engine::{EngineOpts, Listen},
    http::StreamServer,
    mpv::{Mpv, wait_event},
};

struct Opts {
    work: PathBuf,
    rate_mb: f64,
    piece_kib: u32,
    seconds: u32,
    seeks: usize,
    magnet: bool,
    request_window: Option<usize>,
    keyframe_seeks: bool,
}

fn parse_opts(args: &[String]) -> anyhow::Result<Opts> {
    let mut o = Opts {
        // $XDG_RUNTIME_DIR is private to the user; /tmp is shared, so a
        // folder there is only used after the ownership check below.
        work: std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("teno-s3-spike"),
        rate_mb: 5.0,
        piece_kib: 2048,
        seconds: 300,
        seeks: 6,
        magnet: false,
        request_window: None,
        keyframe_seeks: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().context("missing value");
        match a.as_str() {
            "--work" => o.work = PathBuf::from(val()?),
            "--rate" => o.rate_mb = val()?.parse()?,
            "--piece-kib" => o.piece_kib = val()?.parse()?,
            "--seconds" => o.seconds = val()?.parse()?,
            "--seeks" => o.seeks = val()?.parse()?,
            "--magnet" => o.magnet = true,
            "--keyframe-seeks" => o.keyframe_seeks = true,
            "--request-window" => o.request_window = Some(val()?.parse()?),
            other => anyhow::bail!("unknown option {other}"),
        }
    }
    private_dir(&o.work)?;
    Ok(o)
}

/// Creates `dir` with mode 0700, or accepts it only if it is a real
/// directory (not a symlink) owned by us and closed to group and others.
/// Everything the spike writes, and librqbit later deletes, is under it.
fn private_dir(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
    }
    let md = std::fs::symlink_metadata(dir)?;
    // /proc/self belongs to the effective uid of this process.
    let me = std::fs::metadata("/proc/self")?.uid();
    anyhow::ensure!(
        md.file_type().is_dir() && md.uid() == me && md.mode() & 0o077 == 0,
        "refusing work folder {}: it must be a directory owned by us with mode 0700",
        dir.display()
    );
    Ok(())
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("S3_LOG").unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_else(|| "bench".into());
    let rest = args.get(1..).unwrap_or(&[]).to_vec();
    // The torrent engine gets its own runtime on its own thread, as it will
    // in the app, where the main thread belongs to the UI.
    let engine = std::thread::Builder::new().name("engine".into()).spawn(
        move || -> anyhow::Result<()> {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()?;
            rt.block_on(async move {
                match cmd.as_str() {
                    "seed" => {
                        let work = PathBuf::from(&rest[0]);
                        private_dir(&work)?;
                        engine::run_seeder(
                            &work,
                            rest[1].parse()?,
                            rest[2].parse()?,
                            rest[3].parse()?,
                        )
                        .await
                    }
                    "bench" => bench(parse_opts(&rest)?).await,
                    "hostile" => hostile::run(&parse_opts(&rest)?.work).await,
                    "probe-listen" => probe_listen(&parse_opts(&rest)?.work).await,
                    "permits" => permits(parse_opts(&rest)?).await,
                    "playlist-trap" => playlist_trap(&parse_opts(&rest)?.work).await,
                    other => anyhow::bail!(
                        "unknown command {other}; use bench, hostile, probe-listen, permits or playlist-trap"
                    ),
                }
            })
        },
    )?;
    engine
        .join()
        .map_err(|_| anyhow::anyhow!("engine thread panicked"))?
}

fn rss_kib(pid: u32) -> (u64, u64) {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let field = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    (field("VmRSS:"), field("VmHWM:"))
}

/// Listening sockets owned by `pid`, as `proto local-address`.
fn listeners(pid: u32) -> Vec<String> {
    let out = std::process::Command::new("ss")
        .args(["-H", "-l", "-t", "-u", "-n", "-p"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let tag = format!("pid={pid},");
    out.lines()
        .filter(|l| l.contains(&tag))
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            format!("{} {}", f.first().unwrap_or(&""), f.get(4).unwrap_or(&""))
        })
        .collect()
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn mib(b: u64) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[i]
}

struct Leech {
    sess: Arc<Session>,
    api: librqbit::Api,
}

struct Added {
    handle: Arc<ManagedTorrent>,
    file_id: usize,
    len: u64,
    url: String,
}

async fn add(
    l: &Leech,
    server: &StreamServer,
    seeder: &engine::Seeder,
    idx: usize,
    magnet: bool,
    out: &Path,
) -> anyhow::Result<Added> {
    let (label, tpath, mag) = &seeder.torrents[idx];
    // One folder per torrent. With an explicit output folder librqbit puts
    // a multi-file torrent's files straight into it, so two torrents with
    // the same inner names would write to the same files (finding 6).
    let out = out.join(label);
    let add = if magnet {
        AddTorrent::Url(mag.clone().into())
    } else {
        // A real app must cap this read: torrent files are untrusted input.
        let bytes = std::fs::read(tpath)?;
        anyhow::ensure!(bytes.len() < 16 << 20, "torrent file too large");
        AddTorrent::TorrentFileBytes(bytes.into())
    };
    let (handle, file_id, len) = engine::add_video(&l.sess, add, seeder.addr, &out).await?;
    engine::check_container(handle.clone(), file_id).await?;
    let url = server.add_route(handle.clone(), file_id, len, "video.mkv")?;
    Ok(Added {
        handle,
        file_id,
        len,
        url,
    })
}

/// Whether the piece holding byte `off` of the file is downloaded.
fn have_at(l: &Leech, a: &Added, off: u64) -> anyhow::Result<bool> {
    let (bf, _) = l
        .api
        .api_dump_haves(a.handle.id().into())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let (plen, foff) = a.handle.with_metadata(|m| {
        (
            m.info.lengths().default_piece_length() as u64,
            m.file_infos[a.file_id].offset_in_torrent,
        )
    })?;
    let piece = ((foff + off) / plen) as usize;
    Ok(bf.get(piece).map(|b| *b).unwrap_or(false))
}

/// A seek target far from `now`, whose next 8 MiB are not downloaded yet.
fn pick_target(
    l: &Leech,
    a: &Added,
    dur: f64,
    now: f64,
    used: &[f64],
) -> anyhow::Result<Option<f64>> {
    let mut best: Option<(f64, f64)> = None;
    let mut t = 10.0;
    while t < dur - 15.0 {
        let off = (t / dur * a.len as f64) as u64;
        let mut free = true;
        for k in 0..4 {
            let o = (off + k * (2 << 20)).min(a.len - 1);
            if have_at(l, a, o)? {
                free = false;
                break;
            }
        }
        let near_used = used.iter().any(|u| (u - t).abs() < 20.0);
        if free && !near_used {
            let dist = (t - now).abs();
            if best.is_none_or(|(_, d)| dist > d) {
                best = Some((t, dist));
            }
        }
        t += 5.0;
    }
    Ok(best.map(|b| b.0))
}

fn track_opt(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::Bool(false) => "no".into(),
        _ => "auto".into(),
    }
}

/// Quality switch: keep position, tracks, speed and volume.
async fn switch(mpv: &Mpv, url: &str) -> anyhow::Result<(f64, f64, f64)> {
    let aid = track_opt(&mpv.get("aid").await?);
    let sid = track_opt(&mpv.get("sid").await?);
    let mut ev = mpv.events();
    let t0 = Instant::now();
    let pos = mpv.get_f64("time-pos").await?;
    mpv.command(json!([
        "loadfile",
        url,
        "replace",
        -1,
        format!("start={pos:.3},aid={aid},sid={sid}")
    ]))
    .await?;
    wait_event(&mut ev, "playback-restart", Duration::from_secs(30)).await?;
    let took = t0.elapsed();
    let new_pos = mpv.get_f64("time-pos").await?;
    Ok((ms(took), pos, new_pos))
}

async fn bench(o: Opts) -> anyhow::Result<()> {
    let me = std::process::id();
    let rate = (o.rate_mb * 1_000_000.0) as u32;
    media::ensure(&o.work.join("media"), o.seconds)?;
    let run = o.work.join("run");
    let _ = std::fs::remove_dir_all(&run);
    std::fs::create_dir_all(&run)?;

    let seeder = engine::spawn_seeder(&o.work, rate, o.piece_kib, o.seconds).await?;
    let seeder_pid = seeder.child.id().unwrap_or(0);
    let out = run.join("leech");
    let sess = engine::session(
        &out,
        EngineOpts {
            listen: Listen::Loopback,
            upload_bps: None,
            request_window: o.request_window,
            blocking_permits: None,
            lsd: false,
        },
    )
    .await?;
    let l = Leech {
        api: librqbit::Api::new(sess.clone(), None),
        sess,
    };
    let server = StreamServer::start(http::WRITE_TIMEOUT).await?;

    println!("# S3 bench");
    println!();
    println!(
        "seeder upload limit {:.1} MB/s, piece {} KiB, clip {} s, {} seeks ({}), add by {}, request window {}",
        o.rate_mb,
        o.piece_kib,
        o.seconds,
        o.seeks,
        if o.keyframe_seeks {
            "to keyframes"
        } else {
            "exact"
        },
        if o.magnet { "magnet" } else { ".torrent" },
        o.request_window
            .map_or("default (128)".into(), |w| w.to_string())
    );
    println!();

    let t_mpv = Instant::now();
    let mpv = Mpv::spawn(&run, &[]).await?;
    let mpv_pid = mpv.pid().unwrap_or(0);
    println!(
        "mpv idle and IPC connected: {:.0} ms (not counted below)",
        ms(t_mpv.elapsed())
    );

    // 1. Start.
    let mut ev = mpv.events();
    let t0 = Instant::now();
    let hi = add(&l, &server, &seeder, 0, o.magnet, &out).await?;
    let t_added = t0.elapsed();
    mpv.command(json!(["loadfile", hi.url, "replace"])).await?;
    wait_event(&mut ev, "file-loaded", Duration::from_secs(60)).await?;
    let t_loaded = t0.elapsed();
    wait_event(&mut ev, "playback-restart", Duration::from_secs(60)).await?;
    let t_first = t0.elapsed();
    let st = hi.handle.stats();
    println!();
    println!("## Start (1080p, {:.1} MiB)", mib(hi.len));
    println!();
    println!("| Step | Time since add |");
    println!("|---|---|");
    println!("| torrent added (handle) | {:.0} ms |", ms(t_added));
    println!("| mpv file-loaded | {:.0} ms |", ms(t_loaded));
    println!(
        "| **first frame (playback-restart)** | **{:.0} ms** |",
        ms(t_first)
    );
    println!("| downloaded by then | {:.1} MiB |", mib(st.progress_bytes));
    let rss_start = rss_kib(me);
    let listen_playing = listeners(me);

    probe_http(&server, &hi.url).await?;
    probe_stalled_readers(&hi).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;

    // 2. Seeks to far positions that are not downloaded yet.
    let dur = mpv.get_f64("duration").await?;
    let mut lat = vec![];
    let mut used = vec![];
    println!();
    println!("## Seeks (1080p)");
    println!();
    println!(
        "| # | From s | To s | Target piece downloaded before? | Latency | Playing 2 s later |"
    );
    println!("|---|---|---|---|---|---|");
    for i in 0..o.seeks {
        let now = mpv.get_f64("time-pos").await?;
        let Some(target) = pick_target(&l, &hi, dur, now, &used)? else {
            println!(
                "| {} | {now:.1} | - | no undownloaded region left | - | - |",
                i + 1
            );
            break;
        };
        used.push(target);
        let off = (target / dur * hi.len as f64) as u64;
        let had = have_at(&l, &hi, off)?;
        let mut ev = mpv.events();
        let t = Instant::now();
        let flags = if o.keyframe_seeks {
            "absolute+keyframes"
        } else {
            "absolute"
        };
        mpv.command(json!(["seek", target, flags])).await?;
        wait_event(&mut ev, "playback-restart", Duration::from_secs(30)).await?;
        let d = t.elapsed();
        lat.push(ms(d));
        let p0 = mpv.get_f64("time-pos").await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let p1 = mpv.get_f64("time-pos").await?;
        println!(
            "| {} | {now:.1} | {target:.1} | {} | {:.0} ms | {} (+{:.1} s) |",
            i + 1,
            if had { "yes" } else { "no" },
            ms(d),
            if p1 - p0 > 1.5 { "yes" } else { "stalled" },
            p1 - p0
        );
    }
    let n = lat.len();
    let (p50, pmax) = if n > 0 {
        (pct(&mut lat, 0.5), pct(&mut lat, 1.0))
    } else {
        (0.0, 0.0)
    };
    println!();
    println!("seek latency over {n}: p50 {p50:.0} ms, max {pmax:.0} ms");
    let st = hi.handle.stats();
    let snap = st.live.as_ref().map(|l| &l.snapshot);
    println!();
    println!("## Bytes after seeks");
    println!();
    println!("| | MiB |");
    println!("|---|---|");
    println!("| video file size | {:.1} |", mib(hi.len));
    println!(
        "| verified pieces of the video | {:.1} |",
        mib(st.file_progress[hi.file_id])
    );
    println!(
        "| other file in the torrent (bonus.bin, not selected) | {:.1} |",
        mib(st
            .file_progress
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != hi.file_id)
            .map(|(_, b)| *b)
            .sum())
    );
    if let Some(s) = snap {
        println!(
            "| fetched from peers (incl. discarded) | {:.1} |",
            mib(s.fetched_bytes)
        );
        println!(
            "| downloaded and checked | {:.1} |",
            mib(s.downloaded_and_checked_bytes)
        );
    }
    println!(
        "| elapsed since add, s / implied mean rate MB/s | {:.1} / {:.2} |",
        t0.elapsed().as_secs_f64(),
        st.progress_bytes as f64 / 1e6 / t0.elapsed().as_secs_f64()
    );
    let rss_seeks = rss_kib(me);

    // 3. Quality switch to 720p (cold: torrent not added yet), then back
    //    to 1080p (warm). The old torrent is paused so they do not compete.
    mpv.set("speed", json!(1.25)).await?;
    mpv.set("volume", json!(70)).await?;
    mpv.set("sid", json!(1)).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    println!();
    println!("## Quality switch");
    println!();
    println!("| Switch | Time | time-pos before | after | Delta | Within 0.5 s |");
    println!("|---|---|---|---|---|---|");
    let t_sw = Instant::now();
    l.sess.pause(&hi.handle).await?;
    let lo = add(&l, &server, &seeder, 1, o.magnet, &out).await?;
    let add_ms = ms(t_sw.elapsed());
    let (took, before, after) = switch(&mpv, &lo.url).await?;
    let d = after - before;
    println!(
        "| 1080p to 720p, cold (add {add_ms:.0} ms + load) | {:.0} ms | {before:.3} | {after:.3} | {d:+.3} | {} |",
        add_ms + took,
        if d.abs() <= 0.5 { "yes" } else { "**no**" }
    );
    let props_after: Vec<String> = ["speed", "volume", "aid", "sid", "width"]
        .iter()
        .map(|p| p.to_string())
        .collect();
    let mut kept = vec![];
    for p in &props_after {
        kept.push(format!("{p}={}", mpv.get(p).await.unwrap_or(Value::Null)));
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    l.sess.pause(&lo.handle).await?;
    l.sess.unpause(&hi.handle).await?;
    let (took2, before2, after2) = switch(&mpv, &hi.url).await?;
    let d2 = after2 - before2;
    println!(
        "| 720p to 1080p, warm (torrent already added) | {took2:.0} ms | {before2:.3} | {after2:.3} | {d2:+.3} | {} |",
        if d2.abs() <= 0.5 { "yes" } else { "**no**" }
    );
    println!();
    println!("after the first switch: {}", kept.join(", "));
    let rss_switch = rss_kib(me);

    // 4. Memory and listeners.
    println!();
    println!("## Memory (resident, MiB)");
    println!();
    println!("| Point | Bench process (leecher + HTTP) | Peak so far |");
    println!("|---|---|---|");
    for (k, (r, h)) in [
        ("first frame", rss_start),
        ("after seeks", rss_seeks),
        ("after switches", rss_switch),
    ] {
        println!(
            "| {k} | {:.0} | {:.0} |",
            r as f64 / 1024.0,
            h as f64 / 1024.0
        );
    }
    let (sr, sh) = rss_kib(seeder_pid);
    println!(
        "| seeder process | {:.0} | {:.0} |",
        sr as f64 / 1024.0,
        sh as f64 / 1024.0
    );

    println!();
    println!("## Listening sockets while playing");
    println!();
    println!(
        "- bench (leecher + HTTP), HTTP on {}: {:?}",
        server.addr(),
        listen_playing
    );
    println!("- seeder: {:?}", listeners(seeder_pid));
    println!("- mpv: {:?}", listeners(mpv_pid));

    // 5. Shutdown paths.
    println!();
    println!("## Shutdown");
    println!();
    // a) Remove the torrent that is playing.
    let mut ev = mpv.events();
    let active_before = server.active();
    server.remove_route(&hi.url);
    l.sess.delete(hi.handle.id().into(), true).await?;
    let t_del = Instant::now();
    let mut mpv_saw = String::from("nothing within 8 s");
    while t_del.elapsed() < Duration::from_secs(8) {
        if let Ok(Ok(v)) = tokio::time::timeout(Duration::from_millis(200), ev.recv()).await {
            let e = v.get("event").and_then(Value::as_str).unwrap_or("");
            if e == "end-file" || e == "idle" {
                mpv_saw = format!("{v} after {:.1} s", t_del.elapsed().as_secs_f64());
                break;
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!(
        "- delete the playing torrent: HTTP streams {} before, {} after; mpv: {}; files left: {}",
        active_before,
        server.active(),
        mpv_saw,
        out.join("1080p").join("episode.mkv").exists()
    );
    // b) mpv quits while streaming.
    l.sess.unpause(&lo.handle).await?;
    let mut ev = mpv.events();
    mpv.command(json!(["loadfile", lo.url, "replace"])).await?;
    wait_event(&mut ev, "playback-restart", Duration::from_secs(30)).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let a0 = server.active();
    let status = mpv.quit().await?;
    let tq = Instant::now();
    while server.active() > 0 && tq.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!(
        "- mpv quits while streaming ({status}): HTTP streams {a0} before, {} after {:.0} ms",
        server.active(),
        ms(tq.elapsed())
    );
    println!("  listeners now: {:?}", listeners(me));
    // c) Remove the last torrent, stop HTTP, stop the session.
    l.sess.delete(lo.handle.id().into(), true).await?;
    let rejected = server.rejected();
    server.shutdown().await;
    println!(
        "- HTTP server stopped (503s sent: {rejected}); listeners: {:?}",
        listeners(me)
    );
    l.sess.stop().await;
    drop(l);
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("- session stopped; listeners: {:?}", listeners(me));
    drop(seeder);
    Ok(())
}

/// Sends one raw request and returns the status line.
async fn raw(addr: std::net::SocketAddr, req: Vec<u8>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Ok(mut c) = tokio::net::TcpStream::connect(addr).await else {
        return "connect failed".into();
    };
    let _ = c.write_all(&req).await;
    let mut buf = vec![0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
    head.lines().next().unwrap_or("no reply").to_owned()
}

/// Requests mpv would never send, against the live server.
async fn probe_http(server: &StreamServer, url: &str) -> anyhow::Result<()> {
    let addr = server.addr();
    let host = format!("127.0.0.1:{}", addr.port());
    let path = url.strip_prefix(&format!("http://{host}")).context("url")?;
    let token = path.split('/').nth(1).unwrap_or("");
    let get = |p: &str, extra: &str| {
        format!("GET {p} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n").into_bytes()
    };
    let mut wrong = token.to_owned().into_bytes();
    wrong[0] = if wrong[0] == b'a' { b'b' } else { b'a' };
    let wrong = String::from_utf8(wrong)?;
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("valid URL, Range 0-99", get(path, "Range: bytes=0-99\r\n")),
        (
            "token with one character changed",
            get(&format!("/{wrong}/video.mkv"), ""),
        ),
        ("no token", get("/video.mkv", "")),
        ("token, other name", get(&format!("/{token}/other.mkv"), "")),
        (
            "traversal after the token",
            get(&format!("/{token}/../../../etc/passwd"), ""),
        ),
        (
            "percent-encoded traversal",
            get(&format!("/{token}/%2e%2e/video.mkv"), ""),
        ),
        (
            "absolute-form URI",
            get(&format!("http://{host}{path}"), ""),
        ),
        (
            "Host: a rebinding name",
            format!(
                "GET {path} HTTP/1.1\r\nHost: attacker.example:{}\r\n\r\n",
                addr.port()
            )
            .into_bytes(),
        ),
        (
            "no Host header",
            format!("GET {path} HTTP/1.1\r\n\r\n").into_bytes(),
        ),
        (
            "POST",
            format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n")
                .into_bytes(),
        ),
        (
            "Range past the end",
            get(path, "Range: bytes=999999999999-\r\n"),
        ),
        (
            "16 KiB of headers",
            get(path, &format!("X-Pad: {}\r\n", "a".repeat(16 * 1024))),
        ),
    ];
    println!();
    println!("## HTTP server probes (live server, while playing)");
    println!();
    println!("| Request | Status |");
    println!("|---|---|");
    for (name, req) in cases {
        println!("| {name} | {} |", raw(addr, req).await);
    }
    // Same port on the machine's LAN address: must be refused.
    let lan = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|u| u.connect("192.0.2.1:9").map(|_| u))
        .and_then(|u| u.local_addr())
        .map(|a| a.ip());
    if let Ok(ip) = lan {
        let r = tokio::net::TcpStream::connect((ip, addr.port())).await;
        println!(
            "| connect to the LAN address (redacted) on the same port | {} |",
            if r.is_ok() { "**accepted**" } else { "refused" }
        );
    }
    // Idle connections without a request no longer take stream slots.
    let mut idle = vec![];
    for _ in 0..16 {
        idle.push(tokio::net::TcpStream::connect(addr).await?);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    println!(
        "| valid request while 16 idle connections are open | {} |",
        raw(addr, get(path, "Range: bytes=0-0\r\n")).await
    );
    drop(idle);
    Ok(())
}

/// Clients that send a valid request and never read: they must hold no
/// slot past the write timeout. Runs on a second server with a short
/// timeout, so the player's own server is not disturbed.
async fn probe_stalled_readers(hi: &Added) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let server = StreamServer::start(Duration::from_secs(2)).await?;
    let url = server.add_route(hi.handle.clone(), hi.file_id, hi.len, "video.mkv")?;
    let addr = server.addr();
    let path = url
        .strip_prefix(&format!("http://{addr}"))
        .context("url")?
        .to_owned();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n");
    let mut stalled = vec![];
    for _ in 0..http::MAX_STREAMS {
        let mut c = tokio::net::TcpStream::connect(addr).await?;
        c.write_all(req.as_bytes()).await?;
        stalled.push(c);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let active = server.active();
    let extra = raw(addr, req.clone().into_bytes()).await;
    let t = Instant::now();
    while server.active() > 0 && t.elapsed() < Duration::from_secs(30) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!(
        "| {} valid GETs that never read: streams open | {active} |",
        http::MAX_STREAMS
    );
    println!("| one more valid GET meanwhile | {extra} |");
    println!(
        "| streams still open {:.1} s later (write timeout {} s) | {} |",
        t.elapsed().as_secs_f64(),
        server.write_timeout().as_secs(),
        server.active()
    );
    println!(
        "| valid GET after they were dropped | {} |",
        raw(addr, req.into_bytes()).await
    );
    drop(stalled);
    server.shutdown().await;
    Ok(())
}

/// What does librqbit bind with its defaults, and with no listener?
async fn probe_listen(work: &Path) -> anyhow::Result<()> {
    let me = std::process::id();
    for (name, listen, lsd) in [
        ("defaults (listener + LSD), DHT off", Listen::Default, true),
        ("loopback listener, LSD off", Listen::Loopback, false),
        ("no listener, LSD off", Listen::None, false),
    ] {
        let s = engine::session(
            &work.join("probe"),
            EngineOpts {
                listen,
                upload_bps: None,
                request_window: None,
                blocking_permits: None,
                lsd,
            },
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        println!("- {name}: {:?}", listeners(me));
        s.stop().await;
        drop(s);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!("- after stop: {:?}", listeners(me));
    Ok(())
}

/// Every open FileStream holds one of the session's blocking permits, and
/// disk writes need one too. What happens with as many streams as permits?
async fn permits(o: Opts) -> anyhow::Result<()> {
    media::ensure(&o.work.join("media"), o.seconds)?;
    let seeder =
        engine::spawn_seeder(&o.work, (o.rate_mb * 1e6) as u32, o.piece_kib, o.seconds).await?;
    let permits = 8usize;
    for streams in [permits - 1, permits] {
        println!();
        println!("### {streams} streams, {permits} blocking permits");
        permits_round(&o, &seeder, permits, streams).await?;
    }
    drop(seeder);
    Ok(())
}

async fn permits_round(
    o: &Opts,
    seeder: &engine::Seeder,
    permits: usize,
    streams: usize,
) -> anyhow::Result<()> {
    let run = o.work.join("run-permits");
    let _ = std::fs::remove_dir_all(&run);
    let sess = engine::session(
        &run,
        EngineOpts {
            listen: Listen::None,
            upload_bps: None,
            request_window: None,
            blocking_permits: Some(permits),
            lsd: false,
        },
    )
    .await?;
    let bytes = std::fs::read(&seeder.torrents[0].1)?;
    let (h, fid, len) = engine::add_video(
        &sess,
        AddTorrent::TorrentFileBytes(bytes.into()),
        seeder.addr,
        &run,
    )
    .await?;
    h.wait_until_initialized().await?;
    let progress = |h: &ManagedTorrent| h.stats().progress_bytes;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let p0 = progress(&h);
    tokio::time::sleep(Duration::from_secs(2)).await;
    println!(
        "baseline: {:.1} MiB in 2 s with no streams",
        mib(progress(&h) - p0)
    );
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut tasks = vec![];
    for i in 0..streams {
        let h = h.clone();
        let t = tokio::time::timeout(Duration::from_secs(5), h.stream(fid)).await;
        let Ok(Ok(s)) = t else {
            println!("stream {i}: could not open within 5 s");
            continue;
        };
        tasks.push(tokio::spawn(async move {
            let mut s = Box::pin(s);
            let off = len / 2 + (i as u64) * (len / 20);
            s.seek(std::io::SeekFrom::Start(off)).await?;
            let mut b = [0u8; 1];
            tokio::time::timeout(Duration::from_secs(20), s.read(&mut b)).await??;
            anyhow::Ok(())
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let p1 = progress(&h);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let p2 = progress(&h);
    println!(
        "{streams} streams open and waiting on missing pieces: {:.1} MiB in the next 5 s",
        mib(p2 - p1)
    );
    let extra = tokio::time::timeout(Duration::from_secs(3), h.clone().stream(fid)).await;
    println!(
        "stream number {}: {}",
        streams + 1,
        if extra.is_ok() {
            "opened"
        } else {
            "blocked for 3 s (no permit)"
        }
    );
    let mut done = 0;
    for t in tasks {
        if matches!(t.await, Ok(Ok(()))) {
            done += 1;
        }
    }
    println!("streams that got their byte within 20 s: {done} of {streams}");
    sess.stop().await;
    Ok(())
}

/// A torrent whose "episode.mkv" is really a playlist pointing at a canary
/// listener. Does mpv follow it, and do our defences stop it?
async fn playlist_trap(work: &Path) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = work.join("trap");
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("media").join("clip");
    std::fs::create_dir_all(&dir)?;
    let canary = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let caddr = canary.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    tokio::spawn(async move {
        while let Ok((_c, _)) = canary.accept().await {
            h2.fetch_add(1, Ordering::Relaxed);
        }
    });
    std::fs::write(
        dir.join("episode.mkv"),
        format!("#EXTM3U\n#EXTINF:-1,x\nhttp://{caddr}/leak.mkv\n"),
    )?;
    let sess = engine::session(
        &root.join("state"),
        EngineOpts {
            listen: Listen::None,
            upload_bps: None,
            request_window: None,
            blocking_permits: None,
            lsd: false,
        },
    )
    .await?;
    let (_, handle) = sess
        .create_and_serve_torrent(&dir, librqbit::CreateTorrentOptions::default())
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    handle.wait_until_initialized().await?;
    let check = engine::check_container(handle.clone(), 0).await;
    println!(
        "- our header check: {}",
        match &check {
            Ok(k) => format!("accepted as {k}"),
            Err(e) => format!("rejected ({e})"),
        }
    );
    let server = StreamServer::start(http::WRITE_TIMEOUT).await?;
    let len = handle.with_metadata(|m| m.file_infos[0].len)?;
    let url = server.add_route(handle.clone(), 0, len, "video.mkv")?;
    for (name, extra) in [
        (
            "mpv without --access-references=no",
            vec!["--access-references=yes".to_owned()],
        ),
        ("mpv as the spike runs it (--access-references=no)", vec![]),
    ] {
        let before = hits.load(Ordering::Relaxed);
        let mpv = Mpv::spawn(&root, &extra).await?;
        let mut ev = mpv.events();
        mpv.command(json!(["loadfile", url, "replace"])).await?;
        let mut seen = vec![];
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if let Ok(Ok(v)) = tokio::time::timeout(Duration::from_millis(200), ev.recv()).await
                && let Some(e) = v.get("event").and_then(Value::as_str)
            {
                let r = v.get("reason").and_then(Value::as_str).unwrap_or("");
                seen.push(if r.is_empty() {
                    e.to_owned()
                } else {
                    format!("{e}({r})")
                });
            }
        }
        let _ = mpv.quit().await;
        println!(
            "- {name}: connections to the canary {}, mpv events {:?}",
            hits.load(Ordering::Relaxed) - before,
            seen
        );
    }
    server.shutdown().await;
    sess.stop().await;
    Ok(())
}
