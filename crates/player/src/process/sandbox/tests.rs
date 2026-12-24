// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The rules and the bubblewrap command line, without starting anything.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::{Duration, Instant};

use super::bwrap;
use super::rules::{Grant, Launch, Profile, Reads, Rule, Rules, Session, rules};
use super::{Access, Granted, SandboxError, gpu_devices, prlimit, probe_within};
use crate::ipc::Target;
use crate::process::binary::check_binary;

fn env(vars: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    vars.iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect()
}

fn session() -> Session {
    Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("WAYLAND_DISPLAY", "wayland-1"),
    ]))
}

fn has(rules: &Rules, path: &str, grant: Grant) -> bool {
    rules.paths.contains(&Rule {
        path: PathBuf::from(path),
        grant,
    })
}

fn grant_of<'a>(rules: &'a Rules, path: &str) -> Vec<&'a Grant> {
    rules
        .paths
        .iter()
        .filter(|r| r.path == Path::new(path))
        .map(|r| &r.grant)
        .collect()
}

fn ungranted(rules: &Rules, path: &str) -> bool {
    grant_of(rules, path).is_empty()
}

#[test]
fn the_xdg_folders_fall_back_to_the_spec_defaults() {
    let s = session();
    assert_eq!(s.home.as_deref(), Some(Path::new("/home/someone")));
    assert_eq!(s.runtime.as_deref(), Some(Path::new("/run/user/1000")));
    assert_eq!(
        s.config.as_deref(),
        Some(Path::new("/home/someone/.config"))
    );
    assert_eq!(
        s.data.as_deref(),
        Some(Path::new("/home/someone/.local/share"))
    );
    assert_eq!(s.cache.as_deref(), Some(Path::new("/home/someone/.cache")));

    let set = Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_CONFIG_HOME", "/srv/config"),
        ("XDG_DATA_HOME", "relative/data"),
        ("XDG_CACHE_HOME", "/srv/cache"),
    ]));
    assert_eq!(set.config.as_deref(), Some(Path::new("/srv/config")));
    // A relative value is not used: the default is.
    assert_eq!(
        set.data.as_deref(),
        Some(Path::new("/home/someone/.local/share"))
    );
    assert_eq!(set.cache.as_deref(), Some(Path::new("/srv/cache")));
    assert_eq!(Session::from_env(&env(&[("HOME", "home")])).home, None);
}

#[test]
fn only_folders_of_their_own_are_granted_whole() {
    let s = Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("XDG_DATA_HOME", "/srv/data"),
    ]));
    for fine in [
        "/home/someone/Videos",
        "/home/someone/Videos/Example Show",
        "/srv/library/Example Show",
        "/var/tmp/library",
        "/tmp/library",
        "/var/home/someone/Videos",
        "/run/media/someone/Disk",
        "/mnt/videos",
        "/media/disk",
        "/opt/videos",
    ] {
        assert!(s.folder_is_safe(Path::new(fine)), "{fine}");
    }
    for refused in [
        "relative/folder",
        "/",
        "/home",
        "/home/someone",
        "/home/someone/.ssh",
        "/home/someone/Videos/.hidden",
        "/home/someone/Videos/../.ssh",
        "/tmp/.hidden-outside-home",
        "/tmp/.X11-unix",
        "/srv/library/.Example Show",
        "/tmp",
        "/var",
        "/var/tmp",
        "/opt",
        "/mnt",
        "/media",
        "/run/user/1000",
        "/run/user/1000/sub",
        "/run/user",
        "/run/media",
        "/run/dbus",
        "/srv/data",
        "/srv/data/nimbus",
        "/srv",
        "/usr/share/videos",
        "/etc/videos",
        "/proc/self",
        "/sys/kernel",
        "/dev/shm",
        "/boot/efi",
        "/var/lib/videos",
        "/var/log",
        "/var/cache/videos",
        "/lib64/x",
    ] {
        assert!(!s.folder_is_safe(Path::new(refused)), "{refused}");
    }
    // Each session folder on its own, outside the home folder and /run.
    let apart = Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/srv/runtime"),
        ("XDG_CONFIG_HOME", "/srv/config"),
        ("XDG_DATA_HOME", "/srv/data"),
        ("XDG_CACHE_HOME", "/srv/cache"),
    ]));
    for dir in ["/srv/runtime", "/srv/config", "/srv/data", "/srv/cache"] {
        assert!(!apart.folder_is_safe(Path::new(dir)), "{dir}");
        let inside = format!("{dir}/nimbus");
        assert!(!apart.folder_is_safe(Path::new(&inside)), "{inside}");
    }
    assert!(apart.folder_is_safe(Path::new("/srv/library")));
    // The default XDG folders are hidden ones in the home folder.
    let defaults = session();
    assert!(!defaults.folder_is_safe(Path::new("/home/someone/.local/share/nimbus")));
    assert!(!defaults.folder_is_safe(Path::new("/home/someone/.config")));
}

#[test]
fn the_display_and_sound_sockets_follow_the_environment() {
    let rules_for = |vars: &[(&str, &str)]| {
        let session = Session::from_env(&env(vars));
        rules(&Launch {
            program: Path::new("/usr/bin/mpv"),
            run_dir: Path::new("/run/user/1000/nimbus/player/r"),
            session: &session,
            reads: &Reads::default(),
            ports: &BTreeSet::new(),
            profile: Profile::Window {
                screenshot_dir: None,
                own_config: false,
                gpu_devices: &[],
            },
        })
    };
    let sockets = |r: &Rules| -> Vec<PathBuf> {
        r.paths
            .iter()
            .filter(|r| r.grant == Grant::Socket)
            .map(|r| r.path.clone())
            .collect()
    };
    let base = [
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
    ];
    let mut got = sockets(&rules_for(&base));
    got.sort();
    assert_eq!(
        got,
        [
            PathBuf::from("/run/user/1000/pipewire-0"),
            PathBuf::from("/run/user/1000/pulse/native"),
        ]
    );

    let mut vars = base.to_vec();
    vars.extend([
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ":0.1"),
        ("PIPEWIRE_REMOTE", "pipewire-1"),
        ("PIPEWIRE_RUNTIME_DIR", "/srv/pw"),
        ("PULSE_SERVER", "unix:/srv/pulse/sock"),
    ]);
    let mut got = sockets(&rules_for(&vars));
    got.sort();
    // On Wayland, nothing of X11 even with `DISPLAY` set.
    assert_eq!(
        got,
        [
            PathBuf::from("/run/user/1000/wayland-1"),
            PathBuf::from("/srv/pulse/sock"),
            PathBuf::from("/srv/pw/pipewire-1"),
        ]
    );
    let mut vars = base.to_vec();
    vars.push(("DISPLAY", ":0.1"));
    assert!(sockets(&rules_for(&vars)).contains(&PathBuf::from("/tmp/.X11-unix/X0")));
    // An X11 session whose display has no number, or not one, gives none.
    for display in [":", ":.1", ":a", ":1a"] {
        let mut vars = base.to_vec();
        vars.push(("DISPLAY", display));
        assert!(
            !sockets(&rules_for(&vars))
                .iter()
                .any(|p| p.starts_with("/tmp/.X11-unix")),
            "{display}"
        );
    }

    // Names that would walk out of the runtime folder, odd displays and
    // remote sound servers give no socket.
    let mut vars = base.to_vec();
    vars.extend([
        ("WAYLAND_DISPLAY", "../bus"),
        ("DISPLAY", "host:0"),
        ("PIPEWIRE_REMOTE", "sub/pipewire-0"),
        ("PULSE_SERVER", "tcp:192.0.2.1"),
    ]);
    assert_eq!(sockets(&rules_for(&vars)), Vec::<PathBuf>::new());
    let mut vars = base.to_vec();
    vars.extend([("DISPLAY", ":"), ("WAYLAND_DISPLAY", "/srv/wl/wayland-0")]);
    assert!(
        sockets(&rules_for(&vars)).contains(&PathBuf::from("/srv/wl/wayland-0")),
        "an absolute Wayland socket is taken as it is"
    );
    assert!(
        !sockets(&rules_for(&vars))
            .iter()
            .any(|p| p.starts_with("/tmp/.X11-unix"))
    );
    // Without a runtime folder, relative names have nowhere to be.
    let none = rules_for(&[("WAYLAND_DISPLAY", "wayland-1")]);
    assert_eq!(sockets(&none), Vec::<PathBuf>::new());
}

#[test]
fn the_rules_grant_what_mpv_needs_and_nothing_of_the_session() {
    let s = Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ":0"),
        ("XAUTHORITY", "/run/user/1000/xauth"),
        ("PULSE_COOKIE", "/srv/cookie"),
    ]));
    let reads = Reads {
        files: [PathBuf::from(
            "/srv/library/Example Show/Example Show - 01.mkv",
        )]
        .into(),
        lists: [PathBuf::from("/srv/library/Example Show/fonts")].into(),
    };
    let ports: BTreeSet<u16> = [41_000].into();
    let gpu = [PathBuf::from("/dev/nvidia0")];
    let launch = |own_config| Launch {
        program: Path::new("/opt/mpv/bin/mpv"),
        run_dir: Path::new("/run/user/1000/nimbus/player/r"),
        session: &s,
        reads: &reads,
        ports: &ports,
        profile: Profile::Window {
            screenshot_dir: Some(Path::new("/home/someone/Pictures/Nimbus")),
            own_config,
            gpu_devices: &gpu,
        },
    };
    let r = rules(&launch(false));
    for dir in ["/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64"] {
        assert!(has(&r, dir, Grant::Exec), "{dir}");
    }
    assert!(has(&r, "/opt/mpv/bin/mpv", Grant::Exec));
    assert!(has(&r, "/var/cache/fontconfig", Grant::Read));
    assert!(has(&r, "/proc", Grant::Kernel));
    assert!(has(&r, "/sys", Grant::Kernel));
    for dev in [
        "/dev/null",
        "/dev/zero",
        "/dev/full",
        "/dev/random",
        "/dev/urandom",
        "/dev/dri",
        "/dev/nvidia0",
    ] {
        assert!(has(&r, dev, Grant::Device), "{dev}");
    }
    for read in [
        "/home/someone/.local/share/fonts",
        "/home/someone/.fonts",
        "/home/someone/.config/fontconfig",
        "/home/someone/.cache/fontconfig",
        "/srv/cookie",
        "/srv/library/Example Show/Example Show - 01.mkv",
    ] {
        assert!(has(&r, read, Grant::Read), "{read}");
    }
    assert!(has(&r, "/srv/library/Example Show/fonts", Grant::List));
    assert!(ungranted(&r, "/srv/library/Example Show"));
    assert!(has(&r, "/run/user/1000/wayland-1", Grant::Socket));
    // On Wayland, nothing of X11.
    assert!(ungranted(&r, "/tmp/.X11-unix/X0"));
    assert!(ungranted(&r, "/run/user/1000/xauth"));
    assert!(has(&r, "/run/user/1000/nimbus/player/r", Grant::Private));
    assert!(has(&r, "/home/someone/Pictures/Nimbus", Grant::Shots));
    assert_eq!(r.ports, ports);
    // The user's mpv folder only with their configuration on.
    assert!(ungranted(&r, "/home/someone/.config/mpv"));
    assert!(ungranted(&r, "/home/someone/.mpv"));
    let with_config = rules(&launch(true));
    assert!(has(&with_config, "/home/someone/.config/mpv", Grant::Read));
    assert!(has(&with_config, "/home/someone/.mpv", Grant::Read));

    // Nothing of the session as a whole: not the home or runtime
    // folders, not the bus, not the data folder.
    for never in [
        "/home/someone",
        "/home/someone/.local/share",
        "/home/someone/.local/share/nimbus",
        "/run/user/1000",
        "/run/user/1000/bus",
        "/run",
        "/tmp",
        "/",
    ] {
        assert!(ungranted(&r, never), "{never}");
    }
    // Every path once, a folder before what is inside it.
    let depth = |p: &Path| p.components().count();
    assert!(
        r.paths
            .windows(2)
            .all(|w| depth(&w[0].path) <= depth(&w[1].path))
    );
    let unique: BTreeSet<&Rule> = r.paths.iter().collect();
    assert_eq!(unique.len(), r.paths.len());
}

#[test]
fn the_cookie_and_x_authority_default_to_their_usual_files() {
    let s = Session::from_env(&env(&[("HOME", "/home/someone"), ("DISPLAY", ":1")]));
    let r = rules(&Launch {
        program: Path::new("/usr/bin/mpv"),
        run_dir: Path::new("/srv/run"),
        session: &s,
        reads: &Reads::default(),
        ports: &BTreeSet::new(),
        profile: Profile::Window {
            screenshot_dir: None,
            own_config: false,
            gpu_devices: &[],
        },
    });
    assert!(has(&r, "/home/someone/.config/pulse/cookie", Grant::Read));
    assert!(has(&r, "/home/someone/.Xauthority", Grant::Read));
    assert!(has(&r, "/tmp/.X11-unix/X1", Grant::Socket));
    assert!(!r.paths.iter().any(|r| r.grant == Grant::Shots));
    // Without a display, no X authority file.
    let s = Session::from_env(&env(&[("HOME", "/home/someone")]));
    let r = rules(&Launch {
        program: Path::new("/usr/bin/mpv"),
        run_dir: Path::new("/srv/run"),
        session: &s,
        reads: &Reads::default(),
        ports: &BTreeSet::new(),
        profile: Profile::Window {
            screenshot_dir: None,
            own_config: false,
            gpu_devices: &[],
        },
    });
    assert!(ungranted(&r, "/home/someone/.Xauthority"));
    // Nor on Wayland.
    let s = Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ":1"),
    ]));
    let r = rules(&Launch {
        program: Path::new("/usr/bin/mpv"),
        run_dir: Path::new("/srv/run"),
        session: &s,
        reads: &Reads::default(),
        ports: &BTreeSet::new(),
        profile: Profile::Window {
            screenshot_dir: None,
            own_config: false,
            gpu_devices: &[],
        },
    });
    assert!(ungranted(&r, "/home/someone/.Xauthority"));
    assert!(ungranted(&r, "/tmp/.X11-unix/X1"));
}

#[test]
fn gpu_devices_are_nvidias() {
    for yes in [
        "nvidia0",
        "nvidiactl",
        "nvidia-uvm",
        "nvidia-modeset",
        "nvidia-caps",
    ] {
        assert!(super::rules::is_gpu_device(yes.as_ref()), "{yes}");
    }
    for no in ["null", "dri", "snd", "anvidia", "nvme0", "tty"] {
        assert!(!super::rules::is_gpu_device(no.as_ref()), "{no}");
    }
}

/// A library on disk: a show's folder with its episodes, subtitles, a
/// note, a socket, a link out, a subfolder and a fonts folder; and a
/// home folder with an episode in it.
struct Library {
    _root: tempfile::TempDir,
    show: PathBuf,
    home: PathBuf,
    session: Session,
    _socket: std::os::unix::net::UnixListener,
}

impl Library {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("nimbus-library-")
            .tempdir()
            .unwrap();
        let base = fs::canonicalize(root.path()).unwrap();
        let show = base.join("Example Show");
        let home = base.join("home");
        for dir in [&show, &show.join("Subs"), &show.join("fonts"), &home] {
            fs::create_dir_all(dir).unwrap();
        }
        for file in [
            "Example Show - 01.mkv",
            "Example Show - 02.MKV",
            "Example Show - 01.ass",
            "Example Show - 01.en.srt",
            "notes.txt",
            ".hidden.mkv",
            "Subs/Example Show - 02.ass",
            "fonts/Example Sans.ttf",
            "fonts/Example Serif.OTF",
            "fonts/readme.txt",
        ] {
            fs::write(show.join(file), b"x").unwrap();
        }
        fs::write(home.join("Example Show - 05.mkv"), b"x").unwrap();
        fs::write(home.join("secret.mkv"), b"x").unwrap();
        symlink(home.join("secret.mkv"), show.join("Example Show - 03.mkv")).unwrap();
        symlink(
            show.join("Example Show - 01.mkv"),
            show.join("Example Show - 04.mkv"),
        )
        .unwrap();
        let socket = std::os::unix::net::UnixListener::bind(show.join("player.mkv")).unwrap();
        let session = Session::from_env(&[
            (OsString::from("HOME"), home.clone().into_os_string()),
            (
                OsString::from("XDG_RUNTIME_DIR"),
                OsString::from("/run/user/1000"),
            ),
        ]);
        Self {
            _root: root,
            show,
            home,
            session,
            _socket: socket,
        }
    }
}

#[test]
fn media_is_granted_file_by_file() {
    let lib = Library::new();
    let show = |name: &str| lib.show.join(name);
    let access = Access::new()
        .file(show("Example Show - 01.mkv"))
        .file(lib.home.join("Example Show - 05.mkv"))
        .folder(show("fonts"))
        .folder(&lib.home)
        .port(41_000);
    let reads = access.reads(&lib.session);
    // The files asked for; beside the one in a safe folder, the media
    // files that are really there (a link to another one there counts
    // as that one); the font files of the fonts folder.
    let files: BTreeSet<PathBuf> = [
        show("Example Show - 01.mkv"),
        show("Example Show - 02.MKV"),
        show("Example Show - 01.ass"),
        show("Example Show - 01.en.srt"),
        show("fonts/Example Sans.ttf"),
        show("fonts/Example Serif.OTF"),
        lib.home.join("Example Show - 05.mkv"),
    ]
    .into();
    assert_eq!(reads.files, files);
    assert_eq!(reads.lists, BTreeSet::from([show("fonts")]));
    // Not the note, a hidden file, a subfolder's file, a socket named
    // like media, a link out, nor anything beside the file in home.
    for never in [
        show("notes.txt"),
        show(".hidden.mkv"),
        show("Subs/Example Show - 02.ass"),
        show("player.mkv"),
        show("Example Show - 03.mkv"),
        lib.home.join("secret.mkv"),
        lib.show.clone(),
    ] {
        assert!(!reads.files.contains(&never), "{}", never.display());
    }
    assert_eq!(access.ports(), &BTreeSet::from([41_000]));
    // Paths never show in its `Debug`; how many there are does.
    let shown = format!("{access:?}");
    assert!(
        !shown.contains("Example") && !shown.contains("home"),
        "{shown}"
    );
    assert!(shown.starts_with("Access {"), "{shown}");
    assert!(shown.contains("41000"), "{shown}");
}

#[test]
fn media_names_are_video_audio_and_subtitles() {
    use super::rules::{is_font_name, is_media_name};
    for yes in ["a.mkv", "a.MP4", "a.ass", "a.en.srt", "a.flac", "a.sup"] {
        assert!(is_media_name(yes.as_ref()), "{yes}");
    }
    for no in ["a.txt", "mkv", ".a.mkv", "a.mkv.part", "a.sh", "a"] {
        assert!(!is_media_name(no.as_ref()), "{no}");
    }
    for yes in ["a.ttf", "a.OTF", "a.ttc", "a.otc"] {
        assert!(is_font_name(yes.as_ref()), "{yes}");
    }
    for no in ["a.mkv", "a.txt", ".a.ttf", "a.woff"] {
        assert!(!is_font_name(no.as_ref()), "{no}");
    }
}

#[test]
fn a_sandbox_covers_the_files_and_ports_it_was_given() {
    let lib = Library::new();
    let show = |name: &str| lib.show.join(name);
    let first = Access::new()
        .file(show("Example Show - 01.mkv"))
        .file(lib.home.join("Example Show - 05.mkv"))
        .folder(show("fonts"))
        .port(41_000);
    let granted = Granted::new(lib.session.clone(), &first);
    assert!(granted.covers(&first));
    assert!(granted.covers(&Access::new()));
    // The next episode beside it, with its subtitles.
    assert!(
        granted.covers(
            &Access::new()
                .file(show("Example Show - 02.MKV"))
                .file(show("Example Show - 01.en.srt"))
                .port(41_000)
        )
    );
    // A file in a subfolder or another folder, one that came after the
    // start, a file beside one granted alone, another port or fonts
    // folder.
    fs::write(show("Example Show - 06.mkv"), b"x").unwrap();
    for other in [
        Access::new().file(show("Subs/Example Show - 02.ass")),
        Access::new().file(show("Example Show - 06.mkv")),
        Access::new().file(lib.home.join("secret.mkv")),
        Access::new().port(41_001),
        Access::new().folder(show("Subs")),
    ] {
        assert!(!granted.covers(&other), "{other:?}");
    }
    // A fonts folder that may not be granted adds nothing to cover.
    assert!(granted.covers(&Access::new().folder(&lib.home)));
}

#[test]
fn a_home_folder_behind_a_link_is_known_by_its_real_path() {
    let root = tempfile::Builder::new()
        .prefix("nimbus-home-")
        .tempdir()
        .unwrap();
    let base = fs::canonicalize(root.path()).unwrap();
    let real = base.join("real-home");
    fs::create_dir_all(real.join(".local/share/nimbus")).unwrap();
    fs::create_dir_all(real.join("Videos")).unwrap();
    let link = base.join("home");
    symlink(&real, &link).unwrap();
    let run = base.join("run");
    fs::create_dir(&run).unwrap();
    let run_link = base.join("run-link");
    symlink(&run, &run_link).unwrap();
    let vars = [
        (OsString::from("HOME"), link.clone().into_os_string()),
        (OsString::from("XDG_RUNTIME_DIR"), run_link.into_os_string()),
    ];
    // The media's paths are canonical: the real home's.
    let s = Session::current(&vars);
    for refused in [
        real.clone(),
        base.clone(),
        real.join(".local/share/nimbus"),
        run.clone(),
        run.join("sub"),
    ] {
        assert!(!s.folder_is_safe(&refused), "{}", refused.display());
    }
    assert!(s.folder_is_safe(&real.join("Videos")));
    // The given spellings still count.
    assert!(!s.folder_is_safe(&link));
    // Without the canonical spellings, the real home would pass.
    assert!(Session::from_env(&vars).folder_is_safe(&real));
}

#[test]
fn without_home_the_user_database_gives_it() {
    let s = Session::current(&env(&[("XDG_RUNTIME_DIR", "/run/user/1000")]));
    assert_eq!(s.home, std::env::home_dir().filter(|h| h.is_absolute()));
    if let Some(home) = &s.home {
        assert!(!s.folder_is_safe(home));
        assert_eq!(s.config.as_ref(), Some(&home.join(".config")));
    }
}

#[test]
fn screenshots_go_to_a_folder_of_the_app_s_own() {
    use super::screenshot_folder;
    use domain::product::{BINARY, NAME};
    let pictures = Path::new("/home/someone/Pictures");
    let own = pictures.join(NAME);
    assert_eq!(screenshot_folder(&own), own);
    assert_eq!(screenshot_folder(pictures), own);
    // The name must match exactly: the lower-case one is another folder.
    assert_eq!(
        screenshot_folder(&pictures.join(BINARY)),
        pictures.join(BINARY).join(NAME)
    );
}

#[test]
fn targets_give_their_file_or_port() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Example Show - 01.mkv");
    std::fs::write(&file, b"x").unwrap();
    let canonical = std::fs::canonicalize(&file).unwrap();
    let mut access = Access::new();
    access.target(&Target::file(&file).unwrap());
    access.target(&Target::loopback("http://127.0.0.1:41000/s/abc").unwrap());
    access.target(&Target::loopback("http://[::1]:8/s").unwrap());
    assert_eq!(access, Access::new().file(canonical).port(41_000).port(8));
}

fn bwrap_rules() -> Rules {
    let rule = |path: &str, grant| Rule {
        path: PathBuf::from(path),
        grant,
    };
    Rules {
        paths: vec![
            rule("/proc", Grant::Kernel),
            rule("/sys", Grant::Kernel),
            rule("/usr", Grant::Exec),
            rule("/srv/no-such-link-here", Grant::Exec),
            rule("/dev/null", Grant::Device),
            rule("/dev/dri", Grant::Device),
            rule(
                "/srv/library/Example Show/Example Show - 01.mkv",
                Grant::Read,
            ),
            rule("/srv/library/Example Show/fonts", Grant::List),
            rule("/srv/run", Grant::Private),
            rule("/srv/shots", Grant::Shots),
            rule("/run/user/1000/wayland-1", Grant::Socket),
        ],
        ports: BTreeSet::from([41_000]),
    }
}

#[test]
fn bubblewrap_mounts_only_the_grants() {
    let args = bwrap::args(&bwrap_rules(), Path::new("/srv/run"));
    let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap()).collect();
    let joined = args.join(" ");
    for want in [
        "--unshare-user --unshare-ipc --unshare-pid --unshare-uts --unshare-cgroup-try \
         --disable-userns --new-session --die-with-parent --cap-drop ALL --dev /dev --proc /proc",
        "--ro-bind-try /sys /sys",
        "--ro-bind-try /usr /usr",
        "--ro-bind-try /srv/no-such-link-here /srv/no-such-link-here",
        "--dev-bind-try /dev/dri /dev/dri",
        "--ro-bind-try /srv/library/Example Show/Example Show - 01.mkv \
         /srv/library/Example Show/Example Show - 01.mkv",
        "--dir /srv/library/Example Show/fonts",
        "--bind /srv/run /srv/run",
        "--bind-try /srv/shots /srv/shots",
        "--bind-try /run/user/1000/wayland-1 /run/user/1000/wayland-1",
    ] {
        assert!(joined.contains(want), "{want} not in {joined}");
    }
    // The host's /proc and the devices bubblewrap makes itself are not
    // bound; the root is read only after the mounts; nothing shares the
    // network away (the stream is on the host's loopback).
    assert!(!joined.contains("bind-try /proc"));
    assert!(!joined.contains("/dev/null"));
    assert!(!joined.contains("--unshare-net") && !joined.contains("--share-net"));
    assert!(
        joined.ends_with("--remount-ro / --chdir /srv/run --"),
        "{joined}"
    );
}

#[test]
fn merged_usr_links_stay_links_in_bubblewrap() {
    let Ok(target) = std::fs::read_link("/bin") else {
        eprintln!("/bin is not a link here; skipped");
        return;
    };
    let rules = Rules {
        paths: vec![Rule {
            path: PathBuf::from("/bin"),
            grant: Grant::Exec,
        }],
        ports: BTreeSet::new(),
    };
    let args = bwrap::args(&rules, Path::new("/"));
    let at = args.iter().position(|a| a == "--symlink").unwrap();
    assert_eq!(args[at + 1], target.as_os_str());
    assert_eq!(args[at + 2], "/bin");
}

#[test]
fn bubblewrap_is_looked_for_at_fixed_paths_only() {
    assert_eq!(bwrap::CANDIDATES, ["/usr/bin/bwrap", "/bin/bwrap"]);
    if let Some(found) = bwrap::find() {
        assert!(found.is_absolute());
        assert!(found.ends_with("bwrap"));
    }
}

#[test]
fn links_inside_the_view_are_bound_and_top_level_links_stay_links() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    symlink(&real, &link).unwrap();
    let link_str = link.to_str().unwrap();
    for grant in [Grant::Exec, Grant::Read] {
        let args = bwrap::args(
            &Rules {
                paths: vec![Rule {
                    path: link.clone(),
                    grant,
                }],
                ports: BTreeSet::new(),
            },
            Path::new("/"),
        );
        let joined = args
            .iter()
            .map(|a| a.to_str().unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains(&format!("--ro-bind-try {link_str} {link_str}")),
            "{grant:?}: {joined}"
        );
        assert!(!joined.contains("--symlink"), "{grant:?}: {joined}");
    }
    // A top-level link that is only read is bound, not recreated.
    if fs::read_link("/bin").is_ok() {
        let args = bwrap::args(
            &Rules {
                paths: vec![Rule {
                    path: PathBuf::from("/bin"),
                    grant: Grant::Read,
                }],
                ports: BTreeSet::new(),
            },
            Path::new("/"),
        );
        assert!(!args.iter().any(|a| a == "--symlink"), "{args:?}");
    }
}

#[test]
fn bubblewrap_is_found_where_it_passes_the_checks() {
    let expected = bwrap::CANDIDATES.iter().find_map(|c| {
        let path = fs::canonicalize(c).ok()?;
        check_binary(&path).ok()?;
        Some(path)
    });
    assert_eq!(bwrap::find(), expected);
}

#[test]
fn prlimit_and_the_gpu_devices_are_what_this_machine_has() {
    let installed = ["/usr/bin/prlimit", "/bin/prlimit"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file());
    assert_eq!(prlimit(), installed);
    let mut nvidia: Vec<PathBuf> = fs::read_dir("/dev")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("nvidia"))
        .map(|e| e.path())
        .collect();
    nvidia.sort();
    assert_eq!(gpu_devices(), nvidia);
}

/// A program in bubblewrap's place: the check refuses one that fails
/// and one that never ends, within the time given.
#[test]
fn the_bubblewrap_check_refuses_what_does_not_run_true() {
    let dir = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let fails = script("fails", "exit 1");
    let hangs = script("hangs", "exec sleep 30");
    let runs = script("runs", "exit 0");
    assert_eq!(
        probe_within(&fails, Duration::from_secs(5)),
        Err(SandboxError::Bubblewrap)
    );
    let started = Instant::now();
    assert_eq!(
        probe_within(&hangs, Duration::from_millis(300)),
        Err(SandboxError::Bubblewrap)
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    // One that exits 0 passes, given time; not with none.
    if super::landlock::supported(super::Domain::NetworkOnly) {
        assert_eq!(probe_within(&runs, Duration::from_secs(5)), Ok(()));
        assert_eq!(
            probe_within(&hangs, Duration::ZERO),
            Err(SandboxError::Bubblewrap)
        );
    }
}

#[test]
fn each_grant_carries_its_own_rights() {
    use super::landlock::rights;
    use ::landlock::AccessFs as Fs;
    let read = Fs::ReadFile | Fs::ReadDir;
    assert_eq!(rights(Grant::Read), read);
    assert_eq!(rights(Grant::Kernel), read);
    assert_eq!(rights(Grant::List), Fs::ReadDir);
    assert_eq!(rights(Grant::Exec), read | Fs::Execute);
    assert_eq!(rights(Grant::Device), read | Fs::WriteFile | Fs::IoctlDev);
    assert_eq!(rights(Grant::Shots), Fs::WriteFile | Fs::MakeReg);
    assert_eq!(
        rights(Grant::Private),
        read | Fs::WriteFile
            | Fs::MakeReg
            | Fs::MakeDir
            | Fs::RemoveFile
            | Fs::RemoveDir
            | Fs::Truncate
            | Fs::Refer
    );
    assert_eq!(rights(Grant::Socket), Fs::ResolveUnix);
    // Nothing but the run folder may run, remove or rename.
    for grant in [
        Grant::Read,
        Grant::List,
        Grant::Kernel,
        Grant::Device,
        Grant::Shots,
        Grant::Socket,
    ] {
        let r = rights(grant);
        assert!(
            !r.intersects(Fs::Execute | Fs::RemoveFile | Fs::RemoveDir | Fs::Refer),
            "{grant:?}"
        );
    }
}

/// The helper's rules on a fake NVIDIA GPU, with or without sound.
fn helper_rules_for(
    tree: &super::fake::Tree,
    sound: super::Sound,
    session: &Session,
    reads: &Reads,
) -> Rules {
    let gpu = super::Gpu::look_up(&tree.dev.join("dri/renderD128"), tree.roots()).unwrap();
    let grants = super::HelperGrants::new(gpu).sound(sound);
    rules(&Launch {
        program: Path::new("/usr/lib/nimbus/nimbus-player"),
        run_dir: Path::new("/run/user/1000/nimbus/player/r"),
        session,
        reads,
        ports: &[41_000].into(),
        profile: Profile::Helper(&grants),
    })
}

fn full_session() -> Session {
    Session::from_env(&env(&[
        ("HOME", "/home/someone"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ":1"),
        ("PULSE_SERVER", "unix:/run/user/1000/pulse/native"),
    ]))
}

#[test]
fn the_helper_gets_one_gpu_and_no_display() {
    let tree = super::fake::Tree::new();
    let reads = Reads {
        files: [PathBuf::from("/srv/library/Example Show/01.mkv")].into(),
        lists: [PathBuf::from("/srv/library/Example Show/fonts")].into(),
    };
    let r = helper_rules_for(&tree, super::Sound::Off, &full_session(), &reads);
    let p = |path: &Path| path.display().to_string();
    // What every profile has.
    for dir in ["/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64"] {
        assert!(has(&r, dir, Grant::Exec), "{dir}");
    }
    assert!(has(&r, "/usr/lib/nimbus/nimbus-player", Grant::Exec));
    assert!(has(&r, "/var/cache/fontconfig", Grant::Read));
    assert!(has(&r, "/proc", Grant::Kernel));
    assert!(has(&r, "/dev/null", Grant::Device));
    assert!(has(&r, "/srv/library/Example Show/01.mkv", Grant::Read));
    assert!(has(&r, "/srv/library/Example Show/fonts", Grant::List));
    assert!(has(&r, "/run/user/1000/nimbus/player/r", Grant::Private));
    assert_eq!(r.ports, [41_000].into());
    // The GPU: its nodes, `/dev/dri` to list, its sysfs paths.
    for node in ["dri/renderD128", "nvidiactl", "nvidia0", "nvidia-uvm"] {
        assert_eq!(
            grant_of(&r, &p(&tree.dev.join(node))),
            [&Grant::Device],
            "{node}"
        );
    }
    assert_eq!(grant_of(&r, "/dev/dri"), [&Grant::List]);
    for path in [
        tree.nvidia_pci.clone(),
        tree.sys.join("module/nvidia"),
        tree.sys.join("module/nvidia_uvm"),
        PathBuf::from("/sys/class/drm"),
    ] {
        assert_eq!(
            grant_of(&r, &p(&path)),
            [&Grant::Kernel],
            "{}",
            path.display()
        );
    }
    // Nothing else of the GPUs or of sysfs.
    for path in [
        p(&tree.dev.join("dri/renderD129")),
        p(&tree.dev.join("nvidia-modeset")),
        p(&tree.dev.join("nvidia-uvm-tools")),
        p(&tree.intel_pci),
        "/sys".to_owned(),
    ] {
        assert!(ungranted(&r, &path), "{path}");
    }
    let devices: Vec<&Rule> = r
        .paths
        .iter()
        .filter(|r| r.grant == Grant::Device)
        .collect();
    assert_eq!(devices.len(), 5 + 4, "{devices:#?}");
    // No socket at all without sound; nothing of the user's folders; no
    // screenshots.
    assert!(!r.paths.iter().any(|r| r.grant == Grant::Socket), "{r:#?}");
    assert!(!r.paths.iter().any(|r| r.grant == Grant::Shots));
    // The fake tree itself lives in the temporary folder (`/tmp` on CI), so
    // its own paths are left out of these two checks.
    let outside_tree = |r: &&Rule| !r.path.starts_with(&tree.root);
    assert!(
        !r.paths
            .iter()
            .filter(outside_tree)
            .any(|r| r.path.starts_with("/home")),
        "{r:#?}"
    );
    assert!(
        !r.paths
            .iter()
            .filter(outside_tree)
            .any(|r| r.path.starts_with("/tmp")),
        "{r:#?}"
    );
}

#[test]
fn the_helper_gets_the_pipewire_socket_and_only_that() {
    let tree = super::fake::Tree::new();
    let r = helper_rules_for(
        &tree,
        super::Sound::PipeWire,
        &full_session(),
        &Reads::default(),
    );
    let sockets: Vec<&Path> = r
        .paths
        .iter()
        .filter(|r| r.grant == Grant::Socket)
        .map(|r| r.path.as_path())
        .collect();
    assert_eq!(sockets, [Path::new("/run/user/1000/pipewire-0")]);
    // No runtime folder: no socket can be named.
    let s = Session::from_env(&env(&[("HOME", "/home/someone")]));
    let r = helper_rules_for(&tree, super::Sound::PipeWire, &s, &Reads::default());
    assert!(!r.paths.iter().any(|r| r.grant == Grant::Socket));
}

#[test]
fn the_window_profile_keeps_what_the_helper_lacks() {
    let s = full_session();
    let gpu = [PathBuf::from("/dev/nvidia-modeset")];
    let r = rules(&Launch {
        program: Path::new("/usr/bin/mpv"),
        run_dir: Path::new("/run/user/1000/nimbus/player/r"),
        session: &s,
        reads: &Reads::default(),
        ports: &BTreeSet::new(),
        profile: Profile::Window {
            screenshot_dir: None,
            own_config: false,
            gpu_devices: &gpu,
        },
    });
    assert!(has(&r, "/sys", Grant::Kernel));
    assert!(has(&r, "/dev/dri", Grant::Device));
    assert!(has(&r, "/dev/nvidia-modeset", Grant::Device));
    assert!(has(&r, "/run/user/1000/wayland-1", Grant::Socket));
    assert!(has(&r, "/run/user/1000/pulse/native", Grant::Socket));
    assert!(ungranted(&r, "/sys/class/drm"));
}

#[test]
fn the_helper_rules_keep_mount_order() {
    let tree = super::fake::Tree::new();
    let r = helper_rules_for(
        &tree,
        super::Sound::PipeWire,
        &full_session(),
        &Reads::default(),
    );
    let dri = r.paths.iter().position(|r| r.path == Path::new("/dev/dri"));
    let dev = r
        .paths
        .iter()
        .position(|r| r.path == Path::new("/dev/null"));
    let class = r
        .paths
        .iter()
        .position(|r| r.path == Path::new("/sys/class/drm"));
    assert!(dev.is_some() && dri.is_some() && class.is_some());
    for (i, rule) in r.paths.iter().enumerate() {
        for later in &r.paths[i + 1..] {
            assert!(
                !rule.path.starts_with(&later.path) || rule.path == later.path,
                "{} before {}",
                rule.path.display(),
                later.path.display()
            );
        }
    }
}

#[test]
fn a_socket_grant_that_names_a_folder_is_left_out() {
    let dir = tempfile::Builder::new()
        .prefix("nimbus-socket-")
        .tempdir()
        .unwrap();
    let socket = dir.path().join("pipewire-0");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    let rule = |path: &Path, grant| Rule {
        path: path.to_path_buf(),
        grant,
    };
    assert!(rule(&socket, Grant::Socket).applies());
    assert!(!rule(dir.path(), Grant::Socket).applies());
    assert!(!rule(&file, Grant::Socket).applies());
    assert!(!rule(&dir.path().join("missing"), Grant::Socket).applies());
    // Other grants are not checked here.
    assert!(rule(dir.path(), Grant::Read).applies());
    let rules = Rules {
        paths: vec![
            rule(dir.path(), Grant::Socket),
            rule(&socket, Grant::Socket),
        ],
        ..Rules::default()
    }
    .applicable();
    assert_eq!(rules.paths, vec![rule(&socket, Grant::Socket)]);
    let args = super::bwrap_args(&rules, Path::new("/"));
    assert!(
        !args.iter().any(|a| a.as_os_str() == dir.path().as_os_str()),
        "{args:?}"
    );
}
