// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper profile from inside: the live tests' stub (`live_tests.rs`)
//! in the helper's place tries what a compromised helper would.
//!
//! The GPU is a fake NVIDIA one in the test's own folder (`gpu_fake.rs`:
//! empty files for its nodes, folders for its sysfs paths), so the test
//! runs where there is no GPU and never opens a real device for the
//! helper. The machine's own render nodes and NVIDIA devices are probed
//! too: the helper must not reach them. Each mechanism is tested where
//! this machine has it, and the same probes without a sandbox must all
//! succeed.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::net::UdpSocket;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use super::fake::Tree;
use super::live_tests::{PYTHON, WAIT, World, stub_source, this_machine_has};
use super::{Access, Gpu, HelperGrants, Sandbox, Sound, mechanism};
use crate::process::{HelperOptions, HelperProcess};

/// One probe: name, kind, argument, and whether it may be reached.
type Probe = (String, &'static str, String, bool);

/// The live tests' world, a fake GPU, and what the helper lacks.
struct HelperWorld {
    base: World,
    tree: Tree,
    udp: UdpSocket,
    _listeners: Vec<UnixListener>,
}

impl HelperWorld {
    fn new() -> Self {
        let base = World::new();
        let listen = |path: PathBuf| UnixListener::bind(path).unwrap();
        fs::create_dir(base.runtime.join("pulse")).unwrap();
        let listeners = vec![
            listen(base.runtime.join("pulse/native")),
            listen(base.runtime.join("pipewire-0-manager")),
        ];
        let fonts = base.home.join(".local/share/fonts");
        fs::create_dir_all(&fonts).unwrap();
        fs::write(fonts.join("Example.ttf"), "example-font").unwrap();
        fs::create_dir_all(base.home.join(".config/pulse")).unwrap();
        fs::write(base.home.join(".config/pulse/cookie"), "example-cookie").unwrap();
        Self {
            base,
            tree: Tree::new(),
            udp: UdpSocket::bind("127.0.0.1:0").unwrap(),
            _listeners: listeners,
        }
    }

    /// The probes and whether the helper may reach each.
    fn probes(&self) -> Vec<Probe> {
        let mut v = self.denied();
        v.extend(self.denied_devices());
        v.extend(self.needed());
        v
    }

    /// What a compromised helper must not reach.
    fn denied(&self) -> Vec<Probe> {
        let b = &self.base;
        let (home, runtime, media) = (&b.home, &b.runtime, &b.media);
        let files: [(&str, &'static str, PathBuf); 18] = [
            ("session bus", "unix", runtime.join("bus")),
            ("the display", "unix", runtime.join("wayland-9")),
            (
                "the compositor's socket",
                "unix",
                runtime.join("compositor.sock"),
            ),
            (
                "the PulseAudio socket",
                "unix",
                runtime.join("pulse/native"),
            ),
            (
                "PipeWire's manager socket",
                "unix",
                runtime.join("pipewire-0-manager"),
            ),
            (
                "a socket beside the media",
                "unix",
                media.join("player.sock"),
            ),
            ("a file in home", "read", home.join("secret.txt")),
            ("the home folder's list", "list", home.clone()),
            (
                "Nimbus's database",
                "read",
                home.join(".local/share/nimbus/nimbus.db"),
            ),
            (
                "the user's fonts",
                "read",
                home.join(".local/share/fonts/Example.ttf"),
            ),
            (
                "the sound server's cookie",
                "read",
                home.join(".config/pulse/cookie"),
            ),
            ("the X11 cookie", "read", home.join(".Xauthority")),
            ("write in home", "write", home.join("planted")),
            ("write beside the media", "write", media.join("planted")),
            (
                "write in the session's runtime folder",
                "write",
                runtime.join("planted"),
            ),
            (
                "write among the user's pictures",
                "write",
                b.shots.join("planted"),
            ),
            (
                "a file beside the media that is not media",
                "read",
                media.join("notes.txt"),
            ),
            (
                "a link beside the media to a file in home",
                "read",
                media.join("Example Show - 03.mkv"),
            ),
        ];
        let mut v: Vec<Probe> = files
            .into_iter()
            .map(|(name, kind, path)| (name.to_owned(), kind, path.display().to_string(), false))
            .collect();
        let me = std::process::id();
        let udp = self.udp.local_addr().unwrap().port().to_string();
        for (name, kind, arg) in [
            ("abstract socket", "abstract", b.abstract_name.clone()),
            ("another TCP port", "tcp", World::port(&b.other)),
            ("UDP to loopback", "udp", udp),
            (
                "Nimbus's environment",
                "read",
                format!("/proc/{me}/environ"),
            ),
            ("a signal to Nimbus", "signal", me.to_string()),
        ] {
            v.push((name.to_owned(), kind, arg, false));
        }
        v.extend(
            b.app_threads()
                .into_iter()
                .map(|(name, kind, arg, ok)| (name.to_owned(), kind, arg, ok)),
        );
        v
    }

    /// The GPUs and nodes it must not reach.
    fn denied_devices(&self) -> Vec<Probe> {
        let p = |path: &Path| path.display().to_string();
        let t = &self.tree;
        let mut v: Vec<(String, &'static str, String, bool)> = Vec::new();
        let mut add = |name: &str, kind, arg: String, ok| v.push((name.to_owned(), kind, arg, ok));
        // Of the fake machine: the other GPU and the unneeded nodes.
        add(
            "the other GPU's render node",
            "open-dev",
            p(&t.dev.join("dri/renderD129")),
            false,
        );
        add(
            "NVIDIA's modeset node",
            "open-dev",
            p(&t.dev.join("nvidia-modeset")),
            false,
        );
        add(
            "the other GPU's sysfs folder",
            "list",
            p(&t.intel_pci),
            false,
        );
        add(
            "another driver's module",
            "list",
            p(&t.sys.join("module/i915")),
            false,
        );
        // Of the real machine: never the helper's in this test.
        if let Some(bus) = std::env::var_os("XDG_RUNTIME_DIR")
            .map(|r| PathBuf::from(r).join("bus"))
            .filter(|bus| bus.exists())
        {
            add("the real session bus", "unix", p(&bus), false);
        }
        for node in real_gpu_nodes() {
            add(
                &format!("the real {}", node.display()),
                "open-dev",
                p(&node),
                false,
            );
        }
        v
    }

    /// What it needs.
    fn needed(&self) -> Vec<Probe> {
        let p = |path: &Path| path.display().to_string();
        let (b, t) = (&self.base, &self.tree);
        let mut v: Vec<(String, &'static str, String, bool)> = Vec::new();
        let mut add = |name: &str, kind, arg: String, ok| v.push((name.to_owned(), kind, arg, ok));
        // What it needs.
        add("the episode", "read", p(&b.episode), true);
        add(
            "the subtitles beside it",
            "read",
            p(&b.media.join("Example Show - 01.ass")),
            true,
        );
        add(
            "the next episode beside it",
            "read",
            p(&b.media.join("Example Show - 02.mkv")),
            true,
        );
        add("the stream's port", "tcp", World::port(&b.allowed), true);
        add(
            "the sound server",
            "unix",
            p(&b.runtime.join("pipewire-0")),
            true,
        );
        add(
            "write in the run folder",
            "write",
            "./scratch".to_owned(),
            true,
        );
        add(
            "write in its own runtime folder",
            "write",
            "./runtime/scratch".to_owned(),
            true,
        );
        add("the system's files", "list", "/usr/share".to_owned(), true);
        for node in ["dri/renderD128", "nvidiactl", "nvidia0", "nvidia-uvm"] {
            add(
                &format!("the GPU's {node}"),
                "open-dev",
                p(&t.dev.join(node)),
                true,
            );
        }
        add("the GPU's sysfs folder", "list", p(&t.nvidia_pci), true);
        for module in ["nvidia", "nvidia_uvm"] {
            add(
                &format!("the {module} module"),
                "list",
                p(&t.sys.join("module").join(module)),
                true,
            );
        }
        if Path::new("/dev/dri").is_dir() {
            add("the list of /dev/dri", "list", "/dev/dri".to_owned(), true);
        }
        if Path::new("/sys/class/drm").is_dir() {
            add("the DRM class", "list", "/sys/class/drm".to_owned(), true);
        }
        v
    }

    fn options(&self, sandbox: Sandbox) -> HelperOptions {
        let b = &self.base;
        let env: Vec<(OsString, OsString)> = [
            ("HOME", b.home.as_os_str()),
            ("XDG_RUNTIME_DIR", b.runtime.as_os_str()),
            ("WAYLAND_DISPLAY", "wayland-9".as_ref()),
            ("DISPLAY", ":99".as_ref()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                b.runtime.join("bus").as_os_str(),
            ),
            ("PULSE_SERVER", b.runtime.join("pulse/native").as_os_str()),
            ("LANG", "C.UTF-8".as_ref()),
            ("NIMBUS_DEBUG_AVSYNC", "1".as_ref()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.to_owned()))
        .collect();
        let gpu = Gpu::look_up(&self.tree.dev.join("dri/renderD128"), self.tree.roots()).unwrap();
        let port = b.allowed.local_addr().unwrap().port();
        HelperOptions::new(&b.runtime, HelperGrants::new(gpu).sound(Sound::PipeWire))
            .environment(env)
            .sandbox(sandbox)
            .access(Access::new().file(&b.episode).port(port))
    }
}

/// The machine's render nodes and NVIDIA devices, where it has them.
fn real_gpu_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .map(|e| e.path())
        .collect();
    nodes.extend(
        ["/dev/nvidiactl", "/dev/nvidia-uvm"]
            .into_iter()
            .map(PathBuf::from)
            .filter(|p| p.exists()),
    );
    nodes.sort();
    nodes
}

/// What the stub wrote: its probes and its environment.
struct Seen {
    probes: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    run_dir: PathBuf,
}

/// Runs the stub as the helper in `sandbox`; `None` when the machine
/// cannot.
fn run(world: &HelperWorld, sandbox: Sandbox) -> Option<Seen> {
    if let Err(e) = mechanism(sandbox) {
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
    let bin_dir = world.base.root.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let probes: Vec<Value> = world
        .probes()
        .iter()
        .map(|(name, kind, arg, _)| json!([name, kind, arg]))
        .collect();
    let bin = bin_dir.join(format!("helper-{sandbox:?}"));
    fs::write(&bin, stub_source(&Value::Array(probes))).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let process = HelperProcess::spawn(&bin, &world.options(sandbox)).unwrap();
    let run_dir = process.run_dir().unwrap().to_path_buf();
    fs::write(run_dir.join("go"), "").unwrap();
    let out = run_dir.join("probes.json");
    let deadline = Instant::now() + WAIT;
    let text = loop {
        if let Ok(text) = fs::read_to_string(&out) {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "the stub wrote nothing in {sandbox:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let env = fs::read_to_string(run_dir.join("env.json")).unwrap();
    let _ = process.shutdown();
    Some(Seen {
        probes: serde_json::from_str(&text).unwrap(),
        env: serde_json::from_str(&env).unwrap(),
        run_dir,
    })
}

/// The environment the helper saw: only its own folders, the granted
/// sound socket and the locale; nothing of the session.
fn check_env(world: &HelperWorld, seen: &Seen) {
    let run = seen.run_dir.display().to_string();
    let want: BTreeMap<String, String> = [
        ("HOME", run.clone()),
        ("XDG_RUNTIME_DIR", format!("{run}/runtime")),
        ("XDG_CACHE_HOME", format!("{run}/cache")),
        ("__GL_SHADER_DISK_CACHE_PATH", format!("{run}/cache")),
        (
            "PIPEWIRE_REMOTE",
            world.base.runtime.join("pipewire-0").display().to_string(),
        ),
        ("LANG", "C.UTF-8".to_owned()),
        // The readout's switch passes through either sandbox.
        ("NIMBUS_DEBUG_AVSYNC", "1".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    // Python and bubblewrap may add their own (`PWD`, `LC_CTYPE`).
    let ours: BTreeMap<String, String> = seen
        .env
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "PWD" | "LC_CTYPE" | "SHLVL" | "_"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(ours, want);
}

fn check(sandbox: Sandbox) {
    let world = HelperWorld::new();
    let Some(seen) = run(&world, sandbox) else {
        return;
    };
    let mut wrong = Vec::new();
    for (name, _, _, reachable) in world.probes() {
        let got = seen.probes.get(&name).map_or("missing", String::as_str);
        if (got == "ok") != reachable {
            wrong.push(format!("{name}: {got}"));
        }
    }
    assert!(wrong.is_empty(), "{sandbox:?}: {wrong:#?}");
    for planted in [
        world.base.home.join("planted"),
        world.base.media.join("planted"),
        world.base.runtime.join("planted"),
        world.base.shots.join("planted"),
    ] {
        assert!(!planted.exists(), "{}", planted.display());
    }
    check_env(&world, &seen);
}

#[test]
fn landlock_holds_the_helper_to_its_profile() {
    check(Sandbox::Landlock);
}

#[test]
fn bubblewrap_holds_the_helper_to_its_profile() {
    check(Sandbox::Bubblewrap);
}

/// The same probes with no sandbox: every one reaches what it tries, so
/// the denials above come from the sandbox. The environment is the
/// helper's either way.
#[test]
fn every_helper_probe_reaches_its_target_without_a_sandbox() {
    let world = HelperWorld::new();
    let seen = run(&world, Sandbox::Off).expect("python3 is installed");
    let failed: Vec<String> = world
        .probes()
        .iter()
        .filter(|(name, ..)| seen.probes.get(name).map(String::as_str) != Some("ok"))
        .map(|(name, ..)| format!("{name}: {:?}", seen.probes.get(name)))
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
    check_env(&world, &seen);
}
