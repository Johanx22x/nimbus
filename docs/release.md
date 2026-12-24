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

## One-time setup (owner)

1. **Repository variables** (Settings → Secrets and variables → Actions →
   Variables): `NIMBUS_ANILIST_CLIENT_ID` and
   `NIMBUS_ANILIST_PIN_CLIENT_ID`, the production tracker clients. They are
   variables, not secrets: the ids are public in every authorize URL. A
   tag fails the workflow if either is missing.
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
- **Publish**: only from a tag, only after the owner's approval, with
  `contents: write` and the attestation permissions given to that job
  alone. Every other job can only read.

## Verifying a download

```sh
sha256sum -c SHA256SUMS --ignore-missing
gh attestation verify nimbus-<version>-linux-x86_64.tar.gz -R Johanx22x/nimbus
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
