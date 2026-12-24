// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The process layer against stub binaries (shell scripts that stand in
//! for mpv) and, where it is installed, the real mpv with no window and
//! no sound.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::binary::{check_ancestor, check_owner_and_mode};
use super::*;

const WAIT: Duration = Duration::from_secs(5);

/// Writes an executable `#!/bin/sh` script, and waits until it can be
/// run: another test thread forking at the moment the file was open
/// for writing makes `exec` fail with "text file busy" for a moment.
fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(
        &path,
        format!("#!/bin/sh\n[ -n \"$STUB_PROBE\" ] && exit 0\n{body}\n"),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Process::new(&path).env("STUB_PROBE", "1").status() {
            Ok(_) => return path,
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("stub does not run: {e}"),
        }
    }
    panic!("stub stays busy");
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

fn version_stub(dir: &Path, line: &str) -> PathBuf {
    stub(dir, "mpv", &format!("echo '{line}'"))
}

/// An absolute path to `sleep`, for stubs that must outlive a test step
/// with an empty `PATH`.
fn sleep_bin() -> &'static str {
    ["/usr/bin/sleep", "/bin/sleep"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .expect("sleep is installed")
}

fn mpv_installed() -> Option<MpvBinary> {
    match MpvBinary::find(None) {
        Ok(binary) => Some(binary),
        Err(e) => {
            eprintln!("no usable mpv ({e}); skipped");
            None
        }
    }
}

fn options(runtime: &Path, shots: &Path) -> LaunchOptions {
    LaunchOptions::new(runtime, shots)
        .output(Output::Headless)
        .sandbox(sandbox::for_tests())
        .environment([(OsString::from("HOME"), runtime.as_os_str().to_owned())])
}

fn wait_for_exit(notices: &Receiver<Notice>) -> Exit {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match notices.recv_timeout(left) {
            Ok(Notice::Exited(exit)) => return exit,
            Ok(Notice::Event(_)) => {}
            Err(e) => panic!("no exit notice: {e}"),
        }
    }
}

// Versions.

#[test]
fn versions_are_read_from_the_first_line() {
    let v = |s| Version::parse(s);
    assert_eq!(
        v("mpv v0.42.0 Copyright © 2000-2026 mpv/MPlayer/mplayer2 projects\n built on ..."),
        Some(Version::new(0, 42, 0))
    );
    assert_eq!(v("mpv 0.35.1 Copyright"), Some(Version::new(0, 35, 1)));
    assert_eq!(
        v("mpv v0.42.0-12-gabcdef0 Copyright"),
        Some(Version::new(0, 42, 0))
    );
    assert_eq!(v("mpv v0.43.0-dirty"), Some(Version::new(0, 43, 0)));
    assert_eq!(v("mpv v1.0"), Some(Version::new(1, 0, 0)));
    assert_eq!(v("mpv v65535.0.65535"), Some(Version::new(65535, 0, 65535)));
    assert_eq!(v("mpv v0.042.0"), Some(Version::new(0, 42, 0)));
    for bad in [
        "",
        "mpv",
        "mpv git-2020-01-01",
        "player v0.42.0",
        "mpv v0.42.0.1",
        "mpv v.42.0",
        "mpv v0..0",
        "mpv v99999999.0.0",
        "mpv v000000.42.0",
        "mpv v65536.0.0",
        "\nmpv v0.42.0",
    ] {
        assert_eq!(v(bad), None, "{bad:?}");
    }
    assert!(Version::new(0, 40, 9) < MIN_VERSION);
    assert!(Version::new(0, 41, 0) >= MIN_VERSION);
    assert!(Version::new(1, 0, 0) > MIN_VERSION);
    assert_eq!(MIN_VERSION.to_string(), "0.41.0");
}

// Finding the binary.

#[test]
fn owners_and_modes_are_checked() {
    let me = 1000;
    let ok = |uid, mode| check_owner_and_mode(Checked::Binary, uid, mode, me);
    assert_eq!(ok(0, 0o755), Ok(()));
    assert_eq!(ok(me, 0o700), Ok(()));
    assert_eq!(ok(me, 0o100_755), Ok(()));
    assert_eq!(ok(1001, 0o755), Err(FindError::Owner(Checked::Binary)));
    assert_eq!(ok(0, 0o775), Err(FindError::Writable(Checked::Binary)));
    assert_eq!(ok(0, 0o757), Err(FindError::Writable(Checked::Binary)));
    // `/tmp`: sticky, but anyone may put a file there.
    assert_eq!(
        check_owner_and_mode(Checked::Folder, 0, 0o41_777, me),
        Err(FindError::Writable(Checked::Folder))
    );
}

#[test]
fn a_configured_binary_is_canonical_and_checked() {
    let dir = private_dir();
    let bin = version_stub(dir.path(), "mpv v0.42.0 Copyright");
    let link = dir.path().join("player-link");
    symlink(&bin, &link).unwrap();

    let found = MpvBinary::find_in(Some(&link), None).unwrap();
    assert_eq!(found.path(), fs::canonicalize(&bin).unwrap());
    assert!(found.path().is_absolute());
    assert_eq!(found.version(), Version::new(0, 42, 0));

    assert_eq!(
        MpvBinary::find_in(Some(Path::new("bin/mpv")), None),
        Err(FindError::NotAbsolute)
    );
    assert_eq!(
        MpvBinary::find_in(Some(&dir.path().join("missing")), None),
        Err(FindError::NotFound)
    );
    assert_eq!(
        MpvBinary::find_in(Some(dir.path()), None),
        Err(FindError::NotAFile)
    );
    let plain = dir.path().join("plain");
    fs::write(&plain, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        MpvBinary::find_in(Some(&plain), None),
        Err(FindError::NotExecutable)
    );
}

#[test]
fn a_binary_others_can_change_is_refused() {
    let dir = private_dir();
    let bin = version_stub(dir.path(), "mpv v0.42.0");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(
        MpvBinary::find_in(Some(&bin), None),
        Err(FindError::Writable(Checked::Binary))
    );
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
    let refused = MpvBinary::find_in(Some(&bin), None);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(refused, Err(FindError::Writable(Checked::Folder)));
}

#[test]
fn a_binary_under_a_folder_others_can_change_is_refused() {
    // Anyone who may write to a folder above the binary can rename the
    // binary's folder away and put another in its place, between the
    // check and the start.
    let dir = private_dir();
    let open = dir.path().join("open");
    let inner = open.join("bin");
    fs::create_dir_all(&inner).unwrap();
    let bin = version_stub(&inner, "mpv v0.42.0");
    assert!(MpvBinary::find_in(Some(&bin), None).is_ok());
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
    let refused = MpvBinary::find_in(Some(&bin), None);
    // Sticky, as `/tmp` is: others cannot rename what is ours in it.
    fs::set_permissions(&open, fs::Permissions::from_mode(0o1777)).unwrap();
    let sticky = MpvBinary::find_in(Some(&bin), None);
    fs::set_permissions(&open, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(refused, Err(FindError::Writable(Checked::Ancestor)));
    assert!(sticky.is_ok(), "{sticky:?}");
}

#[test]
fn ancestors_are_checked_for_owner_and_mode() {
    let me = 1000;
    let ok = |uid, mode| check_ancestor(uid, mode, me);
    assert_eq!(ok(0, 0o40_755), Ok(()));
    assert_eq!(ok(me, 0o40_700), Ok(()));
    // `/tmp`, and a store folder its build group may write to.
    assert_eq!(ok(0, 0o41_777), Ok(()));
    assert_eq!(ok(0, 0o41_775), Ok(()));
    assert_eq!(ok(1001, 0o40_755), Err(FindError::Owner(Checked::Ancestor)));
    assert_eq!(ok(0, 0o40_775), Err(FindError::Writable(Checked::Ancestor)));
    assert_eq!(
        ok(me, 0o40_757),
        Err(FindError::Writable(Checked::Ancestor))
    );
}

#[test]
fn a_setuid_or_setgid_binary_is_refused() {
    let dir = private_dir();
    let bin = version_stub(dir.path(), "mpv v0.42.0");
    for mode in [0o4755, 0o2755] {
        fs::set_permissions(&bin, fs::Permissions::from_mode(mode)).unwrap();
        // Some file systems drop the bits silently: then nothing to test.
        if fs::metadata(&bin).unwrap().mode() & 0o6000 == 0 {
            continue;
        }
        assert_eq!(
            MpvBinary::find_in(Some(&bin), None),
            Err(FindError::SetId),
            "{mode:o}"
        );
    }
}

#[test]
fn path_is_searched_once_and_only_its_absolute_entries() {
    let first = private_dir();
    let second = private_dir();
    let relative = private_dir();
    let second_bin = version_stub(second.path(), "mpv v0.42.1");
    // A relative entry is never searched, even when it would match.
    version_stub(relative.path(), "mpv v0.50.0");
    let rel = pathdiff(relative.path());

    let path = std::env::join_paths([
        rel.clone(),
        first.path().to_path_buf(),
        second.path().to_path_buf(),
    ])
    .unwrap();
    let found = MpvBinary::find_in(None, Some(&path)).unwrap();
    assert_eq!(found.path(), fs::canonicalize(&second_bin).unwrap());
    assert_eq!(found.version(), Version::new(0, 42, 1));

    // The first match is the one: a bad one does not fall through.
    let first_bin = version_stub(first.path(), "mpv v0.42.0");
    fs::set_permissions(&first_bin, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        MpvBinary::find_in(None, Some(&path)),
        Err(FindError::Writable(Checked::Binary))
    );
    // An empty configured path means "look it up".
    fs::remove_file(&first_bin).unwrap();
    assert_eq!(
        MpvBinary::find_in(Some(Path::new("")), Some(&path))
            .unwrap()
            .path(),
        fs::canonicalize(&second_bin).unwrap()
    );
    assert_eq!(
        MpvBinary::find_in(None, Some(&std::env::join_paths([rel]).unwrap())),
        Err(FindError::NotFound)
    );
    assert_eq!(MpvBinary::find_in(None, None), Err(FindError::NotFound));
    // The candidate is the file that would be checked, unchecked.
    assert_eq!(MpvBinary::candidate(None, Some(&path)).unwrap(), second_bin);
    assert_eq!(
        MpvBinary::candidate(Some(&first_bin), Some(&path)).unwrap(),
        first_bin,
        "a configured path is taken as it is, even when missing"
    );
    assert_eq!(
        MpvBinary::candidate(Some(Path::new("bin/mpv")), Some(&path)),
        Err(FindError::NotAbsolute)
    );
    assert_eq!(MpvBinary::candidate(None, None), Err(FindError::NotFound));

    // A folder or a file without an execute bit named `mpv` is passed
    // over, not checked.
    let folder = private_dir();
    fs::create_dir(folder.path().join("mpv")).unwrap();
    let plain = private_dir();
    fs::write(plain.path().join("mpv"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(plain.path().join("mpv"), fs::Permissions::from_mode(0o644)).unwrap();
    let path = std::env::join_paths([folder.path(), plain.path(), second.path()]).unwrap();
    assert_eq!(
        MpvBinary::find_in(None, Some(&path)).unwrap().path(),
        fs::canonicalize(&second_bin).unwrap()
    );
}

/// `dir` relative to the current folder, as `..` steps from it.
fn pathdiff(dir: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let ups = cwd.components().count() - 1;
    let mut rel = PathBuf::new();
    for _ in 0..ups {
        rel.push("..");
    }
    rel.join(dir.strip_prefix("/").unwrap())
}

#[test]
fn an_old_or_unreadable_version_is_refused() {
    let dir = private_dir();
    let old = version_stub(dir.path(), "mpv v0.40.2 Copyright");
    assert_eq!(
        MpvBinary::find_in(Some(&old), None),
        Err(FindError::TooOld(Version::new(0, 40, 2)))
    );
    let odd = stub(dir.path(), "odd", "echo 'something else'");
    assert_eq!(
        MpvBinary::find_in(Some(&odd), None),
        Err(FindError::NoVersion)
    );
    let failing = stub(dir.path(), "failing", "echo 'mpv v0.42.0'; exit 1");
    assert_eq!(
        MpvBinary::find_in(Some(&failing), None),
        Err(FindError::NoVersion)
    );
    let started = Instant::now();
    let hanging = stub(dir.path(), "hanging", &format!("exec {} 30", sleep_bin()));
    assert_eq!(
        MpvBinary::find_in(Some(&hanging), None),
        Err(FindError::NoVersion)
    );
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// An mpv slow to answer, as on a loaded machine, is still read: the
/// check waits well past the few seconds it once did.
#[test]
fn a_slow_version_is_still_read() {
    let dir = private_dir();
    let slow = stub(
        dir.path(),
        "mpv",
        &format!("{} 4\necho 'mpv v0.42.0 Copyright'", sleep_bin()),
    );
    assert_eq!(
        MpvBinary::find_in(Some(&slow), None).map(|b| b.version()),
        Ok(Version::new(0, 42, 0))
    );
}

#[test]
fn the_version_probe_gets_an_empty_environment() {
    let dir = private_dir();
    let out = dir.path().join("probe-env");
    let bin = stub(
        dir.path(),
        "mpv",
        &format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'; \
             [ -z \"$HOME$LANG$USER\" ] && echo 'mpv v0.42.0'",
            out.display()
        ),
    );
    MpvBinary::find_in(Some(&bin), None).unwrap();
    assert_eq!(fs::read_to_string(out).unwrap(), "--no-config\n--version\n");
}

// The environment.

#[test]
fn only_allowed_variables_pass() {
    let vars = [
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "HOME",
        "LANG",
        "LC_ALL",
        "LC_MESSAGES",
        "PULSE_SERVER",
        "PIPEWIRE_REMOTE",
        "__GLX_VENDOR_LIBRARY_NAME",
        "__EGL_VENDOR_LIBRARY_FILENAMES",
        "LIBVA_DRIVER_NAME",
        "VDPAU_DRIVER",
        "MESA_LOADER_DRIVER_OVERRIDE",
        // Refused:
        "MPV_HOME",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "http_proxy",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "no_proxy",
        "PATH",
        "DBUS_SESSION_BUS_ADDRESS",
        "LIBVA_DRIVERS_PATH",
        "LIBGL_DRIVERS_PATH",
        "GST_PLUGIN_PATH",
        "VK_LAYER_PATH",
        "VK_INSTANCE_LAYERS",
        "LC_",
        "LC_all",
        "MESA_",
        "XLC_ALL",
        "SSH_AUTH_SOCK",
        "NIMBUS_SECRET",
    ];
    let mut input: Vec<(OsString, OsString)> = vars
        .iter()
        .map(|n| (OsString::from(n), OsString::from("example")))
        .collect();
    {
        use std::os::unix::ffi::OsStringExt;
        input.push((OsString::from_vec(b"LC_\xff".to_vec()), "x".into()));
    }
    let passed: Vec<String> = env::allowed(input)
        .into_iter()
        .map(|(n, _)| n.into_string().unwrap())
        .collect();
    assert_eq!(passed, vars[..13]);
    for never in ["MPV_HOME", "PATH"] {
        assert!(!env::ALLOWED.contains(&never));
    }
    for name in env::ALLOWED {
        assert!(!name.starts_with("LD_") && !name.to_lowercase().contains("proxy"));
    }
}

// The run folder.

#[test]
fn the_run_folder_is_private_and_removed() {
    let runtime = private_dir();
    let dir = RunDir::create(runtime.path()).unwrap();
    let path = dir.path().to_path_buf();
    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().mode() & 0o777;
    let product = runtime.path().join(domain::product::BINARY);
    assert_eq!(path.parent().unwrap(), product.join("player"));
    for p in [&product, &product.join("player"), &path] {
        assert_eq!(mode(p), 0o700, "{}", p.display());
    }
    let name = path.file_name().unwrap().to_str().unwrap();
    assert_eq!(name.len(), 32);
    assert!(name.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(mode(&dir.config_dir()), 0o700);
    assert_eq!(mode(&dir.watch_later_dir()), 0o700);
    assert_eq!(fs::read_dir(dir.config_dir()).unwrap().count(), 0);

    let other = RunDir::create(runtime.path()).unwrap();
    assert_ne!(other.path(), path);

    fs::write(dir.watch_later_dir().join("entry"), "start=1").unwrap();
    symlink(runtime.path(), dir.path().join("link")).unwrap();
    drop(dir);
    assert!(!path.exists());
    // The link was removed, not followed.
    assert!(runtime.path().exists() && other.path().exists());
}

#[test]
fn run_folder_parents_are_checked() {
    let runtime = private_dir();
    let product = runtime.path().join(domain::product::BINARY);
    // A folder already there with a wider mode is narrowed.
    fs::create_dir(&product).unwrap();
    fs::set_permissions(&product, fs::Permissions::from_mode(0o755)).unwrap();
    let dir = RunDir::create(runtime.path()).unwrap();
    assert_eq!(fs::metadata(&product).unwrap().mode() & 0o777, 0o700);
    drop(dir);

    // A link in its place is refused.
    let elsewhere = private_dir();
    fs::remove_dir_all(&product).unwrap();
    symlink(elsewhere.path(), &product).unwrap();
    assert!(RunDir::create(runtime.path()).is_err());
    fs::remove_file(&product).unwrap();

    // A runtime folder others can enter is refused, never changed.
    fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(RunDir::create(runtime.path()).is_err());
    assert_eq!(fs::metadata(runtime.path()).unwrap().mode() & 0o777, 0o755);
    fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(RunDir::create(Path::new("relative")).is_err());
}

// Flags.

#[test]
fn the_command_line_holds_every_security_flag_and_nothing_secret() {
    let runtime = private_dir();
    let dir = RunDir::create(runtime.path()).unwrap();
    let plan = |own_config, output, log_file| flags::Plan {
        run_dir: &dir,
        screenshot_dir: "/home/someone/Pictures",
        own_config,
        hwdec: !own_config,
        output,
        log_file,
    };
    let args = flags::args(&plan(false, Output::Window, false));
    for want in [
        "--config=no",
        "--load-scripts=no",
        "--ytdl=no",
        "--access-references=no",
        "--load-auto-profiles=no",
        "--load-console=no",
        "--load-select=no",
        "--load-context-menu=no",
        "--load-commands=no",
        "--sub-auto=no",
        "--audio-file-auto=no",
        "--cover-art-auto=no",
        "--autoload-files=no",
        "--save-position-on-quit=no",
        "--cache-on-disk=no",
        "--input-ipc-server=",
        "--input-ipc-client=fd://0",
        "--idle=yes",
        "--keep-open=yes",
        "--reset-on-next-file=aid,sid,sub-delay,sub-visibility",
        "--hwdec=auto-safe",
        "--terminal=no",
        "--log-file=",
        "--screenshot-dir=/home/someone/Pictures",
        "--screenshot-template=nimbus-%tY%tm%td-%tH%tM%tS",
        "--demuxer-lavf-o=format_whitelist=[mov,matroska,ass,srt,webvtt]",
    ] {
        assert!(args.iter().any(|a| a == want), "{want} missing: {args:?}");
    }
    let app_id = format!("--wayland-app-id={}-player", domain::product::BINARY);
    assert!(args.contains(&app_id));
    let config_dir = format!("--config-dir={}", dir.config_dir().display());
    let watch_later = format!("--watch-later-dir={}", dir.watch_later_dir().display());
    assert!(args.contains(&config_dir) && args.contains(&watch_later));
    let history = dir.path().join("watch-history.jsonl");
    assert!(args.contains(&format!("--watch-history-path={}", history.display())));
    assert!(
        !args
            .iter()
            .any(|a| a.contains("://") && a != "--input-ipc-client=fd://0")
    );
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("--vo") || a.starts_with("--ao"))
    );
    // Every flag is one argument, and every security flag is read back.
    assert!(
        args.iter()
            .all(|a| a.starts_with("--") && (a.contains('=') || a == "--scripts-clr"))
    );
    assert!(args.contains(&"--scripts-clr".to_owned()));
    assert!(!args.iter().any(|a| a.starts_with("--demuxer-lavf-format")));
    let checks = flags::security_flags(&plan(false, Output::Window, false));
    assert_eq!(checks.len(), args.len());

    let own = flags::args(&plan(true, Output::Headless, true));
    assert!(!own.iter().any(|a| a.starts_with("--config")));
    assert!(own.contains(&"--vo=null".to_owned()) && own.contains(&"--ao=null".to_owned()));
    assert!(own.contains(&format!("--log-file={}", dir.log_file().display())));
    assert!(own.contains(&"--load-scripts=no".to_owned()));
    assert!(own.contains(&"--scripts-clr".to_owned()));
    // Hardware decoding off is read back as off.
    assert!(own.contains(&"--hwdec=no".to_owned()));
    assert!(!own.contains(&"--hwdec=auto-safe".to_owned()));
    let software = flags::security_flags(&plan(true, Output::Headless, true));
    let hwdec = software
        .iter()
        .find(|f| f.name.as_str() == "options/hwdec")
        .unwrap();
    assert!(matches!(&hwdec.expect, crate::ipc::Scalar::List(v) if v == &["no"]));
}

// The read-back, against a scripted peer.

/// Answers each `get_property` with what `answer` returns for the name.
fn scripted_peer(answer: impl Fn(&str) -> Value + Send + 'static) -> Client {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (client, event_loop) = connect(ours.try_clone().unwrap(), ours);
    std::thread::spawn(move || event_loop.run(|_| {}));
    std::thread::spawn(move || {
        let mut out = theirs.try_clone().unwrap();
        for line in BufReader::new(theirs).lines() {
            let Ok(line) = line else { return };
            let request: Value = serde_json::from_str(&line).unwrap();
            let name = request["command"][1]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let reply = json!({
                "request_id": request["request_id"],
                "error": "success",
                "data": answer(&name),
            });
            let _ = writeln!(out, "{reply}");
        }
    });
    client
}

#[test]
fn a_flag_that_did_not_take_refuses_the_process() {
    let runtime = private_dir();
    let dir = RunDir::create(runtime.path()).unwrap();
    let plan = flags::Plan {
        run_dir: &dir,
        screenshot_dir: "/home/someone/Pictures",
        own_config: false,
        hwdec: true,
        output: Output::Headless,
        log_file: false,
    };
    let checks = flags::security_flags(&plan);
    let honest: Vec<(String, Value)> = checks
        .iter()
        .map(|f| {
            let value = match &f.expect {
                ipc::Scalar::Bool(b) => json!(b),
                ipc::Scalar::Text(t) => json!(t),
                ipc::Scalar::Pairs(p) => {
                    Value::Object(p.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
                }
                ipc::Scalar::List(l) => json!(l),
                other => panic!("unexpected {other:?}"),
            };
            (f.name.as_str().to_owned(), value)
        })
        .collect();
    let answers = honest.clone();
    let client = scripted_peer(move |name| {
        answers
            .iter()
            .find(|(n, _)| n == name)
            .map_or(Value::Null, |(_, v)| v.clone())
    });
    assert!(verify(&client, &checks).is_ok());

    for (flag, wrong) in [
        ("options/ytdl", json!(true)),
        ("options/input-ipc-server", json!("/tmp/mpv.sock")),
        ("options/config", json!("yes")),
        ("options/watch-later-dir", Value::Null),
        ("options/demuxer-lavf-o", json!({})),
        ("options/scripts", json!(["/home/someone/rogue.lua"])),
        ("options/hwdec", json!(["auto"])),
        (
            "options/demuxer-lavf-o",
            json!({"format_whitelist": "mov,matroska,sdp"}),
        ),
    ] {
        let answers = honest.clone();
        let client = scripted_peer(move |name| {
            if name == flag {
                return wrong.clone();
            }
            answers
                .iter()
                .find(|(n, _)| n == name)
                .map_or(Value::Null, |(_, v)| v.clone())
        });
        match verify(&client, &checks) {
            Err(SpawnError::FlagNotApplied(name)) => assert_eq!(name, flag),
            other => panic!("{flag}: {other:?}"),
        }
    }
}

// Stub processes.

/// This process's descriptors above 2 without close-on-exec.
fn inheritable_fds() -> Vec<u32> {
    // `O_CLOEXEC` as `/proc/<pid>/fdinfo` shows it, in octal.
    const CLOEXEC: u32 = 0o2_000_000;
    fs::read_dir("/proc/self/fdinfo")
        .unwrap()
        .filter_map(|e| {
            let e = e.ok()?;
            let fd: u32 = e.file_name().to_str()?.parse().ok()?;
            let info = fs::read_to_string(e.path()).ok()?;
            let flags = info.lines().find_map(|l| l.strip_prefix("flags:"))?;
            let flags = u32::from_str_radix(flags.trim(), 8).ok()?;
            (fd > 2 && flags & CLOEXEC == 0).then_some(fd)
        })
        .collect()
}

#[test]
fn the_child_gets_the_socket_the_allowlist_and_the_flags() {
    let dir = private_dir();
    let runtime = private_dir();
    let bin = stub(
        dir.path(),
        "mpv",
        &format!(
            "exec > dump\n\
             export -p\n\
             echo ARGS\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\"; done\n\
             echo FDS\n\
             for f in /proc/$$/fd/*; do echo \"${{f##*/}}\"; done\n\
             [ -S /proc/$$/fd/0 ] && echo STDIN-IS-SOCKET\n\
             echo CWD \"$(pwd)\"\n\
             echo END\n\
             exec {sleep} 30 > /dev/null",
            sleep = sleep_bin(),
        ),
    );
    let env: Vec<(OsString, OsString)> = [
        ("HOME", "/home/someone"),
        ("LANG", "en_US.UTF-8"),
        ("LC_TIME", "C"),
        ("MPV_HOME", "/home/someone/other-mpv"),
        ("LD_LIBRARY_PATH", "/nonexistent"),
        ("http_proxy", "http://proxy.example.test:3128"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent"),
        ("NIMBUS_TOKEN", "example-secret"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .collect();
    let shots = dir.path().join("shots");
    fs::create_dir(&shots).unwrap();
    let options = LaunchOptions::new(runtime.path(), &shots)
        .environment(env)
        .sandbox(sandbox::for_tests());
    let inherited = inheritable_fds();
    let (process, _notices, _checks) = MpvProcess::start(&bin, &options).unwrap();
    let run_dir = process.run_dir().unwrap().to_path_buf();
    // In the run folder: the one place a sandboxed stub may write.
    let out = run_dir.join("dump");

    let deadline = Instant::now() + WAIT;
    let dump = loop {
        let text = fs::read_to_string(&out).unwrap_or_default();
        if text.contains("END") {
            break text;
        }
        assert!(Instant::now() < deadline, "the stub wrote no dump");
        std::thread::sleep(Duration::from_millis(10));
    };
    let (env_part, rest) = dump.split_once("ARGS\n").unwrap();
    let (args_part, rest) = rest.split_once("FDS\n").unwrap();

    // The shell adds a few of its own; everything else must be ours.
    let shell_own = ["PWD", "OLDPWD", "SHLVL", "_"];
    let names: Vec<&str> = env_part
        .lines()
        .filter_map(|l| l.strip_prefix("export ").or(l.strip_prefix("declare -x ")))
        .map(|l| l.split('=').next().unwrap())
        .filter(|n| !shell_own.contains(n))
        .collect();
    assert_eq!(names.len(), 3, "{env_part}");
    for want in ["HOME", "LANG", "LC_TIME"] {
        assert!(names.contains(&want), "{want} missing: {env_part}");
    }
    assert!(!dump.contains("example-secret") && !dump.contains("proxy.example.test"));

    let args: Vec<&str> = args_part.lines().collect();
    assert!(args.contains(&"--input-ipc-client=fd://0"));
    assert!(args.contains(&"--config=no"));
    assert!(args.iter().all(|a| a.starts_with("--")));

    // Standard input is the socket; the shell's own descriptors aside
    // (the script it reads, and the one `$(...)` and the glob use),
    // nothing of the test process reached the child.
    assert!(rest.contains("STDIN-IS-SOCKET"), "{rest}");
    let (fds, rest) = rest.split_once("STDIN-IS-SOCKET").unwrap();
    // The glob lists them as text: 10 comes before 2.
    let mut fds: Vec<u32> = fds.lines().filter_map(|l| l.parse().ok()).collect();
    fds.sort_unstable();
    assert!(fds.starts_with(&[0, 1, 2]), "{fds:?}");
    // What the test process itself was handed without close-on-exec
    // (a jobserver pipe under cargo, a shell's redirections) passes on:
    // closing it needs `unsafe` code. Nothing it opened does.
    let fds: Vec<u32> = fds
        .into_iter()
        .filter(|fd| *fd <= 2 || !inherited.contains(fd))
        .collect();
    assert!(fds.len() <= 5, "{fds:?}");
    assert!(
        rest.contains(&format!("CWD {}", run_dir.display())),
        "{rest}"
    );

    // It ignores `quit` and the socket closing: killed after the grace.
    let started = Instant::now();
    let exit = process.shutdown();
    let took = started.elapsed();
    assert!(exit.killed, "{exit:?}");
    assert_eq!(exit.signal(), Some(9));
    assert!(took >= QUIT_GRACE && took < QUIT_GRACE * 3, "{took:?}");
    assert!(!run_dir.exists());
}

#[test]
fn an_exit_is_reported_and_the_run_folder_removed() {
    let dir = private_dir();
    let runtime = private_dir();
    let bin = stub(dir.path(), "mpv", "exit 3");
    let options = options(runtime.path(), dir.path());
    let (process, notices, _) = MpvProcess::start(&bin, &options).unwrap();
    let exit = wait_for_exit(&notices);
    assert!(!exit.killed);
    assert_eq!(exit.status.code(), Some(3));
    assert!(!exit.clean());
    assert_eq!(process.exit(), Some(exit));
    assert!(process.client().is_closed());
    let run_dir = process.run_dir().unwrap().to_path_buf();
    assert_eq!(process.shutdown(), exit);
    assert!(!run_dir.exists());
}

#[test]
fn a_process_that_drops_its_socket_is_killed() {
    let dir = private_dir();
    let runtime = private_dir();
    let bin = stub(
        dir.path(),
        "mpv",
        &format!("exec 0<&-\nexec {} 30", sleep_bin()),
    );
    let options = options(runtime.path(), dir.path());
    let (process, notices, _) = MpvProcess::start(&bin, &options).unwrap();
    let started = Instant::now();
    let exit = wait_for_exit(&notices);
    assert!(exit.killed && started.elapsed() + Duration::from_millis(500) >= QUIT_GRACE);
    drop(process);
}

#[test]
fn a_dropped_process_is_stopped_and_reaped() {
    let dir = private_dir();
    let runtime = private_dir();
    // Ignores `quit` and the socket closing.
    let bin = stub(
        dir.path(),
        "mpv",
        &format!("trap '' TERM\nexec {} 30 < /dev/null", sleep_bin()),
    );
    let (process, notices, _checks) =
        MpvProcess::start(&bin, &options(runtime.path(), runtime.path())).unwrap();
    let pid = process.pid();
    let run_dir = process.run_dir().unwrap().to_path_buf();
    drop(process);
    // Killed and waited for: no process, not even a zombie.
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    assert!(!run_dir.exists());
    let exit = wait_for_exit(&notices);
    assert!(exit.killed && exit.signal() == Some(9), "{exit:?}");
}

#[test]
fn a_full_queue_drops_and_counts() {
    let dir = private_dir();
    let runtime = private_dir();
    let extra = 76;
    // Writes events into its socket, then exits.
    let bin = stub(
        dir.path(),
        "mpv",
        &format!(
            "i=0\nwhile [ $i -lt {} ]; do echo '{{\"event\":\"idle\"}}'; i=$((i+1)); done >&0",
            EVENT_QUEUE + extra
        ),
    );
    let (process, notices, _checks) =
        MpvProcess::start(&bin, &options(runtime.path(), runtime.path())).unwrap();
    let deadline = Instant::now() + WAIT;
    while process.exit().is_none() || process.reader.as_ref().is_some_and(|r| !r.is_finished()) {
        assert!(Instant::now() < deadline, "the stub did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
    // The events past the queue, and the exit notice after them.
    assert_eq!(process.dropped_events(), extra as u64 + 1);
    assert_eq!(notices.try_iter().count(), EVENT_QUEUE);
    assert!(process.exit().is_some());
}

#[test]
fn folders_must_be_absolute_utf8() {
    let dir = private_dir();
    let bin = stub(dir.path(), "mpv", "exit 0");
    for (runtime, shots) in [
        (PathBuf::from("relative"), dir.path().to_path_buf()),
        (dir.path().to_path_buf(), PathBuf::from("shots")),
        (dir.path().to_path_buf(), dir.path().join("a\nb")),
    ] {
        let options = options(&runtime, &shots);
        assert!(matches!(
            MpvProcess::start(&bin, &options),
            Err(SpawnError::BadFolder(_))
        ));
    }
    // At most 1 KiB.
    let longest = format!("/{}", "a".repeat(1023));
    assert!(utf8_folder(Path::new(&longest), "screenshot").is_ok());
    let longer = format!("{longest}a");
    assert!(matches!(
        utf8_folder(Path::new(&longer), "screenshot"),
        Err(SpawnError::BadFolder("screenshot"))
    ));
}

// The real mpv.

#[test]
fn real_mpv_quits_when_its_socket_closes() {
    let Some(binary) = mpv_installed() else {
        return;
    };
    let runtime = private_dir();
    let shots = private_dir();
    let (process, notices) =
        MpvProcess::spawn(&binary, &options(runtime.path(), shots.path())).unwrap();
    // As if Nimbus had crashed: the socket closes, no `quit` is sent.
    process.socket.shutdown(std::net::Shutdown::Both).unwrap();
    let exit = wait_for_exit(&notices);
    assert!(exit.clean(), "{exit:?}");
    drop(process);
}

#[test]
fn bubblewraps_signal_codes_become_mpvs_signals() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    let exited = |code: i32| ExitStatus::from_raw(code << 8);
    // SIGKILL through bubblewrap: exit code 137.
    assert_eq!(unwrap_status(exited(137), true).into_raw(), 9);
    assert_eq!(unwrap_status(exited(129), true).signal(), Some(1));
    // mpv's own codes, and anything outside 129..=192, stay as they are.
    for code in [0, 1, 4, 128, 193, 255] {
        assert_eq!(unwrap_status(exited(code), true).code(), Some(code));
    }
    // Not through bubblewrap, 137 is mpv's own exit code.
    assert_eq!(unwrap_status(exited(137), false).code(), Some(137));
    let killed = ExitStatus::from_raw(9);
    assert_eq!(unwrap_status(killed, true).signal(), Some(9));
}
