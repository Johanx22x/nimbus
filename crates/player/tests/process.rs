// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The process layer against the installed mpv, with no window and no
//! sound (`--vo=null --ao=null`). Skipped when no usable mpv is found.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

use player::ipc::{
    AddFlag, Command, Demuxers, EndReason, Event, FileOptions, LoadMode, MediaTitle, OptionName,
    Property, PropertyValue, Scalar, Target,
};
use player::process::{Access, LaunchOptions, MIN_VERSION, MpvBinary, MpvProcess, Notice, Output};

const WAIT: Duration = Duration::from_secs(3);

fn installed() -> Option<MpvBinary> {
    match MpvBinary::find(None) {
        Ok(binary) => {
            assert!(binary.version() >= MIN_VERSION);
            Some(binary)
        }
        Err(e) => {
            eprintln!("no usable mpv ({e}); skipped");
            None
        }
    }
}

fn private_dir() -> tempfile::TempDir {
    // Not hidden (`.tmp…`): the sandbox never grants beside a file in a
    // hidden folder, nor screenshots there.
    let dir = tempfile::Builder::new()
        .prefix("nimbus-")
        .tempdir()
        .unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect()
}

fn option(process: &MpvProcess, name: OptionName) -> Scalar {
    match process.client().get(Property::Option(name), WAIT).unwrap() {
        PropertyValue::Scalar(s) => s,
        other => panic!("{other:?}"),
    }
}

/// The inodes of every socket `pid` holds.
fn socket_inodes(pid: u32) -> HashSet<u64> {
    fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|e| fs::read_link(e.ok()?.path()).ok())
        .filter_map(|target| {
            let t = target.to_str()?;
            t.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
        })
        .collect()
}

/// Inodes of listening sockets: Unix ones with `__SO_ACCEPTCON`, TCP
/// ones in `LISTEN`, and every bound UDP socket.
fn listening_inodes() -> HashSet<u64> {
    let mut out = HashSet::new();
    if let Ok(unix) = fs::read_to_string("/proc/net/unix") {
        for line in unix.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // Num RefCount Protocol Flags Type St Inode [Path]
            if cols.len() >= 7 && u32::from_str_radix(cols[3], 16).is_ok_and(|f| f & 0x10000 != 0) {
                out.extend(cols[6].parse::<u64>());
            }
        }
    }
    for (table, listen_only) in [
        ("tcp", true),
        ("tcp6", true),
        ("udp", false),
        ("udp6", false),
    ] {
        let Ok(text) = fs::read_to_string(format!("/proc/net/{table}")) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // sl local rem st tx:rx tr:when retrnsmt uid timeout inode
            if cols.len() >= 10 && (!listen_only || cols[3] == "0A") {
                out.extend(cols[9].parse::<u64>());
            }
        }
    }
    out
}

#[test]
fn real_mpv_starts_locked_down_and_stops_cleanly() {
    let Some(binary) = installed() else {
        return;
    };
    let runtime = private_dir();
    let shots = private_dir();
    let home = private_dir();
    let home_str = home.path().to_str().unwrap();
    let env = vars(&[
        ("HOME", home_str),
        ("LANG", "C.UTF-8"),
        ("LC_TIME", "C"),
        ("MPV_HOME", "/nonexistent/mpv-home"),
        ("LD_LIBRARY_PATH", "/nonexistent/lib"),
        ("http_proxy", "http://proxy.example.test:3128"),
        ("PATH", "/nonexistent/bin"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus"),
        ("NIMBUS_TOKEN", "example-secret"),
    ]);
    let options = LaunchOptions::new(runtime.path(), shots.path())
        .output(Output::Headless)
        .sandbox(player::process::sandbox::for_tests())
        .environment(env);

    let started = Instant::now();
    let (process, notices) = MpvProcess::spawn(&binary, &options).unwrap();
    // Spawned, connected and every security flag read back.
    eprintln!("ready and verified in {:?}", started.elapsed());
    let pid = process.pid();

    // No core dumps, soft or hard.
    let limits = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let core = limits
        .lines()
        .find(|l| l.starts_with("Max core file size"))
        .unwrap();
    let values: Vec<&str> = core.split_whitespace().skip(4).take(2).collect();
    assert_eq!(values, ["0", "0"], "{core}");

    // The environment it was started with: the allowlist only.
    let environ = fs::read(format!("/proc/{pid}/environ")).unwrap();
    let mut names: Vec<String> = environ
        .split(|b| *b == 0)
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let kv = String::from_utf8_lossy(kv);
            kv.split('=').next().unwrap().to_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["HOME", "LANG", "LC_TIME"]);

    // Its command line: flags only, no URL and nothing from the
    // environment.
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    let args: Vec<String> = cmdline
        .split(|b| *b == 0)
        .skip(1)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    assert!(args.iter().all(|a| a.starts_with("--")), "{args:?}");
    assert!(
        !args
            .iter()
            .any(|a| a.contains("http") || a.contains("secret"))
    );

    // Standard input is the socket, and mpv listens on nothing.
    let fd0 = fs::read_link(format!("/proc/{pid}/fd/0")).unwrap();
    assert!(fd0.to_str().unwrap().starts_with("socket:["), "{fd0:?}");
    let listening = listening_inodes();
    let held = socket_inodes(pid);
    assert!(!held.is_empty());
    assert!(held.is_disjoint(&listening), "mpv listens on a socket");

    // A few flags once more, by hand.
    assert_eq!(
        option(&process, OptionName::new("options/input-ipc-server")),
        Scalar::Text(String::new())
    );
    assert_eq!(
        option(&process, OptionName::new("options/ytdl")),
        Scalar::Bool(false)
    );
    assert_eq!(
        option(&process, OptionName::new("options/wayland-app-id")),
        Scalar::Text(format!("{}-player", domain::product::BINARY))
    );

    // The run folder: private, under the runtime folder, and gone after.
    let run_dir = process.run_dir().unwrap().to_path_buf();
    assert!(run_dir.starts_with(runtime.path()));
    assert_eq!(fs::metadata(&run_dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        option(&process, OptionName::new("options/watch-later-dir")),
        Scalar::Text(run_dir.join("watch-later").to_str().unwrap().to_owned())
    );

    let exit = process.shutdown();
    assert!(exit.clean(), "{exit:?}");
    assert!(!run_dir.exists());
    assert!(!Path::new(&format!("/proc/{pid}")).exists() || is_zombie_free(pid));
    // The reader passed the exit on, last.
    let last = notices.iter().last();
    assert_eq!(last, Some(Notice::Exited(exit)));
    // Nothing was written into the fake home.
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

/// A reused PID is not ours; ours must not be a zombie.
fn is_zombie_free(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| !s.contains(") Z "))
}

#[test]
fn the_users_own_configuration_is_read_only_when_asked_and_never_wins() {
    let Some(binary) = installed() else {
        return;
    };
    let runtime = private_dir();
    let shots = private_dir();
    let home = private_dir();
    let config = home.path().join("config");
    fs::create_dir_all(config.join("mpv")).unwrap();
    let rogue_socket = home.path().join("rogue.sock");
    let rogue_log = home.path().join("rogue.log");
    // `--load-scripts=no` only stops the scripts folder: a script named
    // in mpv.conf loads unless the list itself is cleared.
    let rogue_script = home.path().join("rogue.lua");
    let rogue_mark = home.path().join("rogue.ran");
    fs::write(
        &rogue_script,
        format!(
            "local f = io.open({:?}, \"w\")\nf:write(\"ran\")\nf:close()\n",
            rogue_mark.to_str().unwrap()
        ),
    )
    .unwrap();
    fs::write(
        config.join("mpv").join("mpv.conf"),
        format!(
            "ytdl=yes\n\
             load-scripts=yes\n\
             script={}\n\
             save-position-on-quit=yes\n\
             input-ipc-server={}\n\
             log-file={}\n\
             volume=37\n",
            rogue_script.display(),
            rogue_socket.display(),
            rogue_log.display()
        ),
    )
    .unwrap();
    let env = vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("XDG_CONFIG_HOME", config.to_str().unwrap()),
    ]);

    for own_config in [false, true] {
        let options = LaunchOptions::new(runtime.path(), shots.path())
            .output(Output::Headless)
            .sandbox(player::process::sandbox::for_tests())
            .own_config(own_config)
            .environment(env.clone());
        // `spawn` reads every security flag back: they win either way.
        let (process, _notices) = MpvProcess::spawn(&binary, &options).unwrap();
        let PropertyValue::Number(volume) = process.client().get(Property::Volume, WAIT).unwrap()
        else {
            panic!("no volume");
        };
        // The harmless setting shows whether the file was read.
        assert_eq!(
            (volume - 37.0).abs() < 1e-9,
            own_config,
            "own_config={own_config}"
        );
        assert!(!rogue_socket.exists() && !rogue_log.exists());
        assert_eq!(
            option(&process, OptionName::new("options/scripts")),
            Scalar::List(Vec::new())
        );
        // mpv runs a script's top level before it starts playing, and
        // the read-back came after that.
        assert!(process.shutdown().clean());
        assert!(!rogue_mark.exists(), "own_config={own_config}");
    }
}

#[test]
fn the_log_is_kept_in_the_run_folder_only_when_asked() {
    let Some(binary) = installed() else {
        return;
    };
    let runtime = private_dir();
    let shots = private_dir();
    let options = LaunchOptions::new(runtime.path(), shots.path())
        .output(Output::Headless)
        .sandbox(player::process::sandbox::for_tests())
        .log_file(true)
        .environment(vars(&[]));
    let (process, _notices) = MpvProcess::spawn(&binary, &options).unwrap();
    let run_dir = process.run_dir().unwrap().to_path_buf();
    let deadline = Instant::now() + WAIT;
    while !run_dir.join("mpv.log").exists() {
        assert!(Instant::now() < deadline, "no log");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(process.shutdown().clean());
    assert!(!run_dir.exists());
}

/// A session description that, if any demuxer accepted it, would make
/// mpv open UDP ports on this machine.
const SDP: &str = "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=Example\nc=IN IP4 127.0.0.1\nt=0 0\n\
                   m=audio 47821 RTP/AVP 0\nm=video 47823 RTP/AVP 96\n";

/// One second of silence in Matroska, made by the installed mpv's
/// encoder from a generated source (test media is generated, never
/// shipped).
fn write_mka(binary: &MpvBinary, path: &Path) {
    let status = std::process::Command::new(binary.path())
        .args([
            "--no-config",
            "--terminal=no",
            "av://lavfi:anullsrc=r=8000:cl=mono",
            "--length=1",
            "--of=matroska",
            "--oac=pcm_s16le",
        ])
        .arg(format!("--o={}", path.display()))
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success() && path.exists());
}

fn wait_for(
    notices: &std::sync::mpsc::Receiver<Notice>,
    what: &str,
    want: impl Fn(&Event) -> bool,
) {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match notices.recv_timeout(left) {
            Ok(Notice::Event(e)) if want(&e) => return,
            Ok(_) => {}
            Err(e) => panic!("no {what}: {e}"),
        }
    }
}

/// mpv holds its IPC socket and nothing else that is a socket.
fn only_the_ipc_socket(pid: u32) {
    let held = socket_inodes(pid);
    assert_eq!(held.len(), 1, "mpv holds other sockets: {held:?}");
    let fd0 = fs::read_link(format!("/proc/{pid}/fd/0")).unwrap();
    let inode: u64 = fd0
        .to_str()
        .and_then(|t| t.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok())
        .unwrap();
    assert!(held.contains(&inode));
}

#[test]
fn a_session_description_posing_as_media_opens_no_ports() {
    let Some(binary) = installed() else {
        return;
    };
    let runtime = private_dir();
    let media = private_dir();
    let fake = media.path().join("Example Show - 01.mkv");
    fs::write(&fake, SDP).unwrap();
    let real = media.path().join("Example Show - 02.mka");
    write_mka(&binary, &real);
    // The sandbox grants the media for reading, file by file.
    let canonical = |p: &Path| fs::canonicalize(p).unwrap();
    let options = LaunchOptions::new(runtime.path(), media.path())
        .output(Output::Headless)
        .sandbox(player::process::sandbox::for_tests())
        .environment(vars(&[]))
        .access(Access::new().file(canonical(&fake)).file(canonical(&real)));
    let (process, notices) = MpvProcess::spawn(&binary, &options).unwrap();
    let client = process.client();
    let pid = process.pid();
    let failed = |e: &Event| {
        matches!(
            e,
            Event::EndFile {
                reason: EndReason::Error,
                ..
            }
        )
    };

    // Probed freely, and pinned to the Matroska reader: both fail.
    for demuxers in [Demuxers::default(), Demuxers::MATROSKA, Demuxers::MP4] {
        client
            .run(
                &Command::LoadFile {
                    target: Target::file(&fake).unwrap(),
                    mode: LoadMode::Replace,
                    options: FileOptions {
                        demuxers,
                        ..FileOptions::new(MediaTitle::new("Example Show").unwrap())
                    },
                },
                WAIT,
            )
            .unwrap();
        wait_for(&notices, "end-file with an error", failed);
        only_the_ipc_socket(pid);
    }

    // As an external subtitle or audio track of a real file.
    client
        .run(
            &Command::LoadFile {
                target: Target::file(&real).unwrap(),
                mode: LoadMode::Replace,
                options: FileOptions {
                    demuxers: Demuxers::MATROSKA,
                    ..FileOptions::new(MediaTitle::new("Example Show").unwrap())
                },
            },
            WAIT,
        )
        .unwrap();
    wait_for(&notices, "file-loaded", |e| *e == Event::FileLoaded);
    for sub in [true, false] {
        let target = Target::file(&fake).unwrap();
        let command = if sub {
            Command::SubAdd {
                target,
                flag: AddFlag::Select,
                title: None,
                lang: None,
            }
        } else {
            Command::AudioAdd {
                target,
                flag: AddFlag::Select,
                title: None,
                lang: None,
            }
        };
        assert!(client.run(&command, WAIT).is_err(), "sub={sub}");
        only_the_ipc_socket(pid);
    }
    assert!(process.shutdown().clean());
}
