<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0036: The product is renamed Nimbus

- **Status:** Accepted: the owner's decision, 2026-12-23.
- **Date:** 2026-12-23
- **Type:** Two-way door, kept cheap by ADR 0003. One thing is a
  one-way door for users who ran the former name: the migration of
  their data, which never deletes the old copy.

## Context

The product was called Teno. The owner renamed it Nimbus, and changed
the accent from orange to the project's own "Deep Sky" blue at the same
time. ADR 0003 kept the name in `crates/domain/src/product.rs` and the
`[[bin]] name`, and listed a rename checklist; this ADR records how it
was carried out.

Existing installs keep their config, library, caches and keyring items
under the former name. Losing them on the first start under the new
name (a fresh library, a logged-out tracker) is not acceptable, even in
pre-alpha.

## Criteria

1. No user data is lost or silently left unreachable.
2. Files the app wrote before the rename stay readable after it.
3. A crash or a still-running copy of the former app at any moment
   leaves a state the next start can finish from.
4. The next rename costs no more than this one.

## Alternatives

- **No migration**: the user renames three folders by hand and logs in
  again. No code, but it fails criterion 1 for the keyring, which only
  the app can rewrite, and ADR 0003 promised step 5.
- **Move config and data instead of copying them**: simpler, but a
  failure halfway leaves the only copy split between two folders
  (criterion 3).
- **Rename the format tags too** (the engine's state, move and verified
  headers, the image index header, the thumbnail magic, the catalog
  owner salt): consistent, but every existing file would be rejected on
  the next start: full rechecks, lost positions, a cold cache
  (criterion 2). They are never shown to the user.
- **Leave product names in identifiers** (`ToTeno`, `TENO-PATCH.md`,
  `teno_hooks`...) and only replace them: fails criterion 4.

## Decision

- `NAME = "Nimbus"`, `BINARY = "nimbus"`,
  `APP_ID = "io.github.johanx22x.Nimbus"`, `URI_SCHEME = "nimbus"`.
  `FORMER_NAME`, `FORMER_BINARY` and `FORMER_APP_ID` keep the old values;
  only the migration, its refusal message and sign-out use them.
- **Functional names first.** The frame protocol says `ToApp`, `AppEnd`,
  `APP_HELLO`, `app_side`; the vendor patch notes are `LOCAL-PATCH.md`;
  librqbit's module is `verified_bitfields` and the tracker crate's
  `app_hooks`. Tests build the name, scheme and User-Agent from
  `domain::product`. The wire values did not change.
- **Format tags keep the former name.** Each is marked
  `// Format tag: keeps the former name (ADR 0036).` and pinned by a test
  of its exact string. A copy's temporary file in a library folder is now
  `.nimbus-<id>-<i>.part`; cleanup also removes the former `.teno-` name.
- **Migration** (`crates/app/src/migrate.rs`), in `shell::run` once the
  instance is primary and before anything opens the settings, the
  library, a cache or the keyring:
  - The former app's library lock is taken and held for the whole
    migration. If it is held, the start stops with "Close Teno, then
    start Nimbus again" (en and es) and creates nothing.
  - A folder that exists under the new name is never touched; a missing
    old one is skipped. A second start does nothing.
  - Config and data are copied into `<new>.migrating`: the database by
    SQLite's online backup, which folds in the WAL, then `quick_check`;
    every file is flushed, then the folder is renamed into place with
    `RENAME_NOREPLACE`. A leftover `.migrating` is replaced. A
    `MOVED-TO-NIMBUS.txt` note in each old folder says where the data
    went. Old data is never deleted.
  - The cache is renamed. On another file system it is left in place
    and the app starts with an empty one; it is never copied at start.
  - Keyring items of the former app id are written under the new one,
    read back and compared, and only then deleted. The step runs on
    every start while the old folders exist, searches before asking to
    unlock, and waits for the next start when the store is locked or
    missing. Signing out and deleting a feed key also delete the copy
    under the former id.
- `NIMBUS_ANILIST_CLIENT_ID` and `NIMBUS_ANILIST_PIN_CLIENT_ID` fall back
  to their former names for one release, with a warning. The git hooks
  read the denylist from `nimbus-dev`, and from the former folder with a
  warning until it is moved.
- The SPDX holder is "The Nimbus contributors" everywhere. ADR bodies,
  their file names and spike reports are records and keep the former
  name.

Not migrated, on purpose: `~/Pictures/Teno` holds the user's own
screenshots, and the app never moves user files; new ones go to
`~/Pictures/Nimbus`. A saved screenshot folder that points at the old
one gets a `Nimbus` folder inside it. Compositor rules on the old
`teno-player` window app id must be updated by hand (`nimbus-player`).

## Outside the repository

The owner renames the GitHub repository (GitHub redirects the old
URLs), updates the tracker's implicit-grant client to the redirect
`nimbus://auth` and the new name, moves the development folder holding
the denylist and client ids, and moves the local fuzz corpus to
`/var/tmp/nimbus-fuzz`. Until the redirect is updated, browser login
fails and the PIN login still works.

## Consequences

- About 200 lines of migration code that become dead weight once no
  install of the former name is left; a later release removes them and
  the `FORMER_*` constants.
- The final check for leftovers is one `git grep` that excludes only the
  records, the marked format tags, the `FORMER_*` constants and the two
  fallbacks.

## What would reopen it

A trademark conflict with the new name, or a format change that rewrites
the files anyway (the tags can then take the current name).
