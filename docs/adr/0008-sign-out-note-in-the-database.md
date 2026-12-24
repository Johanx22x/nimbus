<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0008: The sign-out note lives in the library database

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: one table and the sync engine's start-up read

## Context

Signing out removes the tracker token from the Secret Service (ADR 0006).
That removal can fail: the service may be locked, not running, or not
answering. The session must still end, and the token left behind must
never load again, on this run or the next. So the app has to remember
"this tracker was signed out, and its token may still be stored" until
the secret store has really removed it.

## Criteria

1. A token the user signed out of is never loaded again, whatever else
   breaks.
2. The note survives a restart, a second instance and a damaged file.
3. When the note cannot be read, the app fails safe: it neither loads a
   token nor deletes one.

## Decision

- The note is a row per tracker in the `tracker_state` table of the
  library database (schema version 2, `crates/storage/src/schema.rs`),
  read and written by `Store::signed_out` and `Store::set_signed_out`
  (`crates/storage/src/tracker.rs`).
- Sign-out writes the note first, then asks the secret store to remove
  the token, and clears the note only when the removal succeeded.
- While the note is set, the sync engine never loads the token, and
  retries the removal on every pass until the store really removes it
  (`Engine::sign_out` and `Engine::ensure_session` in
  `crates/app/src/services/sync.rs`).
  The note is read again before any token is loaded, so a sign-out made
  by another instance also holds.
- A read error loads nothing and deletes nothing, until a later read
  succeeds.
- Signing in again clears the note. If the database cannot clear it,
  the user is told the next start will sign out again.

## Alternatives

- **A key in `settings.toml`**, the first draft. It fails criterion 2.
  The settings file may not parse, and a broken file is used as defaults
  and never written (`crates/app/src/settings.rs`), so the note would
  read as "not signed out". The user may delete the file. A second
  instance writes the whole file from its own copy and would overwrite a
  note it never saw. A stray `[tracker]` section left by that draft is
  now ignored and dropped on the next save.
- **A marker file of its own**: survives a broken settings file, but
  adds one more file with its own error cases and no transactions.
- **Doing nothing** (trust the secret store's answer): a failed removal
  would load the old token on the next start, which fails criterion 1.

## Consequences

- The database is the one place session state lives; settings stay
  preferences only.
- If the removal and the note both fail, the token will load on the
  next start. The app cannot prevent that, so it says so.
- A sign-out that removed the token shows no message. Three outcomes
  each get their own: a pending removal, a device where nothing was
  stored, and a sign-out the database could not note
  (`crates/app/src/account.rs`).

## What would reopen it

The secret store gains a removal that cannot fail silently, or session
state moves out of the library database.
