<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# Releases

Beta releases are built and published by `.github/workflows/release.yml`
when a tag such as `v0.1.0-beta.1` is pushed. Nothing is published
without the owner's approval.

## What a release contains

| File | What it is |
|---|---|
| `nimbus-<version>-linux-x86_64.tar.gz` | The Linux build, for glibc 2.39 or newer |
| `nimbus-<version>-windows-x86_64-setup.exe` | From beta.2: the Windows installer, for the current user |
| `nimbus-<version>-windows-x86_64.zip` | From beta.2: the portable Windows copy |
| `nimbus-<version>-windows-mpv-source.tar` | From beta.2: the source of the mpv build the Windows files bundle |
| `nimbus-<version>-windows-mpv-build-source.tar` | From beta.2: the source of what its two rebuilt packages compiled against |
| `SHA256SUMS` | The SHA-256 of every other file |

Each file also carries a build-provenance attestation, stored by GitHub
and signed through Sigstore. The run's `aur` artifact holds the
`nimbus-bin` PKGBUILD for the release (see "The AUR package").

The tarball holds:

```text
nimbus-<version>-linux-x86_64/
  install.sh
  bin/nimbus -> ../lib/nimbus/nimbus
  lib/nimbus/nimbus                  the app
  lib/nimbus/helper                  the player helper (ADR 0034)
  share/applications/<app id>.desktop
  share/dbus-1/services/<app id>.service
  share/icons/hicolor/...
  share/doc/nimbus/                  LICENSE, LICENSES/, third-party.md,
                                     THIRD-PARTY-CRATES.txt, README.md,
                                     CHANGELOG.md
```

The app finds the helper beside its own resolved path, so the two always
stay together in `lib/nimbus/`, and `bin/nimbus` is a link to the app.
`THIRD-PARTY-CRATES.txt` lists every Rust crate built in, with its version
and licence, followed by the licence texts; `cargo-about` writes it from
`packaging/about.toml` and `packaging/about.hbs`.

### Installing it

```sh
tar -xzf nimbus-<version>-linux-x86_64.tar.gz
cd nimbus-<version>-linux-x86_64
./install.sh                              # for this user, in ~/.local
sudo ./install.sh --prefix /usr/local     # for everyone
./install.sh --uninstall                  # removes it (same --prefix)
```

`install.sh` copies the files, points the desktop entry and the D-Bus
service file at `<prefix>/bin/nimbus`, and refreshes the desktop database
and an existing icon cache. Running it again updates an install in place.
It refuses `/usr`, which belongs to the distribution's packages.

The runtime needs are listed in the README: mpv, bubblewrap, a Secret
Service keyring and the kernel version for video.

## Windows (from beta.2)

The Windows files are built only when the repository variable
`NIMBUS_RELEASE_WINDOWS` is `true` (see "One-time setup"). Until then a
tag releases Linux alone, and the Windows jobs are skipped. Set it once
the app builds on Windows, before tagging beta.2.

Both Windows files hold the same folder:

```text
nimbus.exe                     the app, with the C runtime linked in
mpv.exe, *.dll                 the bundled mpv and the DLLs it loads;
                               Nimbus looks for mpv.exe beside itself
doc/                           LICENSE, LICENSES/, third-party.md,
                               THIRD-PARTY-CRATES.txt, README.md,
                               CHANGELOG.md
doc/mpv/NOTICE.txt             each mpv package, its version, licence
                               and source package
doc/mpv/licenses/              their licence files
```

- **The installer** (NSIS 3, `packaging/windows/nimbus.nsi`) installs
  for the current user without administrator rights, in
  `%LOCALAPPDATA%\Programs\Nimbus`. It adds a Start menu shortcut and an
  entry in Settings → Apps, and registers the `nimbus://` link scheme
  under `HKCU\Software\Classes\nimbus`, which the tracker sign-in returns
  to. It speaks English or Spanish, after Windows's display language.
  Running a newer installer first runs the old uninstaller, then installs.
  The uninstaller removes exactly the files the package script listed,
  then the shortcut, the entry and the scheme, and leaves the user's data
  alone. NSIS is under the zlib/libpng licence, free for any use; the
  installer uses its bzip2 compressor, whose licence is as permissive,
  rather than its LZMA one, which is under the CPL.
- **The zip** runs from any folder the user owns. It registers nothing,
  so the browser sign-in cannot return to it: it signs in with the PIN
  instead.
- **mpv** is MSYS2's UCRT64 build, pinned with every DLL it loads and
  their source packages in `packaging/windows/mpv.lock` (see
  docs/third-party.md for the licences). `packaging/windows/fetch-mpv.sh`
  downloads them and checks each SHA-256. It rebuilds two packages from
  their MSYS2 source packages, with the llvm-mingw toolchain the lock
  pins: libdvdread without libdvdcss (`build-libdvdread.sh`) and FFmpeg
  without librtmp (`build-ffmpeg.sh`), so that nothing in the bundle
  circumvents encryption. Then it checks that every import of every
  bundled file is bundled or Windows's own. The release publishes the
  source packages, the lock and the scripts as
  `nimbus-<version>-windows-mpv-source.tar` and
  `nimbus-<version>-windows-mpv-build-source.tar`, the corresponding
  source the GPL asks for. Their run artifact is kept for 7 days: approve
  the publish job within that time, or run the release again.
- **Unsigned** during the beta. Windows SmartScreen warns about the
  installer and about `nimbus.exe` from the zip: "Windows protected your
  PC". Users who have verified the download (below) choose **More info**,
  then **Run anyway**. Signing is planned after the beta.

### Moving to a newer mpv build

```sh
python3 -I packaging/windows/update-mpv-lock.py --work /var/tmp/mpv-lock
git diff packaging/windows/mpv.lock
```

The script takes the current MSYS2 mpv package, follows `mpv.exe`'s
imports to the DLLs it needs, and pins each package and its source
package (a few gigabytes to download), and for the two rebuilt packages
the exact versions MSYS2 built them against. If MSYS2's FFmpeg PKGBUILD
changes its options, `build-ffmpeg.sh` follows it, but a new library
that brings back an import the release drops fails the import check.
Review the diff, especially new packages and their licences, in a pull
request, and run a dry run with `windows: stub` to check the result.

### Dry runs on Windows

Actions → Release → Run workflow takes a `windows` input:

- `auto` (the default): as a tag would, following
  `NIMBUS_RELEASE_WINDOWS`.
- `build`: builds the app on Windows even when the variable is not set.
- `stub`: packages a stand-in for `nimbus.exe`
  (`packaging/windows/dry-run-stub.rs`), to test the mpv download, the
  packaging, the installer and the install test before the app builds
  on Windows. A tag never runs it.
- `skip`: Linux only.

### Building the Windows files locally

As the workflow does: the first two steps on Linux, with bsdtar and
the build tools `fetch-mpv.sh` lists, and the rest on Windows, in Git Bash, with NSIS 3 (its zip
is enough), once the mpv folder and the notice are copied over.

```sh
# Linux
packaging/windows/fetch-mpv.sh --out /tmp/mpv
cargo about generate --workspace --all-features --target x86_64-pc-windows-msvc \
    -c packaging/about.toml -o /tmp/THIRD-PARTY-CRATES.txt packaging/about.hbs
# Windows
RUSTFLAGS='-C target-feature=+crt-static' cargo build --release --locked -p app --bin nimbus
scripts/package-windows.sh --exe target/release/nimbus.exe --mpv /tmp/mpv \
    --crates /tmp/THIRD-PARTY-CRATES.txt --makensis /c/nsis-3.13/makensis.exe
```

`packaging/windows/test-install.sh` installs, runs and removes the result for the current user; it is meant
for the release runner, not for a machine where Nimbus is installed.

## One-time setup (owner)

1. **Repository variables** (Settings → Secrets and variables → Actions →
   Variables): `NIMBUS_ANILIST_CLIENT_ID` and
   `NIMBUS_ANILIST_PIN_CLIENT_ID`, the production tracker clients. They are
   variables, not secrets: the ids are public in every authorize URL. A
   tag fails the workflow if either is missing. From beta.2, also
   `NIMBUS_RELEASE_WINDOWS` = `true`, which adds the Windows files.
2. **The `release` environment** (Settings → Environments → New
   environment, named `release`):
   - Required reviewers: the owner. "Prevent self-review" stays off, or
     the owner cannot approve their own tag.
   - Deployment branches and tags: "Selected branches and tags", with a
     tag rule `v*`. A run from any other ref cannot reach the publish job.
3. **A tag ruleset** (Settings → Rules → Rulesets → New tag ruleset):
   target `v*`, restrict creations, updates and deletions to the owner
   (bypass list), and block force pushes. Only the owner can then cut or
   move a release tag.
4. Optionally, turn on immutable releases, if the repository settings
   offer it, so that a published release's files cannot be replaced.

## Cutting a beta

1. In a pull request: set `version` in the root `Cargo.toml`
   (`[workspace.package]`) to the new version, such as `0.1.0-beta.2`, and
   add its section to `CHANGELOG.md`, headed `## [0.1.0-beta.2] - <date>`.
   Merge it once CI is green.
2. Tag the merge commit on master and push the tag:

   ```sh
   git switch master && git pull --ff-only
   git tag -a v0.1.0-beta.2 -m "Nimbus 0.1.0-beta.2"
   git push origin v0.1.0-beta.2
   ```

3. Watch the Release run (Actions → Release). When every other job has
   passed, the publish job waits for approval: open the run, "Review
   deployments", tick `release`, approve.
4. The publish job creates the pre-release with the notes from
   `CHANGELOG.md`. Check the release page, then update the AUR package.

A tag that fails a check publishes nothing. Fix the cause in a new
pull request and tag a new beta number: a published tag is never moved.

### Dry run

Actions → Release → Run workflow, on any branch, runs CI and builds,
tests and packages the tarball without publishing. The tarball and the
PKGBUILD are kept as the run's artifacts. Missing variables or changelog
notes are only warnings there.

## What the pipeline checks

Before anything is published, on the tagged commit:

- **CI**: the whole of `ci.yml` (formatting, clippy, tests, docs, `cargo
  deny`, `cargo machete`, REUSE and the content policy), called as a
  reusable workflow.
- **Version**: the tag is `v` followed by the app crate's version from
  `cargo metadata`.
- **Notes**: `CHANGELOG.md` has a non-empty section for the version
  (`scripts/changelog-section.sh`).
- **Client ids**: both repository variables are set; they are compiled
  in.
- **Build**: `cargo build --release --locked` of the app and the helper on
  `ubuntu-24.04`, without a build cache.
- **Link policy**: the built app links neither libmpv nor libgbm
  (`scripts/link-policy.sh --binary`, ADR 0034).
- **glibc**: neither binary needs a symbol newer than `GLIBC_2.39`
  (`scripts/check-glibc.sh`), so the build runs on Ubuntu 24.04, Debian 13
  and newer.
- **Install**: the tarball is installed in a temporary HOME and in a
  temporary prefix, installed again, checked (links, Exec lines, icons,
  licences, `nimbus --version`) and removed without leftovers
  (`packaging/linux/test-install.sh`).
- **Windows** (when enabled): the pinned mpv packages, source packages
  and toolchain match their SHA-256; libdvdread and FFmpeg are rebuilt,
  and no bundled file imports libdvdcss, librtmp or anything that is
  neither bundled nor Windows's; `nimbus.exe` is built on `windows-2025`
  with `+crt-static` and imports no Visual C++ runtime; `nimbus.exe
  --version` names the version and the bundled `mpv.exe --version` runs;
  the installer is installed silently for the runner's user, checked
  (files, shortcut, Settings → Apps entry, the `nimbus://` command), run,
  installed again over itself and uninstalled without leftovers, and the zip is unpacked and run
  (`packaging/windows/test-install.sh`).
- **Publish**: only from a tag, only after the owner's approval, with
  `contents: write` and the attestation permissions given to that job
  alone. Every other job can only read.

## Verifying a download

```sh
sha256sum -c SHA256SUMS --ignore-missing
gh attestation verify nimbus-<version>-linux-x86_64.tar.gz -R Johanx22x/nimbus
```

On Windows, in PowerShell, compare the hash with the file's line in
`SHA256SUMS` (the case does not matter):

```powershell
Get-FileHash .\nimbus-<version>-windows-x86_64-setup.exe -Algorithm SHA256
gh attestation verify .\nimbus-<version>-windows-x86_64-setup.exe -R Johanx22x/nimbus
```

The first checks the file against the published sums. The second checks
that the file was built by this repository's release workflow, from the
commit the attestation names.

## The AUR package

`packaging/aur/nimbus-bin/PKGBUILD` repacks the release tarball into
`/usr`. The release workflow fills in the version and the tarball's
checksum with `packaging/aur/update-pkgbuild.sh` and keeps the result as
the run's `aur` artifact; nothing is pushed to the AUR. To publish it, in
a clone of the AUR repository:

```sh
cp <artifact>/PKGBUILD .
makepkg --printsrcinfo > .SRCINFO
makepkg -si          # builds and installs it, as a check
namcap PKGBUILD nimbus-bin-*.pkg.tar.zst
git commit -am "Update to <version>" && git push
```

## Building the tarball locally

```sh
cargo install --locked cargo-about@0.9.3
scripts/package-linux.sh --out dist
```

The script builds both binaries in the release profile unless
`--no-build` is passed. A build on a distribution newer than the release
base needs a newer glibc and fails `scripts/check-glibc.sh 2.39`; that is
expected, and the reason releases are built in CI.
