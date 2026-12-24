#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the Linux release tarball, nimbus-<version>-linux-x86_64.tar.gz
# (docs/release.md):
#
#   install.sh                          per-user or system install
#   lib/nimbus/{nimbus,helper}          the app and the player helper
#   bin/nimbus -> ../lib/nimbus/nimbus  the app finds the helper beside
#                                       its resolved path (in_window.rs)
#   share/applications/<app id>.desktop
#   share/dbus-1/services/<app id>.service
#   share/icons/hicolor/...
#   share/doc/nimbus/                   LICENSE, LICENSES/, third-party.md,
#                                       THIRD-PARTY-CRATES.txt, README.md,
#                                       CHANGELOG.md
#
# The desktop and service files are rendered for /usr/bin, the layout of a
# distribution package; install.sh points them at its own prefix.
#
# Usage: scripts/package-linux.sh [--no-build] [--out DIR]
#
# Without --no-build it builds both binaries in the release profile. With
# it, they must already be in $CARGO_TARGET_DIR/release (target/ by
# default). The crate licence notice needs cargo-about (packaging/about.toml);
# set CARGO_ABOUT to its path if it is not on PATH.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

build=1
out=dist
while (($#)); do
    case "$1" in
    --no-build) build=0 ;;
    --out)
        out=${2:?"--out needs a folder"}
        shift
        ;;
    *)
        echo "usage: $0 [--no-build] [--out DIR]" >&2
        exit 2
        ;;
    esac
    shift
done

cargo_about=${CARGO_ABOUT:-cargo-about}
if ! command -v "$cargo_about" >/dev/null; then
    echo "error: cargo-about not found; install it or set CARGO_ABOUT" >&2
    exit 1
fi

target=${CARGO_TARGET_DIR:-target}
version=$(cargo metadata --locked --no-deps --format-version 1 |
    jq -r '.packages[] | select(.name == "app") | .version')
if [[ -z "$version" || "$version" == null ]]; then
    echo "error: cannot read the app crate's version" >&2
    exit 1
fi
name="nimbus-$version-linux-x86_64"

if ((build)); then
    cargo build --release --locked -p app --bin nimbus -p helper --bin helper
fi

mkdir -p "$out"
stage=$(mktemp -d "${TMPDIR:-/tmp}/nimbus-package.XXXXXX")
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"

# The binaries, by explicit name: a release folder can hold stale ones.
for bin in nimbus helper; do
    if [[ ! -x "$target/release/$bin" ]]; then
        echo "error: $target/release/$bin is missing; build it or drop --no-build" >&2
        exit 1
    fi
    install -Dm755 "$target/release/$bin" "$root/lib/nimbus/$bin"
done
mkdir -p "$root/bin"
ln -s ../lib/nimbus/nimbus "$root/bin/nimbus"

# The desktop entry, the D-Bus service file and the icons, from the
# templates in packaging/linux/ and the names in domain::product.
rendered="$stage/rendered"
mkdir -p "$rendered"
cargo run --release --locked -q -p app --example desktop-files -- \
    --bindir /usr/bin --out "$rendered" >/dev/null
desktop=("$rendered"/*.desktop)
service=("$rendered"/*.service)
if ((${#desktop[@]} != 1 || ${#service[@]} != 1)) || [[ ! -f "${desktop[0]}" || ! -f "${service[0]}" ]]; then
    echo "error: the desktop-files example did not render one desktop and one service file" >&2
    exit 1
fi
install -Dm644 "${desktop[0]}" "$root/share/applications/${desktop[0]##*/}"
install -Dm644 "${service[0]}" "$root/share/dbus-1/services/${service[0]##*/}"
mkdir -p "$root/share/icons"
cp -R "$rendered/icons/hicolor" "$root/share/icons/"

# Licences and documents.
doc="$root/share/doc/nimbus"
install -Dm644 LICENSE "$doc/LICENSE"
install -Dm644 -t "$doc/LICENSES" LICENSES/*
install -Dm644 docs/third-party.md "$doc/third-party.md"
for file in README.md CHANGELOG.md; do
    if [[ -f "$file" ]]; then
        install -Dm644 "$file" "$doc/$file"
    fi
done
# cargo-about reads every platform's crates, and a build only downloads its
# own target's (the macOS ones were missing on the release runner).
cargo fetch --locked
"$cargo_about" generate --frozen --fail --workspace --all-features \
    -c packaging/about.toml -o "$doc/THIRD-PARTY-CRATES.txt" packaging/about.hbs

install -Dm755 packaging/linux/install.sh "$root/install.sh"

# A reproducible archive: sorted names, fixed owners and the commit's time.
epoch=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
tarball="$out/$name.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$epoch" \
    --mode=u+rwX,go+rX,go-w --format=gnu -C "$stage" -cf - "$name" | gzip -n -9 >"$tarball"
echo "$tarball"
