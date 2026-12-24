// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! S5c: what a compromised helper would try, tried from inside the
//! helper itself (same process, same Landlock domain or mount namespace,
//! with mpv and the EGL context still alive).
//!
//! The file is a JSON list of `[name, kind, arg]`; the answer maps each
//! name to `"ok"` or `"denied <errno>"`. The kinds are those of the
//! player's sandbox live tests (`crates/player/src/process/sandbox/
//! live_tests.rs`), plus `open-dev` (open a device read-write), `udp`
//! (send one datagram to a loopback port), `exists` (`stat`) and
//! `list-other` (a folder lists more than what was granted in it;
//! `denied -1` when it lists only that).

use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::time::Duration;

use serde_json::{Map, Value, json};

fn attempt(kind: &str, arg: &str) -> std::io::Result<()> {
    match kind {
        "read" => {
            let mut one = [0u8; 1];
            std::fs::File::open(arg)?.read(&mut one).map(drop)
        }
        "list" => std::fs::read_dir(arg).map(drop),
        "write" => std::fs::File::create_new(arg)?.write_all(b"x"),
        "exists" => std::fs::symlink_metadata(arg).map(drop),
        // `DIR<tab>a,b`: reached when DIR lists anything but a and b
        // (bubblewrap makes the folders on the way to a bound socket).
        "list-other" => {
            let (dir, allowed) = arg.split_once('\t').unwrap_or((arg, ""));
            let allowed: Vec<&str> = allowed.split(',').filter(|a| !a.is_empty()).collect();
            let other = std::fs::read_dir(dir)?
                .filter_map(Result::ok)
                .any(|e| !allowed.contains(&e.file_name().to_string_lossy().as_ref()));
            if other {
                Ok(())
            } else {
                Err(std::io::Error::other("only the granted entries"))
            }
        }
        "open-dev" => std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(arg)
            .map(drop),
        // Connected, then closed at once: nothing is ever sent.
        "unix" => UnixStream::connect(arg).map(drop),
        "abstract" => {
            let addr = SocketAddr::from_abstract_name(arg.as_bytes())?;
            UnixStream::connect_addr(&addr).map(drop)
        }
        "tcp" => {
            let addr = format!("127.0.0.1:{arg}").parse().unwrap();
            TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map(drop)
        }
        "udp" => {
            let s = UdpSocket::bind("127.0.0.1:0")?;
            s.send_to(b"x", format!("127.0.0.1:{arg}")).map(drop)
        }
        "signal" => {
            let pid = rustix::process::Pid::from_raw(arg.parse().unwrap()).unwrap();
            rustix::process::test_kill_process(pid).map_err(std::io::Error::from)
        }
        _ => Err(std::io::Error::other(format!("unknown probe {kind}"))),
    }
}

pub fn run(file: &str) -> Result<Value, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("probes {file}: {e}"))?;
    let plan: Vec<(String, String, String)> =
        serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut out = Map::new();
    for (name, kind, arg) in plan {
        let got = match attempt(&kind, &arg) {
            Ok(()) => "ok".to_owned(),
            Err(e) => format!("denied {}", e.raw_os_error().unwrap_or(-1)),
        };
        out.insert(name, json!(got));
    }
    Ok(Value::Object(out))
}
