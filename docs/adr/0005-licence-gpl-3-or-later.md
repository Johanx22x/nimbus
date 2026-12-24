<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0005: License the code under GPL-3.0-or-later

- **Status:** Accepted
- **Date:** 2026-12-17
- **Type:** One-way door. Relicensing would need the agreement of every
  contributor.

## Context

The project is open source and public, and should stay as open as
possible. Its planned dependencies are all permissive or MPL-2.0, and the
embedded player would link libmpv, which distributions build as GPL.

## Criteria

1. Derivatives must stay open source.
2. The licence must be compatible with every planned dependency, libmpv
   included.
3. It must be OSI-approved and well understood.

## Alternatives

- **GPL-3.0-or-later:** meets 1, 2 and 3. Proprietary forks are not
  possible; selling is still allowed.
- **MIT OR Apache-2.0:** the Rust norm, with the widest reuse. Fails 1, since
  closed forks are allowed.
- **MPL-2.0:** copyleft per file only. Meets 1 only partly.
- **Doing nothing:** no licence means all rights are reserved, so the
  project would not be open source at all.

## Decision

GPL-3.0-or-later. Contributions come in under the Developer Certificate of
Origin, with no CLA. Every file carries an SPDX header, and `reuse lint`
checks that in CI. `deny.toml` allows only GPL-compatible dependency
licences.

## Consequences

- Linking the distribution's libmpv is allowed.
- Code under incompatible licences, such as GPL-2.0-only or AGPL, cannot
  come in.

## What would reopen it

A dependency we need that is incompatible with the GPL, or a decision to
change the project's goals.
