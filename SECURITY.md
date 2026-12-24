<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Security policy

## Reporting a vulnerability

Report privately through GitHub: **Security → Report a vulnerability** on
this repository. Do not open a public issue.

Include what you found, how to reproduce it and its impact. You will get an
answer within seven days. Fixes are released before the details are made
public.

## Supported versions

Nimbus is pre-alpha. Only the latest `master` is supported.

## Scope

Nimbus handles untrusted input: torrent metadata and peers, feed documents,
archives, images and subtitles. It also runs a local stream server and
stores a tracker token. Issues in any of these are in scope. The controls
the project applies are listed under "Security baseline" in
[docs/process.md](docs/process.md).
