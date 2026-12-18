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
| rusqlite, SQLite | MIT; SQLite is public domain | Storage | planned (M1) |
| rusqlite_migration | Apache-2.0 | Schema migrations | planned (M1) |
| image, fast_image_resize | MIT OR Apache-2.0 | Image decoding and thumbnails | planned (M1) |
| zip | MIT | CBZ archives | planned (M1) |
| rbook | Apache-2.0 | EPUB | planned (M1) |
| oo7 | MIT | Token storage (Secret Service, Secret portal in Flatpak), ADR 0006 | in use (`tracker`) |
| futures-lite | Apache-2.0 OR MIT | Runs oo7's async calls to completion | in use (`tracker`) |
| ureq | MIT OR Apache-2.0 | Blocking HTTPS client for the tracker API | in use (`tracker`) |
| rustls | Apache-2.0 OR ISC OR MIT | TLS | in use (`tracker`) |
| aws-lc-rs, aws-lc-sys | ISC AND (Apache-2.0 OR ISC); aws-lc-sys adds Apache-2.0, MIT, BSD-3-Clause and choices including MIT-0 | rustls crypto provider | in use (`tracker`) |
| rustls-platform-verifier | MIT OR Apache-2.0 | Certificate checks against the system CA store | in use (`tracker`) |
| serde_json | MIT OR Apache-2.0 | GraphQL request and response bodies | in use (`tracker`) |
| form_urlencoded | MIT OR Apache-2.0 | Login redirect parsing, authorize URL | in use (`tracker`) |
| base64 | MIT OR Apache-2.0 | Login state, token expiry (JWT payload) | in use (`tracker`) |
| getrandom | MIT OR Apache-2.0 | Login state from the OS random source | in use (`tracker`) |
| zeroize | Apache-2.0 OR MIT | Wipes tokens from memory | in use (`tracker`) |
| directories, toml | MIT OR Apache-2.0 | Paths, config | planned (M1) |
| serde | MIT OR Apache-2.0 | Serialisation | in use (`tracker`) |
| tracing | MIT | Logs | planned (M1) |
| libmpv | GPL-2.0-or-later (distribution build) | Embedded player | planned (M4) |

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
| AniList | AniList API terms of use: free for non-commercial use; no hoarding or mass collection; no use within competing list or tracker services; a product name containing "AniList" must say it is unofficial | First tracker adapter: user login, lists, metadata, progress | in use (`tracker`, M1) |

Teno is not affiliated with or endorsed by any service listed here.
