<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0016: Sync conflicts: ask unless one answer is clearly right

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: the rules are one module of the sync planner
  (`crates/tracker/src/sync/rules.rs`), the state two tables

## Context

Until now a sync settled every difference by itself: the larger
progress, field by field, and the status with the later timestamp
(`without_a_base_conflicts_take_max_progress_and_the_later_status` in
`crates/tracker/src/sync.rs` still encodes it). That is wrong in the
cases that matter most. A rewatch started on the tracker's site (progress
back to 0) was undone by the device's higher progress, and a status
chosen on one side was silently replaced by one chosen on the other.

It also could not tell a change from a stale value: without knowing what
the last sync saw, a difference says nothing about which side moved.

The Library also waited for the network on every launch: the lists a
pass read were kept only in memory, so a start showed nothing of the
tracker until the first pass ended.

## Criteria

1. The maintainer's answer on 2026-12-18: "better to ask", with the rules
   below.
2. Nothing the user changed is lost while a question waits.
3. One question never stops the rest of the sync.
4. Questions belong to one account (ADR 0007).
5. The Library shows what was seen before, at once, without the network.

## Decision

**A conflict exists only when both sides changed the same field since
the last sync.** Each field is compared with its **base**, the value the
last sync saw on the tracker:

| Case | Outcome |
|---|---|
| Only one side changed the field | That side's value, no question |
| Both changed it to the same value | Nothing to decide |
| Progress: both went up | The higher, by itself |
| Progress: the tracker went down (a reset, a rewatch) below what this device read | **Ask**, even with nothing queued here |
| Progress: this device read on while the tracker stays below what this device had read (a reset the user kept) | **Ask** |
| Status that only follows the progress: reaching the last episode or chapter makes Completed; the first progress on a planned work makes Watching or Reading | By itself |
| Status changed to different values on both sides | **Ask** |
| Score different on both sides | **Ask** |
| The tracker removed the entry and this device changed it since | **Ask**: "Removed on the tracker" against this device's values |
| The tracker removed the entry and this device did not change it | It stays removed |

For the status row: reaching the end is a fact, so Completed wins over a
status the other side chose when the merged progress reached the known
length. "Started" is only the default for a first episode, so it gives
way to a status the other side chose. Without a known length, Completed
is a choice like any other.

**The base** has two sides. The tracker's is the value the last sync
saw there. This device's is its own progress then, kept on the link
(`device_progress`) and set at the end of every pass for each work with
nothing left queued. This device's reading never goes down, so it
changed only when it read further than its side of the base: reading a
chapter again after a reset is not a change. A work waiting for an
answer keeps the base its conflict was found against. Otherwise the
tracker's side is the work's entry in the lists the last pass kept
(below), and before any were kept, the status and progress its link
mirrors. With none of them (a work linked just now,
the state of an account that signed out) nobody can tell who changed
what, and the old rule applies.

**Asking.** A work the rules cannot settle is a conflict, stored per
work and account (`sync_conflicts`, schema version 5) with the base,
both sides' values and when each changed. Until it is answered nothing
of that work is sent: its outbox rows are held, neither sent nor
dropped, and its link keeps the base. The rest of the pass goes on. A
push whose fresh read of the entry shows the tracker changed the same
field meanwhile is held the same way. Each pass works the conflicts out
again from the base, the outbox and the lists, so one the two sides have
since agreed on goes by itself.

The activity indicator shows a small accent dot, and its popover one
calm line, "1 change needs you", which opens a dialog in the app's
dialog style: per work, both values and when they changed, and two
buttons, **Keep this device** and **Keep the tracker**. "Later" closes
it and keeps the question. The chip keeps saying when the app last
synced.

Settling one is one transaction: the link takes the tracker's values as
its base; *Keep this device* queues this device's values through the
normal outbox, which the next pass sends; *Keep the tracker* drops the
work's held rows and takes this device's progress as its side of the
base. For a removed entry, *Keep the tracker* also unlinks the work, and
*Keep this device* clears its base so the next pass adds it back.

The planner reads every entry fresh before writing it, and a push that
sends nothing keeps that fresh entry as the next base. The tracker has
no conditional write, though: a change made there between the fresh
read and the write is overwritten. The fresh read narrows that window to
one request; it does not close it. A write whose answer is lost is read
once more, so it is not taken for a change made on the tracker.

**One account.** Conflicts are read, replaced and settled only for the
account that owns the sync state now, and shown only while it is
signed in. Another account's stay, untouched, until it signs in again,
like its held outbox rows.

**The lists last seen.** Every pass keeps the lists it read, as they are
after its own writes, in the library database for their account
(`remote_lists`), never in the catalogue cache, which holds public data
only. When the worker starts, before the first pass, it sends them to
the screens if an account is on record as signed in, and only that
account's. The first pass replaces them; if no session opens (no token,
a sign-out noted, a refused token) they are taken back off the screens.
A sign-out and a change of account drop them. The encoding is lenient:
an entry that does not decode is left out, unknown fields are ignored,
and image addresses are checked again against the adapter's hosts.

## Alternatives

- **Keep settling everything by itself.** Fails criterion 1; it is what
  undid rewatches.
- **Always ask on any difference.** Most differences are one side
  moving on; asking about them would bury the real questions.
- **Last writer wins by timestamp.** Clocks on two devices disagree, and
  a reset is not more recent than the reading it undoes in any useful
  sense.
- **Block the whole sync until answered.** Fails criterion 3.
- **Keep the lists in the catalogue cache.** The cache is for public
  data shared by every account; the lists are one account's.

## Consequences

- This device never lowers progress through the outbox, so today the
  "went down" row only arises on the tracker's side; the rules treat
  both sides alike for when it can.
- Nothing on the device edits scores yet, and the tracker interface has
  no score in its updates, so the score row is a rule with tests that
  no pass can reach yet.
- A start shows the lists of the last pass immediately; they can be as
  old as that pass.
- Database version 5 adds two tables, and this device's side of the
  base to the links. The folder is private to the user (0700) and the
  database files 0600, tightened on every open. The lists kept leave
  out each entry's notes and other details: no screen needs them on
  the first frame.
- After the user keeps a tracker's reset, reading on past where this
  device was asks again, chapter by chapter, until the tracker catches
  up: the device counts the highest chapter read and has no rewatch of
  its own to send.

## What would reopen it

A device that edits scores or lowers progress, several accounts signed
in at once, or users finding the questions too frequent.
