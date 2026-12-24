<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Feeds and downloads

Nimbus can download manga volumes and anime episodes over BitTorrent
from feeds that you add. Playing and streaming anime is in
[Playing and streaming episodes](playing-and-streaming.md). It ships no feeds, suggests none and has no built-in sources
(ADR 0004). You choose where releases come from, and you are
responsible for having the right to download what you pick.

The addresses on this page are made up. `feeds.example` is not a
real site.

## Add a feed

Open **Settings → Feeds** and choose **Add feed**.

- **Name**: your own label for the feed.
- **Type**: RSS, Atom or Torznab.
- **Address**: the feed's URL, written as a template (see below).
- **Media**: Manga, Anime or both. A search for a manga volume uses
  only the feeds marked Manga, and a search for anime episodes only
  those marked Anime. At least one stays on; feeds added before this
  choice existed are marked Manga.
- **API key**: only if the feed needs one.
- **Categories**: Torznab only. Nimbus reads the categories from the
  indexer and lets you pick. It never presets any.
- **Use in searches**: turn a feed off without deleting it.

**Test** runs one search with text you type and shows the first few
items, or the reason it failed. Removing a feed also removes its key.

### Address templates

The address is a URL with placeholders that Nimbus fills in for each
search:

| Placeholder | Filled with |
|---|---|
| `{query}` | The search text |
| `{season}` | A season number, empty for manga |
| `{episode}` | An episode number, empty for manga |
| `{category}` | The categories you picked, comma separated (Torznab only) |
| `{apikey}` | The feed's API key, from the keyring |

Nimbus escapes every value, so a value cannot add a parameter or change
where the request goes. Placeholders go in the path or the query, never
in the host, and `{apikey}` goes in the query only. Write `{{` and `}}`
for literal braces. An unknown placeholder is refused.

Examples:

```text
https://feeds.example/rss?q={query}
https://feeds.example/api?t=search&q={query}&cat={category}&apikey={apikey}
```

A template without `{query}` is a plain feed. Nimbus fetches it as it is
and keeps the items whose titles hold every word of your search.

Never type the key into the address. Put it in the **API key** field and
write `{apikey}` where it goes. An address that already holds a key (for
example `apikey=` followed by a value) is refused.

### Local feeds and plain http

Addresses must use `https://`, unless the feed runs on this computer or
your local network: `localhost`, a private address such as
`192.168.1.20`, a single-word name such as `nas`, or a name under
`.local`, `.lan`, `.internal` or `.home.arpa`. Those may use plain
`http://`:

```text
http://192.168.1.20:8080/api?t=search&q={query}&apikey={apikey}
```

Anyone on that network can read plain http requests, key included. The
editor warns you about this.

A local feed is only allowed to reach this computer and your local
network. Any other feed is only allowed to reach the internet. Nimbus checks the
address it actually connects to, and every redirect, against that rule.

### API keys

Keys are stored in your desktop keyring (Secret Service), one item per
feed. They never go into `feeds.toml` or any other file, and never into
logs or error messages. If no keyring answers, or it stays locked, Nimbus
keeps the key in memory until it closes and says so. You enter it again
on the next start.

The feeds themselves are in `~/.config/nimbus/feeds.toml`, readable by you
only. If that file is broken or was written by a newer version, Nimbus
leaves it as it is and tells you, and you fix it by hand.

## Find volumes

On a manga's page, choose **Find volumes**. Nimbus searches every feed
that is turned on, with the work's main title. You can edit the search
text, or pick another of the work's titles. Each feed shows how many
items it found, or why it failed.

Results are scored against all of the work's titles (synonyms
included), and grouped by the volumes or chapters they cover. Each
group says whether it is **New**, partly on disk, or **On disk**
already, and shows the name of its best release as the feed gave it
(hover it for the whole name), with its size, seeders, leechers and age.
When the name says a language, such as `[EN]`, `English` or `Raw`, a
small chip shows it; when it says none, there is no chip, as Nimbus does
not guess. Weak matches stay hidden until you choose **Show weak
matches**. Nimbus never downloads a volume on its own. You always pick.
(For anime, one-click **Play** can pick a release for you; see
[One-click Play](playing-and-streaming.md#one-click-play).)

An item is kept only if it has a magnet link, a torrent link on the
feed's own address, an `https` link to a `.torrent` file, or an info
hash. Other items are left out and counted.

## Choose files

Picking a release with **Download** reads the torrent's file list
before anything is downloaded. For a magnet link this can take up to a
minute. You can cancel.

- Each file shows the volume or chapter numbers read from its name, and
  its size.
- Files the reader can open (`.cbz`, `.zip`, `.epub`, `.pdf`, folders
  of images) that your library lacks start selected. If two files cover
  the same numbers, only the first is selected.
- RAR, 7z and tar archives (`.cbr`, `.rar`, `.cb7`, `.7z`, `.cbt`,
  `.tar`) are selected the same way when the program `bsdtar` is
  installed (on most systems it comes with the `libarchive` package).
  Without it they are marked **Needs bsdtar** and cannot be selected.
- Other files are marked **Not readable** and cannot be selected.
- The bottom of the list shows what is selected and the free space on
  the downloads disk. A download needs its size plus 1 GiB free.

Before your first download, a notice explains what other people can
see, with a link to the network settings.

## Where downloads go

Manga downloads go to the manga folder, `~/Manga` unless you change it
in **Settings → Network and downloads** (**Manga folder**). Anime
downloads go to the anime folder, `~/Anime` unless you change it there
(**Anime folder**). Both are normal library folders and may also hold
your own files.

- While a torrent downloads and seeds, its files are kept in
  `.engine` inside that folder, a hidden folder for Nimbus only.
- When a download finishes, each readable file is checked, then copied
  into a folder named after the work, as `<work> v01.cbz` and so on.
  On file systems that support it (Btrfs, XFS) the copy shares the
  engine's blocks and takes no extra space.
- An anime episode is placed only if it is really Matroska, WebM or
  MP4, as `<work>/Season 02/<work> - S02E05.mkv` (without the season
  folder when no season is known; extras go in `Specials`). Its
  subtitle and audio files go beside it under the same name.
- A RAR, 7z or tar archive is turned into a `.cbz` of its pages when it
  is added to the library; the downloaded archive itself is kept as it
  is, for seeding. `bsdtar` reads the archive in a separate program,
  inside a sandbox when `bwrap` (bubblewrap) is installed. Files in it
  that are not pages are left out. An archive that is really a ZIP is
  simply copied as a `.cbz`. If `bsdtar` is missing by then, the
  download waits and says so; install it and choose **Retry**.
- RAR, 7z and tar files you put in your library folders yourself are
  not read; a `.cbr` that is really a ZIP is.
- Nimbus never overwrites a file. If a name is taken, it adds ` (2)`.
- If you downloaded from a tracker work's page, the work is linked to
  that tracker entry, so reading progress syncs as usual. The work is
  never added to your lists.
- Nimbus deletes only files it placed itself, and only if they are
  unchanged.

You can change a folder only when no download is using it.

## Seeding

When a download is complete, Nimbus shares it back (seeds) until the
upload ratio or the seeding time reaches its limit, whichever comes
first. The default is a ratio of 1.0 or 72 hours of seeding. You can
change both in **Settings → Network and downloads**, or set either to
none. Seeding time counts only while Nimbus is open. Once a torrent stops
seeding, it is never seeded again, and its copy in `.engine` is
deleted. Your library copy stays.

## Network settings

In **Settings → Network and downloads**:

| Setting | Default |
|---|---|
| Download and upload limits | No limit |
| Accept incoming connections | Off |
| Ask the router to open the port (UPnP) | Off, and only used while incoming connections are on |
| Find peers without a tracker (DHT) | Off |
| Ask trackers for peers | On |
| Allow peers on the local network | Off |

With **Allow peers on the local network** off, Nimbus neither connects
to nor accepts peers on your local network, so a torrent from a feed
cannot make Nimbus probe your LAN. One gap remains: while Nimbus fetches a
magnet link's file list, the download engine does not apply this rule.

The peers and trackers of every torrent can see your IP address. Nimbus
does not hide it, and has no proxy setting yet.

## What Nimbus never does

- Ship, suggest or name a feed, site, indexer or release group.
- Download anything you did not pick. One-click **Play** for anime
  streams a release it picked by your settings; turn on **Always let
  me choose** to pick every time.
- Write an API key to a file or a log.
- Overwrite your files, or delete files it did not place.
- Hide your IP address.
