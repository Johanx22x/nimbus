<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Changelog

All notable changes to Nimbus are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions
follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0-beta.1] - 2026-12-24

The first public test release, for Linux on x86_64.

### Added

- Manga library from the folders you choose: CBZ, EPUB and PDF volumes,
  and folders of images; RAR, 7z and tar volumes are converted to CBZ
  when `bsdtar` is installed.
- Reader: full screen, docked beside the app, or as a mini card; single
  page, two-page spread and long strip; right to left by default.
- List tracker account: sign in through the browser (or with a code),
  lists, the catalogue, work pages, the airing schedule and Discover;
  reading and watching progress synced, and never lowered on the
  tracker; sync conflicts asked about unless one answer is clearly right.
- Home, the Library, Settings, a first-run setup, and the Ctrl+K palette
  to search and jump between screens.
- Feeds you add (RSS, Atom, Torznab), with API keys kept in your
  keyring. Nimbus ships no feeds.
- Find volumes and Find episodes: releases grouped by what they cover,
  with what you already have; batches and season packs.
- BitTorrent downloads into a managed library folder, seeding until a
  ratio or a time, with private defaults: no DHT, no listening port, no
  UPnP, no local peers.
- Anime episodes from your folders and from feeds, played in mpv: Play
  picks a release on its own, streams it while it downloads into a
  capped cache, and Keep moves it into your library.
- Video inside Nimbus's window on Wayland, with controls over the
  video, a floating mini player while you browse, and mpv's own window
  as the fallback.
- Now playing bar, resume, audio and subtitle tracks remembered per
  work, the next episode card, and watched progress synced to the
  tracker, also for streamed episodes.
- mpv runs in a sandbox (Landlock, or bubblewrap with Landlock).
- English and Spanish.
