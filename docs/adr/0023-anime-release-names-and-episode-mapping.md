<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0023: Anime release names and mapping episodes onto tracker entries

- **Status:** Accepted: our own parser (Q6) and the season-chain
  mapping with a weak-match fallback (Q7), decided by the maintainer's delegation, 2026-12-22
- **Date:** 2026-12-22
- **Type:** Two-way door: parsing sits behind `parser::anime::parse`,
  and the mapping behind `SeasonChain::map_absolute` and
  `domain::absolute`

## Context

Anime feed items carry release names with a title, often a season, an
episode number or range (sometimes decimal, sometimes counted from the
first season on), a version, a kind (special, OVA, film, creditless
opening) and technical tags. [ADR-0021](0021-release-names-and-matching.md)
parses manga names with our own parser and planned anitomy-ng for anime.
The tracker keeps one entry per season, linked by prequel and sequel
relations, so `Title - 27` may be episode 3 of the second season's entry.

## Criteria

1. Numbers, season, version and kind are right on the shapes the
   fictional corpus covers; everything else is kept as data.
2. No panics and bounded time on any input (fuzzed).
3. One normaliser and one matching path for manga and anime.
4. A number is mapped to a season only when the mapping is certain;
   otherwise the user sees the raw number.
5. Adult works never enter a chain the account's setting excludes.

## Alternatives

- **Parser:** our own module beside `release.rs` (built); anitomy-ng
  behind the module (one maintainer, MPL notices, numbers that may
  disagree with our matching); both, one for brackets and one for
  numbers (two parsers on one name).
- **Mapping:** the tracker's sequel chain with episode counts (built);
  only numbers inside the entry's own range (absolute-numbered releases
  of later seasons look wrong); a per-work offset the user sets (exact,
  but manual).
- **Doing nothing:** raw titles, no mapping; later seasons poorly
  matched.

## Decision

- **Our own `parser::anime` (Q6).** It reads title,
  season and part, episode number or range with decimals, version,
  kind, batch and complete markers, tags (resolution, codec, bit depth,
  audio, subtitles, source; unknown bracket words kept, at most 16), an
  opaque group string and a bracketed CRC32. The group is never compared
  with a list in code. Input is cut to 1 KiB, every step is linear,
  fuzzed (`anime_release`). Test names are fictional only (ADR 0004).
- **The title boundary** follows ADR 0021: the title ends at the first
  season, part or episode marker, the episode number or a technical tag.
  A number or numeral that only ends the title stays in it (`Example
  Anime 2 - 03` is the work `Example Anime 2`, episode 3), since the
  normaliser reads it as the same tokens as the tracker's title. Four
  digit years are never bare episodes.
- **Matching** reuses `parser::matching` (normaliser, scoring, the ≥ 0.8
  and 0.5–0.8 thresholds, "Show weak matches"). The user always picks.
- **Season chain** (`crates/tracker/src/chain.rs`): built from one read
  per work, its direct prequels and sequels. TV and short TV entries
  count as seasons; web series count when asked; films, OVAs and
  specials never count and are kept as extras, or as a bridge when one
  links two seasons (one bridge at a time). At most 12 reads and 32
  neighbours per read; a work is never taken twice; a side that ran out
  of reads is marked cut. Adult works are left out under the account's
  setting, and a walk that left one out is marked cut.
- **Absolute numbers** (`crates/domain/src/absolute.rs`): episodes count
  from 1; a season takes its count only once it is final (finished or
  cancelled, at least one episode); a season without a final count takes
  every number from its first on, and nothing after it maps; a number
  past the last season, or any number when the chain is cut before its
  start, maps to nothing. Mapping and its inverse round-trip
  (proptested).
- **The fallback (Q7).** A release whose number does
  not map cleanly shows as a weak match with its raw number; no
  per-work offset in M3.

## Consequences

- One parser and one normaliser to test and fuzz across media.
- The chain costs up to 12 tracker reads per anime, kept in the session
  cache (at most 512 works' reads).
- An airing season absorbs every number past the seasons before it, so
  a later season added while it airs maps only once the count is final.

## What would reopen it

- Users asking for a per-work offset for releases the chain cannot
  map.
- Real names tested locally by the maintainer (never in the repo) that
  our parser gets wrong more often than it gets right.
- A tracker adapter whose relations cannot build the chain.

## Implementation notes

- 2026-12-22: `parser::anime` and the season chain are merged on the M3
  integration branch; the episode coverage against the library and the
  tracker (M3 plan, PR 8) is not built yet.
- 2026-12-22: episode matching is `parser::episode_match` (PR 8). It
  places a release on the target entry or another season of its chain
  with a confidence (exact, likely, ambiguous, no match) and its
  reasons. A season-less number on a later season's page gives both
  the season's own reading and the absolute one, as an ambiguous match.
  Nothing is matched past a known count, and a season still airing is
  bounded by its planned count, if any, although it absorbs absolute
  numbers. Specials, OVAs, films and recaps match only an entry of
  their kind; decimals and episode 0 are extras beside the regular
  episodes. `parser::episodes` is the one conversion from the parser's
  numbers to `domain::episode`.
- 2026-12-22: a season number past its entry's count, or a part above
  1, is read both as the season's own entry and as running on into the
  next entries (a season the tracker keeps as two cours), as an
  ambiguous match when both fit and no match when neither does; the
  user picks ([ADR 0021](0021-release-names-and-matching.md)).

## 2026-12-23: unnumbered season packs and disc volumes

**Context.** A whole-season disc pack is often named with no number
and no batch marker (`[Group] Example Show (BD 1080p)`). It was read as
`Reason::NoNumber` and shown only as a weak match, with no numbers, so a
narrowed list ("Play episode N") hid it entirely. Names with disc
volumes (`Example Show - Volume 1-3 (BD 720p)`) were read as episodes 1
to 3, and the title kept `- Volume`.

**Decision.**

- `episode_match::match_listed` matches a release a feed lists, with
  what the feed says of it (`Listing`: its size). It reads a name with no
  episode number, no batch or complete marker and no kind word (film,
  OVA, special, SP, recap, creditless opening or ending, preview,
  trailer: those are already extras or not episodes) as a whole-season
  pack, `Reason::UnnumberedPack`, when all of these hold: the page's
  entry is a series; the name gives no part above 1; the name's season
  is placed on a usable chain, or the name gives none and the chain's
  only season is the page's entry; every season covered has a known
  count above one; and the name has a source, resolution or codec tag,
  or the size reaches 150 MB (0.6 × 250 MB, a lean 1080p episode) per
  episode covered.
- `match_release` keeps the old reading. It is the one for names of
  files inside a release, where a tagged unnumbered name is one file.
- The pack is likely at best, never exact, so one-click Play (ADR 0030)
  never picks it on its own. Inside a group it ranks after the releases
  whose names give their numbers, at the same confidence.
- A disc volume (`Vol 2`, `Vol. 1 - 3`, `Volume 1-3`, `Vols 4-6`) ends
  the title and is kept in `AnimeRelease::volumes`; its numbers are
  never episodes. `Reason::Volumes` matches nothing, so it is a weak
  match shown as a batch with no numbers.

**Alternatives rejected.**

- *Any unnumbered strong title is the whole entry.* A film or special
  named without its kind word on a series page would become the season.
- *A pack on a longer chain without a season word, as the page's entry.*
  A whole-series pack of several seasons would show as one.
- *The size decides whenever it is known.* Lean encodes (720p HEVC
  packs near 100 MB an episode) would drop out; tags are the stronger
  sign, so either is enough.
- *A new confidence between ambiguous and likely.* Every screen and
  Play's filter would need it; the tie-break inside a group gives the
  ranking asked for.
- *Volumes as the whole season.* Volume 1-3 is a part of it, and the
  episodes per volume are unknown.

**What would reopen it.** Unnumbered packs that are single episodes or
films in the maintainer's local tests; volume names whose episodes the
user wants placed.
