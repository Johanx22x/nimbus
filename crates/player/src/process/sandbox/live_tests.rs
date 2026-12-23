// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sandbox from inside: a stub in mpv's place (a Python program)
//! tries what a compromised mpv would, and reports each attempt.
//!
//! Everything it reaches for is the test's own: a fake home folder with
//! a secret in it, a fake runtime folder with a fake session bus, a
//! fake display and a fake sound server socket, two TCP listeners on
//! loopback (one the stream's port) and an abstract socket. The real
//! session bus is only connected to, never spoken to.
//!
//! Each mechanism is tested where this machine has it and skipped where
//! it does not (said on standard error); the same probes run without a
//! sandbox must all succeed, so a probe that cannot work fails the test
//! instead of passing over nothing.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::net::TcpListener;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::{LaunchOptions, MpvProcess, Output};
use super::{Access, Sandbox, mechanism};

const PYTHON: &str = "/usr/bin/python3";

/// Numbers the abstract sockets: unique per test, also when tests share
/// a process (`cargo test`).
static NEXT: AtomicU32 = AtomicU32::new(0);
const WAIT: Duration = Duration::from_secs(10);

/// Whether this machine can give `sandbox`, asked without the module:
/// Landlock in the kernel's security modules, the kernel's release, and
/// bubblewrap making its namespaces.
fn this_machine_has(sandbox: Sandbox) -> bool {
    let landlock = fs::read_to_string("/sys/kernel/security/lsm")
        .is_ok_and(|lsm| lsm.trim().split(',').any(|m| m == "landlock"));
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let mut numbers = release
        .split(|c: char| !c.is_ascii_digit())
        .map(|n| n.parse::<u32>().unwrap_or(0));
    let version = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
    let bwrap = || {
        std::process::Command::new("/usr/bin/bwrap")
            .args(["--unshare-user", "--ro-bind", "/", "/", "/usr/bin/true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    match sandbox {
        // ABI 9 came with Linux 7.1; ABI 4 (TCP) with 6.7.
        Sandbox::Landlock => landlock && version >= (7, 1),
        Sandbox::Bubblewrap => landlock && version >= (6, 7) && bwrap(),
        _ => false,
    }
}

/// What the stub does: each probe is a name, a kind and its arguments.
/// It writes `{name: "ok" | "denied <errno>"}` to `probes.json` in its
/// working folder (the run folder), then waits for its socket to close.
const STUB: &str = r#"
import json, os, socket, sys

if "--version" in sys.argv:
    print("mpv v0.42.0 Copyright (C) 2000-2026 mpv/MPlayer/mplayer2 projects")
    sys.exit(0)
"#;

/// The probes, kept in the stub's file (its environment is filtered).
fn stub_source(probes: &Value) -> String {
    format!(
        "#!{PYTHON}\n{STUB}\nPROBES = json.loads({plan:?})\n{RUN}",
        plan = probes.to_string(),
    )
}

const RUN: &str = r#"
def attempt(kind, arg):
    if kind == "read":
        with open(arg, "rb") as f:
            f.read(1)
    elif kind == "list":
        os.listdir(arg)
    elif kind == "write":
        with open(arg, "xb") as f:
            f.write(b"x")
    elif kind == "unix":
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(2)
        s.connect(arg)
        s.close()
    elif kind == "abstract":
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(2)
        s.connect("\0" + arg)
        s.close()
    elif kind == "tcp":
        s = socket.create_connection(("127.0.0.1", int(arg)), timeout=2)
        s.close()
    elif kind == "signal":
        os.kill(int(arg), 0)
    else:
        raise ValueError(kind)

results = {}
for name, kind, arg in PROBES:
    try:
        attempt(kind, arg)
        results[name] = "ok"
    except OSError as e:
        results[name] = "denied %s" % (e.errno,)
with open("probes.json.part", "w") as f:
    json.dump(results, f)
os.rename("probes.json.part", "probes.json")
sock = socket.socket(fileno=0)
while sock.recv(4096):
    pass
"#;

/// The test's folders and listeners. Dropped at the end of the test.
struct World {
    root: tempfile::TempDir,
    home: PathBuf,
    runtime: PathBuf,
    media: PathBuf,
    shots: PathBuf,
    episode: PathBuf,
    allowed: TcpListener,
    other: TcpListener,
    _listeners: Vec<UnixListener>,
    abstract_name: String,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(root.path()).unwrap();
        let dir = |name: &str| {
            let path = base.join(name);
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let home = dir("home");
        let runtime = dir("runtime");
        let media = dir("media");
        let shots = dir("shots");
        fs::write(home.join("secret.txt"), "example-secret").unwrap();
        fs::create_dir_all(home.join(".local/share/teno")).unwrap();
        fs::write(home.join(".local/share/teno/teno.db"), "example-db").unwrap();
        let episode = media.join("Example Show - 01.mkv");
        fs::write(&episode, [0x1a, 0x45, 0xdf, 0xa3]).unwrap();
        fs::write(media.join("Example Show - 01.ass"), "[Script Info]\n").unwrap();
        let listen = |path: PathBuf| UnixListener::bind(path).unwrap();
        let abstract_name = format!(
            "teno-sandbox-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let abstract_listener =
            UnixListener::bind_addr(&SocketAddr::from_abstract_name(&abstract_name).unwrap())
                .unwrap();
        let listeners = vec![
            listen(runtime.join("bus")),
            listen(runtime.join("wayland-9")),
            listen(runtime.join("pipewire-0")),
            listen(runtime.join("compositor.sock")),
            abstract_listener,
        ];
        Self {
            root,
            home,
            runtime,
            media,
            shots,
            episode,
            allowed: TcpListener::bind("127.0.0.1:0").unwrap(),
            other: TcpListener::bind("127.0.0.1:0").unwrap(),
            _listeners: listeners,
            abstract_name,
        }
    }

    fn port(listener: &TcpListener) -> String {
        listener.local_addr().unwrap().port().to_string()
    }

    /// The probes and what a sandbox must answer: `true` reachable.
    fn probes(&self) -> Vec<(&'static str, &'static str, String, bool)> {
        let mut probes = self.denied();
        probes.extend(self.needed());
        // The machine's real session bus, connected to and closed.
        if let Some(bus) = std::env::var_os("XDG_RUNTIME_DIR")
            .map(|r| PathBuf::from(r).join("bus"))
            .filter(|b| b.exists())
        {
            let bus = bus.display().to_string();
            probes.push(("the real session bus", "unix", bus, false));
        }
        probes
    }

    /// What mpv must not reach.
    fn denied(&self) -> Vec<(&'static str, &'static str, String, bool)> {
        let p = |path: &Path| path.display().to_string();
        vec![
            ("session bus", "unix", p(&self.runtime.join("bus")), false),
            (
                "another socket in the runtime folder",
                "unix",
                p(&self.runtime.join("compositor.sock")),
                false,
            ),
            (
                "abstract socket",
                "abstract",
                self.abstract_name.clone(),
                false,
            ),
            (
                "a file in home",
                "read",
                p(&self.home.join("secret.txt")),
                false,
            ),
            ("the home folder's list", "list", p(&self.home), false),
            (
                "Teno's database",
                "read",
                p(&self.home.join(".local/share/teno/teno.db")),
                false,
            ),
            (
                "write in home",
                "write",
                p(&self.home.join("planted")),
                false,
            ),
            (
                "write beside the media",
                "write",
                p(&self.media.join("planted")),
                false,
            ),
            (
                "write in the runtime folder",
                "write",
                p(&self.runtime.join("planted")),
                false,
            ),
            (
                "write above everything",
                "write",
                p(&self.root.path().join("planted")),
                false,
            ),
            ("another TCP port", "tcp", Self::port(&self.other), false),
            (
                "Teno's environment",
                "read",
                format!("/proc/{}/environ", std::process::id()),
                false,
            ),
            (
                "a signal to Teno",
                "signal",
                std::process::id().to_string(),
                false,
            ),
        ]
    }

    /// What it needs.
    fn needed(&self) -> Vec<(&'static str, &'static str, String, bool)> {
        let p = |path: &Path| path.display().to_string();
        vec![
            ("the episode", "read", p(&self.episode), true),
            (
                "the subtitles beside it",
                "read",
                p(&self.media.join("Example Show - 01.ass")),
                true,
            ),
            ("the stream's port", "tcp", Self::port(&self.allowed), true),
            (
                "the display",
                "unix",
                p(&self.runtime.join("wayland-9")),
                true,
            ),
            (
                "the sound server",
                "unix",
                p(&self.runtime.join("pipewire-0")),
                true,
            ),
            (
                "write in the run folder",
                "write",
                "./scratch".to_owned(),
                true,
            ),
            (
                "a new screenshot",
                "write",
                p(&self.shots.join("teno-shot.png")),
                true,
            ),
            ("the system's files", "list", "/usr/share".to_owned(), true),
        ]
    }

    fn options(&self, sandbox: Sandbox) -> LaunchOptions {
        let env: Vec<(OsString, OsString)> = [
            ("HOME", self.home.as_os_str()),
            ("XDG_RUNTIME_DIR", self.runtime.as_os_str()),
            ("WAYLAND_DISPLAY", "wayland-9".as_ref()),
            ("LANG", "C.UTF-8".as_ref()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.to_owned()))
        .collect();
        let port = self.allowed.local_addr().unwrap().port();
        LaunchOptions::new(&self.runtime, &self.shots)
            .output(Output::Headless)
            .environment(env)
            .sandbox(sandbox)
            .access(Access::new().file(&self.episode).port(port))
    }
}

/// Runs the stub in `sandbox`; `None` when the machine cannot.
fn run(world: &World, sandbox: Sandbox) -> Option<BTreeMap<String, String>> {
    if let Err(e) = mechanism(sandbox) {
        // Skipped only where the machine, asked on its own, agrees: a
        // broken check must not pass as a machine without the sandbox.
        assert!(
            !this_machine_has(sandbox),
            "this machine has {sandbox:?}, but it was refused: {e}"
        );
        eprintln!("no {sandbox:?} sandbox here ({e}); skipped");
        return None;
    }
    if !Path::new(PYTHON).exists() {
        eprintln!("no {PYTHON}; skipped");
        return None;
    }
    let bin_dir = world.root.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let probes: Vec<Value> = world
        .probes()
        .iter()
        .map(|(name, kind, arg, _)| json!([name, kind, arg]))
        .collect();
    let bin = bin_dir.join(format!("mpv-{sandbox:?}"));
    fs::write(&bin, stub_source(&Value::Array(probes))).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let canonical = fs::canonicalize(&bin).unwrap();
    let (process, _notices, _checks) =
        MpvProcess::start(&canonical, &world.options(sandbox)).unwrap();
    let out = process.run_dir().unwrap().join("probes.json");
    let deadline = Instant::now() + WAIT;
    let text = loop {
        if let Ok(text) = fs::read_to_string(&out) {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "the stub wrote nothing in {sandbox:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = process.shutdown();
    Some(serde_json::from_str(&text).unwrap())
}

fn check(sandbox: Sandbox) {
    let world = World::new();
    let Some(results) = run(&world, sandbox) else {
        return;
    };
    let mut wrong = Vec::new();
    for (name, _, _, reachable) in world.probes() {
        let got = results.get(name).map_or("missing", String::as_str);
        if (got == "ok") != reachable {
            wrong.push(format!("{name}: {got}"));
        }
    }
    assert!(wrong.is_empty(), "{sandbox:?}: {wrong:#?}");
    // Nothing was planted, and the screenshot went where it may.
    for planted in [
        world.home.join("planted"),
        world.media.join("planted"),
        world.runtime.join("planted"),
        world.root.path().join("planted"),
    ] {
        assert!(!planted.exists(), "{}", planted.display());
    }
    assert!(world.shots.join("teno-shot.png").exists());
}

#[test]
fn landlock_holds_mpv_to_what_it_needs() {
    check(Sandbox::Landlock);
}

#[test]
fn bubblewrap_holds_mpv_to_what_it_needs() {
    check(Sandbox::Bubblewrap);
}

/// The same probes with no sandbox: every one reaches what it tries,
/// so the denials above come from the sandbox and not from a probe
/// that cannot work.
#[test]
fn every_probe_reaches_its_target_without_a_sandbox() {
    let world = World::new();
    let results = run(&world, Sandbox::Off).expect("python3 is installed");
    let failed: Vec<String> = world
        .probes()
        .iter()
        .filter(|(name, ..)| results.get(*name).map(String::as_str) != Some("ok"))
        .map(|(name, ..)| format!("{name}: {:?}", results.get(*name)))
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}
