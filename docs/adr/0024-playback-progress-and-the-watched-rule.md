<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0024: Playback progress and when an episode counts as watched

- **Status:** Accepted. Q3 and Q4 by the owner's answers, 2026-12-22;
  resume (Q10) and the next episode (Q9) decided by the maintainer's delegation, 2026-12-22
- **Date:** 2026-12-22
- **Type:** Two-way door: the threshold is a setting; only "never lower
  the tracker" shapes what is sent

## Context

For manga, a chapter is read when its last page is shown, and sync sends
the highest completed chapter, never lowering the tracker. For video,
the end of the file is often credits and a preview the viewer skips, and
mpv reports position and duration for media that may be hostile: a file
can claim any duration. The tracker's progress for anime is a count of
episodes (`Progress.count`), and sync already handles anime counts,
rewatch and conflicts.

## Criteria

1. Closing during the credits still counts the episode.
2. A bogus file cannot mark an episode watched at once.
3. One rule for what goes to the tracker across media.
4. The tracker never goes down, and never past what the entry has.
5. The position survives quitting and crashes, with a small loss.

## Alternatives

- **Threshold:** 85% of the duration or end of file (chosen, Q3 (a));
  the last chapter named as an ending, else 90% (relies on media text);
  end of file only (misses those who close in the credits).
- **Watching ahead** (tracker at 2, watching 5): send the highest
  watched, never lower (chosen, Q4 (a)); ask before a jump (one more
  dialog); send only progress + 1 (the tracker drifts from what was
  watched).
- **Doing nothing:** the user updates the tracker by hand.

## Decision

- **Watched** is reached at a share of the duration, 85% by default and
  a setting from 50% to 100%, or at end of file, whichever comes first.
  It needs a duration of at least 60 s from mpv, and the threshold
  reached by playback or by a seek the user made, never by a position
  mpv reports on its own. Durations of 48 h or more are refused by the
  IPC layer.
- **What is sent:** the highest watched episode, as for manga, through
  the existing outbox: for the local work if there is one, else for the
  remote target of the tracker entry the download was picked for. The
  tracker is never lowered; a conflict goes to the existing conflicts
  screen; rewatch uses `rewatch_from`. An episode number beyond the
  entry's known total is never sent. A work on no list syncs nothing
  (ADR 0020).
- **Position** is saved off the UI thread every 10 s, and on pause, on
  seek, at end of file and on quit (within 200 ms). For a library file
  it is kept with the chapter's progress; for a file still in the engine
  (a download or a cached stream, ADR 0026) with the download's file
  row, and it moves to the chapter on placement or promotion with its
  watched time.
- **Resume (Q10):** the next play of the same file resumes when the
  saved position is past 30 s and before the watched threshold, with
  "Start over" in the Now playing bar for 10 s.
- **Next episode (Q9):** at end of file, when the next episode is in the
  library, in the same torrent or in the cache (ADR 0026), it plays
  after a 5 s countdown with Cancel; otherwise the bar offers "Find
  episode N". Auto-next is a setting, on by default. Nothing is ever
  fetched that the user did not pick.
  Superseded by [ADR 0038](0038-the-next-episode-card.md): a card in
  the credits, a 10 s countdown, and one-click Play's pick.

## Consequences

- An episode counts as watched as soon as the threshold is passed, so
  the list's watched fill and the next-episode tick move during the
  credits.
- The tracker update is one change and no dialog, as for manga.
- A crash loses at most 10 s of position.
- Schema V9 adds the position and duration columns (M3 plan, data
  model).

## What would reopen it

- Users finding 85% too early on long specials or films: the setting
  covers it, a per-kind default would reopen this.
- A tracker that counts partial episodes.

## Implementation notes

- 2026-12-22: schema V9 keeps the played time with the position
  (`played_ms` on `chapter_progress` and `download_files`): the watch
  clock's credit for the next session, never past the duration, the
  larger of two records kept (`EpisodeProgress::merge`). A saved
  position is never credit. It moves with the rest on placement.
- 2026-12-22: watched to the outbox (`crates/domain/src/watched.rs`,
  `sync::record_playback`). An episode within the linked entry's known
  count is that entry's; past it, it goes through the season chain to
  the linked entry or a later season, and is otherwise clamped to the
  count. A file naming a season is sent only when every episode of the
  work that names a season names the same one, since release seasons
  need not be the tracker's. Past the count with no chain known
  (offline, or not read yet), nothing is queued for that episode:
  clamped onto the linked entry it could complete an entry whose last
  episode was never watched. Another entry is updated through the
  local work linked to it, else by its id, and only when the last lists
  show it on a list. Planning becomes Current on the first watched
  episode, and reaching the known count sets Completed (Planning,
  Current, Paused); Paused otherwise stays Paused. Completed and
  Dropped entries are never sent anything. A Repeating entry keeps its
  status and is sent an episode only when nothing higher was watched
  on this device; a kept rewatch (`rewatch_from`) counts the episode
  just watched. The pass counts an anime work's own progress by the
  same rules, leaving out episodes past the known count.
