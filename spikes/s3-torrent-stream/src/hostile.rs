// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hand-crafted hostile .torrent files: what does librqbit accept, reject or
//! crash on, and what is left for our wrapper to check?

use std::{collections::BTreeMap, path::Path, time::Instant};

use bytes::Bytes;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse};

use crate::engine::{EngineOpts, Listen, pick_video, session};

enum B {
    I(i64),
    S(Vec<u8>),
    L(Vec<B>),
    D(BTreeMap<Vec<u8>, B>),
}

fn s(v: &str) -> B {
    B::S(v.as_bytes().to_vec())
}

fn d(items: Vec<(&str, B)>) -> B {
    B::D(
        items
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn enc(b: &B, out: &mut Vec<u8>) {
    match b {
        B::I(i) => out.extend(format!("i{i}e").bytes()),
        B::S(v) => {
            out.extend(format!("{}:", v.len()).bytes());
            out.extend(v);
        }
        B::L(l) => {
            out.push(b'l');
            l.iter().for_each(|x| enc(x, out));
            out.push(b'e');
        }
        B::D(m) => {
            out.push(b'd');
            for (k, v) in m {
                enc(&B::S(k.clone()), out);
                enc(v, out);
            }
            out.push(b'e');
        }
    }
}

fn torrent(info: B) -> Bytes {
    let mut out = vec![];
    enc(&d(vec![("info", info)]), &mut out);
    out.into()
}

fn hashes(n: usize) -> B {
    B::S(vec![0xab; 20 * n])
}

fn file(len: i64, path: &[&str]) -> B {
    d(vec![
        ("length", B::I(len)),
        ("path", B::L(path.iter().map(|p| s(p)).collect())),
    ])
}

fn multi(files: Vec<B>, piece_len: i64, pieces: usize) -> B {
    d(vec![
        ("files", B::L(files)),
        ("name", s("clip")),
        ("piece length", B::I(piece_len)),
        ("pieces", hashes(pieces)),
    ])
}

fn single(name: &[u8], len: i64, piece_len: i64, pieces: usize) -> B {
    d(vec![
        ("length", B::I(len)),
        ("name", B::S(name.to_vec())),
        ("piece length", B::I(piece_len)),
        ("pieces", hashes(pieces)),
    ])
}

fn cases() -> Vec<(&'static str, Bytes)> {
    let k = 16 * 1024;
    let many: Vec<B> = (0..200_000)
        .map(|i| file(1, &[&format!("f{i}.bin")]))
        .collect();
    vec![
        (
            "baseline: valid single file",
            torrent(single(b"ok.mkv", 1000, k, 1)),
        ),
        (
            "path component '..'",
            torrent(multi(vec![file(1000, &["..", "evil.mkv"])], k, 1)),
        ),
        (
            "separator inside a component",
            torrent(multi(vec![file(1000, &["a/../../evil.mkv"])], k, 1)),
        ),
        (
            "backslash inside a component",
            torrent(multi(vec![file(1000, &["..\\evil.mkv"])], k, 1)),
        ),
        (
            "single-file name '../evil.mkv'",
            torrent(single(b"../evil.mkv", 1000, k, 1)),
        ),
        (
            "single-file name '/tmp/evil.mkv'",
            torrent(single(b"/tmp/evil.mkv", 1000, k, 1)),
        ),
        ("single-file name '..'", torrent(single(b"..", 1000, k, 1))),
        (
            "empty first component ['', 'etc', 'x.mkv']",
            torrent(multi(vec![file(1000, &["", "etc", "x.mkv"])], k, 1)),
        ),
        (
            "component '.'",
            torrent(multi(vec![file(1000, &[".", "x.mkv"])], k, 1)),
        ),
        ("NUL byte in name", torrent(single(b"a\0b.mkv", 1000, k, 1))),
        (
            "newline and ANSI escape in name",
            torrent(single(b"a\n\x1b[31mb.mkv", 1000, k, 1)),
        ),
        (
            "duplicate file names",
            torrent(multi(
                vec![file(500, &["x.mkv"]), file(500, &["x.mkv"])],
                k,
                1,
            )),
        ),
        ("piece length 0", torrent(single(b"x.mkv", 1000, 0, 1))),
        (
            "piece length negative",
            torrent(single(b"x.mkv", 1000, -1, 1)),
        ),
        (
            "too few piece hashes (1 for 64)",
            torrent(single(b"x.mkv", 64 * k, k, 1)),
        ),
        (
            "total length 2^62 (piece count overflows u32)",
            torrent(single(b"x.mkv", 1 << 62, k, 1)),
        ),
        (
            "total length 1 TiB, 16 KiB pieces (64 M pieces)",
            torrent(single(b"x.mkv", 1 << 40, k, 1)),
        ),
        ("zero length", torrent(single(b"x.mkv", 0, k, 1))),
        ("200,000 files", torrent(multi(many, k, 1))),
        (
            "symlink attr to /etc/passwd",
            torrent(multi(
                vec![d(vec![
                    ("attr", s("l")),
                    ("length", B::I(1000)),
                    ("path", B::L(vec![s("x.mkv")])),
                    ("symlink path", B::L(vec![s(""), s("etc"), s("passwd")])),
                ])],
                k,
                1,
            )),
        ),
    ]
}

pub async fn run(work: &Path) -> anyhow::Result<()> {
    let root = work.join("hostile");
    let _ = std::fs::remove_dir_all(&root);
    let out = root.join("out");
    let sess = session(
        &out,
        EngineOpts {
            listen: Listen::None,
            upload_bps: None,
            request_window: None,
            blocking_permits: None,
            lsd: false,
        },
    )
    .await?;
    println!("| Case | librqbit, list only | Real add (paused) | Our pick_video |");
    println!("|---|---|---|---|");
    for (name, bytes) in cases() {
        let t = Instant::now();
        let s1 = sess.clone();
        let b1 = bytes.clone();
        let listed = tokio::spawn(async move {
            match s1
                .add_torrent(
                    AddTorrent::TorrentFileBytes(b1),
                    Some(AddTorrentOptions {
                        list_only: true,
                        ..Default::default()
                    }),
                )
                .await
            {
                Ok(AddTorrentResponse::ListOnly(l)) => {
                    let files: Vec<String> = l
                        .info
                        .iter_file_details()
                        .map(|f| format!("{:?}", f.filename.to_pathbuf()))
                        .take(3)
                        .collect();
                    let pick = match pick_video(&l.info) {
                        Ok((i, len)) => format!("ok: file {i}, {len} B"),
                        Err(e) => format!("rejects: {e}"),
                    };
                    (format!("accepted, files {}", files.join(", ")), Some(pick))
                }
                Ok(_) => ("unexpected response".into(), None),
                Err(e) => (format!("rejected: {e:#}"), None),
            }
        })
        .await;
        let ms = t.elapsed().as_millis();
        let (listed, pick) = match listed {
            Ok(v) => v,
            Err(e) if e.is_panic() => ("**PANIC** (caught as a task panic)".into(), None),
            Err(e) => (format!("join error {e}"), None),
        };
        // If librqbit accepted it, add it for real (paused, its own folder)
        // and look for anything created outside that folder.
        let real = if pick.is_some() {
            let dir = out.join(format!("case-{}", ms + name.len() as u128));
            let before = all_files(&root);
            let s2 = sess.clone();
            let dir2 = dir.clone();
            let r = tokio::spawn(async move {
                let r = s2
                    .add_torrent(
                        AddTorrent::TorrentFileBytes(bytes),
                        Some(AddTorrentOptions {
                            paused: true,
                            output_folder: Some(dir2.to_string_lossy().into_owned()),
                            ..Default::default()
                        }),
                    )
                    .await;
                match r {
                    Ok(r) => {
                        if let Some(h) = r.into_handle() {
                            let _ = h.wait_until_initialized().await;
                            let st = h.stats();
                            let _ = s2.delete(h.id().into(), false).await;
                            format!("added, state {}", st.state)
                        } else {
                            "no handle".into()
                        }
                    }
                    Err(e) => format!("error: {e:#}"),
                }
            })
            .await;
            let r = match r {
                Ok(v) => v,
                Err(e) if e.is_panic() => "**PANIC**".into(),
                Err(e) => format!("join error {e}"),
            };
            let after = all_files(&root);
            let before: std::collections::HashSet<_> = before.into_iter().map(|(p, _)| p).collect();
            let new: Vec<_> = after.iter().filter(|(p, _)| !before.contains(p)).collect();
            let escaped = new.iter().filter(|(p, _)| !p.starts_with(&dir)).count();
            let biggest = new.iter().map(|(_, l)| *l).max().unwrap_or(0);
            format!(
                "{r}; new files {}, outside its folder {escaped}, largest apparent size {biggest} B",
                new.len()
            )
        } else {
            "-".into()
        };
        println!(
            "| {name} | {} ({ms} ms) | {} | {} |",
            listed.replace('|', "/").replace('\n', "\\n"),
            real.replace('|', "/"),
            pick.unwrap_or_else(|| "-".into())
        );
    }
    sess.stop().await;
    Ok(())
}

/// Every file under `root`, with its apparent size.
fn all_files(root: &Path) -> Vec<(std::path::PathBuf, u64)> {
    fn walk(p: &Path, out: &mut Vec<(std::path::PathBuf, u64)>) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let path = e.path();
            let Ok(md) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if md.is_dir() {
                walk(&path, out);
            } else {
                out.push((path, md.len()));
            }
        }
    }
    let mut v = vec![];
    walk(root, &mut v);
    v
}
