<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# The download pipeline

How a manga volume gets from a user's feed into the library (M2). Each
step lists its main types and where they live. The decisions behind it
are ADR 0017 (feed parsing), 0018 (feeds), 0019 (seeding), 0020
(placement) and 0021 (release names and matching). The controls on each
untrusted input are in the security baseline (docs/process.md).

```text
feed → match → pick → inspect → select → engine → placement → library, scan, link
```

Every step blocks on the network, the disk, D-Bus or the database. The
UI calls each one off its own thread.

## 1. Feed

The user's feeds are read from `feeds.toml`, with their keys from the
keyring, and searched over HTTP.

| Type | Where | Role |
|---|---|---|
| `FeedsStore`, `feeds::config::Feed` | `crates/app/src/feeds/config.rs` | The feeds file: load, save, checks |
| `FeedKeys` | `crates/app/src/feeds/keys.rs` | One keyring item per feed, through `tracker::secret` |
| `FeedsService` | `crates/app/src/feeds/service.rs` | File, keys and fetcher behind one handle; `searchable()` gives the enabled feeds, opened |
| `UrlTemplate`, `ApiKey`, `ExpandedUrl` | `crates/sources/src/template.rs` | Templates and their expansion; the key in wiped buffers |
| `Feed` (trait), `HttpFeed`, `FeedConfig`, `Query`, `search_all` | `crates/sources/src/search/mod.rs` | One feed's search; several at once, with a shared `Limiter` |
| `Network` and the request client | `crates/sources/src/net.rs` | The request rules: public or local, redirects, timeouts, caps |
| `feed::parse`, `FeedItem`, `Caps` | `crates/sources/src/feed/` | RSS, Atom and Torznab into neutral items (ADR 0017) |
| `link::choose`, `ReleaseLink`, `TorrentUrl`, `DropReason` | `crates/sources/src/link.rs` | Which link of an item may be followed |
| `Release` | `crates/sources/src/search/mod.rs` | An item that passed the link rules, with its link |
| `FakeFeed` (feature `test-support`) | `crates/sources/src/fake.rs` | In-memory `Feed` for tests and screens |

## 2. Match

Each release's title is parsed and scored against the work's titles.

| Type | Where | Role |
|---|---|---|
| `release::parse`, `ReleaseName`, `Tag` | `crates/parser/src/release.rs` | Title, volume and chapter ranges, kind, tags, group |
| `MatchTitles` | `crates/app/src/services/match_titles.rs` | A work's titles and synonyms, cleaned and bounded |
| `matching::Work`, `Match`, `Strength`, `Coverage` | `crates/parser/src/matching.rs` | Scoring; strong, weak or dropped |
| `group_by_coverage`, `Group`, `Holdings`, `Comparison` | `crates/parser/src/matching.rs` | Groups by what they cover; new, partly new or owned |
| `find::run`, `Update`, `Results`, `Found` | `crates/app/src/feeds/find.rs` | "Find volumes" without the screen: search, score, group |
| `FindVolumes` view | `crates/app/src/ui/find_volumes.rs` | The panel on a work's page |

## 3. Pick

The user picks a release. The pick keeps the id of the feed that
returned it, so that a `.torrent` link is fetched only through that
feed.

| Type | Where | Role |
|---|---|---|
| `Pick`, `fetch_source` | `crates/app/src/services/downloads.rs` | Magnet as it is, or the `.torrent` fetched through its feed |
| `Feed::torrent`, `TorrentFile` | `crates/sources/src/search/mod.rs` | The `.torrent` fetch: 4 MiB, typed, bencoded; a redirect to `magnet:` gives a magnet |

## 4. Inspect

The torrent's metadata is read without downloading anything: a magnet
link's metadata comes from peers (`list_only`, 60 s, cancellable).
Everything is validated before the engine uses it.

| Type | Where | Role |
|---|---|---|
| `Source` | `crates/torrent/src/engine.rs` | A `Magnet` or a validated `Metainfo` |
| `Metainfo`, `Limits` | `crates/torrent/src/metainfo.rs` | The .torrent and metadata check, on our own bencode decoder (`bencode.rs`) |
| `names::check_component` | `crates/torrent/src/names.rs` | File name rules inside a torrent |
| `Magnet`, `check_tracker` | `crates/domain/src/magnet.rs` | The one magnet parser |
| `InfoHash`, `InfoHashes` | `crates/domain/src/download.rs` | v1 and v2 hashes |
| `Engine::inspect`, `InspectOptions`, `Cancel` | `crates/torrent/src/engine.rs` | The metadata wait |
| `DownloadService::inspect` | `crates/app/src/services/downloads.rs` | The same, starting the engine for it |

## 5. Select

The user chooses files. Readable files the library lacks start selected;
RAR, 7z and tar archives count as readable when the system has `bsdtar`
(ADR 0028).

| Type | Where | Role |
|---|---|---|
| `Choice`, `Entry`, `Kind` | `crates/app/src/services/selection.rs` | The file list as the library would hold it |
| `FileSelection` view | `crates/app/src/ui/file_selection.rs` | The dialog, the free space, the first-download notice |
| `StartRequest` | `crates/app/src/services/downloads.rs` | Source, metadata, selection, work, feed id |

## 6. Engine

`DownloadService::start` records the download, then hands it to the
engine. The service writes the engine's events into the database,
starts the engine only while a download needs it, and reconciles both
on every start.

| Type | Where | Role |
|---|---|---|
| `Engine` (trait), `AddRequest`, `Stats`, `TorrentState`, `Failure`, `EngineError` | `crates/torrent/src/engine.rs` | The engine seam |
| `NetworkSettings`, `Listen`, `RateLimits` | `crates/torrent/src/engine.rs` | Network settings, from `NetworkPrefs` (`crates/app/src/settings.rs`) |
| `Session` | `crates/torrent/src/session.rs` | The real engine, on librqbit 9.1.0 and its own tokio runtime |
| `FakeEngine` (feature `test-support`) | `crates/torrent/src/fake.rs` | In-memory engine with a scripted swarm |
| `RootKind`, `Roots`, `Engine::move_to` | `crates/torrent/src/engine.rs` | The engine's roots: manga, anime and the stream cache (ADR 0026); moving a torrent between them |
| engine roots, `.state/`, move journal | `crates/torrent/src/root.rs` | One folder per info hash; our own saved state per root; journalled, verified moves and their recovery; the cache root's sweep |
| LAN blocklist | `crates/torrent/src/lan.rs` | Keeps peers off the local network unless allowed |
| `trackers`, the tracker hooks | `crates/torrent/src/trackers.rs`, `vendor/librqbit-tracker-comms/` | HTTP announces through our own client, and the LAN rule for tracker addresses (ADR 0029) |
| `SeedLimits`, `seeding_done` | `crates/torrent/src/seeding.rs` | When seeding stops (ADR 0019) |
| `DownloadService`, `needs_engine`, `next_state`, `FailureReason` | `crates/app/src/services/downloads.rs` | Engine events into the database; restart and reconcile |
| `Store::download_*` | `crates/storage/src/download.rs` | The `downloads`, `download_files` and `download_folders` tables (schema V8, anime fields in V9, `schema.rs`) |
| `Download`, `DownloadFile`, `DownloadState`, `FileStatus` | `crates/domain/src/download.rs` (`DownloadId` in `ids.rs`) | The stored rows and their states |
| `DownloadPurpose`, `FileRole`, `AnimeFile`, `CacheEntry` | `crates/domain/src/download.rs` | Download or cached stream (ADR 0026); what an anime torrent's files are |
| `Store::cache_*`, `Store::download_promote` | `crates/storage/src/cache.rs`, `download.rs` | The stream cache's size and eviction order; Keep |
| `DownloadService::enforce_cache`, `clear_cache`, `promote`, `set_playing` | `crates/app/src/services/downloads/cache.rs` | Eviction to the cap, Clear cache, Keep; `[stream_cache]` in `settings.rs` |

## 7. Placement, library, scan, link

When every selected file is in, the download moves to `placing` and
`Hooks::files_complete` runs placement. The engine keeps seeding from
its own copy.

| Type | Where | Role |
|---|---|---|
| `Placement`, `PlacementSetup`, `Placed`, `PlaceError`, `Link` | `crates/app/src/services/placement.rs` | Check, copy (`FICLONE` or bytes), `RENAME_NOREPLACE`; intent then placed records; reconcile; scan; link |
| `Disk`, `SystemDisk` | `crates/app/src/services/placement.rs` | Free space and block clones, faked in tests |
| `Repacker`, `Tool`, `Limits`, `sniff`, `Repackers` | `crates/app/src/services/repack.rs`, `repack/tool.rs`, `repack/tar.rs` | RAR, 7z and tar archives repacked as a CBZ through `bsdtar` in a separate process (ADR 0028); `Repackers` gives placement the system's, or a test's |
| `names::clean` and the work and book names | `crates/app/src/services/placement/names.rs` | Our names for library folders and files |
| `LibraryCopy` (trait) | `crates/app/src/services/downloads.rs` | Deleting the library copy on removal, implemented by `Placement` |
| `BookLimits`, `ImageLimits` | `crates/reader/` | The check before placing |
| `worker::scan_folder` | `crates/app/src/services/worker.rs` | Scans and merges the downloads folder after placing |
| `Store::set_link`, `TrackerLink` | `crates/storage/`, `crates/domain/src/tracker.rs` | Links the work to the tracker entry it was downloaded for |
| `Store::download_set_work`, `EpisodeProgress::merge` | `crates/storage/src/playback.rs`, `crates/domain/src/playback.rs` | Links the download to its work and, in the same transaction, moves the playback of its placed episodes to their chapters (ADR 0024) |

After that, the reader and the progress sync treat the files as any
other library file.
