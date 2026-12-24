<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# M1 phase audit: fuzzing and untrusted input

Date: 2026-12-18. Base: `m1/integration-screens` at 77bd1d6.

## Fuzzing

The eight targets are in `fuzz/`, and CONTRIBUTING.md, "Fuzzing", says
how to run them.

**Setup**
- cargo-fuzz 0.13.2 on the stable 1.100.1 compiler with
  `RUSTC_BOOTSTRAP=1`, AddressSanitizer on, debug assertions and overflow
  checks on.
- Default limits everywhere: `BookLimits`, `ImageLimits`, the app's
  `DecodeLimits`, and the tracker's real response handling.
- libFuzzer flags: `-rss_limit_mb=2048`, `-timeout=20`.
- Seeds were written by a script: small valid CBZ, EPUB, PNG, JPEG,
  WebP and GIF files, the tracker test fixtures, a JWT, a login redirect
  and a cache index. None of them is in the repository.

**How they ran**
- Each target ran for 600 s in one process, after a first run of about
  210 s with two workers, which was cut short.
- The second run started from the first run's corpus.

The figures are for the 600 s run.

| Target | Executions | exec/s | Coverage (edges) | Corpus | Peak RSS | Crashes |
|---|---:|---:|---:|---:|---:|---:|
| `parser_name` | 1,163,902 | 1,937 | 1,254 | 1,844 | 514 MiB | 0 |
| `cbz` | 4,217,432 | 7,017 | 2,455 | 942 | 447 MiB | 0 |
| `epub` | 3,010,266 | 5,008 | 4,373 | 873 | 511 MiB | 0 |
| `image_decode` | 85,394 | 140 | 13,617 | 1,594 | 793 MiB | 0 |
| `thumb_header` | 261,041,253 | 433,623 | 47 | 9 | 562 MiB | 0 |
| `tracker_response` | 172,974 | 286 | 6,602 | 1,125 | 584 MiB | 0 |
| `tracker_text` | 4,899,604 | 8,152 | 3,826 | 3,764 | 522 MiB | 0 |
| `fetch_url` | 12,317,941 | 20,495 | 1,148 | 1,107 | 552 MiB | 0 |

None of the targets found a crash, a leak, an out-of-memory input or a
timeout, so there was no fuzzing bug to fix.

The targets check more than the absence of panics:
- Archive page names never climb out of the root or start at `/`.
- No page is larger than the entry limit, and a page past the end is an
  error.
- A decoded page fits its target box, and its buffer matches its size.
- An allowed image URL is on the allowlist and normalises to itself.
- A followed redirect stays on the starting host, with no port or user
  info.
- A token's `Debug` never shows the token.
- Sanitised text has no control characters.

**Limits of this run**
- Ten minutes each is short. `image_decode` and `tracker_response` are
  slow per input and the least covered for that reason.
- The thumbnail parser is tiny: 47 edges, saturated in seconds.
- A longer run on an idle machine is worth doing before M2's own audit,
  from the saved corpora.

## Security re-read

Each item says whether it is **verified** (the code path was read end to
end and the trigger is known) or **suspected**. Nothing found is high
or medium on a single-user desktop, where a process of the same user
already has full power.

### Fixed

| # | Severity | Finding | Fix |
|---|---|---|---|
| F2 | low, verified | A trailer URL read back from the catalogue cache was not checked again before it went to the system's URL opener (`crates/tracker/src/details.rs`, `Trailer`). An edited cache row could carry a `file:` URL or another scheme. | `Trailer::is_page_url` is checked on deserialise: `https` only, a plain host, no user info or port. A refused row reads as a cache miss and is deleted. Tests: `a_cached_trailer_is_checked_again_when_read` (tracker) and `a_kept_row_whose_trailer_fails_its_check_reads_as_a_miss_and_goes` (app). |
| F3 | low, verified | `settings.toml` was written with the default umask, usually 0644. It lists the library folders and the reading map, while the database next to it is private. There was also no fsync before the rename. | The file is created 0600 with `create_new`, every folder created for it is 0700, the file is synced before the rename and the folder after it (`crates/app/src/settings.rs`). Test: `the_file_and_the_folders_made_for_it_are_private_under_any_umask`, run under umask 000 and 077. |
| I1 | info, verified | The instance socket's 2 s timeout applied per read. One client trickling bytes could hold the one-at-a-time accept loop for hours (`crates/app/src/desktop/socket.rs`). | The whole message must arrive within 2 s (`Deadline`). An expired read timeout, which Unix reports as `WouldBlock`, counts as the deadline. Test: `a_trickling_client_runs_out_of_time_for_the_whole_message`, passed 50 times out of 50 at a load average of 13 to 18 on 20 threads. |
| I7 | doc | ADR 0006 described a fallback for redirects without `state` that was never built. | The ADR now says a redirect without `state` is always refused. |

### Open, accepted or for later

| # | Severity | Finding | Why it is left |
|---|---|---|---|
| F1 | low, suspected | When a launcher ignores `DBusActivatable` and runs the `Exec` line, the login link and its token sit in `/proc/<pid>/cmdline` until the handoff finishes. The `Exec` line is `nimbus %U`, read by `parse_args` in `crates/app/src/shell.rs`. | The browser picks the launcher, so the code cannot close this. The window is the time from start to handoff. To be recorded in ADR 0006's consequences, and checked by hand with `xdg-open` under each compositor. |
| — | info, verified | `ImageUrl`'s `Deserialize` takes the host from the string. It does not check against the adapter's hosts (`crates/tracker/src/image.rs`). | Harmless today, because the fetcher checks its own allowlist on every call. The baseline's "on the adapter's hosts" holds at parse time only. |
| I2 | info | The activation token and the `ActivateAction` name from the socket or D-Bus have no length cap of their own. | The caller is the same user, and the message caps (64 KiB, the bus limit) bound them. |
| I3 | info | A same-user process without a sandbox could own the bus name first and receive login links. | Inherent to D-Bus activation. |
| I4 | info, verified | Library paths are normalised on write but not on read (`crates/storage/src/library.rs`). A hand-edited database with `..` makes the reader open files elsewhere, read-only and without following links. | Needs write access to the user's private database. |
| I5 | info | `create_dir_all` leaves the parent folders it creates at the umask. Only the leaf folders are tightened (`crates/storage/src/catalog_cache.rs`, `crates/storage/src/lock.rs`, `crates/app/src/images/thumbs.rs`). The settings file is not affected: `DirBuilder::recursive().mode(0o700)` makes every folder it creates 0700. | Nothing private sits directly in those parents. |
| — | open | The fuzz crate is not built in CI, so a change can break a target or a `--cfg fuzzing` hook without a gate noticing. | Later: a CI job that builds `fuzz/` with `--cfg fuzzing` (no run needed) on each pull request. |
| I6 | info | Backup and settings files are read with no size cap. | Same-user files. |

### Baseline claims checked and holding

**Archives** (`crates/reader/src/archive.rs`, `epub.rs`, `folder.rs`)
- The central directory's size and entry count are checked before
  parsing.
- Each entry has a size limit, the archive a total, and each entry a
  compression ratio.
- Names that are absolute, contain `..`, contain NUL or are not valid
  UTF-8 under the UTF-8 flag are refused.
- An entry larger than it declares is caught.
- Only stored and deflate entries are read, and encrypted ones are
  refused.
- The EPUB parser only sees a size-checked copy of the package files.
  Page markup has its own budget, and the XML is read as a stream with
  no entity expansion.
- Folder pages are opened relative to the held folder, with `O_NOFOLLOW`
  and `O_NONBLOCK`.

**Images**
- The pixel, side and allocation caps are checked before decoding, in
  `reader/src/decode.rs` and in `app/src/images/decode.rs`, which also
  covers the PNG `max_alloc` gap and the rotated copy.

**Fetch** (`crates/fetch/`)
- HTTPS only, exact host allowlist, user info refused.
- At most 3 redirects, each on the starting host and port.
- 8 MiB cap while streaming, and the type is sniffed from the bytes.
- No gzip.
- Cache file names are SHA-256 hex, the folder is 0700 and the files
  0600, and a damaged index reads as empty.

**Tracker** (`crates/tracker/`)
- Redirects are never followed, bodies are capped at 16 MiB, and the
  429 retries are bounded.
- Image URLs are strict.
- Tokens are redacted in `Debug`, zeroised, never logged, and stored in
  the Secret Service only, with no file fallback.
- The login `state` is 256 bits, one-shot, has a 10-minute deadline, is
  compared in constant time and is judged first.
- Text is shown as plain text: tags, scripts, controls and bidirectional
  characters are removed, and lengths are capped.

**Storage**
- All SQL values are bound. `format!` builds SQL from constants only.
- The database is 0600 in a 0700 folder, and so are the catalogue cache
  and the backups.

**Instance**
- The socket folder is `$XDG_RUNTIME_DIR` only, with no `/tmp`
  fallback, 0700, owned by the user and not a link.
- The socket is 0600 and the peer's uid is checked with `SO_PEERCRED`.
- Messages are capped at 64 KiB and 64 lines.
- D-Bus `Open` takes at most 64 links, each checked by `AppUri::parse`.
