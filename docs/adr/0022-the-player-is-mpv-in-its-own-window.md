<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0022: The player is mpv in its own window, driven over JSON IPC

- **Status:** Accepted. Q1 by the owner's answer, 2026-12-22; Q5, Q8,
  Q13 and Q15 decided by the maintainer's delegation, 2026-12-22. One sentence on the IPC
  fallback stays provisional until the mpv process PR settles it
- **Date:** 2026-12-22
- **Type:** Two-way door: callers see a `Player` trait, so the embedded
  player of M4 is one more backend and changes no caller

## Context

[ADR-0002](0002-technology-stack.md) plans mpv over JSON IPC for M3 and
an embedded libmpv player for M4, if spike S2 passes. S2 still has open
hand checks (edges at fractional scales, A/V sync, high refresh cadence)
and embedding needs an `unsafe` ADR for `player`, a libmpv binding and a
memory budget of about 900 MB resident with 4K video. The media mpv
parses is hostile (torrents from feeds the user added), and Teno's own
process holds the tracker token and feed keys. mpv's JSON IPC protocol
is already spoken by `crates/player/src/ipc/` over any byte stream;
starting the process and choosing the channel are not built yet.

## Criteria

1. Every control in the player contract can be reached.
2. Hostile media is parsed outside the process that holds secrets.
3. mpv's own options, scripts and network features cannot undo our
   choices or reach the network on their own.
4. Nothing secret (a stream URL with its token) is readable by other
   local users or processes.
5. No orphan player after Teno quits or crashes.

## Alternatives

- **mpv in its own window over JSON IPC** (chosen, owner's Q1 answer).
- **Embedded now** (S2's subsurface with libmpv): the best look, but it
  pulls M4 into M3 and roughly doubles it; fails 2.
- **External now with an embedded still frame**: little gain for the
  extra code.
- **Doing nothing:** no video in M3.

## Decision

- **One mpv process**, started at the first play and reused across
  episodes. Spawned from an argument list, never through a shell. The
  binary is resolved once to an absolute path and refused if it or its
  folder is writable by group or others.
- **Environment cleared**, then an allowlist: the display and runtime
  folder variables, `HOME`, locale variables, the audio server's socket
  variables and GPU driver variables (the list is fixed when hardware
  decoding is verified). `MPV_HOME`, `LD_*` and proxy variables never
  pass.
- **Nothing secret on the command line** (`/proc/<pid>/cmdline` is
  world-readable, S3 finding 11): files and URLs arrive over IPC, each
  `loadfile` with a `force-media-title` built from the tracker title and
  the episode, never a URL or a torrent name.
- **Flag set**, applied on the command line so it wins over any config
  file: `--config=no` (unless Q5 below), `--load-scripts=no`,
  `--ytdl=no`, `--access-references=no`, `--load-auto-profiles=no`,
  `--load-osd-console=no`, `--sub-auto=no`, `--audio-file-auto=no`,
  `--cover-art-auto=no`, `--autoload-files=no`,
  `--save-position-on-quit=no`, `--watch-later-dir` in our run folder,
  `--cache-on-disk=no`, `--screenshot-dir` set and a screenshot template
  that never uses the file name, `--idle=yes`, `--keep-open=yes`,
  `--hwdec=auto-safe` (a setting), `--wayland-app-id=<product>-player`.
  A test reads every flag back with `get_property`, and the audit re-reads
  the set against the installed mpv's option list.
- **Run folder**: `$XDG_RUNTIME_DIR/<product>/player/<random>/`, 0700,
  checked as the engine root is; mpv's log and watch-later files go
  there and nowhere else. It is removed on exit.
- **Replies are hostile**: line, pending-request, list and text caps and
  range-checked numbers, as built in `player::ipc` and listed in the
  security baseline. No reply ever reaches a path, URL or command line.
- **Shutdown**: on quit Teno sends `quit`, waits 2 s, then kills the
  process. A process that exits on its own is noticed, and a new one is
  started on the next play. Closing mpv's window ends the session and
  saves the position (ADR 0024).
- **IPC channel (Q13):** an inherited socketpair passed as
  `--input-ipc-client=fd://3`, so no socket path exists for another
  process to connect to, and `player` keeps `unsafe` forbidden.
  *Provisional until the mpv process PR:* only if the socketpair cannot
  be passed without `unsafe` code, the fallback is a socket in the run
  folder (0700 folder, 0600 socket).
- **User's mpv configuration (Q5):** an opt-in "Use my mpv
  configuration" that loads `mpv.conf` and `input.conf` only, with the
  flag set above still applied after them; scripts never load in M3.
  Off by default; the contract is tested with it off.
- **Small window (Q8):** the stable app id above and a "Small window"
  toggle (`window-scale`/`autofit`). The user guide may show a
  compositor window rule the user adds themselves; Teno never writes
  compositor configuration. Real picture-in-picture comes with the
  embedded player in M4.
- **No sandbox in M3 (Q15):** the flag set, a separate process and a
  cleared environment are the control. Running mpv under a sandbox is
  an accepted risk for M3, revisited in the M4 audit. *Superseded by
  [ADR 0031](0031-mpv-runs-in-a-sandbox.md): mpv now runs in a
  sandbox.*

## Consequences

- Video is in mpv's window until M4; Teno shows a Now playing bar that
  mirrors mpv's state and drives it.
- A crash in mpv's decoders cannot read Teno's memory or secrets.
- mpv becomes a runtime dependency (not linked); the third-party
  register's row changes from planned to in use when the process PR
  lands. A missing or too old mpv shows a state that leads to the
  player settings.
- mpv still runs with the user's rights and full file access (the
  accepted risk of Q15).

## What would reopen it

- S2 passing its hand checks, for the M4 embedded backend.
- The mpv process PR finding the socketpair needs `unsafe` code (the
  provisional fallback), or mpv not quitting when its fd closes.
- The M4 audit's review of the sandbox risk.
- An mpv release that drops or renames an option in the flag set.

## Implementation notes

- 2026-12-22, mpv process (M3 PR 11, `crates/player/src/process/`): the
  IPC channel is settled without the fallback. One end of a socketpair
  is mpv's standard input, passed as `--input-ipc-client=fd://0`, not
  `fd://3`: standard input is the one descriptor the standard library
  hands a child without `unsafe` code, so `player` keeps `unsafe`
  forbidden and needs no fd-passing crate. mpv quits when the socket
  closes. No socket path exists, so the run folder holds the
  empty configuration folder, the watch-later files, the watch history
  and the optional log only.
- The flag set grew past the list above, each flag read back after
  start (`flags.rs`): `--scripts-clr` (a `script=` line in the user's
  own `mpv.conf` loads despite `--load-scripts=no`); `--load-console`
  in place of the deprecated `--load-osd-console`; `--load-select`,
  `--load-context-menu` and `--load-commands` off (Lua scripts; the
  select menu reached the sound server even with no audio output);
  `--load-unsafe-playlists=no`, `--use-filedir-conf=no`,
  `--resume-playback=no`, `--save-watch-history=no` with
  `--watch-history-path` in the run folder; `--stream-record`,
  `--dump-stats` and `--log-file` empty unless a log is asked for;
  `--terminal=no` and `--input-terminal=no`;
  `--demuxer-lavf-o=format_whitelist=[mov,matroska,ass,srt,webvtt]`,
  so probing can never pick a format that opens ports; and
  `--reset-on-next-file=aid,sid,sub-delay,sub-visibility`, so track ids
  and a subtitle delay fitted to one file do not carry to the next.
  Every load also pins the demuxer to the sniffed container.
- The binary checks are stricter than "writable by group or others":
  the binary and its folder must be owned by root or this user, no
  folder above may be another user's or writable by others without the
  sticky bit, and set-user-ID or set-group-ID binaries are refused. The
  oldest mpv started is 0.41.0 (`MIN_VERSION`). It was 0.42.0, the
  release the flag set was first checked against, until the flag set
  was checked against 0.41.0's option list and its built-in scripts
  before the first beta; 0.40.0 lacks `--load-context-menu`.
- The core file limit of mpv is set to 0 right after the spawn, so a
  crash dump cannot keep a stream URL and its token.
- Accepted risk, revisited at the M3 and M4 audits: descriptors that
  Teno inherited, or that a C library opened without close-on-exec,
  reach mpv; closing them in the child needs `unsafe` code.
- 2026-12-23: Q15 is mitigated by [ADR 0031](0031-mpv-runs-in-a-sandbox.md).
  The process is reused across episodes only while the sandbox it was
  started in grants the next file's folder or stream port.
- Not built yet: sweeping run folders a crashed Teno left behind, at
  start under the single-instance lock.
