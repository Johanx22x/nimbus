<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0014: Keep the tracker's catalogue answers on disk

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: a separate cache file that can be deleted at
  any time, and one layer in `Catalog`; turning it off means not opening
  the file

## Context

Every read of the tracker's public catalogue (a work's page and its
sections, Discover lists, trending, the airing schedule, genres and
tags) was kept in memory for one session only. Each start of the app
drew loading states for what had been on screen moments before, and
read it all again from a tracker that rate-limits every client. The
owner asked for what was seen once to be there at once, to be replaced
only when it changed, and for fewer requests, with two exceptions that
must stay real time: the search palette, and airing times.

## Criteria

1. A screen seen before draws on its first frame after a start.
2. Fresh data sends no request; stale data is replaced only when the
   tracker's answer differs.
3. Search and "what airs next" are never older than the tracker's own
   answer: a search always asks, from the palette or from Discover's
   search box; an airing time that passes makes what names it stale.
4. Nothing of one account or adult policy is ever shown under another,
   and nothing private (list entries, progress, tokens) is written.
   What an account read says which works it looked at and follows: it
   goes when the account does.
5. Losing or damaging the file costs only time.
6. New kinds of read and new filters need no change to the cache.

## Alternatives

- **Do nothing.** Fails 1 and 2.
- **Keep answers in the library database.** One file fewer, but the
  library is the user's data, backed up and migrated with care; a cache
  that may be deleted, rebuilt on any schema change or grow and shrink
  does not belong there (fails 5 in spirit).
- **An HTTP cache under the adapter.** Generic, but GraphQL reads are
  POSTs whose cache keys are request bodies carrying tokens; the
  adapter would have to know what is public, and the app could not
  peek at an answer without a request (fails 1 and 4).
- **A file per answer, like the cover cache.** Simple, but thousands of
  small files, no atomic replace of an entry's freshness, and pruning by
  last use needs an index anyway.

## Decision

A separate SQLite file, `catalog.sqlite3` in the user's cache folder
(`$XDG_CACHE_HOME/teno/catalog`, `0700`; file `0600`; WAL), owned by
`storage::CatalogCache`: opaque values by key, with when each was stored,
until when it is fresh, the tracker's version, and an owner. One process
holds it, as the library's writer lock does; a second instance runs
without it. It is kept to about 64 MiB: the bytes of keys and values are
counted as they go in and out (summed once when the file opens), and
past the limit the entries used least recently go, through an index on
(last use, size), so a write costs the same however full the cache is
(measured: about 40 µs a write at 20,000 entries, where summing every
size on each write had cost 8 to 18 ms). SQLite's pages and its log add
a little on disk; Settings shows the database and its log as they are,
and a prune of more than a megabyte moves the log into the file. The
file does not wait for a sync to disk: a crash may lose the last writes
or damage it, which costs reads. It is emptied when its schema version
changes, and deleted and started again when SQLite finds it damaged.

`Catalog` decides what goes in. A key is the kind of read, the session
it was read under (the account or none, and the adult policy) and the
read's variables in canonical order (by name; sets sorted), hashed.
Values are the tracker crate's own types, serialised; a work page is
written without its list entry, which the screen takes from the synced
lists instead. A fresh answer is served without a request; a stale one
is read again, and if that read fails for any reason but "gone" or
"hidden", the stale one is served silently (the activity indicator
already says when the app is offline). The `peek_*` reads return what
is kept without a request, so a screen draws it on its first frame and
replaces it only if the read differs.

Times to live, in one table (`services::catalog_cache::ttl`):

| Read | Fresh for |
| --- | --- |
| Trending | 15 minutes |
| Pages of works that air or are yet to, the airing schedule, Discover lists | 1 hour |
| Pages of works that have ended | 1 day |
| Characters, staff, a studio's works, genres and tags | 7 days |

An airing time ends the freshness of every answer that names it as next
(a work's page, its episodes, the schedule of the user's own works), a
minute after it; the screens are woken then. A search is never served
from the cache; when its results show a work whose kept page has a
different card, that page is made stale. A text search in Discover is a search too:
never read from the disk nor written to it; nor is a list narrowed by
the user's own lists, which says what is in them and changes with them.
A list narrowed to a studio's works carries up to 2,000 ids: they go
into its key as a digest of the set. The works of a studio, collected
page by page (up to 120 pages for a large one), are kept once collected
to the end, for 7 days, whatever the other filters were: the next run
narrows by them at once, with no page read; one collected only in part
is not kept. When the lists arrive, the
kept pages of their works that went stale are checked fifty to a
request by the tracker's `updatedAt`; unchanged ones are fresh again
without a read, and at most ten changed ones are read again on each
check, a second apart, so a page the user opens meanwhile is not queued
behind them; the rest wait for the next check or to be shown. A large
kept schedule (over 64 KiB) is decoded on a background thread rather
than for the first frame, and drawn when it is in. A work page that
still names an episode as next after it aired is read again 5, 10, 20
and 40 minutes later while it is open.

Keys never cross accounts, but the rows of an account still tell which
works it opened, and its own schedule which works it follows. So each
row read under an account names its owner, as a digest of the account
id (never the id or the name); when the account signs out or another
signs in, every owned row is deleted, and anonymous rows stay. (Every
account's, not all but the new one's: at a switch the session in force
may still be the old one, and the new account loses only some reads.)
A token refused mid-read sends the read again anonymously, and its
answer is kept as anonymous. "Clear cache" in Settings deletes the
files and starts again, on a background thread; a read under way at a
clear or an account's removal does not write its answer after it.

## Consequences

- A screen can show data up to its time to live old (one hour for most,
  a day for ended works) when the tracker changed it in between: the
  trade for sending each read at most once per window. A search, an
  airing time passing, or the batched version check cut that window
  short.
- A warm start sends no request for fresh data (measured in the tests:
  ten kinds of read, ten requests cold, none warm), and checking a
  hundred and twenty stale pages costs three requests instead of a
  hundred and twenty.
- The schedule's reads now span whole UTC days, so a start later the
  same day finds them; a read covers up to a day more of past episodes.
- The schedule of everything that airs is not made stale by each
  episode (one airs every few minutes); it lives out its hour, and
  airing times on it are fixed times the screen compares with the
  clock.
- A sign-out that the app does not live to finish (killed in the
  second it takes) leaves the account's rows until the next sign-out,
  switch or clear.
- Catalogue types now derive serde. A field added later must be
  serialisable too; a value that no longer decodes is dropped and read
  again, and a change in meaning is a schema version bump.
