<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0006: Tracker login and session storage

- **Status:** Accepted. Supersedes the "Tracker" and "Secrets" rows of
  ADR-0002.
- **Date:** 2026-12-17
- **Type:** Two-way door: everything lives behind the `tracker` crate and a
  small secret-store module

## Context

Spike S4 (`docs/spikes/s4.md`) tested logging in to the first tracker and
keeping the session on Linux. Four of its findings change ADR-0002:

1. The token lasts a year, has no refresh token and gives almost full
   access to the account.
2. The tracker's GraphQL schema carries no licence, so we may not commit it.
3. GPUI 0.3.0 implements neither URL-scheme registration nor a usable
   credential store on Linux.
4. Each client allows one redirect URL, and the implicit grant takes no
   `redirect_uri` parameter.

## Criteria

1. A stolen or leaked token is the worst outcome. Never write it in plain
   text, and keep it out of logs and other processes' view.
2. Login works without a client secret, because the app is open source.
3. Nothing in the repository has unclear redistribution terms.
4. Login still works when the browser cannot hand back a `teno://` link.

## Decision

| Topic | Decision |
|---|---|
| Login | OAuth implicit grant. The client's redirect is `teno://auth`, handled by our own `.desktop` registration. |
| CSRF | A one-shot 256-bit `state` is required. If the tracker turns out not to echo it, a redirect without one is accepted only while a login is pending and only after the user confirms the account name. The tracker does echo it, so the fallback was never built: a redirect without `state` is always refused (`crates/tracker/src/login.rs`). The confirmation applies to a pasted bare token in the PIN flow. |
| Fallback | A second client whose redirect is the tracker's PIN page, plus a field that takes either the token or the whole `teno://` address. |
| Handoff | D-Bus activation (`DBusActivatable`), so the URI travels over the session bus rather than in argv. The 0600 Unix socket, with the peer uid checked, remains the `Exec` fallback. |
| Storage | The Secret Service via `oo7`, which is already in GPUI's dependency tree and uses the Secret portal under Flatpak. |
| No secret store | Keep the token in memory for the session and tell the user. There is **no** file fallback. |
| Expiry | Read `exp` from the token to warn 14 days ahead. A 401, or a 400 "Invalid token", means log in again. |
| GraphQL | Hand-written queries with serde, and no committed schema. A scheduled CI job validates the queries against the live schema. |
| Rate limit | A client-side limiter that follows `X-RateLimit-*` and `Retry-After`, with the server's waits capped at one hour. |
| Client id | Not a secret, but kept out of the repository for development. For releases, a constant in the adapter for a client owned by a project account, overridable by an environment variable for forks. |
| Licence check | `cargo deny` checks only the targets we ship (Linux x86_64 and aarch64). Revisit when another OS is added. |

## Alternatives

- **cynic with the committed schema** fails criterion 3. cynic with
  written permission from the tracker stays an option if hand-written
  queries prove hard to maintain.
- **keyring-core** works and was the earlier plan. oo7 does the same, is
  already a dependency, and handles Flatpak.
- **A 0600 file as fallback** fails criterion 1: it would hold a year-long,
  full-access token in plain text.
- **A loopback HTTP redirect** is impossible, because a client allows a
  single fixed URL, and it is unnecessary, because custom schemes are
  accepted.
- **Doing nothing (PIN only)** works everywhere, but makes every login a
  copy and paste.

## Consequences

- Users without a running secret service log in on every start, and are
  told why.
- The PIN fallback needs a second registered client.
- A tracker schema change can break the queries silently between releases.
  The scheduled job catches it.

## What would reopen it

- The tracker adds refresh tokens, PKCE or scopes.
- It licenses its schema.
- GPUI gains URL-scheme or credential support on Linux.
- A distribution we target has no Secret Service and no portal.

## 2026-12-24: the client ids are compiled in

The "Client id" row is now built: the two client id variables
(`ENV_CLIENT_ID` and `ENV_PIN_CLIENT_ID` in the adapter, under
`crates/tracker/src/`), set when building, are read with `option_env!`
and become the build's defaults. A malformed value (not 1 to 32
digits) fails the build. At run time the same variables, or their
deprecated former names (ADR 0036), override the defaults when they hold
a valid id, so development setups and forks keep working. A build
without them has no default, as before.

- The release workflow sets both from repository variables. They are not
  secrets: an id is public in every authorize URL.
- The release uses a new client registered for the release, whose
  redirect is `nimbus://auth`, and a second one for the PIN page. The
  development clients stay in the developers' environments.
