<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0021: Manga release names are parsed by our own parser

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: parsing sits behind `parser`'s functions, and
  matching behind one scoring function

## Context

[ADR-0002](0002-technology-stack.md) and the
[third-party register](../third-party.md) plan anitomy-ng for
release-name parsing in M2. M2 only needs manga: a feed item's title
must give the series title, the volume and chapter ranges, extras, and
tags such as "digital" or "colour", and must be matched to one tracker
work. [`crates/parser/src/manga.rs`](../../crates/parser/src/manga.rs)
already reads volume and chapter numbers and ranges with a confidence,
from file and folder names.

Checked on 2026-12-18: anitomy-ng 1.0.10 (crates.io, MPL-2.0, pure
Rust, `#![forbid(unsafe_code)]`, one dependency, `regex` without Unicode
tables) is an anime filename parser. Its elements include `Volume` but
no chapter, and its tests are anime names. 4,580 downloads, one
maintainer. Its files carry the plain MPL-2.0 header, without the
"Incompatible With Secondary Licenses" notice.

## Criteria

1. Volume and chapter ranges are right on the shapes the library scanner
   already handles, plus release-level text (brackets, tags).
2. No panics, bounded time on any input (fuzzed).
3. Licence obligations we can meet without extra process.
4. Matching never picks a work silently when it is unsure.

## Alternatives

- **anitomy-ng for everything.** Mature for anime names, weak for manga
  chapters (no element for them); a second parser for numbers would
  still be needed.
- **Our parser, extended with release fields.** Builds on tested code
  and its proptests; a new release format means our own work.
- **anitomy-ng for the bracketed fields, ours for numbers.** Two parsers
  that may disagree on the same name.
- **Doing nothing:** parse numbers only and show raw titles; matching
  by title would be poor.

## Decision

- **M2 uses our parser:** a new `parser::release` module on top of
  `manga.rs`: title (text before the first number, cleaned), volume and
  chapter ranges, kind, tags (a fixed list of generic words: digital,
  scan, colour, omnibus, complete, batch, extras), and an opaque group
  string taken from leading or trailing brackets. Group strings are
  never matched against a list in code. Inputs over 1 KiB are cut;
  fuzzed.
- **One boundary for title, kind and tags.** The title ends where
  `manga.rs` finds the first number (a marker such as `v01`, or else a
  bare number). Words before it are the title's: they set neither the
  kind nor tags (`The Extra Mile v01` is regular, `The Complete Atlas
  v01` has no tag), except tag or kind words right before the number
  with some title left before them (`Sample Title Complete v01-10`,
  `Side Story c01`). Words in brackets and after the number count.
  A known file extension is stripped before the group is looked for.
  Hidden characters are removed with the shared `domain::text` list.
- **anitomy-ng stays planned for M3 (anime)**, behind the same module
  boundary. MPL-2.0 is file-level copyleft and allowed in `deny.toml`:
  using it unmodified in a GPL-3.0-or-later program is permitted by
  MPL-2.0 section 3.3; with a binary we must keep its notices and
  tell recipients where its source is (MPL-2.0 section 3.2(a)): the
  bundled licence notices name the crate, version and source address,
  and the release's source archive includes vendored dependencies. If we ever
  modify its files, those files stay MPL-2.0. docs/third-party.md
  changes its row from "planned (M2)" to "planned (M3)".
- **Matching:** normalise both sides with the auto-link normaliser
  (`crates/app/src/services/sync.rs`, `normalise`), score the release title against
  each of the work's titles (romaji, English, native, and the synonyms
  the tracker's work queries return) by token overlap (Jaccard on word
  tokens, with an exact-match bonus); keep the best. Thresholds: ≥ 0.8
  shown as a match, 0.5–0.8 under "weak matches", below dropped. The
  user always picks: nothing downloads on a score alone in M2.
- **Coverage:** a release's volume range is compared with the library's
  volumes for that work, to mark "new", "partly new" and "owned".

## Consequences

- One parser to test and fuzz for manga; anitomy-ng's licence work is
  deferred to M3.
- Release formats we do not parse well show as weak matches and still
  work by hand.

## What would reopen it

- Our parser falling behind on real names the maintainer tests locally
  (not in the repo), measured as wrong volume ranges.
- M3's anime evaluation of anitomy-ng finding it also good for manga.

## Implementation notes

- 2026-12-21, matching (`crates/parser/src/matching.rs`): `parser` cannot
  depend on the app, so the normaliser lives there. It does what the
  auto-link one does (letters and digits of any script, lowercase,
  single spaces) and also NFKC with case folding, `&` as `and`,
  apostrophes dropped, ordinals, small roman numerals and padded
  numbers as plain numbers, and each Han or kana character as its own
  token. Jaccard is on token multisets; a non-exact match scores 0.9 ×
  Jaccard, so only an exact match reaches 1.0. Two weak-only rules were
  added: a release title equal to a work title before its subtitle
  scores 0.75, and a title that only adds trailing extra or special
  words is capped at 0.75. A release that covers volumes is compared
  by volume, else by chapter, else its unmarked numbers are taken for
  volumes.
- 2026-12-21, matching review: accents of Latin, Greek and Cyrillic
  letters are folded (NFKD, combining accents dropped, NFKC), so a
  romaji title with macrons meets a release without them; other marks
  stay in their word (`icu_properties` general categories), so Thai
  tone marks no longer split words; the kana middle dot separates
  words instead of being a token. A leading `the` may be missing on
  either side (0.95, strong). The subtitle rule works both ways: a
  release title whose part before its subtitle equals a work title is
  also weak (0.75), not dropped. Extras words (`extras`, `extra`,
  `omake`, `bonus`, `おまけ`) at the end of a release title are not
  capped, as they are not when a number follows them and the parser
  takes them out of the title; side story, special and one-shot words
  still cap at 0.75, since those are usually works of their own on the
  tracker. A library with chapters and no volumes is compared by
  chapter whenever the release has a chapter or unmarked range.
- 2026-12-21, synonyms (`crates/app/src/services/match_titles.rs`): the
  tracker's work and list queries already returned synonyms; matching
  now uses them, with the three titles, as one list per work: each
  title made single-line again with `domain::text` and cut to 256
  characters, at most 16 synonyms, and repeats in the auto-link normal
  form dropped. "Find volumes" searches
  with one title at a time (the main one, editable, the others a pick
  away) and scores every result against the whole list.
- 2026-12-22, languages (`crates/parser/src/release.rs`): a release name
  also gives the languages it says it is in (`ReleaseName::languages`),
  for the picker to show as data next to each release. A language word
  (`English`, `Japanese`, `Raw`, `Spanish`, `Español`, …) counts in any
  bracket, and outside brackets only after the title, as tag words do. A
  short code (`EN`, `JP`, `ES`, `FR`, …) counts only in a bracket of
  generic words, since two letters are often plain words (`de`, `it`).
  Nothing is read from the group's bracket, and nothing is guessed: no
  word, no language. Such a bracket is generic, so `[English]` is no
  longer taken for a group. Languages never change a score.
- 2026-12-22, anime: M3 built its own anime parser (`parser::anime`)
  rather than anitomy-ng, as [ADR-0023](0023-anime-release-names-and-episode-mapping.md)
  records (accepted by the maintainer's delegation, 2026-12-22). The
  "anitomy-ng stays planned for M3" point above is superseded: it is not
  used, and the register lists it as considered and left out.
- 2026-12-22, anime titles (`crates/parser/src/matching/anime.rs`):
  `Work::score_anime` scores a parsed anime release title with the same
  normaliser, rules and thresholds, and first sets aside the words at
  the end of either title that name an entry rather than the show
  (season, part and cour words, a numeral from 2 to 9 after two words,
  years, `TV`, `ONA`, film, OVA and special markers) as hints. Equal
  bases score 0.95, equal bases once long vowels, `wo` and joined words
  are respelled 0.9, a base equal to the other title before its
  subtitle 0.85 when both name the same season (else 0.75). When the
  hints name different entries (seasons that do not overlap, other
  parts or years, a film, OVA or special against anything else) the
  score is capped at 0.75, a weak match. A base of one word under four
  characters keeps its words and is never respelled. The title scores
  the show; which season and episode a release is stays with the
  episode matcher, which gets the release's season hint
  (`AnimeMatch::season_hint`), including a numeral the parser left in
  the title.
- 2026-12-22, anime Play: [ADR 0030](0030-play-picks-a-release-on-its-own.md)
  amends "the user always picks" for one-click Play of an anime
  episode only: Play picks a release on its own when every filter
  passes, and opens the list otherwise. Download, and manga, keep the
  list.
