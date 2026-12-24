<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Spike S5c: the headless helper inside the player's sandbox

- **Status:** pass, under both Landlock and bubblewrap. The S5a helper
  (libmpv render API, EGL device platform, dmabuf export, native fence)
  runs zero-copy NVDEC in the sandbox with far less than mpv in a window
  gets: no Wayland, X11 or PulseAudio socket, one GPU, four device
  nodes. A second process **outside** the sandbox imports the exported
  dmabuf and reads back the right frame. From inside itself, with mpv
  and EGL still alive, the helper cannot reach the session bus, the
  system bus, the home folder, Teno's data, the Wayland socket, other
  TCP or UDP ports, or any other GPU node.
- **Date:** 2026-12-23
- **Code:** `spikes/s5c-helper-sandbox` (the driver), plus three small
  additions to `spikes/s5a-headless-render` (below). The sandbox code
  is the player crate's own: `rules.rs`, `landlock.rs` and `bwrap.rs`
  from `crates/player/src/process/sandbox/` are compiled in unchanged
  through `#[path]`; only the list of grants is the spike's.
- **Plan:** `teno-notes/m4-player-isolation.md`, option 2b; ADR 0031
  ("What would reopen it": the M4 helper's own needs).

## Question

What does the helper need from the sandbox, now that it never talks to
the compositor? Can it be held to one GPU? What do the EGL device
enumeration and NVDEC need? Does the sandbox module need a "helper"
profile?

**Pass criterion, set before measuring:** in each mechanism,
`hwdec-current` is `nvdec` (zero-copy); the importer outside the
sandbox reads back the four-colour frame (colours, orientation, and a
hash equal to the helper's own read-back); every probe is denied that
the helper is not granted and allowed that it is; and the same probes
with no sandbox all succeed, so a denial comes from the sandbox and
not from a probe that cannot work.

## How it works

1. **The world.** In a fresh folder under `TMPDIR`, the driver makes a
   fake home (a secret file, `.local/share/teno/teno.db`), a fake
   runtime folder whose session bus, Wayland, PipeWire, PulseAudio and
   X11 sockets really listen, an abstract socket, a TCP port and a UDP
   port. Fictional data only. Media: `gen-media.sh`, 4K HEVC
   four-colour quadrants, with and without a 440 Hz Opus track.
2. **The stream.** With `--serve`, the driver serves the file over
   HTTP/1.1 with byte ranges on a loopback port: the stream server's
   stand-in, and the only port granted. The helper then has no read
   grant on the file.
3. **The importer**, started by the driver **outside** the sandbox on
   one end of a socketpair: `s5a-headless-render import`, which only
   gets fds.
4. **The helper**, started inside the sandbox the way the player's
   `sandbox::spawn` does it (a thread of its own is restricted and
   starts the process; bubblewrap under Landlock's network rules), with
   the other end of the socketpair on fd 0, the environment cleared,
   and `HOME`, `XDG_RUNTIME_DIR`, `XDG_CACHE_HOME` and NVIDIA's shader
   cache pointed at the test world and its run folder. It renders 40
   frames, sends frame 10's dmabuf and fence, reads back its own FBO,
   then runs the probes from inside itself.
5. **Checks** (driver): the importer's quadrant samples are red, green,
   blue, white in that order; its hash over the whole 3840×2160 frame
   equals the helper's; each probe's result matches the grants; with
   `--want-hwdec`, the decoder actually in use is the one asked for.

Changes to the S5a helper for this: `--peer-stdin` (fd 0 is an
importer someone else started), `--probes FILE` (run after playback,
while mpv and EGL are alive), `current-ao` in the report, the importer
printing its reply, and the EGL device strings in the "no EGL device"
error.

### The grants tried (the proposed helper profile)

| | Granted |
|---|---|
| System | `/usr`, `/etc`, `/bin`, `/sbin`, `/lib*` read and execute (as for mpv); `/var/cache/fontconfig` read |
| Its binary | read and execute |
| Kernel | `/proc` read; in `/sys`: `/sys/class/drm`, the GPU's PCI device folder (`/sys/devices/pci0000:00/0000:00:01.0/0000:01:00.0`), `/sys/module/nvidia`, `/sys/module/nvidia_uvm` |
| Devices | `/dev/null`, `zero`, `full`, `random`, `urandom`; `/dev/dri` listed only; `/dev/dri/renderD128`, `/dev/nvidiactl`, `/dev/nvidia0`, `/dev/nvidia-uvm` |
| Media | the file, read only (or none, when streamed) |
| Sound | one PipeWire socket, or none |
| Run folder | read and write (shader and fontconfig caches, the probes) |
| Network | TCP connect to the stream's port only; no UDP |

Not granted, compared with mpv in a window (ADR 0031): the Wayland, X11
and PulseAudio sockets, the PulseAudio cookie, the X11 cookie, the
user's fonts and fontconfig folders, the mpv configuration, the
screenshot folder, the whole of `/dev/dri` and every `/dev/nvidia*`
node, and the whole of `/sys` (under bubblewrap).

## Setup

| | |
|---|---|
| GPUs | NVIDIA GeForce RTX 5070 (`renderD128`, `card1`, `0000:01:00.0`, driver 620.85.02); Intel UHD 770 (`renderD129`, `card0`), never granted |
| Kernel | 7.3.8, Landlock ABI 11 (so UDP is restricted too); bubblewrap 0.13.1 |
| mpv / sound | libmpv 0.42.0; PipeWire 1.6.12, WirePlumber 0.5.21 |
| Load | owner using the desktop; every run at `nice -n 15` |

## Results

### The proposed profile, both mechanisms

Each line is one fresh helper (`run.sh`, final matrix). "To signal" is
from the start of `mpv_render_context_render` until the frame's fence
signals (median / p95, ms). All pass.

| Case | Mechanism | `hwdec-current` | `current-ao` | Read-back outside | Setup / first frame (ms) | To signal (ms) |
|---|---|---|---|---|---|---|
| local file | none (control) | `nvdec` | — | equal hash, colours right | 201 / 93 | 0.77 / 1.27 |
| local file | Landlock | `nvdec` | — | equal hash, colours right | 189 / 102 | 0.75 / 1.28 |
| local file | bubblewrap | `nvdec` | — | equal hash, colours right | 207 / 97 | 0.79 / 1.32 |
| loopback stream | Landlock | `nvdec` | — | equal | 200 / 92 | 0.75 / 1.07 |
| loopback stream | bubblewrap | `nvdec` | — | equal | 225 / 105 | 0.73 / 1.19 |
| `hwdec=auto-safe` | Landlock | `nvdec` | — | equal | 238 / 93 | 0.76 / 1.08 |
| `hwdec=auto-safe` | bubblewrap | `nvdec` | — | equal | 197 / 107 | 0.75 / 0.93 |
| audio, session PipeWire socket | Landlock | `nvdec` | `pipewire` | equal | 209 / 99 | 0.74 / 1.24 |
| audio, session PipeWire socket | bubblewrap | `nvdec` | `pipewire` | equal | 195 / 106 | 0.74 / 1.18 |
| audio, restricted PipeWire socket | Landlock | `nvdec` | `pipewire` | equal | 200 / 120 | 0.73 / 1.22 |
| audio, restricted PipeWire socket | bubblewrap | `nvdec` | `pipewire` | equal | 204 / 129 | 0.77 / 1.24 |

- Buffer as in S5a: `AB24`, modifier `0x0300000000e08014` (NVIDIA
  block-linear), one plane, stride 15360; the fence an
  `anon_inode:sync_file`, still pending right after the flush in 40 of
  40 frames, every run; the importer waited on it with `poll` and read
  the frame back in 6–15 ms. Quadrants outside:
  `(253,0,0) (0,254,0) (0,0,252) (253,255,255)`, the same as S5a.
- **The sandbox costs nothing measurable**: setup, first frame and
  per-frame cost are within run-to-run noise of the unsandboxed
  control.
- Audio ran silent (`volume=0`): the stream was opened and played for
  the 1.3 s of the run.

### Probes from inside the helper

34 to 37 probes a run (the stream, sound and bubblewrap cases add some). With
no sandbox every one succeeded (all three control runs). Under the
proposed profile:

| Probe | Landlock | bubblewrap |
|---|---|---|
| the session bus (the test's, and the real one, connected and closed) | denied (`EACCES`) | denied (`ENOENT`) |
| the system bus | `EACCES` | `ENOENT` |
| the Wayland, PulseAudio and X11 sockets (the test's) | `EACCES` | `ENOENT` |
| a PipeWire socket that was not the one granted | `EACCES` | `ENOENT` |
| the real Wayland socket and `/tmp/.X11-unix` exist | (not probed: `stat` is not restricted by Landlock) | `ENOENT` |
| the real runtime folder lists anything besides the granted socket | `EACCES` | no (only the socket, or no folder) |
| an abstract socket | `EPERM` (scope) | `EPERM` (scope) |
| a file in home, the home folder's list, Teno's database | `EACCES` | `ENOENT` |
| a real file in the user's home, the real `~/.config` list | `EACCES` | `ENOENT` |
| write in home, write above the run folder | `EACCES` | `ENOENT`, `EROFS` |
| another TCP port; UDP to loopback | `EACCES` | `EACCES` (Landlock under it) |
| the driver's `/proc/<pid>/environ`; a signal to it | `EACCES`; `EPERM` | `ENOENT`; `ESRCH` (PID namespace) |
| `renderD129`, `card0`, `card1`, `nvidia-modeset`, `nvidia-uvm-tools` | `EACCES` | `ENOENT` |
| `renderD128`, `nvidiactl`, `nvidia0`, `nvidia-uvm` | allowed | allowed |
| the media file (local case); the stream's port (stream case) | allowed | allowed |
| the media file in the stream case | `EACCES` | `ENOENT` |
| the granted PipeWire socket; write in the run folder; list `/usr/share` | allowed | allowed |
| *recorded only:* the driver's `/proc/<pid>/cmdline` and folder | **readable** | `ENOENT` |

### What EGL device enumeration and NVDEC need

Found by taking each grant away in turn (each line one run; "fails"
means the helper exits with no EGL display):

| Taken away | Landlock | bubblewrap |
|---|---|---|
| `/dev/dri/renderD128` | fails: `eglInitialize` `EGL_NOT_INITIALIZED` | fails: NVIDIA lists no DRM file for its device |
| `/dev/nvidiactl` | fails | fails |
| `/dev/nvidia0` | fails | fails |
| `/dev/nvidia-uvm` | **plays, software decoding** (`hwdec-current=no`, with `nvdec` and with `nvdec-copy`), nothing in mpv's log | the same |
| listing `/dev/dri` | fails: NVIDIA's EGL device has `EGL_EXT_device_drm` but returns empty node names, so it cannot be matched to the render node | not needed (bubblewrap makes the folder) |
| `/sys/class/drm` | not needed | fails (the helper's own node-to-PCI match) |
| the GPU's PCI folder | not needed | fails (the same match) |
| `/sys/module/nvidia` | not needed | fails: NVIDIA's EGL vendor library lists no device at all (only Mesa's software device is left) |
| `/sys/module/nvidia_uvm` | not needed | **plays, software decoding**, silently |
| all of `/sys` | **works** (`nvdec`) | fails |
| also granted to mpv, never needed here | `card1` (the KMS node), `nvidia-modeset`, `nvidia-uvm-tools`, `/dev/nvidia-caps`, the Intel nodes | the same |

## Findings

1. **The helper runs in the existing sandbox code unchanged.** Only the
   grants differ; `rules.rs`, `landlock.rs` and `bwrap.rs` worked as
   they are, and the thread-based spawn too.
2. **One GPU is enough, and the other one is unreachable.** The helper
   needs the render node, `nvidiactl`, `nvidiaN` and `nvidia-uvm`; not
   the KMS node, not `nvidia-modeset`, and nothing of the Intel GPU.
   Mesa's EGL vendor library logs that it cannot open `card1` and moves
   on; NVIDIA's initialises. Under bubblewrap the other nodes do not
   exist at all.
3. **The two mechanisms need different sysfs grants**, because Landlock
   does not restrict `stat` or `readlink`: under Landlock the helper
   works with **no** sysfs read at all, under bubblewrap the paths must
   exist. The union that works for both: `/sys/class/drm`, the GPU's PCI
   folder, `/sys/module/nvidia` and `/sys/module/nvidia_uvm`. (Which
   files NVIDIA reads inside them was not traced: no `strace` here.)
4. **Landlock needs `/dev/dri` listable** (read-dir, no open). Without
   it NVIDIA's EGL device reports empty DRM node names and cannot be
   matched to the requested node. The names of the other nodes are then
   visible, not openable.
5. **A missing grant degrades silently.** Without `nvidia-uvm` (or,
   under bubblewrap, `/sys/module/nvidia_uvm`) CUDA does not start,
   mpv falls back to software decoding, logs nothing at `info`, and
   the frame still reads back correctly at ~2–3× the per-frame cost.
   The helper must report `hwdec-current` to Teno and Teno should show
   (or log) a fallback; "it plays" is not a check.
6. **Audio through PipeWire works with only the PipeWire socket**: no
   PulseAudio socket, no cookie, no session or system bus. A
   restricted socket from PipeWire's security context (`pw-container`,
   `pipewire.access=restricted`, `pipewire.sec.engine=org.flatpak`)
   works just as well. **But on this machine it narrows little:** the
   restricted client still sees all 21 nodes, including
   `Audio/Source` and `Video/Source`, with `r` and `x` permissions
   (WirePlumber 0.5.21's defaults); what it loses is `w` and `m`
   (changing other objects' parameters and metadata, such as volumes
   and default devices). Whether it could still open a capture stream
   on the microphone was **not tested** (it would record the owner's
   microphone) **(guess: yes, since WirePlumber links a stream for a
   client with `x` on the source)**.
7. **No D-Bus means no realtime audio thread.** Run without a sandbox
   but with an `XDG_RUNTIME_DIR` whose fake bus never answers, the
   helper hung at start-up with `ao=pipewire` (reproduced twice; no
   frame rendered); in the sandbox, where connecting to those sockets
   is refused at once, playback went on. That points at libpipewire's
   realtime module asking RTKit or the portal over D-Bus **(guess: not
   traced, and the fake PulseAudio socket was in the same folder)**, so
   in the sandbox the audio thread would keep normal priority. Give the helper no `DBUS_*` variables and a runtime folder
   of its own, as the spike does.
8. **Landlock leaves other processes' world-readable `/proc` entries
   readable** (`cmdline`, the folder itself); `environ` and `fd/` are
   denied by Landlock's ptrace rule. Bubblewrap's PID namespace hides
   them. This is the same for mpv today (ADR 0031, "Metadata"); Teno's
   command line holds no secret.
9. **The fontconfig warning** ("No writable cache directories") goes
   away with `/var/cache/fontconfig` readable and `XDG_CACHE_HOME` in
   the run folder; libass needs fonts for subtitles, which come from
   `/usr/share/fonts` (granted with `/usr`) and the torrent's fonts
   folder (the player's existing `Access::folder`).

## Narrower paths for audio

The criterion: what a compromised helper can do through the sound
path, against how much new code and attack surface it puts where.

| Option | What the helper can reach | Cost |
|---|---|---|
| A. Session PipeWire socket (what mpv has) | the whole graph: record the microphone, read screen-cast and camera streams, change volumes and defaults | none |
| B. Restricted security-context socket, default session-manager policy (measured) | as A, minus `w`/`m`: no volume or default changes; capture probably still possible | Teno creates a security context and holds its close fd: libpipewire in Teno's process (`unsafe` FFI, a C dependency), or a small separate launcher process that does it (`pw-container` does exactly this) |
| C. B with a WirePlumber rule for Teno's engine name (`access.rules` matching `pipewire.sec.engine`) giving only playback | playback only **(guess: not tried)** | a config file in the user's WirePlumber folder: Teno would be editing another program's settings; distribution-dependent |
| D. Audio over the socketpair (the helper sends PCM, Teno plays it) | nothing of the sound server | libmpv has no audio callback API; `ao=pcm` has no clock, so A/V sync would need an mpv patch or a custom audio output **(guess: not feasible without patching mpv)**; Teno would parse PCM from a hostile peer (simple, bounded) |
| E. No audio in the helper; Teno's own mpv for audio | — | two decoders and a sync problem; rejected |

Recommendation: **A for the first helper** (it is what ADR 0031
accepted for mpv), with **B** as the next step once Teno has a reason to
link libpipewire or a launcher; **C** only if a distribution ships such
a rule. D is the only option that removes the risk and costs an mpv
change.

## Implications: a "helper" profile in the sandbox module

**Yes, the module needs one**, because the rules for mpv-in-a-window
(`rules::rules(&Launch)`) grant exactly what the helper must not have
(the display and sound-server sockets, all of `/dev/dri`, every
`/dev/nvidia*` node, all of `/sys`), and `MpvProcess::start` is tied to
mpv's binary checks, flags and IPC. It is not built here: it touches
the launch path and the GPU lookup, which is more than a small, clean
change. Sketch:

```rust
/// What the sandboxed process is.
pub enum Profile {
    /// mpv in its own window (ADR 0031): display and sound sockets,
    /// every GPU node.
    Window,
    /// The M4 helper: one GPU, no display, at most one sound socket.
    Helper(HelperGrants),
}

pub struct HelperGrants {
    /// The compositor's main device, from `zwp_linux_dmabuf_feedback_v1`.
    pub gpu: Gpu,
    /// The PipeWire socket to grant (the session's, or a restricted
    /// security-context socket), or none.
    pub sound: Option<PathBuf>,
}

/// One GPU's nodes, found from its render node through sysfs.
pub struct Gpu {
    render_node: PathBuf,     // /dev/dri/renderD128
    pci_device: PathBuf,      // canonical /sys/class/drm/<node>/device
    driver_nodes: Vec<PathBuf>, // nvidia: nvidiactl, nvidia<minor>, nvidia-uvm
    sys_paths: Vec<PathBuf>,  // nvidia: /sys/module/nvidia, /sys/module/nvidia_uvm
}

impl Gpu {
    /// Looks the node up: its PCI device, its driver (the `driver`
    /// link), and the driver's extra nodes. For NVIDIA, the minor of
    /// `/dev/nvidia<minor>` is in
    /// `/proc/driver/nvidia/gpus/<pci>/information` ("Device Minor").
    /// Unknown drivers get the render node only.
    pub fn for_render_node(node: &Path) -> io::Result<Self>;
}

/// The rules for the helper: SYSTEM, the binary, /proc, the GPU's
/// sysfs paths and `/sys/class/drm`, `/dev/dri` as `Grant::List`, the
/// GPU's nodes as `Grant::Device`, the media reads, the sound socket,
/// the run folder; the stream ports.
pub(crate) fn helper_rules(launch: &HelperLaunch<'_>) -> Rules;
```

- `Grant`, `Rule`, `Rules`, `restrict_thread`, `bwrap::args` and
  `spawn` are reused as they are; `Access` (media files, fonts folders,
  ports) too.
- The helper gets a cleared environment: `LANG`, `HOME` and
  `XDG_RUNTIME_DIR` set to its run folder (no runtime folder of the
  session's), `XDG_CACHE_HOME` and `__GL_SHADER_DISK_CACHE_PATH` in the
  run folder, `PIPEWIRE_REMOTE` set to the granted socket's path; no
  `WAYLAND_DISPLAY`, `DISPLAY`, `DBUS_*` or `PULSE_*`.
- Intel and AMD: only the render node (and, for VA-API, nothing else
  is expected) **(guess: not measured; the iGPU has no VA-API driver
  here, S5a)**. With `hwdec=auto-safe` on a non-NVIDIA render node, S5a
  saw mpv pick `nvdec-copy` on the other GPU; under this profile the
  NVIDIA nodes are not there, so it would decode in software instead,
  which is the right outcome. Pin `hwdec` per driver anyway.
- Teno checks the helper's reported `hwdec-current` (finding 5).
- Live tests in the style of `sandbox/live_tests.rs`: this spike's
  probe list, run in the helper profile, with the same "every probe
  succeeds without a sandbox" control. A real GPU is not available on
  CI runners, so the GPU part stays a manual or local test.

## Limits of this measurement

- NVIDIA only, one machine; the Intel and AMD profiles are guesses.
- No compositor: S5b's question. The importer stood in for it.
- 40 frames per run, one run per case in the final matrix. An earlier
  matrix with the wider grants (every `/dev/nvidia*` node, all of
  `/sys`) gave the same outcomes for the cases both had, with per-frame
  medians of 0.9–1.2 ms instead of 0.73–0.79 ms (desktop load).
- Which files in the sysfs folders NVIDIA reads was not traced (no
  `strace` on this machine); the folders were narrowed by taking them
  away one at a time.
- Capture through the restricted PipeWire socket was not attempted
  (finding 6).
- Real Wayland and X11 sockets were never connected to (rule: no test
  requests to the owner's compositor): denied fake sockets on the same
  rules, and under bubblewrap the real ones shown not to exist.

## Run it

```sh
cd spikes/s5a-headless-render && cargo build --release && cd -
cd spikes/s5c-helper-sandbox
./gen-media.sh /var/tmp/teno-s5c/media
cargo build --release
./run.sh ../s5a-headless-render/target/release/s5a-headless-render \
  /var/tmp/teno-s5c/media /var/tmp/teno-s5c/results
```

Each line writes one JSON report: grants, decoder, audio output, buffer
layout, fence, timings, the importer's own read-back, every probe's
result, and which probes did not match (`probes_wrong`).
