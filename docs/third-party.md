<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Third-party register

Everything in Teno is the work of its contributors, except what this page
lists. Rust dependencies are also checked by `cargo deny` (`deny.toml`);
release builds bundle the licence notices that their licences require.

Status: **in use** means it is in the code today; **planned** means an
accepted ADR has chosen it for a later milestone; **under review** means a
spike has proposed a change that the maintainer has not decided yet.

## Libraries

| Component | Licence | Use | Status |
|---|---|---|---|
| GPUI, gpui_platform | Apache-2.0 | UI framework | planned (S1) |
| GPUI Kit | Apache-2.0 | UI components | planned (S1) |
| librqbit | Apache-2.0 | BitTorrent engine | planned (S3) |
| anitomy-ng | MPL-2.0 | Release-name parsing | planned (M2) |
| rusqlite, libsqlite3-sys (bundled SQLite) | MIT; SQLite is public domain | Storage (`storage` crate) | in use (M1) |
| rusqlite_migration | Apache-2.0 | Schema migrations (`storage` crate) | in use (M1) |
| cynic | MPL-2.0 | GraphQL client | planned; under review: S4 proposes hand-written queries instead (docs/spikes/s4.md, decision G) |
| image, fast_image_resize | MIT OR Apache-2.0 | Image decoding (JPEG, PNG, WebP, GIF) and downscaling | in use (`reader`) |
| zip | MIT | CBZ and EPUB archives | in use (`reader`) |
| rbook | Apache-2.0 | EPUB package parsing | in use (`reader`) |
| quick-xml | MIT | Scanning EPUB page markup for images | in use (`reader`) |
| thiserror | MIT OR Apache-2.0 | Error types | in use (`reader`) |
| libc | MIT OR Apache-2.0 | Opening folder pages without following links or blocking | in use (`reader`) |
| keyring-core | MIT OR Apache-2.0 | Token storage | planned; under review: S4 proposes oo7 (decision D) |
| oo7 | MIT | Token storage (Secret Service, Secret portal in Flatpak) | under review (S4, decision D) |
| directories | MIT OR Apache-2.0 | XDG data path of the database (`storage` crate) | in use (M1) |
| toml, serde | MIT OR Apache-2.0 | Config | planned (M1) |
| tracing | MIT | Logs | planned (M1) |
| libmpv | GPL-2.0-or-later (distribution build) | Embedded player | planned (M4) |

Considered and left out: AVIF page decoding. The image crate decodes
AVIF only through libdav1d, a C library (BSD-2-Clause), and mp4parse
(MPL-2.0); the licences fit, but the build would need a system C
library. AVIF pages fail with a typed `DecodeError::UnsupportedFormat`
until a milestone takes it up.

The licences above were read from each project's published metadata on
2026-12-17; `cargo deny` re-checks the exact versions once they are added.

## External programs

| Program | Licence | Use | Status |
|---|---|---|---|
| mpv | GPL-2.0-or-later | Video playback, started as a separate process over its JSON IPC socket | planned (M3) |
| ffmpeg | LGPL-2.1-or-later or GPL, by build | Generates test media during tests only | planned (M3) |

## Web services

| Service | Terms | Use | Status |
|---|---|---|---|
| AniList | AniList API terms of use: free for non-commercial use; no hoarding or mass collection; no use within competing list or tracker services; a product name containing "AniList" must say it is unofficial | First tracker adapter: user login, lists, metadata, progress | planned (S4) |

Teno is not affiliated with or endorsed by any service listed here.
