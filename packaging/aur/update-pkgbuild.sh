#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Writes the AUR PKGBUILD for one release: the version and the tarball's
# SHA-256 go into a copy of packaging/aur/nimbus-bin/PKGBUILD. With
# makepkg on PATH, .SRCINFO is written beside it too.
#
# Usage: packaging/aur/update-pkgbuild.sh VERSION TARBALL OUT_DIR

set -euo pipefail

version=${1:?"usage: $0 VERSION TARBALL OUT_DIR"}
tarball=${2:?"usage: $0 VERSION TARBALL OUT_DIR"}
out=${3:?"usage: $0 VERSION TARBALL OUT_DIR"}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || {
    echo "error: not a version: $version" >&2
    exit 1
}
[[ "${tarball##*/}" == "nimbus-$version-linux-x86_64.tar.gz" ]] || {
    echo "error: $tarball is not the tarball of $version" >&2
    exit 1
}
sum=$(sha256sum "$tarball" | cut -d' ' -f1)

mkdir -p "$out"
sed -e "s/^_version=.*/_version=$version/" \
    -e "s/^sha256sums_x86_64=.*/sha256sums_x86_64=('$sum')/" \
    "$here/nimbus-bin/PKGBUILD" >"$out/PKGBUILD"
if ! grep -qx "_version=$version" "$out/PKGBUILD" || ! grep -q "$sum" "$out/PKGBUILD"; then
    echo "error: the PKGBUILD template no longer has the _version and sha256sums_x86_64 lines" >&2
    exit 1
fi
if command -v makepkg >/dev/null; then
    (cd "$out" && makepkg --printsrcinfo >.SRCINFO)
fi
echo "$out/PKGBUILD"
