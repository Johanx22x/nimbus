<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0018: Feeds are URL templates the user adds

- **Status:** Accepted
- **Date:** 2026-12-18
- **Type:** Two-way door for the file format (versioned, migratable);
  one-way door for "no presets", which ADR 0004 already fixed

## Context

ADR 0004 says the app ships no sources and users add "RSS and Torznab
URL templates, stored in their local configuration". M2 needs the exact
shape: which formats, which placeholders, where a feed is stored, and
where its API key goes. The parser and its library are decided in
ADR 0017; this ADR is about what a feed is.

## Criteria

1. Nothing in the repository names or suggests a feed (ADR 0004).
2. Any search endpoint that answers in a standard format works, with no
   per-site code.
3. API keys are secrets: never in a plain file, a log, or the UI.
4. A broken or hand-edited file never loses the user's feeds.
5. Feeds can be backed up or moved without moving the library.

## Alternatives

- **Formats:** RSS 2.0 only; RSS 2.0 + Atom 1.0; those plus Torznab
  (an RSS 2.0 profile with `torznab:attr` elements and a `t=caps`
  endpoint); also JSON Feed. Torznab is what local indexer proxies
  speak, and it gives seeders, peers, size, info hash and magnet as
  attributes. JSON Feed has no torrent fields and is rare for this use.
- **How a query reaches the feed:** a fixed URL with client-side
  filtering only; a URL template with placeholders; a per-feed script
  (that is M5's provider model, and fails 2's "no per-site code").
- **Storage:** in `settings.toml`; in the library database; a separate
  `feeds.toml`.
- **API key:** in the URL as typed; in `feeds.toml`; in the keyring.
- **Doing nothing:** no M2.

## Decision

- **Formats:** RSS 2.0, Atom 1.0 and Torznab. Torznab capabilities are
  read with `t=caps`, so search modes and categories come from the
  indexer, never from the app.
- **Templates:** a feed is a URL with placeholders: `{query}`,
  `{season}`, `{episode}`, `{category}`, `{apikey}`. Values are
  percent-encoded when the URL is built; a placeholder in the host or
  scheme is refused; unknown placeholders are refused when the feed is
  saved; `{{` and `}}` are literal braces. A template without `{query}`
  is a plain feed: its items are filtered on the client. A host may be
  an internationalised name, checked in its punycode form.
- **Storage:** `$XDG_CONFIG_HOME/teno/feeds.toml`, mode 0600 (its folder
  0700 when the app creates it), with a
  `version` key; written to a new temporary file with a random name
  (created exclusively, never through a link), synced, renamed, and the
  folder synced. Just before the rename the file is read again: if its
  size, modification time or content hash changed since it was loaded,
  nothing is written and the caller reloads and redoes the edit. Fields
  this build does not know, in the file or in a feed, are kept on save.
  A file that does not parse is kept untouched and the Feeds screen
  says so.
- **Keys:** in the Secret Service through oo7, one item per feed, with
  the attributes `application` (the app id, ADR 0003), `kind =
  feed-api-key` and `feed = <the feed's random id>`, labelled
  "<product> feed key: <feed name>". The template holds `{apikey}`,
  never the key; a template that gives a key parameter (`apikey`,
  `api_key`, `api-key`, `passkey`) a literal value is refused. The
  expanded URL lives only in memory, and every log line, error or
  displayed URL has the key redacted in every form a URL gives it: raw,
  percent-encoded in either case, form-encoded, or any mix of these. A
  key is 1 to 256 bytes, the feed fetcher's limit, and the same type
  (`sources::template::ApiKey`). The keyring access is the tracker
  token's own item store (`tracker::secret`), with these attributes. Deleting
  a feed deletes its key first; if the keyring cannot be reached, the
  feed is kept so no key is left behind under an id nothing uses.
- **No secret service:** keys stay in memory for the session only, as
  the tracker token does (ADR 0006), and the Feeds screen says so; the
  user enters them again on the next start. No file fallback: a key is
  never written in plain text, in `feeds.toml` or anywhere else.
  Rejected: a 0600 key file (a plain-text secret on disk), and the key
  inside the URL in `feeds.toml` (the same, and easy to share by
  mistake).
- **No presets, no examples with real hosts.** Help text and tests use
  `.example` and `.test` hosts (RFC 2606).
- **Transport:** HTTPS, plus plain HTTP only to this machine or a
  local network, as `domain::net` decides for every crate: loopback,
  RFC 1918, link-local and IPv6 unique local addresses, the shared
  address space of RFC 6598 (`100.64.0.0/10`, where Tailscale puts its
  nodes), `localhost`, single-label names and local zones (`.local`,
  `.lan`, `.internal`, `.home.arpa`). Numeric hosts that are not plain
  addresses (`127.1`, `0x7f.0.0.1`) are refused. Indexer proxies on the user's own machine or LAN usually
  answer without TLS. The feed editor warns that anyone on that network
  can read the requests, key included. Other host names are not
  accepted over plain HTTP, since where they lead is only known once
  they resolve; the fetcher checks the address it connects to, and any
  redirect, against the same rule. Rejected: HTTPS only (local proxies
  unusable), and any plain HTTP (keys in clear over the internet).
- **The file's own rules:** at most 100 feeds; names cleaned of control
  and invisible characters and cut to 80 characters; categories only on
  Torznab feeds, at most 64. A feed whose checks fail is left out and
  reported, and the others load; a file from a newer version loads no
  feed. Either way the file is not overwritten until the user fixes it
  by hand.

## Consequences

- The first-run and empty states explain that feeds are added by the
  user; there is nothing to pick from.
- A site with a non-standard search page cannot be used until M5's
  providers. That is intended.
- Keys survive a reinstall only if the keyring does.
- Without a keyring, feeds that need a key ask for it on every start.
- A local indexer reached by a LAN host name must be written by its
  address instead.

## What would reopen it

- A widely used standard search format other than these.
- ADR 0004 being reopened.

## Implementation notes

- 2026-12-21: plain HTTP is accepted for `localhost`, single-label
  names (`nas`) and names under the local zones listed above, as
  `domain::net::is_local_host` decides. The consequence "a local indexer
  reached by a LAN host name must be written by its address" applies
  only to names outside those zones, such as one under the user's own
  domain. Over HTTPS any public name works, and the fetcher still checks
  every address it resolves to.
- 2026-12-21: the feed editor (Settings → Feeds) checks a template as
  it is typed (`crates/app/src/feeds/template.rs`), and "Test" runs one
  query, typed by the user, through the same fetcher a search uses; a
  Torznab feed's test also reads `t=caps` for its categories.
- 2026-12-22 (M3): each feed has a `media` list, `manga`, `anime` or
  both, never empty. A feed of a file written before M3 has none and
  reads as `["manga"]`, how it was used; the next save writes it. A
  media value this build does not know is kept and written back; a feed
  left with no known media is reported like any other failed check.
  Searches use only the enabled feeds whose media includes the work's
  kind (`FeedsService::searchable`).
- 2026-12-23: the client-side filter of a template without `{query}`
  compares words as the title matcher spells them
  (`parser::matching::romanise`: case, width, accents and punctuation
  folded, long vowels read as one), and a hyphen inside a word both
  splits it and is dropped, so `Kyo-hen` meets `Kyouhen`. The plain
  lowercase word match left such items out. `sources` now depends on
  `parser` for it; copying the folding into `sources` was rejected, as
  two spellings of one rule would drift. Find episodes shows, per feed,
  what an answer left out (query words, link rules, items with no title
  or link, the item cap) as a badge with the reasons in its tooltip.
