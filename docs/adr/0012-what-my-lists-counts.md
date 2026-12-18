<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0012: What "My lists" counts in the Schedule

- **Status:** Proposed. Whether Paused counts is still to be confirmed by
  the maintainer.
- **Date:** 2026-12-18
- **Type:** Two-way door: one function

## Context

The Schedule shows the episodes that air each day. Its "My lists" view
shows only the user's works, and the user's works are their tracker
list entries. A list entry has one of six statuses: Current, Repeating,
Paused, Planning, Completed and Dropped. Which of them count decides
whether the view is useful: too few, and a show the user follows is
missing; too many, and it fills with shows they finished or gave up.

## Decision

- The maintainer chose **Watching and Planning** on 2026-12-18. So
  **Current** and **Repeating** count (a rewatch is still watching), and
  **Planning** counts, so a planned show's premiere is on the Schedule.
- **Completed** and **Dropped** do not count.
- **Paused** is still to be confirmed. The code includes it for now.
- The rule is `counts_as_mine`, and `my_works` applies it to the
  library's anime with a tracker entry
  (`crates/app/src/services/schedule.rs`). Nothing else decides it.

## Alternatives

- **Current and Repeating only**: misses premieres of planned shows,
  which is much of what a schedule is for.
- **Every status**: fills the view with finished and dropped shows.
- **A setting with the statuses to show**: more control, and one more
  setting for a view that already sits beside the "Everything" query
  (`Query::Everything`).
- **Doing nothing** (Current only): drops rewatches and planned
  premieres.

## Consequences

- A paused show stays on the Schedule until the maintainer decides
  otherwise. If Paused is dropped, only `counts_as_mine` and its tests
  change.
- A show the user plans but never starts keeps appearing while it airs;
  moving it to Dropped removes it.

## What would reopen it

The maintainer's answer on Paused, or users asking to choose the
statuses themselves.
