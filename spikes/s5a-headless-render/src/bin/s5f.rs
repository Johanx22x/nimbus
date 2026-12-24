// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5f: Teno's mpv flag set and JSON IPC, through libmpv.
//!
//! `crates/player/src/process/flags.rs` is compiled in unchanged (through
//! `#[path]`, with small stand-ins for the two items it takes from its
//! parent module), so the flags tested are exactly the app's. Each flag
//! is set with `mpv_set_option_string` before `mpv_initialize`, and read
//! back the way `MpvProcess::spawn` reads it: `player::ipc::Client::get`
//! over a socketpair whose other end libmpv took as
//! `input-ipc-client=fd://N`.
//!
//! Usage: s5f MEDIA_FILE

#[path = "../ffi.rs"]
#[allow(unused)]
mod ffi;

/// What `flags.rs` calls `crate::ipc`.
mod ipc {
    pub use player::ipc::*;
}

// What `flags.rs` calls `super`: here the crate root.
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Output {
    Window,
    Headless,
}

mod run_dir {
    use std::path::PathBuf;

    /// The paths `RunDir` gives (`crates/player/src/process/run_dir.rs`).
    pub struct RunDir(pub PathBuf);

    #[allow(dead_code)]
    impl RunDir {
        pub(crate) fn config_dir(&self) -> PathBuf {
            self.0.join("config")
        }
        pub(crate) fn watch_later_dir(&self) -> PathBuf {
            self.0.join("watch-later")
        }
        pub(crate) fn watch_history_file(&self) -> PathBuf {
            self.0.join("watch-history.jsonl")
        }
        pub(crate) fn log_file(&self) -> PathBuf {
            self.0.join("mpv.log")
        }
    }
}

/// The app's own flag list, unchanged.
#[path = "../../../../crates/player/src/process/flags.rs"]
mod flags;

use std::ffi::CString;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ffi::*;
use flags::Plan;
use player::ipc::{
    Command, Event, FileOptions, LoadMode, MediaTitle, Property, PropertyValue, Target,
};
use run_dir::RunDir;
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(2);

/// Splits a command-line flag into what `mpv_set_option_string` takes.
fn split(arg: &str) -> (String, String) {
    let a = arg.strip_prefix("--").expect("flags start with --");
    match a.split_once('=') {
        Some((k, v)) => (k.to_owned(), v.to_owned()),
        None => (a.to_owned(), String::new()),
    }
}

fn set(h: Ptr, k: &str, v: &str) -> Result<(), String> {
    let (k2, v2) = (CString::new(k).unwrap(), CString::new(v).unwrap());
    let r = unsafe { mpv_set_option_string(h, k2.as_ptr(), v2.as_ptr()) };
    if r < 0 { Err(mpv_err(r)) } else { Ok(()) }
}

#[repr(C)]
struct MpvNodeList {
    num: std::ffi::c_int,
    values: Ptr,
    keys: Ptr,
}

#[repr(C)]
struct MpvNode {
    u: *mut MpvNodeList,
    format: std::ffi::c_int,
}

unsafe extern "C" {
    fn mpv_set_option(
        h: Ptr,
        name: *const std::ffi::c_char,
        format: std::ffi::c_int,
        data: Ptr,
    ) -> std::ffi::c_int;
}

/// Sets a list option to an empty `MPV_FORMAT_NODE_ARRAY`.
fn clear_list(h: Ptr, k: &str) -> Result<(), String> {
    const MPV_FORMAT_NODE: std::ffi::c_int = 6;
    const MPV_FORMAT_NODE_ARRAY: std::ffi::c_int = 7;
    let mut list = MpvNodeList {
        num: 0,
        values: std::ptr::null_mut(),
        keys: std::ptr::null_mut(),
    };
    let mut node = MpvNode {
        u: &mut list,
        format: MPV_FORMAT_NODE_ARRAY,
    };
    let k = CString::new(k).unwrap();
    let r = unsafe { mpv_set_option(h, k.as_ptr(), MPV_FORMAT_NODE, &mut node as *mut _ as Ptr) };
    if r < 0 { Err(mpv_err(r)) } else { Ok(()) }
}

fn get(h: Ptr, k: &str) -> Option<String> {
    let k = CString::new(k).unwrap();
    unsafe {
        let p = mpv_get_property_string(h, k.as_ptr());
        if p.is_null() {
            return None;
        }
        let s = cstr(p);
        mpv_free(p as Ptr);
        Some(s)
    }
}

/// One libmpv instance with one plan's flags; returns the report.
fn one(plan_name: &str, own_config: bool, hwdec: bool, media: &Path, dir: &Path) -> Value {
    let run = RunDir(dir.join(plan_name));
    std::fs::create_dir_all(run.config_dir()).unwrap();
    let shots = dir.join("shots");
    std::fs::create_dir_all(&shots).unwrap();
    let plan = Plan {
        run_dir: &run,
        screenshot_dir: shots.to_str().unwrap(),
        own_config,
        hwdec,
        output: Output::Headless,
        log_file: true,
    };
    let checks = flags::security_flags(&plan);
    let args = flags::args(&plan);

    let (ours, theirs) = UnixStream::pair().unwrap();
    let theirs = OwnedFd::from(theirs);
    let fd_n = theirs.as_raw_fd();

    let h = unsafe { mpv_create() };
    let mut set_errors = Vec::new();
    for a in &args {
        let (k, mut v) = split(a);
        if k == "input-ipc-client" {
            // flags.rs says fd://0 (the CLI's standard input); in a
            // library the socket is whatever fd the helper holds.
            assert_eq!(v, flags::IPC_FD);
            v = format!("fd://{fd_n}");
        }
        if let Err(e) = set(h, &k, &v) {
            set_errors.push(json!([a, e]));
            // `-clr` is a command-line suffix only; the library form of
            // clearing a list option is setting it to the empty string.
            if k == "scripts-clr" {
                set_errors.push(json!([
                    "scripts as an empty node array",
                    dbg_str(&clear_list(h, "scripts"))
                ]));
            }
        }
    }
    let t_init = Instant::now();
    let r = unsafe { mpv_initialize(h) };
    let init_ms = t_init.elapsed().as_secs_f64() * 1000.0;
    if r < 0 {
        return json!({"plan": plan_name, "initialize": mpv_err(r), "set_errors": set_errors});
    }

    // mpv's own events on this handle, drained on a thread; the shutdown
    // time tells whether closing the IPC socket ends libmpv.
    let (ev_tx, ev_rx) = mpsc::channel::<Instant>();
    let hh = h as usize;
    let drain = std::thread::spawn(move || {
        loop {
            let ev = unsafe { &*mpv_wait_event(hh as Ptr, 1.0) };
            if ev.event_id == MPV_EVENT_SHUTDOWN {
                let _ = ev_tx.send(Instant::now());
                break;
            }
        }
    });

    let (client, events) = ipc::connect(ours.try_clone().unwrap(), ours.try_clone().unwrap());
    let (tx, rx) = mpsc::channel::<Event>();
    let reader = std::thread::spawn(move || events.run(|e| drop(tx.send(e))));

    // The read-back, exactly as MpvProcess::spawn does it.
    let mut mismatches = Vec::new();
    let mut matched = 0;
    for f in &checks {
        match client.get(Property::Option(f.name), T) {
            Ok(PropertyValue::Scalar(s)) if s == f.expect => matched += 1,
            other => mismatches.push(json!([
                f.name.as_str(),
                f.arg,
                format!("{other:?}"),
                get(h, f.name.as_str()),
            ])),
        }
    }
    // The real fd mpv holds, and its mode.
    let ipc_client_readback = get(h, "options/input-ipc-client");

    // Drive a file over the IPC, as the app would.
    let target = Target::file(media).expect("absolute path");
    let load = Command::LoadFile {
        target,
        mode: LoadMode::Replace,
        options: FileOptions::new(MediaTitle::new("Example Bay, episode 1").unwrap()),
    };
    let t_load = Instant::now();
    let load_ok = client.run(&load, T).map_err(|e| format!("{e:?}"));
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(e) => {
                let name = format!("{e:?}");
                let restart = matches!(e, Event::PlaybackRestart);
                seen.push(name.split([' ', '{', '(']).next().unwrap_or("").to_owned());
                if restart {
                    break;
                }
            }
            Err(_) => {}
        }
    }
    let to_restart_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    let duration = client.get(Property::Duration, T).map(|v| format!("{v:?}"));
    let pause = client.get(Property::Pause, T).map(|v| format!("{v:?}"));
    let title = client
        .get(Property::MediaTitle, T)
        .map(|v| format!("{v:?}"));

    // Close Teno's end: does libmpv shut down by itself, like the CLI?
    drop(client);
    let _ = ours.shutdown(std::net::Shutdown::Both);
    drop(ours);
    let t_close = Instant::now();
    let shutdown_after_close = ev_rx
        .recv_timeout(Duration::from_secs(3))
        .ok()
        .map(|t| (t - t_close).as_secs_f64() * 1000.0);
    let ended = reader.join().map(|e| format!("{e:?}"));
    // Whether libmpv closed its fd (it was handed over, not dup'ed).
    let fd_open_before_destroy = Path::new(&format!("/proc/self/fd/{fd_n}")).exists();
    unsafe { mpv_terminate_destroy(h) };
    let _ = drain.join();
    let fd_path = std::fs::read_link(format!("/proc/self/fd/{fd_n}")).ok();
    // Our OwnedFd still names fd_n: forget it if libmpv closed it, so no
    // stray close hits a reused number.
    if fd_path.is_none() {
        std::mem::forget(theirs);
    }
    let log_written = std::fs::metadata(run.log_file()).map(|m| m.len()).ok();

    json!({
        "plan": plan_name,
        "args": args.len(),
        "set_errors": set_errors,
        "initialize_ms": (init_ms * 10.0).round() / 10.0,
        "checked_flags": checks.len(),
        "read_back_equal": matched,
        "mismatches": mismatches,
        "input_ipc_client_readback": ipc_client_readback,
        "load": dbg_str(&load_ok),
        "events_until_playback_restart": seen,
        "load_to_restart_ms": (to_restart_ms * 10.0).round() / 10.0,
        "duration": dbg_str(&duration),
        "pause": dbg_str(&pause),
        "media_title": dbg_str(&title),
        "libmpv_shutdown_ms_after_socket_close": shutdown_after_close,
        "event_loop_end": ended.unwrap_or_default(),
        "ipc_fd_open_before_destroy": fd_open_before_destroy,
        "ipc_fd_after_destroy": fd_path.map(|p| p.display().to_string()),
        "log_file_bytes": log_written,
    })
}

fn dbg_str<T: std::fmt::Debug, E: std::fmt::Debug>(r: &Result<T, E>) -> String {
    match r {
        Ok(v) => format!("{v:?}"),
        Err(e) => format!("error: {e:?}"),
    }
}

fn main() {
    let media = std::env::args().nth(1).expect("usage: s5f MEDIA_FILE");
    let media = std::fs::canonicalize(media).unwrap();
    let dir = std::env::temp_dir().join(format!("s5f-{}", std::process::id()));
    let api = unsafe { mpv_client_api_version() };
    let mut out = vec![json!({"client_api": format!("{}.{}", api >> 16, api & 0xffff)})];
    for (name, own, hw) in [
        ("default", false, true),
        ("own-config", true, true),
        ("software", false, false),
    ] {
        out.push(one(name, own, hw, &media, &dir));
    }
    let _ = std::fs::remove_dir_all(&dir);
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
