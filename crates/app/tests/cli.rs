// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The binary's print-and-exit flags, run as a user would run them.
//!
//! The child gets an empty environment with a temporary home and runtime
//! folder, and no display or session bus: even a build that started the
//! app instead of printing could open no window and reach no running
//! instance.

use std::{
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

/// Runs the app binary with `arg` in a bare environment under `home`,
/// killing it (by its own PID) after 30 s.
fn run(arg: &str, home: &Path) -> Output {
    let runtime = home.join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_nimbus"))
        .arg(arg)
        .env_clear()
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("nimbus {arg} did not exit");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// Every path under `dir`, the runtime folder the test made excluded.
fn created(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "run")
        .collect()
}

#[test]
fn version_prints_and_exits_without_touching_anything() {
    let home = tempfile::tempdir().unwrap();
    for arg in ["--version", "-V"] {
        let out = run(arg, home.path());
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        let line = format!("{} {}", domain::product::NAME, env!("CARGO_PKG_VERSION"));
        assert!(
            stdout.starts_with(&line) && stdout.ends_with('\n') && stdout.lines().count() == 1,
            "{stdout:?}"
        );
        assert!(
            out.stderr.is_empty(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(
        created(home.path()).is_empty(),
        "{:?}",
        created(home.path())
    );
    assert!(created(&home.path().join("run")).is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn help_names_the_log_folder_and_exits_without_making_it() {
    let home = tempfile::tempdir().unwrap();
    let out = run("--help", home.path());
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let logs = home
        .path()
        .join(".local/state")
        .join(domain::product::BINARY)
        .join("logs");
    assert!(
        stdout.contains(&format!("Log files: {}", logs.display())),
        "{stdout}"
    );
    assert!(
        created(home.path()).is_empty(),
        "{:?}",
        created(home.path())
    );
}
