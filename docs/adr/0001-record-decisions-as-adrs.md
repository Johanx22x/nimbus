<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0001: Record lasting decisions as ADRs

- **Status:** Accepted
- **Date:** 2026-12-17
- **Type:** Two-way door

## Context

Decisions on the stack, the licence and the rules of the repository were
taken before any code existed. Without a written reason, they look arbitrary
six months later and get undone by accident.

## Decision

Lasting, cross-cutting decisions are written as ADRs in `docs/adr/`,
numbered in sequence and never reused. One page each: context, criteria,
alternatives (always including doing nothing), decision, consequences, and
what would reopen it.

An accepted ADR is not edited; a new ADR supersedes it, and both link to
each other. Local decisions live in a comment next to the code instead.

## What would reopen it

The ADRs stop being read in review.
