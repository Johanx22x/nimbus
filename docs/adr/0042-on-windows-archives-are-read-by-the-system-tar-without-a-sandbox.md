<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0042: On Windows, RAR, 7z and tar archives are read by the system's tar.exe without a sandbox, for the beta

- **Status:** Accepted: the maintainer's decision, 2026-12-24, under the
  owner's delegation of the beta plan (degradation D3 of the Windows
  audit). The owner reviews it with the pull request.
- **Date:** 2026-12-24
- **Type:** Two-way door. The tool is one module
  (`crates/app/src/services/repack/tool.rs`) behind `Tool`.

## Context

ADR 0028 repacks downloaded RAR, 7z and tar archives into a CBZ: the
system's `bsdtar` (libarchive) reads the archive in another process,
in bubblewrap when that works, and Nimbus reads the tar stream it
writes with its own bounds. Windows has no bubblewrap, and no
`/usr/bin/bsdtar`. Since Windows 10 1803 it ships libarchive's bsdtar as
`%SystemRoot%\System32\tar.exe`; which formats that build reads (RAR,
7z) depends on the Windows release and is not verified here.

## Criteria

1. An archive download on Windows becomes a readable volume where the
   system's tool can read it, and is held, saying why, where it cannot.
2. No C archive parser in Nimbus's own process (ADR 0028).
3. The tool cannot be swapped by another user, and cannot outlive the
   run or Nimbus.
4. What is not contained is written down.

## Alternatives

- **Do nothing**: archives stay held on Windows ("bsdtar is not
  installed"). Fails criterion 1.
- **Bundle a libarchive build**: a pinned tool of known formats, but
  another binary to build, ship, update and check, for a beta.
- **Read archives in process with a Rust crate**: fails criterion 2 for
  RAR (no complete safe reader), and moves the risk into Nimbus.
- **The system's tar.exe, unsandboxed** (chosen).

## Decision

- `tar.exe` is looked for in `%SystemRoot%\System32` only, its path
  resolved and required to stay in that folder, which only the system
  can change; never on `PATH`.
- It runs with the same arguments as on Linux, an empty environment but
  the locale and `SystemRoot`, no standard input, in the system folder.
- It is put in a job object (`winsys::Job`): kill on close, so it ends
  with Nimbus, and at most one process. The watchdog terminates the job
  at the deadline, on a remove or at quit.
- Nimbus reads its stream with the bounds of ADR 0028, unchanged.
- **No sandbox: accepted risk.** An archive that takes over tar.exe can
  do what the user can, as mpv can on Windows (ADR 0040).

## Consequences

- The security baseline's archive row gains its Windows control.
- The repack tests are Unix only (shell-script stand-ins); on Windows
  the tool is not yet tested against real archives.

## What would reopen it

- A sandbox for Windows children (ADR 0040's restricted token) lands:
  tar.exe runs in it too.
- The system build turns out not to read RAR or 7z: bundling a tool is
  weighed again.
