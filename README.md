<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Teno

A native desktop app to watch anime and read manga from your own library,
with BitTorrent support and progress synced to your tracker account.

> **Status: pre-alpha.** Nothing works yet. The repository holds the project
> skeleton and its process; features land milestone by milestone.

## Goals

- **Watch** with a complete player: quality, audio and subtitle tracks,
  speed, chapters and more.
- **Read** manga from local files: page and webtoon modes.
- **Light, fast, native**: Rust and GPUI, no webview.
- **Tracker sync**: lists, metadata and progress.

## Intended use

Teno is a tool: a media library, a player, a reader and a BitTorrent client.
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

Teno is free software, licensed under the
[GNU General Public License v3.0 or later](LICENSE).
Third-party components and services are listed in
[docs/third-party.md](docs/third-party.md).
