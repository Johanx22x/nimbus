<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0017: Read feeds with quick-xml and our own mapping

- **Status:** Accepted by the maintainer's delegation, 2026-12-22, as
  built and in use in M2
- **Date:** 2026-12-18
- **Type:** Two-way door: the parser is one module (`sources::feed`)
  behind a neutral `Feed` and `FeedItem`; swapping the XML layer changes
  no caller

## Context

M2 reads the feeds users add (ADR 0004): RSS 2.0, Atom 1.0 and Torznab,
which is RSS 2.0 with `attr` extension elements for size, seeders,
peers, info hash, magnet link, categories and volume factors. Every
document comes from a server the project does not know, so it is
untrusted input: it may be huge, deeply nested, declare entities that
expand without end (billion laughs) or point at local files (XXE), or
just be sloppy (bad dates, lone ampersands, unclosed tags). The parser
must never panic, must stay within set bounds, and must read what it
can from a sloppy feed.

## Criteria

1. Licence compatible with GPL-3.0-or-later (ADR 0005).
2. No DTD processing and no entity expansion beyond the five predefined
   entities and character references, by construction rather than by a
   setting someone can flip.
3. Torznab attributes, and the common extension elements for sizes,
   peers and info hashes in any namespace, are reachable.
4. Bounds on document size, item count, field length and nesting that
   apply while reading, not after building a tree.
5. Maintained, widely used, and few new crates in the tree.
6. Fast enough that a feed of a few thousand items is not noticed.

## Alternatives

Checked on crates.io and docs.rs on 2026-12-18.

- **Do nothing / hand-written XML tokenizer.** No dependency, but XML
  tokenizing (CDATA, comments, declarations, references, attribute
  quoting) is exactly the code that hides parser bugs. Fails 5 in
  spirit: more code of ours on the riskiest input.
- **feed-rs 3.1.0** (MIT; updated 2026-11): reads RSS 0.9x to 2.0, Atom
  and JSON Feed into one model. Its `Entry` has no field for unknown
  namespaced elements (only Media RSS), so Torznab attributes are lost
  (fails 3), and it brings regex, uuid, mediatype, siphasher, serde_json
  and jiff 1 while the tree has jiff 0.2 (fails 5). No item or field
  bounds (fails 4). Built on quick-xml itself.
- **rss 2.1.2** (MIT OR Apache-2.0; updated 2026-09): RSS only, with an
  extension map per item that would expose `torznab:attr`. Atom needs a
  second crate (atom_syndication) and a second mapping; no bounds
  (fails 4). Also built on quick-xml.
- **roxmltree 0.21.3** (MIT OR Apache-2.0; updated 2026-12; already in
  the tree through GPUI's font stack): a read-only DOM with a `nodes_limit`
  and DTDs refused by default (`allow_dtd: false`). Safe, but it builds
  the whole tree before any bound on items or fields applies, a DTD is
  one option away from being accepted, and refusing every `<!DOCTYPE>`
  rejects old feeds that carry a harmless one.
- **xml-rs 1.0.0** (MIT; updated 2026-08): a pull parser like
  quick-xml, new to the tree, with nothing this use needs that
  quick-xml lacks.
- **quick-xml 0.42.0** (MIT; updated 2026-08; about 230 million
  downloads; already in the tree for the `reader` crate, same version):
  a streaming pull parser. It never reads the DTD: `<!DOCTYPE …>` is one
  inert event, and every `&name;` reaches the caller as a separate
  reference event, so expansion is whatever the caller does. Elements
  are matched by local name whatever the prefix. Zero-copy over a
  `&str`.

## Decision

`sources::feed` reads with **quick-xml 0.42** and maps elements to
`FeedItem` itself. No new crate enters the tree: quick-xml, jiff (dates,
RFC 2822 and RFC 3339), url, thiserror and zeroize are all there
already.

- **No DTD, no expansion.** `<!DOCTYPE>` is skipped. References resolve
  only to the five predefined entities and character references; any
  other is dropped. External entities are never fetched, since nothing
  reads a declaration (fixtures: `billion-laughs.xml`,
  `external-entity.xml`).
- **Bounds while reading** (`sources::Limits`, defaults): document
  8 MiB, refused before parsing; 2000 items, the rest dropped and the
  feed marked truncated; text fields 4 KiB, cut on a character boundary,
  with nothing past the cut buffered; 32 levels of nesting, deeper is
  refused; 32 extra Torznab attributes per item.
- **Tolerant.** Lone ampersands and mismatched end tags are accepted; a
  syntax error after the root returns the items read so far, marked
  incomplete; a field that does not validate (non-`http(s)` link,
  malformed magnet or info hash, size or date that does not parse) is
  left empty instead of failing the item.
- **Torznab** `attr` elements and extension elements (`size`,
  `seeders`, `leechers`, `peers`, `infoHash`, `magnetURI`) are matched by
  local name, so the namespace prefix a feed picks does not matter.
  Link and magnet candidates are capped at eight per item; the first
  `magneturl` attribute is kept apart as the preferred magnet.
- **Shared types.** Info hashes and magnet links are the `domain` crate's
  (`domain::download::InfoHash`, `domain::magnet::Magnet`), the same ones
  the torrent crate checks .torrent files and magnets with; there is one
  magnet parser. Magnets keep only their hashes, display name and
  trackers, and trackers on this machine or the local network are
  dropped.
- **Clean text.** Every text field goes through
  `domain::text::single_line`: control characters become spaces and
  invisible ones (bidi controls, zero-width characters, Hangul fillers,
  tag characters) are removed, also after HTML in a title is stripped.
- **URL templates.** `{apikey}` is accepted only in the query; a value
  that would make a `.` or `..` path segment is refused, so values never
  change the path; `Debug` never shows the query or a value placed in
  the path. The key and expanded URLs are kept in wiped buffers; the
  `template` module lists the copies that cannot be wiped.
- Decoding: UTF-8 and UTF-16 with a byte-order mark exactly; a
  declaration naming ISO-8859-1 or Windows-1252 is read as Latin-1;
  anything else as UTF-8 with replacement characters.

## Consequences

- Our mapping is ours to test: fixtures per format, property tests that
  generate feeds and arbitrary bytes, a hostile corpus, and the `feed`
  and `url_template` fuzz targets.
- The `reader` and `sources` crates share one quick-xml version; a
  breaking release is one upgrade for both.
- RSS 1.0 (RDF) items are read as RSS; JSON Feed is not read. Neither
  is a format Torznab or the usual release feeds use.
- Windows-1252 bytes 0x80 to 0x9F come out as Latin-1 control
  characters, not the punctuation they stand for.

## What would reopen it

A feed format users need that the mapping cannot reach, a quick-xml
release that starts processing DTDs, or a maintained feed crate that
exposes extension elements and enforces bounds while reading.
