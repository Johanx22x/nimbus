<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0030: Play picks a release on its own

- **Status:** Accepted: the owner's decision, 2026-12-22
- **Date:** 2026-12-22
- **Type:** Two-way door: the pick sits behind
  `feeds::find::anime::play::pick_for_play`, and "Always let me choose"
  turns it off

## Context

[ADR 0021](0021-release-names-and-matching.md) says the user always
picks a release: nothing downloads on a score alone. For anime, "Play
episode N" then means a search, a list of releases with tags, a choice,
and for a batch a file list too, before anything plays. The owner asked
for less: search the series in the user's language and start the
episode, choosing quality and seeders for the user.

## Criteria

1. One click plays the episode in the common case.
2. Nothing doubtful plays: a wrong episode, season or show is worse than
   one more click.
3. The user's choices (subtitle language, quality) are kept without
   asking each time.
4. The user can always see and change what was picked.
5. Download keeps the list: it fills the library, and is not undone by
   closing a window.

## Alternatives

- **Pick on its own when sure, else open the list** (chosen).
- **Always show the list, the best release first and focused:** one
  extra click every time; the owner preferred none.
- **Show the pick and ask to confirm:** the owner chose to start at
  once, with a way to change it.
- **Doing nothing:** the M2 flow; the owner found it too much for
  watching one episode.

## Decision

- **Play only.** "Play episode N" searches the feeds marked Anime and
  plays the pick at once. Download, and manga, keep the list of ADR
  0021.
- **Filters, all of them, else the list opens** with the reason:
  the release covers the wanted episode of the page's entry; a strong
  title match; an exact episode match (never likely or ambiguous,
  ADR 0023); regular episodes unless the entry is itself an extra; a
  container M3 plays; at least the minimum seeders (default 5); and,
  when the user lists subtitle languages, one of them.
- **Ranking:** the earliest of the user's subtitle languages (plain
  `ES` takes any Spanish, `ES Latino` only Latino); the resolution
  nearest the preferred one (default 1080p, the higher on a tie); the
  group last played for this work; more seeders; a single episode
  before a batch, of which only that file, its companions and the
  fonts are fetched. Then title, feed and order found, so the same
  results give the same pick.
- **Settings → Player:** subtitle languages (ordered), quality, minimum
  seeders, and "Always let me choose" (off: Play picks). The subtitle
  languages start from the UI language: `ES Latino`, `ES`, `EN` for a
  Spanish UI, `EN` otherwise.
- **Visible and changeable:** the Now playing bar shows the pick on one
  line (group, resolution, subtitles, seeders) with **Change**, which
  opens the list.

## Consequences

- A good release can be passed over for the list (a likely match, a
  language the user does not list); that is the price of criterion 2.
- The group last played for a work is kept per work.
- The pick is made from release names only; the container check on the
  first bytes still runs before mpv sees anything (ADR 0026).

## What would reopen it

- Picks the user changes more often than not.
- Users asking to pick on Download too.

## Implementation notes

- **A name that says no language counts as English subtitles**
  (2026-12-22). By scene convention English subtitles are rarely
  tagged, so most English fansubs say no language at all, and the
  language filter sent them all to the list. A name with no subtitle,
  audio or role-less language, nor "multi", "dual" or "raw", now
  satisfies `EN` when the user lists it, and ranks at `EN`'s place in
  the list: a release that says a language listed earlier still wins,
  and one that says only other languages stays out. Nothing is read
  from the feed's own categories; this rule covers feeds of English
  translations too.
- **The list says why it opened:** the dialog's badge names the
  reason one-click Play fell back (no release in the subtitle
  languages, fewer seeders than set, and so on), and the fallback is
  logged with that reason only. "Always let me choose" shows no badge.
