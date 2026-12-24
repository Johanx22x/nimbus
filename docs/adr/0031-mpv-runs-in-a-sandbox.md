<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0031: mpv runs in a sandbox: Landlock, or bubblewrap where the kernel is older

- **Status:** Accepted. The owner decided on 2026-12-23 that M4 renders
  video in a sandboxed helper process, and that the sandbox comes first.
  The mechanism was delegated to the maintainer.
- **Date:** 2026-12-23
- **Type:** Two-way door. The sandbox is one module
  (`crates/player/src/process/sandbox/`) behind `LaunchOptions`, and
  the M4 helper process will reuse it.

## Context

ADR 0022 runs mpv as a separate process. Q15 there accepted, for M3,
that mpv runs with the user's rights and no sandbox.

mpv parses hostile media: torrents from feeds the user added. If such
media compromises mpv, it can do anything the user can:

- Ask the Secret Service on the session bus for Teno's tracker token.
  gnome-keyring has no access control per application, by design.
  CVE-2018-19358 was closed as NOTABUG.
- Read Teno's database and its settings, where the feed keys are.
- Drive the compositor through its control socket.

So ADR 0022's criterion 2 ("hostile media is parsed outside the process
that holds secrets") is met only on paper. The M4 research
(`m4-player-isolation.md`, outside the repo) found that every M4 design
needs a sandbox around the media process. It is the same work whichever
design M4 picks.

## Criteria

These were set before the options were compared.

1. **Unreachable**:
   - the session and system buses, and every other UNIX socket except
     the display and sound sockets;
   - the home folder, apart from what playback needs;
   - Teno's process: no `ptrace`, no signals, no `/proc/<pid>/environ`;
   - TCP ports other than the stream server's;
   - writes anywhere except the run folder and the screenshot folder.
2. **Still works**: hardware decoding (NVDEC and VA-API), the Wayland or
   X11 window, PipeWire or PulseAudio sound, fonts, the user's own mpv
   configuration (Q5), and screenshots.
3. **Works on Arch, Fedora, Ubuntu and Debian desktops**, and fails
   safe: with no sandbox, mpv is not started.
4. **No runtime dependency the user must install**, unless it is only
   the fallback.
5. **`unsafe` code only behind this ADR**, as little as possible. The
   workspace forbids it.
6. **Testable**: each denial proved from inside the sandbox, on this
   machine and in CI where possible.
7. **Small to maintain**: few moving parts, nothing that breaks on every
   driver update.

## Facts the comparison rests on

Each fact was checked on 2026-12-23. The source is given for each.

- **Landlock ABIs.** ABI 4 restricts TCP `bind` and `connect` by port.
  ABI 5 adds `ioctl` on devices. ABI 6 adds scopes for abstract UNIX
  sockets and signals. ABI 9 adds `LANDLOCK_ACCESS_FS_RESOLVE_UNIX`,
  which restricts `connect` to UNIX sockets by path. ABI 10 adds UDP.
  - Before ABI 9, Landlock **cannot** stop a connection to a socket by
    its path: not the session bus and not the compositor's socket.
  - The kernel release of each ABI comes from the `landlock` crate's
    `ABI` docs: ABI 4 is 6.7, 6 is 6.12, 8 is 7.0, 9 is 7.1 and 10 is
    7.2.
  - Sources: `/usr/include/linux/landlock.h` on this machine and the
    kernel's `userspace-api/landlock` page.
- **Distribution kernels.** Debian 13 runs 6.12 (ABI 6) and Ubuntu 24.04
  runs 6.8 (ABI 4), with newer HWE kernels below ABI 9. This machine
  (Arch, 7.3.8) has ABI 11. Fedora follows the newest stable kernel.
  - Neither LTS release can block the bus with Landlock alone.
  - Not checked: whether every one of these kernels lists Landlock in its
    LSMs at boot.
- **Landlock is per thread.** A domain and `no_new_privs` belong to one
  thread, and a process started from that thread inherits both through
  `exec`.
  - Checked here: a child spawned from a restricted thread was
    restricted, while the parent's other threads were not.
  - So Teno restricts a thread of its own and starts mpv from it. That
    needs no `pre_exec` and no `unsafe` code.
  - The `landlock` crate (0.4.8, MIT OR Apache-2.0, ABI 10) wraps the
    system calls in a safe API. It restricts the calling thread unless
    `all_threads` is asked for.
- **Mounts under Landlock.** Landlock forbids mounts only to a domain
  that handles file system access.
  - Checked here: `bwrap` started from a thread whose domain handles only
    TCP and the scopes builds its namespaces and runs.
- **bubblewrap** 0.13.1 is installed here.
  - Debian 13's `libgnome-desktop-4-2t64` depends on `bubblewrap`
    (0.12.0), so GNOME desktops have it (packages.debian.org).
  - Fedora Workstation has it through Flatpak. That is from memory and
    was not checked here.
  - Ubuntu 24.04 restricts unprivileged user namespaces by AppArmor
    (`kernel.apparmor_restrict_unprivileged_userns=1`). The
    `bwrap-userns-restrict` profile is not active out of the box, so
    `bwrap` cannot make namespaces there without changes from the user
    (Ubuntu's own discourse posts on the restriction). Whether later
    releases enable it by default was not checked.
  - `--die-with-parent` follows the thread that started bubblewrap
    (`prctl(2)`). Without it, killing bubblewrap leaves mpv running.
    Checked here with `sleep`.
- **`systemd-run --user`** applies the unit's properties through the
  user's service manager. Per `systemd.exec(5)` (systemd 262 here), the
  path properties (`BindReadOnlyPaths=`, `InaccessiblePaths=` and the
  like) in a per-user manager turn on `PrivateUsers=`, so they need
  unprivileged user namespaces: the same need, and the same Ubuntu 24.04
  limit, as bubblewrap. Per `systemd.resource-control(5)`, IP
  accounting and the NFT sets are for system services only. The started
  process is also no longer Teno's child, so the socket on standard
  input and the reaping by our own child handle (ADR 0022) would be
  lost.

## Alternatives

- **Do nothing.** Keep Q15's accepted risk.
  - Fails criterion 1 outright: the token is one bus call away.
- **bubblewrap alone, always.**
  - Meets 1, except the network: it either shares the host's network,
    with every port open, or cuts the loopback the stream comes over.
  - Fails criterion 4 on desktops without it, such as KDE on Arch
    without Flatpak.
  - Broken by default on Ubuntu 24.04.
- **Landlock alone, applied from a thread.**
  - Meets 1, 2, 4, 5 and 6 on ABI 9 kernels: no namespaces, nothing to
    install, no `unsafe`.
  - Fails criterion 3 on Debian 13 and Ubuntu 24.04, where the bus
    cannot be blocked.
- **Landlock plus seccomp in `pre_exec`.**
  - seccomp cannot read `connect`'s address, so it cannot tell the bus
    from Wayland.
  - The filter would have to allow what the GPU drivers call, which
    changes with each driver (criterion 7).
  - `pre_exec` needs `unsafe` code, and the code it runs between `fork`
    and `exec` must be async-signal-safe.
  - It adds nothing to criterion 1 that Landlock does not give.
- **systemd-run with the unit's sandbox properties.**
  - The process is no longer Teno's child (see above).
  - Its path rules need user namespaces, as bubblewrap does, and add a
    dependency on a systemd user session.
  - Gives nothing bubblewrap does not, at the cost of ADR 0022's model.
- **Landlock alone where the kernel has ABI 9, bubblewrap under Landlock's
  TCP rules and scopes elsewhere, and no playback without either**
  (chosen).

## Decision

### The mechanism

`Sandbox::Auto` (`player::process::sandbox::mechanism`) picks the first
of these that works:

- **Landlock alone**: a kernel that can enforce all of ABI 9 (asked as a
  hard requirement). The domain handles:
  - every file right of ABI 9, `RESOLVE_UNIX` included;
  - TCP `bind` and `connect`;
  - the abstract socket and signal scopes;
  - UDP where the kernel has ABI 10.

  File rights added after ABI 9 are not handled, so they stay allowed:
  this is reviewed at each bump of the `landlock` crate.

  A thread of the launcher's own is restricted (`no_new_privs` set),
  starts mpv, and **ends**; the launch joins it before it returns, so
  before mpv gets any media over its socket. A thread of Teno's left in
  mpv's domain would be in mpv's reach, because Landlock allows within
  a domain what it forbids across it: mpv could read that thread's
  `/proc/<pid>/task/<tid>/` (environment, memory maps, the descriptors
  in `fd/`, memfds and pipes included) and `tgkill` it, which stops or
  kills all of Teno. The security review found this, and a probe
  showed it on the first version.

  Nothing follows the thread once it is gone: mpv ends when its socket
  closes (`--input-ipc-client=fd://0`), as without a sandbox
  (`real_mpv_quits_when_its_socket_closes` runs in this mode). An mpv
  that hangs and keeps its socket open outlives a crashed Teno, as it
  did before.
- **bubblewrap under Landlock's TCP rules and scopes**: the kernel has
  at least ABI 6 (Linux 6.12), and a `bwrap` at `/usr/bin/bwrap` or
  `/bin/bwrap` passes mpv's binary checks and starts `true` in the
  same arrangement.
  - The thread's domain handles TCP and the abstract socket and signal
    scopes, as a hard requirement, and UDP where the kernel has it. mpv
    shares the host's network namespace, where the abstract sockets
    are, so a kernel without the scopes (ABI 4 and 5) is refused. The
    domain handles no file rights, so bubblewrap's mounts are allowed.
  - This thread stays for as long as mpv runs, because
    `--die-with-parent` follows it. It shares only the network rules
    with mpv, and the PID namespace hides it: the same probes find no
    thread of Teno's there.
  - Namespaces: new user, IPC, PID, UTS and cgroup namespaces, with
    `--disable-userns`, `--cap-drop ALL`, `--new-session` and
    `--die-with-parent`.
  - The file system view holds only the granted paths, and its root is
    read only. The network is the host's, so the stream server's
    loopback stays reachable.
  - mpv runs through util-linux `prlimit --core=0`, because bubblewrap
    forks it before the core file limit set from outside could reach
    it.
- **Neither**: mpv is **not started**.
  - Settings → Player shows **No sandbox** on the mpv row, with a line
    saying why and what is needed: Linux 7.1, or bubblewrap (which
    needs Linux 6.12).
  - Play opens the "mpv is needed" dialog with its own title.
  - We refuse rather than ask. An "ask" would be one more click before
    the risk Q15 accepted, and the people it would help most (Ubuntu
    24.04 LTS) can install the AppArmor profile or a newer kernel.
    Adding an explicit opt-out later is a two-way door: the API already
    has `Sandbox::Off`, and Teno never uses it.

### What mpv may reach (`sandbox/rules.rs`)

- **Read and run**: `/usr`, `/etc`, `/bin`, `/sbin`, `/lib`, `/lib32`,
  `/lib64` and the mpv binary.
  - A program mpv starts stays in the same sandbox, and `no_new_privs`
    keeps set-user-ID programs from gaining anything.
- **Read**:
  - `/proc` and `/sys` (bubblewrap mounts a new `/proc` for its PID
    namespace) and `/var/cache/fontconfig`;
  - the font folders, the fontconfig configuration and cache, the sound
    server's cookie, and the X11 cookie in an X11 session;
  - `~/.config/mpv` and `~/.mpv`, only with "Use my mpv configuration"
    on;
  - the media.
- **The media, file by file** in both mechanisms (one Landlock rule or
  one `--ro-bind` each):
  - each file to play, and each external track;
  - beside each, when its folder is safe, the regular files in that
    folder (not below it) with a video, audio or subtitle extension
    whose real path stays in the folder: the next episode and its
    subtitles, but no link out of it;
  - a fonts folder when it is safe: the folder to list (an empty one
    under bubblewrap) and its font files.

  The first version granted the media's folder whole. Under bubblewrap
  a read-only bind does not stop `connect`, so every socket in it was
  reachable: a file in `/tmp` exposed `tmux` and `ssh-agent`. The
  security review found this.

  A folder is safe when it is:
  - absolute, normal, and with no hidden part anywhere (`~/.ssh`,
    `/tmp/.X11-unix`);
  - not a shared root itself: `/`, `/tmp`, `/var`, `/var/tmp`,
    `/dev/shm`, `/opt`, `/mnt`, `/media`, `/srv` or `/home` (a folder
    inside one may be safe);
  - not the home folder or a folder above it;
  - not in or above the runtime, configuration, data or cache folders;
  - not in the system's folders or `/run`, except `/run/media`.

  The session's folders are compared in the spelling of the
  environment and in their canonical one, since the media's paths are
  canonical: a home folder behind a link would otherwise pass every
  check. Without `HOME`, the home folder comes from the user database
  (`std::env::home_dir`), as the `directories` crate does.
- **Devices**: read, write and `ioctl` on `/dev/null`, `zero`, `full`,
  `random`, `urandom`, `/dev/dri` and every `/dev/nvidia*`.
- **UNIX sockets**: only the Wayland socket (`WAYLAND_DISPLAY`), the
  PipeWire socket and the PulseAudio socket; the X11 socket of `DISPLAY`
  and its cookie only when there is no Wayland socket. On Wayland
  sessions `DISPLAY` points at Xwayland, whose clients mpv could read
  keys from and type into (XTEST).
- **Writes**:
  - the run folder, with every right except running programs;
  - a screenshot folder of Teno's own: the chosen folder when it is
    named `Teno` (the default, `~/Pictures/Teno`), else a `Teno` folder
    inside the chosen one. Teno makes it before mpv starts, since mpv
    cannot make it inside the sandbox, and grants it only when it is
    safe in the same sense, in both spellings. Landlock gives it
    create and write; bubblewrap can only bind it read and write. In
    the user's own folder mpv could have overwritten (Landlock) or
    read and deleted (bubblewrap) other pictures; in Teno's own only
    Teno's screenshots are there.
- **TCP**: `connect` only to the ports of the loopback URLs it is to
  play. No `bind`.

### Helper profile

The M4 helper (a program of Teno's that runs libmpv headless and hands
frames to Teno as dmabufs) never talks to the compositor, so it gets a
narrower profile of the same sandbox: same mechanisms, same
`Landlock`/`bubblewrap` code, other grants (`rules::Profile::Helper`,
`HelperGrants`, `process::HelperProcess`). Measured in spike S5c
(`docs/spikes/s5c.md`) with the S5a helper, zero-copy NVDEC under both
mechanisms.

- **What every profile has**: the system's folders, the binary,
  `/proc`, the plain devices, the media (file by file, as for mpv),
  fonts folders of the media, the run folder, the stream's ports.
- **The helper's own**: one GPU (`Gpu::for_render_node`): its render
  node and its driver's devices; `/dev/dri` to list, not open; of
  `/sys`, `/sys/class/drm`, the GPU's PCI folder and its driver's
  modules; and, with `Sound::PipeWire`, the session's `PipeWire` socket.
- **Not granted**, where mpv in a window has them: the Wayland, X11 and
  `PulseAudio` sockets and cookies, the user's fonts and fontconfig
  folders, the mpv configuration, the screenshot folder, the rest of
  `/dev/dri` and `/sys`, every other `/dev/nvidia*` node.
- **Environment**: locale and GPU driver selection only; never a
  `DBUS_` or `WAYLAND_` variable. `HOME` is the run folder,
  `XDG_RUNTIME_DIR` a folder of its own inside it (not the session's:
  in S5c libpipewire hung on an unanswered bus found there), caches in
  another, `PIPEWIRE_REMOTE` the granted socket.

**The GPU lookup** reads `/sys/class/drm/<node>/device` (canonical, a
PCI address under `/sys/devices`), the `driver` link there, and for
NVIDIA `/proc/driver/nvidia/gpus/<pci>/information` ("Device Minor")
for `/dev/nvidia<N>`. Only a `renderD<N>` in `/dev/dri` that is not a
link is looked up. NVIDIA gets `nvidiactl`, `nvidia<N>`, `nvidia-uvm`
(CUDA, for NVDEC) and the `nvidia` and `nvidia_uvm` modules: each of
those was taken away in S5c and EGL, or NVDEC, failed without it; the
KMS node, `nvidia-modeset`, `nvidia-uvm-tools` and the caps nodes were
never needed.

**Mesa drivers are refused** (`GpuError::Unsupported`), not given a
guessed list. Alternatives:

- *A best guess* (the render node, the PCI folder, `/sys/dev/char`):
  never run, because this machine's Intel GPU has no VA-API driver and
  its render node is not used for GPU work here, and there is no AMD
  GPU. A wrong guess fails as a helper that does not start or decodes
  in software, which the refusal also gives, but without a reason.
- *The window profile's grants for those drivers*: would give the
  helper all of `/sys` and `/dev/dri`, losing the point of the profile.
- *Refusing* (chosen): explicit, and Teno has the mpv window to fall
  back on. A driver is added once a run like S5c's measures it.

**Sound**: the session's `PipeWire` socket (owner's decision,
2026-12-23), as mpv has it. A restricted socket from `PipeWire`'s
security context was measured in S5c and narrows little on this
machine (the client still sees the microphone and camera nodes).

**Still to do in the helper itself**: a missing grant shows up as a
silent fall back to software decoding (S5c finding 5), so the helper
reports `hwdec-current` at start-up and Teno shows the fall back
(`process/helper.rs` says where).

### mpv is restarted when the media needs more

The rules are fixed when mpv starts. Before each load, the worker checks
that the running sandbox grants what the media needs (`Granted::covers`).

- If it does not, the process is stopped without a notice and a new one
  is started for that media.
- Episodes in one folder that were there when mpv started, and every
  stream from the one stream server, keep one process. That is ADR
  0022's "reused across episodes".
- Moving between folders, an episode that arrived after the start, or
  moving between a stream and a file, starts a new mpv window.

### `unsafe`

None. The `landlock` crate holds the system calls, and the thread trick
avoids `pre_exec`.

### No `PR_SET_DUMPABLE` on Teno

Making Teno non-dumpable would be a second layer against reads of its
`/proc` files. It is not done: it applies to the whole process, so a
library would change Teno's own state (no core dumps for Teno, its
`/proc` files owned by root); and with the restricted thread gone,
Landlock's own `ptrace` rule already denies those reads, which the
probes show. It needs no `unsafe` (`rustix::process`), so it can be
added if a hole appears.

## Consequences

- Q15's accepted risk is mitigated (`docs/process.md`, the mpv row).
- New dependency: `landlock` 0.4.8. Its `enumflags2` is already in the
  tree. bubblewrap is a runtime dependency only where the kernel is
  older than 7.1.
- Playback works with nothing to install on Arch and Fedora with
  Linux 7.1 or later (Landlock alone), and on Debian 13 GNOME (through
  bubblewrap, which GNOME already pulls in). Two cases do not play:
  - Ubuntu 24.04 with its stock AppArmor policy and kernel (6.8, below
    ABI 6 as well);
  - any desktop on a kernel older than 7.1 without bubblewrap, or older
    than 6.12.
- Where Landlock is not enabled at boot, nothing plays.
- What is still reachable:
  - **The sound server.** PipeWire's socket gives a client the whole
    graph: it could record the microphone. That is privacy, not Teno's
    secrets; a portal-mediated PipeWire is left for M4.
  - **Wayland.** The mpv window is a full Wayland client. A
    `wp_security_context_v1` tag (niri has it) is left for M4.
  - **Metadata.** `stat`, `access` and `chdir` are not restricted by
    Landlock, so names can be probed but not read.
  - **Descriptors without close-on-exec** that Teno inherited (ADR 0022)
    still reach mpv.
  - **No seccomp filter**: the kernel's whole system call surface stays
    open to an exploit.
  - **A way out.** Landlock cannot tell addresses apart, so TCP to the
    stream's port is allowed on any host, and below ABI 10 UDP is
    open. A compromised mpv could send out what it can see: the media,
    the clipboard through Wayland's data-control protocol, the
    microphone through PipeWire.
  - **Whole folders of the user's own**: the font folders, the
    fontconfig configuration and cache, and the mpv configuration. A
    socket put in one would be reachable under bubblewrap.
- Under bubblewrap only:
  - bubblewrap's own processes also hold mpv's end of the socket, so an
    mpv that closes its socket but keeps running is not seen to go until
    a reply times out.

## What would reopen it

- Ubuntu LTS gaining a kernel with ABI 9, or the `bwrap` AppArmor
  profile enabled by default.
- A driver that needs a path outside the rules: seen as software
  decoding or no picture, never as a leak.
- A Mesa driver measured for the helper profile; a driver update
  that needs a path outside the helper's grants (seen as a helper that
  cannot start or decodes in software).
- A Landlock release that can restrict `stat` or `/proc` per process.

## Implementation notes

- 2026-12-23 (`crates/player/src/process/sandbox/`): verified with
  mpv 0.42.0 on this machine, without a sandbox, under Landlock alone and
  under bubblewrap:
  - NVDEC (`nvdec-copy`) decodes H.264 in both sandboxes as it does
    without one;
  - screenshots land in the screenshot folder;
  - the hostile media, contract and subtitle suites pass.
- A stub in mpv's place proves each denial from inside the sandbox, and
  proves that the same probes succeed without it
  (`sandbox/live_tests.rs`).
- 2026-12-23, after the security review: changed in place before the
  merge.
  - The restricted thread now ends in Landlock mode.
  - Media is granted file by file, with more roots and every hidden
    folder never safe.
  - The session folders are compared in both spellings.
  - X11 only without Wayland.
  - bubblewrap needs ABI 6.
  - Screenshots go to Teno's own folder.

  Probes that failed on the first version and pass now:
  - Landlock: a thread's environment, a memfd and a pipe through its
    `fd/`, a signal to it, a non-media file beside the episode, and the
    X11 cookie on Wayland.
  - bubblewrap: a socket beside the episode, the non-media file, and
    the X11 cookie.
- Not checked by hand yet: real sound through PipeWire and PulseAudio,
  the Wayland window, X11, and VA-API on the Intel GPU.
- 2026-12-23, helper profile: the stub in the helper's place, on a fake
  NVIDIA GPU in the test's folder, proves each denial (the display,
  `PulseAudio` and `PipeWire` manager sockets, the session bus, the
  user's fonts and cookies, the other GPU's node and sysfs folder,
  `nvidia-modeset`, the machine's real render nodes, UDP, Teno's
  threads) and each grant under both mechanisms, the same probes all
  succeed without a sandbox, and the environment it sees is checked
  (`sandbox/helper_live_tests.rs`). The GPU lookup is tested on a fake
  `/dev`, `/sys` and `/proc` (`sandbox/gpu_tests.rs`), and against this
  machine's own nodes where it has them.
