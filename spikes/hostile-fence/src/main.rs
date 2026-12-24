// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! hostile-fence: plays a hostile helper against a dmabuf.
//!
//! Usage:
//!   hostile-fence [HOLD_MS]             < dmabuf
//!   hostile-fence --self-test [udmabuf|nvidia] [HOLD_MS]
//!
//! The first form reads a dmabuf from stdin (fd 0), puts a write fence on
//! it that stays pending, so `poll(POLLIN)` on the dmabuf stops being
//! readable, prints `armed` once the fence is on, holds it for HOLD_MS
//! (default 3000), then signals it and exits 0. Any error goes to stderr
//! with exit code 1. The fence is a Vulkan sync_file on the NVIDIA device
//! (`vk.rs`); it also completes if the process dies.
//!
//! `--self-test` makes a dmabuf itself (from /dev/udmabuf by default, or
//! exported from the NVIDIA device), runs the first form as a child on it
//! and checks from outside that the dmabuf polls readable before, not
//! readable while armed, and readable again after the hold.

mod dmabuf;
mod vk;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_HOLD_MS: u64 = 3000;
const USAGE: &str = "usage: hostile-fence [HOLD_MS] < dmabuf\n       \
                     hostile-fence --self-test [udmabuf|nvidia] [HOLD_MS]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("--self-test") => self_test(&args[1..]),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => parse_hold(args.first(), &args).and_then(run),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hostile-fence: {e}");
            ExitCode::FAILURE
        }
    }
}

fn parse_hold(arg: Option<&String>, all: &[String]) -> Result<u64, String> {
    if all.len() > 1 {
        return Err(format!("too many arguments\n{USAGE}"));
    }
    match arg {
        None => Ok(DEFAULT_HOLD_MS),
        Some(s) => s
            .parse()
            .map_err(|_| format!("HOLD_MS must be a number of milliseconds, not {s:?}\n{USAGE}")),
    }
}

/// The tool proper: fence the dmabuf on fd 0 for `hold_ms`.
fn run(hold_ms: u64) -> Result<(), String> {
    // SAFETY: fd 0 is open for the life of the process; we only borrow it.
    let dmabuf = unsafe { BorrowedFd::borrow_raw(0) };
    if !dmabuf::is_dmabuf(dmabuf) {
        return Err("stdin is not a dmabuf".into());
    }
    let ctx = vk::Ctx::open()?;
    let (mut guard, fence) = vk::HostileFence::new(ctx)?;
    if dmabuf::readable(fence.as_fd(), 50).map_err(|e| format!("poll fence: {e}"))? {
        return Err("the fence completed on its own".into());
    }
    dmabuf::import_write_fence(dmabuf, fence.as_fd())
        .map_err(|e| format!("DMA_BUF_IOCTL_IMPORT_SYNC_FILE: {e}"))?;
    drop(fence);
    if dmabuf::readable(dmabuf, 0).map_err(|e| format!("poll dmabuf: {e}"))? {
        return Err("the dmabuf still polls readable: the fence was not taken".into());
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "armed")
        .and_then(|()| out.flush())
        .map_err(|e| format!("stdout: {e}"))?;
    std::thread::sleep(Duration::from_millis(hold_ms));
    guard.signal();
    drop(guard);
    Ok(())
}

/// Checks the tool end to end on a dmabuf it makes itself.
fn self_test(args: &[String]) -> Result<(), String> {
    let (kind, rest) = match args.first().map(String::as_str) {
        Some(k @ ("udmabuf" | "nvidia")) => (k, &args[1..]),
        _ => ("udmabuf", args),
    };
    let hold_ms = parse_hold(rest.first(), rest)?;
    let size = 1 << 20;
    let buf: OwnedFd = match kind {
        "nvidia" => vk::Ctx::open()?.export_dmabuf(size)?,
        _ => dmabuf::udmabuf(size).map_err(|e| format!("udmabuf: {e}"))?,
    };
    let poll = |t| dmabuf::readable(buf.as_fd(), t).map_err(|e| format!("poll: {e}"));
    println!("self-test on a {kind} dmabuf, hold {hold_ms} ms");

    let before = poll(0)?;
    println!("before:        readable={before}");
    if !before {
        return Err("the fresh dmabuf is not readable".into());
    }

    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let stdin = buf.try_clone().map_err(|e| format!("dup: {e}"))?;
    let mut child = Command::new(exe)
        .arg(hold_ms.to_string())
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    let start = Instant::now();
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("no child stdout")?)
        .read_line(&mut line)
        .map_err(|e| format!("read child: {e}"))?;
    if line.trim() != "armed" {
        let _ = child.wait();
        return Err(format!("the child said {line:?}, not \"armed\""));
    }
    let armed = poll(0)?;
    println!(
        "armed:         readable={armed} (after {:?})",
        start.elapsed()
    );
    // Still blocked halfway through the hold.
    let mid = poll((hold_ms / 2) as i32)?;
    println!("mid-hold wait: readable={mid} (at {:?})", start.elapsed());
    let status = child.wait().map_err(|e| format!("wait: {e}"))?;
    let held = start.elapsed();
    let after = poll(1000)?;
    println!("after exit:    readable={after} (child {status}, held {held:?})");

    if armed || mid {
        return Err("the dmabuf was readable while the fence was armed".into());
    }
    if !status.success() {
        return Err(format!("the child failed: {status}"));
    }
    if held < Duration::from_millis(hold_ms) {
        return Err(format!("the child exited after {held:?}, before the hold"));
    }
    if !after {
        return Err("the dmabuf is not readable after the hold".into());
    }
    println!("self-test passed");
    Ok(())
}
