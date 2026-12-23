<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Development process

Every change is reviewed and every phase is audited. This page is the
reference; CI enforces the parts a machine can check.

## Phases

Each milestone goes through five steps, in order:

1. **Plan**: scope, issues, and ADRs for any lasting decision.
2. **Design**: screen mock-ups reviewed before they are built.
3. **Build**: small pull requests.
4. **Audit**: the phase audit below.
5. **Sign-off**: the maintainer approves the phase.

## Roadmap

| Milestone | Content |
|---|---|
| M0 | Repository, process, CI gates, ADRs |
| S1–S4 | Spikes: GPUI window on Wayland and NVIDIA; mpv embedded in a GPUI window; torrent to mpv with seek and release switch; tracker login |
| M1 | Library and manga reader on local files, tracker lists, progress sync |
| M2 | User-added feeds, manga volumes from torrents |
| M3 | Anime streaming with the external player and the full player contract |
| M4 | Embedded player, if spike S2 passes |
| M5 | User-installed providers, auto-download rules |

## Pull requests

Issue → branch → pull request → CI → review → merge by the maintainer.

### CI gates

- `cargo fmt --check`
- `cargo clippy` on all targets, warnings as errors
- `cargo nextest run`
- `cargo doc`, warnings as errors
- `cargo deny check`: licences, RustSec advisories, bans, sources
- `cargo machete`: no unused dependencies
- `reuse lint`: every file has licence information
- Content policy: no denylisted content in files or commit messages
- `unsafe_code = "forbid"` in every crate; only `player` may lift it,
  through an ADR, with every unsafe block reviewed

### Review checklist

- The change does one thing, and its description says why.
- New tests fail without the change.
- No copied code; a new dependency is listed in docs/third-party.md.
- No third-party names outside the places listed under "Naming third
  parties" below.
- Untrusted input is handled per the security baseline.
- An ADR exists if the change makes a lasting decision.
- An automated code review ran at high effort. A security review also ran
  for changes to `player`, `torrent`, `sources`, `reader` or `tracker`.
- Commits are in English, signed off, with no generated attribution lines.

## Phase audit

- **Security**: re-read the threat model; cover new inputs; log findings.
- **Tests**: mutation testing (`cargo mutants`) on `domain`, `parser`,
  `storage` and `tracker`.
- **Fuzzing**: release-name parser, feed parser, archive readers.
- **Licences**: `cargo deny` clean; notices regenerated; register complete.
- **Performance**: the budgets set in spike S1 hold (startup, idle memory,
  scroll and page-turn frame times). For M1 they are still to be measured
  by hand by the maintainer, and the presentation-timing tooling is
  deferred (docs/spikes/s1.md).
- **Player contract**: every row passes, in milestones that ship the player.
- **Designs**: built screens match the approved mock-ups.
- **Findings**: each is fixed, or accepted in writing with a reason.

## Security baseline

| Untrusted input | Threat | Control |
|---|---|---|
| Torrent metadata and peers | Malformed data, path traversal in file names | Every output path normalised inside the download folder |
| Feed documents | Huge or malformed XML | Size and time limits; no entity expansion |
| Feed requests and item links | Requests into the LAN or loopback chosen by a feed or a DNS answer, scheme confusion, keys in logs | A feed is public (HTTPS, internet addresses only) or local (this machine and the LAN only, plain HTTP when its template is `http://`), as its template's host says (`sources::Network`); the host is checked as written and every resolved address in the resolver the client connects with, so the connection goes to the checked address. No proxy from the environment, no cookies, no decompression. At most 3 redirects, never to another scheme, each under the same rules. Connect 10 s, read 15 s, whole answer 30 s; body capped at the parser's 8 MiB while streaming; HTML, JSON and other non-feed `Content-Type`s refused. One request at a time per feed, at least 2 s apart, and 4 across feeds. A .torrent link is fetched under the feed's rules on its own origin and as a public `https` request elsewhere, including wherever a redirect from the feed's origin leads, capped at 4 MiB, typed `application/x-bittorrent` or `application/octet-stream`, and must start as a bencoded dictionary; a redirect to `magnet:` gives that magnet. A Torznab feed's test also requests `t=caps` with only its key parameters. An item is kept only with a magnet, a link on the feed's own origin, an `https` `.torrent` link to a public host, or its info hash; others are dropped and counted by reason (`crates/sources/src/link.rs`). Errors hold no URL; the key is redacted from server text and kept items, and torrent URLs print redacted (`crates/sources/src/net.rs`, `crates/sources/src/search/`); the HTTP clients' `trace` output, which holds whole requests, is dropped from the log whatever `RUST_LOG` says, and so is everything the download engine's crates log, at any level, since it names torrent files and tracker URLs (`crates/app/src/shell.rs`). A .torrent link is fetched only through the feed whose item it was, by the feed id kept with the pick and the download (`crates/app/src/services/downloads.rs`) |
| Archives | Zip bombs, path traversal | Read in memory with size and ratio caps; never extracted to arbitrary paths |
| Images | Decoder bombs | Dimension and memory caps before decoding |
| Local stream server | Other programs or web pages reading the stream | Bound to 127.0.0.1, random per-session token, Host header checked |
| Tracker token | Theft from disk or logs | Secret Service, never logged; in memory only when there is none, never in a file (ADR 0006) |
| Tracker API responses | Huge bodies, markup or control characters in text, adult works shown by mistake | Bodies capped at 16 MiB (`crates/tracker/src/http.rs`); HTTPS only, redirects never followed. Text fields shown as plain text, never rendered: tags dropped, `script` and `style` dropped with their content, control characters turned into spaces, invisible and bidirectional format characters removed, and input, title, genre and label lengths capped (`crates/tracker/src/text.rs`). Image URLs kept only in a strict `https` form on the adapter's hosts (`crates/tracker/src/image.rs`). Adult works excluded unless the account's own setting says yes; filtered in the query where the tracker supports it (search, Discover), always filtered again in the client, and on Discover again at draw time; adult-only genres hidden (ADR 0009) |
| `URI_SCHEME` links and the instance socket | Forged login redirects, another user's process, floods | Only the `auth` host is accepted; links capped at 8 KiB, no whitespace or control characters, never printed (`crates/app/src/desktop/uri.rs`); at most 64 links per `Open` call (`MAX_LINKS`, `crates/app/src/desktop/instance.rs`). Socket directory 0700 and socket 0600, peer uid checked with `SO_PEERCRED`, messages capped at 64 KiB and 64 lines, 2 s I/O timeout (`crates/app/src/desktop/socket.rs`). Login `state` is 256 bits from the OS random source, one-shot, 10-minute deadline, compared in constant time (`crates/tracker/src/login.rs`) |
| Settings file | A broken or hand-edited file | A file that does not parse, or cannot be read, gives the defaults and is never overwritten; writes go to a temporary file and a rename; window sizes outside a sane range are ignored (`crates/app/src/settings.rs`) |
| Cover and banner images | Requests to other hosts, huge bodies, decoder bombs | HTTPS only, to an exact host allowlist (`crates/fetch/src/url.rs`); at most 3 redirects, all on the starting host; body capped at 8 MiB while streaming; type sniffed from the bytes (`crates/fetch/`). Decoded within the reader's pixel, side and allocation caps and shrunk to the 420×630 cover box before caching (`crates/app/src/ui/cover.rs`) |
| Remote list state | A stale or wrong remote value undoing the user's reading | Sync never lowers progress on the tracker: a push sends the larger of the local and remote progress, re-read just before it is sent, and a pull only raises local progress (`crates/tracker/src/sync.rs`, `crates/app/src/services/sync.rs`) |
| Network | Snooping, tampering | HTTPS only for APIs; no telemetry |

## Public repository rules

- No sources anywhere (ADR 0004). The content-policy check reads its
  patterns from a repository secret, so the list itself is not in the repo.
- Test data is fictional, and test media is generated by the test suite.
- Screenshots use mock data and our own placeholder art.
- Binary files (images, media) live only under `assets/`, each listed with
  its provenance in docs/third-party.md: no pattern can scan them, so CI
  rejects binaries anywhere else.
- The content check covers every commit of a pull request, not only the
  final tree: content added and then removed is still caught, because a
  merge would keep it in the history.
- Local configuration, databases, logs and tokens live in XDG folders
  outside the repository; `.gitignore` and the hooks block them.

### Naming third parties

Other apps and online services (trackers, players, readers, sites) are
not named in the repository: code, docs and user-facing text say "the
tracker", "the player" and so on. Our own dependencies and the platform
we build on (crates, GPUI, mpv, desktop standards) are not covered: they
are named where they are used, and listed in docs/third-party.md. These
are the only exceptions:

- **The integration's own module.** A tracker adapter names its service
  in its own module, a folder under `crates/tracker/src/` named after the
  service, and at the seam that picks the default adapter
  (`crates/tracker/src/lib.rs`). Nothing
  outside them uses the name; other code goes through the `Tracker`
  trait.
- **docs/third-party.md**, the register, which must name what it lists.
- **Spike reports and spike code** (`docs/spikes/`, `spikes/`). They
  record research, so they name what was tested, read or compared.

Anything else, such as a comment comparing Teno with another app, uses a
neutral description. Sources of content are never named, not even in
these places (ADR 0004).

## Definition of done

**A change** is done when it is merged with CI green, its tests fail
without it, docs and ADRs are current, and docs/third-party.md is current.

**A phase** is done when its audit has passed, its findings are fixed or
accepted in writing, and the maintainer has signed it off.
