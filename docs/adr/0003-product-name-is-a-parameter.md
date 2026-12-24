<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0003: Keep the product name in one place

- **Status:** Accepted
- **Date:** 2026-12-17
- **Type:** Two-way door, by design

## Context

"Teno" was picked as the name, but it may change. A name spread through
crate names, paths and strings makes that change expensive.

## Decision

- The name lives in `crates/domain/src/product.rs` (`NAME`, `BINARY`,
  `APP_ID`, `URI_SCHEME`). Code reads it from there.
- The only other place in code is the `[[bin]] name` in
  `crates/app/Cargo.toml`. A test fails if the two disagree, and another if
  the constants disagree with each other.
- Crates have functional names (`domain`, `storage`, …), not product names.
- No crate is published to crates.io (`publish = false`).

## Rename checklist

1. Update `product.rs` and the `[[bin]] name`. The tests show anything missed.
2. Search the docs, README and SPDX copyright lines for the old name.
3. Rename the GitHub repository. GitHub redirects the old URLs.
4. Register the new URI scheme with the tracker's OAuth client.
5. Migrate user data: on first start, move the old XDG folders to the new
   ones if the new ones do not exist yet.

## What would reopen it

A dependency or a platform requires the name somewhere this design cannot
reach, for example a store listing.
