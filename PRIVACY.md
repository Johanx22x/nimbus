<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Privacy

Nimbus runs on your computer. It has no account of its own, no server of
its own, no telemetry, no crash reporting and no update check. This page
lists everything that leaves your computer, and when.

## Your list tracker

When you sign in, browse the catalogue or the airing schedule, open a
work's page or sync progress, Nimbus talks to your list tracker's API
over HTTPS. The tracker sees:

- your IP address;
- your sign-in token, once you are signed in, and so your account;
- what you ask for: your lists, searches, works and schedules;
- the changes you make: progress, status and the other list fields you
  edit;
- a `User-Agent` with Nimbus's name, version and the address of its
  source repository.

Covers, banners and trailer stills are downloaded only from the
tracker's own image host, with a `User-Agent` of Nimbus's name and
version and no cookies.

**Sign in** opens your web browser on the tracker's login page; what the
browser sends there is between you, the browser and the tracker. A
trailer opens in your browser only when you click it.

## Feeds you add

Nimbus contacts a feed only when you search it, test it, or press
**Play** or start the next episode and Nimbus looks for a release. The
feed's server sees your IP address, the URL you configured with the
search text filled in (usually a work's title), and its API key if you
gave one. Torrent files are downloaded from the links the feed returns.
These requests carry a `User-Agent` of Nimbus's name and version only,
and no cookies.

A feed marked as being on the internet reaches only internet addresses;
one marked as local reaches only your computer and local network.

## BitTorrent

When you download or stream, Nimbus joins the torrent's swarm. Other
peers, and the torrent's trackers, see your IP address and which torrent
you are downloading; peers also see which pieces you have, and receive
pieces from you while the torrent runs and seeds.

The defaults, in **Settings → Network and downloads**:

| Setting | Default |
|---|---|
| Ask the torrents' trackers for peers | On |
| DHT | Off |
| Peers on the local network | Off |
| Incoming connections (a listening port) | Off |
| UPnP port mapping on your router | Off; only possible with a listening port |
| Local service discovery | Always off |

With DHT on, the nodes of the DHT network also see your IP address and
the torrents you look up. A torrent marked private is kept off the DHT
and announced only to its own tracker, once Nimbus knows it is private:
a magnet link does not say so, so with DHT on, its metadata may be
looked up there first.

## On your computer only

- **The stream server** that hands an episode to mpv while it downloads
  listens on `127.0.0.1` only, so nothing outside your computer can
  connect to it.
- **mpv** runs in a sandbox, with its own online features off (no
  online video helper, no references to other hosts inside a file). Its
  TCP connections are limited to Nimbus's stream server.
- **Your sign-in token and feed API keys** are stored in your system's
  Secret Service keyring, never in a file. Without a keyring, they are
  kept in memory until Nimbus closes.
- **Logs** are written to your terminal and to
  `$XDG_STATE_HOME/nimbus/logs`. They are not sent anywhere. The network
  clients' wire traces and the download engine's own messages are left
  out, whatever logging level you choose.
- **Your library, settings, caches and history** stay in the folders
  listed in the [README](README.md#where-your-data-lives).

If you report a bug, you choose what to include. Read the log lines you
attach first and remove anything you do not want to share.
