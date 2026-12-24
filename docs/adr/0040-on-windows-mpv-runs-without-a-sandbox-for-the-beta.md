<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0040: On Windows mpv runs in its own window, in a job object, without a sandbox, for the beta

- **Status:** Accepted: the maintainer's decision, 2026-12-24, under the
  owner's delegation of the beta plan (decision 7: "a job object plus a
  Low-integrity restricted token if it fits; otherwise the job object
  only, recorded as an accepted risk"). The owner reviews it with the
  pull request.
- **Date:** 2026-12-24
- **Type:** Two-way door, with an exit condition: **no 1.0 on Windows
  without a restricted token.** The launch is one module
  (`crates/player/src/process/windows.rs`) behind `MpvProcess`.

## Context

ADR 0031 says that on Linux mpv is not started without a sandbox:
hostile media that takes over mpv would otherwise reach the tracker
token, Nimbus's database and settings, and the network.

v0.1.0-beta.2 adds Windows. The beta plan chose mpv's own window there
(the M3 mode; the in-window helper is Linux only), mpv bundled beside
`nimbus.exe`, and Win32 code in one crate (ADR 0039). What Windows offers
to contain mpv:

- **A job object**: lifetime and resource limits (kill on close, a
  process count, UI limits). It restricts no file, network or credential
  access: it is not a sandbox.
- **A Low-integrity restricted token**: mpv could no longer write the
  user's medium-integrity files (the database, the settings, the
  profile), and UIPI stops it sending messages to Nimbus's window. It
  could still **read** them, and reach the network.
- **An AppContainer**: real isolation, but no loopback without an
  administrator's exemption, and the stream server is on 127.0.0.1.

## Criteria

1. Episodes play on Windows in beta.2, local files and streams.
2. mpv cannot outlive Nimbus, crashed or not.
3. Every Linux hardening that has a Windows meaning is kept: fixed
   argv, flags read back, cleared environment, checked binary, private
   IPC, private run folder.
4. What is not contained is written down, with the condition that ends
   it.

## Alternatives

- **Do nothing**: no playback on Windows until a sandbox exists. Fails
  criterion 1.
- **Job object and a Low-integrity restricted token now.** It does not
  fit beta.2:
  - std's `Command` cannot start a process with another token. It needs
    our own `CreateProcessAsUserW` (or `CreateProcessW` with
    `PROC_THREAD_ATTRIBUTE_*`) in `winsys`, with the standard handles and
    an explicit handle list: a second process launcher to write and
    audit.
  - mpv must write its run folder and the screenshot folder, so both
    need a Low mandatory label set by us.
  - D3D11, WASAPI and hardware decoding at Low integrity are unverified,
    as is whether `CredRead` of the tracker token is refused there.
  - What it buys is writes, not reads: the token and the database stay
    readable.
- **An AppContainer.** Fails criterion 1 (loopback), and mpv would need
  every media file granted or brokered.
- **Job object only, recorded as an accepted risk** (chosen).

## Decision

- **Window**: mpv's own (`MpvPlayer`); `HelperPlayer`, the frame
  session and the sandbox are not built on Windows.
- **Job object** (`winsys::Job`): kill on close, at most one active
  process (mpv cannot start another program), no crash dialog
  (`DIE_ON_UNHANDLED_EXCEPTION`). mpv is assigned right after the start,
  while it waits idle for its first file over the pipe. Shutdown is
  `quit`, then 2 s, then the job is terminated.
- **Binary**: the configured path, else `mpv.exe` beside `nimbus.exe`
  (the bundled one), else one `PATH` lookup. Canonical, a regular
  `.exe`, not a reparse point. It, its folder and every folder above
  owned by this user, `SYSTEM`, Administrators or `TrustedInstaller`,
  and no one else allowed to change it, to add a file to its folder or
  to delete or rename a folder above (`winsys::acl`, ADR 0039).
  `mpv --version` at least `MIN_VERSION`. What this does not check: that
  the file is the build we ship (no signature or hash check), and what
  the user's own account can change, since that account is trusted, as
  on Linux.
- **Command line**: the Linux flags, read back, without
  `--wayland-app-id` (Windows builds do not know it and would not start).
- **Environment**: cleared, then `SystemRoot`, `windir`, `SystemDrive`,
  `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `NUMBER_OF_PROCESSORS`,
  `PROCESSOR_ARCHITECTURE` (any case); `TEMP` and `TMP` point into the
  run folder. Never `PATH` (also the DLL search path), `MPV_HOME`,
  proxies or `_started_from_console`.
- **IPC**: `winsys::Pipe`, one end mpv's standard input,
  `--input-ipc-client=fd://0` (mpv reads it with `_get_osfhandle` and
  overlapped I/O). One instance, this user only, no remote clients, and
  taken by us before mpv starts, so no other process can connect.
  `--input-ipc-server` stays empty: mpv's own server would accept any
  number of clients of this user.
- **Run folder**: `%LOCALAPPDATA%\nimbus\player\<128 random bits>\`;
  `%LOCALAPPDATA%` and the folders on the way must be real folders that
  no one but this user and the trusted principals may open; removed when
  mpv is done.
- **The accepted risk.** Hostile media that takes over mpv on Windows
  can do what the user can: read Nimbus's database and settings, most
  likely read the tracker token through `CredRead` (Credential Manager
  has no per-application access control, the gap ADR 0031 closed on
  Linux), reach the network, and write the user's files. That is M3's
  position on Linux before ADR 0031 (ADR 0022, Q15). The release notes
  of beta.2 say so.
- **Exit condition.** No 1.0 on Windows until mpv runs under a
  Low-integrity restricted token in its job, after a test of D3D11,
  WASAPI, hardware decoding and `CredRead` at Low integrity. AppContainer
  comes after that, once the stream reaches mpv by a pipe or a broker.

## Consequences

- `docs/process.md`'s security baseline gains a Windows row for the mpv
  process.
- The Windows process layer is tested on the Windows CI job against
  system programs and a scripted peer; no real mpv runs there yet, so
  mpv reading its IPC from an inherited overlapped standard input is
  proved only by mpv's source (`input/ipc-win.c`) until a hand test.
- The app's player start (`services/player_start.rs`) still asks for the
  Linux sandbox and must take this path on Windows.

## What would reopen it

- The restricted token lands: this ADR is replaced by one that says what
  it contains.
- mpv gains a way to take its media and IPC by handles only: an
  AppContainer becomes possible.
