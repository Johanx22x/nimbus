<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0011: Right to left is the default reading direction

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: a default in the settings file

## Context

Most manga is drawn to be read right to left; most comics and many
translated or long-strip works read left to right. EPUB books can
declare their page direction in the spine. CBZ files and folders of
images carry no direction the reader uses. The reader needs a direction
for every book, and getting it wrong on the first page turn is the
first thing a reader notices.

## Criteria

1. A book that states its direction is read that way.
2. Most of what the app opens, manga without a declared direction,
   reads correctly without the user doing anything.
3. A user who mostly reads left to right can change it once.

## Decision

- **A book that declares a direction keeps it.** The EPUB reader reads
  the spine's page direction (`crates/reader/src/epub.rs`), and
  `ReaderView::set_default_direction` only applies the default when
  the book's source says nothing (`crates/app/src/reader_view/mod.rs`).
- **Otherwise right to left.** The default is `ReaderSettings::rtl`,
  `true` unless the user changes it (`crates/app/src/settings.rs`),
  applied when a book opens (`crates/app/src/ui/reading/mod.rs`).
- **The default is a setting.** The Settings screen switches it
  between right to left and left to right (`crates/app/src/ui/settings.rs`).
- **The layout mode is remembered per work.** Single page, spread or
  long strip, once changed in the reader, is stored for that work in
  `ReadingMemory` (`settings.reading` in `settings.toml`) and outlives a
  later change of the default. The direction itself is not stored per
  work.

## Alternatives

- **Left to right by default**, like most book readers: wrong for most
  of what the app is for.
- **Ask on the first open of each work**: one more dialog, and an
  answer most users would give the same way every time.
- **Guess from metadata** (tracker country of origin, file names): no
  reliable signal in local files, and a wrong guess is worse than a
  predictable default.
- **Doing nothing** (no default, no setting): not possible, a page turn
  needs a direction.

## Consequences

- Left-to-right works without a declared direction open the wrong way
  until the user changes the default. Long-strip mode scrolls
  vertically, so for those works the direction matters less.
- The per-work memory lives in the settings file. While that file does
  not parse, the app runs with defaults and the memory is not used; it
  is kept, since a broken file is never overwritten. That is acceptable
  for a preference, unlike the session state of ADR 0008.

## What would reopen it

Users asking for the direction per work, or a reliable direction field
in the formats we read.
