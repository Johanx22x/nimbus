<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0020: Downloads land in a managed library folder

- **Status:** Accepted, with the owner's answers on the default folder,
  linking to the tracker and disk space
- **Date:** 2026-12-18
- **Type:** Two-way door: the folder is a setting and an ordinary
  library folder; changing the layout later means moving files once

## Context

The engine needs one empty folder per info hash (spike S3,
`docs/spikes/s3.md`, finding 6), with the torrent's own file names
inside. The library scanner (`services/scan.rs`)
expects a library folder whose direct children are series folders, or
archives grouped by parsed title. Torrent names, folder structure and
file names are untrusted. The reader and sync already work on any
scanned file. The question is how a finished file gets from the first
layout into the second, and whether seeding can continue meanwhile.

## Criteria

1. The engine's folders are never shared or renamed under it.
2. The library layout is built from data we trust (the work's title,
   our own numbers), never from torrent names.
3. No second copy of a volume on disk while it seeds, where the file
   system allows it.
4. The scanner, reader and sync need no special case.
5. Removing a download can keep or delete the library copy, as the
   user chooses.

## Alternatives

- **Point a library folder at the engine root.** No copying, but each
  info hash folder becomes a "series" named by a hash, and torrent names
  decide the layout (fails 2 and 4).
- **Move the file after completion, stop seeding.** Simple and one copy,
  but no seeding (fails the seeding default of ADR 0019).
- **Hard link into the library, seed from the engine folder; copy when
  the two are on different file systems.** One copy on the same file
  system; the engine's folder stays intact.
- **Ask the engine to relocate storage.** librqbit 9.1.0 documents no
  such operation for a running torrent; not verified further.
- **Doing nothing:** the user moves files by hand.
- **Where the folder is:** a Teno-managed folder (chosen); one of the
  user's existing library folders, picked once (the app would write
  where the user organises by hand); asking on every download (friction
  each time). For the default, a visible folder under `~` or
  `$XDG_DATA_HOME/teno/library` (hidden from a user who wants to find
  their files).

## Decision

- **Where:** a folder the app manages, shown and changeable in
  Settings. The default is `~/Manga` when that path does not exist yet;
  when it does, it may be the user's own folder, so the default becomes
  `~/Manga (Teno)`. The app never writes into a library folder the user
  added by hand. Changing the setting later moves nothing by itself.
- **Two roots, one parent by default:** `<downloads>/.engine/<info hash>/`
  for the engine (0700, checked as S3 requires) and `<downloads>/` as a
  library folder, recorded as managed (`library.downloads_folder`).
  `.engine` is hidden, which the scanner already skips.
- **Placement after verification:** each selected, readable file
  (`.cbz`, `.zip`, `.epub`) is opened with the reader's `BookLimits`
  (directory read, page count, no extraction). If it passes, it is
  hard-linked to `<downloads>/<work folder>/<name>`, where `<work
  folder>` is the tracker work's title in the user's title form,
  sanitised (no separators, control characters, leading dots, reserved
  names; at most 120 bytes), and `<name>` is `<work folder> v<NN>.<ext>`
  or `c<NNN>` from our parser, with the original stem kept only after
  sanitising, as a suffix, when our numbers are unsure. A clash adds
  ` (2)`. Cross-device: copy to a temp name, fsync, rename.
- **Image folders** inside a torrent are placed as folders the same way
  (hard link per image file).
- **Link to the tracker:** after the rescan of that work folder, the
  work is linked to the entry it was downloaded for (`Store::set_link`),
  unless already linked to another; on conflict the user is asked.
  The work is never added to the user's lists: a download changes
  nothing on the account. A work not on any list syncs nothing until
  the user adds it, with "Add to list" on its page as today.
- **Disk space:** before a download starts and before placement, the
  free space must cover the selected size plus 1 GiB, or the step does
  not run and the download says why. A cap on the engine folder is a
  setting, off by default.
- **Removal:** "remove download" stops seeding and deletes the engine
  folder; the library copy stays unless "also delete files" is ticked.
- **Engine cleanup:** when seeding ends, the engine folder is deleted;
  the hard-linked library file is unaffected.

## Consequences

- Schema version 7 records each download, its files and where each
  placed file went (`downloads`, `download_files` in
  `crates/storage/src/schema.rs`); the engine's own fast-resume files
  stay out of the database.

- A user who reorganises the managed folder by hand breaks nothing: the
  scanner's content hashes keep progress (M1 behaviour).
- On different file systems a seeding volume takes twice its size until
  seeding ends.
- Formats the reader cannot open stay in the engine folder, marked "not
  readable", and go when the download is removed.

## What would reopen it

- The owner wants downloads in an existing library folder of theirs:
  the same rules, another root.
- Anime in M3, whose layout may differ.
