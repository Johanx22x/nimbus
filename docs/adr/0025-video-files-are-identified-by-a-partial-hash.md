<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0025: Video files are identified by a partial hash

- **Status:** Accepted (Q11), decided by the maintainer's delegation, 2026-12-22
- **Date:** 2026-12-22
- **Type:** Two-way door: each chapter row records which scheme made
  its hash, so a file can be hashed again under another one

## Context

The library scanner identifies each file by a SHA-256 of its whole
content, so a moved or renamed file keeps its progress (M1). Placement
records the same hash, and [ADR-0020](0020-downloads-land-in-a-managed-library-folder.md)
deletes a placed file only when its size, modification time and hash
still match. A manga volume is tens of megabytes; an anime episode is
often 1–2 GB, so a whole-file hash costs about 1 s per GB: a first scan
of a 26-episode series of 1.4 GB each would take about 36 s, and an
existing collection minutes. The user's own `~/Anime` files are read
only (ADR 0020).

## Criteria

1. A series folder of 26 large episodes scans in under 2 s on a cold
   cache.
2. A moved, renamed or copied file keeps its progress.
3. ADR 0020's "delete only what is still ours" check stays exact.
4. The scanner reads a bounded amount of any one file.

## Alternatives

- **Size plus the first and last 16 MiB, hashed with SHA-256, for video
  only; placement keeps the whole-file hash** (chosen): about 30 ms per
  file.
- **The whole-file SHA-256, as for manga:** exact, fails 1.
- **Size and modification time only:** fails 2 on a copy or a touch.
- **Doing nothing:** the same as the whole-file hash.

## Decision

- For video files, the scanner's hash is a SHA-256 over
  the file's size, its first 16 MiB and its last 16 MiB (all of it for
  a file of 32 MiB or less). It reads at most 2 × 16 MiB per file.
  Chapters record the scheme: `hash_scheme = 1` for the whole-file hash
  (manga, as now), `2` for the partial one.
- **Placement keeps the whole-file hash**, computed while copying, never
  in a second read, so ADR 0020's delete check and the crash
  reconciliation compare exact content as they do for manga.
- Two different files with the same size, head and tail would share an
  identity and their progress. Episodes differ in their opening seconds
  and their size, so this is accepted.

## Consequences

- Schema V9 adds `chapters.hash_scheme` (M3 plan, data model).
- An edit in the middle of a video file is not seen by the scanner;
  progress stays with it. The delete check still sees it, since it uses
  the whole-file hash recorded at placement.
- A file Teno placed has two hashes: the scanner's partial one and the
  placement record's whole one.

## What would reopen it

- Real collections where two episodes share an identity.
- A faster whole-file hash making criterion 1 reachable without a
  partial read.

## Implementation notes

- 2026-12-22: the library scanner takes the partial hash for video
  files (`crates/app/src/services/scan/video.rs`, `partial_hash`): the
  size goes in first as eight little-endian bytes, then the first and
  last 16 MiB. A stored digest is kept only while the size, the
  modification time and the scheme all match.
