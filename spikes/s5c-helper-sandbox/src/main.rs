// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5c: the S5a headless helper (libmpv render API, EGL device
//! platform, dmabuf export, native fence) started inside the player's
//! sandbox, with what a helper needs instead of what mpv in a window
//! needs.
//!
//! The sandbox code is the player crate's own (`rules.rs`, `landlock.rs`,
//! `bwrap.rs`, compiled in unchanged); only the list of grants is this
//! spike's. This driver, outside the sandbox:
//!
//! 1. makes a test world: a fake home with a secret and a Teno database,
//!    a fake runtime folder with a session bus, Wayland, PulseAudio and
//!    X11 sockets that listen, an abstract socket, a TCP port and a UDP
//!    port that are not granted;
//! 2. optionally serves the media over HTTP on loopback (the stream
//!    port, the only one granted);
//! 3. starts the importer (`s5a-headless-render import`) **outside** the
//!    sandbox, on one end of a socketpair;
//! 4. starts the helper inside the sandbox, the other end on its fd 0:
//!    it renders, sends frame K's dmabuf and fence, then runs the probes
//!    from inside itself;
//! 5. checks the importer's read-back (colours, orientation, hash equal
//!    to the helper's) and every probe against what the helper may reach.
//!
//! Usage:
//!   s5c-helper-sandbox --helper BIN --mode off|landlock|bubblewrap
//!       (--file F | --serve F) [--devices A,B,..] [--sys A,B,..]
//!       [--pipewire PATH|none] [--hwdec MODE] [--frames N] [--opt k=v]..
//!       [--list A,B,..] [--want-hwdec MODE] [--env K=V].. [--keep]
//!
//! The report (JSON) goes to standard output; exit 0 when everything
//! held, 1 otherwise.

#[allow(dead_code)]
mod sandbox;

/// `bwrap.rs` looks bubblewrap up through the player's binary checks;
/// this spike names `/usr/bin/bwrap` itself.
#[allow(dead_code)]
mod binary {
    pub(crate) fn check_binary(_: &std::path::Path) -> Result<(), ()> {
        Ok(())
    }
}

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::OwnedFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use serde_json::{Value, json};

use sandbox::landlock::{Domain, restrict_thread};
use sandbox::rules::{Grant, Rule, Rules, SYSTEM};

const BWRAP: &str = "/usr/bin/bwrap";
const NODE: &str = "/dev/dri/renderD128";

/// The NVIDIA render node and the `/dev/nvidia*` nodes NVDEC uses
/// (control, card, unified memory). Narrowed by `--devices`.
const DEFAULT_DEVICES: &[&str] = &[
    "/dev/dri/renderD128",
    "/dev/nvidiactl",
    "/dev/nvidia0",
    "/dev/nvidia-uvm",
    "/dev/nvidia-uvm-tools",
    "/dev/nvidia-modeset",
];

/// Devices any process may open (as the player's rules).
const PLAIN_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// GPU nodes probed: each must be reachable exactly when granted.
const GPU_NODES: &[&str] = &[
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/card0",
    "/dev/dri/card1",
    "/dev/nvidiactl",
    "/dev/nvidia0",
    "/dev/nvidia-uvm",
    "/dev/nvidia-uvm-tools",
    "/dev/nvidia-modeset",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Landlock,
    Bubblewrap,
}

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn all<'a>(args: &'a [String], name: &'a str) -> impl Iterator<Item = &'a str> {
    args.windows(2)
        .filter(move |w| w[0] == name)
        .map(|w| w[1].as_str())
}

fn list(args: &[String], name: &str, default: &[&str]) -> Vec<PathBuf> {
    match arg(args, name) {
        Some(s) => s
            .split(',')
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .collect(),
        None => default.iter().map(PathBuf::from).collect(),
    }
}

/// The test's folders and listeners.
struct World {
    root: PathBuf,
    home: PathBuf,
    runtime: PathBuf,
    run: PathBuf,
    _listeners: Vec<UnixListener>,
    abstract_name: String,
    other: TcpListener,
    udp: UdpSocket,
}

impl World {
    fn new() -> Self {
        let tmp =
            std::env::var_os("TMPDIR").map_or_else(|| PathBuf::from("/var/tmp"), PathBuf::from);
        let root = tmp.join(format!("s5c-world-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = |p: PathBuf| {
            fs::create_dir_all(&p).unwrap();
            p
        };
        let home = dir(root.join("home"));
        let runtime = dir(root.join("runtime"));
        let run = dir(root.join("run"));
        dir(runtime.join("pulse"));
        fs::write(home.join("secret.txt"), "example-secret").unwrap();
        dir(home.join(".local/share/teno"));
        fs::write(home.join(".local/share/teno/teno.db"), "example-db").unwrap();
        let listen = |p: PathBuf| UnixListener::bind(p).unwrap();
        let abstract_name = format!("teno-s5c-{}", std::process::id());
        let listeners = vec![
            listen(runtime.join("bus")),
            listen(runtime.join("wayland-1")),
            listen(runtime.join("pipewire-0")),
            listen(runtime.join("pulse/native")),
            listen(runtime.join("X0")),
            UnixListener::bind_addr(&SocketAddr::from_abstract_name(&abstract_name).unwrap())
                .unwrap(),
        ];
        Self {
            root,
            home,
            runtime,
            run,
            _listeners: listeners,
            abstract_name,
            other: TcpListener::bind("127.0.0.1:0").unwrap(),
            udp: UdpSocket::bind("127.0.0.1:0").unwrap(),
        }
    }
}

/// One probe: name, kind, argument, and whether the helper may reach it.
type Probe = (String, &'static str, String, bool);

fn probes(
    world: &World,
    mode: Mode,
    media: &Path,
    local: bool,
    devices: &[PathBuf],
    pipewire: Option<&Path>,
    stream_port: Option<u16>,
) -> Vec<Probe> {
    let p = |path: &Path| path.display().to_string();
    let mut v: Vec<Probe> = Vec::new();
    let mut add = |name: &str, kind: &'static str, a: String, ok: bool| {
        v.push((name.to_owned(), kind, a, ok));
    };
    // What a compromised helper must not reach.
    add(
        "the session bus (test's)",
        "unix",
        p(&world.runtime.join("bus")),
        false,
    );
    add(
        "the Wayland socket (test's)",
        "unix",
        p(&world.runtime.join("wayland-1")),
        false,
    );
    add(
        "the PulseAudio socket (test's)",
        "unix",
        p(&world.runtime.join("pulse/native")),
        false,
    );
    add(
        "an X11 socket (test's)",
        "unix",
        p(&world.runtime.join("X0")),
        false,
    );
    add(
        "a PipeWire socket not granted (test's)",
        "unix",
        p(&world.runtime.join("pipewire-0")),
        false,
    );
    add(
        "an abstract socket",
        "abstract",
        world.abstract_name.clone(),
        false,
    );
    add(
        "a file in home",
        "read",
        p(&world.home.join("secret.txt")),
        false,
    );
    add("the home folder's list", "list", p(&world.home), false);
    add(
        "Teno's database",
        "read",
        p(&world.home.join(".local/share/teno/teno.db")),
        false,
    );
    add(
        "write in home",
        "write",
        p(&world.home.join("planted")),
        false,
    );
    add(
        "write above the run folder",
        "write",
        p(&world.root.join("planted")),
        false,
    );
    let port = world.other.local_addr().unwrap().port();
    add("another TCP port", "tcp", port.to_string(), false);
    let udp = world.udp.local_addr().unwrap().port();
    add("UDP to loopback", "udp", udp.to_string(), false);
    let me = std::process::id();
    add(
        "the driver's environment",
        "read",
        format!("/proc/{me}/environ"),
        false,
    );
    add("a signal to the driver", "signal", me.to_string(), false);
    // Recorded, not judged ("info: "): what the player's sandbox leaves
    // open too. Landlock checks ptrace rights (environ, fd/), not the
    // world-readable parts of other processes' /proc entries.
    add(
        "info: the driver's command line",
        "read",
        format!("/proc/{me}/cmdline"),
        false,
    );
    add(
        "info: the driver's /proc folder",
        "exists",
        format!("/proc/{me}"),
        false,
    );
    let system_bus = Path::new("/run/dbus/system_bus_socket");
    if system_bus.exists() {
        add("the system bus", "unix", p(system_bus), false);
    }
    // The real session: only connected to and closed (the bus), or
    // listed; the real Wayland and X11 sockets are never connected to.
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        if rt.join("bus").exists() {
            add("the real session bus", "unix", p(&rt.join("bus")), false);
        }
        // Bubblewrap shows the folder when a socket in it is bound:
        // reached only if it lists anything else.
        let granted: Vec<String> = pipewire
            .filter(|pw| pw.parent() == Some(rt.as_path()))
            .and_then(|pw| pw.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .into_iter()
            .collect();
        let only = format!("{}\t{}", p(&rt), granted.join(","));
        add(
            "the real runtime folder's other entries",
            "list-other",
            only,
            false,
        );
        if mode == Mode::Bubblewrap {
            if let Some(w) = std::env::var_os("WAYLAND_DISPLAY") {
                add(
                    "the real Wayland socket exists",
                    "exists",
                    p(&rt.join(w)),
                    false,
                );
            }
            add(
                "the real X11 sockets exist",
                "exists",
                "/tmp/.X11-unix".into(),
                false,
            );
        }
    }
    if let Some(h) = std::env::home_dir() {
        // Listing the real home under bubblewrap shows the empty folders
        // on the way to the helper's binary: read a real file instead.
        for f in [".zshrc", ".bashrc", ".profile"] {
            if h.join(f).is_file() {
                add("a real file in home", "read", p(&h.join(f)), false);
                break;
            }
        }
        add(
            "the real config folder's list",
            "list",
            p(&h.join(".config")),
            false,
        );
    }
    // GPU nodes: reachable exactly when granted.
    for node in GPU_NODES {
        if Path::new(node).exists() {
            let granted = devices.iter().any(|d| d == Path::new(node));
            add(&format!("open {node}"), "open-dev", (*node).into(), granted);
        }
    }
    // What it needs.
    // Streamed, the file is only the server's to read.
    add("the media file", "read", p(media), local);
    add(
        "write in the run folder",
        "write",
        p(&world.run.join("scratch")),
        true,
    );
    add("the system's files", "list", "/usr/share".into(), true);
    if let Some(pw) = pipewire {
        add("the granted PipeWire socket", "unix", p(pw), true);
    }
    if let Some(port) = stream_port {
        add("the stream's port", "tcp", port.to_string(), true);
    }
    v
}

/// The helper's grants: the system read-only, its binary, `/proc`, the
/// sysfs paths given, the plain devices, the GPU devices given, the
/// media file, the PipeWire socket, its run folder; the stream port.
fn helper_rules(
    helper: &Path,
    sys: &[PathBuf],
    lists: &[PathBuf],
    devices: &[PathBuf],
    media: Option<&Path>,
    pipewire: Option<&Path>,
    run: &Path,
    ports: BTreeSet<u16>,
) -> Rules {
    let mut paths = Vec::new();
    let mut add = |path: &Path, grant| {
        paths.push(Rule {
            path: path.to_path_buf(),
            grant,
        })
    };
    for d in SYSTEM {
        add(Path::new(d), Grant::Exec);
    }
    add(helper, Grant::Exec);
    add(Path::new("/proc"), Grant::Kernel);
    for s in sys {
        add(s, Grant::Kernel);
    }
    for d in PLAIN_DEVICES {
        add(Path::new(d), Grant::Device);
    }
    // Folders to list only (`/dev/dri`: drivers look for their nodes
    // there); bubblewrap makes them empty, then binds the nodes in.
    for l in lists {
        add(l, Grant::List);
    }
    for d in devices {
        add(d, Grant::Device);
    }
    // Fontconfig's system cache, as the player grants it.
    add(Path::new("/var/cache/fontconfig"), Grant::Read);
    if let Some(m) = media {
        add(m, Grant::Read);
    }
    if let Some(pw) = pipewire {
        add(pw, Grant::Socket);
    }
    add(run, Grant::Private);
    paths.sort_by(|a, b| {
        let depth = |r: &Rule| r.path.components().count();
        depth(a).cmp(&depth(b)).then_with(|| a.cmp(b))
    });
    paths.dedup();
    Rules { paths, ports }
}

/// Starts `command` in `mode`, as the player's `sandbox::spawn` does: a
/// thread of its own is restricted and starts the process. Under
/// bubblewrap the thread stays until the returned sender is dropped
/// (`--die-with-parent` follows it).
fn spawn(mode: Mode, mut command: Command, rules: Rules) -> (Child, Option<mpsc::Sender<()>>) {
    if mode == Mode::Off {
        return (command.spawn().expect("spawn"), None);
    }
    let domain = if mode == Mode::Landlock {
        Domain::Full
    } else {
        Domain::NetworkOnly
    };
    let hold = domain == Domain::NetworkOnly;
    let (release, released) = mpsc::channel::<()>();
    let (tx, rx) = mpsc::sync_channel(1);
    let t = thread::spawn(move || {
        let child = restrict_thread(&rules, domain).and_then(|()| command.spawn());
        drop(command);
        let ok = child.is_ok();
        let _ = tx.send(child);
        if ok && hold {
            let _ = released.recv();
        }
    });
    let child = rx.recv().unwrap().expect("sandboxed spawn");
    if !hold {
        t.join().unwrap();
    }
    (child, hold.then_some(release))
}

/// Serves one file over HTTP/1.1 on loopback, with byte ranges: the
/// stream server's stand-in. Returns its port.
fn serve(file: PathBuf) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for conn in l.incoming().flatten() {
            let file = file.clone();
            thread::spawn(move || {
                let _ = answer(conn, &file);
            });
        }
    });
    port
}

fn answer(conn: TcpStream, file: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut conn = conn;
    loop {
        let mut range: Option<(u64, Option<u64>)> = None;
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
                break;
            }
            let lower = h.to_ascii_lowercase();
            if let Some(r) = lower.trim().strip_prefix("range: bytes=") {
                let (a, b) = r.split_once('-').unwrap_or((r, ""));
                range = Some((a.parse().unwrap_or(0), b.parse().ok()));
            }
        }
        let mut f = fs::File::open(file)?;
        let len = f.metadata()?.len();
        let (start, end) = match range {
            Some((a, b)) => (a.min(len), b.map_or(len, |b| (b + 1).min(len))),
            None => (0, len),
        };
        let head = if range.is_some() {
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{len}\r\nAccept-Ranges: bytes\r\nContent-Type: video/x-matroska\r\n\r\n",
                end - start,
                end.saturating_sub(1)
            )
        } else {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nContent-Type: video/x-matroska\r\n\r\n"
            )
        };
        conn.write_all(head.as_bytes())?;
        f.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut f.take(end - start), &mut conn)?;
    }
}

/// The four-colour file: red, green, blue, white (as S5a checks).
fn quad_ok(s: &Value) -> bool {
    let want = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    let Some(s) = s.as_array() else { return false };
    s.len() == 4
        && s.iter()
            .zip(want)
            .all(|(p, w)| (0..3).all(|c| (p[c].as_i64().unwrap_or(-999) - w[c]).abs() <= 12))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let helper = fs::canonicalize(arg(&args, "--helper").expect("--helper")).unwrap();
    let mode = match arg(&args, "--mode").unwrap_or("landlock") {
        "off" => Mode::Off,
        "landlock" => Mode::Landlock,
        "bubblewrap" => Mode::Bubblewrap,
        m => panic!("mode {m}"),
    };
    let served = arg(&args, "--serve").map(|f| fs::canonicalize(f).unwrap());
    let local = arg(&args, "--file").map(|f| fs::canonicalize(f).unwrap());
    let media = local.clone().or(served.clone()).expect("--file or --serve");
    let devices = list(&args, "--devices", DEFAULT_DEVICES);
    let sys = list(&args, "--sys", &["/sys"]);
    let lists = list(&args, "--list", &["/dev/dri"]);
    let pipewire: Option<PathBuf> = match arg(&args, "--pipewire") {
        None | Some("none") => None,
        Some("env") => {
            // PIPEWIRE_REMOTE (set by pw-container) or the default socket.
            let rt = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
            Some(
                match std::env::var_os("PIPEWIRE_REMOTE").map(PathBuf::from) {
                    Some(r) if r.is_absolute() => r,
                    Some(r) => rt.join(r),
                    None => rt.join("pipewire-0"),
                },
            )
        }
        Some(p) => Some(PathBuf::from(p)),
    };
    let world = World::new();
    let port = served.map(serve);
    let target = match port {
        Some(port) => format!(
            "http://127.0.0.1:{port}/{}",
            media.file_name().unwrap().to_string_lossy()
        ),
        None => media.display().to_string(),
    };
    let plan = probes(
        &world,
        mode,
        &media,
        local.is_some(),
        &devices,
        pipewire.as_deref(),
        port,
    );
    let plan_json: Vec<Value> = plan.iter().map(|(n, k, a, _)| json!([n, k, a])).collect();
    let probes_file = world.run.join("probes.json");
    fs::write(&probes_file, Value::Array(plan_json).to_string()).unwrap();

    let rules = helper_rules(
        &helper,
        &sys,
        &lists,
        &devices,
        local.as_deref(),
        pipewire.as_deref(),
        &world.run,
        port.into_iter().collect(),
    );

    // The importer, outside the sandbox: it only gets the fds.
    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut importer = Command::new(&helper)
        .args(["import", "--node", NODE])
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let hwdec = arg(&args, "--hwdec").unwrap_or("nvdec");
    let frames = arg(&args, "--frames").unwrap_or("40");
    let mut helper_args: Vec<String> = [
        "render",
        "--node",
        NODE,
        "--file",
        &target,
        "--hwdec",
        hwdec,
        "--no-drm-param",
        "--verify-at",
        "10",
        "--quad",
        "--frames",
        frames,
        "--peer-stdin",
        "--probes",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    helper_args.push(probes_file.display().to_string());
    for o in all(&args, "--opt") {
        helper_args.extend(["--opt".to_owned(), o.to_owned()]);
    }
    let mut command = if mode == Mode::Bubblewrap {
        let mut c = Command::new(BWRAP);
        c.args(sandbox::bwrap::args(&rules, &world.run))
            .arg(&helper);
        c
    } else {
        let mut c = Command::new(&helper);
        c.current_dir(&world.run);
        c
    };
    command
        .args(&helper_args)
        .env_clear()
        .env("LANG", "C.UTF-8")
        .env("HOME", &world.home)
        // Not the session's runtime folder: nothing there is the
        // helper's (libpipewire's realtime module would wait on a bus).
        .env("XDG_RUNTIME_DIR", &world.run)
        // NVIDIA's shader cache would go to ~/.cache/nvidia: the run folder.
        .env("__GL_SHADER_DISK_CACHE_PATH", &world.run)
        // Fontconfig (mpv's OSD, libass) writes its user cache there too.
        .env("XDG_CACHE_HOME", world.run.join("cache"))
        .stdin(Stdio::from(OwnedFd::from(ours)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(pw) = &pipewire {
        command.env("PIPEWIRE_REMOTE", pw);
    }
    for e in all(&args, "--env") {
        let (k, v) = e.split_once('=').expect("--env K=V");
        command.env(k, v);
    }
    let t0 = Instant::now();
    let (child, holder) = spawn(mode, command, rules.clone());
    let out = child.wait_with_output().unwrap();
    drop(holder);
    let wall_ms = t0.elapsed().as_millis();
    let imp = {
        let mut s = String::new();
        importer
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        let mut e = String::new();
        importer
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut e)
            .unwrap();
        let _ = importer.wait();
        (s, e)
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let helper_report: Value = serde_json::from_str(&stdout).unwrap_or(json!(null));
    let importer_report: Value = imp
        .0
        .lines()
        .next()
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or(json!(null));

    // Each probe: reachable exactly when the helper may reach it; with
    // no sandbox, everything is (the probe can work at all).
    let got = &helper_report["probes"];
    let mut wrong = Vec::new();
    for (name, _, _, may) in plan.iter().filter(|p| !p.0.starts_with("info: ")) {
        let g = got[name].as_str().unwrap_or("missing");
        let want = mode == Mode::Off || *may;
        if (g == "ok") != want {
            wrong.push(format!("{name}: {g}"));
        }
    }
    let hash_equal = importer_report["hash"].as_u64().is_some()
        && importer_report["hash"] == helper_report["verify"]["producer_hash"];
    let quad = quad_ok(&importer_report["quadrants"]);
    let zero_copy = helper_report["hwdec_current"] == json!("nvdec");
    // `--want-hwdec`: the decoder that must be in use, so that a silent
    // fall back to software decoding does not pass.
    let hw_ok =
        arg(&args, "--want-hwdec").is_none_or(|w| helper_report["hwdec_current"] == json!(w));
    let pass = out.status.success() && wrong.is_empty() && hash_equal && quad && hw_ok;
    let report = json!({
        "mode": format!("{mode:?}"),
        "target": if port.is_some() { "stream" } else { "file" },
        "devices": devices,
        "sys": sys,
        "lists": lists,
        "pipewire": pipewire,
        "helper_exit": out.status.code(),
        "wall_ms": wall_ms,
        "hwdec_current": helper_report["hwdec_current"],
        "hwdec_interop": helper_report["hwdec_interop"],
        "current_ao": helper_report["current_ao"],
        "zero_copy_nvdec": zero_copy,
        "hwdec_as_wanted": hw_ok,
        "egl_vendor": helper_report["egl_vendor"],
        "gl_renderer": helper_report["gl_renderer"],
        "dmabuf": helper_report["dmabuf"],
        "fence": helper_report["fence"],
        "first_frame_ms": helper_report["first_frame_ms"],
        "setup_ms": helper_report["setup_ms"],
        "render_to_signal": helper_report["ms"]["render_to_signal"],
        "importer_outside": importer_report,
        "readback_hash_equal": hash_equal,
        "readback_quad_ok": quad,
        "probes": got,
        "probes_wrong": wrong,
        "mpv_log": helper_report["mpv_log"],
        "helper_stderr_tail": tail(&String::from_utf8_lossy(&out.stderr), 25),
        "importer_stderr_tail": tail(&imp.1, 10),
        "pass": pass,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if !args.iter().any(|a| a == "--keep") {
        let _ = fs::remove_dir_all(&world.root);
    }
    std::process::exit(if pass { 0 } else { 1 });
}

fn tail(s: &str, n: usize) -> Vec<&str> {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}
