<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Nimbus

A native desktop app to watch anime and read manga from your own library,
with BitTorrent support and progress synced to your tracker account.

> **Status: pre-alpha.** Milestone M1 (manga from local files, and the
> tracker) is built and in its phase audit; M2 (feeds and manga
> downloads) and M3 (anime episodes in mpv) are being built.
> Features land milestone by milestone; expect breaking changes.

## What works today (M1)

- **Manga library** from folders you choose: CBZ and EPUB files, and
  folders of images.
- **Reader** in three presentations: full screen, docked beside the app,
  and a mini card while you browse. Single page, two-page spread and
  long-strip modes; right to left by default, unless the book says
  otherwise.
- **Tracker account**: log in through the browser, see your lists, and
  sync reading progress. Progress on the tracker is never lowered.
  The first supported tracker is listed in
  [docs/third-party.md](docs/third-party.md).
- **Screens**: Home, the Library, a page for each work, the airing
  Schedule, Discover, Settings, and a first-run setup.
- **Ctrl+K palette** to search your library and the tracker, and to jump
  to a screen.
- **English and Spanish.**

## In progress (M2)

- **Feeds you add** (RSS, Atom, Torznab) and **Find volumes** on a
  manga's page; picked torrents download into your library and seed for
  a while. Nimbus ships no feeds. See
  [docs/user/feeds-and-downloads.md](docs/user/feeds-and-downloads.md).
- **PDF volumes** in the library and the reader. See
  [docs/user/pdf-volumes.md](docs/user/pdf-volumes.md).

## In progress (M3)

- **Anime episodes** from your library folders, played in mpv in its
  own window, with a Now playing bar, resume, next episode and watched
  progress synced to your tracker. mpv is installed separately.
- **Find episodes** and one-click **Play** from the feeds you add:
  episodes stream into a cache you can keep, or download to `~/Anime`.
  See [docs/user/playing-and-streaming.md](docs/user/playing-and-streaming.md).

## Planned

- The player inside Nimbus's own window, in M4, if spike S2 passes.

The full roadmap is in [docs/process.md](docs/process.md#roadmap).

## Goals

- **Watch** with a complete player: quality, audio and subtitle tracks,
  speed, chapters and more.
- **Read** manga from local files: page and webtoon modes.
- **Light, fast, native**: Rust and GPUI, no webview.
- **Tracker sync**: lists, metadata and progress.

## Intended use

Nimbus is a tool: a media library, a player, a reader and a BitTorrent client.
It ships **no content and no content sources**. Users add the sources they
choose and are responsible for having the right to access the content they
use with it. The project does not provide, link to or endorse any source of
copyrighted material, and issues or pull requests that do so are removed.

## Building

Requires Rust 1.100.1 (pinned in `rust-toolchain.toml`).

```sh
cargo build
cargo test
```

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) first. Contributions are accepted
under the Developer Certificate of Origin: sign off every commit with
`git commit -s`.

## Licence

Nimbus is free software, licensed under the
[GNU General Public License v3.0 or later](LICENSE).
Third-party components and services are listed in
[docs/third-party.md](docs/third-party.md).
