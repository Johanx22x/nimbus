<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0019: Seeding stops at a ratio or a time, whichever comes first

- **Status:** Accepted, with the default limits (ratio 1.0 or 72 hours)
  decided by the maintainer's delegation, 2026-12-22
- **Date:** 2026-12-21
- **Type:** Two-way door: the limits are settings, and a torrent's own
  limits override them; only the "finished is final" rule shapes stored
  state

## Context

A download in the M2 flow is placed into the library (ADR 0020) and
then, per step 9 of the M2 plan, seeds until a policy says stop; then
the engine's copy is removed. The torrent engine (`crates/torrent`) runs
only while the app does, so seeding happens in the user's sessions, not
in the background (out of M2, per the M2 plan). The user's IP address is visible to
the swarm for as long as a torrent seeds (flow F5). Some trackers expect
a share ratio or a minimum seeding time; others do not care.

The engine also needs upload and download rate caps (M2 plan, flow F5
and PR 17), which librqbit 9.1.0 has as session-wide limiters that can
be changed while the session runs.

## Criteria

1. Every download gives something back to the swarm by default.
2. Seeding ends by itself: no torrent seeds forever unless the user asks.
3. The user can change the default, give one torrent its own limits, and
   stop seeding at any time.
4. Nothing the user removed, and nothing that finished seeding, is ever
   seeded again behind their back, after a restart included.
5. The counts survive restarts and crashes, within a small loss.

## Alternatives

- **No seeding:** fails 1 (and ADR 0020's plan to seed from the engine
  folder).
- **Seed while the app runs, with no limit:** fails 2; the exposure
  flow F5 warns of never ends.
- **Ratio only:** a torrent nobody wants seeds forever (fails 2).
- **Time only:** a popular torrent gives back much more than asked, or a
  short limit gives back nothing.
- **Ratio or time, whichever first** (chosen): bounded on both sides.
- **Doing nothing until PR 11:** the download service would have to
  decide it alone, without the engine's counts.

## Decision

- A torrent seeds once every selected file is in, until its **upload
  ratio** reaches a limit or its **seeding time** does, whichever comes
  first, or the user stops it. Either limit can be absent; with both
  absent it seeds until stopped; a zero limit means no seeding.
- The **ratio** is the bytes uploaded over every run divided by the size
  of the selected files (not by the bytes fetched, which is 0 for a
  download resumed from disk). The **seeding time** counts only while the
  torrent seeds: not paused, not while the app is closed.
- **Proposed default:** ratio 1.0 or 72 hours of seeding. To be
  confirmed by the owner; changing it is one constant
  (`SeedLimits::DEFAULT` in `crates/torrent/src/seeding.rs`).
- The default is a setting (`NetworkSettings::seeding`); a torrent may
  have its own limits, set when it is added or later. Both apply live.
- A torrent done seeding is **finished**: saved as such before it leaves
  the swarm, never started again (resume refused, not re-added on the
  next start), its files left in its folder until the download service
  has placed them and removes the engine copy. A removed torrent's state
  is deleted first (as before), so it is never seeded again either.
- The counts are saved with the torrent's state: at least once a minute
  while they change, and whenever the torrent finishes or pauses, or the
  engine shuts down.
- **Rate caps** are engine-wide, bytes per second, 0 for none; at least
  16 KiB/s, as librqbit takes a whole 16 KiB block from its limiter at
  once and fails transfers with a smaller one. A lower cap is raised to
  16 KiB/s rather than refused, and the engine reports the raised value,
  so the settings screen shows the cap that applies: a user who asks for
  "as slow as possible" gets the slowest that works, not an error. They
  apply live.

## Consequences

- Stats carry the ratio, the seeding time and the limits in force, so
  the Downloads screen can show "seeding until 1.0 or 72 h".
- `TorrentState::Finished` is the event the download service waits for
  before removing the engine copy.
- A crash loses at most a minute of seeding time and the uploads since
  the last save.
- Seeding needs the app open; a user who closes it soon after a download
  gives back little. Background seeding is out of M2.

## What would reopen it

- The owner picks other defaults, or wants no seeding by default.
- Background downloads, if a later milestone adds them: the time limit
  may then need to count wall-clock time instead.
- Per-torrent rate caps, if a user asks for them.

## Implementation notes

- 2026-12-21, settings (`crates/app/src/settings.rs`, `[network]`):
  `seed_ratio` and `seed_hours`, each a number or `"none"`, edited in
  Settings → Network and downloads. The ratio is kept in hundredths and
  capped at 100, the time at 8760 hours (a year). The rate caps are
  `download_kib` and `upload_kib`, 0 for none. The notice before the
  first download states the limits in force.
- 2026-12-21, per-torrent limits and "stop seeding" exist in the engine
  (`AddRequest::seeding`, `Engine::set_seeding`, `Engine::stop_seeding`),
  but no screen sets them yet: the app starts every download with the
  default. The Downloads screen (M2 plan, PR 16), which would show
  "seeding until 1.0 or 72 h", is not built yet.
- 2026-12-22, private torrents (BEP 27): a torrent with no limits of
  its own follows the default without its ratio limit when it is
  private (`SeedLimits::default_for`), since the trackers that mark
  torrents private usually count the ratio and an early stop would
  hurt the user's standing there. The time limit stays, so it still
  stops by itself; a default of no seeding stays no seeding, and a
  default with no time limit keeps its ratio, so no private torrent
  seeds forever unless the user asks. The Downloads screen says "no
  limit: private torrent" next to the ratio. Its own limits, when set,
  win as for any torrent.
