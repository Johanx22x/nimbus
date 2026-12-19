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
  user's existing library folders, picked once; asking on every
  download (friction each time). For the default, `~/Manga` as it is
  (chosen), a separate `~/Manga (Teno)` when `~/Manga` exists (keeps
  the user's files apart, but two folders for one thing), or
  `$XDG_DATA_HOME/teno/library` (hidden from a user who wants to find
  their files).

## Decision

- **Where:** one managed folder per kind of media, each shown and
  changeable in Settings: `~/Manga` for manga and `~/Anime` for anime
  (M3), used as they are even when they already exist. The owner chose
  this on 2026-12-18: downloads and the user's own files live in the
  same folder, with no `~/Manga (Teno)` fallback. Anime follows the same
  rules as manga below, with its own root; each download records its
  kind, so its paths are read against the right root. Changing a
  setting later moves nothing by itself.
- **The folder may hold the user's own files**, so Teno only ever
  touches files it placed itself, by these rules:
  - **Never overwrite.** A file is placed with an operation that fails
    when the target exists: a hard link, or for a copy a temp file
    created new (`O_EXCL`) then renamed without replacing
    (`renameat2` with `RENAME_NOREPLACE`, or a hard link of the temp
    file). On a clash the name gets ` (2)`, ` (3)` and so on; an
    existing file is never moved, renamed or truncated. Work folders
    are created if missing and reused if present.
  - **Record what was placed.** Each placed file's path, relative to
    its root, is recorded in `download_files.placed_path` when the
    placement succeeds, and no two downloads of the same kind may
    record the same path (the store refuses it). Nothing else is ever
    Teno's.
  - **Delete only what was recorded, and only if it is still ours.**
    "Also delete files" deletes only the recorded paths, never a
    folder's other contents, and only a file that is still the one
    placed: the same device and inode as the engine's copy while that
    exists, otherwise the size recorded for it and the content hash
    the scanner recorded for the chapter at that path. A file the user
    replaced or edited is left. A work folder is removed only if it is
    then empty and Teno created it.
- **Two roots, one parent by default:** `<downloads>/.engine/<info hash>/`
  for the engine (0700, checked as S3 requires) and `<downloads>/` as a
  library folder, recorded as managed (`library.downloads_folder`, and
  `library.anime_downloads_folder` for anime). If the user had already
  added that folder to the library, it stays the same library folder.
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
  ` (2)`. Cross-device: copy to a temp name, fsync, rename without
  replacing (above).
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
  folder; the library copy stays unless "also delete files" is ticked,
  and then only the recorded, unchanged files go (above). The choice is
  stored with the removed download, so a crash halfway through finishes
  the same way on the next start.
- **Engine cleanup:** when seeding ends, the engine folder is deleted;
  the hard-linked library file is unaffected.

## Consequences

- Schema version 7 records each download, its files and where each
  placed file went (`downloads`, `download_files` in
  `crates/storage/src/schema.rs`); the engine's own fast-resume files
  stay out of the database.
- A user who already keeps manga in `~/Manga` sees downloads appear next
  to their own series; a series folder of the same name is shared, and
  Teno's files in it are told apart only by the database, not by name.
- A user who reorganises the managed folder by hand breaks nothing: the
  scanner's content hashes keep progress (M1 behaviour).
- On different file systems a seeding volume takes twice its size until
  seeding ends.
- Formats the reader cannot open stay in the engine folder, marked "not
  readable", and go when the download is removed.

## What would reopen it

- The owner wants downloads in an existing library folder of theirs:
  the same rules, another root.
- Anime in M3, if its layout must differ from the manga one.
