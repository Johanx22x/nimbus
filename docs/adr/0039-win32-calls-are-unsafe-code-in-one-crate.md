<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0039: Win32 calls are unsafe code in one crate, `winsys`

- **Status:** Accepted: the maintainer's decision, 2026-12-24, under the
  owner's delegation of the beta plan ("a single shim crate with one
  audited `unsafe` module"). The owner reviews it with the pull request.
- **Date:** 2026-12-24
- **Type:** Two-way door. The crate is a few safe types behind one
  module; replacing a type with a wrapper crate later changes its
  callers' imports, nothing else.

## Context

On Windows (v0.1.0-beta.2) the player starts mpv in its own window
(ADR 0040). Doing that as carefully as on Linux needs Win32 calls that
std does not make:

- a **job object** with kill-on-close, so that mpv dies with Nimbus,
  even when Nimbus crashes (on Linux, mpv quits when its socket closes);
- a **private duplex pipe** for the IPC, overlapped so that the reader
  thread's pending read does not block the writer, with an access list
  that names this user alone (the default lets everyone read);
- the **owner and access list** of a file or folder, for the checks on
  the mpv binary and the run folder (on Linux, `stat` gives the uid and
  mode).

Every one of these is `unsafe` to call, and the workspace forbids
`unsafe` code except in `render/src/ffi/` (ADR 0033) and
`video/src/ffi.rs` (ADR 0035).

## Criteria

These were set before the options were compared.

1. **The `unsafe` code is small and in one place**, each block says why
   it is sound, and `scripts/unsafe-policy.sh` allows that place alone.
2. **The player crate keeps `unsafe_code = "forbid"`.**
3. **No new dependency outside the tree**, and none that has not been
   read.
4. **The rules are testable on Linux**, where the gates run: what makes a
   file trusted must not need Windows to be checked.

## Alternatives

- **Do nothing**: no Windows playback, or mpv without a job (an orphan
  mpv after a crash) and without binary checks.
- **Third-party wrapper crates** (a job-object crate, tokio's named
  pipes, a Windows ACL crate). None of them is in the tree or was read
  here; tokio's named pipes need a runtime in a crate that is built on
  plain threads; tokio's `ServerOptions` takes a security descriptor
  only through an `unsafe` call anyway. Fails criterion 3.
- **The calls in the player crate**, behind `#[allow(unsafe_code)]`. The
  player's manifest would have to lift `forbid` for a crate of 19,000
  lines. Fails criterion 2.
- **A crate, `winsys`, with `unsafe` only in `src/ffi.rs`** (chosen),
  on `windows-sys` 0.61.2, already in the tree through tokio, mio,
  rustix and others.

## Decision

- **The crate.** `crates/winsys`:
  - `src/ffi.rs`, Windows only, the one module that allows `unsafe`:
    - `Job`: `CreateJobObjectW` with kill on close, one active process at
      most (the process in it cannot start another) and no crash dialog;
      `assign`, `terminate`, `active_processes`.
    - `Pipe::pair(name)`: `\\.\pipe\<name>` made with
      `FILE_FLAG_FIRST_PIPE_INSTANCE` (no one can have made it first),
      one instance, `PIPE_REJECT_REMOTE_CLIENTS`, and the access list
      `D:P(A;;GA;;;<this user's SID>)`. Our own `CreateFileW` takes the one
      instance at once, and the server checks that the client's process
      id is ours. Both ends are overlapped and not inheritable. `Pipe`
      implements `Read` and `Write` with one event per clone, a write
      timeout, and `close`, which ends every pending and later
      operation.
    - `InstancePipe` and `connect_instance` (added with the app's
      Windows port): the single-instance pipe. The same access list and
      `PIPE_REJECT_REMOTE_CLIENTS`; the first instance made with
      `FILE_FLAG_FIRST_PIPE_INSTANCE`, and one always waiting, so the
      name stays ours; `accept` waits on the connect or a stop event,
      cancelling and waiting for a pending connect before it returns. The
      client waits while the pipe is busy (`WaitNamedPipeW`), connects at
      the anonymous impersonation level, and checks that the serving
      process (`GetNamedPipeServerProcessId`) runs as this user. `Pipe`
      gains a read timeout.
    - `animations_on()`: `SystemParametersInfoW` with
      `SPI_GETCLIENTAREAANIMATION`, one `BOOL` written to the stack, for
      the app's reduced-motion preference.
    - `file_security(path)`: the owner and access list
      (`GetNamedSecurityInfoW`), as string SIDs; `current_user_sid()`.
  - `src/acl.rs`, on every platform: the rules. An object is trusted
    when its owner is this user, `SYSTEM`, Administrators or
    `TrustedInstaller`, and no allow entry that applies to it (not
    inherit-only) gives anyone else a right in the mask. Denials are
    ignored (they only narrow); callback and object entries count as
    allowing, so one that cannot be read in full fails the check; a null
    access list fails. The masks: changing a file; adding to, emptying or
    changing a folder (a DLL beside mpv.exe would be loaded first);
    deleting or renaming a folder above (adding a folder to it is
    allowed, so the drive root passes); anything at all, for the run
    folder. Tested on Linux with the access lists of a stock install.
- **Lints.** As in render and video: `unsafe_code = "deny"`, with only
  `src/ffi.rs` allowing it, `unsafe_op_in_unsafe_fn` and
  `clippy::undocumented_unsafe_blocks` on. `scripts/unsafe-policy.sh`
  allows exactly three places and those three crates' manifests.
- **The safety model** (top of `src/ffi.rs`):
  - every handle is wrapped in std's `OwnedHandle` as soon as the call's
    failure value is ruled out, so it is closed once;
  - memory Win32 allocates is freed by a guard after its last read;
  - structures Win32 fills are read only after success, in aligned
    buffers of the size it reported;
  - an overlapped operation's `OVERLAPPED` and buffer live on the stack
    of the call that started it, and every path out of that call after
    the start goes through `GetOverlappedResult` with `bWait` set, after
    a `CancelIoEx` when the wait ended for another reason (the pipe
    closed, the timeout). Nothing in between can panic.
- **Tests.** `src/tests.rs` runs on the Windows CI job: bytes both ways;
  a write while a read is pending on another thread (the reason for
  overlapped I/O); `close` ends a pending read; the other end going is
  the end of the stream; a write nobody reads times out; no second
  client and no second pipe of the same name; bad names refused; a job
  kills on close, terminates with a code, and refuses a second process;
  a system binary and a user's own file read as trusted.

## Consequences

- `docs/process.md` names `winsys` as the third crate allowed to lift the
  unsafe-code rule.
- On Linux the crate builds `acl.rs` alone and the player does not
  depend on it.
- The Windows tests run only in CI (`windows-check`, not required yet):
  nothing here proves them on Linux.

## What would reopen it

- A wrapper crate in the tree that does one of these safely and has been
  read: its type replaces ours.
- More Win32 needs (the single-instance pipe, Credential Manager): they
  go here, or into a safe wrapper crate, by the same rule.
