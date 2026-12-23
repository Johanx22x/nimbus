<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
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
helper first checks both socket types. It then moves the frame socket
to a close-on-exec fd and points fd 1 at stderr, so a stray print from a
library cannot reach either channel.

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
  the helper.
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

Version 1 of the protocol carries no fence fd. The helper sends
FrameReady only once the frame's native fence has signalled, and polls
it with the other fds, so the thread never blocks on it. Teno then
applies S5b's readiness check: it polls the dmabuf for POLLIN
(`player::frames::is_readable`) and sends a buffer that is not readable
straight back. A fence fd in the protocol is for a later version, once
the importer can use it.

### Pool, pacing and releases

- **Four slots**, as S5b settled on.
- **Pacing:** `block_for_target_time` paces rendering for now, and
  FrameReady's `pts` is 0 ("as soon as possible"). Proper pacing
  belongs to spike S5e.
- **Releases:** a release frees a slot only when its sequence matches
  the frame last sent in that slot. Unknown and stale releases are
  ignored.
- **Swaps:** `report_swap` is called after each send.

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
  `None`, so a silent software fallback shows.

Rejected: a new frame-protocol message. It would only be the helper's
word for something Teno can read or check itself, and it would grow
ADR 0032's surface.

### The fallback

If the helper cannot start (no hello, a failed flag read-back, a spawn
error), `HelperPlayer` starts the window player with the options it was
given, and stays on it for the player's life. Without a fallback, the
load ends `Unavailable`. Rejected: retrying the helper on each load. A
helper that failed once (no GPU, no libmpv, a sandbox refusal) will
fail again, and every load would pay for the start timeout.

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

### Teno never links render

`scripts/link-policy.sh` (run in CI's fmt job) checks
`cargo tree -i render` and `cargo tree -p app` over normal and build
edges. Only the helper may depend on render.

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
- S5e's pacing: `pts` and `block_for_target_time` change.
- A helper that can fail per file rather than per machine: the sticky
  fallback would then cost too much.
