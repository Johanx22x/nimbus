<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Third-party register

Everything in Nimbus is the work of its contributors, except what this page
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
| librqbit (and its own crates: librqbit-core, -dht, -bencode, -buffers, -clone-to-owned, -lsd, -peer-protocol, -sha1-wrapper, -tracker-comms and -upnp at 9.1.0; -utp and -dualstack-sockets at 0.7.0) | Apache-2.0 | BitTorrent engine (`torrent::Session`), version 9.1.0 pinned, with only the `rust-tls` feature: SHA-1 and HTTPS trackers on rustls and aws-lc-rs, no openssl. librqbit and librqbit-tracker-comms are **vendored and patched** (see "Vendored and patched" below). Brings about 80 other crates into the lock file, among them reqwest (with hyper and tokio-socks), governor, dashmap, chrono, bitvec, network-interface and axum (through axum-extra), most MIT or MIT OR Apache-2.0. Others: matchit (MIT AND BSD-3-Clause, through axum); assert_cfg, const_panic and typewit (Zlib, through librqbit-sha1-wrapper); lru-slab (MIT OR Apache-2.0 OR Zlib); hyper-rustls (Apache-2.0 OR ISC OR MIT). The HTTP API is off | in use (`torrent`) |
| tokio | MIT | The engine's own runtime, which librqbit needs (already in the tree through zbus) | in use (`torrent`) |
| rusqlite, libsqlite3-sys (bundled SQLite) | MIT; SQLite is public domain | Storage (`storage` crate) | in use (M1) |
| rusqlite_migration | Apache-2.0 | Schema migrations (`storage` crate) | in use (M1) |
| image | MIT OR Apache-2.0 | Image decoding (JPEG, PNG, WebP, GIF) | in use (`reader`, app) |
| fast_image_resize | MIT OR Apache-2.0 | Downscaling pages | in use (`reader`) |
| hayro (and its own crates: hayro-syntax, hayro-interpret at 0.10.0; hayro-ccitt, hayro-font, hayro-jpeg2000 at 0.6.0; hayro-jbig2 0.5.0; hayro-postscript 0.2.0; hayro-cmap 0.1.2) | MIT OR Apache-2.0 | PDF volumes (ADR 0027): hayro-syntax is **vendored and patched** (see "Vendored and patched" below); hayro-syntax, through hayro's re-export, reads the file and takes scanned page images out as stored; hayro renders every other page. Default features off, so the standard 14 fonts and the predefined CMaps it can embed (BSD-3-Clause, with notices of their own) are not built in. Brings vello_cpu, vello_common, peniko, color, glifo, guillotiere, fearless_simd and fearless_simd_macros, skrifa 0.49 and read-fonts 0.46 (all MIT OR Apache-2.0), pic-scale (BSD-3-Clause OR Apache-2.0) and ab_glyph_rasterizer (Apache-2.0) | in use (`reader`) |
| flate2 | MIT OR Apache-2.0 | Counting what a PDF's Flate streams inflate to before the PDF library reads them, on the zlib-rs backend zip uses (already in the tree through zip) | in use (`reader`) |
| memchr | Unlicense OR MIT | Finding the streams and the encryption key in a PDF's bytes (already in the tree through hayro-syntax and others) | in use (`reader`) |
| zip | MIT | CBZ and EPUB archives; writing the CBZ that RAR, 7z and tar archives are repacked into (ADR 0028); writing the generated test CBZ | in use (`reader`, app; `torrent` tests, and the `reader-view` example) |
| rbook | Apache-2.0 | EPUB package parsing | in use (`reader`) |
| quick-xml | MIT | Scanning EPUB page markup for images; reading RSS, Atom and Torznab feeds (ADR 0017) | in use (`reader`, `sources`) |
| thiserror | MIT OR Apache-2.0 | Error types | in use (`reader`, `fetch`, `sources`, `player`) |
| libc | MIT OR Apache-2.0 | Opening folder pages without following links or blocking | in use (`reader`) |
| oo7 | MIT | Token storage (Secret Service, Secret portal in Flatpak), ADR 0006; feed API keys, ADR 0018, which the app keeps through `tracker::secret` | in use (`tracker`) |
| futures-lite | Apache-2.0 OR MIT | Runs oo7's async calls to completion | in use (`tracker`) |
| keyring-core, windows-native-keyring-store | MIT OR Apache-2.0 | Token and feed-key storage on Windows: the Credential Manager behind `tracker::secret`'s item store (`crates/tracker/src/secret/credentials.rs`). Their dependencies byteorder, log and regex were already in the tree | in use (`tracker`, Windows only) |
| ureq | MIT OR Apache-2.0 | Blocking HTTPS client for the tracker API, cover images and feeds | in use (`tracker`, `fetch`, `sources`) |
| url | MIT OR Apache-2.0 | Validating feed URL templates and feed links, in the fetcher and in the app's feed editor (already in the tree through ureq) | in use (`sources`, app) |
| icu_normalizer | Unicode-3.0 | NFKC normalisation, so torrent paths that a file system would merge (case, NFC and NFD, compatibility forms) are refused as collisions; release titles compared with a work's titles (ADR 0021). Already in the tree through url's IDNA support; also NFC for the names placement gives library files (ADR 0020) | in use (`torrent`, `parser`, `app`) |
| icu_properties | Unicode-3.0 | Unicode general categories, so marks stay in their word when release titles are compared (ADR 0021). Already in the tree through icu_normalizer | in use (`parser`) |
| rustls | Apache-2.0 OR ISC OR MIT | TLS | in use (`tracker`, `fetch`, `sources`) |
| aws-lc-rs, aws-lc-sys | ISC AND (Apache-2.0 OR ISC); aws-lc-sys adds Apache-2.0, MIT, BSD-3-Clause and choices including MIT-0 | rustls crypto provider | in use (`tracker`, `fetch`, `sources`) |
| rustls-platform-verifier | MIT OR Apache-2.0 | Certificate checks against the system CA store | in use (`tracker`, `fetch`, `sources`) |
| sha2 | MIT OR Apache-2.0 | Image cache file names and content checks (`fetch`); content hashes of scanned chapter files, so a moved file keeps its progress (app); v2 info hashes (`torrent`). Already in the tree through oo7 | in use (`fetch`, app, `torrent`) |
| sha1 | MIT OR Apache-2.0 | v1 info hashes of .torrent files and fetched metadata. sha2's RustCrypto sibling, on the same `digest` crate, so it adds one package | in use (`torrent`) |
| serde_json | MIT OR Apache-2.0 | GraphQL request and response bodies; the list-edit dry run shown before confirming; mpv's JSON IPC lines | in use (`tracker`, app, `player`) |
| form_urlencoded | MIT OR Apache-2.0 | Login redirect parsing, authorize URL | in use (`tracker`) |
| base64 | MIT OR Apache-2.0 | Login state, token expiry (JWT payload) | in use (`tracker`) |
| getrandom | MIT OR Apache-2.0 | Login state, feed ids, stream route tokens and the player's run folder names from the OS random source | in use (`tracker`, `torrent`, app, `player`) |
| zeroize | Apache-2.0 OR MIT | Wipes tokens, received login links and feed API keys from memory | in use (`tracker`, app, `sources`) |
| directories | MIT OR Apache-2.0 | XDG paths, and the roaming and local application data folders on Windows: the database, the caches and app settings (`platform::dirs`) | in use (M1) |
| embed-resource | MIT | Builds the icon and version resource into `nimbus.exe` (`crates/app/build.rs`); a build dependency on Windows only, already in the tree through GPUI | in use (app, Windows builds) |
| toml | MIT OR Apache-2.0 | Config | in use (app settings) |
| serde | MIT OR Apache-2.0 | Serialisation | in use (`tracker`, app) |
| tracing, tracing-subscriber | MIT | Logs; tracing alone in `render` and `player` | in use (app, `render`, `player`) |
| zbus | MIT | Single instance and link handoff over D-Bus (`org.freedesktop.Application`); reduce-motion preference from the Settings portal | in use (app) |
| fluent-bundle, unic-langid | Apache-2.0 OR MIT | UI strings (Fluent) and language tags | in use (app) |
| async-channel | Apache-2.0 OR MIT | Hands D-Bus, socket and worker events to the UI thread; the engine's stats stream; the player's events | in use (app, `torrent`, `player`; `helper` tests) |
| rustix | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | Peer uid check on the instance socket (`SO_PEERCRED`); opening folder pages relative to the folder (`openat`); the engine root's, the mpv binary's and the player run folder's owner checks (`getuid`); mpv's core file limit set to 0 (`prlimit`); placing and deleting library files without following links (`openat`, `renameat2`, `FICLONE`, `unlinkat`) and the free space (`statvfs`); a memfd in the player's sandbox tests (`memfd_create`); the player helper's socketpair and fd passing (`SOCK_SEQPACKET`, `SCM_RIGHTS`) and the received buffers' checks (`fstatfs`, `lseek`); in the helper, its sockets' type checks (`SO_TYPE`), moving the frame socket off stdout (`dup2`), and the eventfds and `poll` of its render thread and of Nimbus's frame session, with a dmabuf's readiness (`POLLIN`) | in use (app, `platform`, `reader`, `torrent`, `player`, `frame`, `helper`) |
| windows-sys | MIT OR Apache-2.0 | Raw Win32 bindings for the calls std does not make on Windows (ADR 0041): free space (`GetDiskFreeSpaceExW`), a rename that never replaces (`MoveFileExW`), file identity and times (`GetFileInformationByHandle`, `GetFileInformationByHandleEx`), owner and access-list checks (`GetSecurityInfo`) and folders private to the user (`CreateDirectoryW`); already in the tree through tokio and others | in use (`winsys`, Windows only) |
| jiff | Unlicense OR MIT | Local days and times on Home: today, the seven days of "This week", airing times in the system time zone (already in the tree through GPUI); feed dates (RFC 2822, RFC 3339) | in use (app, `sources`) |
| landlock | MIT OR Apache-2.0 | The player's sandbox (ADR 0031): Landlock rules for the thread that starts mpv, through a safe API. Its dependency enumflags2 (MIT OR Apache-2.0) was already in the tree through zbus | in use (`player`) |
| windows-sys | MIT OR Apache-2.0 | Raw Win32 bindings for `winsys` on Windows (ADR 0039): the mpv job object, the private IPC pipe, the single-instance pipe, and the owner and access-list reads of the binary and run-folder checks. Version 0.61.2, already in the tree through tokio, mio, rustix and others | in use (`winsys`, Windows only) |
| libmpv | GPL-2.0-or-later (distribution build) | The player helper renders video with it, headless, into dmabufs (ADR 0031, ADR 0033): its core and its OpenGL render API, linked from the system by the `render` crate only, which only the `helper` binary uses, never by the app process (`scripts/link-policy.sh`, ADR 0034). That crate also links the system's libEGL (glvnd) and libgbm (Mesa), as GPUI links the system's font and window libraries | in use (`render`) |

Considered and left out: anitomy-ng (MPL-2.0), an anime release-name
parser, planned for M3 by ADR 0002 and ADR 0021. M3 uses its own parser
(`parser::anime`, ADR 0023) instead: one normaliser and one boundary
shared with the manga parser, fuzzed the same way, with no MPL notices
to carry. Manga release names were already ours (`parser::release`).

Considered and left out: AVIF page decoding. The image crate decodes
AVIF only through libdav1d, a C library (BSD-2-Clause), and mp4parse
(MPL-2.0); the licences fit, but the build would need a system C
library. AVIF pages fail with a typed `DecodeError::UnsupportedFormat`
until a milestone takes it up.

Considered and left out: a bencode library for checking .torrent files
and fetched metadata. The `torrent` crate decodes bencode itself
(`crates/torrent/src/bencode.rs`, about 260 lines without its tests, no
dependency)
because the check must run before any third-party parser sees the
bytes, and needs what general decoders do not promise together: a
nesting cap enforced before recursion, a cap on the number of values,
canonical integers and lengths, refused repeated keys, and the raw bytes
of the info dictionary for the info hash. librqbit's own decoder
(librqbit-bencode, Apache-2.0) comes with the engine and still parses
what the engine receives; it is not used for the
check, which must not depend on the code it protects. Other bencode
crates on crates.io were not evaluated for this pull request: no
dependency was needed.

The licences above were read from each project's published metadata on
2026-12-17; the crates librqbit brings were read again from the locked
versions' metadata on 2026-12-21. `cargo deny` re-checks the exact
versions once they are added.

### Vendored and patched

| Component | Version | Licence | Where | Change |
|---|---|---|---|---|
| librqbit-tracker-comms | 9.1.0 (upstream commit `4309d387`) | Apache-2.0 | `vendor/librqbit-tracker-comms/`, through `[patch.crates-io]` in `Cargo.toml` and `fuzz/Cargo.toml` | HTTP announces and UDP tracker addresses go through hooks Nimbus installs (`crates/torrent/src/trackers.rs`), so our own client with a timeout, a size cap, no redirects, no proxy and no LAN targets does the requests (ADR 0029) |
| librqbit | 9.1.0 (upstream commit `4309d387`) | Apache-2.0 | `vendor/librqbit/`, through `[patch.crates-io]` in `Cargo.toml` and `fuzz/Cargo.toml` | The initial piece check can take the bitfield Nimbus recorded once the torrent was complete and checks against its files at start (`crates/torrent/src/verified.rs`) instead of hashing every piece again on each start; upstream's sample check of a supplied bitfield still runs (M3 plan, PR 12) |
| hayro-syntax | 0.10.0 (upstream commit `3edadef1`) | Apache-2.0 OR MIT | `vendor/hayro-syntax/`, through `[patch.crates-io]` in `Cargo.toml` and `fuzz/Cargo.toml` | The page-tree walk that runs while a PDF opens is held to page, node and kid limits Nimbus passes (`crates/reader/src/pdf/mod.rs`), so shared arrays of kids cannot make a small file list millions of pages (ADR 0027) |

Copied from the crates.io package, which ships no licence file or
headers; its manifest says Apache-2.0. `REUSE.toml` annotates the folder
(`The rqbit authors` and ours for the changes, under the same licence),
and the text is in `LICENSES/Apache-2.0.txt`. Every change, what was left
out of the copy, and how to redo it on an upgrade are in
`vendor/librqbit-tracker-comms/LOCAL-PATCH.md`; each changed file says at
its top that it was modified.

librqbit itself is the same: the crates.io package with no licence file
or headers, annotated in `REUSE.toml` the same way. Its change, what was
left out of the copy (the web UI and upstream's binary test torrents)
and the upgrade procedure are in `vendor/librqbit/LOCAL-PATCH.md`.

hayro-syntax ships `LICENSE-APACHE` and `LICENSE-MIT`, kept in its
folder, and a header in one file only; `REUSE.toml` annotates the folder
(`The Hayro Authors`, the kurbo authors for `src/transform.rs`, and ours
for the changes, under the same licences), and the texts are also in
`LICENSES/`. Its changes, the upgrade procedure and what was left out
are in `vendor/hayro-syntax/LOCAL-PATCH.md`.

## Icons

| Component | Version | Licence | Use | Status |
|---|---|---|---|---|
| Lucide icons (`lucide-static` package) | 1.94.0 | ISC; icons derived from Feather also MIT | Sidebar, activity indicator, work page, entry editor, reader and Now playing bar icons | in use (app) |

Source: the published package
<https://registry.npmjs.org/lucide-static/-/lucide-static-1.94.0.tgz>
(npm integrity
`sha512-g/BZwgqPboPZwtf7CUJgHCK//zBBzVB4xbFRSBEgY6vad5fFY+YkgIWvRtsxQHnW8QM1WlAkrL/wD48xk8QmuQ==`),
fetched on 2026-12-18. Only the files the app draws are copied, unchanged,
from the package's `icons/` folder into `crates/app/assets/icons/`:

- ISC (`2026 Lucide Icons and Contributors`): `house`, `library-big`,
  `settings`, `refresh-cw`, `pause`, `play`, `wifi-off`, `panel-right`,
  `picture-in-picture-2`, `panel-left-close`, `panel-left-open`, `star`,
  `sliders-horizontal`, `heart`, `pencil`, `eye-off`, `undo-2`,
  `skip-back`, `skip-forward`, `captions`, `audio-lines`, `loader-circle`,
  `volume-2`, `volume-x`.
- ISC and MIT (also `2013-present Cole Bemis`, listed in the package's
  licence as derived from Feather): `compass`, `search`, `calendar`, `rss`,
  `download`, `check`, `x`, `chevron-up`, `chevron-down`, `circle-alert`
  (listed there as `alert-circle`), `log-in`, `chevron-left`,
  `chevron-right`, `maximize`, `clock`, `minus`, `info`, `plus`, `trash-2`,
  `lock`, `smile`, `meh`, `frown`, `square`, `ellipsis` (listed there as
  `more-horizontal`), `minimize`.

`REUSE.toml` records each file's licence; the texts are in
`LICENSES/ISC.txt` and `LICENSES/MIT.txt`. To add an icon, copy it from the
same package version and add it to both lists.

The logo (`crates/app/assets/brand/`) and the app icons rendered from it
(`assets/app-icon/`) are not third-party: they are the project's own
artwork, under the repository's licence, GPL-3.0-or-later.

## Test-only libraries

Dev-dependencies: built only for the test suite, never into the app, so
the About section's licence list leaves them out
(`crates/app/src/licences.rs` reads only the "Libraries" table).

| Component | Licence | Use | Status |
|---|---|---|---|
| proptest | MIT OR Apache-2.0 | Property tests | in use (app, `domain`, `frame`, `parser`, `player`, `reader`, `sources`, `storage`, `torrent` tests) |
| tempfile | MIT OR Apache-2.0 | Temporary folders and files | in use (app, `fetch`, `frame`, `helper`, `player`, `reader`, `storage`, `torrent` tests) |
| fluent-syntax | Apache-2.0 OR MIT | Reads the Fluent files, to check that every locale has the same message ids | in use (app tests) |
| libfuzzer-sys | (MIT OR Apache-2.0) AND NCSA | Runs the fuzz targets; bundles LLVM's libFuzzer, which is NCSA | in use (`fuzz/`, its own workspace, never built into the app) |
| arbitrary | MIT OR Apache-2.0 | Pulled in by libfuzzer-sys | in use (`fuzz/`) |

Some libraries in the "Libraries" table are also dev-dependencies of
other crates: zip, rusqlite and sha1 (real piece hashes for the torrents
the stream tests serve) in the app's tests. The licences above
were read from the `Cargo.toml` of proptest 1.12.0, tempfile 3.27.0,
fluent-syntax 0.12.0, libfuzzer-sys 0.4.13 and arbitrary 1.5.0 on
2026-12-18. `cargo deny` checks the main workspace only, so the fuzz
crate's two are checked by hand here.

## External programs

| Program | Licence | Use | Status |
|---|---|---|---|
| mpv | GPL-2.0-or-later | Video playback (ADR 0022). On Linux, an external program the user installs: found on `PATH`, or the path chosen in Settings → Player, and never bundled or linked. On Windows (from beta.2), bundled but not linked: see "mpv in the Windows release" below. Started as a separate process (0.41.0 or later) and driven over JSON IPC on an inherited socket, its standard input, so no file-descriptor passing crate is needed. The `player` crate's tests also run it, with no window or sound, when it is installed | in use (`player`) |
| prlimit (util-linux) | GPL-2.0-or-later | Starts mpv with no core file inside bubblewrap; used when present at `/usr/bin/prlimit` or `/bin/prlimit` | in use (`player`) |
| bsdtar (libarchive) | BSD-2-Clause (a few files under other permissive terms, as the distribution package lists: BSD-4-Clause-UC, Apache-2.0 OR CC0-1.0 OR OpenSSL) | Optional. Reads downloaded RAR (4 and 5), 7z and tar archives in a separate process and writes their entries as a tar stream, from which Nimbus writes a CBZ itself (ADR 0028). Found only in system folders, never bundled; without it those files stay unreadable. libarchive's RAR reader is its own code, not the official RAR decompressor, whose licence is not GPL-compatible | in use (app, placement) |
| bubblewrap (`bwrap`) | LGPL-2.1-or-later | Optional. Runs `bsdtar` with no network, no home and only the archive visible, when it is installed and works (ADR 0028). The player's sandbox on Linux 6.12 to 7.0 (ADR 0031): found only at `/usr/bin/bwrap` or `/bin/bwrap`, checked as mpv's binary is, never bundled; without it on such a kernel, video does not play | in use (app, placement, `player`) |
| ffmpeg | LGPL-2.1-or-later or GPL, by build | Generates the test media of the `player` crate's tests at test time; never used by the app. Tests that need it are skipped when it is not installed | in use (`player` tests) |

### The Windows installer

NSIS 3.13 builds the installer (`packaging/windows/nimbus.nsi`), pinned
by SHA-256 in the release workflow. NSIS is under the zlib/libpng
licence: free for any use, commercial included, with no fee. The
installer carries NSIS's own stub and its bzip2 module (bzip2 licence,
also permissive); its LZMA module, under the CPL, is not used. The
licence was read at <https://nsis.sourceforge.io/License> on 2026-12-24.
Neither alternative is free of conditions for commercial users: Inno
Setup's licence permits commercial use, but its site asks every
commercial user to buy a licence and its 6.7 compiler reports
"Non-commercial use only"; WiX Toolset 4 and later (MS-RL) asks users
with US$10,000 or more of annual revenue for an Open Source Maintenance
Fee for its binary releases (both read on 2026-12-24).

### mpv in the Windows release

The Windows installer and zip (from beta.2) ship `mpv.exe` beside
`nimbus.exe`, with the DLLs it loads. Nimbus still only starts it as a
separate program and talks to it over JSON IPC; nothing of mpv is linked
into Nimbus.

- **Which build**: MSYS2's UCRT64 `mpv` package (0.42.0 when this was
  written) and the packages of the DLLs that `mpv.exe` imports, taken
  unchanged from the MSYS2 repository, but for libdvdread and FFmpeg
  (below).
  `packaging/windows/mpv.lock` pins every one, and its source package,
  by SHA-256; it is written by
  `packaging/windows/update-mpv-lock.py` and fetched and checked by
  `packaging/windows/fetch-mpv.sh` (docs/release.md). Mesa's
  `opengl32.dll` is left out on purpose: mpv must use the system's.
- **Licence**: mpv is GPL-2.0-or-later. MSYS2's FFmpeg is built with
  `--enable-gpl --enable-version3` and without `--enable-nonfree`, so
  the bundle as a whole is distributed under GPL-3.0-or-later. The other
  packages are under GPL- or LGPL-family and permissive licences
  (Apache-2.0, BSD, MIT, ISC, Zlib, MPL); none is non-free. Two MSYS2
  labels are narrower than the sources: jbigkit's `GPL-2.0` is "version
  2 or later" in its source, and uchardet's `MPL-1.1` is MPL-1.1, or
  GPL-2.0-or-later, or LGPL-2.1-or-later (checked on 2026-12-24). Each
  package's licence, as MSYS2 records it, is listed in `doc/mpv/NOTICE.txt`
  inside the installer and the zip, and its licence files are in
  `doc/mpv/licenses/`, from the package or, when the package has none,
  from the upstream source in its source package.
- **Source**: each release that ships Windows files also publishes
  `nimbus-<version>-windows-mpv-source.tar`: the MSYS2 source package
  (`makepkg --allsource`: PKGBUILD, patches and upstream sources) of every
  bundled package, which is the exact corresponding source of the
  binaries, plus the lock and the rebuild scripts. A second asset,
  `nimbus-<version>-windows-mpv-build-source.tar`, holds the source
  packages of what the rebuilds compiled against (below) that the first
  does not already hold, since their headers are compiled in. Both are
  covered by `SHA256SUMS` and the build attestation like the other
  files.
- **No DVD decryption**: MSYS2's libdvdread links libdvdcss, which
  circumvents DVD encryption, and `mpv.exe` imports libdvdread directly
  (no delay load), so neither can just be left out. The release rebuilds
  `libdvdread-8.dll` from MSYS2's own source package of the pinned
  version, as MSYS2 configures it but with `-Dlibdvdcss=disabled`
  (`packaging/windows/build-libdvdread.sh`), and libdvdcss is not in the
  bundle. The rebuild exports the same symbols and imports only Windows's
  DLLs. Upstream libdvdread still tries to load a libdvdcss DLL at run
  time if one is put beside it; Nimbus never ships one and never opens
  DVDs.
- **Blu-ray**: libbluray (LGPL-2.1-or-later) is bundled because FFmpeg and
  mpv import it. It reads unencrypted discs only; it would load the
  separate libaacs and libbdplus at run time, which are not bundled.
- **No librtmp**: MSYS2's FFmpeg links librtmp (rtmpdump), which
  implements the encrypted RTMPE handshake that has been treated as
  circumvention; some distributions keep it out of their main
  repositories for that reason. Nimbus never plays RTMP. The release
  rebuilds FFmpeg's seven DLLs from MSYS2's own source package of the
  pinned version, with MSYS2's patches and its configure options read
  from its PKGBUILD, minus `--enable-librtmp`
  (`packaging/windows/build-ffmpeg.sh`); FFmpeg's own RTMP code stays,
  unused. The rebuild exports the same symbols as MSYS2's DLLs, and the
  release checks that no bundled file imports librtmp or libdvdcss.
- **How the two rebuilds are built**: in the release run itself, on
  Linux, in a few minutes, so that the attestation covers them and no
  prebuilt binary has to be trusted. They compile against the exact
  package versions MSYS2 built the originals with, read from the
  original package's `.BUILDINFO` and pinned in the lock as `sysroot`
  packages. The compiler is llvm-mingw for UCRT, pinned by SHA-256 in
  the lock: Apache-2.0 WITH LLVM-exception, whose C++ runtime is linked
  into avfilter under the same exception, and the mingw-w64 runtime's
  public-domain and ZPL terms.

## Web services

| Service | Terms | Use | Status |
|---|---|---|---|
| AniList | AniList API terms of use: free for non-commercial use; commercial use by an application or service with less than 150 USD of revenue a month needs no permission, above that a commercial licence is required; no hoarding or mass collection of data, and no use as a backup or data storage service; no use within competing, non-complementary services of the same nature; a product name containing "AniList" must say it is unofficial | First tracker adapter: user login, lists, metadata, progress | in use (`tracker`, M1) |

The terms are at <https://docs.anilist.co/guide/terms-of-use>, read on
2026-12-17 (spike S4) and again on 2026-12-24. Nimbus is free and only
syncs a user's own list, so it fits them. The catalogue answers it keeps
on disk (ADR 0014) are a bounded cache of what the user opened, not a
collection of the tracker's data.

Nimbus is not affiliated with or endorsed by any service listed here.
