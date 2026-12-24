<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0034: The player helper is a binary of two threads on two sockets

- **Status:** Accepted: the maintainer's decision, 2026-12-23, under the
  owner's M4 delegation. The owner reviews it with the pull request.
- **Date:** 2026-12-23
- **Type:** Two-way door. The helper is one binary crate and Teno's side
  is one `Player` behind the existing contract. Each choice below changes
  one module, except the fd layout, which `HelperProcess` and the helper
  share.

## Context

ADR 0031 puts libmpv in a sandboxed helper process, ADR 0032 fixes the
frame protocol between it and Teno, and ADR 0033 keeps libmpv, EGL and
GBM in the `render` crate. This ADR covers the binary that joins them, and
how Teno drives it:

- what the binary is called;
- how it gets its two channels (mpv's JSON IPC and the frame socket);
- which thread owns what;
- what it tells Teno about where the picture comes from (the silent
  software fallback that spike S5c found);
- and what Teno does when the helper cannot start.

S5b's findings bind the design: a pool of four buffers, a fence waited
on before commit, a readiness check on each dmabuf, and only a viewport
destination.

## Criteria

These were set before the options were compared.

1. **M3's control path unchanged.** Teno's `ipc` module and its
   read-back of the security flags work on the helper as on the window
   player.
2. **No `unsafe` outside `render/src/ffi/`** and no new dependency for
   process set-up.
3. **The render thread never waits on mpv's core** (libmpv's advanced
   control).
4. **The helper ends on its own** when Teno goes away, through either
   socket.
5. **Teno never shows a frame it has not checked** (ADR 0032), and never
   links render.

## Decisions and the alternatives rejected

### The name: `helper`

One lowercase noun saying what the crate is, with no product prefix
(ADR 0003; the frame ADR already calls it "the helper"). Rejected:
`teno-helper` (the prefix the workspace avoids), `mpv-helper` (names a
library as if it were the product) and `player-helper` (the `player`
crate is Teno's side, so the name would mix the two).

### Two sockets on stdin and stdout

`HelperProcess` passes mpv's JSON IPC as the helper's **stdin**, read
with `input-ipc-client=fd://0`, the same flag and the same read-back as
M3. The frame socket (`SOCK_SEQPACKET`) is the helper's **stdout**. The
helper first checks both socket types and makes fd 0 close-on-exec (mpv
reads only the number; it sets the flag itself too, but only once its IPC
starts). It then moves the frame socket to a close-on-exec fd and points
fd 1 at stderr, so a stray print from a library cannot reach either
channel.

Rejected:

- **fd 3 and up.** std passes only the three standard fds without
  `unsafe` (`pre_exec`) or a crate. Fails criterion 2.
- **The IPC on stdout.** A library's print would land in the JSON.
- **The JSON tunnelled through the frame socket.** The frame protocol is
  binary and strict, and the IPC would no longer be M3's. Fails
  criterion 1.

### Two threads

- **The core thread** (main) owns the `Mpv` handle and waits on its
  events. `MPV_EVENT_SHUTDOWN` (the IPC socket closed, or `quit`) ends
  the helper. It also sets `audio-delay` when the render thread's A/V
  sync asks it to (below): the render thread calls no property.
- **The render thread** owns EGL, the render context and the pool. It
  polls together:
  - the frame socket;
  - libmpv's update signal;
  - a stop eventfd from the core;
  - the fence of the frame in flight.

  The protocol logic is a pure state machine (`helper::session`) that
  returns actions. The frame socket closing ends the thread, which wakes
  the core so the helper exits.

The render context is freed before the core is destroyed, as libmpv
requires. Rejected: one thread with libmpv's wakeup callbacks, because
the core's events would then wait behind rendering, failing criterion 3.

### The fence is waited on in the helper

The protocol carries no fence fd. The helper sends
FrameReady only once the frame's native fence has signalled, and polls
it with the other fds, so the thread never blocks on it. Teno then
applies S5b's readiness check: it polls the dmabuf for POLLIN
(`player::frames::is_readable`) and sends a buffer that is not readable
straight back. A fence fd in the protocol is for a later version, once
the importer can use it.

### Pool, pacing and releases

- **Four slots**, as S5b settled on.
- **Pacing** (spike S5e, `docs/spikes/s5e.md`):
  `block_for_target_time` paces rendering. FrameReady's `pts` is the
  frame's target time from `MPV_RENDER_PARAM_NEXT_FRAME_INFO`, converted
  from mpv's clock to `CLOCK_MONOTONIC` with one offset taken at start
  (mpv's clock is `CLOCK_MONOTONIC` from its own origin). mpv 0.42 gives
  that target in nanoseconds, not the microseconds `render.h` says;
  the render crate's GPU tests pin it. The duration stays 0: the render
  API has none.
- **A/V sync:** Teno reports each frame's presentation
  (FramePresented, protocol version 2). The render thread's `AvSync`
  (`crates/helper/src/pacing.rs`) takes the median of presented minus
  `pts` over at least 60 presentations and 2 s, and when it is more
  than 8 ms from the delay mpv last accepted, hands it to the core
  thread as `audio-delay` (bounded to −100..500 ms); a refused set is
  asked for again at the next window. Redraws go out with `pts` 0 (mpv
  gives them none), and frames that left more than 50 ms after their
  target (a seek, a load, a stall) are not measured: they would measure
  the helper, not the compositor. Reports of another pool are dropped
  by their serial. In S5e's harness the picture was 0.5 to 25 ms late
  without it, depending on how busy the nested compositor was, and about
  0 ms with it; those are the harness's timestamps, not a display's
  (s5e.md), so the real figure comes from the desktop.
  `audio-delay` is the helper's: a user A/V offset, if Teno ever offers
  one, must come to the helper as a term to add.
- **The A/V sync readout:** with `TENO_DEBUG_AVSYNC=1` in Teno's
  environment, that one variable passes to the helper (both sandboxes
  keep it), and the helper prints each full window to standard error:
  count, span, median, p10 and p90 of presented minus target, the
  `audio-delay` applied and any change. Only then is the helper's
  standard error a pipe, which Teno reads into its log at `info` under
  `player::helper`, shown by default. Each line is cut to 512 bytes,
  control characters are replaced, and at most 10,000 lines are logged.
  Rejected: handing the helper Teno's own standard error, which may be
  a terminal a sandboxed process must not hold; and an mpv property
  read over IPC, which would need the core thread to publish every
  window.
- **Releases:** a release frees a slot only when its sequence matches
  the frame last sent in that slot. Unknown and stale releases are
  ignored.
- **Swaps:** `report_swap` is called after each send, not at the
  presentation. S5e measured the presentation-time swap halving the
  frame rate (60 fps played at 30) once the presentation took two
  refreshes: libmpv's flip waits for one more swap after each draw, so
  the next frame was always late. It is what display-sync modes need,
  so those stay off (`video-sync=audio`, mpv's default).

### Teno waits for the helper's hello

`HelperMpv::spawn` sends the hello and waits up to the start timeout for
the answer before anything goes over the IPC. The helper answers only
once its render context exists. A `loadfile` that comes earlier fails
in libmpv (`vo=libmpv`: "No render context set"), which the end-to-end
test hit. A helper that exits or errors here counts as failing to start.

### The start-up report is Teno's own

`HelperPlayer` emits two events. The window player emits only the
first, with `Window`.

- `PlayerEvent::Output(VideoOutput::Helper { render_node, fourcc,
  modifier })` at the first accepted frame. The values are those Teno
  checked, not the helper's claim. When the window player stands in,
  this is `Output(VideoOutput::Window)`.
- `PlayerEvent::Decoder { load, hwdec }` with `hwdec-current`, read over
  the IPC after each load's first playback restart. mpv's "no" becomes
  `None`, so a silent software fallback shows. A helper that does not
  answer holds the player's worker up to the 5 s reply timeout once per
  load. That is off the UI thread and the same wait as M3's commands,
  so it is accepted.

Rejected: a new frame-protocol message. It would only be the helper's
word for something Teno can read or check itself, and it would grow
ADR 0032's surface.

### The fallback

If the helper cannot start, `HelperPlayer` starts the window player
with the options it was given. Without a fallback, the load ends
`Unavailable`. What happens next depends on whether the failure will
repeat (`SpawnError::repeats`):

- **It repeats**: the binary or a folder fails its checks, there is no
  sandbox, mpv overrode a flag, or the helper failed by itself (an error
  message, a hello Teno does not speak, an exit before the hello). The
  window player stays for the player's life.
- **It may pass**: a timeout (no hello, or no IPC reply, in the start
  timeout), or running out of fds, threads or the like. The helper is
  tried again for the next process after a backoff of 2, 4, 8 ...
  seconds, at most a minute. A window player running then is replaced
  at the next load.

Rejected:

- **Sticky on any failure** (this ADR's first version). A slow start
  under load, or a moment out of fds, would cost the helper for the
  player's life.
- **Retrying on every load.** A helper that cannot work (no GPU, no
  libmpv, a sandbox refusal) would make every load pay for the start
  timeout.

### Frames go to a sink

The Wayland importer waits for spike S5b's stall investigation, so
frames go to a `FrameSink` trait. Its documentation carries S5b's rules
for that importer:

- wait on the fence before commit (done by the helper in v1) and check
  readiness;
- release an unready buffer at once;
- never enter sync mode while the buffer on screen is not readable;
- set only the viewport destination, never a source.

Teno's side runs `frame::Session` on a thread of its own. The session
holds the slot states, the pinned dmabuf inode, the serials and a cap
on rejects. Releases from the sink come back to that thread through an
eventfd.

The thread's notices (the first frame's format, the session's end) go
to a channel of the process's own. A session has at most two, so that
channel needs no bound. The worker's inbox only gets a nudge, which may
be dropped when the inbox is full, because the worker reads the
notices after every item anyway. A session that ends before its helper
is logged and reported as `PlayerEvent::FramesEnded { reason }`.

### Shutting a helper down never waits on it

Teno never waits for the helper to close a socket. A taken-over helper
might fork without exec, and under Landlock alone (no PID namespace)
the fork would outlive a SIGKILL of the helper and keep the frame
socket open. So:

- the frame session polls a stop eventfd of Teno's own
  (`frames::Stopper`). Stopping the process, or dropping it after the
  helper exited by itself, writes it and then joins the thread;
- the helper runs in a process group of its own
  (`CommandExt::process_group(0)`, safe std). Teno kills the whole group
  when it kills the helper. When the helper exits by itself, Teno kills
  the group as soon as it sees the exit: `waitid` with `WNOWAIT` keeps
  the helper's zombie, and with it the group's id, until then.

What remains: a fork that calls `setsid` leaves the group and is not
killed. It stays in the helper's Landlock domain, with nothing the
helper could not reach, and Teno no longer waits on it. Under
bubblewrap, the PID namespace ends every process in it when the helper
dies. Rejected: killing every process of the session or uid (that would
kill processes that are not Teno's), and cgroups (they need systemd or
a cgroup delegated to Teno, which it cannot count on).

### Teno never links render

`scripts/link-policy.sh` (run in CI's fmt job) checks
`cargo tree -i render` and `cargo tree -p app` over normal and build
edges, with all features on. Only the helper may depend on render. CI's
test job also builds the app and checks that its `NEEDED` entries
(`readelf -d`) name neither libmpv nor libgbm.

## Consequences

- `HelperProcess` and the helper agree on stdin for the IPC and stdout
  for frames (`crates/player/src/process/helper.rs`, and
  `crates/helper/src/fds.rs`). Changing that is a change on both sides.
- The helper's exit codes are documented in `crates/helper/src/main.rs`.
  Teno does not read them; it sees the process end.
- Without a GPU, CI tests the state machines and the fallback. The
  end-to-end test (`crates/helper/tests/gpu.rs`) runs on renderD128 only.
  It spawns the helper through `HelperPlayer` under `Sandbox::Auto`,
  validates and reads back frames, and checks `hwdec-current` and both
  ways the helper exits.

## What would reopen it

- A frame-protocol version with a fence fd: the helper stops waiting.
- The real desktop measuring a presentation latency below one
  refresh: display-sync with the swap at the presentation could then
  be tried again, with the refresh added to FramePresented.
- A user A/V offset in Teno: it must be added to the helper's
  `audio-delay`, not set over IPC beside it.
- A helper that can fail per file rather than per machine: a failure
  that "repeats" would then cost too much.
- A sandbox for the helper without a PID namespace and without
  Landlock: the `setsid` escape would no longer be contained.
