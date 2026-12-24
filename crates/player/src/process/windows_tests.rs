// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Windows process layer on a real Windows (CI's windows job): the
//! binary checks against folders whose access lists `icacls` widens, the
//! environment, the run folder, the IPC over the private pipe, and the
//! job. There is no mpv on the runner, so mpv's own side is a scripted
//! peer, and system programs stand in for the process.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::time::Duration;

use serde_json::{Value, json};

use super::binary::check_binary;
use super::*;

const WAIT: Duration = Duration::from_secs(5);

fn system32(program: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot is set");
    Path::new(&root).join("System32").join(program)
}

/// A temporary folder under this user's own temporary folder, whose
/// access list it inherits (this user, `SYSTEM`, Administrators).
fn private_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("nimbus-")
        .tempdir()
        .unwrap()
}

/// Lets Everyone (`S-1-1-0`) do `rights` on `path`, through `icacls`.
fn grant_everyone(path: &Path, rights: &str) {
    let status = Process::new(system32("icacls.exe"))
        .arg(path)
        .args(["/grant", &format!("*S-1-1-0:{rights}")])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "icacls failed");
}

fn exe_in(dir: &Path) -> PathBuf {
    let path = dir.join("mpv.exe");
    std::fs::copy(system32("PING.EXE"), &path).unwrap();
    std::fs::canonicalize(path).unwrap()
}

#[test]
fn a_system_binary_passes_the_checks() {
    let path = std::fs::canonicalize(system32("PING.EXE")).unwrap();
    assert_eq!(check_binary(&path), Ok(()));
}

#[test]
fn a_users_own_binary_passes_the_checks() {
    let dir = private_dir();
    assert_eq!(check_binary(&exe_in(dir.path())), Ok(()));
}

#[test]
fn a_binary_everyone_may_change_is_refused() {
    let dir = private_dir();
    let exe = exe_in(dir.path());
    grant_everyone(&exe, "(M)");
    assert_eq!(
        check_binary(&exe),
        Err(FindError::Writable(Checked::Binary))
    );
}

#[test]
fn a_folder_everyone_may_add_to_is_refused() {
    // Anyone who may add a file there could plant a DLL mpv.exe loads.
    let dir = private_dir();
    let exe = exe_in(dir.path());
    grant_everyone(dir.path(), "(WD)");
    assert_eq!(
        check_binary(&exe),
        Err(FindError::Writable(Checked::Folder))
    );
}

#[test]
fn a_folder_above_everyone_may_rename_is_refused() {
    let dir = private_dir();
    let inner = dir.path().join("mpv");
    std::fs::create_dir(&inner).unwrap();
    let exe = exe_in(&inner);
    grant_everyone(dir.path(), "(DE)");
    assert_eq!(
        check_binary(&exe),
        Err(FindError::Writable(Checked::Ancestor))
    );
}

#[test]
fn only_an_exe_is_a_binary() {
    let dir = private_dir();
    let script = dir.path().join("mpv.bat");
    std::fs::write(&script, "@echo mpv v0.42.0").unwrap();
    let script = std::fs::canonicalize(script).unwrap();
    assert_eq!(check_binary(&script), Err(FindError::NotExecutable));
}

#[test]
fn the_bundled_binary_comes_before_path_and_after_the_configured_one() {
    let bundled = private_dir();
    let on_path = private_dir();
    let configured = private_dir();
    let bundled_exe = exe_in(bundled.path());
    exe_in(on_path.path());
    let configured_exe = exe_in(configured.path());
    let search = std::env::join_paths([on_path.path()]).unwrap();
    let found = MpvBinary::candidate_with(None, Some(bundled.path()), Some(&search)).unwrap();
    assert_eq!(std::fs::canonicalize(found).unwrap(), bundled_exe);
    let found =
        MpvBinary::candidate_with(Some(&configured_exe), Some(bundled.path()), Some(&search))
            .unwrap();
    assert_eq!(found, configured_exe);
    let empty = private_dir();
    let found = MpvBinary::candidate_with(None, Some(empty.path()), Some(&search)).unwrap();
    assert_eq!(found, on_path.path().join("mpv.exe"));
}

#[test]
fn a_binary_without_a_version_is_refused() {
    // ping.exe passes the checks but prints no mpv version.
    let dir = private_dir();
    let exe = exe_in(dir.path());
    assert_eq!(
        MpvBinary::find_with(Some(&exe), None, None),
        Err(FindError::NoVersion)
    );
}

#[test]
fn only_allowed_variables_pass_whatever_their_case() {
    let dir = private_dir();
    let run_dir = run_dir::RunDir::create(dir.path()).unwrap();
    let vars = [
        ("SYSTEMROOT", r"C:\Windows"),
        ("windir", r"C:\Windows"),
        ("LocalAppData", r"C:\Users\u\AppData\Local"),
        ("PATH", r"C:\Windows"),
        ("Path", r"C:\Windows"),
        ("MPV_HOME", r"C:\x"),
        ("_started_from_console", "yes"),
        ("http_proxy", "http://127.0.0.1:1"),
        ("TEMP", r"C:\elsewhere"),
        ("NIMBUS_TOKEN", "secret"),
    ]
    .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let passed = windows::environment(vars, &run_dir);
    let names: Vec<_> = passed
        .iter()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        ["SYSTEMROOT", "windir", "LocalAppData", "TEMP", "TMP"]
    );
    let temp = run_dir.temp_dir().into_os_string();
    assert_eq!(passed[3].1, temp);
    assert_eq!(passed[4].1, temp);
}

#[test]
fn the_run_folder_is_made_checked_and_removed() {
    let dir = private_dir();
    let run_dir = run_dir::RunDir::create(dir.path()).unwrap();
    let path = run_dir.path().to_path_buf();
    assert!(path.starts_with(dir.path().join(domain::product::BINARY).join("player")));
    for sub in [
        run_dir.config_dir(),
        run_dir.watch_later_dir(),
        run_dir.temp_dir(),
    ] {
        assert!(sub.is_dir(), "{}", sub.display());
    }
    drop(run_dir);
    assert!(!path.exists());
}

#[test]
fn a_run_folder_others_may_open_is_refused() {
    let dir = private_dir();
    grant_everyone(dir.path(), "(OI)(CI)(RX)");
    let error = run_dir::RunDir::create(dir.path()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn the_command_line_has_no_wayland_flag_and_the_inherited_pipe() {
    let dir = private_dir();
    let run_dir = run_dir::RunDir::create(dir.path()).unwrap();
    let plan = flags::Plan {
        run_dir: &run_dir,
        screenshot_dir: r"C:\shots",
        own_config: false,
        hwdec: true,
        output: Output::Headless,
        log_file: false,
    };
    let args = flags::args(&plan);
    assert!(args.iter().all(|a| !a.contains("wayland")), "{args:?}");
    assert!(args.contains(&"--input-ipc-client=fd://0".to_owned()));
}

/// A scripted mpv on the other end of a private pipe: it answers every
/// `get_property` with `answer`, and sends an event before each reply,
/// so the client's reader and writer run at the same time.
fn scripted_peer(answer: Value) -> (Client, std::thread::JoinHandle<()>) {
    let name = format!("nimbus-test-{}", run_dir::random_name().unwrap());
    let (ours, theirs) = winsys::Pipe::pair(&name).unwrap();
    let mut peer = winsys::Pipe::from_handle(theirs).unwrap();
    let reader = ours.try_clone().unwrap();
    let writer = ours.try_clone().unwrap();
    let (client, event_loop) = connect(reader, writer);
    std::thread::spawn(move || {
        let _ = event_loop.run(|_| {});
    });
    let thread = std::thread::spawn(move || {
        let lines = BufReader::new(peer.try_clone().unwrap());
        for line in lines.lines() {
            let Ok(line) = line else { break };
            let request: Value = serde_json::from_str(&line).unwrap();
            let id = request["request_id"].clone();
            let event = json!({"event": "idle"});
            let reply = json!({"request_id": id, "error": "success", "data": answer});
            if writeln!(peer, "{event}\n{reply}").is_err() {
                break;
            }
        }
    });
    (client, thread)
}

#[test]
fn ipc_runs_over_the_private_pipe() {
    let (client, _peer) = scripted_peer(json!(true));
    for _ in 0..20 {
        let value = client.get(Property::Pause, WAIT).unwrap();
        assert_eq!(value, PropertyValue::Flag(true));
    }
}

/// A process that runs for a while and ignores everything: a minute of
/// ping, started as `program` would be by the reaper's owner.
fn long_child() -> std::process::Child {
    Process::new(system32("PING.EXE"))
        .args(["-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_process_that_does_not_quit_is_terminated_with_its_job() {
    let job = winsys::Job::new().unwrap();
    let child = long_child();
    job.assign(&child).unwrap();
    let reaper = Reaper::new(child, job);
    let started = std::time::Instant::now();
    let exit = reaper.reap(Duration::from_millis(200));
    assert!(exit.killed);
    assert_eq!(
        exit.status.code(),
        Some(i32::try_from(windows::KILLED).unwrap())
    );
    assert_eq!(exit.signal(), None);
    assert!(started.elapsed() < WAIT);
}

#[test]
fn a_process_that_exits_is_reported_and_its_run_folder_removed() {
    // ping.exe refuses mpv's flags and exits at once: the reader sees the
    // pipe break, reaps it, and the run folder goes with the process.
    let runtime = private_dir();
    let shots = private_dir();
    let options = LaunchOptions::new(runtime.path(), shots.path()).output(Output::Headless);
    let (process, notices, _) = MpvProcess::start(&system32("PING.EXE"), &options).unwrap();
    let run_dir = process.run_dir().unwrap().to_path_buf();
    let exit = loop {
        match notices.recv_timeout(WAIT).expect("no exit notice") {
            Notice::Exited(exit) => break exit,
            Notice::Event(_) => {}
        }
    };
    assert!(!exit.killed);
    assert!(!exit.status.success());
    let _ = process.shutdown();
    assert!(!run_dir.exists());
}
