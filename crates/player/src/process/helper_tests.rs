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
