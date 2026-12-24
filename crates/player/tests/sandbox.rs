// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The installed mpv in each sandbox this machine has, by hand (ADR
//! 0031): it plays a generated clip with hardware decoding asked for,
//! runs with `no_new_privs`, and its log says what it could not open.
//! Ignored by default, because what it prints is for a person to read
//! (which decoder was used, which files mpv was refused):
//!
//! ```text
//! cargo nextest run -p player --test sandbox --run-ignored only --no-capture
//! ```
//!
//! The probes that prove what the sandbox denies are in
//! `src/process/sandbox/live_tests.rs` and run every time; the rest of
//! the real-mpv suites run in the sandbox this machine has, or in one
//! chosen with `NIMBUS_TEST_SANDBOX=landlock` or `bubblewrap`.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

mod support;

use std::fs;

use domain::media::Container;
use player::process::{MpvBinary, Sandbox, sandbox};
use player::{Location, Media, Player, PlayerEvent};
use support::{MpvRig, clip, have_ffmpeg, mpv_children, private_dir};

/// Plays the clip in `choice`; the decoder mpv settled on, from its log
/// (`None` when this machine has no such sandbox).
fn play_in(binary: &MpvBinary, choice: Sandbox) -> Option<String> {
    match sandbox::mechanism(choice) {
        Ok(found) => eprintln!("{choice:?}: {found:?}"),
        Err(e) if choice == Sandbox::Off => unreachable!("{e}"),
        Err(e) => {
            eprintln!("{choice:?}: not here ({e}); skipped");
            return None;
        }
    }
    let media = private_dir();
    let path = media.path().join("Example Show - 01.mkv");
    // H.264 at 640x360: mpeg4 is not on mpv's hardware decoding list,
    // and NVDEC refuses the clips' own 64x48.
    assert!(clip(
        &path,
        3,
        &["jpn"],
        &[],
        &[
            "-vf",
            "scale=640:360",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p"
        ]
    ));
    let rig = MpvRig::sandboxed(binary.clone(), true, choice);
    let load = rig
        .player
        .open(
            Media::new(
                Location::file(&path).unwrap(),
                Container::Matroska,
                "Example Show - 01",
            )
            .unwrap(),
        )
        .unwrap();
    rig.wait("file-loaded", |e| *e == PlayerEvent::FileLoaded { load });
    let pids = mpv_children(rig.runtime.path());
    assert_eq!(pids.len(), 1, "{pids:?}");
    let status = fs::read_to_string(format!("/proc/{}/status", pids[0])).unwrap();
    let confined = choice != Sandbox::Off;
    assert_eq!(status.contains("NoNewPrivs:\t1"), confined, "{status}");
    // Decoding starts after the load is reported.
    std::thread::sleep(std::time::Duration::from_secs(1));
    let log = fs::read_to_string(rig.run_dir().unwrap().join("mpv.log")).unwrap_or_default();
    for line in log.lines().filter(|l| {
        let l = l.to_ascii_lowercase();
        l.contains("hardware decoding")
            || l.contains("permission denied")
            || l.contains("cannot open")
            || l.contains("failed to open")
            || l.contains("failed setup")
            || l.contains("software decoding")
    }) {
        eprintln!("  {line}");
    }
    rig.player.shutdown();
    let decoder = log
        .lines()
        .filter(|l| l.contains("Using hardware decoding") || l.contains("Using software decoding"))
        .map(|l| l.rsplit_once("] ").map_or(l, |(_, m)| m).to_owned())
        .next_back();
    Some(decoder.unwrap_or_default())
}

#[test]
#[ignore = "by hand: prints what the installed mpv could and could not open in each sandbox"]
fn sandboxed_mpv_plays_with_hardware_decoding_asked_for() {
    if !have_ffmpeg() {
        return;
    }
    let Some(binary) = support::installed() else {
        return;
    };
    // Without a sandbox first: the sandboxes must decode the same way.
    let free = play_in(&binary, Sandbox::Off);
    for choice in [Sandbox::Landlock, Sandbox::Bubblewrap] {
        if let Some(decoder) = play_in(&binary, choice) {
            assert_eq!(Some(&decoder), free.as_ref(), "{choice:?}");
        }
    }
}
