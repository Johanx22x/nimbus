// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What mpv may reach, worked out from the launch and the media: a list
//! of paths, each with what may be done there, and the TCP ports it may
//! connect to. Pure but for [`Session::current`]: the list is the same
//! for both mechanisms (Landlock rules, or bubblewrap's mounts) and
//! testable everywhere.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use super::{HelperGrants, Sound};

/// What may be done at one path, and beneath it if it is a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Grant {
    /// Read files and list folders.
    Read,
    /// List the folder, and nothing more: a fonts folder, whose files
    /// are granted one by one. Bubblewrap makes it empty.
    List,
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

impl Rule {
    /// Whether the rule is applied when mpv or the helper starts. A
    /// socket grant names a socket: if the environment points it at a
    /// folder (`PIPEWIRE_REMOTE=$XDG_RUNTIME_DIR`, say), granting it
    /// would reach every socket beneath it, the session bus included,
    /// so it is left out.
    pub(crate) fn applies(&self) -> bool {
        use std::os::unix::fs::FileTypeExt;
        self.grant != Grant::Socket
            || std::fs::metadata(&self.path).is_ok_and(|m| m.file_type().is_socket())
    }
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

impl Rules {
    /// The rules as they are applied at launch: socket grants that do
    /// not name a socket on this machine are left out ([`Rule::applies`]).
    /// Kept apart from [`rules`], which only reads the environment.
    #[must_use]
    pub(crate) fn applicable(mut self) -> Self {
        self.paths.retain(Rule::applies);
        self
    }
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

/// Folders under which no folder is safe ([`Session::folder_is_safe`]):
/// the system and the kernel's own file systems, and the system's
/// state. `/run` holds the system bus and every user's runtime folder;
/// removable disks mounted under `/run/media` are the exception.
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

/// Folders shared with other users and programs (`/tmp` holds the
/// sockets of `tmux` and `ssh-agent`), or that hold other folders:
/// never safe themselves, though a folder inside them may be.
const NEVER_THE_ROOT: &[&str] = &[
    "/", "/tmp", "/var", "/var/tmp", "/dev/shm", "/opt", "/mnt", "/media", "/srv", "/home",
];

/// The extensions of the files mpv may read beside the one it plays:
/// video, audio and subtitles. Matched without regard to case.
const MEDIA_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "webm", "avi", "mov", "ts", "m2ts", "ogv", "wmv", "flv", "mpg", "mpeg",
    "mka", "m4a", "aac", "ac3", "eac3", "dts", "flac", "mp3", "ogg", "opus", "wav", "ass", "ssa",
    "srt", "vtt", "sub", "idx", "sup",
];

/// The extensions of the files mpv may read in a fonts folder.
const FONT_EXTENSIONS: &[&str] = &["ttf", "otf", "ttc", "otc"];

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
    /// The canonical spellings of the five above, where they exist and
    /// differ (a home folder that is a link): the media's paths are
    /// canonical, so each check holds for both.
    real: Vec<PathBuf>,
    /// Which of the five each of `real` stands for.
    real_of: Vec<Folder>,
    vars: Vec<(OsString, OsString)>,
}

/// One of the session's folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folder {
    Home,
    Runtime,
    Config,
    Data,
    Cache,
}

impl Session {
    /// From the environment mpv gets (already filtered). Only absolute
    /// values count; the XDG folders fall back to the base directory
    /// spec's defaults under `HOME`.
    #[cfg(test)]
    pub(crate) fn from_env(vars: &[(OsString, OsString)]) -> Self {
        Self::from_env_or_home(vars, None)
    }

    /// The session mpv starts in: [`Session::from_env`], with the home
    /// folder from the user database when `HOME` is unset (as the
    /// `directories` crate does), and the canonical spelling of each
    /// folder that exists.
    pub(crate) fn current(vars: &[(OsString, OsString)]) -> Self {
        let mut session = Self::from_env_or_home(vars, std::env::home_dir());
        for (folder, path) in [
            (Folder::Home, &session.home),
            (Folder::Runtime, &session.runtime),
            (Folder::Config, &session.config),
            (Folder::Data, &session.data),
            (Folder::Cache, &session.cache),
        ] {
            let Some(path) = path else { continue };
            if let Ok(real) = std::fs::canonicalize(path)
                && &real != path
            {
                session.real.push(real);
                session.real_of.push(folder);
            }
        }
        session
    }

    fn from_env_or_home(vars: &[(OsString, OsString)], home: Option<PathBuf>) -> Self {
        let get = |name: &str| -> Option<PathBuf> {
            vars.iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, v)| PathBuf::from(v))
                .filter(|p| p.is_absolute())
        };
        let home = get("HOME").or(home.filter(|h| h.is_absolute()));
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        Self {
            runtime: get("XDG_RUNTIME_DIR"),
            config: get("XDG_CONFIG_HOME").or_else(|| under_home(".config")),
            data: get("XDG_DATA_HOME").or_else(|| under_home(".local/share")),
            cache: get("XDG_CACHE_HOME").or_else(|| under_home(".cache")),
            home,
            real: Vec::new(),
            real_of: Vec::new(),
            vars: vars.to_vec(),
        }
    }

    /// Every spelling of `folder`: as given, and canonical.
    fn spellings(&self, folder: Folder) -> impl Iterator<Item = &Path> {
        let given = match folder {
            Folder::Home => &self.home,
            Folder::Runtime => &self.runtime,
            Folder::Config => &self.config,
            Folder::Data => &self.data,
            Folder::Cache => &self.cache,
        };
        given.as_deref().into_iter().chain(
            self.real
                .iter()
                .zip(&self.real_of)
                .filter(move |(_, of)| **of == folder)
                .map(|(real, _)| real.as_path()),
        )
    }

    fn var(&self, name: &str) -> Option<&OsStr> {
        self.vars
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_os_str())
    }

    /// Whether `folder` is safe: its media files (or fonts) may be read
    /// beside the one asked for, and screenshots written to it. It is
    /// absolute and normal (no `.` or `..`), has no hidden part
    /// (`~/.ssh`, `~/.local/share/...`, `/tmp/.X11-unix`), is not a
    /// shared root (`/tmp`, `/home`) nor in the system's or the
    /// kernel's folders, is not the home folder or one above it, and is
    /// not in or above the runtime, configuration, data or cache folders
    /// (Nimbus's database and settings are there), in any spelling.
    pub(crate) fn folder_is_safe(&self, folder: &Path) -> bool {
        if !folder.is_absolute()
            || folder
                .components()
                .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
        {
            return false;
        }
        // Hidden folders hold other programs' keys, cookies, settings and
        // sockets (`~/.ssh`, `~/.mozilla`, `/tmp/.X11-unix`).
        if folder.components().any(|c| is_hidden(c.as_os_str())) {
            return false;
        }
        if NEVER_THE_ROOT.iter().any(|root| folder == Path::new(root)) {
            return false;
        }
        let removable = folder.starts_with(REMOVABLE) && folder != Path::new(REMOVABLE);
        if !removable && NEVER_A_FOLDER.iter().any(|top| folder.starts_with(top)) {
            return false;
        }
        if self.spellings(Folder::Home).any(|h| h.starts_with(folder)) {
            return false;
        }
        let overlaps = |dir: &Path| dir.starts_with(folder) || folder.starts_with(dir);
        ![Folder::Runtime, Folder::Config, Folder::Data, Folder::Cache]
            .into_iter()
            .any(|f| self.spellings(f).any(overlaps))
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

    /// Whether the session is an X11 one: `DISPLAY` set, and no Wayland
    /// socket. On Wayland, mpv gets nothing of the X server, which would
    /// let it read keys typed in X clients and type into them.
    fn x11(&self) -> bool {
        self.var("DISPLAY").is_some() && self.wayland_socket().is_none()
    }

    /// The X11 socket of `DISPLAY` (`:N` or `:N.S`), for sessions
    /// without Wayland. Its abstract twin is closed by Landlock's scope.
    fn x11_socket(&self) -> Option<PathBuf> {
        if !self.x11() {
            return None;
        }
        let display = self.var("DISPLAY")?.to_str()?;
        let number = display.strip_prefix(':')?;
        let number = number.split('.').next()?;
        (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
            .then(|| PathBuf::from(format!("/tmp/.X11-unix/X{number}")))
    }

    /// The `PipeWire` socket: `PIPEWIRE_REMOTE` (a name, or a path) in
    /// `PIPEWIRE_RUNTIME_DIR` or the runtime folder; `pipewire-0` by
    /// default.
    pub(crate) fn pipewire_socket(&self) -> Option<PathBuf> {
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
        if self.x11() {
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

/// A name that starts with a dot.
fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

/// Whether a file named `name` may be read beside the media mpv plays.
pub(crate) fn is_media_name(name: &OsStr) -> bool {
    has_extension(name, MEDIA_EXTENSIONS)
}

/// Whether a file named `name` may be read in a fonts folder.
pub(crate) fn is_font_name(name: &OsStr) -> bool {
    has_extension(name, FONT_EXTENSIONS)
}

fn has_extension(name: &OsStr, extensions: &[&str]) -> bool {
    !is_hidden(name)
        && Path::new(name)
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// What the media needs read: files, and folders to list (a fonts
/// folder, whose files are among `files`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reads {
    pub(crate) files: BTreeSet<PathBuf>,
    pub(crate) lists: BTreeSet<PathBuf>,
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
    pub(crate) session: &'a Session,
    /// The media's files, read only, and folders to list.
    pub(crate) reads: &'a Reads,
    pub(crate) ports: &'a BTreeSet<u16>,
    pub(crate) profile: Profile<'a>,
}

/// What the sandboxed process is, and what that adds to the rules
/// every profile has.
pub(crate) enum Profile<'a> {
    /// mpv in its own window (ADR 0031).
    Window {
        /// Only when [`Session::folder_is_safe`] holds for it.
        screenshot_dir: Option<&'a Path>,
        own_config: bool,
        /// The `/dev/nvidia*` devices and the like found on this
        /// machine.
        gpu_devices: &'a [PathBuf],
    },
    /// The M4 helper, which renders headless and never talks to the
    /// compositor (ADR 0031, "Helper profile").
    Helper(&'a HelperGrants),
}

/// The rules for `launch`: what every profile has, then the
/// profile's own.
pub(crate) fn rules(launch: &Launch<'_>) -> Rules {
    let mut paths: Vec<Rule> = Vec::new();
    let mut add = |path: PathBuf, grant| paths.push(Rule { path, grant });
    for dir in SYSTEM {
        add(PathBuf::from(dir), Grant::Exec);
    }
    // A binary outside them (an mpv the user built, the helper).
    add(launch.program.to_path_buf(), Grant::Exec);
    for path in SYSTEM_READ {
        add(PathBuf::from(path), Grant::Read);
    }
    add(PathBuf::from("/proc"), Grant::Kernel);
    for dev in DEVICES {
        add(PathBuf::from(dev), Grant::Device);
    }
    for path in &launch.reads.files {
        add(path.clone(), Grant::Read);
    }
    for path in &launch.reads.lists {
        add(path.clone(), Grant::List);
    }
    add(launch.run_dir.to_path_buf(), Grant::Private);
    paths.extend(match &launch.profile {
        Profile::Window {
            screenshot_dir,
            own_config,
            gpu_devices,
        } => window_rules(launch.session, *screenshot_dir, *own_config, gpu_devices),
        Profile::Helper(grants) => helper_rules(launch.session, grants),
    });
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

/// mpv in a window: all of `/sys` and `/dev/dri`, the GPU drivers'
/// devices, the user's fonts and sound cookie (and mpv's configuration
/// when asked), the display and sound sockets, the screenshot folder.
fn window_rules(
    session: &Session,
    screenshot_dir: Option<&Path>,
    own_config: bool,
    gpu_devices: &[PathBuf],
) -> Vec<Rule> {
    let mut paths: Vec<Rule> = Vec::new();
    let mut add = |path: PathBuf, grant| paths.push(Rule { path, grant });
    add(PathBuf::from("/sys"), Grant::Kernel);
    add(PathBuf::from("/dev/dri"), Grant::Device);
    for dev in gpu_devices {
        add(dev.clone(), Grant::Device);
    }
    for path in session.user_reads(own_config) {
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
    if let Some(dir) = screenshot_dir {
        add(dir.to_path_buf(), Grant::Shots);
    }
    paths
}

/// The helper (S5c): one GPU, and at most the sound server's socket.
///
/// - `/dev/dri` may be listed, not opened: NVIDIA's EGL cannot name
///   its device's node without the list under Landlock. Bubblewrap
///   makes it an empty folder with the GPU's node bound in.
/// - Of `/sys`, only `/sys/class/drm`, the GPU's PCI device and its
///   driver's modules: under bubblewrap they must exist, under Landlock
///   (which does not restrict `stat` or `readlink`) they are read.
/// - No display socket of any kind, no `PulseAudio`, nothing of the
///   user's own folders, no screenshot folder.
fn helper_rules(session: &Session, grants: &HelperGrants) -> Vec<Rule> {
    let mut paths: Vec<Rule> = Vec::new();
    let mut add = |path: &Path, grant| {
        paths.push(Rule {
            path: path.to_path_buf(),
            grant,
        });
    };
    add(Path::new("/sys/class/drm"), Grant::Kernel);
    for path in grants.gpu().sys_paths() {
        add(path, Grant::Kernel);
    }
    add(Path::new("/dev/dri"), Grant::List);
    for dev in grants.gpu().devices() {
        add(dev, Grant::Device);
    }
    if grants.sound_server() == Sound::PipeWire
        && let Some(socket) = session.pipewire_socket()
    {
        add(&socket, Grant::Socket);
    }
    paths
}

/// The `/dev` entries a GPU driver opens besides `/dev/dri`: NVIDIA's
/// control, card, modeset and unified memory devices and its
/// capability folder.
pub(crate) fn is_gpu_device(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"nvidia")
}
