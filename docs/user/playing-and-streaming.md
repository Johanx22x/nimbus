<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Playing and streaming episodes

Nimbus plays anime episodes in mpv, in a window of its own, and shows a
**Now playing** bar at the bottom of its own window to control it. It
plays episodes from your library folders, and streams episodes over
BitTorrent from feeds that you add. Nimbus ships no feeds, suggests none
and has no built-in sources (ADR 0004). You choose where releases come
from, and you are responsible for having the right to watch what you
pick.

"Example Anime" on this page is a made-up title.

## Install mpv

Nimbus does not include a video player. Install mpv 0.42.0 or newer from
your distribution. Nimbus looks for `mpv` on your `PATH` when it starts.
If it finds none it can use, it looks again when you press **Play** or
open **Settings → Player**, so an mpv installed while Nimbus is open is
found without a restart.

**Settings → Player** shows the mpv it found and its version, or why it
cannot use it:

- **Not found**: no `mpv` on your `PATH`. Install it, or choose the
  program with **Choose…**.
- **too old**: the version found is older than 0.42.0.
- **Can't be used**: the program is not mpv, other users can change it
  or its folder, or it runs with another user's rights. Nimbus refuses
  such a program, because it would start it with your files and your
  streams. It also shows when `mpv --version` did not answer within
  10 seconds, as on a very busy computer.

While mpv cannot be used, **Check again** beside it looks for it at
once.

Without a usable mpv, **Play** opens a notice, **mpv is needed to play
video**, with **Check again** and a button to the player settings. The
notice closes by itself once mpv is found.

Nimbus starts mpv the first time you play something, and reuses the same
window for the next episodes. Closing mpv's window stops playback.

mpv runs in a sandbox. It can read the episode, the video, audio and
subtitle files beside it, the system's files and your fonts. It can
reach the display, the sound server and Nimbus's stream. It cannot reach
your other files, your accounts or other programs.

Some changes open a new mpv window:
- an episode from another folder;
- an episode that arrived in the folder after mpv started;
- switching between a stream and a file on disk.

Screenshots go to a folder of Nimbus's own: the screenshot folder itself
when it is named `Nimbus` (as the default is), else a `Nimbus` folder inside
it. Nimbus makes that folder if it does not exist yet, because mpv cannot
make it from inside the sandbox.

The sandbox needs Linux 7.1 or newer, or bubblewrap (`bwrap`, already
installed with GNOME and Flatpak) on Linux 6.12 or newer. Without
either, Nimbus does not start mpv: Settings → Player shows **No sandbox** with what is needed, and
**Play** opens a notice that leads there. On Ubuntu 24.04, bubblewrap
needs the AppArmor profile `bwrap-userns-restrict` enabled first.

## Settings → Player

| Setting | Default | What it does |
|---|---|---|
| mpv | Found on `PATH` | The mpv program Nimbus starts |
| Hardware decoding | On | Lets mpv decode video on the graphics card where it knows that to be safe |
| Use my mpv configuration | Off | Lets mpv read your own `mpv.conf` and `input.conf`. mpv scripts never run, and Nimbus's own safety options still apply on top of your file |
| Screenshot folder | `~/Pictures/Nimbus` | Where mpv's screenshot key saves: in a `Nimbus` folder inside it, unless it is named `Nimbus` |
| **Choosing releases** | | How **Play** picks a release on its own (below) |
| Subtitles | Follows the app's language | Subtitle languages, most wanted first |
| Quality | 1080p | The resolution preferred |
| Minimum seeders | 5 | The fewest seeders a release picked on its own may have |
| Always let me choose | Off | **Play** always opens the release list instead of picking |
| **Tracks** | | |
| Audio | JP | Audio languages, most wanted first |
| Show subtitles | On | Subtitles show when an episode starts |
| **Watching** | | |
| Counts as watched at | 85 % | From 50 to 100 % |
| Play the next episode | On | Plays the next episode after a short countdown |
| When I play an episode that isn't downloaded | Keep it in the cache | See "The stream cache" |

The mpv program, hardware decoding, your own configuration and the
screenshot folder apply without a restart: at once when nothing plays,
otherwise from the first episode you play after the current one stops.

The audio and subtitle tracks you choose while watching are remembered
for each work.

## Play an episode on disk

Nimbus finds episodes in your library folders and in the anime folder:
Matroska (`.mkv`), WebM and MP4 files whose contents really are that
format. A folder of video files is one work, and each file one
episode, numbered from its name. Subtitle files (`.ass`, `.ssa`,
`.srt`, `.vtt`) and audio files (`.mka`) beside a video, under the same
name, are added to it as extra tracks. Other files are not played.
Nimbus only reads your files; it never moves, renames or deletes them.

On the work's page, open **Episodes** and choose **Play** on an
episode's row, or **Play episode N** or **Continue episode N** at the
top of the page.

## Find episodes

To stream or download episodes, first add a feed and mark it **Anime**
in **Settings → Feeds** (see [Feeds and downloads](feeds-and-downloads.md)).

On an anime's page, choose **Find episodes**. Nimbus searches the feeds
marked Anime with the work's main title; you can pick another of its
titles, or type an episode number to narrow the list. Results are
grouped by the episodes they cover (one episode, a range, or a batch),
with what you have of them already (**New**, on disk, **Watched**) and
chips for what the release name says, such as `1080p`, `Sub ES` or
`Dual audio`. A match Nimbus is not sure of is marked **Likely** or
**Ambiguous**.

Every row has two actions:

- **Play** streams the episode into the stream cache and plays it as it
  arrives.
- **Download** saves it to the anime folder (`~/Anime` unless you
  change it in **Settings → Network and downloads**), never through the
  cache.

Both open the torrent's file list first. For a batch you choose the
episode; only that file, with its subtitles, audio and fonts, is
fetched. Files that are not Matroska, WebM or MP4 are marked **Not
playable**.

## One-click Play

**Play** on an episode that is not on disk, for a work on your list
tracker, searches for that episode and picks a release on its own,
then starts streaming it. It picks only a release that passes every
check:

- the release is that exact episode of this work, with a strong title
  match;
- it is a regular episode (not a special, OVA or film, unless the work
  itself is one);
- its file is a format Nimbus plays;
- it has at least **Minimum seeders**;
- it has one of your subtitle languages, if you listed any.

Among those, it prefers your earliest subtitle language, then the
quality nearest yours, then the group you played last for this work,
then more seeders, then a single episode over a batch. When no release
passes, the list opens and you choose. With **Always let me choose**
on, the list always opens.

## Streaming

While a stream starts, the Now playing bar shows what it is doing:
fetching the torrent's metadata, checking pieces already on disk,
connecting to peers, then buffering. **Cancel** stops it. mpv gets the
stream only after its first bytes have arrived and been checked to be
Matroska, WebM or MP4; anything else is not played.

Every piece is checked against the torrent before mpv reads it. While
the file is still incomplete, seeking jumps to the nearest keyframe, so
it can start sooner.

Streaming is a BitTorrent download: the peers and trackers of the
torrent see your IP address, as for any download.

## The stream cache

An episode you play without downloading stays in the stream cache, a
folder for Nimbus only (`~/.cache/nimbus/stream`), outside your library. It
is not scanned and not shown in your library folders.

- **Keep**, in the Now playing bar and on the **Downloads** screen,
  moves a cached episode into the anime folder without downloading it
  again. Its position and watched state go with it.
- A cached episode plays again from the cache, even offline.
- Cached episodes seed like downloads, by the limits in **Settings →
  Network and downloads**.
- The cache holds at most 20 GiB. When it is over that, Nimbus removes
  watched episodes first, then those played longest ago, and never the
  one playing. Removing an episode stops its seeding and deletes its
  files.
- An episode you stopped halfway stays partly downloaded and is
  fetched only when you play it again.

To change the size, close Nimbus and set `cap_gib` (from 1 to 4096) under
`[stream_cache]` in `~/.config/nimbus/settings.toml`:

```toml
[stream_cache]
cap_gib = 50
```

## While playing

mpv's own window and keys work as usual. The Now playing bar shows the
work and episode, play and pause, a seek bar (with the parts of a
stream already downloaded), the audio and subtitle tracks, **Small
window**, and **Stop**.

- **Resume.** An episode you left partway starts where you left it,
  unless that was in its first 5 seconds or its last 30. For 10 seconds
  after it resumes, the bar offers **Start over**.
- **Next episode.** At the end of an episode, if the next one is in
  your library, the bar counts down 5 seconds (**Next: Episode N**),
  with **Play now** and **Cancel**. Turn this off with **Play the next
  episode**.
- **Small window** shows the video at half its size. Nimbus never changes your
  compositor's settings. To keep the player in a corner, add a window
  rule for the app id `nimbus-player` yourself, for example in niri's
  configuration:

  ```kdl
  window-rule {
      match app-id="^nimbus-player$"
      open-floating true
      default-floating-position x=32 y=32 relative-to="bottom-right"
  }
  ```

## Watched episodes and your list tracker

An episode counts as watched when you reach **Counts as watched at**
(85 % by default) or its end, and you really watched, or skipped with
the Now playing bar, about that much of it. Episodes shorter than one
minute never count. Seeking in mpv's own window does not count as
watching.

A watched episode of a work linked to your list tracker updates your
progress there, as reading does: progress is never lowered, and a
conflict asks you. An episode watched from the stream cache counts on
your list once it is in your library (**Keep**). A work that is not on
your list syncs nothing.

## What Nimbus never does

- Ship, suggest or name a feed, site or release group.
- Play a file that is not Matroska, WebM or MP4.
- Run mpv scripts, or let mpv open other files or addresses on its own.
- Show a torrent's file name or a stream address as the episode's
  title.
- Move, rename or delete your own video files.
