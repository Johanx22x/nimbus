<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0013: Single instance is a hard lock on the database

- **Status:** Proposed. Being implemented on the branch
  `m1/account-bound`; the details below may change with that work.
- **Date:** 2026-12-18
- **Type:** Two-way door: one lock taken at start-up
- **Note:** ADR 0007 is reserved for the account-bound sync ADR ("sync
  state belongs to one account"), written on `m1/account-bound`.

## Context

Only one process should write the library database. Two writers would
interleave sync passes and act on their own, possibly stale, copies of
the session, the outbox and the sign-out note (ADR 0008).

Today single instance is best effort. The first process owns the D-Bus
name, or, without a bus, the lock file in `$XDG_RUNTIME_DIR`
(`crates/app/src/desktop/instance.rs`, `crates/app/src/desktop/socket.rs`).
When neither works (no bus and no runtime directory, or a socket that
cannot be created), the app logs a warning and runs anyway, and then
opens the store (`crates/app/src/shell.rs`). In those cases a second
database writer is possible.

## Criteria

1. Never two writers on one library database, whatever the bus or
   runtime directory do.
2. A crash never leaves a lock that blocks the next start.
3. Link handoff to the running instance keeps working as it does now.

## Decision

- **Without the instance lock there is no second database writer.** The
  process takes an exclusive `flock` on a lock file in the data
  directory, next to the database, before the store opens
  (`storage::Store`, `crates/storage/src/store.rs`).
- The lock is held for the process's lifetime and released by the
  kernel when it exits, so a crash leaves no stale lock.
- A process that cannot take the lock does not open a writer. What it
  does instead (hand its request over, or tell the user and exit) is
  settled by the implementation.
- D-Bus and the runtime-directory socket stay as they are: they carry
  links to the running instance. The data-directory lock is what makes
  single instance a guarantee rather than a convention.

## Alternatives

- **Keep it best effort**: simplest, and leaves the double-writer cases
  above open.
- **SQLite's own locking**: it keeps the file consistent, but two
  processes can still each run a valid transaction that the other's
  logic did not expect; it serialises writes, not decisions.
- **A lock in the runtime directory only**: that directory may be
  missing, and it is not tied to the data directory the database lives
  in.
- **A PID file**: needs stale-file detection, which `flock` gets from
  the kernel for free.

## Consequences

- A second launch never writes to the same library.
- If the lock cannot be taken for a reason other than another instance
  (a file system where `flock` fails, for example), the app cannot open
  its library; the implementation decides what the user sees.

## What would reopen it

A need for two processes on one library, such as a separate background
sync service.
