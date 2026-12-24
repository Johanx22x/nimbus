#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Tests install.sh in a temporary HOME and prefix; nothing outside a
# temporary folder is touched.
#
# Usage: packaging/linux/test-install.sh [TARBALL [--expect-version V]]
#
# Without a tarball (CI's fmt job), it builds a stand-in package with
# fake binaries around the install.sh in this folder. With one (the
# release workflow), it tests the real package; --expect-version also runs
# the installed `nimbus --version` and looks for V in its output.

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
tarball=""
expect=""
while (($#)); do
    case "$1" in
    --expect-version)
        expect=${2:?"--expect-version needs a version"}
        shift
        ;;
    *) tarball=$1 ;;
    esac
    shift
done

work=$(mktemp -d "${TMPDIR:-/tmp}/nimbus-install-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
failures=0
fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

if [[ -n "$tarball" ]]; then
    mkdir "$work/pkg"
    tar -xzf "$tarball" -C "$work/pkg"
    tops=("$work"/pkg/*)
    ((${#tops[@]} == 1)) || {
        echo "error: the tarball must hold one top folder" >&2
        exit 1
    }
    pkg=${tops[0]}
else
    # A stand-in with the release layout and fake binaries.
    pkg="$work/pkg/nimbus-9.9.9-linux-x86_64"
    mkdir -p "$pkg/lib/nimbus" "$pkg/bin" "$pkg/share/applications" \
        "$pkg/share/dbus-1/services" "$pkg/share/icons/hicolor/48x48/apps" \
        "$pkg/share/icons/hicolor/scalable/apps" "$pkg/share/doc/nimbus"
    printf '#!/bin/sh\necho "nimbus 9.9.9"\n' >"$pkg/lib/nimbus/nimbus"
    printf '#!/bin/sh\nexit 0\n' >"$pkg/lib/nimbus/helper"
    chmod 755 "$pkg/lib/nimbus/nimbus" "$pkg/lib/nimbus/helper"
    ln -s ../lib/nimbus/nimbus "$pkg/bin/nimbus"
    printf '[Desktop Entry]\nType=Application\nName=Nimbus\nExec=nimbus %%U\nIcon=io.example.Nimbus\nDBusActivatable=true\n' \
        >"$pkg/share/applications/io.example.Nimbus.desktop"
    printf '[D-BUS Service]\nName=io.example.Nimbus\nExec=/usr/bin/nimbus --gapplication-service\n' \
        >"$pkg/share/dbus-1/services/io.example.Nimbus.service"
    echo png >"$pkg/share/icons/hicolor/48x48/apps/io.example.Nimbus.png"
    echo svg >"$pkg/share/icons/hicolor/scalable/apps/io.example.Nimbus.svg"
    echo licence >"$pkg/share/doc/nimbus/LICENSE"
    install -m755 "$here/install.sh" "$pkg/install.sh"
    expect=9.9.9
fi

desktop=("$pkg"/share/applications/*.desktop)
desktop_name=${desktop[0]##*/}
app_id=${desktop_name%.desktop}

# Every file and link under a folder (the desktop database's caches
# aside), with its type, mode and contents' hash, so two installs can be
# compared.
snapshot() {
    (cd "$1" && find . \( -type f -o -type l \) ! -name "*.cache" -print0 | sort -z |
        while IFS= read -r -d '' f; do
            if [[ -L "$f" ]]; then
                echo "$f -> $(readlink "$f")"
            else
                echo "$f $(stat -c %a "$f") $(sha256sum <"$f" | cut -c1-16)"
            fi
        done)
}

# The checks on an install under prefix $1.
check_installed() {
    local prefix=$1 line
    local link="$prefix/bin/nimbus"
    if [[ ! -L "$link" || "$(readlink "$link")" != ../lib/nimbus/nimbus ]]; then
        fail "$link is not the relative link ../lib/nimbus/nimbus"
    fi
    for bin in nimbus helper; do
        [[ -x "$prefix/lib/nimbus/$bin" ]] || fail "$prefix/lib/nimbus/$bin is missing"
    done
    if [[ -n "$expect" ]]; then
        local out
        out=$(env -u WAYLAND_DISPLAY -u DISPLAY timeout 20 "$link" --version 2>&1) || true
        [[ "$out" == *"$expect"* ]] || fail "'nimbus --version' printed '$out', not $expect"
    fi
    line=$(grep '^Exec=' "$prefix/share/applications/$desktop_name" || true)
    [[ "$line" == "Exec=$prefix/bin/nimbus %U" ]] || fail "desktop entry has '$line'"
    grep -qx 'DBusActivatable=true' "$prefix/share/applications/$desktop_name" ||
        fail "the desktop entry lost DBusActivatable"
    line=$(grep '^Exec=' "$prefix/share/dbus-1/services/$app_id.service" || true)
    [[ "$line" == "Exec=$prefix/bin/nimbus --gapplication-service" ]] ||
        fail "service file has '$line'"
    [[ -n "$(find "$prefix/share/icons/hicolor" -path "*/apps/$app_id*" -type f)" ]] ||
        fail "no icons under $prefix/share/icons"
    [[ -f "$prefix/share/doc/nimbus/LICENSE" ]] || fail "no LICENSE in $prefix/share/doc/nimbus"
}

# What is left under $1 besides the files in $2 (a pattern of paths) and
# the desktop database's caches.
leftovers() {
    find "$1" \( -type f -o -type l \) ! -name "*.cache" -printf './%P\n' | { grep -v -E "$2" || true; }
}

# 1. The per-user default, twice, then removed.
home="$work/home"
mkdir -p "$home/.local/share/applications"
echo '[Desktop Entry]' >"$home/.local/share/applications/other.desktop"
HOME=$home "$pkg/install.sh" >/dev/null || fail "per-user install exited non-zero"
check_installed "$home/.local"
first=$(snapshot "$home")
echo stale >"$home/.local/share/doc/nimbus/OLD.md"
HOME=$home "$pkg/install.sh" >/dev/null || fail "second install exited non-zero"
check_installed "$home/.local"
[[ "$(snapshot "$home")" == "$first" ]] || fail "a second install changed the result"
HOME=$home "$pkg/install.sh" --uninstall >/dev/null || fail "uninstall exited non-zero"
left=$(leftovers "$home" '^\./\.local/share/applications/other\.desktop$')
[[ -z "$left" ]] || fail "uninstall left: $left"
[[ -f "$home/.local/share/applications/other.desktop" ]] || fail "uninstall removed another app's file"
HOME=$home "$pkg/install.sh" --uninstall >/dev/null || fail "a second uninstall exited non-zero"

# 2. An explicit prefix.
prefix="$work/usr-local"
HOME=$home "$pkg/install.sh" --prefix "$prefix" >/dev/null || fail "--prefix install exited non-zero"
check_installed "$prefix"
HOME=$home "$pkg/install.sh" --prefix "$prefix" --uninstall >/dev/null ||
    fail "--prefix uninstall exited non-zero"
left=$(leftovers "$prefix" '^$')
[[ -z "$left" ]] || fail "--prefix uninstall left: $left"

# 3. Prefixes it must refuse before writing anything (/usr is checked by
# name, not because this user cannot write there).
for bad in relative/path "$work/with space" /usr; do
    err=$(HOME=$home "$pkg/install.sh" --prefix "$bad" 2>&1 >/dev/null) &&
        fail "accepted the prefix '$bad'"
    [[ "$err" == *"must be an absolute path"* || "$err" == *"belongs to the distribution"* ]] ||
        fail "refused the prefix '$bad' for another reason: $err"
done
[[ ! -e "$work/with space" ]] || fail "a refused prefix was created"

# 4. A file of someone else's at bin/nimbus is not replaced.
clash="$work/clash"
mkdir -p "$clash/bin"
echo mine >"$clash/bin/nimbus"
if HOME=$home "$pkg/install.sh" --prefix "$clash" >/dev/null 2>&1; then
    fail "replaced a regular file at bin/nimbus"
fi
[[ "$(cat "$clash/bin/nimbus")" == mine ]] || fail "bin/nimbus was changed"

if ((failures)); then
    echo "install.sh: $failures check(s) failed" >&2
    exit 1
fi
echo "install.sh: all checks passed"
