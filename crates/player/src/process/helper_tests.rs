// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper's environment, without starting anything.

use std::ffi::OsString;
use std::path::Path;

use super::env::for_helper_never;
use super::{Dirs, STDERR_LINE, STDERR_LINES, debug_avsync, environment, forward_stderr};

fn vars(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    list.iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect()
}

#[test]
fn the_helper_gets_its_own_folders_and_nothing_of_the_session() {
    let given = vars(&[
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("WAYLAND_SOCKET", "3"),
        ("DISPLAY", ":1"),
        ("XAUTHORITY", "/home/someone/.Xauthority"),
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("XDG_CONFIG_HOME", "/home/someone/.config"),
        ("XDG_DATA_HOME", "/home/someone/.local/share"),
        ("XDG_CACHE_HOME", "/home/someone/.cache"),
        ("XDG_DATA_DIRS", "/usr/share"),
        ("PULSE_SERVER", "unix:/run/user/1000/pulse/native"),
        ("PULSE_COOKIE", "/home/someone/.config/pulse/cookie"),
        ("PIPEWIRE_REMOTE", "pipewire-0"),
        ("PIPEWIRE_RUNTIME_DIR", "/run/user/1000"),
        ("EXAMPLE_TOKEN", "example-secret"),
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C.UTF-8"),
        ("MESA_SHADER_CACHE_DIR", "/srv/cache"),
        (
            "__EGL_VENDOR_LIBRARY_FILENAMES",
            "/usr/share/glvnd/egl_vendor.d/10_nvidia.json",
        ),
        ("__NV_PRIME_RENDER_OFFLOAD", "1"),
        (
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/nvidia_icd.json",
        ),
    ]);
    let dirs = Dirs::in_run_dir(Path::new("/run/user/1000/nimbus/player/r"));
    let got = environment(&given, &dirs, Some(Path::new("/run/user/1000/pipewire-0")));
    let want = vars(&[
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C.UTF-8"),
        ("MESA_SHADER_CACHE_DIR", "/srv/cache"),
        (
            "__EGL_VENDOR_LIBRARY_FILENAMES",
            "/usr/share/glvnd/egl_vendor.d/10_nvidia.json",
        ),
        ("__NV_PRIME_RENDER_OFFLOAD", "1"),
        (
            "VK_ICD_FILENAMES",
            "/usr/share/vulkan/icd.d/nvidia_icd.json",
        ),
        ("HOME", "/run/user/1000/nimbus/player/r"),
        ("XDG_RUNTIME_DIR", "/run/user/1000/nimbus/player/r/runtime"),
        ("XDG_CACHE_HOME", "/run/user/1000/nimbus/player/r/cache"),
        (
            "__GL_SHADER_DISK_CACHE_PATH",
            "/run/user/1000/nimbus/player/r/cache",
        ),
        ("PIPEWIRE_REMOTE", "/run/user/1000/pipewire-0"),
    ]);
    assert_eq!(got, want);
    // Without sound, no PipeWire variable at all.
    let got = environment(&given, &dirs, None);
    assert!(
        !got.iter()
            .any(|(k, _)| k.to_string_lossy().starts_with("PIPEWIRE"))
    );
}

#[test]
fn the_avsync_readout_switch_reaches_the_helper_and_turns_on_its_stderr() {
    let dirs = Dirs::in_run_dir(Path::new("/run/user/1000/nimbus/player/r"));
    let given = vars(&[("NIMBUS_DEBUG_AVSYNC", "1"), ("NIMBUS_OTHER", "1")]);
    let got = environment(&given, &dirs, None);
    assert!(
        got.iter()
            .any(|(k, v)| k == "NIMBUS_DEBUG_AVSYNC" && v == "1")
    );
    assert!(!got.iter().any(|(k, _)| k == "NIMBUS_OTHER"));
    // Only `1` turns the stderr pipe on.
    assert!(debug_avsync(&given));
    for off in [
        &[][..],
        &[("NIMBUS_DEBUG_AVSYNC", "0")],
        &[("NIMBUS_DEBUG_AVSYNC", "yes")],
    ] {
        assert!(!debug_avsync(&vars(off)), "{off:?}");
    }
}

fn forwarded(input: &[u8]) -> Vec<String> {
    let mut lines = Vec::new();
    forward_stderr(input, |l| lines.push(l.to_owned()));
    lines
}

#[test]
fn the_helpers_stderr_is_logged_line_by_line_and_made_safe() {
    assert_eq!(forwarded(b"one\ntwo\n\nlast"), ["one", "two", "", "last"]);
    // Control characters (a terminal's escapes) and invalid UTF-8.
    assert_eq!(
        forwarded(b"a\x1b[2Jb\tc\r\n\xff\n"),
        ["a?[2Jb\tc?", "\u{fffd}"]
    );
    // A long line is cut, and its rest is not taken for another line.
    let mut long = vec![b'x'; STDERR_LINE * 20];
    long.extend_from_slice(b"\nnext\n");
    let got = forwarded(&long);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].len(), STDERR_LINE);
    assert_eq!(got[1], "next");
    // At most so many lines; the rest is read and dropped.
    let many = "l\n".repeat(STDERR_LINES + 5);
    assert_eq!(forwarded(many.as_bytes()).len(), STDERR_LINES);
}

#[test]
fn the_session_bus_and_the_compositor_never_pass() {
    for name in [
        "DBUS_SESSION_BUS_ADDRESS",
        "DBUS_SYSTEM_BUS_ADDRESS",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
    ] {
        assert!(for_helper_never(name.as_ref()), "{name}");
    }
    for name in ["LANG", "MESA_DEBUG", "DISPLAY_X", "XDBUS_"] {
        assert!(!for_helper_never(name.as_ref()), "{name}");
    }
    // A name that is not UTF-8 never passes.
    let bad = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"LANG\xff");
    assert!(for_helper_never(bad));
}

/// Options for a helper on a fake GPU, with no sandbox: these tests are
/// about the process, not the sandbox.
fn options(tree: &crate::process::sandbox::fake::Tree, runtime: &Path) -> super::HelperOptions {
    let gpu = super::super::Gpu::look_up(&tree.dev.join("dri/renderD128"), tree.roots()).unwrap();
    super::HelperOptions::new(runtime, super::HelperGrants::new(gpu))
        .sandbox(super::Sandbox::Off)
        .environment(vars(&[("EXAMPLE_TOKEN", "example-secret")]))
}

/// A private runtime folder and a shell script as the helper.
fn script(body: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .prefix("nimbus-helper-")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let runtime = root.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let bin = root.join("helper");
    std::fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    (dir, runtime, bin)
}

#[test]
fn the_options_and_the_process_show_no_secret() {
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script("exec sleep 30");
    let options = options(&tree, &runtime);
    let shown = format!("{options:?}");
    assert!(shown.starts_with("HelperOptions"), "{shown}");
    assert!(shown.contains("Nvidia"), "{shown}");
    assert!(!shown.contains("example-secret"), "{shown}");
    let process = super::HelperProcess::spawn(&bin, &options).unwrap();
    let shown = format!("{process:?}");
    assert!(
        shown.contains(&format!("pid: {}", process.pid())),
        "{shown}"
    );
    // The pid is the helper's own (it `exec`s `sleep`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !std::fs::read(format!("/proc/{}/cmdline", process.pid()))
        .is_ok_and(|c| String::from_utf8_lossy(&c).contains("sleep"))
    {
        assert!(std::time::Instant::now() < deadline, "not the helper's pid");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(process.exit().is_none());
    let exit = process.shutdown();
    assert!(exit.killed);
}

#[test]
fn a_helper_that_ends_is_seen_to() {
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script("exit 3");
    let process = super::HelperProcess::spawn(&bin, &options(&tree, &runtime)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let exit = loop {
        if let Some(exit) = process.exit() {
            break exit;
        }
        assert!(std::time::Instant::now() < deadline, "no exit seen");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(exit.status.code(), Some(3));
    assert!(!exit.killed);
}

#[test]
fn dropping_the_helper_stops_it_and_removes_its_folder() {
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script("exec sleep 30");
    let process = super::HelperProcess::spawn(&bin, &options(&tree, &runtime)).unwrap();
    let pid = process.pid();
    let run_dir = process.run_dir().unwrap().to_path_buf();
    assert!(run_dir.join("runtime").is_dir() && run_dir.join("cache").is_dir());
    drop(process);
    assert!(!run_dir.exists());
    // Killed and reaped: no such process any more.
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
}

#[test]
fn a_binary_that_fails_the_checks_is_not_started() {
    use std::os::unix::fs::PermissionsExt;
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script("exit 0");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
    let err = super::HelperProcess::spawn(&bin, &options(&tree, &runtime)).unwrap_err();
    assert!(matches!(err, super::SpawnError::Binary(_)), "{err:?}");
    let err =
        super::HelperProcess::spawn(Path::new("/nonexistent/helper"), &options(&tree, &runtime))
            .unwrap_err();
    assert!(matches!(err, super::SpawnError::Binary(_)), "{err:?}");
}

#[test]
fn a_helper_that_never_says_hello_is_not_used() {
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script("exit 0");
    let launch = super::super::HelperLaunch::new(&bin, options(&tree, &runtime));
    let err = super::super::HelperMpv::spawn(&launch, &super::Access::new()).unwrap_err();
    assert!(
        matches!(
            err,
            super::SpawnError::Frames(crate::frames::SessionEnd::Closed)
        ),
        "{err:?}"
    );
    // Nothing is left of it.
    let player = runtime.join(domain::product::BINARY).join("player");
    assert_eq!(std::fs::read_dir(player).unwrap().count(), 0);
}

/// A helper that starts but never says hello is given up once its start
/// limit has passed, and not before: the limit bounds a hang, and a
/// loaded desktop gets all of it.
#[test]
fn a_helper_that_never_says_hello_is_given_up_after_its_start_limit() {
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script("exec sleep 60");
    let limit = std::time::Duration::from_millis(800);
    let launch =
        super::super::HelperLaunch::new(&bin, options(&tree, &runtime)).start_timeout(limit);
    let started = std::time::Instant::now();
    let err = super::super::HelperMpv::spawn(&launch, &super::Access::new()).unwrap_err();
    let took = started.elapsed();
    assert!(
        matches!(
            err,
            super::SpawnError::Frames(crate::frames::SessionEnd::NoAnswer)
        ),
        "{err:?}"
    );
    assert!(took >= limit, "gave up after {took:?}, before its limit");
    assert!(
        took < limit + std::time::Duration::from_secs(4),
        "gave up after {took:?}: not its own limit"
    );
    // Not a failure for good: the next load tries again.
    assert!(!err.repeats());
}

/// A fork of the helper that keeps the frame socket (its stdout) must
/// die with it, or Nimbus's frame session would wait on it for ever (ADR
/// 0034). `body` forks a `sleep` and then waits or exits.
fn a_fork_dies_with_the_helper(body: &str, shut_down: bool) {
    use rustix::event::{PollFd, PollFlags, poll};
    let tree = crate::process::sandbox::fake::Tree::new();
    let (_dir, runtime, bin) = script(body);
    let mut process = super::HelperProcess::spawn(&bin, &options(&tree, &runtime)).unwrap();
    let frames = process.take_frames().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    if shut_down {
        let _ = process.shutdown();
    } else {
        // It exits by itself; noticing that ends its group.
        while process.exit().is_none() {
            assert!(std::time::Instant::now() < deadline, "no exit seen");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    // Nobody holds the other end any more.
    let mut fds = [PollFd::new(&frames, PollFlags::IN)];
    let wait = rustix::event::Timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    assert_eq!(poll(&mut fds, Some(&wait)).unwrap(), 1, "the fork lives on");
    assert!(fds[0].revents().contains(PollFlags::HUP));
}

#[test]
fn a_fork_of_the_helper_is_killed_with_it() {
    a_fork_dies_with_the_helper("sleep 300 &\nexec sleep 300", true);
}

#[test]
fn a_fork_of_a_helper_that_exits_is_killed_when_the_exit_is_seen() {
    a_fork_dies_with_the_helper("sleep 300 &\nexit 0", false);
}

/// A sink the fall back never uses.
struct Unused;

impl crate::frames::FrameSink for Unused {
    fn feedback(&self) -> frame::Feedback {
        frame::Feedback::default()
    }
    fn size(&self) -> frame::Size {
        frame::Size {
            width: 1,
            height: 1,
        }
    }
    fn frame(
        &mut self,
        _: frame::ValidatedFrame<std::os::fd::OwnedFd>,
        _: crate::frames::FrameRelease,
    ) {
        unreachable!("no helper ran");
    }
}

/// The installed mpv, or `None` when there is none: an mpv that is on
/// `PATH` but refused fails the test rather than skipping it.
fn installed_mpv() -> Option<crate::process::MpvBinary> {
    match crate::process::MpvBinary::find(None) {
        Ok(binary) => Some(binary),
        Err(e) => {
            let on_path = std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|dir| dir.join("mpv").is_file())
            });
            assert!(!on_path, "mpv is on PATH but was refused: {e}");
            eprintln!("mpv is not installed ({e}); skipped");
            None
        }
    }
}

/// A `HelperPlayer` on the helper script `body`, which counts its
/// starts in a file, and a file to open that is not a video.
struct Rig {
    _dir: tempfile::TempDir,
    _script: tempfile::TempDir,
    _tree: crate::process::sandbox::fake::Tree,
    player: crate::HelperPlayer,
    events: async_channel::Receiver<crate::PlayerEvent>,
    media: std::path::PathBuf,
    starts: std::path::PathBuf,
}

impl Rig {
    fn new(body: &str, fallback: Option<crate::process::MpvBinary>) -> Self {
        let tree = crate::process::sandbox::fake::Tree::new();
        let dir = tempfile::Builder::new()
            .prefix("nimbus-helper-")
            .tempdir()
            .unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let starts = root.join("starts");
        let (script_dir, runtime, bin) =
            script(&format!("echo x >> '{}'\n{body}", starts.display()));
        let media = root.join("a.mkv");
        std::fs::write(&media, b"not a video").unwrap();
        // Short, so a helper that never says hello fails quickly here.
        let launch = super::super::HelperLaunch::new(&bin, options(&tree, &runtime))
            .start_timeout(std::time::Duration::from_secs(2));
        let window = fallback.map(|binary| {
            let shots = runtime.join("shots");
            let options = crate::process::LaunchOptions::new(&runtime, &shots)
                .output(crate::process::Output::Headless)
                .sandbox(crate::process::sandbox::for_tests());
            (binary, options)
        });
        let player = crate::HelperPlayer::new(launch, || Box::new(Unused), window).unwrap();
        let events = crate::Player::events(&player);
        Self {
            _dir: dir,
            _script: script_dir,
            _tree: tree,
            player,
            events,
            media,
            starts,
        }
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(&self.starts).map_or(0, |s| s.lines().count())
    }

    /// Opens the file and returns the events until its load ended.
    fn open(&self) -> Vec<crate::PlayerEvent> {
        use crate::Player;
        let media = crate::Media::new(
            crate::Location::file(&self.media).unwrap(),
            domain::media::Container::Matroska,
            "Example",
        )
        .unwrap();
        let load = self.player.open(media).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut seen = Vec::new();
        while std::time::Instant::now() < deadline {
            match self.events.try_recv() {
                Ok(event) => {
                    let ended =
                        matches!(event, crate::PlayerEvent::Ended { load: l, .. } if l == load);
                    seen.push(event);
                    if ended {
                        return seen;
                    }
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        panic!("the load never ended: {seen:?}");
    }

    fn quit(&self) {
        use crate::Player;
        self.player.quit().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Ok(crate::PlayerEvent::Exited { .. }) = self.events.try_recv() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no exit");
    }
}

fn ended_with(events: &[crate::PlayerEvent], reason: crate::EndReason) -> bool {
    events
        .iter()
        .any(|e| matches!(e, crate::PlayerEvent::Ended { reason: r, .. } if *r == reason))
}

#[test]
fn the_window_player_stands_in_when_the_helper_cannot_start() {
    let Some(mpv) = installed_mpv() else {
        return;
    };
    let rig = Rig::new("exit 0", Some(mpv));
    let events = rig.open();
    assert!(
        events.contains(&crate::PlayerEvent::Output(crate::VideoOutput::Window)),
        "{events:?}"
    );
    // mpv started and tried the file (it is not a video).
    assert!(ended_with(&events, crate::EndReason::Failed), "{events:?}");
    // The helper's failure repeats: after a quit, even past a backoff,
    // the next open goes straight to the window player.
    rig.quit();
    std::thread::sleep(crate::mpv::backoff_for_tests(1));
    let events = rig.open();
    assert!(
        events.contains(&crate::PlayerEvent::Output(crate::VideoOutput::Window)),
        "{events:?}"
    );
    assert_eq!(rig.starts(), 1, "the helper was tried again");
    rig.player.shutdown();
}

#[test]
fn without_a_fall_back_the_load_is_unavailable_and_the_helper_not_tried_again() {
    let rig = Rig::new("exit 0", None);
    let events = rig.open();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, crate::PlayerEvent::Output(_))),
        "{events:?}"
    );
    assert!(
        ended_with(&events, crate::EndReason::Unavailable),
        "{events:?}"
    );
    assert_eq!(rig.starts(), 1);
    // An exit before the hello is the helper's own failure: it repeats,
    // so it is not tried again even after a backoff.
    std::thread::sleep(crate::mpv::backoff_for_tests(1));
    let events = rig.open();
    assert!(
        ended_with(&events, crate::EndReason::Unavailable),
        "{events:?}"
    );
    assert_eq!(rig.starts(), 1, "the helper was tried again");
    rig.player.shutdown();
}

#[test]
fn a_helper_that_was_slow_to_start_is_tried_again_after_a_while() {
    // It never answers the hello: the start times out, which may pass.
    let rig = Rig::new("exec sleep 60", None);
    let events = rig.open();
    assert!(
        ended_with(&events, crate::EndReason::Unavailable),
        "{events:?}"
    );
    assert_eq!(rig.starts(), 1);
    // Within the backoff: not tried.
    let events = rig.open();
    assert!(ended_with(&events, crate::EndReason::Unavailable));
    assert_eq!(rig.starts(), 1, "tried again within the backoff");
    // After it: tried again.
    std::thread::sleep(crate::mpv::backoff_for_tests(1));
    let _ = rig.open();
    assert_eq!(rig.starts(), 2, "not tried again after the backoff");
    rig.player.shutdown();
}
