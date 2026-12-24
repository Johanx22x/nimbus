# hayro-syntax 0.10.0, as patched for Nimbus

This folder is `hayro-syntax` 0.10.0 as published on crates.io
(upstream commit `3edadef18b22fa36c9e836306beac99282fa1ff7`, path
`hayro-syntax`, per `.cargo_vcs_info.json`), Apache-2.0 OR MIT (licence
files `LICENSE-APACHE` and `LICENSE-MIT`, kept as shipped), with the
changes below. Both workspaces use it through `[patch.crates-io]`
(`Cargo.toml`, `fuzz/Cargo.toml`); hayro and hayro-interpret take it by
its crates.io name, so `cargo tree -i hayro-syntax` shows this path as
the only copy. Why: ADR 0027, "Implementation note". Nimbus's side:
`crates/reader/src/pdf/mod.rs` (`PdfSource::from_bytes`).

## Why

`Pdf::new` builds the whole page list while it opens the file, before a
caller can count the pages, and nothing bounds the walk. Page-tree nodes
are deduplicated only when they are references, so direct `/Pages`
dictionaries that all point at one shared `/Kids` array multiply: a
270 KB file made a million pages (about 620 MB in 6 s), and one 256 MiB
object stream holding an array of `<<>>` made about 64 million.

## Changes

1. **`src/page.rs`**:
   - New public `PageLimits { max_pages, max_nodes, max_kids }`, with a
     `Default` of 5,000 pages, 100,000 nodes and 1,000,000 kids.
   - `resolve_pages` (the page-tree walk) takes the limits and counts
     every `/Kids` entry it looks at (each time an array is walked, so a
     shared array counts again), every `/Type /Pages` node it enters and
     every page it keeps. Past `max_kids` or `max_nodes` it returns
     `LoadPdfError::PageTreeTooLarge`; before keeping page
     `max_pages + 1` it returns `LoadPdfError::TooManyPages`. It returns
     `Result<Option<()>, _>`; `Ok(None)` is upstream's `None`.
   - `Pages::new` and `Pages::new_brute_force` take the limits and return
     `Result<Option<Self>, LoadPdfError>`; the brute-force search (used
     when there is no usable page tree) stops at `max_pages` too.
   - `cached::CachedPages::new` takes the limits and returns
     `Result<Self, LoadPdfError>`. A walk that fails on a limit fails the
     open: it does not fall back to the brute-force search. Otherwise the
     fallback is as upstream, and no pages at all is still `Invalid`.
2. **`src/pdf.rs`**:
   - `LoadPdfError` gains `TooManyPages` and `PageTreeTooLarge` (with
     `Display` and `source`). No crate of hayro's matches on it outside
     tests.
   - New `Pdf::new_with_limits(data, limits)`. `new` and
     `new_with_password` keep their signatures and use
     `PageLimits::default()`: a caller that passes nothing still fails
     closed. The body of `new_with_password` moved unchanged into a
     private `load`.
3. A note at the top of each changed file says it was modified.

Nothing else changed. What a page costs once listed, rendering, and
decoding are upstream's. The brute-force search still looks at every
object of the file (bounded by the file's size), and an object stream is
still held decoded while the file is open (bounded by the reader's
stream guard).

Nimbus passes `PdfLimits::max_pages` as `max_pages` and keeps the default
node and kid limits; `TooManyPages` becomes `ReaderError::TooManyPages`
(count one past the limit) and `PageTreeTooLarge` becomes
`ReaderError::MalformedPdf`.

**Left out of the copy**: the registry's `Cargo.lock` and `.cargo-ok`.
The crate's own tests are not run from here (the folder is excluded from
the workspace, and they read PDFs from upstream's repository, which the
crate does not ship). Nimbus's tests are in `crates/reader/tests/pdf.rs`.

## Upgrading hayro

1. Bump `hayro` in `crates/reader/Cargo.toml`, then check whether the
   new hayro-syntax bounds the page-tree walk itself or lets a caller do
   so (search `src/page.rs` for the walk, `resolve_pages` in 0.10.0). If
   it does, use that, and delete this folder, the `[patch.crates-io]`
   entries, the `[profile.dev.package.hayro-syntax]` table if no longer
   wanted, and the REUSE.toml annotation.
2. Otherwise, fetch the new crate into the registry (`cargo fetch`), and
   copy `~/.cargo/registry/src/*/hayro-syntax-<version>/` over this
   folder, minus the files listed under "Left out", in a commit of its
   own with no other change, as the first vendoring commit did. Check
   the licence files are still `LICENSE-APACHE` and `LICENSE-MIT` and
   the REUSE.toml annotation still matches.
3. Re-apply changes 1 to 3 in a second commit, and update the version
   and commit above. Keep the diff to those changes. Check that nothing
   new builds a page list or walks the page tree outside `resolve_pages`
   (`grep -rn "Pages::new\|KIDS" src/`).
4. Check `cargo tree -i hayro-syntax` (and in `fuzz/`) shows only the
   path copy: a version mismatch with hayro-interpret's requirement
   leaves the registry copy in, unpatched, and `cargo` only warns.
5. Run the gates; the tests
   `page_tree_nodes_sharing_one_array_are_refused_before_they_multiply`,
   `an_object_stream_of_empty_dictionaries_is_refused_at_the_page_limit`
   and `pages_found_without_a_page_tree_are_limited_too` cover the patch,
   and the `pdf` fuzz target runs it.
