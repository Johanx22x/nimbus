<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0010: Seasons follow the tracker's convention

- **Status:** Superseded by
  [ADR-0015](0015-seasons-are-calendar-quarters.md).
- **Date:** 2026-12-18
- **Type:** Two-way door: one function maps a date to a season

## Context

Anime is grouped by broadcast season: Winter, Spring, Summer and Fall
of a year. Discover's "Popular this season" and "Upcoming" lists ask the
tracker for a season and a year. Calendars disagree on where a season
starts. If the app put a date in a different season than the tracker
does, "this season" would show last season's works for part of the
year, or ask for a season that has not started.

## Criteria

1. A date falls in the same season the tracker puts it in, so a season
   query returns what its label says.
2. One mapping, tested at the year boundary.

## Decision

- Seasons follow the tracker's own calendar: December counts as **Winter
  of the next year**; January and February are Winter; March to May
  Spring; June to August Summer; September to November Fall. So
  December 2026 is Winter 2027, and the next season is Spring 2027.
- The mapping is `SeasonYear::of_month` and `SeasonYear::at` in
  `crates/tracker/src/catalog.rs`, on the UTC calendar.
  `seasons_at`, `next_season` and `season_ends_at` in
  `crates/app/src/services/discover.rs` build the current and next
  season and when the current one ends from it.
- A test pins the December case (`december_counts_as_the_next_winter`).

## Alternatives

- **Astronomical seasons** (from the solstices and equinoxes): dates
  around the 20th of a month would not match the tracker's seasons.
- **Calendar quarters** (January to March is Winter): not what the
  tracker answers to, so December works would land in the wrong list.
- **A per-tracker mapping behind the `Tracker` trait**: the right shape
  once a second tracker uses another calendar, and unneeded until then.

## Consequences

- In December, "this season" is already next year's Winter, which may
  surprise someone who reads the year literally.
- Season boundaries use UTC, so near midnight at a month's end the local
  date may already be in the next month while the season has not changed.

## What would reopen it

A second tracker with another season calendar, or the first tracker
changing its own.
