<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0027: PDF volumes: scans taken out as stored, other pages rendered with hayro

- **Status:** Accepted (owner decision, 2026-12-22)
- **Date:** 2026-12-22
- **Type:** Two-way door: PDF reading is one module (`reader::pdf`)
  behind the `PageSource` trait every book format shares; replacing the
  renderer or the parser changes no caller

## Context

Some manga volumes come as PDFs. Nearly all of them are scans: every
page is one full-page image, usually a JPEG, sometimes Flate-compressed
samples, now and then JPEG 2000 or a bilevel JBIG2 or CCITT image. A
few have vector pages (covers, credits, digital-first releases). The
reader so far opens CBZ, EPUB and folders: a source lists pages and
hands over encoded bytes, which the app decodes under the image limits
and caches.

A PDF is untrusted input with more room for abuse than a ZIP: streams
that inflate without end (and the cross-reference and object streams
are inflated while the file opens), images that declare billions of
pixels, deep object graphs, pages that take minutes to draw, and
encryption.

## Criteria

1. Licence compatible with GPL-3.0-or-later (ADR 0005); no C library.
2. Scanned pages reach the screen without loss and without the cost of
   rendering.
3. Everything else still shows: vector pages, and images in formats the
   app does not decode (JPEG 2000, JBIG2, CCITT).
4. One PDF parser in the tree.
5. Bounded memory and time on hostile files, with the bounds ours where
   the library has none.
6. Off the UI thread, within the existing page pipeline and image
   memory budget.

## Alternatives

Checked on crates.io and docs.rs on 2026-12-22.

- **Do nothing.** PDFs stay unreadable and are never selected or
  placed. Fails 2 and 3 for files users have.
- **Extraction only** (lopdf 0.41 or hayro-syntax): fast and lossless
  for scans, but vector pages and JPX/JBIG2/CCITT scans would show
  nothing. Fails 3.
- **Bindings to a C or C++ PDF renderer.** The most complete renderers,
  but native libraries (fails 1), one of the two common ones under the
  AGPL.
- **pdf-render, zenpdf.** Forks of hayro's ideas with fewer users; the
  owner ruled them out.
- **hayro 0.10.0** (MIT OR Apache-2.0; pure Rust; the crate forbids
  unsafe code): a CPU rasteriser on vello_cpu that its author tests
  against over 1500 files from the test suites of two widely used
  open-source PDF readers. Its parser,
  hayro-syntax 0.10.0, is a crate of its own, re-exported by hayro, and
  reads streams, images and page trees, so extraction needs no second
  parser.

## Decision

PDFs are read by **hayro 0.10** (`reader::PdfSource`), as the owner
decided, combining extraction and rendering:

- **Extraction first.** A page whose content does nothing but draw one
  upright image covering the page (state, colour and clip-to-page
  operators allowed), with no mask, soft mask or decode array, is taken
  out through hayro-syntax. A Huffman JPEG (baseline, extended or
  progressive) of gray or RGB, whose frame header matches the image's
  declared size, passes through as stored to the app's decoder. Flate
  or raw samples, 8-bit gray or RGB or 1-bit gray, are handed over as a
  PNG with fast compression. ICC profiles are not applied.
- **Rendering otherwise.** Everything else, JPEG 2000, JBIG2, CCITT,
  CMYK and indexed images included, is rendered by hayro on white,
  without annotations, into a 1600 × 2400 box (scaled up or down to fit,
  the size of a 300 dpi tankobon scan) and handed over as a PNG.
  `PageSource::read_page_at` renders at a size the caller asks for, for
  a sharper zoom; the reader view does not call it yet.
- **No embedded fonts or CMaps.** hayro's default features embed the
  standard 14 fonts (taken from another PDF renderer, BSD-3-Clause) and
  the predefined CJK CMaps (BSD-3-Clause). They are off: text in a font the file does not embed
  is not drawn. Manga text is part of the page images; turning them on
  later is a feature flag and two notice rows.
- **Our bounds around the library**, which has none for decompression
  (`PdfLimits`, defaults): the file at most 1 GiB, read whole into
  memory; at most 5000 pages. Before the library parses anything, every
  stream it could read is found as it would find it, with its own
  reader: the dictionary after every `obj` keyword in the raw bytes
  (inside strings and stream data too), the data where the library
  starts and ends it, and the filters it would apply (`/F` before
  `/Filter`, escaped names, comments). That data is decompressed here
  through its filters (Flate exactly as the library reads it, with its
  zeroed-window retry; LZW with its 4096 entries; RunLength; the ASCII
  filters), counting and keeping nothing the last filter makes; a
  stream whose filters do not start with Flate is also inflated as
  Flate and the larger size counts. A stream whose `/Length` is a
  reference is decoded up to the last `endstream`, as the library may
  take any. At most 256 MiB from any filter of a stream and 4 GiB from
  all filters of the file, at most a million streams; the bytes read
  while checking count against four times the file, so the check stays
  linear. A file is refused when a `stream` keyword follows a
  dictionary that no object explains (the library's repair could read
  it unchecked), or when a stream's filters are a reference, which
  cannot be followed before the file is parsed.
  Before a page renders, every image it can reach (through forms,
  patterns, soft masks, Type 3 glyphs) is held to `ImageLimits` by its
  declared size, and inline images also by their decompressed size,
  looking at no more than 10,000 objects. A render is at most 32 Mpx.
- **Encryption refused.** Any file with an `/Encrypt` key, spelled
  plainly or with `#` escapes as the library reads names, fails as
  `ReaderError::Protected`, even one with an empty user password that
  the library would open: the guard could not see its streams. There is
  no password prompt.
- **Threads.** A render runs on a thread of its own (16 MiB stack),
  at most two per book and four in the whole process (covers open book
  after book, and a stuck render keeps its thread, a core and its book's
  file in memory), and fails the page after 10 s. hayro cannot be
  stopped midway, so a render that timed out keeps its slot until it
  ends. The reader view says which pages it still wants
  (`PageSource::want`); a page left behind while it waits for a slot
  fails as `Cancelled`, which the view has already let go of. Library
  panics fail the page or the open.
- **Integration.** `reader::open` opens a file as a PDF when its first
  kilobyte holds `%PDF-` or its name ends in `.pdf`. The library scanner,
  file selection and placement treat `.pdf` as a readable volume; covers
  come from page 1.

## Consequences

- Twenty-one crates enter the lock file, all under MIT or Apache-2.0
  (pic-scale BSD-3-Clause or Apache-2.0, ab_glyph_rasterizer
  Apache-2.0): hayro's own nine, vello_cpu, vello_common, peniko, color,
  glifo, guillotiere, fearless_simd and its macros, pic-scale, skrifa
  0.49, read-fonts 0.46 and ab_glyph_rasterizer (docs/third-party.md). hayro itself
  forbids unsafe code; its dependencies use unsafe for SIMD (pic-scale,
  fearless_simd) and hayro-interpret turns on hayro-syntax's `unsafe`
  feature, which inflates with zlib-rs (already in the tree through zip).
- Opening a PDF reads it whole and scans it once: 61 ms for a generated
  158 MB volume of 200 JPEG pages in release, and the first page's bytes
  0.2 ms after that. A simple vector page renders and encodes in 11 ms.
- A scan's JPEG is decoded by the same decoder and limits as a CBZ page.
  A rendered page costs one PNG encode and decode more than a direct
  hand-over would; the app's image cache takes encoded bytes only, and
  changing that is the reader view's to decide.
- The `pdf` fuzz target runs the guard, the parser, extraction and
  rendering under small limits.
- What the library decodes inside image filters (JPX, JBIG2, CCITT) is
  bounded only by the declared image size and the library's own checks.
- Open: the library builds the whole page list while it opens the
  file, before the page limit can be checked, and nothing bounds it. Page
  tree nodes that share one array of direct page dictionaries multiply
  them: a generated 270 KB file made a million pages, about 620 MB, and a
  few megabytes would exhaust memory. Closing this needs a limit in
  hayro-syntax's page-tree walk (upstream, or a patched copy) or opening
  PDFs in a separate process with a memory limit; both are decisions of
  their own. Closed on 2026-12-22 by a patched copy: see
  "Implementation note".
- Memory per open is the file (at most 1 GiB) plus the object streams
  the library decodes and keeps (within the guard's 4 GiB), and cover
  thumbnails open up to four books at once.

## Implementation note

- 2026-12-22, page-tree limit (`vendor/hayro-syntax/TENO-PATCH.md`):
  the open High above is fixed. hayro-syntax 0.10.0 is vendored and
  patched, as librqbit-tracker-comms is (ADR 0029), rather than opening
  PDFs in a child process with a memory limit, which would need its own
  protocol for pages. The walk that lists pages while the file opens
  takes `PageLimits` (`Pdf::new_with_limits`): it fails once it would
  keep more than `PdfLimits::max_pages` pages, enter more than 100,000
  `/Pages` nodes or look at more than 1,000,000 `/Kids` entries, each
  time a shared array is walked counting again; the search for pages
  in a file without a usable page tree stops at the page limit too, and
  a walk that fails on a limit does not fall back to it. Without limits
  passed, the library's defaults (5,000 pages) apply. Too many pages is
  `ReaderError::TooManyPages`, a tree too large `MalformedPdf`. A
  generated 3 KB file of ten levels of ten shared kids (ten billion
  pages listed upstream) is refused in under 0.1 s, and a 256 MiB object
  stream of `<<>>` at the page limit; the memory left is the file and
  the object stream the library decodes, as above. hayro-syntax is
  built optimised in debug builds too (it skips every element of an
  array it reads). Offering the limit upstream waits for the owner.

- 2026-12-22 (`m2/polish-c`): the reader view now calls `read_page_at`.
  `PageSource::renders_page` says, from what the last read found, whether
  a page was rendered; only such pages are rendered again. Once the zoom
  has rested 200 ms with a page drawn more than a tenth larger than its
  pixels on the device, it is rendered at that size rounded up to a
  half-octave bucket over its base size, within the texture limit on each
  side and 32 Mpx in all, through the image cache under a key per
  bucket (`crates/app/src/reader_view/sharp.rs`). The base image stays
  laid out and drawn until the sharper one is ready. A bucket replaced
  before its render starts is dropped from the cache's queue; one that
  has started ends, its result not kept; a page left behind is dropped
  through `want` as before. The render holds one of the cache's two page
  decode slots while it runs.
- 2026-12-22 (`m2/polish-c` review): one sharper render is in flight per
  reader at a time, so the pages themselves always keep one of the
  cache's two page decode slots and one of the book's two renders; one
  that has started runs to its end (hayro cannot be stopped) and the
  next waits for it, instead of a second starting beside it. A page
  whose sharper render failed, as one too heavy to render at up to
  32 Mpx within the 10 s limit, is not asked again at any bucket until
  it is read again (retry) or left behind: each try would hold a render
  thread as long, and past the limit, until hayro ends.

## What would reopen it

A hayro release with decompression limits or cancellation of its own
(the guard or the slot rule could go), users with protected PDFs, text
pages in volumes users read, or the reader view moving to decoded
pixels from sources.
