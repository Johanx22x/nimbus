// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What mpv may reach, worked out from the launch and the media: a list
//! of paths, each with what may be done there, and the TCP ports it may
//! connect to. Pure: nothing here touches the file system, so the list
//! is the same for both mechanisms (Landlock rules, or bubblewrap's
//! mounts) and testable everywhere.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// What may be done at one path, and beneath it if it is a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Grant {
    /// Read files and list folders.
    Read,
    /// As [`Grant::Read`], and run programs: the system's own folders.
    /// A program started from mpv stays in the same sandbox, and
    /// `no_new_privs` keeps set-user-ID programs from gaining anything.
    Exec,
    /// Open a device for reading and writing and use its `ioctl`s: the
    /// GPU, and the null and random devices.
    Device,
    /// Create files and write them, nothing else: the screenshot folder.
    Shots,
    /// Everything but running programs: the run folder.
    Private,
    /// Connect to the UNIX socket there: the display and the sound
    /// server.
    Socket,
    /// A kernel file system (`/proc`, `/sys`): read only. Bubblewrap
    /// mounts a new one in place of the host's for `/proc`.
    Kernel,
}

/// One path and its grant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rule {
    pub(crate) path: PathBuf,
    pub(crate) grant: Grant,
}

/// Everything mpv may reach.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rules {
    /// In the order mounts need: a folder before what is inside it.
    pub(crate) paths: Vec<Rule>,
    /// TCP ports on any address it may connect to (the stream server
    /// is on loopback; Landlock cannot tell addresses apart).
    pub(crate) ports: BTreeSet<u16>,
}

/// The system's folders of programs, libraries and their data. Merged
/// `/usr` distributions have links at the top level, which resolve to
/// `/usr`.
pub(crate) const SYSTEM: &[&str] = &["/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64"];

/// Font caches the system keeps outside `/usr` and `/etc` (Debian and
/// its derivatives).
const SYSTEM_READ: &[&str] = &["/var/cache/fontconfig"];

/// Devices any process may open.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// Folders under which nothing is granted for writing, nor folders
/// granted for reading as a whole (only single files): the system and
/// the kernel's own file systems, and the system's state. `/run` holds
/// the system bus and every user's runtime folder; removable disks
/// mounted under `/run/media` are the exception.
const NEVER_A_FOLDER: &[&str] = &[
    "/usr",
    "/etc",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/boot",
    "/var/lib",
    "/var/log",
    "/var/cache",
    "/var/spool",
    "/var/run",
];

/// Where removable disks are mounted, under [`NEVER_A_FOLDER`]'s `/run`.
const REMOVABLE: &str = "/run/media";

/// The folders of the user's session, from mpv's environment: what no
/// media folder or screenshot folder may contain or lie in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) home: Option<PathBuf>,
    pub(crate) runtime: Option<PathBuf>,
    pub(crate) config: Option<PathBuf>,
    pub(crate) data: Option<PathBuf>,
    pub(crate) cache: Option<PathBuf>,
    vars: Vec<(OsString, OsString)>,
}

impl Session {
    /// From the environment mpv gets (already filtered). Only absolute
    /// values count; the XDG folders fall back to the base directory
    /// spec's defaults under `HOME`.
    pub(crate) fn from_env(vars: &[(OsString, OsString)]) -> Self {
        let get = |name: &str| -> Option<PathBuf> {
            vars.iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, v)| PathBuf::from(v))
                .filter(|p| p.is_absolute())
        };
        let home = get("HOME");
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        Self {
            runtime: get("XDG_RUNTIME_DIR"),
            config: get("XDG_CONFIG_HOME").or_else(|| under_home(".config")),
            data: get("XDG_DATA_HOME").or_else(|| under_home(".local/share")),
            cache: get("XDG_CACHE_HOME").or_else(|| under_home(".cache")),
            home,
            vars: vars.to_vec(),
        }
    }

    fn var(&self, name: &str) -> Option<&OsStr> {
        self.vars
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_os_str())
    }

    /// Whether `folder` may be granted as a whole: absolute and
    /// normal (no `.` or `..`), no hidden part inside the home folder
    /// (`~/.ssh`, `~/.local/share/...`), not the home folder or one
    /// above it, not
    /// in or above the runtime, configuration, data or cache folders
    /// (Teno's database and settings are there), and not in the system's
    /// or the kernel's folders.
    pub(crate) fn folder_is_safe(&self, folder: &Path) -> bool {
        if !folder.is_absolute()
            || folder
                .components()
                .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
        {
            return false;
        }
        // Hidden folders in the home folder hold other programs' keys,
        // cookies and settings (`~/.ssh`, `~/.mozilla`).
        if let Some(inside) = self
            .home
            .as_deref()
            .and_then(|h| folder.strip_prefix(h).ok())
            && inside
                .components()
                .any(|c| c.as_os_str().as_encoded_bytes().first() == Some(&b'.'))
        {
            return false;
        }
        let removable = folder.starts_with(REMOVABLE) && folder != Path::new(REMOVABLE);
        if !removable && NEVER_A_FOLDER.iter().any(|top| folder.starts_with(top)) {
            return false;
        }
        if self.home.as_deref().is_some_and(|h| h.starts_with(folder)) {
            return false;
        }
        let overlaps = |dir: &Option<PathBuf>| {
            dir.as_deref()
                .is_some_and(|d| d.starts_with(folder) || folder.starts_with(d))
        };
        !(overlaps(&self.runtime)
            || overlaps(&self.config)
            || overlaps(&self.data)
            || overlaps(&self.cache))
    }

    /// The Wayland socket: `WAYLAND_DISPLAY`, absolute or in the runtime
    /// folder.
    fn wayland_socket(&self) -> Option<PathBuf> {
        let display = Path::new(self.var("WAYLAND_DISPLAY")?);
        if display.is_absolute() {
            return Some(display.to_path_buf());
        }
        single_name(display).then(|| self.runtime.as_ref().map(|r| r.join(display)))?
    }

    /// The X11 socket of `DISPLAY` (`:N` or `:N.S`), for sessions
    /// without Wayland. Its abstract twin is closed by Landlock's scope.
    fn x11_socket(&self) -> Option<PathBuf> {
        let display = self.var("DISPLAY")?.to_str()?;
        let number = display.strip_prefix(':')?;
        let number = number.split('.').next()?;
        (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
            .then(|| PathBuf::from(format!("/tmp/.X11-unix/X{number}")))
    }

    /// The `PipeWire` socket: `PIPEWIRE_REMOTE` (a name, or a path) in
    /// `PIPEWIRE_RUNTIME_DIR` or the runtime folder; `pipewire-0` by
    /// default.
    fn pipewire_socket(&self) -> Option<PathBuf> {
        let remote = Path::new(
            self.var("PIPEWIRE_REMOTE")
                .unwrap_or(OsStr::new("pipewire-0")),
        );
        if remote.is_absolute() {
            return Some(remote.to_path_buf());
        }
        if !single_name(remote) {
            return None;
        }
        let dir = self
            .var("PIPEWIRE_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| self.runtime.clone())?;
        Some(dir.join(remote))
    }

    /// The `PulseAudio` socket (`pipewire-pulse` serves it too):
    /// `PULSE_SERVER` when it names a local socket, else `native` in
    /// `PULSE_RUNTIME_PATH` or the runtime folder's `pulse`.
    fn pulse_socket(&self) -> Option<PathBuf> {
        if let Some(server) = self.var("PULSE_SERVER").and_then(OsStr::to_str) {
            let path = Path::new(server.strip_prefix("unix:").unwrap_or(server));
            return path.is_absolute().then(|| path.to_path_buf());
        }
        let dir = self
            .var("PULSE_RUNTIME_PATH")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| self.runtime.as_ref().map(|r| r.join("pulse")))?;
        Some(dir.join("native"))
    }

    /// Files read from the user's own folders: fonts, the font
    /// configuration and caches, the sound server's cookie, the X11
    /// cookie.
    fn user_reads(&self, own_config: bool) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(data) = &self.data {
            paths.push(data.join("fonts"));
        }
        if let Some(home) = &self.home {
            paths.push(home.join(".fonts"));
        }
        if let Some(config) = &self.config {
            paths.push(config.join("fontconfig"));
        }
        if let Some(cache) = &self.cache {
            paths.push(cache.join("fontconfig"));
        }
        let cookie = self
            .var("PULSE_COOKIE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| self.config.as_ref().map(|c| c.join("pulse/cookie")));
        paths.extend(cookie);
        if self.var("DISPLAY").is_some() {
            let xauthority = self
                .var("XAUTHORITY")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| self.home.as_ref().map(|h| h.join(".Xauthority")));
            paths.extend(xauthority);
        }
        if own_config {
            // `mpv.conf` and `input.conf` (ADR 0022, Q5).
            if let Some(config) = &self.config {
                paths.push(config.join("mpv"));
            }
            if let Some(home) = &self.home {
                paths.push(home.join(".mpv"));
            }
        }
        paths
    }
}

/// One plain name: no folder part.
fn single_name(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

/// What the launch decides.
pub(crate) struct Launch<'a> {
    pub(crate) program: &'a Path,
    pub(crate) run_dir: &'a Path,
    /// Only when [`Session::folder_is_safe`] holds for it.
    pub(crate) screenshot_dir: Option<&'a Path>,
    pub(crate) own_config: bool,
    pub(crate) session: &'a Session,
    /// The media's files and folders, read only.
    pub(crate) reads: &'a BTreeSet<PathBuf>,
    pub(crate) ports: &'a BTreeSet<u16>,
    /// The `/dev/nvidia*` devices and the like found on this machine.
    pub(crate) gpu_devices: &'a [PathBuf],
}

/// The rules for `launch`.
pub(crate) fn rules(launch: &Launch<'_>) -> Rules {
    let mut paths: Vec<Rule> = Vec::new();
    let mut add = |path: PathBuf, grant| paths.push(Rule { path, grant });
    for dir in SYSTEM {
        add(PathBuf::from(dir), Grant::Exec);
    }
    // A binary outside them (an mpv the user built).
    add(launch.program.to_path_buf(), Grant::Exec);
    for path in SYSTEM_READ {
        add(PathBuf::from(path), Grant::Read);
    }
    add(PathBuf::from("/proc"), Grant::Kernel);
    add(PathBuf::from("/sys"), Grant::Kernel);
    for dev in DEVICES {
        add(PathBuf::from(dev), Grant::Device);
    }
    add(PathBuf::from("/dev/dri"), Grant::Device);
    for dev in launch.gpu_devices {
        add(dev.clone(), Grant::Device);
    }
    let session = launch.session;
    for path in session.user_reads(launch.own_config) {
        add(path, Grant::Read);
    }
    for socket in [
        session.wayland_socket(),
        session.x11_socket(),
        session.pipewire_socket(),
        session.pulse_socket(),
    ]
    .into_iter()
    .flatten()
    {
        add(socket, Grant::Socket);
    }
    for path in launch.reads {
        add(path.clone(), Grant::Read);
    }
    add(launch.run_dir.to_path_buf(), Grant::Private);
    if let Some(dir) = launch.screenshot_dir {
        add(dir.to_path_buf(), Grant::Shots);
    }
    // Mount order: fewer parts first, so a folder is in place before
    // anything bound inside it.
    paths.sort_by(|a, b| {
        let depth = |r: &Rule| r.path.components().count();
        depth(a).cmp(&depth(b)).then_with(|| a.cmp(b))
    });
    paths.dedup();
    Rules {
        paths,
        ports: launch.ports.clone(),
    }
}

/// The `/dev` entries a GPU driver opens besides `/dev/dri`: NVIDIA's
/// control, card, modeset and unified memory devices and its
/// capability folder.
pub(crate) fn is_gpu_device(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"nvidia")
}
