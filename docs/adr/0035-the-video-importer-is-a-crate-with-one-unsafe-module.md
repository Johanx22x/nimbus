<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0035: The video importer is a crate with one unsafe module

- **Status:** Accepted: the maintainer's decision, 2026-12-23, under the
  owner's M4 delegation. The owner reviews it with the pull request.
- **Date:** 2026-12-23
- **Type:** Two-way door. The importer is one crate behind
  `player::FrameSink` and a handful of calls from the app; its only
  `unsafe` code is one file.

## Context

The player helper (ADR 0034) hands Teno checked dmabufs through a
`FrameSink`. Showing them in Teno's window is what spikes S2 and S5b
proved:

- a `wl_subsurface` of GPUI's surface, placed below it, that takes no
  input;
- a `wp_viewport` with the destination only;
- S2's sync and hold on a resize;
- buffers imported with `create`, a pool of four, and releases sent
  back by slot and sequence;
- S5b's readiness check, and never sync mode while the buffer on screen
  is unreadable;
- a watchdog that kills the helper when GPUI's frames stop behind a
  helper buffer. S5b's stall investigation found that killing the helper
  frees GPUI within 37 to 173 ms.

All of it needs a Wayland connection of our own on GPUI's `wl_display`
(`Backend::from_foreign_display`) and a proxy for GPUI's `wl_surface`
(`ObjectId::from_ptr`). Both calls are `unsafe`, and the workspace
forbids `unsafe` code except in `render/src/ffi/` (ADR 0033).

## Criteria

These were set before the options were compared.

1. **The `unsafe` code is as small as it can be.** It is in one place,
   each block says why it is sound, and `scripts/unsafe-policy.sh`
   allows that place and no other.
2. **The app crate keeps `unsafe_code = "forbid"`.**
3. **S5b's rules can be tested without a compositor**, as a state
   machine.
4. **No new dependency.** Only crates already in the tree through GPUI,
   at GPUI's versions, so that both connections share one libwayland.
5. **Teno never touches the picture.** No copy on the CPU or the GPU:
   the compositor imports the helper's buffers.

## Alternatives

- **Do nothing**: keep M3's separate window. The owner chose video in
  the window for M4 (ADR 0031).
- **A module of `crates/app`.** The app's manifest would have to lift
  `forbid` to `deny` for the whole crate, its largest one. Fails
  criterion 2.
- **A copy into a GPUI texture** (S5b's option b). It measured about
  0.1 ms of GPU time per 4K frame. But GPUI 0.3's renderer cannot import
  a dmabuf without a patch. Fails criteria 4 and 5.
- **GPUI's own connection, without `unsafe`.** GPUI 0.3 exposes only raw
  handles, so there is no safe way to reach it.
- **A crate, `video`, with `unsafe` only in `src/ffi.rs`** (chosen). The
  rest of the crate is safe code: the state machine, the Wayland
  requests and the sink.

## Decision

- **The crate.** `crates/video` has three parts:
  - `src/ffi.rs`, with `borrow(window)`. It returns our connection and
    GPUI's surface. These are the two `unsafe` calls, made only after the
    handles are checked to be Wayland ones; `from_ptr` also checks the
    interface.
  - `src/machine.rs`, with S5b's rules as a pure state machine that
    returns the requests to make.
  - `src/surface.rs`, with `VideoSurface` (`attach`, `place`, `painted`,
    `sink`, `shutdown`) and the `FrameSink` it makes for each helper
    session. One event thread runs our queue and the machine's timers.
    `attach` waits at most 2 s for the compositor's answers, and on
    every error it destroys what it made on GPUI's surface. A main
    device named by its primary node (`card*`) is resolved to the same
    GPU's render node through sysfs.
- **Lints.** As in render: `unsafe_code = "deny"`, with only
  `src/ffi.rs` allowing it, and `clippy::undocumented_unsafe_blocks` on.
  `scripts/unsafe-policy.sh` allows exactly two places,
  `crates/render/src/ffi/` and `crates/video/src/ffi.rs`, and only those
  two crates' manifests.
- **The safety model.** The `wl_display` must outlive our backend, and
  GPUI's `wl_surface` must outlive our uses of it:
  - `VideoSurface::shutdown` joins the event thread and drops every
    Wayland object and every clone of the connection. Sinks the player
    still holds keep only plain state.
  - The app calls `shutdown` when its window closes and when it quits,
    before GPUI's client goes.
  - GPUI's surface is used only from the window's own drawing (`place`,
    `painted`), so the window is alive whenever it is used.

  - **A panic on GPUI's thread.** It unwinds through GPUI, which then
    disconnects its `wl_display` while our event thread may still be
    using it. So the crate installs a panic hook, once, chained to the
    hook before it. On a panic it looks up, through `Weak` references in
    a static, the subsurfaces made on the panicking thread. It stops each
    one's event thread and drops its Wayland objects, before the
    unwinding starts. Panics on other threads, and panics with no
    subsurface alive, are passed on untouched. The hook never waits for
    long: up to 500 ms for the event thread and the state's lock.
    - Residual risk: if the panic happens while GPUI's thread holds the
      Wayland lock (inside a request), or while the event thread waits
      for the state's lock that GPUI's thread holds, the objects cannot
      be dropped there. That leaves a short race with GPUI's disconnect.
    - Rejected: `catch_unwind` around GPUI's run loop. GPUI does not
      return to us, and a panic there would still unwind GPUI's own
      frames first.

  The app has to keep this rule; Rust cannot check it. It is the model
  spike S2 used, and the alternative is no video in the window.
- **Buffers.**
  - The helper renders at a 16:9 size chosen when its session starts,
    from the area's width in physical pixels, between 640 and 3840.
  - The area shows that shape fitted and centred (`video::fit`), and mpv
    letterboxes other shapes inside the buffer.
  - So a resize never stretches the picture and needs no new pool: the
    compositor scales the buffer with the viewport.
- **The buffers on screen.** A buffer is the compositor's from the
  commit that attaches it to its release, so every frame committed and
  not yet released counts as on screen for the readiness rules, not only
  the newest. When the area goes, the subsurface is unmapped and no
  buffer is ever attached again. That buffer goes back to the helper at
  the compositor's release, which follows the unmapping commit; giving it
  back sooner could let the helper draw into a buffer that is still
  being read. When the area comes back, the next frame maps the
  subsurface, through the readiness check.
  - Rejected: attaching the last buffer again on the way back. The
    unmapping commit's release can arrive after that attach, which
    would hand back a buffer that is on screen.
- **Presentation reports** (spike S5e, frame protocol v2). Each commit
  that shows a new frame asks for `wp_presentation_feedback` on our
  subsurface, carrying that frame's `FramePresentation`. The handler takes
  it without the state's lock: `presented` with the time, `discarded`, or
  not shown when it is dropped (a frame never committed, an impossible
  time, a feedback destroyed with the connection). Re-commits of the
  same buffer ask for nothing. When `wp_presentation`'s clock is not
  `CLOCK_MONOTONIC`, no report is taken and every frame counts as not
  shown: the helper's A/V sync then stays off rather than going wrong.
- **Locks.** The state's lock is never held across a Wayland request. The
  requests are worked out under it as owned operations (plane fds copied,
  reports taken), the Wayland objects' own lock is taken, and only then is
  the state's lock let go. So batches still reach the compositor in the
  order the machine made them. The order is always state, then Wayland.
  The event thread dispatches with neither held, and the panic hook needs
  only the Wayland lock to drop the objects.
- **The watchdog.** GPUI's drawing asks for presentation feedback on its
  next commit. The helper is killed when that frame has gone unpresented
  for 1 s **and** a buffer on screen is not readable.
  - While a session is on, the app also starts this watch every 250 ms
    from a GPUI timer, without drawing. An idle window therefore still
    has a watch pending, and a helper whose buffer stalls on screen is
    found while GPUI is idle, not only while the area is drawn.
  - Rejected: presentation feedback on our own subsurface. It is
    legitimately unpresented while the window is hidden or occluded,
    so it could not tell a stalled helper from a hidden window.
  - A late frame while the buffer is readable (a hidden window, a busy
    compositor) cannot be the helper's doing, so it is left alone.
  - The kill goes through `player::process::HelperKill`, which the
    player hands each sink. It signals only a process that has not been
    reaped.
  - The player then uses the window player for the rest of its life, as
    when the helper cannot start. The load that was playing ends as it
    does when mpv crashes.
- **The app.**
  - It attaches a `VideoSurface` to the main window when the window
    opens.
  - While a helper session is live and a file is loaded, the content
    column shows the video area. The area is black, with a hole where
    the video is once a frame is on the subsurface.
  - When a session is live but the area is not drawn, the app places
    the subsurface at an empty rectangle, which unmaps it.
  - The window is transparent only while a frame shows in the area. The
    root paints its background around the hole, not under it.
  - At a fractional scale, the hole is one logical pixel smaller on each
    side than the video, so GPUI's black overlaps the video's edges. At
    1.25, without that, the edge pixels that the compositor and GPUI each
    covered only in part showed the backdrop as a line around the video.
    Rejected: snapping to whole physical pixels, because the viewport's
    destination is in logical pixels, so that works only at some sizes.
  - GPUI draws again each time a frame starts or stops showing, and each
    time a session starts or ends, through a channel from the crate.
    So after a kill the hole closes at once, and no animation frames
    are needed while the first frame is awaited.
  - After `shutdown`, `sink()` gives an inert sink whose frames go
    straight back, and the surface is never live again.

## Consequences

- `docs/process.md` names `video` as the second crate allowed to lift
  the unsafe-code rule.
- `player::FrameSink` gains `helper(HelperKill)`. It is a provided
  method, so existing sinks are unchanged.
- Video in the window needs a Wayland window. On X11 the attach fails,
  and Settings → Player offers only the separate window.
- The end-to-end tests run the real crate in the headless compositor
  (`spikes/headless-compositor/run.sh`), on renderD128 only.
  - One kills the helper as asked.
  - One has the watchdog kill it while GPUI is idle, over a buffer that
    `spikes/hostile-fence` stalls with a write fence.
  - One panics on GPUI's thread.
  - The first two also run with niri at scale 1.25 and check for a seam.
  - `hostile-fence` is a spike of its own, outside the workspace, so its
    Vulkan and ioctl `unsafe` code stays out of the workspace's crates.

## What would reopen it

- GPUI exposes its connection, or imports dmabufs itself. The `unsafe`
  module, or the whole subsurface, would then go.
- A frame-protocol version with a fence fd (ADR 0034). The readiness
  check could then wait on the fence instead of polling.
- Compositors apply sync subsurface commits without waiting on unready
  buffers. The watchdog would then never fire and could go.

## 2026-12-23: the mini player stacks the video above

ADR 0037 adds `Stack` and `VideoSurface::place_stacked`. In the mini
player's box the subsurface is placed above GPUI's surface, with no hole
and an opaque window; in the full view it is below, as above. The
stacking goes out in the geometry's batch, through the same sync hold,
and the compositor applies it with GPUI's next commit. No rule of this
ADR's safety model changes.
