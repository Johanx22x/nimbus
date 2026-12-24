<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0029: HTTP trackers go through our own client, by a patched librqbit crate

- **Status:** Accepted; the maintainer chose to patch librqbit
  ourselves, 2026-12-22
- **Date:** 2026-12-22
- **Type:** Two-way door: the patch is a vendored copy of one crate with
  a small diff, and goes away when upstream offers a hook

## Context

The M2 engine review (docs/spikes/s3.md, "Known limitations") found
that librqbit 9.1.0's HTTP tracker client, a reqwest client it builds
in `Session::new_with_opts`, has no timeout and no size cap, follows
redirects to any address (the LAN and loopback included), reads the
proxy variables from the environment and resolves tracker names with
no check; UDP tracker names are not checked either. A tracker comes
from a .torrent or a magnet link of a public feed, so a hostile one
could make the engine send requests into the user's network (SSRF) or
hang an announce forever. Our URL check (`domain::magnet::check_tracker`)
sees only what the URL says, not where its name or a redirect leads.

Neither `SessionOptions` nor `TrackerComms::start` lets a caller supply
the client or a hook; there is no API to hand peers to a running
torrent, so we cannot announce ourselves next to librqbit either.

## Criteria

1. Every limit holds: timeout, size cap, no redirects into the LAN, no
   environment proxy, LAN targets only when the user allows LAN peers.
2. The least code of librqbit's that we maintain.
3. HTTP trackers keep working; a magnet link with only HTTP trackers
   still finds peers.
4. Each session's own LAN setting applies, with several sessions in one
   process (the tests run many).

## Alternatives

- **Do nothing**, keeping the limits documented. Fails 1.
- **A configuration hook librqbit already has.** There is none: the
  only HTTP option is `connect.proxy_url`, a SOCKS proxy for all
  traffic.
- **Drop HTTP trackers** (strip them before the engine sees a torrent).
  Meets 1 and 2, fails 3: a torrent whose trackers are all HTTP would
  find no peers, the DHT being off by default.
- **Patch librqbit itself** so `SessionOptions` takes a client. Meets
  1 and 3, but vendors the largest crate of the engine.
- **Patch only librqbit-tracker-comms** (chosen): a vendored copy, used
  through `[patch.crates-io]`, where the HTTP request and the UDP
  resolution call hooks the app installs: about 30 changed lines in a
  1,200-line crate and a 46-line hooks module; our client and rules
  live in our own code.

## Decision

`vendor/librqbit-tracker-comms` is the 9.1.0 crate with the changes in
its `TENO-PATCH.md`: a process-wide `TrackerHooks` (`announce` and
`udp_target_allowed`, both keyed by the session's peer id), installed
once, failing closed when absent; and an HTTP announce interval of at
least 60 s. `crates/torrent/src/trackers.rs` implements the hooks: each
session gets a peer id from us and registers its LAN rule under it; an
announce goes through a reqwest client with no proxy, no redirects, 15 s
in all, a 2 MiB cap and a resolver that keeps only public addresses
unless LAN peers are allowed. The user agent stays librqbit's
`rqbit 9.1.0`: the peer id prefix in the same request already says it.

## Consequences

- Upgrading librqbit means re-applying the patch, per `TENO-PATCH.md`;
  the swarm test through a fake HTTP tracker and the unit tests in
  `trackers.rs` say whether it still works.
- The vendored crate is Apache-2.0 code in our tree, annotated in
  `REUSE.toml` and listed in docs/third-party.md.
- The hooks are global state in the process; the peer id key keeps
  sessions apart, and a dropped session's rules go with it.

## What would reopen it

Upstream accepting a way to supply the HTTP client or tracker hooks;
or the patch growing beyond the HTTP request and address checks.
