<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Spike S5e: pacing and A/V sync across the helper hop

- **Status:** pass, with a design that differs from the plan's. Reporting
  the swap to mpv at the real presentation (the plan) breaks playback
  whenever the presentation takes longer than about one refresh. Keep the
  swap on send. Use the forwarded presentation feedback for A/V sync
  only, by moving `audio-delay`. Display-sync modes stay off. Measured
  only in the headless compositor; the real desktop is still to check.
- **Correction (2026-12-24):** the harness's presentation times are not
  vblank times. Nested niri stamps a frame "presented" when its own
  swap returns, and the latency below (9–25 ms) is how long that swap
  waited on the host compositor, which depends on how busy niri is. An
  idle niri reports 0.5 ms. See
  [The harness's presentation times](#the-harnesss-presentation-times).
  The A/V numbers measure that clock, not a display.
- **Date:** 2026-12-23
- **Code:** `spikes/s5b-cross-process` (S5b's spike, extended: binaries
  `s5b` and `s5b-helper`, `gen-av-media.sh`, `s5e-matrix.sh`,
  `s5e-analyze.py`), run inside `spikes/headless-compositor/run.sh`
  with the new `--quiet`, `--labwc-mode` and `--scale` options.
- **Builds on:** S5b (the hop, the readiness check, S2's resize sync and
  hold over the hop), S5a (the headless libmpv helper).

## Question

Teno shows the helper's frames on a subsurface and gets
`wp_presentation` feedback for each one. The plan's questions:

- Should that feedback go back to the helper and on to
  `mpv_render_context_report_swap`?
- Does `video-timing-offset=0` or a display-sync mode do better?
- How smooth are 23.976 fps on a 165 Hz output, and 60 fps?
- Do audio and picture line up?
- Do resize and fractional scale 1.25 still work with the extra hop?

**Pass criteria, set before measuring:**

- **Cadence.** At least 99 % of the content frames stay on screen for
  floor or ceil of (refresh / fps) refreshes, and no frame is skipped in
  steady playback (the clip's start excluded).
- **Judder.** The residual of the presentation times against a straight
  line is no more than the unavoidable quantisation, which is the
  refresh period / √12 when fps is not a divisor of the refresh.
- **A/V.** The picture's content time minus the audio clock at its
  presentation is within ±10 ms at the median, with an SD below one
  refresh.
- **Resize and scale.** S5b's numbers hold: ≥ 98 % presented, holds of
  about one parent frame, no hold timeouts, no torn or backward frames.

## What was built

- **Presentation feedback, forwarded.** Teno now sends the fate of every
  frame the helper sent: a new spike message, `TNPF`, carrying the
  sequence, the fate (1 presented, 2 discarded by the compositor, 4 not
  committed), the presentation time and the refresh. The helper can call
  `report_swap` on it (`--swap present`) instead of right after the send
  (`--swap send`, S5b's way and the production helper's).
- **mpv options.** `--mpv K=V` sets any option. `display-fps-override=auto`
  takes the rate from the feedback's refresh. niri's winit backend
  reports 0, so the helper falls back to an estimate from 120
  presentation intervals.
- **`--block`** sets `MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME`.
- **`--repeat-skip`.** For display-sync, a frame that mpv marks as a
  repeat is not drawn again. Teno is asked to commit the buffer already
  on screen again (`TNRP`), and that commit's feedback counts as the
  swap.
- **`--av-comp`.** `audio-delay` follows the median lateness of 60
  presentations (presented minus mpv's target time), with 4 ms of
  hysteresis.
- **`--readback`.** The helper reads one row of each frame back and
  decodes the test pattern's frame number. Each presentation then has a
  content time.
- **Media** (`gen-av-media.sh`). The S5b frame-number pattern at 1080p,
  23.976 and 60 fps. A white band flashes once per content second, with
  a 100 ms, 1 kHz beep at the same instant, in Opus 48 kHz audio.
- **Analysis** (`s5e-analyze.py`):
  - the refresh, fitted from the presentation intervals;
  - the refreshes each content frame stayed on screen, as a histogram;
  - the judder residual;
  - the A/V offset: N / fps minus mpv's `audio-pts` (interpolated) at the
    presentation of frame N;
  - mpv's own `avsync`.
- **Harness.**
  - `run.sh --labwc-mode 1280x720@165` sets the headless labwc's output
    mode through wlr-output-management (`hc-mode`) before niri starts.
  - `--scale 1.25` adds an `output "winit"` block to a copy of `niri.kdl`.
  - `--quiet` turns off labwc's debug log and puts niri at `warn`.
  - Every timing run used `HC_RUST_LOG=warn`, one fresh harness per case.
  - Every run waited until the 1-minute load was below 16.

The audio clock comes from `ao=null`. The sandbox has no sound server,
which is on purpose. `ao=null` still runs mpv's audio clock: it emulates
a device with a buffer and a latency. A real device's latency is
reported to mpv the same way, so the result carries over. A device
whose latency report is wrong is a separate question.

## The output's real refresh

The headless backend can be asked for 165 Hz and reports 165 Hz. It
paces frames with a millisecond timer that restarts after each render,
so the period is 6 ms plus the render time. Fitted from the
presentation times, the outputs ran at:

| asked | got | period |
|-------|-----|--------|
| 165 Hz | 158–162 Hz, typically 160 | 6.25 ms |
| 60 Hz | 60.4–61.7 Hz, typically 61.3 | 16.3 ms |

The intervals jitter by a few tenths of a millisecond. niri's winit
output itself claims "1278x692 @ 60.000 Hz", and `wp_presentation`'s
refresh field is 0.

So the 165 Hz case is really 23.976 fps on about 160 Hz: 6.67 refreshes
per frame, against 6.88 at a true 165. That is just as fractional, so
the cadence question is the same. The "60 Hz" case has 60 fps content
on 61.3 Hz, about 2 % apart, so one frame in about 50 is doubled. That
is the content and display rates disagreeing, not the hop.

The commit-to-presentation latency of this nested stack:

| output | p50 | p95 | in refreshes |
|--------|-----|-----|--------------|
| 61 Hz | 24.4 ms | 32 ms | 1.5–2 |
| 160 Hz | 8.9 ms | 11.8 ms | about 1.5 |

These latencies are the harness's, not a display's, and they depend on
the load on niri: see the next section.

## The harness's presentation times

A later run of the importer (m4/importer, `crates/app/tests/in_window.rs`)
in the same harness saw presentation about 0.4 ms after its commit and
1.2–2.3 ms after the helper's target, so its `audio-delay` stayed at 0.
Both are right: they measure the same fake clock under different loads.

**What niri reports.** niri 26.04's winit backend (`src/backend/winit.rs`,
`render`) calls `presented(get_monotonic_time(), Refresh::Unknown, 0,
Kind::empty())` on every feedback right after `self.backend.submit()`,
that is after `eglSwapBuffers` returns. There is no vblank and no
refresh behind it (hence the 0 refresh). niri also renders as soon as a
client commits; its own comment says it should wait for the host's
frame callback and does not.

**What makes it late.** A swap returns at once while niri renders less
often than the host (labwc) repaints. Once niri renders at about the
host's rate, each swap waits for the host's frame callback for the
previous one, and the stamp includes that wait: one to two host
refreshes. In this spike GPUI asked for an animation frame on every
render, so the parent window committed on every refresh and niri was
always at the host's rate. The in-window test draws only when its script
asks, so niri was idle between video frames.

**Measured** (`send-audio-b1`, 12 s steady, `--quiet`, 2026-12-24;
`s5e-matrix.sh` with `S5E_APP=--idle-parent` and `S5E_NO_MODE=1`;
c2p is commit to presentation, p50 / p99):

| parent | labwc mode | content | output | c2p ms | presented − target ms | A/V ms |
|--------|-----------|---------|--------|--------|-----------------------|--------|
| animated | 1280x720@60 | 24 fps | 60 Hz | 23.1 / 32.9 | 25.1 | −25.0 |
| animated | 1280x720@60 | 60 fps | 60 Hz | 24.7 / 33.2 | 25.3 | −25.5 |
| animated | 1280x720@165 | 24 fps | 165 Hz | 10.0 / 13.5 | 10.6 | −10.7 |
| animated | 1280x720@165 | 60 fps | 165 Hz | 9.9 / 16.9 | 11.0 | −11.1 |
| idle | 1280x720@60 | 24 fps | 60 Hz | **0.49 / 1.25** | **1.2** | −1.3 |
| idle | 1280x720@60 | 60 fps | 60 Hz | 21.1 / 32.3 | 23.5 | −23.5 |
| idle | 1280x720@165 | 24 fps | 165 Hz | **0.48 / 1.53** | **1.1** | −1.3 |
| idle | 1280x720@165 | 60 fps | 165 Hz | **0.48 / 1.83** | **1.5** | −1.6 |
| animated | default | 24 fps | 60 Hz | 24.4 / 32.5 | 24.9 | −25.0 |
| animated | default | 60 fps | 60 Hz | 25.3 / 32.9 | 26.2 | −26.4 |
| idle | default | 24 fps | 60 Hz | **0.49 / 2.29** | **1.4** | −1.5 |
| idle | default | 60 fps | 60 Hz | 22.4 / 32.8 | 24.4 | −24.4 |

- **The flags do not matter.** `--labwc-mode` against labwc's default
  mode changes nothing. Neither does the refresh asked for, beyond
  scaling the wait.
- **Sync vs desync does not matter.** Every steady phase here commits
  the subsurface in desync mode, as the importer does between resizes.
- **The load does.** With an idle parent the latency is 0.5 ms, unless
  the video alone keeps niri at the host's rate: 60 fps on 60 Hz waits
  as the animated case does. 60 fps on 165 Hz does not.
- **The refresh the analysis fits is meaningless when niri is idle**
  (it reported 71 and 180 Hz): the stamps then follow the commits, not
  any refresh.

**What still holds, and what does not:**

- **Cadence and judder** were measured with an animated parent, so the
  stamps were the host's frame callbacks: a regular clock at labwc's
  timer. They show that the hop and the blocking render pace frames as
  they should. They do not show what a display does.
- **Swap at presentation halving the frame rate** needs a latency of
  about two refreshes. That was the harness's wait, not a display's. The
  mechanism (libmpv's flip waiting for one more swap, below) is real
  and in mpv's source, so the design keeps the swap on send. A display
  whose latency is below one refresh would tolerate it, but nothing is
  lost by not using it.
- **The A/V compensation** works on the latency it is given: it
  followed 25 ms, 10 ms and, in the importer's run, 1–2 ms (so 0, inside
  the hysteresis). **How late a real display is was not measured here,
  and cannot be in this harness.** niri's DRM backend reports the page
  flip's time with the real refresh, so the real desktop is where the
  number comes from.
- **Tests that assert a latency in the harness** depend on niri's load.
  The in-window test's "audio-delay stays at 0" holds for 24 fps with an
  idle window, and would read about 25 ms with a 60 fps clip on 60 Hz.

## Checking it on the real desktop

The owner's niri must not get test requests. So nothing new talks to
it; the check is the app playing a file as a user would, with a
readout. Proposed, in order of cost:

1. **The applied delay, as it is now.** Johan's hand test reads
   `audio-delay` over the app's IPC after 5 s of steady playback.
   Nonzero means the median lateness was over 8 ms. Zero means only
   that it was under 8 ms; that alone cannot tell 1 ms from 7 ms.
2. **A debug readout of the measurement** (small, production-safe):
   when an environment variable such as `TENO_DEBUG_AVSYNC=1` is set,
   the helper logs each full window to its stderr log: sample count,
   span, median, p10/p90 of presented minus target, and the delay
   applied. This uses the same reports Teno already sends, and adds no
   request to the compositor. It gives the real latency on niri's DRM
   output at Johan's refresh.
3. **An end-to-end check by eye and ear**, if 2 shows a latency worth
   correcting: play `gen-av-media.sh`'s flash-and-beep clip full screen
   and film the screen and speaker with a phone's slow-motion camera,
   with the compensation on and off (off by forcing `audio-delay` over
   IPC after the window). The flash-to-beep offset in the video is the
   true A/V error, sound device latency included. That is the only
   measure that does not trust a compositor's timestamp.

None of these imports a buffer, opens a test client or sends a Wayland
request beyond what the app does in normal playback.

## Results

Each case played 20 s of steady playback; the first 1.5 s were skipped.
Modes:

- `send-audio`: S5b's way. `report_swap` right after the send, render
  not blocking, `video-sync=audio`.
- `send-audio-b1`: the production helper's way. The same, but render
  blocks until the target time.
- `-comp`: with `--av-comp`.
- `present-*`: `report_swap` when the frame's feedback comes back.
  `-cN` reports N swaps up front, to allow N frames in flight. That
  turned out to change nothing, see below.
- `*-resample`, `*-vdrop`: `video-sync=display-resample` or
  `display-vdrop`, with `display-fps-override=auto` and `--repeat-skip`.

Columns:

- **cadence:** the share of content frames shown for k refreshes.
- **off-ideal:** frames shown for a count other than floor or ceil.
- **lost:** content frames never shown.
- **judder SD:** the residual's SD against the quantisation floor.
- **A/V:** video minus audio, median ± SD. Negative means the picture
  is late.
- **mpv est. fps:** the display rate mpv estimated from the swaps.

### The production pacing, with and without compensation

| case | Hz | cadence | off-ideal | lost | judder SD / floor (ms) | A/V (ms) | mpv drops |
|------|----|---------|-----------|------|------------------------|----------|-----------|
| send-audio-b1 24 fps | 160 | 7: 62 %, 6: 38 % | 0.2 % | 0 | 1.88 / 1.82 | −9.4 ± 1.9 | 6 |
| send-audio-b1 24 fps | 61 | 3: 55 %, 2: 45 % | 0 % | 0 | 4.76 / 4.72 | −24.4 ± 4.8 | 6 |
| send-audio-b1 60 fps | 160 | 3: 66 %, 2: 34 % | 0 % | 0 | 1.85 / 1.81 | −9.4 ± 1.9 | 11 |
| send-audio-b1 60 fps | 61 | 1: 98 %, 2: 2 % | 0 % | 21 | 4.71 | −25.5 ± 4.7 | 14 |
| send-audio-b1-comp 24 fps | 160 | 7: 68 %, 6: 32 % | 0.2 % | 0 | 2.78 / 1.80 | **+0.1 ± 2.9** | 6 |
| send-audio-b1-comp 24 fps | 61 | 3: 52 %, 2: 48 % | 0.2 % | 0 | 7.49 / 4.78 | **+0.1 ± 7.9** | 6 |
| send-audio-b1-comp 60 fps | 160 | 3: 66 %, 2: 34 % | 0 % | 0 | 1.83 / 1.81 | **+0.1 ± 1.8** | 13 |
| send-audio-b1-comp 60 fps | 61 | 1: 98 %, 2: 2 % | 0 % | 22 | 6.67 | **−0.7 ± 6.7** | 13 |

What the table shows:

- **Cadence.** It is the ideal one: 6/7 refreshes for 23.976 on 160 Hz,
  and 2/3 on 61 Hz. Judder sits at the quantisation floor, so the hop
  adds no judder.
- **Lost frames.** The 21 at 60 fps on 61.3 Hz are the two rates
  disagreeing: 61.3 refreshes against 60 frames per second.
- **A/V without compensation.** The picture is late by the
  commit-to-presentation latency: about 9 ms at 160 Hz and 25 ms at
  61 Hz. Meanwhile mpv's `avsync` reads 0.0 ms in every case, because mpv
  takes the frame as shown at its target time. Nothing in the render API
  can tell it about the compositor's latency.
- **A/V with compensation.** The offset is about 0 ms at the median.
- **Judder SD with compensation.** It is higher because the
  `audio-delay` change shifts the video timeline once (24 fps: one
  change, 25.3 ms at 2.7 s). The residual fit sees that step. The
  cadence is unchanged.
- **A beat at 60 fps on 61.3 Hz.** The lateness swings between 20 and
  31 ms, because the two rates beat about once every 0.8 s. A window of
  60 frames (1 s) chased it with 12 changes in 20 s, each an audio
  resync. The production version therefore averages over at least 2 s
  and uses 8 ms of hysteresis.

S5b's way (`send-audio`, render not blocking) also cadences well, but
frames go out early. A/V is +17 ms at 24 fps on 61 Hz and +32 ms at
160 Hz, so the picture leads, by however much the VO happened to draw
ahead. Blocking for the target time is what makes the lateness constant
and so possible to compensate.

### Swap at presentation (the plan), and display-sync

| case | Hz | cadence | lost | A/V (ms) | mpv drops | mpv est. fps |
|------|----|---------|------|----------|-----------|--------------|
| present-audio 24 fps | 160 | 7: 68 %, 6: 32 % | 0 | −9.2 ± 1.9 | 6 | – |
| present-audio 24 fps | 61 | 3: 55 %, 2: 45 % | 0 | −24.2 ± 4.7 | 4 | – |
| present-audio 60 fps | 160 | 3: 67 %, 2: 32 % | 1 | −10.8 ± 2.2 | 14 | – |
| **present-audio 60 fps** | 61 | 2: 100 % | **570** | −35.8 ± 5.6 | **625** | – |
| present-audio-c2-comp 60 fps | 61 | 1: 91 %, 2: 9 % | 251 | −0.2 ± 7.9 | 262 | – |
| present-audio-c3-comp 60 fps | 61 | 2: 100 % | 339 | −1.2 ± 10.3 | 391 | – |
| present-resample-c2 24 fps | 160 | 6: 49 %, 8: 20 %, 7: 17 % | 67 | −13.7 ± 29 | 71 | 80.1 |
| present-resample-c2 24 fps | 61 | 2, 6, 4 … | 161 | −133 ± 70 | 164 | 30.2 |
| present-resample-c2 60 fps | 160 | 3: 66 %, 2: 34 % | 14 | −25.5 ± 6.3 | 25 | 159.3 |
| **present-resample-c2 60 fps** | 61 | 2: 100 % | **577** | −47.7 ± 11 | **630** | **30.2** |
| present-vdrop-c2 24 fps | 61 | 2, 4, 6 … | 163 | −131 ± 69 | 169 | 30.7 |
| send-resample 24 fps | 160 | — | 585 | runs away | 9 | **16353** |

**Why swap-at-presentation fails.** libmpv's `flip_page` (vo_libmpv.c,
mpv 0.42.0) does three things:

1. It sets `expected_flip_count = flip_count + 1` when it draws a frame.
2. After the render it waits, up to 200 ms, until `flip_count` reaches
   that.
3. It waits only if `report_swap` was ever called.

So the VO thread cannot flip the next frame until *one more* swap comes
after the current draw. Reporting extra swaps up front (`-cN`) changes
nothing, because the target is relative to the count at draw time.

When the presentation takes about two refreshes, as here at 61 Hz, the
next swap comes about one frame after the target. At 60 fps every frame
is then late. mpv drops every other one and plays at 30 fps: 570 of 1100
frames lost.

At 24 fps there is room between frames, so `present-audio` holds. But it
gains nothing over the swap on send: the same cadence and the same
lateness.

**Display-sync** (`display-resample`, `display-vdrop`) needs a swap
per refresh, repeats included. Three things matter:

- **It needs a display rate.** vo_libmpv answers no
  `VOCTRL_GET_DISPLAY_FPS`, so without `display-fps-override` mpv
  silently falls back to audio sync. The helper must give the rate.
- **With the swap on send, it runs away.** Repeats flip at once, and mpv
  estimated 1000 to 16000 Hz.
- **With the swap at presentation, it holds only below one refresh.** It
  then needs a presentation latency below one refresh. At 160 Hz with
  9 ms (1.5 refreshes) and at 61 Hz with 24 ms, mpv measured half the
  rate (30 or 80 Hz) and lost frames.
  - It did hold for 60 fps on 160 Hz, but the A/V was 25 ms worse than
    in audio mode.
  - The first runs also had a spike bug of their own: a 10 ms condvar
    wait in the helper delayed each swap. Moving to an eventfd fixed it.
    Only the `c2` rows are after the fix.

**`video-timing-offset=0`** changed nothing measurable in audio mode
(present-audio-vto0 matches present-audio row for row). With render
blocking for the target time, the offset only moves when the core hands
the frame to the VO, not when it is shown.

### Resize and fractional scale, with the extra hop

The production pacing with compensation, 23.976 fps, the output at
160 Hz, S5b's `steady,resize` phases (eight width changes with S2's
sync and hold):

| scale | steady presented | resize presented | hitches | worst gap | holds p50 / max | hold timeouts | torn / backward |
|-------|------------------|------------------|---------|-----------|-----------------|---------------|-----------------|
| 1 | 100.1 % | 98.7 % | 2 | 88.5 ms | 6.2 / 12.4 ms | 0 | 0 / 0 (408 captures) |
| 1.25 | 100.1 % | 98.7 % | 2 | 88.9 ms | 6.2 / 12.7 ms | 0 | 0 / 0 (372 captures) |

- The scale was confirmed with `niri msg outputs` inside the harness:
  "Scale: 1.25", logical 1022x553.
- Cadence over the run: 6/7 with 1.1–1.4 % off-ideal (the resize
  phase's holds).
- A/V: +0.3 ± 3.0 ms.
- The two hitches are S5b's: frames dropped while a hold is up
  (`held_drops` 2).

## Decision

Production keeps the swap on send and makes the pacing explicit:

1. **The render thread blocks for the target time** (as now) and calls
   `report_swap` after each send (as now). It is measured: the ideal
   cadence, judder at the quantisation floor, at 160 and 61 Hz, 23.976
   and 60 fps.
2. **FrameReady's `pts_ns`** carries the frame's target display time on
   `CLOCK_MONOTONIC`, converted from mpv's clock. mpv 0.42's
   `NEXT_FRAME_INFO.target_time` is in **nanoseconds** of
   `mpv_get_time_ns`, not the microseconds `render.h` documents. In
   vo_libmpv.c, `target_time = frame->pts`, in mp_time_ns units. The
   spike measured an offset of about 1000x when it was read as µs. The
   render crate's `target_time_us` is renamed and documented.
3. **A new Teno→helper message, FramePresented** (protocol version 2),
   carries:
   - each frame's fate (presented, discarded, not shown);
   - the presentation time (`CLOCK_MONOTONIC` ns);
   - the frame's pool serial, slot and sequence.

   (The spike also sent the refresh. Production leaves it out until
   display-sync needs it: the review of PR #70.)

   Teno's importer reports it through the frame's `FrameRelease`.
4. **The helper compensates A/V.** The render thread measures presented
   minus `pts_ns` over a window of at least 2 s, and at least 60
   presentations. When the median moves by more than 8 ms, it asks the
   core thread to set `audio-delay` to it. The render thread itself
   still calls no property, as ADR 0034 requires.
5. **`video-sync` stays `audio`; display-sync stays off.**
   - Display-sync would need the swap at presentation, which needs a
     presentation latency below one refresh.
   - The helper would have to give mpv the display rate.
   - Repeats would need a recommit protocol (the spike's `TNRP`).

   Revisiting display-sync on real hardware would add the refresh to
   FramePresented (a new protocol version).

**Rejected:**

- **Swap at presentation (the plan).** It halves the frame rate when
  the latency is two refreshes, and gains nothing when it is less.
- **Swap on send with render not blocking (S5b).** A/V depends on how far
  ahead the VO draws, so it cannot be compensated.
- **Display-sync modes.** See above.
- **`video-timing-offset=0`.** No effect.
- **Compensation in Teno**, setting `audio-delay` over IPC from the
  player worker. Teno has the same data, but the worker would need a
  new path from the frames thread. The helper already has the target
  times on its own clock.
- **Doing nothing.** A/V was 9–25 ms late here under load, though that
  is the harness's clock (see above), and it is unknown on real outputs. Tens of milliseconds of picture lag is said to be noticeable,
  but no threshold was checked for this page.

## Risks and open questions

- **Not measured on the real desktop** (a DRM output, a sound server).
  The harness cannot measure a display's latency (see above). The
  owner's checklist, done as in "Checking it on the real desktop":
  - commit-to-presentation latency, from the helper's debug readout;
  - whether niri reports a real refresh;
  - A/V with a real audio device, by camera if the readout shows a
    latency worth correcting.
- **`audio-delay` belongs to the user too.** If Teno ever offers an A/V
  offset, it must go to the helper as a user term that the compensation
  adds to. Otherwise one would overwrite the other.
- **Each `audio-delay` change is a small audio resync.** The 2 s window
  and the 8 ms hysteresis keep that to one change at start-up in steady
  playback, and one after a change of output or rate.
- **mpv's `target_time` units.** The code is right for mpv 0.42.0. A
  later mpv that fixes either the header or the code would change the
  meaning. The render crate's test pins the unit against
  `mpv_get_time_ns`.
- **The test runs at about 160 Hz, not 165 Hz,** with sub-millisecond
  jitter. That is a harsher case than a real output for judder. Its
  presentation latency is not a display's at all (see above).
