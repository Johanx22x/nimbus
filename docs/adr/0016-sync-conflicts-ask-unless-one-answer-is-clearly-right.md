<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
| Progress: this device above the tracker, with nothing known of this device's side (a work linked just now, reading while signed out, a database from before the device's base) | **Ask**, once |
| Progress: the same, over a planned entry with no progress | By itself: a catch-up |
| Progress without any base: a count queued here above a tracker that has some progress | **Ask**; never the higher by itself |
| Progress in a rewatch (the user kept a tracker value below this device's) | The chapter or episode just read, if above the tracker; never asks |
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
mirrors. With none of them (a link that mirrors nothing, a work added
back after the user kept it) nobody can tell who changed what: a status
goes by the later change, and a higher count here over a tracker with
some progress is asked, never taken as the higher.

**Linking.** A work linked as it is first seen on the tracker catches up
by itself only over an entry with no progress that is still planned.
At or below the tracker it is only linked; above any other tracker value
it is asked about, since the tracker may have been reset on purpose. A
link the user moves to another entry, or one placing a download makes,
goes the same way: moving drops what was queued for the old entry (the
owner's on record; another account's is held for its own links), and
the first pass that finds the new entry treats the work as linked just
then. A change queued after the link moved and before that pass is
weighed against no base, never against the lists last seen.

**Asking.** A work the rules cannot settle is a conflict, stored per
work and account (`sync_conflicts`, schema version 5) with the base,
both sides' values and when each changed. Until it is answered nothing
of that work is sent: its outbox rows are held, neither sent nor
dropped, and its link keeps the base. The rest of the pass goes on. A
push whose fresh read of the entry shows the tracker changed the same
field meanwhile is held the same way. A held question is never settled
again by the rules, which could write: each pass shows it with each
side's values now, and it goes, without a write, only once both sides
agree. Each divergence is asked once; an answer is followed without
asking again.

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
base. When the tracker's kept value is below this device's, the link
records a **rewatch** (`rewatch_from`, schema version 6) with this
device's highest: reading here then sends the chapter or episode just
read, never the old highest, and asks nothing, until the tracker is back
at or past that highest and the rewatch ends. For a removed entry, *Keep the tracker* also unlinks the work, and
*Keep this device* clears its base so the next pass adds it back.

The planner reads every entry fresh before writing it, and a push that
sends nothing keeps that fresh entry as the next base. The tracker has
no conditional write, though: a change made there between the fresh
read and the write is overwritten. The fresh read narrows that window to
one request; it does not close it. A write whose answer is lost is read
once more, so it is not taken for a change made on the tracker.

**Entry fields (the work page's editor).** Every other field of an
entry the user can set is queued as its own row (`entry_edits`, schema
version 7): status, progress, volumes, score, start and finish dates,
repeat, notes, private, hidden from status lists, and one row per custom
list ticked or unticked, by name. A newer edit of the same field
replaces the row and keeps the first one's base; one back to the base
drops it. Rows belong to one account, like the outbox's.

Each pass, after the progress pushes, reads every edited entry fresh and
decides per field, against the base the edit was made from:

| This device | The tracker | Result |
|---|---|---|
| changed | as the base | sent |
| changed | changed to the same value | done |
| changed | changed to another value | **asked** |
| progress or volumes went up | went up too | the higher one |
| repeat count changed | changed too | **asked**: two rewatches counted apart are not one |
| score changed | the same score in another format | done |
| ticked or unticked list A | ticked or unticked list B | both, merged |
| ticked a list | the list was deleted | taken back, with a reason |
| a side effect (below) | set otherwise | the tracker's; never asked |
| a side effect | its cause is asked | waits with it |
| a side effect | its cause kept the tracker's value | dropped |
| a status the user picked | changed to another | **asked** |

Only the fields decided "sent" go, in one save. A field that is asked
waits for the user and does not hold the entry's others. Unanswered,
nothing is overwritten. The rows of the dialog are the same: one per
field, with both values.

Side effects of an edit are queued as edits of their own, each naming
its cause (`cause`), and are sent only with it:

- Setting Completed fills an empty finish date. When the work's length
  is known, it also fills the progress, and a manga's volumes, up to it.
- Current fills an empty start date.
- The first progress on a planned work makes it Current.
- Progress reaching the total makes it Completed.

A side effect only fills in. If the tracker answered otherwise, its
value stays and nothing is asked. A higher progress there is never
lowered. A date known only in part (a month and day with no year) is a
value, never an empty one. A newer edit of the cause, or the tracker's
value kept for it, drops its side effects. The tracker documents none
of these on its side, so they are sent explicitly. A tracker that also
applied one would find it already set.

The answer to a save must hold what was sent. A field the tracker did
not keep is taken back, with a reason. A refusal is kept and logged as a
kind of failure, never as the tracker's text, which can echo what was
sent. A read or a save that keeps failing gives up after the tries every
change gets.

The score is sent in the account's own format and read back in it, so
the tracker shows exactly what was picked. If the format changed
between the edit and the send, the 100-point value is sent instead.

**Removal.** A removal is queued at once, with an undo window of ten
seconds (`not_before`). Only the worker thread sends rows or takes them
back, so an undo and a send never race. An undo after the send is told
"too late".

Each pass arms the removals whose window ran out while the app was
open, even a pass the tracker fails, by clearing `not_before`. At start,
a removal not armed is cancelled and the entry stays. So quitting inside
the window cancels it, and nothing destructive happens unless the
window ran out with the app open.

The removal carries a fingerprint of the entry as it was shown, or of
what its queued add makes. If the tracker changed the entry since, the
removal is asked, never done blind. As with every list edit, the backup
comes first. Once the entry is removed, its other edits and questions go
with it, except the favourite.

An open window schedules a pass for when it ends. That pass is never
sooner than the pass's own retry, so a rate limit's backoff still holds.
A removal waiting for the user or for the tracker schedules nothing of
its own.

**Favourite.** The favourite is not part of the entry and is never
asked: the last value the user picked wins. The tracker's call flips the
favourite, so it is read first and sent only when it differs, then read
again. A toggle made elsewhere at the same moment shows in that read.
It is then tried again from a fresh read on the next pass, up to the
usual tries.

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
- The work page edits scores and the entry's other fields (above), so
  the score row is now reached. The progress outbox still never lowers
  progress; the editor can lower it, as an entry edit.
- A start shows the lists of the last pass immediately; they can be as
  old as that pass.
- Database version 5 adds two tables, and this device's side of the
  base to the links; version 6 adds the rewatch; version 7 adds the
  entry edits and their questions. The folder is private to the user (0700) and the
  database files 0600, tightened on every open. The lists kept leave
  out each entry's notes and other details: no screen needs them on
  the first frame. An edit made before the first pass of a run takes
  its base from these lists, so a note or date edited then reads as
  changed on both sides and is asked, never overwritten.
- A library from before this device's base asks once about every work
  this device has read further than the tracker shows; those answers
  are the price of never guessing which side moved.

## What would reopen it

Several accounts signed in at once, users finding the questions too
frequent, or a tracker that documents a conditional write or its own
side effects.
