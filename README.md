<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Nimbus

A native desktop app to watch anime and read manga from your own
library, with BitTorrent downloads and progress synced to your list
tracker account.

> **Status: beta.** `0.1.0-beta.1` is the first public test release, for
> Linux only. Windows is coming in a later beta. Expect bugs, and expect
> settings and data formats to change before 1.0.

## What Nimbus does

- **Manga library and reader** from folders you choose: CBZ, EPUB and
  PDF volumes, and folders of images. Single page, two-page spread and
  long-strip modes; right to left by default.
- **Anime library and player**: episodes from your folders play in mpv,
  inside Nimbus's window or in mpv's own window, with a Now playing bar,
  a mini player while you browse, resume, and the next episode.
- **Your list tracker account**: sign in through the browser, see your
  lists, browse the catalogue and the airing schedule, and sync reading
  and watching progress. Progress on the tracker is never lowered.
- **Feeds you add** (RSS, Atom, Torznab): find manga volumes and anime
  episodes in them, download over BitTorrent into your library, or
  stream an episode while it downloads.
- **English and Spanish.**

## What Nimbus does not do

- It ships **no content, no sources and no feeds**, and suggests none.
  You add the feeds you choose. See [LEGAL.md](LEGAL.md).
- It collects no telemetry and does not check for updates. See
  [PRIVACY.md](PRIVACY.md) for everything that leaves your computer.
- It does not include a video player: you install mpv yourself.

## Requirements (Linux beta)

- **x86_64** Linux with **glibc 2.39 or newer**.
- A **Wayland or X11** desktop. Video plays inside Nimbus's window on
  Wayland when the GPU allows it; otherwise, and on X11, it plays in
  mpv's own window.
- **mpv 0.41.0 or newer** and its library, libmpv (most distributions
  install both with the `mpv` package).
- A kernel that can sandbox mpv: **Linux 7.1 or newer** (Landlock ABI 9),
  or **Linux 6.12 or newer with bubblewrap** (`/usr/bin/bwrap` or
  `/bin/bwrap`). On Ubuntu 24.04, bubblewrap needs the AppArmor profile
  `bwrap-userns-restrict` enabled first.
- A **Secret Service keyring** (as GNOME and KDE provide) to stay signed
  in between starts. Without one, you sign in again on each start.
- Optional: `bsdtar` (libarchive), to read RAR, 7z and tar volumes.

If mpv is missing, too old, or cannot be sandboxed, Nimbus still runs
but does not start mpv: **Settings → Player** says why and what is
needed, and **Play** opens a notice that leads there.

## Install

Each release on the project's GitHub Releases page has a Linux archive
(`.tar.gz`), a `SHA256SUMS` file and build provenance attestations.

1. Download the archive and `SHA256SUMS`, and verify them (below).
2. Unpack the archive and run the `install.sh` script inside it. It
   installs Nimbus with its desktop entry and icons; its header lists
   the install locations it offers.

On Arch Linux, the `nimbus-bin` package in the AUR repackages the same
archive.

### Windows (from beta.2)

From beta.2, releases also have Windows files, for **64-bit Windows 10
or 11**. Both bundle mpv; nothing else needs installing.

- `nimbus-<version>-windows-x86_64-setup.exe` installs Nimbus for your
  user only, without administrator rights, with a Start menu shortcut.
  Remove it from Settings → Apps.
- `nimbus-<version>-windows-x86_64.zip` is a portable copy: unpack it
  and run `nimbus.exe`. It signs in with a PIN, since only the installer
  lets the browser hand the login back.

Release builds are not signed during the beta, so Windows SmartScreen
says "Windows protected your PC". After verifying the download (below),
choose **More info**, then **Run anyway**.

### Verify a download

```sh
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify <archive>.tar.gz --repo Johanx22x/nimbus
```

The first command checks the archive against the published checksums.
The second, with the GitHub command-line tool, checks that the archive
was built by this repository's release workflow. Release builds are not
signed with a code-signing key during the beta.

On Windows, `Get-FileHash <file> -Algorithm SHA256` in PowerShell
prints the hash to compare with the file's line in `SHA256SUMS`; the
`gh` command works the same way.

## First run

1. Start Nimbus from your applications menu, or run `nimbus`.
2. The first-run setup asks for your library folders and offers to sign
   in. Downloaded anime goes to `~/Anime` and manga to `~/Manga` by
   default.
3. **Sign in** opens your browser on your list tracker's login page.
   Once you approve, the browser hands the login back to Nimbus.
4. To download or stream, add your own feeds in **Settings → Feeds**.
   Nimbus has none built in. See
   [Feeds and downloads](docs/user/feeds-and-downloads.md) and
   [Playing and streaming episodes](docs/user/playing-and-streaming.md).

## Where your data lives

| What | Where |
|---|---|
| Settings and the feeds you add | `$XDG_CONFIG_HOME/nimbus` (`~/.config/nimbus`) |
| The library database | `$XDG_DATA_HOME/nimbus` (`~/.local/share/nimbus`) |
| Covers, the catalogue cache and the stream cache | `$XDG_CACHE_HOME/nimbus` (`~/.cache/nimbus`) |
| Logs | `$XDG_STATE_HOME/nimbus/logs` (`~/.local/state/nimbus/logs`) |
| Your tracker sign-in and feed API keys | Your Secret Service keyring, never a file |
| Downloaded volumes and episodes | The library folders you chose |

## Uninstall

Remove the AUR package with your package manager, or the files
`install.sh` installed. To remove your data too, delete the four
`nimbus` folders listed above and the Nimbus items in your keyring.
Your library folders are yours and are left alone.

## Beta status and bug reports

This is a test release. Report what breaks in the repository's issue
tracker with the bug report form, and include the version
(`nimbus --version`) and the relevant lines of the log. Do not include
links to content, sources, feed URLs or real release names: issues that
do are removed.

Report security problems privately: see [SECURITY.md](SECURITY.md).
Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and
[docs/process.md](docs/process.md) first. Contributions are accepted
under the Developer Certificate of Origin: sign off every commit with
`git commit -s`. Building needs Rust 1.100.1 (pinned in
`rust-toolchain.toml`):

```sh
cargo build
cargo test
```

## Licence

Nimbus is free software, licensed under the
[GNU General Public License v3.0 or later](LICENSE), and comes with no
warranty. Third-party components and services are listed in
[docs/third-party.md](docs/third-party.md).
