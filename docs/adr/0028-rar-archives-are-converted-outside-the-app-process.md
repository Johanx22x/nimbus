<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0028: RAR archives are converted outside the app process

- **Status:** Accepted, with the owner's answers of 2026-12-22 (detect
  archives by content; convert real RAR files to CBZ when they are
  placed, in a separate process; keep the original for seeding; the
  reader stays ZIP and EPUB only)
- **Date:** 2026-12-22
- **Type:** Two-way door: the repacker sits behind one module
  (`crates/app/src/services/repack.rs`) and its output is an ordinary
  CBZ; dropping it leaves the CBZ files already placed as they are
- **Numbering:** the M3 plan reserves 0022 to 0026, and gives 0027 to
  PDF reading (`m2/pdf`), so this is 0028

## Context

Many manga torrents carry `.cbr` (RAR) volumes, and some `.cb7` (7z)
or `.cbt` (tar). Since M2 placed only `.cbz`, `.zip` and `.epub`
(ADR 0020), these stayed in the engine folder, marked "not readable",
and the file choice never offered them. Some `.cbr` files are really
ZIP archives under the wrong name.

Teno is GPL-3.0-or-later (ADR 0005) and forbids unsafe code in the app.
The official RAR decompressor source is published under a licence that
is not free and is incompatible with the GPL (it forbids using the code
to rebuild the compressor), and other archivers' RAR code carries the
same restriction, so none of it may be used or bundled. libarchive
(BSD-2-Clause) has its own RAR 4 and RAR 5 readers, and its own 7z and
tar readers, and ships `bsdtar`, its command-line front end
(`/usr/bin/bsdtar` 3.8.11 on the development machine).

A RAR archive is hostile input like any download: libarchive's parsers
are C, and a crafted file can aim at them.

## Criteria

1. No code under a non-free or GPL-incompatible licence, used or
   bundled.
2. A bug in the archive parser cannot reach the app's memory, files or
   network.
3. The library, the reader and sync need no special case: the user gets
   ordinary CBZ files.
4. The engine's copy stays byte for byte, so seeding goes on.
5. Without the tool, nothing breaks: the files stay unreadable and the
   UI says why.
6. Placement keeps ADR 0020's rules: never overwrite, intent first,
   delete only what is still ours.

## Alternatives

- **Doing nothing.** RAR volumes stay unreadable (fails the owner's
  request).
- **The official RAR decompressor, or a crate wrapping it.** Fails 1.
- **libarchive in the app process** (a binding crate). Its C parsers in
  our address space (fails 2), and unsafe code through FFI.
- **A pure Rust RAR reader.** None found mature for RAR 5 with the
  solid and filtered streams real archives use; not verified further.
- **`bsdtar` per entry**: list the entries (`bsdtar -tf`), then extract
  each to standard output (`bsdtar -xOf archive -- name`). Checked on
  2026-12-22 with bsdtar 3.8.11: the name is a pattern, so an entry
  named `a*.jpg` also extracted `ab.jpg`, the two concatenated on one
  output; a name also matches every entry below it (`p.jpg` matched
  `p.jpg/q.jpg`); the listing escapes control characters (`\n`), and in
  the C locale every non-ASCII name was dropped. It can be made to work
  (escape `*?[]\`, refuse names that are another's prefix or repeat),
  but each run decompresses the archive up to that entry, so a solid
  archive (7z's default) costs time quadratic in its pages.
- **`bsdtar` converting to a tar stream** (`bsdtar -c -f - --format pax
  @archive`): one run writes every entry, each framed by a header with
  its name and size, which Teno reads itself. No pattern, no listing to
  parse back, linear time (chosen).
- **When to convert.** When the file is opened in the reader (a cache of
  converted books; the reader learns RAR), or once, when it is placed
  (chosen: the library then holds a plain CBZ, and the reader stays as
  it is).
- **7z and tar.** libarchive reads them with its own code, through the
  same command and the same checks, so they come at no extra cost or
  risk (included: `.cb7`, `.7z`, `.cbt`, `.tar`).

## Decision

- **Formats by content.** A file named `.cbr`, `.rar`, `.cb7`, `.7z`,
  `.cbt` or `.tar` is told by its first bytes. A ZIP under such a name is
  a ZIP everywhere: placement copies it as a `.cbz` (or `.epub`), the
  scanner reads it in the user's own folders, and the reader already
  opens by content. A real RAR 4 or 5, 7z or tar archive is repacked
  when it is placed. A `.cbz`, `.zip` or `.epub` that is not a ZIP stays
  unreadable, as before.
- **The tool** is `bsdtar`, an optional runtime dependency. It is looked
  for only in `/usr/bin`, `/bin` and `/usr/local/bin`, never on `PATH`;
  resolved to its real path and refused unless it is an executable
  regular file owned by root or the user, not writable by group or
  others, in folders owned by root or the user that others cannot write
  (above its own folder, a sticky folder others can write, such as
  `/tmp`, is allowed). Without one, these files are not offered in the
  file choice ("Needs bsdtar"), and a download that has them waits in
  placing with its own reason until a retry finds the tool.
- **The process.** An argument list, no shell; an empty environment but
  `LC_ALL=C.UTF-8`; working folder `/`; standard input closed, errors
  dropped. When `/usr/bin/bwrap` (or `/bin/bwrap`) passes the same
  checks and a trial run of `bsdtar --version` in it works, every run
  is in bubblewrap: `--unshare-all` (no network, its own PID, IPC and
  user namespaces), `--die-with-parent`, `--new-session`, `--cap-drop
  ALL`, `--clearenv`, `/usr` read only and the host's `/bin`, `/lib`,
  `/lib64` links or folders as they are, and the archive alone, read
  only, at `/archive`: no home, no other file of the user's; the
  sandbox's own root is remounted read only, so nothing in it can be
  written. The trial run is killed after ten seconds, like any run. Otherwise
  it runs without a sandbox. Which one is logged at debug level.
- **Deadline and stop.** Each run has five minutes, then is killed
  (SIGKILL). It is killed too when removing the download cancels it, or
  when the app quits; bubblewrap's `--die-with-parent` also ends it if
  Teno dies. The child is never waited for before the watchdog has
  stopped, so a kill cannot reach a reused process id.
- **The stream** is read by Teno's own bounded reader
  (`repack/tar.rs`): checksums checked, ustar and pax headers only, at
  most 10,000 entries, names of 4 KiB, pax headers of 64 KiB, 64 MiB per
  entry and 2 GiB in all (the reader's `BookLimits`). Anything over a
  bound, damaged, or a non-zero exit refuses the whole archive. Nothing
  in it becomes a path.
- **Pages.** An entry is a page when its first bytes are a JPEG, PNG,
  WebP or GIF (what the reader decodes) and its name is not hidden,
  under `__MACOSX`, absolute or climbing (`..`); everything else,
  nested archives included, is left out. Pages are ordered by the
  reader's natural order of their names. A first run learns the pages
  and their order; a second writes them, under our own names (`001.png`
  and on), and must see the same entries.
- **The CBZ** is written by Teno with the zip crate: stored, fixed
  times, mode 0644, so one archive always gives the same bytes. It goes
  to the hidden temporary file, is hashed as it is written (ADR 0020's
  content hash), synced, opened with the reader's limits like any book,
  then renamed without replacing into the work folder as
  `<work> v<NN>.cbz`, with ADR 0020's names, ` (2)` suffixes and records.
  The engine's file is never touched.
- **Records.** The intent is recorded before the run. A placed record
  holds the CBZ's path, time and hash; its size is not recorded (the
  download's file size is the archive's), so removal checks a file
  whose extension changed by its time and content only. A crash leaves
  an intent: the temporary file is removed, and a CBZ at the intended
  path is confirmed as ours only if repacking the engine's file again
  gives the same bytes; otherwise the intent is dropped and the file
  left as the user's. Removal of an intent-only file checks the same
  way.
- **The file choice** sees only names before the download, so a `.cbr`
  is offered as a RAR (selected when `bsdtar` is there, its size the
  archive's); placement then tells it by content.

## Consequences

- Downloaded RAR, 7z and tar volumes become ordinary CBZ files; the
  scanner, reader and sync are unchanged.
- A repacked volume takes its size again on disk (no block clone) while
  the engine's copy seeds.
- Repacking reads the archive twice; a large solid archive takes longer
  than a copy, on the placement thread.
- Confirming a crash leftover, and deleting an intent-only repacked
  file, need `bsdtar` and the engine's copy; without them the file is
  left as the user's.
- Encrypted archives, and multi-part RAR sets (each part is a file of
  its own), are refused and stay unreadable.
- RAR, 7z and tar files the user put in their own library folders stay
  unreadable; only downloads are repacked.
- `docs/third-party.md` lists `bsdtar` (libarchive) and bubblewrap as
  optional external programs; `docs/process.md` has a security baseline
  row for these archives.

## What would reopen it

- A maintained, free RAR 5 reader in Rust: in-process reading without a
  separate tool.
- The owner wants RAR files in their own folders readable: the same
  repacker, run by the scanner into a cache.
- A distribution where bubblewrap cannot run unprivileged becomes a
  target: a seccomp filter or another sandbox.

## Implementation notes

- 2026-12-22: `crates/app/src/services/repack.rs` (with `repack/tool.rs`
  and `repack/tar.rs`), placement in `services/placement.rs`, the file
  choice in `services/selection.rs`, the scanner in `services/scan.rs`.
  Tests build RAR 4 and RAR 5 archives with stored entries byte by byte
  at run time (no free tool writes RAR), and 7z and tar archives with
  `bsdtar`; they skip, saying so, when `bsdtar` or bubblewrap is
  missing. A shell script stands in for `bsdtar` to test the deadline,
  bad output, the environment and the path checks.
- 2026-12-22 (`m2/polish-c`): the cancel on removal is asked on every
  entry of both runs; the store is read for it at most every tenth of a
  second (`repack::throttled`), the first entry always. A run blocked
  inside one entry, as a large entry of a solid archive being
  decompressed, stops at the next entry or at the deadline. Running
  without a sandbox is logged at warn level, once a session (the tool
  found is kept), with why bubblewrap is not used; Settings → Library
  then says "Archives are repacked without a sandbox".
