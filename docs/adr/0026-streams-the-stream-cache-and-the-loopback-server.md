<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0026: Streams, the stream cache and the loopback stream server

- **Status:** Accepted. Q2 by the owner (design approved on
  2026-12-22); Q12 and Q14 decided by the maintainer's delegation,
  2026-12-22. The server is built (`crates/torrent/src/stream/`), the
  cache's records (schema V9, `crates/storage/src/cache.rs`), and the
  engine's cache root, Keep and eviction (see the implementation
  notes); the screens that use them are not built yet
- **Date:** 2026-12-22
- **Type:** Two-way door: the cache is a setting and a folder of the
  engine; a cached episode can always be promoted to the library or
  removed

## Context

An episode not on disk can be played while its torrent downloads:
librqbit 9.1.0 gives a seekable stream per file and prioritises a 32 MiB
window ahead of each stream's read position. mpv reads the stream over
HTTP from a server of ours (spike S3). M2 downloads always go to the
managed library folder (ADR 0020) and seed (ADR 0019). The owner wants
two flows: playing an episode should not fill the library unless asked,
and downloading to watch later should go straight to the library.

## Criteria

1. "Play" and "Download" each do one obvious thing; the user's setting
   decides what playing keeps.
2. Nothing is fetched in the background that the user did not ask for.
3. Cached episodes are bounded in size and removed in a sensible order,
   never the one playing.
4. Keeping a cached episode never downloads it again, and keeps its
   position and watched state.
5. Other programs and web pages on the machine cannot read a stream.

## Alternatives

- **A stream is a download that starts early, always placed in the
  library** (the plan's first recommendation): one lifecycle, but every
  episode played fills `~/Anime`.
- **Temporary only:** deleted after watching unless kept.
- **Ask at the end of every stream:** a decision per episode.
- **Two actions with a cache, the setting choosing what Play keeps**
  (chosen by the owner).
- **Doing nothing:** download first, then play.

## Decision

- **Two actions.** **Play** on an episode not on disk streams it into
  the **cache**, by default. **Download** sends it to `~/Anime`
  (ADR 0020) and never goes through the cache.
- **Setting "When I play an episode that isn't downloaded":** keep it in
  the cache (default), always save it to the library, or ask at the
  end.
- **The cache** lives in a folder of the engine's own, never in a library folder (implementation notes). Its size cap is a
  setting, 20 GB by default. Over the cap, watched episodes go first,
  then the oldest; the one playing is never evicted. Settings
  show its size and a "Clear cache" action.
- **Keep** (in the Now playing bar and on the Downloads screen) promotes
  a cached episode to the library by placement, without fetching it
  again. **Download** on a cached episode promotes it the same way.
  Position and watched state move with it (ADR 0024).
- A cached episode plays again from the cache, offline included.
- **Play on a batch** fetches only the chosen video and its subtitles,
  audio and fonts, never the rest of the torrent.
- **Cached torrents seed** under ADR 0019, as downloads do; eviction ends
  seeding and deletes the engine copy.
- **An unfinished stream** stays partial in the cache and is fetched
  only when it is played again: no background download, after a restart
  included.
- **Schema:** `downloads.purpose` takes `download` or `cache` (the plan's
  `stream` value is replaced by `cache`), with the cache's bookkeeping
  (last played, watched) recorded per cached file.
  Implementation note (V9): eviction goes by download, since it ends
  seeding and deletes the engine copy. A cached download counts as
  watched when every video it selected was, and as played when its
  last-played file was (else when it was added). Its size is what it
  received, at most its selected bytes. The schema keeps a cached
  download's files from being placed, and a download from becoming
  cached.
- **Before mpv sees a stream**, the first piece must verify and pass the
  container check (Matroska/WebM or MP4 magic). Other containers are
  "not playable", for streaming and placement alike (Q14).
- **Seeding (Q12):** cached and downloaded anime torrents follow the same
  policy as manga (ADR 0019: ratio 1.0 or 72 h, app open only), with the
  per-torrent override.
- **The loopback server** (`torrent::stream::Server`, ported from S3):
  127.0.0.1 only, on a port the kernel picks. Each route is
  `/<token>/<name>`, the token 128 bits from the OS random source and the
  name ours, matched byte for byte in constant time (404). `Host` must be
  `127.0.0.1:<port>` (403). Strict HTTP/1.1, GET and HEAD only, one
  request per connection, one byte range (206 or 416). `Content-Type`
  from our name's extension with `nosniff`, no CORS headers. Heads at
  most 16 KiB within 2 s, at most 64 pending; at most 4 streaming
  responses, a slot taken only after the token and `Host` match; every
  write under a 30 s timeout and raced against shutdown and route
  removal, which cut responses off. The URL never appears in `Debug`,
  logs or mpv's title. Fuzzed (`stream_request`).

## Consequences

- A user who only plays episodes never sees `~/Anime` fill up; one who
  downloads sees no cache.
- The cache is engine state: it is not scanned and not part of the
  library until promoted.
- Schema V9 differs from the plan's draft: `purpose` is
  `download | cache`, plus cache bookkeeping.
- One seeding setting for both media; anime torrents, 10–50× larger
  than a volume, take longer to reach the ratio.

## What would reopen it

- librqbit gaining a tunable look-ahead window, or seeks on a real swarm
  missing their budget.
- Background downloads in a later milestone, which would change "only
  when played again".
- Users asking for a separate anime seeding default, or for containers
  beyond Matroska/WebM and MP4.

## Implementation notes

- 2026-12-22, engine roots (M3 PR 10): the cache is not in the anime
  folder but a root of its own, `$XDG_CACHE_HOME/<product>/stream`
  (`settings::stream_cache_root`), 0700 like every engine root, and the
  engine refuses to start with it inside a library folder or holding one
  (`torrent::Roots`): a library folder is scanned and is the user's,
  the cache is engine state ("Consequences"). Each root keeps its own
  torrents' state. Keep moves a torrent into the anime root
  (`Engine::move_to`): renamed on one file system, otherwise copied,
  each file read back and compared by SHA-256, then the original
  deleted; on a home where `~/.cache` and `~/Anime` share a file system
  it is a rename. The move is journalled in the root it leaves and the
  next start finishes or undoes it. librqbit then checks the pieces in
  the new folder and seeds from there.
- The cap is `[stream_cache] cap_gib`, 20 GiB by default, held to
  1–4096; the setting "When I play an episode that isn't downloaded" is
  `[stream_cache] play` (`cache`, `library`, `ask`). Eviction runs after
  a cached download completes and on every start
  (`DownloadService::enforce_cache`, `crates/app/src/services/downloads/cache.rs`);
  "Clear cache" is `DownloadService::clear_cache`. What is playing is
  marked with `DownloadService::set_playing` and never evicted. A
  cached download done seeding keeps its files, to be played again.
- The engine deletes nothing in a library root on its own. On start
  the cache root alone is swept of what no saved torrent names, and the
  download service deletes a cached torrent no download names; a
  torrent in a library root that no download names stays a stray,
  paused and shown (ADR 0020). Eviction deletes a torrent only while the
  engine has it in the cache root.
- 2026-12-22, `Engine::stream` (M3 PR 9, `crates/torrent/src/streaming.rs`):
  a `StreamHandle` owns one route, named `stream.<ext>` from a fixed
  list (never the torrent's name). Every piece is read back from disk
  and its SHA-1 compared before any byte of it is served, once per
  handle; a piece that fails cuts the response short. Each response
  holds a librqbit file stream at its read position, so librqbit's
  32 MiB window follows the player and goes with the response; until
  the file's first and last 4 MiB are in, two more file streams hold
  windows there (one stream at a time gets that prefetch). librqbit's
  blocking permits are raised to 15, so 4 responses, the prefetch and a
  container check leave its 8 default ones to disk writes (S3 finding
  5). Dropping the handle, `Engine::remove` and shutdown remove the
  route; a move or an engine restart wakes waiting reads so they find
  the torrent again. A torrent done seeding streams from its files.
  `StreamHandle::check_container` is the check before the player sees a
  video URL; the playback service must call it (it is not enforced by
  the route, since companions do not pass it). `Engine::stream` does
  not resume a paused torrent.
- 2026-12-22, download service (M3 PR 20): a start says its purpose
  (`StartRequest::purpose`). Play on an episode not on disk starts a
  cached download into the cache root; Download goes to the anime root,
  never through the cache; the cache refuses manga. A start into a root
  the engine runs without (a cache folder it refused, a library disk
  away) is refused and nothing is kept. The anime file selection's
  roles, companions, seasons and episodes are recorded with the files
  (`StartRequest::anime`), for placement to name them. On start, before
  the engine runs, an unfinished cached episode is paused: it is fetched
  again only by `DownloadService::play_cached`, and paused again by
  `stop_playing`, which also lets the cap hold once nothing plays it.
- 2026-12-22, Keep off the locks (M3 PR 20 follow-up): `Engine::move_to`
  no longer holds the engine's lock for the copy. The torrent leaves
  librqbit and is `TorrentState::Moving` (in the root it leaves, with
  the bytes it had) while the copy runs on a blocking thread; calls on
  it fail with `EngineError::Moving`, everything else answers, and its
  stream reads wait for the move and read the new folder after.
  `DownloadService::promote` runs the move outside the service's lock:
  the row says `moving`, removal is refused, eviction skips it, and the
  engine is neither stopped as idle nor restarted under it. The move
  journal names the canonical folder it goes to, beside the kind, and a
  start settles it only against a root of that kind on that folder;
  both renames refuse to replace (`RENAME_NOREPLACE`). Files added to a
  torrent done seeding (`Engine::select`) reopen it, so Play on another
  episode of a cached batch done seeding fetches it (`play_more`).
- 2026-12-22, cached episodes by entry (schema V10): a download has one
  target entry, but a batch may hold several seasons, and Play from
  another season's page joins the download picked for the first. Matched
  by episode number alone, a work page showed and played season 1's
  episode 4 on season 2's row 4, and never showed a stream started from
  its own page on a download picked for another season. The page cannot
  map file seasons to entries itself (it does not read the season
  chain), and a download-level list of entries cannot say which video is
  whose, so each video records the entry the file selection matched it
  to on the chain (`download_files.remote_id`,
  `StartRequest::entries`, `Store::download_set_entries`), the latest
  start that names it replacing the earlier; a join records its own.
  Only a reading on a chain known from its start names an entry (with
  no chain every video reads as the page's own, whatever its season),
  and only for a video whose stored episodes are the ones that start
  read, since a file's episodes are kept from its first start. A
  page shows a cached video when that entry is its own, or, for a video
  with none (recorded before V10, or from a reading across entries), when
  the download was picked for it, as before. This is the matcher's
  (entry, episode) key, the one the library's holdings use after mapping
  a file's season to its entry (`services::anime::holdings`).
