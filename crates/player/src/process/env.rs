// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The environment mpv gets: cleared, then an allowlist.
//!
//! On Windows the list is its own and short ([`ALLOWED`] there): what a
//! program needs to start and find its fonts (`SystemRoot`, `windir`,
//! the profile folders), matched without regard to case as Windows
//! does. `TEMP` and `TMP` are set by the launcher, into the run folder.
//! Never `PATH` (it is also the DLL search path), `PATHEXT`, `ComSpec`,
//! `MPV_HOME`, proxies, or `_started_from_console` (which makes mpv
//! attach to a console and reopen its standard handles, its IPC
//! included).
//!
//! On Unix, what passes is what mpv needs to open a window, play sound, find
//! fonts and pick a GPU driver: names that select a server, a socket, a
//! locale or a driver. What never passes, whatever the list below says:
//!
//! - `MPV_HOME`: another configuration folder;
//! - `LD_*`: libraries loaded into mpv;
//! - proxy variables (`http_proxy`, `ALL_PROXY` ...): the stream is on
//!   loopback, and nothing else should be fetched;
//! - `PATH`: mpv runs no helper programs with `--ytdl=no` and no
//!   scripts, so it needs none;
//! - search paths and layer lists that load code from any folder
//!   (`LIBVA_DRIVERS_PATH`, `LIBGL_DRIVERS_PATH`, `VK_LAYER_PATH`,
//!   `VK_INSTANCE_LAYERS`, `GST_PLUGIN_PATH`): no driver setup mpv needs
//!   relies on them;
//! - everything else Nimbus's own process holds (keys, tokens, session
//!   bus addresses).
//!
//! The list is not a defence against the environment itself: it is the
//! user's, and whoever can set it already runs code as the user (in
//! Nimbus too). It keeps Nimbus's secrets out of a process that parses
//! hostile media, and keeps mpv from being steered by settings meant
//! for something else. So a few variables that do name driver files
//! pass on purpose: `__EGL_VENDOR_LIBRARY_FILENAMES`, `VK_DRIVER_FILES`
//! and `VK_ICD_FILENAMES` list JSON manifests that name the `.so` to
//! load, and are how a hybrid-GPU or NVIDIA setup picks its driver; the
//! same values already reach Nimbus's own GPU stack. The `MESA_` prefix
//! likewise passes Mesa's debug and cache knobs.
//!
//! The GPU list follows the drivers hwdec is checked on (Mesa, NVIDIA
//! with PRIME offload, VA-API and VDPAU); a variable a driver needs and
//! this list lacks shows up as software decoding, never as a leak.

use std::ffi::{OsStr, OsString};

/// Variables passed by exact name.
#[cfg(unix)]
pub(crate) const ALLOWED: &[&str] = &[
    // The window: Wayland, and X11 for sessions without it.
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    // Base folders: fonts and font caches (fontconfig), and the user's
    // own mpv configuration when that is on.
    "XDG_RUNTIME_DIR",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_DATA_DIRS",
    "XDG_CACHE_HOME",
    // Locale.
    "LANG",
    // The audio server's sockets.
    "PULSE_SERVER",
    "PULSE_RUNTIME_PATH",
    "PULSE_COOKIE",
    "PIPEWIRE_REMOTE",
    "PIPEWIRE_RUNTIME_DIR",
    // GPU driver selection: GLVND vendors, PRIME offload, and the
    // VA-API, VDPAU and Vulkan driver choice.
    "__GLX_VENDOR_LIBRARY_NAME",
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
    "__VK_LAYER_NV_optimus",
    "__NV_DISABLE_EXPLICIT_SYNC",
    "DRI_PRIME",
    "LIBVA_DRIVER_NAME",
    "NVD_BACKEND",
    "VDPAU_DRIVER",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
];

/// Variables passed by name on Windows, compared without regard to case.
#[cfg(windows)]
pub(crate) const ALLOWED: &[&str] = &[
    // Where Windows is: system DLLs, fonts, Winsock's configuration.
    "SystemRoot",
    "windir",
    "SystemDrive",
    // The profile's folders: mpv's own configuration folder (only read
    // when the user's configuration is on) and font caches.
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    // How many decoding threads to start.
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
];

/// Variables passed by prefix: locale categories and Mesa's settings.
#[cfg(unix)]
pub(crate) const ALLOWED_PREFIXES: &[&str] = &["LC_", "MESA_"];
/// None on Windows.
#[cfg(windows)]
pub(crate) const ALLOWED_PREFIXES: &[&str] = &[];

/// The variables of `vars` that pass, in their order. A name that is
/// not UTF-8 never matches.
pub(crate) fn allowed(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    vars.into_iter().filter(|(name, _)| passes(name)).collect()
}

fn passes(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    #[cfg(windows)]
    let listed = ALLOWED.iter().any(|a| a.eq_ignore_ascii_case(name));
    #[cfg(unix)]
    let listed = ALLOWED.contains(&name);
    listed
        || ALLOWED_PREFIXES.iter().any(|prefix| {
            name.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            })
        })
}

/// Of [`ALLOWED`], what the helper also gets: locale and GPU driver
/// selection. Not the display, the base folders or the sound server's
/// variables: the helper's are set to its own folders (`helper.rs`).
#[cfg(unix)]
const HELPER_ALLOWED: &[&str] = &[
    "LANG",
    "__GLX_VENDOR_LIBRARY_NAME",
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
    "__VK_LAYER_NV_optimus",
    "__NV_DISABLE_EXPLICIT_SYNC",
    "DRI_PRIME",
    "LIBVA_DRIVER_NAME",
    "NVD_BACKEND",
    "VDPAU_DRIVER",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    // The helper's A/V sync readout (`helper.rs`, S5e): a debug switch
    // of Nimbus's own, which only makes the helper print its measurements.
    DEBUG_AVSYNC,
];

/// Turns on the helper's A/V sync readout when it is `1`.
#[cfg(unix)]
pub(crate) const DEBUG_AVSYNC: &str = "NIMBUS_DEBUG_AVSYNC";

/// Prefixes no variable the helper gets may have, whatever the lists
/// say: the session bus, the compositor.
#[cfg(unix)]
pub(crate) const NEVER_FOR_HELPER: &[&str] = &["DBUS_", "WAYLAND_"];

/// The variables of `vars` the helper gets, in their order: those of
/// [`HELPER_ALLOWED`], and the `LC_` and `MESA_` ones that [`allowed`]
/// passes. Never one that starts with [`NEVER_FOR_HELPER`].
#[cfg(unix)]
pub(crate) fn helper_allowed(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    vars.into_iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|n| {
                HELPER_ALLOWED.contains(&n)
                    || (passes(name) && ALLOWED_PREFIXES.iter().any(|p| n.starts_with(p)))
            })
        })
        .filter(|(name, _)| !for_helper_never(name))
        .collect()
}

/// A name starting with one of [`NEVER_FOR_HELPER`]; one that is not
/// UTF-8 too.
#[cfg(unix)]
pub(crate) fn for_helper_never(name: &OsStr) -> bool {
    name.to_str()
        .is_none_or(|n| NEVER_FOR_HELPER.iter().any(|p| n.starts_with(p)))
}
