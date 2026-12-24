<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Entry editing: the API for the screens

What the work page's entry editor (design option A) reads and calls.
Everything is on `Services` (`crates/app/src/services/entry.rs`). The
values come from `domain::entry`. Nothing here blocks: every edit shows at
once and goes through the sync worker and the entry outbox.

## Reading

| Call | Gives |
|---|---|
| `entry_view(key: WorkKey) -> Option<EntryView>` | The entry with queued edits laid over it. `None` while no lists of the signed-in account are shown. |
| `can_edit(key) -> Result<UserId, EditBlocked>` | Whether the entry can be edited now. |
| `can_favourite(key)` | The same check for the favourite, which needs no entry. |
| `favourite(key, page: Option<bool>) -> Option<bool>` | Whether the work is a favourite. The last value asked for wins. Otherwise it is what the tracker confirmed in this run, else `page`, which is `MediaDetails::favourite` from the work page read. |
| `score_format() -> Option<ScoreFormat>` | The account's score format. `None` until the first pass reads it; the score control is disabled then. |
| `custom_list_names(kind) -> &[String]` | The account's lists, in the tracker's order. Names are exact and may be long or decorative. |
| `entry_conflicts() -> &[EntryConflict]` | The entry questions of the signed-in account. |
| `conflict_count()` | Reading questions plus entry questions, for the activity dot ("1 change needs you"). |
| `edit_refusal(key) -> Option<&EditRefusal>` | Why the last edit did not stay. Dismiss it with `dismiss_edit_refusal(key, cx)`. |
| `work_title(key) -> Option<String>` | The work's title in the user's language: from the lists, a work being added, or a page that called `note_work`. Names the work of an entry question when the lists no longer hold it. |

`EntryView` has these fields:

- `listed`: whether the work is in the lists.
- `values: EntryValues`: status, progress, volumes, score, the two dates,
  repeat, notes, private, hidden, and `lists` (a set of names).
- `pending`: the fields with an edit queued.
- `facts: WorkFacts`: the total and volumes for "of 24", and `manga`.
- `format` and `lists`: the account's score format and its list names.
- `deleting: Option<SystemTime>`: when the undo window ends.
- `sync: EntrySync` (`Synced { at }`, `Waiting { offline }`, `NeedsYou`): the
  line under the header.
- `conflicts`: the questions about this entry.

`EditBlocked` is one of:

- `Unavailable`
- `SignedOut`
- `Unconfirmed`: a token is kept, but no account is confirmed and no kept
  lists are shown.
- `Hidden`: an adult work, or one not known not to be, on an account that
  does not show them.
- `NotListed`: show "Add to Planning" instead.
- `Deleting`

Offline at start, with the kept lists of the owner on record shown, edits
are allowed and queued for that owner.

`Services::remote()` (the Library, Home, cards) already shows the queued
values. An entry whose removal is queued is left out.

## Editing

```rust
services.edit_entry(key, &EntryChange::Progress(8), cx)?;          // Result<(), Refused>
services.edit_entry(key, &EntryChange::Score(Some(score)), cx)?;
services.edit_entry(key, &EntryChange::List { name, member: true }, cx)?;
let undo_until = services.delete_entry(key, cx)?;                  // SystemTime
services.undo_delete(key, cx);                                     // bool: a removal was waiting
services.set_favourite(key, true, cx)?;
services.resolve_entry_conflict(shown.clone(), Keep::Device);      // or Keep::Tracker
```

`EntryChange` has these variants:

- `Status(ListStatus)`
- `Progress(u32)`
- `Volumes(u32)`: manga only.
- `Score(Option<FormatScore>)`: `None` is "No score".
- `Started(Option<FuzzyDate>)` and `Completed(Option<FuzzyDate>)`
- `Repeat(u32)`
- `Notes(String)`: up to `MAX_NOTES` = 2000 characters. Line breaks and tabs
  are allowed. Empty clears the notes.
- `Private(bool)`
- `Hidden(bool)`
- `List { name, member }`: one tick. Any number of lists.

`edit_entry` checks the value first. On failure it returns
`Refused::Invalid(InvalidEdit)`, nothing is queued and nothing moves. The
`InvalidEdit` is one of `TooHigh`, `NotManga`, `BadNotes`, `UnknownList` or
`WrongFormat`.

Then it adds the approved side effects. Each one is queued as its own
field, tied to the edit that caused it, and sent only with that edit.
If the cause is asked, the side effect waits with it. If the cause keeps
the tracker's value, the side effect is dropped. A side effect never
asks and never overwrites a value the tracker has.

- Completed fills an empty finish date with today. When the length is
  known, it also fills the progress, and a manga's volumes, up to it.
- Current fills an empty start date.
- The first progress on a Planning work makes it Current and fills the
  start date.
- Progress reaching the known total makes the work Completed and fills the
  finish date. A Repeating work also counts one more repeat.

The view shows all of it at once.

**Refusals** (`Event::EditRefused`) arrive as `edit_refusal(key)` and
`Changed::Library`. The fields roll back to the tracker's values by
themselves. `Refused` is one of:

- `SignedOut`
- `Store`
- `Tracker(String)`: the tracker refused it for good.
- `ListGone`: the list was deleted on the tracker.
- `TooLate`: the undo arrived after the removal was sent.
- `Hidden`: an adult work, on an account that hides them.
- `Deleting`: a removal is queued for the work, so no other edit is.
- `NotListed`: the work is not in the lists, or was removed on the
  tracker.

The text in `Tracker(String)` is our own wording of the failure, such as
"not kept" or "refused by the tracker (400)". It is never the tracker's
message.

## Scores

`FormatScore` is a score in one format, kept in tenths of that format's
unit. For example, 8.5 in the decimal format is 85, and 4 stars are 40.

- **Shown:** `to_string()` gives `85`, `8.5`, `8`, `4` or `2`. For three
  faces, `smiley()` gives the face.
- **Typed:** `ScoreFormat::parse("8,5")` accepts a dot or a comma and rounds
  half up to the format's grain. It returns `Ok(None)` for empty text or 0.
- **Stepper:** `FormatScore::stepped(current, format, up)` moves by 0.5 in
  the decimal format and by 1 in the others.
- **Built:** `FormatScore::units(format, n)` makes a score from whole units
  (8, 4 stars, 2 neutral).

The score is sent in the account's own format, so the tracker shows exactly
what was picked. The 100-point copy, `to_points()`, is only for sorting and
cards.

## Delete and undo

`delete_entry` queues the removal at once with `not_before = now + 10 s`
(`UNDO_WINDOW`). The entry leaves every list straight away. The worker does
not send the removal before `not_before`.

`undo_delete` takes the removal out of the queue on the worker thread,
which is also the only thread that sends it, so the two never race. If the
removal was already sent, the entry goes again and `Refused::TooLate`
arrives.

Quitting inside the window cancels the removal: at the next start the
entry is back. Only a removal whose window ran out while the app was
open is sent, even after a restart.

The tracker side keeps a backup first. An entry with section scores is
refused, as `remove_entry` always does.

## Conflict dialog rows (ADR 0016, entry fields)

`EntryConflict` has these fields:

- `key`
- `field: EntryField`
- `base`, `device` and `tracker`: each a `FieldValue`.
- `device_at` and `tracker_at`
- `tracker_entry`: only for a removal (`field == Delete`), the tracker's
  current entry.

Show one row per field, with its two values. The buttons map to these
answers:

- **Keep this device** is `Keep::Device`. The edit is sent without asking
  again. For a removal, it removes the entry anyway.
- **Keep the tracker** is `Keep::Tracker`. The edit is dropped.

Each field is held alone; the entry's other edits still go.

## Limits to know

- The lists kept for the next start leave out notes and dates, which
  are private. Before the first pass of a run, those fields read as
  empty. An edit made then is asked about if the tracker had a value;
  it is never overwritten. Until a pass has read them, show these
  fields as loading.
- Score conversion between formats is the app's own: the tracker does
  not document its rounding. It is used for ordering only. Scores are
  always sent in the account's format.
- A date can be known only in part: a year, a year and month, or a
  month and day with no year. `FuzzyDate::year()` is an `Option`. A
  partial date is a value, not an empty one, so it is shown as it is.
