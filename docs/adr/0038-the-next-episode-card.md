<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0038: The next episode: a card in the credits, picked as Play picks

- **Status:** Accepted: the maintainer's decision, 2026-12-24, after the
  owner's hand test of video in the window found no way to the next
  episode. It replaces the "Next episode (Q9)" part of
  [ADR 0024](0024-playback-progress-and-the-watched-rule.md). The owner
  reviews it with the pull request.
- **Date:** 2026-12-24
- **Type:** Two-way door: the rules sit in `ui::now_playing::next`
  (`due`, `play_button`) and `Playback::next_after`

## Context

ADR 0024 played the next episode after 5 s at the end of a file, and
only for a library file with the next one in the library. Most episodes
the owner watches are streamed from the cache for a work not in the
library: they had no next episode at all, and the bar's Next was
hidden. One-click Play (ADR 0030) already knows how to find an episode
that is not on disk.

## Criteria

1. Every episode with a next one offers it: library file, cached
   stream, or a release to pick.
2. Nothing doubtful plays on its own (ADR 0030, criterion 2).
3. The credits can be skipped without waiting for the end.
4. The user can always stop it, and turn autoplay off.

## Alternatives

- **Where the next episode comes from:** the library's next file, a file
  of a local work linked to the same entry, a cached stream of the next
  number, else one-click Play's pick (chosen; the episodes list's
  order); the library only (the M3 rule, fails criterion 1); always
  one-click Play (fetches what is already on disk).
- **When it is offered:** a card at the end and in the last 90 s once
  past half the episode, with a 10 s countdown (chosen); at the end only
  (the credits play out, criterion 3); chapter marks named as an ending
  (rely on media text, ADR 0024 rejected them for the same reason).
- **When one-click Play is asked:** as the card shows, holding what it
  picks until the countdown ends (chosen: the card can say "no sure
  release" before it would play); when the countdown ends (the card
  cannot tell, and the list opens by surprise); at load (searches the
  feeds for every episode, watched to the end or not).
- **Doing nothing:** the user goes back to the page and plays the next
  episode by hand.

## Decision

- `Playback::next_after` resolves the next episode when an episode
  starts, off the UI thread: the library's next file, else, by the
  number after its own on the entry it is of, a file of a local work
  linked to that entry, a cached stream of that number, else
  `NextSource::Find`. The root offers `Find` only while the entry's known
  count has that number, from the release list Change would open
  (`now_playing::change`).
- **The card** shows over the bar, centred, at most 520 px: at the end,
  or in the last 90 s once past half the episode. It names the episode
  ("Episode 5 · title" when the file gives one), counts down 10 s and
  plays it, with Cancel and Play now. Paused before the end, the count
  waits. Seeking back out of the credits takes it away. Without "Play
  the next episode" (Settings → Player, on by default) it has no count.
- **One-click Play asked ahead:** for `Find`, the card opens Find
  episodes unseen with one-click Play on and `FindEpisodes::hold`: its
  pick is kept. At the count's end it plays (`let_go`). With no release
  it is sure of, the card says "No sure release for Episode 5", runs no
  count, and offers Find episodes, which shows the list with the reason.
  With "Always let me choose" nothing is asked ahead; Next opens the list.
- **Next** in the bar shows whenever a next episode is offered; Shift+N
  plays it over the video.
- **The play button** shows mpv's own `pause`, kept across loads; a new
  load unpauses. Not paused, it shows a spinner while mpv waits for data
  or for a seek: a seek past what a stream has received waits with only
  `seeking` set (found by the in-window test).

## Consequences

- One feed search per episode watched into its credits, for a next
  episode not on disk; none for one on disk.
- Find episodes may be open unseen during the credits; a Change or a
  Play from a page replaces it, as it replaces a one-click Play still
  picking.
- The count starts up to 90 s before the end: the episode is watched
  (85 %, ADR 0024) for any episode over ten minutes.

## What would reopen it

- Users finding 90 s too early (openings and previews differ by show).
- A tracker or file metadata that marks credits reliably.

## 2026-12-24: the next file of the same torrent comes first

The owner's hand test streamed episode 6 from a cached batch of a whole
season and got "No sure release for Episode 7": the batch had episode 7,
but its cached download fetched only the episodes played, and a file it
skips has no episode recorded, so neither the cached-stream step nor any
other step could see it.

For a stream, `Playback::next_after` now reads the torrent it streams
from before the other steps: library file, then **the same torrent's
file**, then a linked local work's file, a cached stream, and one-click
Play's pick. The stored torrent is read as the file selection reads one
for Play (`AnimeChoice::play`), for the entry the playing video is of,
with no season chain. A file is taken only when the playing video reads
as its own recorded number the same way, and the file reads as one
regular episode, the next number, in the same season, with a number the
parser did not guess among several. Anything else falls through.

It is `NextSource::Torrent`: Next adds the video, its companions and the
fonts to the same cached download, with what each is and the entry the
download records for its videos (`DownloadService::play_more_of`), then
streams it as any cached episode. Never a second download, and only for
a cached download the engine still holds; it is cached as the episode
before it was. The card counts down to it as to any file: one-click Play
is not asked.
