// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper's environment, without starting anything.

use std::ffi::OsString;
use std::path::Path;

use super::env::for_helper_never;
use super::{Dirs, environment};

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
    let dirs = Dirs::in_run_dir(Path::new("/run/user/1000/teno/player/r"));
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
        ("HOME", "/run/user/1000/teno/player/r"),
        ("XDG_RUNTIME_DIR", "/run/user/1000/teno/player/r/runtime"),
        ("XDG_CACHE_HOME", "/run/user/1000/teno/player/r/cache"),
        (
            "__GL_SHADER_DISK_CACHE_PATH",
            "/run/user/1000/teno/player/r/cache",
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
        .prefix("teno-helper-")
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
