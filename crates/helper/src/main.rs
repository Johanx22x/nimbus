// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The player helper (ADR 0031, ADR 0034): Nimbus starts it sandboxed, it
//! runs libmpv headless on one GPU and hands every frame to Nimbus as
//! dmabufs over the frame protocol (ADR 0032).
//!
//! It is the only program that links `render`, and so libmpv, libEGL
//! and libgbm: the media is demuxed, decoded and rendered here, never in
//! the process that holds the tracker token (`scripts/link-policy.sh`
//! checks that Nimbus's app never depends on `render`).
//!
//! - **Sockets** (`fds.rs`): the JSON IPC on standard input, the frame
//!   socket on standard output.
//! - **Core thread** (`core.rs`, the main thread): owns the [`Mpv`] and
//!   its events. Nimbus drives mpv over the IPC exactly as M3 does, with
//!   the same flags (`args.rs`).
//! - **Render thread** (`renderer.rs`, `session.rs`): EGL, the render
//!   context and the pool; frames out, releases in.
//!
//! The helper exits when either socket closes: the IPC socket's end
//! shuts the core down, the frame socket's end ends the render thread,
//! and each stops the other. Its exit status says why (`Exit`). It
//! prints the reason to standard error, which is `/dev/null` under Nimbus
//! and only shows when it is run by hand.
//!
//! **The A/V sync readout.** With `NIMBUS_DEBUG_AVSYNC=1` in its
//! environment, the render thread prints each full A/V sync window to
//! standard error: the count, the span, the median, p10 and p90 of
//! presented minus target, and the `audio-delay` applied (`pacing.rs`,
//! `Window`). Nimbus passes that one variable through the sandbox, and
//! then reads the helper's standard error into its own log
//! (`player::process`). It is a debug aid for the real desktop (S5e,
//! "Checking it on the real desktop"): the harness's presentation
//! times are not a display's.

#[cfg(target_os = "linux")]
mod args;
#[cfg(target_os = "linux")]
mod core;
#[cfg(target_os = "linux")]
mod fds;
#[cfg(target_os = "linux")]
mod pacing;
#[cfg(target_os = "linux")]
mod renderer;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod wire;

#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
#[cfg(target_os = "linux")]
use std::process::ExitCode;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::thread;

#[cfg(target_os = "linux")]
use frame::channel::{Channel, HelperEnd};
#[cfg(target_os = "linux")]
use render::{ConfigPolicy, Mpv, OptionSet};
#[cfg(target_os = "linux")]
use rustix::event::{EventfdFlags, eventfd};

/// The exit statuses, for Nimbus's logs.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Exit {
    /// A socket closed or Nimbus asked: the normal end.
    Done = 0,
    /// The command line was refused.
    Args = 2,
    /// The sockets were not the ones expected.
    Sockets = 3,
    /// libmpv refused an option or did not start.
    Mpv = 4,
    /// The GPU could not be set up.
    Gpu = 5,
    /// The frame session failed.
    Session = 6,
    /// A thread could not start, or panicked.
    Thread = 7,
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    ExitCode::from(run() as u8)
}

#[cfg(target_os = "linux")]
fn run() -> Exit {
    let Ok(args) = args::parse(std::env::args_os().skip(1)) else {
        return Exit::Args;
    };
    let frames = match fds::take_sockets() {
        Ok(frames) => frames,
        Err(e) => {
            eprintln!("helper: {e}");
            return Exit::Sockets;
        }
    };
    let Ok(options) = OptionSet::for_helper(
        args.flags.iter().map(String::as_str),
        &ConfigPolicy::Isolated,
    ) else {
        return Exit::Mpv;
    };
    let Ok(mut mpv) = Mpv::new(&options) else {
        return Exit::Mpv;
    };
    let Ok(stop) = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK) else {
        return Exit::Thread;
    };
    let Ok(stop_for_render) = stop.try_clone() else {
        return Exit::Thread;
    };
    let ended = Arc::new(AtomicBool::new(false));
    let delay = Arc::new(pacing::DelayRequest::default());
    let render = {
        let core = mpv.core();
        let waker = mpv.waker();
        let ended = Arc::clone(&ended);
        let delay = Arc::clone(&delay);
        let node = args.render_node.clone();
        thread::Builder::new().name("render".into()).spawn(move || {
            let end = renderer::run(renderer::Inputs {
                node: &node,
                core,
                channel: HelperEnd::new(Channel::from_fd(frames)),
                stop: stop_for_render,
                delay,
                waker: waker.clone(),
                debug_avsync: std::env::var_os("NIMBUS_DEBUG_AVSYNC").is_some_and(|v| v == "1"),
            });
            ended.store(true, Ordering::Release);
            waker.wake();
            end
        })
    };
    let Ok(render) = render else {
        return Exit::Thread;
    };
    let stop_reason = core::run(&mut mpv, &ended, &delay);
    if stop_reason == core::Stop::CoreShutdown {
        signal(&stop);
    }
    // The render context is freed on its thread before the core goes.
    let end = render.join();
    drop(mpv);
    match end {
        Ok(renderer::End::Done) => Exit::Done,
        Ok(renderer::End::Setup(e)) => {
            eprintln!("helper: the GPU could not be set up: {e}");
            Exit::Gpu
        }
        Ok(renderer::End::Session(why)) => {
            eprintln!("helper: the frame session failed: {why}");
            Exit::Session
        }
        Err(_) => Exit::Thread,
    }
}

#[cfg(target_os = "linux")]
fn signal(stop: &OwnedFd) {
    let _ = rustix::io::write(stop, &1u64.to_ne_bytes());
}

/// The helper renders through EGL and GBM into dmabufs for a Wayland
/// subsurface: there is nothing for it to do elsewhere.
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("the player helper runs on Linux only");
    std::process::ExitCode::FAILURE
}
