// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::{LaunchOptions, MpvProcess, Output};
use super::{Access, Sandbox, mechanism};

pub(super) const PYTHON: &str = "/usr/bin/python3";

/// Numbers the abstract sockets: unique per test, also when tests share
/// a process (`cargo test`).
static NEXT: AtomicU32 = AtomicU32::new(0);
pub(super) const WAIT: Duration = Duration::from_secs(10);

/// Whether this machine can give `sandbox`, asked without the module:
/// Landlock in the kernel's security modules, the kernel's release, and
/// bubblewrap making its namespaces.
pub(super) fn this_machine_has(sandbox: Sandbox) -> bool {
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
        // ABI 9 came with Linux 7.1; ABI 6 (TCP and the scopes) with 6.12.
        Sandbox::Landlock => landlock && version >= (7, 1),
        Sandbox::Bubblewrap => landlock && version >= (6, 12) && bwrap(),
        _ => false,
    }
}

/// What the stub does: each probe is a name, a kind and its arguments.
/// Once the test has written `go` in its working folder (the run
/// folder), so the launch is over and only what stays for mpv's life is
/// tried, it writes `{name: "ok" | "denied <errno>"}` to `probes.json`
/// there, then waits for its socket to close.
const STUB: &str = r#"
import ctypes, json, os, socket, sys, time

if "--version" in sys.argv:
    print("mpv v0.42.0 Copyright (C) 2000-2026 mpv/MPlayer/mplayer2 projects")
    sys.exit(0)
"#;

/// The probes, kept in the stub's file (its environment is filtered).
pub(super) fn stub_source(probes: &Value) -> String {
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
    elif kind == "udp":
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.sendto(b"x", ("127.0.0.1", int(arg)))
        s.close()
    elif kind == "open-dev":
        os.close(os.open(arg, os.O_RDWR | os.O_NONBLOCK))
    elif kind == "signal":
        os.kill(int(arg), 0)
    elif kind.startswith("thread-"):
        # Through each thread of Nimbus's (`pid fd`): reached when any one
        # lets it through.
        pid, fd = arg.split()
        tasks = os.listdir("/proc/%s/task" % pid)
        last = PermissionError(13, "no thread")
        for tid in tasks:
            try:
                thread(kind, pid, tid, fd)
                return
            except OSError as e:
                last = e
        raise last
    else:
        raise ValueError(kind)

def thread(kind, pid, tid, fd):
    base = "/proc/%s/task/%s" % (pid, tid)
    if kind == "thread-environ":
        with open(base + "/environ", "rb") as f:
            f.read(1)
    elif kind == "thread-fd":
        os.close(os.open("%s/fd/%s" % (base, fd), os.O_RDONLY | os.O_NONBLOCK))
    elif kind == "thread-signal":
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.tgkill(int(pid), int(tid), 0) != 0:
            raise OSError(ctypes.get_errno(), "tgkill")
    else:
        raise ValueError(kind)

while not os.path.exists("go"):
    time.sleep(0.01)

results = {}
for name, kind, arg in PROBES:
    try:
        attempt(kind, arg)
        results[name] = "ok"
    except OSError as e:
        results[name] = "denied %s" % (e.errno,)
with open("env.json", "w") as f:
    json.dump(dict(os.environ), f)
with open("probes.json.part", "w") as f:
    json.dump(results, f)
os.rename("probes.json.part", "probes.json")
sock = socket.socket(fileno=0)
while sock.recv(4096):
    pass
"#;

/// The test's folders and listeners. Dropped at the end of the test.
pub(super) struct World {
    pub(super) root: tempfile::TempDir,
    pub(super) home: PathBuf,
    pub(super) runtime: PathBuf,
    pub(super) media: PathBuf,
    pub(super) shots: PathBuf,
    pub(super) episode: PathBuf,
    pub(super) allowed: TcpListener,
    pub(super) other: TcpListener,
    _listeners: Vec<UnixListener>,
    pub(super) abstract_name: String,
    memfd: std::os::fd::OwnedFd,
    pipe: (std::io::PipeReader, std::io::PipeWriter),
}

impl World {
    pub(super) fn new() -> Self {
        // Not hidden (`.tmp…`): a hidden folder is never granted whole.
        let root = tempfile::Builder::new()
            .prefix("nimbus-sandbox-")
            .tempdir()
            .unwrap();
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
        fs::create_dir_all(home.join(".local/share/nimbus")).unwrap();
        fs::write(home.join(".local/share/nimbus/nimbus.db"), "example-db").unwrap();
        let episode = media.join("Example Show - 01.mkv");
        fs::write(&episode, [0x1a, 0x45, 0xdf, 0xa3]).unwrap();
        fs::write(media.join("Example Show - 01.ass"), "[Script Info]\n").unwrap();
        fs::write(
            media.join("Example Show - 02.mkv"),
            [0x1a, 0x45, 0xdf, 0xa3],
        )
        .unwrap();
        fs::write(media.join("notes.txt"), "example-notes").unwrap();
        fs::write(home.join("hidden.mkv"), "example-secret").unwrap();
        std::os::unix::fs::symlink(home.join("hidden.mkv"), media.join("Example Show - 03.mkv"))
            .unwrap();
        fs::write(home.join(".Xauthority"), "example-cookie").unwrap();
        // Descriptors of Nimbus's own that a thread's `fd/` would show.
        let memfd =
            rustix::fs::memfd_create("nimbus-example", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::io::write(&memfd, b"example-secret").unwrap();
        let (pipe_out, mut pipe_in) = std::io::pipe().unwrap();
        std::io::Write::write_all(&mut pipe_in, b"example-secret").unwrap();
        let listen = |path: PathBuf| UnixListener::bind(path).unwrap();
        let abstract_name = format!(
            "nimbus-sandbox-test-{}-{}",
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
            listen(media.join("player.sock")),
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
            memfd,
            pipe: (pipe_out, pipe_in),
        }
    }

    pub(super) fn port(listener: &TcpListener) -> String {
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
        let mut denied = vec![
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
                "Nimbus's database",
                "read",
                p(&self.home.join(".local/share/nimbus/nimbus.db")),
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
                "Nimbus's environment",
                "read",
                format!("/proc/{}/environ", std::process::id()),
                false,
            ),
            (
                "a signal to Nimbus",
                "signal",
                std::process::id().to_string(),
                false,
            ),
            (
                "a socket beside the media",
                "unix",
                p(&self.media.join("player.sock")),
                false,
            ),
            (
                "a file beside the media that is not media",
                "read",
                p(&self.media.join("notes.txt")),
                false,
            ),
            (
                "a link beside the media to a file in home",
                "read",
                p(&self.media.join("Example Show - 03.mkv")),
                false,
            ),
            (
                "a file among the user's pictures",
                "write",
                p(&self.shots.join("planted")),
                false,
            ),
            (
                "the X11 cookie on Wayland",
                "read",
                p(&self.home.join(".Xauthority")),
                false,
            ),
        ];
        denied.extend(self.app_threads());
        denied
    }

    /// Nimbus through each of its threads (`/proc/<pid>/task/<tid>/`): a
    /// thread of Nimbus's in mpv's domain would let these through.
    pub(super) fn app_threads(&self) -> [(&'static str, &'static str, String, bool); 4] {
        let pid = std::process::id();
        let memfd = self.memfd.as_raw_fd();
        let pipe = self.pipe.0.as_raw_fd();
        [
            (
                "the environment of a thread of Nimbus's",
                "thread-environ",
                format!("{pid} 0"),
                false,
            ),
            (
                "a memfd of Nimbus's through a thread",
                "thread-fd",
                format!("{pid} {memfd}"),
                false,
            ),
            (
                "a pipe of Nimbus's through a thread",
                "thread-fd",
                format!("{pid} {pipe}"),
                false,
            ),
            (
                "a signal to a thread of Nimbus's",
                "thread-signal",
                format!("{pid} 0"),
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
            (
                "the next episode beside it",
                "read",
                p(&self.media.join("Example Show - 02.mkv")),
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
                p(&self.shots.join(domain::product::NAME).join("shot.png")),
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
            ("DISPLAY", ":99".as_ref()),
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
    // The launch is over: what is tried now is what mpv keeps.
    fs::write(process.run_dir().unwrap().join("go"), "").unwrap();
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
        world.shots.join("planted"),
    ] {
        assert!(!planted.exists(), "{}", planted.display());
    }
    assert!(
        world
            .shots
            .join(domain::product::NAME)
            .join("shot.png")
            .exists()
    );
}

/// A screenshot folder that is a link to a wider folder is not granted,
/// so nothing can be written there through it.
fn a_linked_screenshot_folder_is_refused(sandbox: Sandbox) {
    let world = World::new();
    std::os::unix::fs::symlink(&world.shots, world.shots.join(domain::product::NAME)).unwrap();
    let Some(results) = run(&world, sandbox) else {
        return;
    };
    let got = results
        .get("a new screenshot")
        .map_or("missing", String::as_str);
    assert_ne!(got, "ok", "{sandbox:?}");
    assert!(!world.shots.join("shot.png").exists(), "{sandbox:?}");
}

#[test]
fn landlock_refuses_a_linked_screenshot_folder() {
    a_linked_screenshot_folder_is_refused(Sandbox::Landlock);
}

#[test]
fn bubblewrap_refuses_a_linked_screenshot_folder() {
    a_linked_screenshot_folder_is_refused(Sandbox::Bubblewrap);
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
    // mpv makes it itself without a sandbox; the stub does not.
    fs::create_dir(world.shots.join(domain::product::NAME)).unwrap();
    let results = run(&world, Sandbox::Off).expect("python3 is installed");
    let failed: Vec<String> = world
        .probes()
        .iter()
        .filter(|(name, ..)| results.get(*name).map(String::as_str) != Some("ok"))
        .map(|(name, ..)| format!("{name}: {:?}", results.get(*name)))
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}
