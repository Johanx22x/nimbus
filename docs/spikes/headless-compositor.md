<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# A disposable headless compositor for live Wayland tests

- **Status:** done. `spikes/headless-compositor/run.sh <test-binary>`
  runs one Wayland client against a niri 26.04 (the installed binary,
  the owner's compositor and smithay revision) that the script starts
  itself, nested in a headless labwc, inside a sandbox that cannot
  reach the owner's session. It offers `zwp_linux_dmabuf_v1` v5 with
  feedback on the NVIDIA GPU, `wl_subcompositor`, `wp_viewporter` and
  `wp_presentation`, and frames can be read back from its output.
- **Date:** 2026-12-23
- **Why:** the S5d probe (`docs/spikes/s5d.md`, "Incident") was run on
  the owner's live niri and was followed by that niri aborting. Every
  later live test (S5d's rest, S5b, S5e) goes through this harness.
- **Code:** `spikes/headless-compositor/` (`run.sh`, `inner.sh`,
  `niri.kdl`, `selftest.sh`, test clients `src/bin/hc-check.rs` and
  `src/bin/hc-smoke.rs`).

## The stack

```text
bwrap: own PID, network, IPC, UTS, user and cgroup namespaces
  /        read-only bind of the host
  /run     empty tmpfs   (no /run/user/<uid>: no session sockets, no D-Bus)
  /tmp     empty tmpfs   (no X11 sockets; abstract ones are per network ns)
  /dev     minimal, plus renderD128 and the NVIDIA control nodes only
  $OUT     the one writable dir: runtime dir, logs, results
    labwc 0.20 (wlroots 0.20), WLR_BACKENDS=headless, GLES2 on renderD128
      niri 26.04, winit backend: one window on that labwc, GLES on the
      same NVIDIA GPU, config spikes/headless-compositor/niri.kdl
        the test, WAYLAND_DISPLAY=<niri's socket>
```

`--target labwc` points the test at labwc instead, for a second
implementation (wlroots) of the same protocols.

What each candidate gave (measured or read, on this machine):

| Candidate | Result |
|---|---|
| niri's own headless backend | exists in the source (`src/backend/headless.rs`) but only for niri's tests: not selectable from the command line, no dmabuf global, `import_dmabuf` is `unimplemented!()` |
| niri, winit backend nested in a headless parent | **chosen**: the installed binary, smithay's own dmabuf protocol code, GLES import on NVIDIA; same default feedback as the owner's niri (main device `0xe280`, one tranche, 672 pairs, the same 14 `AB24` modifiers) |
| labwc, wlroots headless backend | works and is the parent; dmabuf v4 with feedback (756 pairs on `0xe280`), the other globals too |
| weston (`--backend=headless`) | not installed; not needed |
| a small smithay compositor in a spike | not needed: niri itself runs |

Installing nothing was needed: bwrap, labwc, niri and grim were
already there.

### Difference from the owner's niri

The owner runs niri's **tty** backend, which imports through smithay's
`MultiRenderer` and may also import on the Intel iGPU for outputs or
copies there. The winit backend imports on one `GlesRenderer` only,
on NVIDIA. So the harness reproduces smithay's protocol handling and
the NVIDIA import exactly, but **not** the cross-device paths; that is
on purpose (no Intel node is reachable), and it is also why it cannot
reproduce the S5d incident, whose abort was in Mesa's Intel driver.
Import failures show up in `niri.log` as
`error importing dmabuf: BindBufferEGLError(EGLImageCreationFailed)`
instead of the tty backend's `DeviceMissing`.

## Isolation and guards

- `bwrap --clearenv`: no `WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, `DISPLAY`,
  `NIRI_SOCKET` or `DBUS_SESSION_BUS_ADDRESS` from the caller.
  `XDG_RUNTIME_DIR` is `$OUT/run` (mode 0700), `HOME` and the XDG dirs
  are under `$OUT/home`.
- The host's runtime dir is not mounted, `/tmp` is empty, the network
  namespace is new (abstract sockets included), so the owner's
  compositor, X server, D-Bus and audio server cannot be reached
  even by a client that ignores the environment.
- Only `/dev/dri/renderD128` and `/dev/nvidia*` exist in `/dev`
  (plus `/dev/udmabuf` with `--udmabuf`). The Intel node
  `renderD129` does not, and `__EGL_VENDOR_LIBRARY_FILENAMES` limits
  EGL to the NVIDIA vendor library, so Mesa is never loaded for EGL.
- `run.sh` refuses (exit 72) when: the instance's runtime dir would be
  inside the caller's `XDG_RUNTIME_DIR`; the test binary or `--out`
  lives under `/tmp`, `/run` or `/dev` (hidden in the sandbox);
  `niri.kdl` does not validate (niri would fall back to its built-in
  config, which spawns programs); it is run as root.
- `inner.sh` refuses (exit 72) when: a display variable leaked in;
  the caller's runtime dir or the Intel node is visible; a socket it
  would hand to the test is not a `wayland-N` name inside `$OUT/run`,
  resolves outside it, or has the device and inode of one of the
  owner's sockets (recorded by `run.sh` before starting, from the
  caller's runtime dir and `/tmp/.X11-unix`).
- Everything dies with `run.sh` (`--die-with-parent`, its own PID
  namespace); `inner.sh` stops labwc and niri by the PIDs it started.

What is **not** isolated: the GPU itself. The NVIDIA GPU is shared with
the owner's desktop, so a GPU hang or a driver fault caused by a test
would still reach it. Tests should import and sample only buffers that
the validator accepts, unless the point is to measure the driver.

## Using it

```sh
cd spikes/headless-compositor
cargo build --release              # hc-check, hc-smoke, hc-mode
./selftest.sh                      # the harness checks itself
./run.sh [--target niri|labwc] [--capture] [--udmabuf] \
         [--settle SECS] [--timeout SECS] [--out DIR] \
         [--quiet] [--labwc-mode WxH@HZ] [--scale S] \
         [--] <test-binary> [args...]
```

For timing runs (S5e):

- `--quiet` turns off labwc's debug log and puts niri at `warn`, unless
  `HC_RUST_LOG` says otherwise. The debug logs can stall the stack on
  disk writeback (s5b.md).
- `--labwc-mode 1280x720@165` sets the headless labwc's output mode
  before niri starts, with `hc-mode` (wlr-output-management). The
  headless backend paces frames with a millisecond timer that restarts
  after each render. "165 Hz" therefore runs at about 160 Hz, and
  "60 Hz" at about 61.3 Hz (s5e.md).
- `--scale 1.25` gives niri's output that scale, through a copy of
  `niri.kdl` in the out dir with an `output "winit"` block.

The test gets `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, `HC_OUT` (the
writable dir), `HC_NIRI_SOCKET` (niri's IPC) and `HC_NIRI_PID`. After
it exits, `run.sh` waits `--settle` seconds (default 3) and then checks
that niri and labwc are still running and that niri still answers on
its IPC socket. Exit status: the test's own if the target compositor
survived; **70** if it died or stopped answering; 71 if the stack did
not start; 72 if a guard refused. `$OUT/result` has the details
(`test_exit`, `niri_alive`, `niri_status`, `niri_responsive`,
`labwc_alive`), next to `niri.log` (`RUST_LOG=niri=debug,smithay=debug`,
override with `HC_RUST_LOG`), `labwc.log`, `test.stdout`, `test.stderr`.

One crash must not hide another, so give each case a fresh instance:
one `run.sh` per case (about 1 s to start the stack).
`spikes/s5d-dmabuf-validate/headless-matrix.sh` is the example.

### Reading frames back

niri implements wlr-screencopy, so `grim` works inside the sandbox.
`--capture` writes `$OUT/frame.png` after the test; a test that needs
its surfaces on screen runs `grim -t ppm -` itself while they are
mapped, as `hc-smoke` does. The output is niri's winit window,
1278x692 here.

### `hc-smoke`: the player's path, end to end

A toplevel with a grey `wl_shm` buffer and a subsurface at (32, 32)
showing a 64x64 LINEAR `AB24` GBM buffer from the NVIDIA node (top
half red, bottom half green, written through `gbm_bo_map`), scaled to
128x128 with `wp_viewport`, imported with `create`. It waits for
`wp_presentation` `presented`, captures, and checks the pixels.
Measured on niri: `red 8064 px (mean y 79.0), green 8064 px (mean y
144.0)`, PASS (126x64 each: the viewport scale filters one column at
the edges into the grey). With `--skip-child` (no buffer on the
subsurface) the same check reports 0 red and fails, so it can see a
missing frame. labwc passes too.

### For S5b and S5e

- S5b (implicit sync, tearing): the stack has no `linux-drm-syncobj`
  on niri either; a client can write into an attached buffer and read
  the output back with grim to see tearing. Fences and timings come
  from `wp_presentation`, which both compositors report. **Those times
  are not vblanks**: nested niri stamps a frame when its own
  `eglSwapBuffers` returns, with refresh 0, so the "latency" is how long
  the swap waited on labwc. It is about 0.5 ms while niri is idle and
  one to two refreshes once it renders at labwc's rate (s5e.md, "The
  harness's presentation times"). Do not take a display latency from it.
- S5e (subsurface geometry, resize, scale): `hc-smoke` is the starting
  point. niri's output scale comes from `run.sh --scale F`, which
  writes an `output "winit"` block into a copy of `niri.kdl` in the
  run's folder. `--backdrop HEX` sets niri's backdrop colour the same
  way, so that a capture can tell the backdrop from the test's pixels
  (the in-window video's seam check uses `--scale 1.25 --backdrop
  ff00ff`). labwc's headless output comes from `WLR_HEADLESS_OUTPUTS`.
- Neither should ever need the owner's session.

Added for S5b: `niri.kdl` sets `gaps 0` and a default column width of
the whole output, so a test window gets a predictable size, and
`run.sh` sets `VK_DRIVER_FILES` to the NVIDIA ICD, so a Vulkan client
in the sandbox can only find the NVIDIA GPU (S5b's hostile-fence test
uses Vulkan to make a fence).

## Self-test

`selftest.sh`, run on 2026-12-23: `hc-check` passes on both
compositors; `hc-smoke` passes on both and fails with `--skip-child`;
a test that kills niri (by `HC_NIRI_PID`) comes back as 70; the
poisoned-socket guard (`--poison-guard`: run.sh records the instance's
own socket as if it were the owner's), a runtime dir inside the
caller's, and a hidden binary path all come back as 72.
