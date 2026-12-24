<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0007: Sync state belongs to one account

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door: the owner is a column and a check at sign-in,
  both inside `storage` and the sync engine

## Context

The M1 audit found that the sync state was keyed by tracker only. The
links between local works and list entries, the status and progress they
mirror, and the outbox of queued changes had no account. When one account
signed out and another signed in on the same device, the next pass mixed
the first account's mirrored status and progress with the local reading,
pushed the result to the second account, created entries on its list,
and sent the first account's queued changes to it.

Two things on the device are not the same kind of data:

- **Reading progress** (which chapters are finished) belongs to the
  device. Whoever reads on it reads there.
- **Sync state** (links, the remote state they mirror, queued changes)
  describes one account's list.

## Criteria

1. Nothing of one account reaches another account's list on its own: no
   progress, no status, no new entries, no queued change.
2. No change the user made is lost: a change queued for an account is
   kept until that account has it.
3. Signing in with the same account again changes nothing.
4. The rule is enforced in one place, close to the data, and fails
   closed.

## Alternatives

- **One database per account.** Clean separation, but reading progress
  is the device's and would have to be copied or split, and the library
  scan would run per account.
- **Wipe everything on sign-out.** Meets 1, fails 2 and 3: an offline
  change queued before the sign-out is lost, and signing back in starts
  from nothing.
- **Ask the user what to do on a switch.** Safe, but it needs a screen
  that does not exist yet, and until it is answered nothing can sync.
- **Doing nothing.** Fails 1.

## Decision

The per-tracker state records its owner (`tracker_state.owner`), and
every outbox row records the account it was queued for. At sign-in,
before the token is kept, the reply and any pass, and again whenever a
session opens, before anything is read or sent, the engine claims the
state for the account in one transaction:

| The state's owner | What happens |
|---|---|
| None yet | The account adopts it: the links, and any rows queued before any account signed in. The device's reading before it counts as its own, since nobody else was signed in. |
| The same account | Nothing. |
| Another account | Every link to the tracker is removed, with the status, score, progress and sync time it mirrored. The old account's rows stay, tagged with it. The new owner is recorded with the time it took over: now, or just after the newest completion stored if the clock ran ahead. |

Then:

- **The outbox hands out only the owner's rows.** Another account's rows
  are *held*: never sent, never merged with the new owner's, and sent
  only once their own account signs in again. They are kept with **no
  time limit**: updates are absolute and never lower progress, so a late
  one is harmless, and dropping them would lose the user's changes. The
  sync status counts them (`held`) for a later "changes waiting for
  another account" screen.
- **An account that took over reads only what it reads.** Only chapters
  finished after it took over (`chapter_progress.completed_at`) count as
  its reading, both for the catch-up when a work is linked and for the
  updates reading queues. Opening a chapter finished earlier does not
  count; finishing it again does. So the second account's list gets
  progress only for works on its list and for what it reads after
  signing in.
- **Reading belongs to whoever is signed in when it happens**, never only
  to the owner on record. While an account is signed in, its reading is
  queued for it, and only once the state is claimed for it. From the
  moment a sign-in is asked for until the claim is written, and while
  nobody is signed in, nothing is queued for anyone: the reading stays
  on the device. The first account to sign in on a device still gets
  that reading, as it adopts the state and all the reading there counts
  as its own; an account that takes the state over does not.
- **A sign-in whose claim cannot be written is refused.** No token is
  kept and nothing changes; the login screen says sign-in is not
  available. So a kept token is the owner's on record.
- **The database knows whether an account is signed in**
  (`tracker_state.session_open`). Every claim sets it in its own
  transaction; a sign-out (in the same write as its note), a refused or
  expired token, and a pass that finds no token clear it. At start,
  before any token is loaded (which may wait on an unlock prompt),
  reading is queued for the owner on record only if it is set, and for
  no one otherwise.
- **A crash between the claim and keeping the token** leaves the new
  owner on record and the flag set, with the token from before still in
  the secret store, if there was one. With none, the first pass finds
  no token and nobody is signed in; signing in again finds the state
  already claimed. With an older account's token, reading between the
  start and the first pass is queued for the new owner on record, the
  account that was signing in, never for the older one; the first pass
  opens the older account's session, its claim takes the state back,
  and those rows are held for the new owner until it signs in.
- **An update is tagged with the account it was worked out for.** If
  another account takes over between working it out and writing it, it
  is held for the first one. An update worked out before any account
  signed in belongs to the account that adopted the state
  (`adopted_by`), however late it is written.
- **A chapter counts as finished when it is finished.** The reader saves
  a chapter as completed only once it is read to the end in that view;
  opening or paging through a chapter finished earlier keeps its old
  completion time.
- **It fails closed.** If the owner cannot be read or written, no session
  opens.
- When a session ends (sign-out, a refused token, another account), the
  screens drop the lists they show. A sign-out also clears the status,
  score and progress the links mirror; the links stay, so the same
  account signing in again finds its works matched.

## Consequences

- Switching to another account and back keeps every queued change: the
  first account's held rows are sent when it returns, and nothing of the
  second account's reaches it. But the return is a takeover like any
  other: its links are rebuilt by title, and its reading counts again
  only from the moment it returned. Reading it did on this device before
  the switch and had not queued (for example, chapters finished while a
  work was not linked) is not sent on its own.
- An account that took over does not get the earlier reading on this
  device, even if it is the same person with a second account. Reading a
  chapter again, or setting progress on the tracker, is the way.
- Reading done while signed out, on a work already linked, is queued for
  no one. The same account signing in again gets it with the next
  chapter it finishes, since that update carries its highest chapter;
  another account never gets it.
- Databases from before this change have no owner: the first account to
  open a session adopts what is there. Before this change there was no
  release, so this only concerns development databases.
- Held rows stay until their account signs in. A row for a deleted work
  goes with the work.

## What would reopen it

- Several accounts signed in at once.
- A screen that lets the user send held changes to another account, or
  drop them.
- Trackers whose account ids are not stable.
