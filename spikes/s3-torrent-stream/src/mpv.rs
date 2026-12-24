// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! External mpv over its JSON IPC socket.
//!
//! mpv is spawned with an argument vector, never through a shell, and its
//! socket lives in a private 0700 directory.

use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixStream, unix::OwnedWriteHalf},
    process::{Child, Command},
    sync::{broadcast, oneshot},
};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

pub struct Mpv {
    child: Child,
    writer: tokio::sync::Mutex<OwnedWriteHalf>,
    pending: Pending,
    next_id: AtomicU64,
    events: broadcast::Sender<Value>,
    _dir: PathBuf,
}

impl Mpv {
    /// Starts an idle mpv. `extra` are added verbatim as separate arguments.
    pub async fn spawn(run_dir: &Path, extra: &[String]) -> anyhow::Result<Self> {
        let dir = run_dir.join(format!("mpv-{}", crate::http::random_token()?));
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let sock = dir.join("ipc.sock");
        let mut cmd = Command::new("mpv");
        cmd.arg("--no-config")
            .arg("--idle=yes")
            .arg("--force-window=immediate")
            .arg("--keep-open=yes")
            // The ytdl hook would hand our URL to an external downloader.
            .arg("--ytdl=no")
            // Do not follow references inside the file (playlists, ordered
            // chapters, archives): mpv sniffs content, so a torrent's
            // ".mkv" could be a playlist pointing at any host.
            .arg("--access-references=no")
            .arg("--title=teno s3 bench")
            .arg("--geometry=960x540")
            .arg(format!("--input-ipc-server={}", sock.display()))
            .arg(format!("--log-file={}", dir.join("mpv.log").display()))
            // Screenshots taken by hand go to the run folder, not the cwd.
            .arg(format!("--screenshot-dir={}", run_dir.display()))
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let child = cmd.spawn().context("spawning mpv")?;

        let mut tries = 0;
        let stream = loop {
            match UnixStream::connect(&sock).await {
                Ok(s) => break s,
                Err(_) if tries < 200 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e).context("connecting to mpv IPC"),
            }
        };
        let (rd, wr) = stream.into_split();
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(1024);
        let p = pending.clone();
        let ev = events.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(rd).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(id) = v.get("request_id").and_then(Value::as_u64) {
                    if let Some(tx) = p.lock().unwrap().remove(&id) {
                        let _ = tx.send(v);
                    }
                } else if v.get("event").is_some() {
                    let _ = ev.send(v);
                }
            }
        });
        Ok(Self {
            child,
            writer: tokio::sync::Mutex::new(wr),
            pending,
            next_id: AtomicU64::new(1),
            events,
            _dir: dir,
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn events(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    pub async fn command(&self, args: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut line = serde_json::to_vec(&json!({"command": args, "request_id": id}))?;
        line.push(b'\n');
        self.writer.lock().await.write_all(&line).await?;
        let v = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .context("mpv reply timeout")??;
        if v.get("error").and_then(Value::as_str) != Some("success") {
            // Only the command name: its arguments can hold a tokenised URL.
            let name = args.get(0).and_then(Value::as_str).unwrap_or("?");
            let err = v.get("error").and_then(Value::as_str).unwrap_or("?");
            bail!("mpv command {name} failed: {err}");
        }
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    pub async fn get(&self, prop: &str) -> anyhow::Result<Value> {
        self.command(json!(["get_property", prop])).await
    }

    pub async fn get_f64(&self, prop: &str) -> anyhow::Result<f64> {
        self.get(prop)
            .await?
            .as_f64()
            .with_context(|| format!("{prop} is not a number"))
    }

    pub async fn set(&self, prop: &str, v: Value) -> anyhow::Result<()> {
        self.command(json!(["set_property", prop, v])).await?;
        Ok(())
    }

    /// Asks mpv to quit and waits for the process to exit.
    pub async fn quit(mut self) -> anyhow::Result<std::process::ExitStatus> {
        let _ = self.command(json!(["quit"])).await;
        Ok(tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await??)
    }
}

/// Waits for an event named `name`, returning it; fails on timeout.
pub async fn wait_event(
    rx: &mut broadcast::Receiver<Value>,
    name: &str,
    timeout: Duration,
) -> anyhow::Result<Value> {
    tokio::time::timeout(timeout, async {
        loop {
            match rx.recv().await {
                Ok(v) if v.get("event").and_then(Value::as_str) == Some(name) => return Ok(v),
                Ok(v)
                    if v.get("event").and_then(Value::as_str) == Some("end-file")
                        && v.get("reason").and_then(Value::as_str) == Some("error") =>
                {
                    bail!("mpv end-file error while waiting for {name}: {v}")
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => bail!("mpv event channel: {e}"),
            }
        }
    })
    .await
    .with_context(|| format!("timeout waiting for mpv event {name}"))?
}
