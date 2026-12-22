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
  `storage`, `tracker`, `sources`, and `torrent`'s .torrent validator
  (`metainfo`, `bencode`, `names`).
- **Fuzzing**: release-name parser and matching, feed parser and URL
  templates, archive readers, the stream server's request parsing. The
  .torrent and magnet validators have property tests and no fuzz target
  yet.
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
| .torrent files and fetched metadata | Engine panics (piece length 0), a disk filled by sparse or countless files, names that escape a folder or hide text, hosts the user did not choose | Checked by our own bencode pass before the engine sees anything (`crates/torrent/src/bencode.rs`, `metainfo.rs`): 8 MiB cap before parsing, canonical integers and lengths, no repeated keys, at most 48 levels and 500,000 values. Piece length a power of two from 16 KiB to 64 MiB with 20 bytes of hash per piece; at most 10,000 files, 16 levels, 4 KiB paths and 256 GiB in all. A name is refused, never repaired, when it is empty, `.` or `..`, holds a separator or a character that looks like or normalises to one, a control or hidden character (`domain::text`), a character or device name Windows reserves, starts with a space or ends in a dot or space, or folds (NFKC, case) onto another name in the torrent (`names.rs`). v2-only torrents refused. The engine gets our re-encoded copy: the info dictionary byte for byte, only trackers that pass the magnet rules, no web seeds. Every engine call runs as a task on the engine's own runtime, so a librqbit panic fails that call, not the app. Metadata is read first without downloading (`list_only`, 60 s, cancellable). Torrent names are used only inside the torrent's own engine folder, never in a path we build or a log line; our own errors name the step that failed, not the file. Property tests; no fuzz target yet |
| Magnet links | Oversized links, trackers or sources the user did not choose, LAN trackers | One parser for every crate (`crates/domain/src/magnet.rs`): at most 8 KiB, `xt=urn:btih:` or `urn:btmh:` required, two different hashes of one version refused. Kept: the hashes, a display name (cleaned, 256 characters) and at most 32 trackers, each `http`, `https` or `udp`, at most 1 KiB, no credentials, not on this machine or the local network, not a numeric host other than a dotted quad. Everything else is dropped: web seeds (`ws`), `xs` and `as` sources, `x.pe` peers, and `so`, since Teno selects files itself; the file selection says how many parts were dropped |
| Peers, trackers and the swarm | IP address disclosure, the engine probing the LAN, unsolicited inbound connections | A notice before the first download says peers and trackers see the user's IP address and Teno does not hide it, with the network settings one click away. Defaults (`torrent::NetworkSettings`, Settings → Network and downloads): no listener, UPnP only with a listener and its own setting, local service discovery always off, DHT off, trackers on, LAN peers off. With LAN peers off, a blocklist of every local and private range (`domain::net::is_local_ip`, `crates/torrent/src/lan.rs`) keeps peers there from being called or let in, except while a magnet link's metadata is fetched, which librqbit 9.1.0 does not filter. A listener, when on, binds every interface, IPv6 and IPv4 on one dual-stack socket when the system has IPv6 (`crates/app/src/settings.rs`, `listen_address`); there is no interface choice or proxy yet. A private torrent (BEP 27) is kept off DHT, local service discovery and peer exchange and announced only to its own first tracker by librqbit itself, from the flag in the info dictionary; every add checks that librqbit read the flag as our validator did and is refused otherwise (`crates/torrent/src/session.rs`, `add_to_session`). A magnet link says nothing of the flag, so with DHT on, its metadata may be looked up there before the flag is known; after that the torrent is handled as private. librqbit's UDP tracker socket is open on every interface for as long as the engine runs, so the engine runs only while a download needs it (`crates/app/src/services/downloads.rs`, `needs_engine`). HTTP tracker announces go through our own client, not librqbit's, by a patched copy of its tracker crate (ADR 0029, `vendor/librqbit-tracker-comms/TENO-PATCH.md`, `crates/torrent/src/trackers.rs`): `http` or `https` with the platform's certificate checks, no proxy from the environment, no redirects (a `3xx` fails the announce), 15 s in all with 10 s to connect, the answer capped at 2 MiB while streaming and refused up front when declared longer, and with LAN peers off only public addresses: a numeric host checked as written, a name in the resolver the client connects with, every address it returns. The user agent is librqbit's `rqbit 9.1.0`, which the peer id prefix in the same request already tells the tracker. UDP tracker names keep only addresses the same rule allows. An HTTP announce interval is at least 60 s. Without the hooks, or for a session that is not registered, no tracker is contacted. librqbit sends no scrape requests; its other HTTP uses (an `http` .torrent URL, a remote blocklist) are never given to it |
| Engine state on disk | Another user swapping folders for links, a removed folder downloaded again in silence, a crash halfway through a move losing a torrent | Engine roots `<downloads>/.engine` per kind and the stream cache `$XDG_CACHE_HOME/<product>/stream`, each with its `.state` folder 0700, owned by our uid, checked when they exist; no root inside another, the cache never in a library folder, checked before any is made; one folder per torrent, named by its info hash, created empty by us, a link in its place refused (`crates/torrent/src/root.rs`). A move between roots is journalled in the root it leaves, a copy across file systems read back and compared by SHA-256 before the original goes, links inside refused; the next start finishes a committed move and undoes any other. Only the cache root is swept of what no saved torrent names; a library root's leftovers are never deleted. The state is ours, not librqbit's (no session, DHT or fast-resume files): `.state/<hash>.torrent` holds the validated metainfo and `.state/<hash>.state` the selection, the paused flag, the upload and seeding counts, the torrent's own seeding limits and whether it finished. A download whose folder is gone, whose state cannot be read, or whose files were deleted or cut short fails and is not downloaded again; a missing engine root waits as a disk that is away (`crates/app/src/services/downloads.rs`) |
| Disk space | A torrent filling the disk | The free space must cover the selected size plus 1 GiB (`torrent::FREE_SPACE_MARGIN`) before a download is added, before a selection grows, and before placement; otherwise the step does not run and the download says why. A cap on the engine folder is planned (ADR 0020) and not built |
| Downloaded files and placement | Zip bombs, traversal, executables posing as books, Teno overwriting or deleting the user's own files in the shared downloads folder | Only `.cbz`, `.zip`, `.epub`, `.pdf`, folders of images and the CBZ repacked from a RAR, 7z or tar archive (next row) are placed; each is opened with the reader's `BookLimits` (directory or page tree and page count, nothing extracted; a PDF also through its stream guard), each image held to `ImageLimits` by its header; anything else is marked unreadable and stays in the engine folder. Paths are ours: the work's title and our parser's numbers, cleaned (NFC; control and hidden characters dropped; separators, look-alikes and reserved characters made spaces; leading dots and dashes trimmed; device names changed; work folders 120 bytes, names 230), then held to the torrent crate's name check, with a fallback (`crates/app/src/services/placement/names.rs`). A file is a temporary file created new (`O_EXCL`, `O_NOFOLLOW`, mode 0644, no executable bit), filled with a block clone (`FICLONE`) or a copy, synced, renamed without replacing (`RENAME_NOREPLACE`), the folder synced; never a hard link, which the engine would write through. A taken name gets ` (2)`. The path is recorded as an intent before the copy and as placed (with size, modification time and content hash) after; a unique index keeps two records off one path, and on the next start each leftover intent is confirmed only if the file there is the engine's copy, else dropped and the file left as the user's. Deleting the library copy removes only recorded files whose size, time and hash still match, through folders opened with `O_NOFOLLOW`, unlinking only if the name still holds the file checked; then only folders Teno created, if empty (`crates/app/src/services/placement.rs`) |
| Library video files | Playlists, pages or other formats renamed to video, subtitles or audio; links out of the library folder; special files; huge folders; files a download is still writing; a scan that reads whole multi-gigabyte files | A video is taken only when its first 4 KiB sniff as Matroska, `WebM` or MP4 (`domain::media::sniff`); the extension only picks which files are read. External subtitles (`.ass`, `.ssa`, `.srt`, `.vtt`) at most 16 MiB, their first 4 KiB checked for the format and never parsed further; external audio (`.mka`) at most 2 GiB, sniffed as Matroska; fonts are not recorded. No link is followed, inside the folder or out of it; only regular files are opened (`O_NOFOLLOW`, `O_NONBLOCK`), and only if still the inode and length listed. Hidden entries and names a download is still writing (`.part`, `.!qB` and the like) are skipped. Two folder levels below a series, 20,000 entries per series, 20,000 per folder, 50,000 items per scan, 32 companions per video. The identity is ADR 0025's partial hash: at most 2 × 16 MiB read per file. The user's files are only read (`crates/app/src/services/scan/video.rs`) |
| Feed documents | Huge, deep or malformed XML, entity expansion, external entities, markup and hidden characters in titles | Read with quick-xml and our own mapping (ADR 0017, `crates/sources/src/feed/`): no DTD is read, only the five predefined entities and character references resolve, nothing external is fetched. Bounds while reading (`sources::Limits`): 8 MiB per document, 2000 items (the rest dropped, the feed marked truncated), 4 KiB per text field, 32 levels of nesting, 32 extra Torznab attributes and 8 link candidates per item. A syntax error keeps the items read so far, marked incomplete. Every text field goes through `domain::text::single_line`; titles are shown as plain text. Fuzzed (`feed`, `url_template`) |
| Release names | Names built to stall or crash the parser, or to be matched to the wrong work | Cut to 1 KiB, hidden characters removed (`crates/parser/src/release.rs`); scoring is bounded per title and the user always picks: nothing downloads on a score alone (ADR 0021). Fuzzed (`release_match`) |
| Feed requests and item links | Requests into the LAN or loopback chosen by a feed or a DNS answer, scheme confusion, keys in logs | A feed is public (HTTPS, internet addresses only) or local (this machine and the LAN only, plain HTTP when its template is `http://`), as its template's host says (`sources::Network`); the host is checked as written and every resolved address in the resolver the client connects with, so the connection goes to the checked address. No proxy from the environment, no cookies, no decompression. At most 3 redirects, never to another scheme, each under the same rules. Connect 10 s, read 15 s, whole answer 30 s; body capped at the parser's 8 MiB while streaming; HTML, JSON and other non-feed `Content-Type`s refused. One request at a time per feed, at least 2 s apart, and 4 across feeds; a stopped search sends no request it was still waiting to send (`sources::Cancel`). A .torrent link is fetched under the feed's rules on its own origin and as a public `https` request elsewhere, including wherever a redirect from the feed's origin leads, capped at 4 MiB, typed `application/x-bittorrent` or `application/octet-stream`, and must start as a bencoded dictionary; a redirect to `magnet:` gives that magnet. A Torznab feed's test also requests `t=caps` with only its key parameters. An item is kept only with a magnet, a link on the feed's own origin, an `https` `.torrent` link to a public host, or its info hash; others are dropped and counted by reason (`crates/sources/src/link.rs`). Errors hold no URL; the key is redacted from server text and kept items, and torrent URLs print redacted (`crates/sources/src/net.rs`, `crates/sources/src/search/`); the HTTP clients' `trace` output is dropped from the log (see "Log output"). A .torrent link is fetched only through the feed whose item it was, by the feed id kept with the pick and the download (`crates/app/src/services/downloads.rs`) |
| Feeds file | A broken or hand-edited file, another process writing it, keys saved in plain text | `$XDG_CONFIG_HOME/teno/feeds.toml`, 0600 in a 0700 folder; written to a new temporary file (never through a link), synced, renamed, the folder synced; refused when the file changed since it was read (size, time, content hash); unknown fields kept. A file that does not parse, is from a newer version or holds a feed that fails its checks is never overwritten; the good feeds still load. At most 100 feeds, names cleaned and cut to 80 characters, at most 64 categories, Torznab only. A template that gives a key parameter a literal value is refused (ADR 0018, `crates/app/src/feeds/config.rs`, `template.rs`) |
| Feed API keys | Theft from disk, leaks through logs, errors, the UI or a shared settings file | One Secret Service item per feed through oo7 (`crates/app/src/feeds/keys.rs`), on the tracker token's item store; with no secret service, in memory for the session only, and the Feeds screen says so; never in a file. The template holds `{apikey}`, which is allowed only in the query. `ApiKey` prints as `<redacted>`; the key and every URL built with it live in wiped buffers (`sources::template`); any URL or server text kept or shown has the key redacted raw, percent-encoded in either case or form-encoded. Deleting a feed deletes its key first, and keeps the feed if the keyring cannot be reached |
| Log output | URLs with keys, tracker URLs and torrent file names written to a log someone shares | Whatever `RUST_LOG` says (`crates/app/src/shell.rs`): the HTTP clients' `trace` output (ureq, ureq-proto, reqwest, hyper, h2, rustls), which holds whole requests, is dropped, and so is everything the download engine's crates (`librqbit`, `librqbit_*`) log at any level, since they name torrent files and tracker URLs. The engine reports through its stats and failures; its own error text is cleaned to one line and shown in the UI only |
| Archives | Zip bombs, path traversal | Read in memory with size and ratio caps; never extracted to arbitrary paths |
| PDF volumes | Streams that inflate without end (the PDF library has no limit, and inflates the cross-reference and object streams while opening), images that declare billions of pixels, deep or cyclic object graphs, pages that take minutes to draw, encrypted files whose streams cannot be checked | ADR 0027, `crates/reader/src/pdf/`, `reader::PdfLimits`. The file at most 1 GiB, read whole, at most 5000 pages. Before the library parses it, every stream it could read is found with its own reader (the dictionary after every `obj` in the raw bytes, its data bounds and filters as the library takes them) and decompressed by our own pass through its filters (Flate as the library reads it, with its zeroed-window retry; LZW; RunLength; ASCII filters) counting only, and also as Flate when the dictionary names something else: at most 256 MiB from any filter of a stream, 4 GiB from all filters of the file, a million streams, the bytes read within four times the file; image filters are not run there. A `stream` keyword after a dictionary no object explains, and filters given by reference, refuse the file. Any `/Encrypt` key, `#` escapes included, refuses the file as protected, empty user passwords included. A page is taken out without rendering only when it is one upright image covering it, a Huffman JPEG whose frame matches the declared size (handed to the image decoder and its limits) or 8-bit or 1-bit gray or RGB samples. Before a page renders, every image it reaches through resources, forms, patterns, soft masks and Type 3 glyphs is held to `ImageLimits` by its declared size, inline images also to the stream cap, at most 10,000 objects looked at, references followed once. Renders are at most 32 Mpx, on their own thread with a 16 MiB stack, at most two per book and four in the process, failing the page after 10 s; a render that cannot be stopped keeps its slot until it ends. Panics in the library fail the page or the open. Annotations are not drawn. Fuzzed (`pdf`). What JPX, JBIG2 and CCITT decoders allocate is bounded only by the declared size and the library's own checks. The page list the library builds while opening is bounded by a patched copy of its parser (`vendor/hayro-syntax/`, ADR 0027): at most the page limit, 100,000 page-tree nodes and 1,000,000 kids looked at, shared arrays counted each time they are walked; past them the file is refused |
| Downloaded RAR, 7z and tar archives | A crafted archive aimed at the C parser that reads it, a tool swapped for another program, a parser that never ends, bombs, names that climb out of a folder | Told by their first bytes; a ZIP under such a name is read as the ZIP it is. A real one is read by the system's `bsdtar` (libarchive), never in the app process (ADR 0028, `crates/app/src/services/repack.rs`): looked for only in `/usr/bin`, `/bin` and `/usr/local/bin`, refused unless owned by root or the user and not writable by others, nor its folders; an argument list, no shell, an empty environment but the locale, no standard input. In bubblewrap when that works: no network or other namespaces shared, no capabilities, `/usr` read only and only the archive itself visible, read only; which one is logged at debug level. Five minutes a run, then killed, and killed on removal or quit. The tool writes a tar stream that Teno reads with its own bounds (`repack/tar.rs`: checksums, 10,000 entries, 4 KiB names, 64 KiB pax headers, 64 MiB per entry, 2 GiB in all; any breach or a non-zero exit refuses the archive). Pages are taken by their image bytes, never by name; hidden, absolute and climbing names are left out; names are only sorted, and the CBZ that Teno writes (stored, fixed times) uses its own names. The CBZ is then held to the reader's `BookLimits` and placed by the row above; the engine's file is never changed. Tests build RAR archives byte by byte at run time and use a stub for the tool |
| Images | Decoder bombs | Dimension and memory caps before decoding |
| Local stream server | Other programs or web pages reading the stream, connections exhausting the engine's stream permits (S3 finding 5), the token leaking | `torrent::stream::Server` (`crates/torrent/src/stream/`): bound to 127.0.0.1 on a kernel-chosen port, never a wildcard. Each route is `/<token>/<name>`, the token 128 bits from the OS random source per route and the name ours, never a torrent's; the target must match a route byte for byte, compared in constant time, with no decoding (404). `Host` must be `127.0.0.1:<port>` (403), against DNS rebinding. Strict HTTP/1.1 parsing (400): visible ASCII, CRLF only, no folded lines, one `Host`, at most one `Range`, no body; GET and HEAD only (405); one request per connection. One byte range, strictly parsed (206, else 416). `Content-Type` from our name's extension, never sniffed, with `X-Content-Type-Options: nosniff`; no CORS headers. Heads at most 16 KiB (431), sent within 2 s, at most 64 at once (more are closed unanswered). At most 4 streaming responses (503), a slot taken only after the token and `Host` match. Every write raced against shutdown and route removal under a 30 s write timeout; source reads raced against those and the client leaving; removing a route cuts its responses off, shutdown cuts all of them and closes the port. `StreamUrl` has no `Display` and neither it nor `Route` shows the token in `Debug`; nothing in the server logs. Fuzzed (`stream_request`) |
| The mpv process and its IPC | Our flags overridden, another local process driving mpv, the stream URL leaked through the command line or logs, an orphan player | `player::process`: the binary is the configured path or one `PATH` lookup, canonical, refused when it or its folder is writable by group or others or owned by anyone but root or this user, when a folder above is another user's or writable by others without the sticky bit, when it is setuid or setgid, and below mpv 0.42.0 (`MIN_VERSION`). Started with an argument list, never a shell; environment cleared, then an allowlist (display, base folders, locale, audio sockets, GPU driver selection; never `MPV_HOME`, `LD_*`, proxies or `PATH`). `--config=no` with an empty `--config-dir` unless the user's own configuration is on; scripts (the folder, and the `scripts` list a config file can set, cleared with `--scripts-clr`), ytdl, references, auto profiles, the console, the select menu with its context menu and command palette (it reads the audio device list, which connects to the sound server and writes under `~/.config/pulse` even with no audio output), auto-loaded files, saved positions and watch history off; libavformat held to `mov`, `matroska`, `ass`, `srt` and `webvtt` (`--demuxer-lavf-o=format_whitelist=[...]`, for the file and external tracks: probing could otherwise pick SDP, which opens ports), and every load through `Player` pins the demuxer to the sniffed container (`Demuxers::for_container`) and carries a `force-media-title` that cannot be empty (`FileOptions`, free text quoted in mpv's `%n%` form, all per file); file paths and the fonts folder are checked to be a regular file or a folder outside `/proc`, `/dev` and `/sys` when opened; `--input-ipc-server` empty; every security flag read back with `get_property` before use. IPC over a socketpair whose other end is mpv's standard input (`--input-ipc-client=fd://0`): nothing on disk to connect to; mpv quits when it closes. Writes time out after 2 s. Run folder `$XDG_RUNTIME_DIR/<binary>/player/<random>/`, 0700, removed when mpv stops or exits on its own; an exit whose notice was lost in a flood of events is found by asking the process before it is reused and whenever the worker is idle. Core file limit set to 0 right after the spawn (no dump keeps a stream URL). All blocking work on one worker thread (`MpvPlayer`); callers only queue. Shutdown: `quit`, 2 s, then SIGKILL through our own child handle. Nothing secret on the command line; `OptionName` reads only `options/` and never options that may hold credentials; `Debug` of commands, events and values shows no path, URL, title or tag |
| Tracker token | Theft from disk or logs | Secret Service, never logged; in memory only when there is none, never in a file (ADR 0006) |
| Tracker API responses | Huge bodies, markup or control characters in text, adult works shown by mistake | Bodies capped at 16 MiB (`crates/tracker/src/http.rs`); HTTPS only, redirects never followed. Text fields shown as plain text, never rendered: tags dropped, `script` and `style` dropped with their content, control characters turned into spaces, invisible and bidirectional format characters removed, and input, title, genre and label lengths capped (`crates/tracker/src/text.rs`). Image URLs kept only in a strict `https` form on the adapter's hosts (`crates/tracker/src/image.rs`). Adult works excluded unless the account's own setting says yes; filtered in the query where the tracker supports it (search, Discover), always filtered again in the client, and on Discover again at draw time; adult-only genres hidden (ADR 0009). A season chain, built from relations the tracker answers, takes at most 12 reads, keeps at most 32 prequels and 32 sequels per read, never takes a work twice (cycles end the walk), reads no id the query cannot take, and keeps at most 512 works' reads in memory for the session; it reads no titles or text. Adult works are left out of every chain unless the account's setting says yes, filtered per call from what the cache holds, and a walk that left one out is marked cut (`crates/tracker/src/chain.rs`) |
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
