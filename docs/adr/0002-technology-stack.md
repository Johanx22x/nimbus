<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0002: Build on GPUI, mpv, librqbit and SQLite

- **Status:** Accepted. The "Tracker" and "Secrets" rows are superseded by
  ADR-0006.
- **Date:** 2026-12-17
- **Type:** One-way door for the UI framework; two-way doors elsewhere,
  because each piece sits behind its own crate

## Context

The app must play video and show manga pages. It must be light, fast and
native, with no webview. It must work offline, and sync progress with a
tracker account. Linux on Wayland with an NVIDIA GPU is the first target.

Not decided here: the source extension model (from M2 on) and the embedded
player (spike S2).

## Criteria

1. Native rendering, no webview: measured in spike S1.
2. The video player can expose every control in the player contract.
3. The licence is compatible with GPL-3.0-or-later (ADR 0005).
4. Every piece can be replaced behind a crate boundary.

## Alternatives

- **UI:** GPUI, other native Rust toolkits, or a webview shell. A webview
  fails criterion 1. GPUI is GPU-rendered and Vulkan-based on Linux, and
  has a component kit. Its API is pre-1.0 and changes often.
- **Video:** mpv as an external process first, libmpv embedded later;
  GStreamer; or libmpv software rendering into images. GStreamer renders
  styled subtitles poorly. Software rendering costs 8–33 MB of copies per
  frame and loses hardware decoding.
- **Torrent:** librqbit (pure Rust, streaming with seek), or libtorrent
  through FFI, whose build is painful.
- **Storage:** SQLite through rusqlite; async ORMs; or embedded key-value
  stores. Async ORMs pull tokio into the UI side. Key-value stores have no
  joins and no full-text search.
- **Doing nothing:** no project.

## Decision

| Layer | Pick |
|---|---|
| UI | GPUI 0.3.0 + GPUI Kit 1.0, pinned to exact versions |
| Video | mpv over JSON IPC (M3); Wayland subsurface + libmpv render API (M4, if S2 passes) |
| Torrent | librqbit 9.x on its own tokio runtime, streaming through a local Range server |
| Parsing | anitomy-ng behind a trait |
| Tracker | `tracker` trait; first adapter uses cynic, with the schema committed |
| Storage | rusqlite (bundled), WAL, rusqlite_migration, FTS5, a single writer thread |
| Images | GPUI `img()` with our own LRU cache; image 0.25 |
| Books | zip (CBZ), rbook (EPUB) |
| Secrets | keyring-core with the Secret Service store; a 0600 file as fallback |
| Config and logs | directories (XDG), TOML, tracing |

## Consequences

- GPUI upgrades are deliberate, and touch only the `app` crate.
- Until M4, video plays in mpv's own window. The player contract holds there
  too.
- tokio is confined to `torrent`.

## What would reopen it

- Spike S1 fails on Wayland with NVIDIA.
- Spike S2 fails, which reopens the embedded player only.
- GPUI stops being maintained.
