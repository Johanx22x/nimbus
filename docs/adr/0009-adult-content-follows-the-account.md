<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0009: Adult content follows the account's own setting

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: decided in one function, enforced in a few
  known places

## Context

Search, Discover, the Schedule and the work page read the tracker's
catalogue, which includes works the tracker marks as adult. The tracker
account already has a setting for whether its owner wants to see them.
The app needs one rule for when those works appear, and it must not
show them to someone who did not ask for them, for example after a
sign-out, with a refused token or when a read fails.

## Criteria

1. Nobody sees adult works without having asked for them.
2. Any failure (offline, signed out, refused token, unreadable setting)
   errs towards excluding them.
3. A choice the user already made on the tracker is respected.

## Decision

- **One rule, in one place.** `adult_content` in
  `crates/app/src/services/catalog.rs` decides. Adult works are included
  only when there is a session and the account's own setting says yes.
  Signed out, an account that does not say, a session that could not be
  opened (no viewer could be read, for example when offline), and a
  token the tracker refuses (the read is retried anonymously) all mean
  excluded. The app has no setting of its own. The maintainer chose this
  policy on 2026-12-18, answering a direct question with "Follow your
  account's setting".
- **Enforced more than once.** Where the tracker supports it, the query
  filters: search and the Discover lists send the adult flag, and leave
  it out only to include adult works. The work page and the airing
  schedule cannot be filtered at the source. In every case the client
  filters the answer again, keeping only works the tracker marks as not
  adult, so a work with no flag is excluded too: an adult work page
  answers `Error::AdultHidden`, and an airing episode whose work is
  adult or missing is dropped. All of this is in the adapter's
  `catalog.rs` (`crates/tracker/src/<adapter>/catalog.rs`; the folder is
  named after the tracker, see "Naming third parties" in
  docs/process.md). Discover checks each card once more at draw time
  (`crates/app/src/services/discover.rs`, `allowed`;
  `crates/app/src/ui/discover.rs`, `row_cards`).
- **Adult-only genres are hidden** from the genre chips while adult works
  are excluded, since they would only ever show an empty list
  (`shown_genres` in `crates/app/src/services/discover.rs`).
- **Cached data carries its policy.** Every read is tagged with the
  policy it was sent with and the account whose token went with it
  (`ReadTag` in `crates/app/src/services/catalog.rs`). Caches such as the
  airing cache (`crates/app/src/services/airing.rs`) empty themselves
  when the session's tag changes, and drop fetches started under the
  old one.

## Alternatives

- **An app setting** (off by default): a second switch that can disagree
  with the account, and one more way to get it wrong.
- **Always exclude**: simple, but ignores a choice the user already made
  on the tracker.
- **Trust the query alone**: one missed variable or a changed server
  default would leak adult works; the client checks cost little.
- **Doing nothing** (whatever the tracker returns by default): relies on
  a server default the app does not control, and treats a work with no
  flag as allowed.

## Consequences

- A user who wants adult works changes it on the tracker, not in Teno.
- A tracker outage or a refused token hides them until a session with a
  readable setting exists again.
- Tests cover the failure paths and the enforcement points; a new screen
  that reads the catalogue must go through the same `Catalog` reads.

## What would reopen it

A second tracker without such a setting, or users asking to hide adult
works on a device while their account allows them.
