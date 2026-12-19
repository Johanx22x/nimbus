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
| GPUI, gpui_platform | Apache-2.0 | UI framework | in use (app) |
| GPUI Kit | Apache-2.0 | UI components | planned (S1); evaluated for the app shell and not adopted yet: its styled components would pre-empt the M1 design, and it brings its own i18n and many dependencies |
| librqbit | Apache-2.0 | BitTorrent engine | planned (S3) |
| anitomy-ng | MPL-2.0 | Release-name parsing | planned (M2) |
| rusqlite, libsqlite3-sys (bundled SQLite) | MIT; SQLite is public domain | Storage (`storage` crate) | in use (M1) |
| rusqlite_migration | Apache-2.0 | Schema migrations (`storage` crate) | in use (M1) |
| image | MIT OR Apache-2.0 | Image decoding (JPEG, PNG, WebP, GIF) | in use (`reader`, app) |
| fast_image_resize | MIT OR Apache-2.0 | Downscaling pages | in use (`reader`) |
| zip | MIT | CBZ and EPUB archives; writing the generated test CBZ | in use (`reader`; app tests and the `reader-view` example) |
| rbook | Apache-2.0 | EPUB package parsing | in use (`reader`) |
| quick-xml | MIT | Scanning EPUB page markup for images | in use (`reader`) |
| thiserror | MIT OR Apache-2.0 | Error types | in use (`reader`, `fetch`) |
| libc | MIT OR Apache-2.0 | Opening folder pages without following links or blocking | in use (`reader`) |
| oo7 | MIT | Token storage (Secret Service, Secret portal in Flatpak), ADR 0006 | in use (`tracker`) |
| futures-lite | Apache-2.0 OR MIT | Runs oo7's async calls to completion | in use (`tracker`) |
| ureq | MIT OR Apache-2.0 | Blocking HTTPS client for the tracker API and cover images | in use (`tracker`, `fetch`) |
| rustls | Apache-2.0 OR ISC OR MIT | TLS | in use (`tracker`, `fetch`) |
| aws-lc-rs, aws-lc-sys | ISC AND (Apache-2.0 OR ISC); aws-lc-sys adds Apache-2.0, MIT, BSD-3-Clause and choices including MIT-0 | rustls crypto provider | in use (`tracker`, `fetch`) |
| rustls-platform-verifier | MIT OR Apache-2.0 | Certificate checks against the system CA store | in use (`tracker`, `fetch`) |
| sha2 | MIT OR Apache-2.0 | Image cache file names and content checks (`fetch`); content hashes of scanned chapter files, so a moved file keeps its progress (app). Already in the tree through oo7 | in use (`fetch`, app) |
| serde_json | MIT OR Apache-2.0 | GraphQL request and response bodies; the list-edit dry run shown before confirming | in use (`tracker`, app) |
| form_urlencoded | MIT OR Apache-2.0 | Login redirect parsing, authorize URL | in use (`tracker`) |
| base64 | MIT OR Apache-2.0 | Login state, token expiry (JWT payload) | in use (`tracker`) |
| getrandom | MIT OR Apache-2.0 | Login state from the OS random source | in use (`tracker`) |
| zeroize | Apache-2.0 OR MIT | Wipes tokens and received login links from memory | in use (`tracker`, app) |
| directories | MIT OR Apache-2.0 | XDG paths: the database (`storage` crate) and app settings | in use (M1) |
| toml | MIT OR Apache-2.0 | Config | in use (app settings) |
| serde | MIT OR Apache-2.0 | Serialisation | in use (`tracker`, app) |
| tracing, tracing-subscriber | MIT | Logs | in use (app) |
| zbus | MIT | Single instance and link handoff over D-Bus (`org.freedesktop.Application`); reduce-motion preference from the Settings portal | in use (app) |
| fluent-bundle, unic-langid | Apache-2.0 OR MIT | UI strings (Fluent) and language tags | in use (app) |
| async-channel | Apache-2.0 OR MIT | Hands D-Bus, socket and worker events to the UI thread | in use (app) |
| rustix | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | Peer uid check on the instance socket (`SO_PEERCRED`); opening folder pages relative to the folder (`openat`) | in use (app, `reader`) |
| jiff | Unlicense OR MIT | Local days and times on Home: today, the seven days of "This week", airing times in the system time zone (already in the tree through GPUI) | in use (app) |
| libmpv | GPL-2.0-or-later (distribution build) | Embedded player | planned (M4) |

Considered and left out: AVIF page decoding. The image crate decodes
AVIF only through libdav1d, a C library (BSD-2-Clause), and mp4parse
(MPL-2.0); the licences fit, but the build would need a system C
library. AVIF pages fail with a typed `DecodeError::UnsupportedFormat`
until a milestone takes it up.

The licences above were read from each project's published metadata on
2026-12-17; `cargo deny` re-checks the exact versions once they are added.

## Icons

| Component | Version | Licence | Use | Status |
|---|---|---|---|---|
| Lucide icons (`lucide-static` package) | 1.94.0 | ISC; icons derived from Feather also MIT | Sidebar, activity indicator, work page, entry editor and reader icons | in use (app) |

Source: the published package
<https://registry.npmjs.org/lucide-static/-/lucide-static-1.94.0.tgz>
(npm integrity
`sha512-g/BZwgqPboPZwtf7CUJgHCK//zBBzVB4xbFRSBEgY6vad5fFY+YkgIWvRtsxQHnW8QM1WlAkrL/wD48xk8QmuQ==`),
fetched on 2026-12-18. Only the files the app draws are copied, unchanged,
from the package's `icons/` folder into `crates/app/assets/icons/`:

- ISC (`2026 Lucide Icons and Contributors`): `house`, `library-big`,
  `settings`, `refresh-cw`, `pause`, `play`, `wifi-off`, `panel-right`,
  `picture-in-picture-2`, `panel-left-close`, `panel-left-open`, `star`,
  `sliders-horizontal`, `heart`, `pencil`, `eye-off`, `undo-2`.
- ISC and MIT (also `2013-present Cole Bemis`, listed in the package's
  licence as derived from Feather): `compass`, `search`, `calendar`, `rss`,
  `download`, `check`, `x`, `chevron-up`, `chevron-down`, `circle-alert`
  (listed there as `alert-circle`), `log-in`, `chevron-left`,
  `chevron-right`, `maximize`, `clock`, `minus`, `info`, `plus`, `trash-2`,
  `lock`, `smile`, `meh`, `frown`.

`REUSE.toml` records each file's licence; the texts are in
`LICENSES/ISC.txt` and `LICENSES/MIT.txt`. To add an icon, copy it from the
same package version and add it to both lists.

## Test-only libraries

Dev-dependencies: built only for the test suite, never into the app, so
the About section's licence list leaves them out
(`crates/app/src/licences.rs` reads only the "Libraries" table).

| Component | Licence | Use | Status |
|---|---|---|---|
| proptest | MIT OR Apache-2.0 | Property tests | in use (`parser`, `reader` tests) |
| tempfile | MIT OR Apache-2.0 | Temporary folders and files | in use (app, `fetch`, `reader`, `storage` tests) |
| fluent-syntax | Apache-2.0 OR MIT | Reads the Fluent files, to check that every locale has the same message ids | in use (app tests) |
| libfuzzer-sys | (MIT OR Apache-2.0) AND NCSA | Runs the fuzz targets; bundles LLVM's libFuzzer, which is NCSA | in use (`fuzz/`, its own workspace, never built into the app) |
| arbitrary | MIT OR Apache-2.0 | Pulled in by libfuzzer-sys | in use (`fuzz/`) |

Some libraries in the "Libraries" table are also dev-dependencies of
other crates: zip and rusqlite in the app's tests. The licences above
were read from the `Cargo.toml` of proptest 1.12.0, tempfile 3.27.0,
fluent-syntax 0.12.0, libfuzzer-sys 0.4.13 and arbitrary 1.5.0 on
2026-12-18. `cargo deny` checks the main workspace only, so the fuzz
crate's two are checked by hand here.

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
