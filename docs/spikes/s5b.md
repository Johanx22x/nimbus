<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Spike S5b: cross-process attach

- **Status:** pass in the headless compositor, with one mitigation that
  must go into the real player (the buffer readiness check, below). The
  7 s compositor stall first seen here was the harness's own debug log
  stuck on disk writeback, not the hostile fence ("The 7 s stall",
  below). The real desktop is not measured yet: the owner checks it by
  hand (end of this page).
- **Date:** 2026-12-23
- **Code:** `spikes/s5b-cross-process` (binaries `s5b` and
  `s5b-helper`), run inside `spikes/headless-compositor/run.sh`.
- **Builds on:** S2 (`spikes/s2-mpv-embed`: GPUI 0.3.0 window, video
  subsurface below it with a viewport, sync/hold on resize), S5a (the
  headless libmpv helper), S5d (the dmabuf wire format and validator).

## Question

Once the frames come from a separate helper process instead of S2's
in-process EGL rendering, does the player still present every frame at
1080p and 4K, 23.976 and 60 fps? What does the extra hop cost, does
early buffer reuse show as torn or wrong frames, does S2's resize path
survive the hop, and does Teno's window survive the helper being
killed? And, from the frame protocol's security review: can a hostile
helper freeze Teno's window with a write fence that never signals?

**Pass criterion, set before measuring:** at least 98 % of the expected
frames presented (`wp_presentation`) in the steady phase at all four
formats with a pool of 4; the hop (helper render to Teno's commit)
under 2 ms at p99; no torn or backward frames in captures; resize keeps
S2's behaviour (holds of about one parent frame, no hold timeouts);
after a kill by PID the GPUI window keeps presenting and the
connection has no protocol error; a hostile fence does not stop GPUI's
frames for more than one hold limit (100 ms).

## How it works

```text
Teno (s5b)                                         helper (s5b-helper)
GPUI window (S2) ── wl_subsurface + wp_viewport     S5a: EGL device, libmpv,
        ▲               ▲                           NVDEC, FBO pool exported
        │ place(): S2   │ attach/commit             as dmabufs
        │ sync/hold     │                                │
        │           Receiver thread ◄── SOCK_SEQPACKET ──┤ TNFB per slot (S5d wire,
        │           validate (S5d)  ◄── SCM_RIGHTS ──────┤   plane fds)
        │           create() only                        │ TNFR per frame
        │           wait on fence                        │   (slot, seq, render time,
        │           commit, feedback                     │    native fence fd)
        │                           ──── TNRL ──────────►│ only reuses a slot
        │           wl_buffer.release forwarded          │ after its release
```

- The socket is a `SOCK_SEQPACKET` socketpair; the helper gets its end
  as stdin. All socket code is rustix (`src/proto.rs`, no unsafe).
- The helper allocates the pool once, at the video size, and sends one
  S5d message per slot. Teno runs the S5d validator on each (fd facts
  plus the subsurface's own `get_surface_feedback`), then imports it
  with `zwp_linux_buffer_params_v1.create`, never `create_immed`.
- Each frame is a 32-byte message with the slot, a sequence number,
  the helper's `CLOCK_MONOTONIC` render time and a native fence fd. By
  default Teno polls the fence (up to 100 ms) before it attaches.
- `wl_buffer.release` goes back to the helper as a 16-byte message.
  With a pool of 4, the helper renders into the next released slot;
  with none free it waits up to 200 ms, then skips the frame.
- Resize: the pool stays at the video size and only the subsurface's
  position and viewport destination change (S2's viewport mode). S2's
  sync/hold runs unchanged: sync mode, geometry, commit, hold until the
  parent's presentation feedback (at most 100 ms). Frames that arrive
  during a hold are released straight back without being shown.
- Only the viewport destination is ever set, never a source rectangle,
  so the fatal `wp_viewport.out_of_buffer` cannot happen.
- **Readiness check (the mitigation, on by default):** before a commit,
  Teno polls the dmabuf fd for `POLLIN`, which is what niri's dmabuf
  blocker waits for. A buffer that is not ready within 2 ms is released
  back without being committed. And `place()` does not use sync mode
  while the buffer on screen is not ready: it changes the geometry in
  desync mode and accepts one frame of mismatch.
- The test pattern (`gen-media.sh`) carries the frame number in the
  top and bottom bands as coloured blocks; the bench grabs the screen
  with grim (wlr-screencopy) 8 to 20 times a second and decodes both
  bands (`src/pattern.rs`). Different numbers in one capture mean a
  torn frame; a lower number than the last one means a wrong frame.
- The bench (`src/main.rs`) runs phases: steady (8 s), resize (10
  panel width changes, 600 ms apart), the hostile cases, and kill (the
  helper killed by the PID Teno spawned it with, then 2 s of watching).

## Setup

- RTX 5070 (render node renderD128), NVIDIA 620.85.02 driver, libmpv with
  NVDEC; HEVC test media at 1080p and 2160p, 23.976 and 60 fps, made by
  `gen-media.sh` (hevc_nvenc, cq 18).
- Headless harness: labwc 0.20 headless outside, niri 26.04 (winit
  backend) inside, both on the NVIDIA GPU, one 60 Hz output.
  `niri.kdl` now gives the window the whole output; `run.sh` limits
  Vulkan to the NVIDIA ICD.
- Every case is a fresh harness (`run-matrix.sh`). The numbers below
  are run m3, with the readiness check on; run m1 (the same cases
  without it, before the hostile work) agrees except where noted.

## Results

### Steady, resize, kill (m3)

| case | steady presented | hitches | hop p50/p99 ms | commit→present p50 ms | resize presented | hold p50/max ms | held drops | captures frames/torn/backward | early reuse | window survived kill |
|---|---|---|---|---|---|---|---|---|---|---|
| 1080p 23.976 | 192/192 (100 %) | 0 | 0.09/0.46 | 22.0 | 95.9 % | 16.2/32.3 | 6 | 283/0/0 | 0 | yes |
| 1080p 60 | 476/480 (99.2 %) | 17 | 0.09/0.37 | 23.8 | 94.2 % | 32.4/33.1 | 20 | 119/0/0 | 0 | yes |
| 2160p 23.976 | 192/192 (100 %) | 0 | 0.35/0.75 | 21.5 | 95.9 % | 16.3/32.4 | 6 | 283/0/0 | 0 | yes |
| 2160p 60 | 481/480 (100 %) | 12 | 0.33/0.66 | 23.6 | 94.4 % | 32.3/32.4 | 19 | 139/0/0 | 0 | yes |
| 2160p 60, pool 3 | 460/480 (95.8 %) | 32 | 0.35/0.64 | 23.9 | 95.0 % | 32.4/32.6 | 18 | 138/0/0 | 0 | yes |
| 2160p 60, no fence wait | 479/480 (99.8 %) | 13 | 0.02/0.08 | 24.0 | 94.7 % | 32.5/33.2 | 20 | 112/0/0 | 0 | yes |
| 2160p 60, pool 3, reuse without release | 476/480 (99.2 %) | 16 | 0.33/0.64 | 23.8 | 95.0 % | 32.4/32.7 | 18 | 120/0/0 | 13 | yes |
| same, no fence wait | 479/480 (99.8 %) | 14 | 0.02/0.07 | 23.6 | 93.9 % | 32.3/32.5 | 19 | 119/0/0 | 12 | yes |
| 2160p 60, no kill (clean shutdown) | 476/480 (99.2 %) | 16 | 0.35/0.58 | 23.9 | 94.4 % | 32.4/32.6 | 20 | 122/0/0 | 0 | — |

- "Hop" is the helper's render time (stamped after the fence is
  created) to Teno's commit, both on `CLOCK_MONOTONIC`. At 2160p60 it
  splits as socket 0.02 ms p50, fence wait 0.30 ms p50 (0.60 p99), then
  0.01 ms to commit. Without the fence wait the hop is 0.02 ms.
- Render to presentation is about 24 ms p50, 32 ms p99 at 60 fps; almost
  all of it is commit to presentation in the nested winit-in-labwc
  stack (one 60 Hz frame plus labwc's frame). That part is not the hop
  and will be different on the real desktop.
- Hitches are frame gaps over 1.5 periods; at 60 fps on a 60 Hz output
  a frame that misses its vblank shows as one. Presented frames are
  all distinct (`distinct` equals `presented` in every case).
- The helper's own report (clean-shutdown case): 911 frames sent, 909
  releases, 2 stalls waiting for a release, no frame given up, render
  0.42 ms p50 and 1.18 ms p99, `hwdec-current` nvdec. With 4 slots niri
  holds 2 and the helper almost never waits.
- First frame presented 369 ms after the helper was spawned (4K).
- Resize: about 94–96 % of the frames presented during the resize
  phase; the missing ones are the held drops, one or two per geometry
  change, which is S2's hold doing its job. Holds last one parent frame
  (16 ms at 24 fps content, 32 ms at 60 where the parent's frame
  follows a video frame); no hold ever reached the 100 ms limit.
- Kill: after `kill` by PID Teno sees the socket close, detaches the
  video, and GPUI keeps presenting (125–129 frames in the next 2 s on a
  60 Hz output); no protocol error on the connection, niri fine.
- Run m1 differed in two cases, both once: pool 3 presented 88.3 %
  and pool 3 with early reuse and no fence wait 45.4 % (a 4.3 s gap).
  Three reruns of the latter gave 99.4–99.8 %; the 4.3 s gap was not
  seen again. Pool 3 varies between 88 and 96 %; pool 4 never went
  under 98.7 %.

### Early reuse

With `--ignore-release` the helper reuses slots round-robin; Teno
counts a commit of a slot it still holds as early reuse (12 or 13 per
run with pool 3). No capture showed a torn or backward frame. That
does **not** prove early reuse is harmless: the reused slot is the one
niri has already replaced on screen, so the overwrite lands in a
buffer niri is not sampling, and grim samples only a few times a
second. The design keeps the rule anyway: a slot is reused only after
its release.

### Hostile fence

The helper keeps the dmabufs, so it can add an implicit write fence
whenever it wants. The test helper does this on request with a Vulkan
sync_file that stays pending for 3 s (a timeline semaphore wait that
the host signals later; `src/hostile_fence.rs`), put on the dmabuf
with `DMA_BUF_IOCTL_IMPORT_SYNC_FILE`. It checks that the sync_file is
still pending 50 ms later and that the dmabuf fd is no longer readable,
and both were true every time. Three cases:

- **hostile-desync:** the next frame carries the fence; Teno commits
  it in desync mode.
- **hostile-resize:** the same, then four geometry changes while the
  fence is pending, through S2's sync/hold path.
- **hostile-late-resize:** the fence goes on the buffer that is
  already on screen (committed and applied), then four geometry
  changes.

Measured as GPUI's longest gap between its own presentation events
over the 4.5 s after the request (normal: 33 ms, two 60 Hz frames).

| case | without readiness check | with readiness check |
|---|---|---|
| hostile-desync | GPUI fine (33.5 ms); the video's commit is held by niri until the fence signals (3.0 s commit to presentation) | GPUI fine (33.6 ms); the frame is not committed (1 not-ready drop) |
| hostile-resize | **GPUI frozen 2.9 s** (until the fence signals): the sync subsurface's blocked state holds the parent's commit; our 100 ms hold limit does not help | GPUI fine (32.7 ms); the frame is not committed |
| hostile-late-resize | GPUI fine (33.1 ms): no new buffer is committed, so niri adds no blocker | GPUI fine (33.0 ms); sync mode skipped 4 times |

Repeated: hostile-resize without the check froze GPUI for 2.86–2.92 s
in 21 of 21 runs; with the check it never did (4 of 4).

**The 7 s stall** (first seen in one run without the check, in which
niri's whole event loop stopped for 7 s) is **not caused by the
fence**. Investigated on branch `m4/s5b-stall` with `stall-loop.sh`,
which reruns a case in fresh harnesses and, when niri's log stops
growing for 2.5 s, dumps every thread's state, wchan and syscall plus
`eu-stack` of niri, Teno and the helper:

- Runs: 14 runs × 6 rounds without the check (84 of each hostile
  case), 19 runs × 3 rounds with it (57 of each, plus 304 race tries),
  6 runs of fine race sweeps (600 tries), and a control of 3 runs (300
  tries) with the same race steps but a fence that signals at once.
- Stalls of 2.8–4.9 s were caught 5 times, all in runs with the
  check on, which never froze GPUI on a fence otherwise, and one of
  them **in the control**, where no fence stays pending.
- They happened **at the same instant in different harnesses**:
  17:10:21 in three independent compositors (control, race sweep,
  with-check loop), 17:13:30 in two. Separate niri instances do not
  share any client buffer, so the cause is outside them: both moments
  fall in heavy disk activity of this session (release builds of the
  spike, copies and deletes of 4 GB build trees; `/proc/pressure/io`
  showed 6 % over 5 minutes afterwards).
- In 4 of the 5 first dumps niri's main thread is in state D,
  `wchan=folio_wait_bit_common`, in `write(2)` to stderr from its
  `tracing` subscriber: the harness runs niri at `niri=debug,smithay=debug`
  (8–22 MB of log per run) into a file on btrfs, and an append to a
  page under writeback waits for that writeback. In the fifth, niri
  is in `eglSwapBuffers` waiting on labwc, which also logs at debug
  level to the same disk.
- Synthetic load did not reproduce it (20 GB of buffered writes with
  `sync` in 50 s, and reflinked copies of a build tree): the trigger
  is a writeback-latency spike, not throughput. So the harness can
  stall on its own; read single multi-second gaps in harness results
  with that in mind, and use `HC_RUST_LOG=warn` for timing runs.

**Killing the helper ends a fence freeze.** With a fence meant to stay
pending for 10 minutes and the hostile-resize freeze in place, killing
the helper by PID brought GPUI's next frame 37 and 173 ms later (2
runs): the driver completes the dead process's fence. A watchdog that
kills the helper when GPUI's own frames stop bounds any such freeze.

**Racing the check on purpose.** The helper puts the fence on a normal
frame 0 to 1400 µs after sending it (coarse steps of 200 µs, fine steps
of 10 µs from 0 to 190 µs), around Teno's fence wait, POLLIN check and
commit, then Teno resizes while it is pending. With the fence up to
about 30 µs after sending, the check catches it (frame not committed);
from about 100 µs it lands after the commit and `place()` skips sync
mode; in between, either. In a quiet run (40 tries) every try was one
of the two. In 904 tries with the check, GPUI froze for the fence's
whole duration in none; the 200–1100 ms gaps seen in 4 % of tries also
show in the control (3 %) and line up with the stalls above. What the
two checks do not cover is a fence added after both of them and before
niri reads Teno's commit, timed to a resize: not provoked here, and
bounded by the watchdog.

**Cost of copying (option b).** `s5b-helper --copy-bench` imports an
exported 4K dmabuf through EGL, as Teno would, and blits it into a
second buffer only it holds, with a native fence after each copy (300
copies, incompressible content, RTX 5070):

| | GPU time (timer query) | submit to fence signalled | CPU submit |
|---|---|---|---|
| 3840x2160 | 0.096 ms p50, 0.106 p99 | 0.12 ms p50, 0.42 p99 | 0.016 ms p50 |
| 1920x1080 | 0.018 ms p50, 0.019 p99 | 0.04 ms p50, 0.27 p99 | 0.006 ms p50 |

A cleared single-colour buffer copied in 0.058 ms at 4K: the driver's
compression makes flat content cheaper, hence the noise. With a
pending write fence on the source, the copy still finished at once:
NVIDIA's GL does not wait on a dmabuf's implicit fence, so the copy
cannot be stalled by the helper either (it can only copy a frame the
helper is still writing, its own picture).

What (b) would take in Teno: an EGL device-platform context on the
render node, on Teno's receiver thread (GPUI renders with Vulkan and
is not touched); a pool of 4 Teno-owned textures exported as dmabufs
(S5a's export path), 4 × 33 MB more GPU memory at 4K; per frame,
import the helper's slot once, blit, fence, wait, then attach Teno's
buffer, so the compositor only ever sees buffers the helper cannot
fence. The unsafe part is the EGL/GL FFI that S5a and this spike
already wrap (about 400 lines, `ffi.rs`, `gpu.rs`, `copy_bench.rs`),
now in Teno's own process.

## Findings

1. The hop is cheap: 0.3–0.7 ms p99 at 4K with the fence wait, under
   0.1 ms without. At 4K60 the helper renders in 0.42 ms p50. The
   process boundary does not cost frames.
2. Pool of 4 is the size: with 3, the helper waits for releases often
   enough to lose 4–12 % of 4K60 frames in this stack; with 4 it lost
   at most 1.3 %.
3. The fence wait is cheap (0.3 ms p50 at 4K) and is the only thing
   that orders the helper's GPU work before niri samples the buffer:
   niri has no explicit sync. Without it, nothing went wrong in these
   captures, but that is the same weak evidence as for early reuse, so
   the wait stays.
4. S2's resize path works unchanged with the hop, because the helper
   is not on it: the pool stays at the video size and the compositor
   scales it. Resize costs one or two dropped frames per change.
5. Killing the helper is harmless to Teno's window.
6. **A hostile helper can freeze Teno's window** through S2's sync
   mode: a buffer committed with a write fence that never signals
   blocks the subsurface's state, and in sync mode niri then holds the
   parent's commit too. The readiness check stops this in every run.
7. The readiness check costs one zero-timeout `poll` per frame; with
   it on, m3 matches m1.
8. The one whole-compositor stall was the harness's debug log blocked
   on disk writeback; it happened as well with no pending fence.
9. A fence freeze ends when the helper dies (37–173 ms).
10. Copying each frame into a Teno-owned buffer costs 0.1 ms of GPU
    at 4K and 133 MB of GPU memory, and the copy does not wait on
    implicit fences on this driver.

## Decisions

- **Fixed pool at the video size, scaled by `wp_viewport`.** Rejected:
  reallocating the pool on every resize. That needs every slot back
  first, a pool generation in the wire format (S5d has none), and puts
  the helper on the resize path, for no gain while the compositor can
  scale. Left for S5e if scale or HDR need it.
- **Pool of 4.** Rejected: 3 (measured losses above), more than 4
  (more GPU memory at 4K for nothing measured).
- **Wait on the fence before commit.** Rejected: trusting implicit
  sync (niri does not wait on the helper's fence before sampling; the
  wait is what makes the ordering certain). Rejected: waiting on the
  CPU in the helper (moves the same wait to the other process and
  serialises the helper).
- **Frames during a hold are released, not queued.** Rejected:
  caching the newest frame and attaching it after the hold. It would
  save one frame per resize step but adds state to the hold path;
  measured cost now is 1–2 frames per change.
- **Readiness check on by default, in two places:** never commit a
  buffer whose dmabuf is not readable (release it back instead), and
  never enter sync mode while the buffer on screen is not readable.
  Rejected: relying on the 100 ms hold limit (it releases our hold, not
  niri's blocked transaction: measured 2.9 s freeze); never using sync
  mode (loses S2's resize correctness for every helper). Copying each
  frame into a buffer Teno owns is not rejected: it is the fallback
  if the check plus a watchdog are not enough (measured above).
- **Viewport destination only, never a source rectangle.**

## Limits of this measurement

- Nested headless stack: one 60 Hz winit output inside labwc. Commit
  to presentation (about 24 ms) and the hitch counts are this stack's,
  not the real desktop's. The hop numbers do not depend on it.
- Captures sample the screen 8 to 20 times a second through two
  compositors; they would miss a tear that lasts one frame. They found
  none.
- The readiness check has a gap: the helper can add a fence after
  Teno's poll and before niri's pre-commit hook. Provoked on purpose
  (904 tries): the second check in `place()` covered every try that
  landed there. A fence added after both checks and timed to a resize
  was not provoked.
- The real desktop runs niri's DRM backend, which can scan a client
  buffer out directly. A fence added to a buffer on a plane could then
  hold the output's page flips, which no client-side check sees. Not
  testable in this harness; the watchdog bounds it, copying removes it.
- Video only, no audio; one output, scale 1.
- The new hostile-fence helper code and the guard that refuses any
  device other than the NVIDIA render node were exercised only on
  their normal path.

## Risks

- The harness can stall for seconds on its own debug logging under
  disk load; timing runs should set `HC_RUST_LOG=warn`.
- Destroying the Vulkan instance in the test helper left its EGL
  display uninitialised (`EGL_NOT_INITIALIZED` on the next EGL call);
  the test helper now keeps it until exit. Test code only.

## What the owner should look at on the real niri

Only the normal path; no hostile cases, no kill. The window opens on
the current workspace and closes by itself after about 20 s.

1. The video shows the frame-number pattern (red and blue blocks top
   and bottom, grey ramp between) and moves smoothly, at 4K60.
2. The pattern fills the area between the header, the side panel and
   the footer, with the "GPUI overlay" label drawn on top of it.
3. During the resize phase (the side panel jumps between two widths
   about every 0.6 s) the video edge follows the panel with no gap, no
   strip of old content and no frame where video and panel disagree.
4. No flicker or black frames during the steady phase.
5. The window closes on its own and the desktop is unaffected
   afterwards.
6. Afterwards, from the JSON it prints: `node` is
   `/dev/dri/renderD128`, steady `presented_pct` near 100, and
   `render_to_present` p50, which is the real desktop's number that
   this page could not measure.

## Run it on the real desktop (normal path only)

Only after the owner agrees. Builds and media first:

```sh
cd spikes/s5b-cross-process
./gen-media.sh /var/tmp/teno-s5b/media
CARGO_TARGET_DIR=/var/tmp/teno-s5b/target cargo build --release
/var/tmp/teno-s5b/target/release/s5b \
    --file /var/tmp/teno-s5b/media/count-2160p60.mkv \
    --size 3840x2160 --fps 60 \
    --phases steady,resize --no-capture \
    --out /var/tmp/teno-s5b/desktop > /var/tmp/teno-s5b/desktop.json
```

(Make `/var/tmp/teno-s5b/desktop` first.) Pool 4, fence wait and the
readiness check are the defaults. The binary refuses to run unless the
compositor's main device is the NVIDIA render node.

## Run it in the headless compositor

```sh
cd spikes/s5b-cross-process
./gen-media.sh /var/tmp/teno-s5b/media
CARGO_TARGET_DIR=/var/tmp/teno-s5b/target cargo build --release
CARGO_TARGET_DIR=/var/tmp/teno-s5b/target \
    ./run-matrix.sh /var/tmp/teno-s5b/media /var/tmp/teno-s5b/m3
```

One case, by hand:

```sh
../headless-compositor/run.sh --settle 3 --timeout 120 --out /var/tmp/teno-s5b/one \
    /var/tmp/teno-s5b/target/release/s5b \
    --file /var/tmp/teno-s5b/media/count-1080p60.mkv --size 1920x1080 --fps 60 \
    --no-capture --no-readiness-check \
    --phases hostile-desync,hostile-resize,hostile-late-resize,kill
```

The stall loop and the copy benchmark:

```sh
CARGO_TARGET_DIR=/var/tmp/teno-s5b/target RUN_TIMEOUT=200 ./stall-loop.sh /var/tmp/teno-s5b/stall 30 \
    --file /var/tmp/teno-s5b/media/count-1080p60.mkv --size 1920x1080 --fps 60 \
    --no-capture --no-readiness-check --hostile-repeat 6 \
    --phases hostile-desync,hostile-resize,hostile-late-resize,kill
# race sweep with the check; --race-fence-ms 0 is the control
... --race-iters 100 --race-steps 20 --race-step-us 10 --phases hostile-race,kill
# a fence pending for 10 minutes, then the helper killed
... --no-readiness-check --phases hostile-kill
# copy cost, no compositor needed
__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/10_nvidia.json \
VK_DRIVER_FILES=/usr/share/vulkan/icd.d/nvidia_icd.json \
    /var/tmp/teno-s5b/target/release/s5b-helper --copy-bench \
    --node /dev/dri/renderD128 --size 3840x2160 --iters 300
```
