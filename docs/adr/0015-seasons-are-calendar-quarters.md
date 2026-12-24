<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0015: Seasons are calendar quarters

- **Status:** Accepted. Supersedes [ADR-0010](0010-seasons-follow-the-tracker.md).
- **Date:** 2026-12-18
- **Type:** Two-way door: one function maps a date to a season

## Context

ADR-0010 put December in the next year's Winter, after the tracker's
own description of its season year. In December that made "this season"
already next year's Winter, which reads wrong to the owner: works are
filed by the quarter they premiere in, so a January premiere is Winter
and an October one is Fall, and December is still Fall.

## Criteria

1. "This season" and "next season" read as the calendar says.
2. A season query still returns the works its label names.
3. One mapping, tested at every quarter boundary.

## Decision

- Owner decision, 2026-12-18: seasons are calendar quarters of their own
  year, on the UTC calendar. Winter is January to March, Spring April to
  June, Summer July to September, Fall October to December. On
  2026-12-18 the season is Fall 2026 and the next one Winter 2027.
- The mapping stays in `SeasonYear::of_month` and `SeasonYear::at`
  (`crates/tracker/src/catalog.rs`); `seasons_at`, `next_season`,
  `season_ends_at` and `season_year` in
  `crates/app/src/services/discover.rs` build on it.
- This only changes how the app computes the current and next season and
  the year a season picked without one stands for. The season and year
  the tracker reports for a work are shown as they come.

## Alternatives

- **Doing nothing** (keep ADR-0010): December keeps showing next year's
  Winter, which the owner rejected.
- **Astronomical seasons**: boundaries around the 20th of a month match
  neither the calendar nor how works are filed.
- **A per-tracker mapping behind the `Tracker` trait**: unneeded until a
  second tracker files seasons differently.

## Consequences

- In December, "Popular this season" asks for Fall and "Upcoming" for the
  next year's Winter; a work the tracker files under the December rule
  could land a season apart, which has not been seen in practice.
- Season boundaries use UTC, as before.

## What would reopen it

A tracker that files December premieres under the next Winter in its
season queries, or a second tracker with another calendar.
