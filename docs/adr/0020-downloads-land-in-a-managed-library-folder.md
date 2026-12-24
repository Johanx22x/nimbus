<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
  but no seeding (fails the seeding default of
  [ADR 0019](0019-seeding-stops-at-a-ratio-or-a-time.md)).
- **Hard link into the library, seed from the engine folder; copy when
  the two are on different file systems.** One copy on the same file
  system; the engine's folder stays intact. Chosen first, then dropped
  in review (2026-12-21): librqbit 9.1.0, with fast resume off as Teno
  runs it, opens every selected file read and write on each start,
  sets its length (which changes its modification time) and writes
  again any piece that fails its hash (`torrent_state/initializing.rs`,
  `storage/filesystem/fs.rs`). Through a shared inode the engine would
  change the library's file: an edit the user made in place undone,
  and every placed file failing the "still as placed" check after a
  restart, so "also delete files" deleted nothing (fails 1 in spirit:
  the library file is shared with the engine).
- **Copy into the library, as a block clone where the file system
  shares blocks (`FICLONE`: Btrfs, XFS), else a full copy; seed from
  the engine folder.** Its own inode, so nothing the engine does
  reaches it; one copy of the data on a file system that clones
  (chosen).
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
    when the target exists: a temp file created new (`O_EXCL`),
    filled with a clone of the engine's blocks or a copy of its bytes,
    then renamed without replacing
    (`renameat2` with `RENAME_NOREPLACE`, or a hard link of the temp
    file). On a clash the name gets ` (2)`, ` (3)` and so on; an
    existing file is never moved, renamed or truncated. Work folders
    are created if missing and reused if present. A folder Teno created
    (`mkdir` succeeded, so it was not there) is recorded in
    `download_folders` right after; one that was already there never is.
  - **Record what will be placed, then what was.** Before copying, the path is recorded as the file's intent
    (`download_files.intent_path`). After the placement succeeds, the
    intent becomes the record: `placed_path`, relative to its root, with
    the placed file's modification time and content hash (the scanner's
    algorithm). No two files of the same kind, of any download, removed
    ones included, may hold the same intended or placed path (a unique
    index). A placed file's record never changes, and stays until its
    download is removed. Nothing else is ever Teno's.
  - **A crash between copying and recording** leaves a file in the
    library with only its intent recorded. On the next start, before
    anything else is placed, each intent is reconciled: if a file at
    that path is the engine's copy (same size and content hash), it is
    confirmed as
    placed; otherwise the intent is dropped and the file, if any, left
    alone as the user's. A crash after `mkdir` and before recording the
    folder leaves at worst an empty folder Teno will not remove, never a
    folder of the user's that it would.
  - **Delete only what was recorded, and only if it is still ours.**
    "Also delete files" deletes only the recorded paths, never a
    folder's other contents, and only a file that is still the one
    placed: its size, modification time and content hash all match
    what was recorded at placement. The device and inode are not
    enough, since an edit in place keeps the inode. The file is opened
    and checked through folders opened without following a link, and
    unlinked only if its name still holds the file checked; a work
    folder replaced by a link is never followed. A file the user
    replaced or edited is left. A file with only an
    intent is deleted only if it passes the reconciliation check above.
    A work folder is removed only if it is then empty and recorded in
    `download_folders`.
  - **Paths are compared as exact bytes.** Linux file names are
    case-sensitive, so `Vol 1.cbz` and `vol 1.cbz` are two files. On a
    case-insensitive file system two records could name one file; the
    size, time and hash check before deleting is then what keeps the
    other one. Folding case per platform waits until Teno ships on one.
- **Two roots, one parent by default:** `<downloads>/.engine/<info hash>/`
  for the engine (0700, checked as S3 requires) and `<downloads>/` as a
  library folder, recorded as managed (`library.downloads_folder`, and
  `library.anime_downloads_folder` for anime). If the user had already
  added that folder to the library, it stays the same library folder.
  `.engine` is hidden, which the scanner already skips.
- **Placement after verification:** each selected, readable file
  (`.cbz`, `.zip`, `.epub`) is opened with the reader's `BookLimits`
  (directory read, page count, no extraction). If it passes, it is
  copied (above) to `<downloads>/<work folder>/<name>`, where `<work
  folder>` is the tracker work's title in the user's title form,
  sanitised (no separators, control characters, leading dots, reserved
  names; at most 120 bytes), and `<name>` is `<work folder> v<NN>.<ext>`
  or `c<NNN>` from our parser, with the original stem kept only after
  sanitising, as a suffix, when our numbers are unsure. A clash adds
  ` (2)`. The copy is a clone or a full copy to a temp name, fsync,
  rename without replacing (above).
- **Image folders** inside a torrent are placed as folders the same way
  (one copy per image file).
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
- **Adding a removed torrent again** before its cleanup finished starts
  a new download, a new row. The removed row keeps its own records (the
  placed files and whether to delete them) until its cleanup is done
  and it is purged, so the outcome is the same as if the torrent had
  been added after the purge. Both use `.engine/<info hash>/`, so the
  service finishes deleting the removed row's engine folder before it
  starts the new download.
- **Engine cleanup:** when seeding ends, the engine folder is deleted;
  the library's copy is unaffected.

## Consequences

- Schema version 8 records each download, its files and where each
  placed file went, and the work folders Teno created (`downloads`,
  `download_files`, `download_folders` in
  `crates/storage/src/schema.rs`); the engine's own fast-resume files
  stay out of the database. A download also records the work's title as
  started (`work_title`), which names the work folder on any later
  start, and the managed folder it was first placed into
  (`library_root`): the setting may move later, and placed paths and
  the work folders Teno created (`download_folders.root`) are always
  read against the root they were placed in, never the setting as it is
  now. Placement is `crates/app/src/services/placement.rs`.
- A user who already keeps manga in `~/Manga` sees downloads appear next
  to their own series; a series folder of the same name is shared, and
  Teno's files in it are told apart only by the database, not by name.
- A user who reorganises the managed folder by hand breaks nothing: the
  scanner's content hashes keep progress (M1 behaviour).
- On a file system that cannot clone blocks (ext4, or the engine root
  on another file system) a seeding volume takes twice its size until
  seeding ends; the free-space check already counts the full size.
- Formats the reader cannot open stay in the engine folder, marked "not
  readable", and go when the download is removed.

## What would reopen it

- The owner wants downloads in an existing library folder of theirs:
  the same rules, another root.
- Anime in M3, if its layout must differ from the manga one.

## Implementation notes

- 2026-12-21, placement (`crates/app/src/services/placement.rs`):
  - After placing, the whole downloads folder is scanned and merged
    (`worker::scan_folder`), not only the work's folder; unchanged files
    are not read again, so the cost is a directory walk.
  - When the work is already linked to another entry of the same
    tracker, the link is left as it is (`Link::Conflict`). Nothing asks
    the user yet: that waits for the Downloads screen (M2 plan, PR 16).
  - Image folders: images are grouped by their folder in the torrent,
    and each is held to `BookLimits::max_entry_size` and, by its header,
    to `ImageLimits`.
  - Names: work folders at most 120 bytes, file and chapter-folder stems
    at most 230 bytes before the clash suffix and extension; clash
    suffixes run from ` (2)` to ` (9999)`. Every name is cleaned
    (`placement/names.rs`), then must pass the torrent crate's own name
    check, or the fallback name is used. Files are created 0644 and
    folders 0755.
  - Free space is also checked when a selection grows
    (`torrent::Engine::select`), with the same 1 GiB margin.
- 2026-12-21, not built in M2 so far: the cap on the engine folder (no
  setting exists), and `library.anime_downloads_folder` (M3). Each
  download already records its kind.
- 2026-12-21, changing the downloads folder (Settings → Network and
  downloads) is refused while a download still uses the current one:
  the engine root moves only while the engine is stopped and every
  download is done (`DownloadService::set_engine_root`).
- 2026-12-22, [ADR 0028](0028-rar-archives-are-converted-outside-the-app-process.md):
  RAR, 7z and tar archives are told by content and placed as a CBZ,
  repacked outside the app process; a ZIP under such a name is copied as
  a `.cbz`. A repacked file's size is its own, so removal checks a file
  whose extension changed by its time and hash only, and a crash
  leftover is confirmed by repacking the engine's file again.
- 2026-12-22, anime placement (M3 plan, PR 19;
  `crates/app/src/services/placement/anime.rs`): anime goes to the
  anime folder by these same rules, with these differences.
  - Only videos whose first bytes are Matroska, `WebM` or MP4 are
    placed, with the container's extension; companions only beside a
    placed video, within the scanner's caps and told by their first
    bytes; fonts only in `<work>/Fonts/`. Every anime file is a copy, so
    removal and the crash check compare its size as for a book.
  - Names: `<work>/Season 02/<work> - S02E05.mkv`, ranges as
    `S01E01-E02`; an episode with no season, from its name, its record
    or a torrent folder, goes in the work folder as `<work> - E05.mkv`
    rather than in a season guessed; season 0 and every extra (special,
    OVA, film, creditless opening) go to `Specials/`. A version is never
    kept; the original stem is kept after ` - ` when the numbers are
    unsure. Numbers come from the file's record when it has episodes
    (our parser's, or a match made on them), else from the file name.
  - A companion is named `<video stem>.<label>.<language>.<ext>`, with
    the video's placed stem (clash suffix included), so the scanner
    pairs it back by its stem. Its own clash suffix goes into its label
    (`<video stem>.Signs (2).en.ass`, `<video stem>.(2).en.ass`), so it
    keeps its language and its video.
  - A cached download is never placed; kept, it is placed as any
    download, and the playback of its videos moves to the chapters the
    scan made (`Store::download_set_work`).
