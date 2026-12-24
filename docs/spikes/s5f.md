<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Spike S5f: Teno's mpv flags and JSON IPC through libmpv

- **Status:** pass, with one change to how one flag is set. Every
  security flag of `crates/player/src/process/flags.rs` is accepted by
  libmpv and reads back with the value M3 expects, read back by
  `player::ipc` itself over `input-ipc-client=fd://N`. `--scripts-clr`
  has no library form under that name; the library equivalent works.
- **Date:** 2026-12-23
- **Code:** `spikes/s5a-headless-render/src/bin/s5f.rs` (same crate as
  S5a; no window, no audio output)
- **Plan:** `teno-notes/m4-player-isolation.md`, spike 6, for option 2b
  (a sandboxed libmpv helper process).

## Question

Can the M4 helper (libmpv in its own process) reuse M3's mpv
configuration and control code unchanged? That is: does libmpv accept
the whole flag set of `flags.rs` through `mpv_set_option_string`, do the
flags read back the same, and does `input-ipc-client=fd://N` give
`player::ipc` the same JSON IPC the mpv program gives it?

**Pass criterion, set before running:** every flag that `MpvProcess`
reads back after start reads back equal through libmpv, using
`player::ipc::Client::get` exactly as `MpvProcess::spawn` does, and a
file can be loaded and its properties read over that IPC.

## How it works

- `flags.rs` is compiled into the spike **unchanged**, through
  `#[path]`. The two things it takes from its parent module (`Output`,
  `RunDir`) have small stand-ins with the same paths as
  `run_dir.rs`. So the list tested is the app's list, not a copy that
  can drift.
- For each plan (default; own configuration; software decoding), the
  spike makes a socketpair, calls `mpv_create`, and sets every argument
  of `flags::args` with `mpv_set_option_string(name, value)` (the
  `--name=value` split at the first `=`). `input-ipc-client=fd://0`
  becomes `fd://N`, where N is libmpv's end of the socketpair. Then
  `mpv_initialize`.
- Teno's end goes to `player::ipc::connect`. Every flag of
  `flags::security_flags` is read back with
  `Client::get(Property::Option(name))` and compared with its `expect`,
  as `MpvProcess::spawn` does.
- Then a `Command::LoadFile` of the generated test file, waiting for
  `StartFile`, `FileLoaded`, `PlaybackRestart` from the `EventLoop`, then
  `duration`, `pause` and `media-title` reads.
- Finally Teno's end is closed, and the spike times how long libmpv
  takes to send `MPV_EVENT_SHUTDOWN` on its own handle.

## Results

libmpv client API 2.6 (mpv 0.42.0, FFmpeg 9.1, Arch Linux).

| Plan | Flags set | Read back equal | Load to `PlaybackRestart` | libmpv shutdown after the socket closes |
|---|---|---|---|---|
| default (`own_config=false`, `hwdec=auto-safe`) | 40 args | 37 of 38 | 122–153 ms | 60–68 ms |
| own configuration | 38 args | 35 of 36 | 122 ms | 60–68 ms |
| software decoding (`hwdec=no`) | 40 args | 37 of 38 | 107 ms | 9–16 ms |

(Ranges over three runs; the exact numbers are in the run output, not
committed.)

The one flag that is not "equal" in every plan is
`options/input-ipc-client`: it reads back `fd://4`, because 4 is the
number libmpv's end got in this process, while `flags.rs` expects
`fd://0` (the CLI's standard input). That is the value working as
intended, not a refusal.

The IPC itself: the `EventLoop` ended with `Eof` after the socket
closed, and its `Stats` counted 45–47 lines with 0 oversized, 0
malformed, 0 unknown events, 0 unmatched and 0 rejected. `duration`
read `3.0` s, `pause` `false`, `media-title` the 22-byte title the load
set.

## Findings

1. **`input-ipc-client=fd://N` works in libmpv exactly as in the
   program.** The JSON IPC on it is the same protocol, and
   `player::ipc` (client, event loop, typed properties, read-back) works
   on it with no change. Events arrive in the order M3 expects.

2. **Closing the IPC socket shuts libmpv down** (`MPV_EVENT_SHUTDOWN`
   9–68 ms later), as it does for the program. So M3's lifecycle holds:
   Teno closing its end ends the player. The helper still has to react
   to that event: free the render context, call
   `mpv_terminate_destroy` and exit. libmpv does not exit the process
   for it.

3. **`--scripts-clr` is a command-line form only.**
   `mpv_set_option_string("scripts-clr", "")` fails with "option not
   found". Setting `scripts` to the empty string is **not** the same: it
   reads back as a list with one empty item. What works is
   `mpv_set_option("scripts", MPV_FORMAT_NODE, <empty NODE_ARRAY>)`,
   which reads back `[]` as `flags.rs` expects. (Without any call it
   also reads back `[]`, because libmpv loads no configuration file by
   default, but the helper should not depend on a default.) The helper
   needs a small mapping for this one flag; everything else in
   `flags::args` goes through `mpv_set_option_string` as is.

4. **The fd stays the helper's.** After `mpv_terminate_destroy`, the fd
   number handed to libmpv is still an open socket in the process:
   libmpv used it without closing it. The helper owns it and closes it
   itself (an `OwnedFd` dropped after `mpv_terminate_destroy`).

5. **`own_config` has another meaning in a library.** In the program,
   `own_config=true` means mpv loads the user's `mpv.conf`. libmpv
   defaults to `config=no`, so with that plan libmpv still loads no
   configuration (the flags for `config` and `config-dir` are simply
   not set). If M4 keeps "use my own mpv configuration" as a setting,
   the helper must set `config=yes` and a `config-dir` explicitly, and
   the sandbox must then give it read access to that folder **(guess:
   not tried)**.

6. **`--vo` and `--ao`.** For the embedded player, `vo=libmpv` is
   required (S5a), and the helper sets it itself; `flags.rs` only adds
   `vo`/`ao` for `Output::Headless`. A third `Output` variant (or the
   helper overriding `vo`) is needed; small.

## Implications for the helper design

- Reuse `flags::security_flags` and `flags::args` as they are; the
  helper applies them with a small function: split at `=`, map
  `--scripts-clr` to the empty node array, rewrite the IPC fd. The
  read-back stays in Teno (`MpvProcess::spawn`'s check), done over the
  same IPC.
- If the helper puts the IPC socket on its own fd 0 before
  `mpv_initialize` (as M3 does for the program), the read-back of
  `input-ipc-client` is `fd://0` and matches `flags.rs` with no special
  case **(guess: not tried, but the read-back shows the fd number as
  given)**.
- Teno keeps one IPC connection per player and the same frame
  protocol; the helper adds a **second** channel (frames, buffers,
  fences, presentation feedback: S5a/S5b), so JSON control and binary
  frame messages do not share a parser.
- `unsafe` needed in the helper for this part: `mpv_create`,
  `mpv_set_option_string`, `mpv_set_option` (one node), `mpv_initialize`,
  `mpv_wait_event` (for `SHUTDOWN` only) and `mpv_terminate_destroy`.
  Wrapped in one small module with a safe `Mpv` type, that is about ten
  `unsafe` blocks. None of it is in Teno's process.

## Limits

- Ran with `vo=null`, `ao=null`; the render context (S5a) was not
  combined with the IPC in one process. Nothing suggests they interact
  (the IPC is a core client), but it is not measured.
- Only the read-back and four commands were exercised, not the whole
  `player` contract (seek, tracks, sub-add). The protocol is the same
  code in mpv, so this is a small risk **(guess)**.
- Only the generated 3-second test file was played.

## Run it

```sh
cd spikes/s5a-headless-render
./gen-media.sh /var/tmp/teno-s5a/media
cargo build --release
target/release/s5f /var/tmp/teno-s5a/media/quad-2160p30.mkv
```
