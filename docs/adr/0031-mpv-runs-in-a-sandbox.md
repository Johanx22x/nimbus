<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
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
  TCP rules elsewhere, and no playback without either** (chosen).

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

  A thread of the launcher's own is restricted (`no_new_privs` set),
  starts mpv, and then waits for as long as mpv runs.
- **bubblewrap under Landlock's TCP rules**: the kernel has at least
  ABI 4, and a `bwrap` at `/usr/bin/bwrap` or `/bin/bwrap` passes mpv's
  binary checks and starts `true` in the same arrangement.
  - The thread's domain handles TCP, plus the scopes and UDP where the
    kernel has them. It handles no file rights, so bubblewrap's mounts
    are allowed.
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
    saying why and what is needed: Linux 7.1, or bubblewrap.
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
    server's cookie and the X11 cookie;
  - `~/.config/mpv` and `~/.mpv`, only with "Use my mpv configuration"
    on;
  - the media.
- **The media**: for each file to play, and each external track, its
  folder, when that folder is safe to grant whole. Otherwise the file
  alone. A fonts folder is granted only if it is safe. A folder is safe
  when it is:
  - not the home folder or a folder above it;
  - not inside a hidden folder in the home folder;
  - not in or above the runtime, configuration, data or cache folders;
  - not in the system's folders or `/run`, except `/run/media`.
- **Devices**: read, write and `ioctl` on `/dev/null`, `zero`, `full`,
  `random`, `urandom`, `/dev/dri` and every `/dev/nvidia*`.
- **UNIX sockets**: only the Wayland socket (`WAYLAND_DISPLAY`), the X11
  socket of `DISPLAY`, the PipeWire socket and the PulseAudio socket.
- **Writes**:
  - the run folder, with every right except running programs;
  - the screenshot folder, to create files only, when it is safe in the
    same sense. Teno makes the folder before mpv starts, since mpv cannot
    make it inside the sandbox.
- **TCP**: `connect` only to the ports of the loopback URLs it is to
  play. No `bind`.

### mpv is restarted when the media needs more

The rules are fixed when mpv starts. Before each load, the worker checks
that the running sandbox grants what the media needs (`Granted::covers`).

- If it does not, the process is stopped without a notice and a new one
  is started for that media.
- Episodes in one folder, and every stream from the one stream server,
  keep one process. That is ADR 0022's "reused across episodes".
- Moving between folders, or between a stream and a file, starts a new
  mpv window.

### `unsafe`

None. The `landlock` crate holds the system calls, and the thread trick
avoids `pre_exec`.

## Consequences

- Q15's accepted risk is mitigated (`docs/process.md`, the mpv row).
- New dependency: `landlock` 0.4.8. Its `enumflags2` is already in the
  tree. bubblewrap is a runtime dependency only where the kernel is
  older than 7.1.
- Playback works with nothing to install on Arch and Fedora with
  Linux 7.1 or later (Landlock alone), and on Debian 13 GNOME (through
  bubblewrap, which GNOME already pulls in). Two cases do not play:
  - Ubuntu 24.04 with its stock AppArmor policy and kernel;
  - any desktop on a kernel older than 7.1 without bubblewrap.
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
- Under bubblewrap only:
  - bubblewrap's own processes also hold mpv's end of the socket, so an
    mpv that closes its socket but keeps running is not seen to go until
    a reply times out.
  - Abstract sockets stay reachable on kernels without ABI 6.

## What would reopen it

- Ubuntu LTS gaining a kernel with ABI 9, or the `bwrap` AppArmor
  profile enabled by default.
- A driver that needs a path outside the rules: seen as software
  decoding or no picture, never as a leak.
- The M4 helper's own needs (no Wayland socket; dmabuf export).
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
- Not checked by hand yet: real sound through PipeWire and PulseAudio,
  the Wayland window, X11, and VA-API on the Intel GPU.
