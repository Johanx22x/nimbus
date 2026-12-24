// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `MpvPlayer` against a stub mpv, for faults the real one cannot be made
//! to show on demand. The stub is a small Python program written into a
//! private temporary folder: it reports a version, answers the flag
//! read-backs from its own command line, and plays the part each test
//! asks for. Skipped without `/usr/bin/python3`.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use domain::media::Container;
use player::process::{MpvBinary, Sandbox};
use player::{Control, EndReason, Location, Media, Player, PlayerEvent};
use support::{MpvRig, private_dir};

const PYTHON: &str = "/usr/bin/python3";

/// The stub. The first process it runs as (no `faulted` marker in its
/// folder yet) floods and dies when it is asked to set the volume:
/// it never answers, writes more events than Nimbus queues, leaves a child
/// holding the socket for half a second so the stream ends only after
/// it has exited, and exits. Every later process behaves.
const STUB: &str = r#"
import json, os, socket, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
if "--version" in sys.argv:
    print("mpv v0.42.0 Copyright (C) 2000-2026 mpv/MPlayer/mplayer2 projects")
    sys.exit(0)

marker = os.path.join(HERE, "faulted")
faulty = not os.path.exists(marker)
if faulty:
    open(marker, "w").close()

LISTS = ("reset-on-next-file", "hwdec")
opts = {}
for a in sys.argv[1:]:
    if a == "--scripts-clr":
        opts["scripts"] = []
    elif a.startswith("--") and "=" in a:
        k, v = a[2:].split("=", 1)
        if v in ("yes", "no"):
            opts[k] = v == "yes"
        elif k in LISTS:
            opts[k] = v.split(",")
        elif k == "demuxer-lavf-o":
            key, val = v.split("=", 1)
            opts[k] = {key: val.strip("[]")}
        else:
            opts[k] = v

sock = socket.socket(fileno=0)
f = sock.makefile("rwb")

def send(obj):
    f.write((json.dumps(obj) + "\n").encode())
    f.flush()

entry = 0
for line in f:
    msg = json.loads(line)
    cmd = msg.get("command", [])
    rid = msg.get("request_id")
    name = cmd[0] if cmd else ""
    if faulty and name == "set_property" and cmd[1] == "volume":
        if os.fork() == 0:
            time.sleep(0.5)
            os._exit(0)
        f.write(b'{"event":"seek"}\n' * 5000)
        f.flush()
        os._exit(0)
    if name == "get_property" and cmd[1].startswith("options/"):
        send({"request_id": rid, "error": "success", "data": opts.get(cmd[1][8:])})
    elif name == "loadfile":
        entry += 1
        send({"request_id": rid, "error": "success", "data": {"playlist_entry_id": entry}})
        send({"event": "start-file", "playlist_entry_id": entry})
        send({"event": "file-loaded"})
    elif name == "quit":
        send({"request_id": rid, "error": "success"})
        os._exit(0)
    else:
        send({"request_id": rid, "error": "success"})
os._exit(0)
"#;

/// The stub, as an `MpvBinary`, in a folder of its own; `None` without
/// Python.
fn stub() -> Option<(tempfile::TempDir, MpvBinary)> {
    if !Path::new(PYTHON).exists() {
        eprintln!("no {PYTHON}; skipped");
        return None;
    }
    let dir = private_dir();
    let path = dir.path().join("mpv");
    fs::write(&path, format!("#!{PYTHON} -I\n{STUB}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let binary = MpvBinary::find(Some(&path)).unwrap();
    Some((dir, binary))
}

#[test]
fn a_lost_exit_notice_does_not_wedge_the_worker() {
    let Some((_stub, binary)) = stub() else {
        return;
    };
    // The stub keeps its marker beside itself, which no sandbox lets it
    // write: this is about the worker, not the sandbox.
    let rig = MpvRig::sandboxed(binary, false, Sandbox::Off);
    let media_dir = private_dir();
    let file = media_dir.path().join("Example Show - 01.mkv");
    fs::write(&file, b"stub media").unwrap();
    let media = || {
        Media::new(
            Location::file(&file).unwrap(),
            Container::Matroska,
            "Example Show",
        )
        .unwrap()
    };

    // The volume is applied right after the stub starts; the stub dies
    // instead of answering, after a flood that fills the notice queue,
    // so the notice of its exit is dropped.
    rig.player.control(Control::Volume(50.0)).unwrap();
    let first = rig.player.open(media()).unwrap();
    rig.wait(
        "the first load's end",
        |e| matches!(e, PlayerEvent::Ended { load, .. } if *load == first),
    );
    // The exit is noticed all the same, without another call.
    assert!(
        support::until(&rig.player, Duration::from_secs(3), |s| !s.running),
        "the player still thinks mpv runs"
    );
    let exited = rig.wait("exited", |e| matches!(e, PlayerEvent::Exited { .. }));
    assert!(matches!(
        exited,
        PlayerEvent::Exited {
            requested: false,
            ..
        }
    ));

    // And the next open starts a new process that plays.
    let second = rig.player.open(media()).unwrap();
    let got = rig.wait("the second load", |e| match e {
        PlayerEvent::FileLoaded { load } | PlayerEvent::Ended { load, .. } => *load == second,
        _ => false,
    });
    assert_eq!(got, PlayerEvent::FileLoaded { load: second }, "{got:?}");
    assert!(support::until(&rig.player, Duration::from_secs(3), |s| {
        s.running && s.load == Some(second)
    }));
    rig.player.quit().unwrap();
    let ended = rig.wait("quit", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load, reason: EndReason::Quit, .. } if load == second
    ));
    rig.player.shutdown();
}
