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

Nimbus is in beta. Only the latest beta release is supported, and fixes
go into the next one; there are no backports to older betas.

| Version | Supported |
|---|---|
| Latest `0.1.0-beta.N` | Yes |
| Older betas | No |
| `master` | Yes, for reports against the code |

## Scope

Nimbus handles untrusted input: torrent metadata and peers, feed documents,
archives, images, PDF files, video files and subtitles. It also runs a
local stream server, runs mpv and the player helper in a sandbox, and
stores a tracker token and feed API keys. In scope:

- anything that lets that input read, write or run something it should
  not, or crash or hang the app;
- a way out of the player's sandbox, or past its limits;
- the stream server answering anything but the player on this machine;
- a token or key leaking into a file, a log or the network;
- the release artifacts not matching the published checksums or
  attestations.

Out of scope: bugs in mpv, libmpv, the kernel or other system components
themselves (report those upstream), and the content of feeds or torrents
a user adds. The controls
the project applies are listed under "Security baseline" in
[docs/process.md](docs/process.md).
