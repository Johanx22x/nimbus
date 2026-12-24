#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs Nimbus from the release tarball this script ships in, or removes
# it. Per user by default (~/.local); `sudo ./install.sh --prefix
# /usr/local` installs it for everyone. Running it again updates the
# install in place.
#
# Usage: ./install.sh [--prefix DIR] [--uninstall]

set -euo pipefail

usage() {
    echo "usage: $0 [--prefix DIR] [--uninstall]"
    echo "  --prefix DIR  install under DIR (default: \$HOME/.local)"
    echo "  --uninstall   remove what this script installed under DIR"
}

die() {
    echo "error: $1" >&2
    exit 1
}

prefix=""
uninstall=0
while (($#)); do
    case "$1" in
    --prefix)
        (($# >= 2)) || die "--prefix needs a folder"
        prefix=$2
        shift
        ;;
    --prefix=*) prefix=${1#--prefix=} ;;
    --uninstall) uninstall=1 ;;
    -h | --help)
        usage
        exit 0
        ;;
    *)
        usage >&2
        exit 2
        ;;
    esac
    shift
done

if [[ -z "$prefix" ]]; then
    if ((EUID == 0)); then
        die "as root, pass the system prefix explicitly: --prefix /usr/local"
    fi
    [[ -n "${HOME:-}" ]] || die "HOME is not set; pass --prefix"
    prefix=$HOME/.local
fi
prefix=${prefix%/}
# The desktop entry and the D-Bus service file split their Exec lines on
# spaces and give some characters a meaning, so only plain paths are taken.
[[ "$prefix" =~ ^/[A-Za-z0-9._/+-]+$ ]] ||
    die "the prefix must be an absolute path of letters, digits and ._+-/ only: $prefix"
case "$prefix" in
/usr | /) die "$prefix belongs to the distribution's packages; use /usr/local or a package" ;;
esac

# Everything else is read from the package next to this script.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
shopt -s nullglob
desktops=("$here"/share/applications/*.desktop)
services=("$here"/share/dbus-1/services/*.service)
links=("$here"/bin/*)
shopt -u nullglob
((${#desktops[@]} == 1 && ${#services[@]} == 1 && ${#links[@]} == 1)) ||
    die "run this script from the unpacked release tarball"
desktop_name=${desktops[0]##*/}
service_name=${services[0]##*/}
app_id=${desktop_name%.desktop}
binary=${links[0]##*/}
libdir="$prefix/lib/$binary"
datadir="$prefix/share"
docdir="$datadir/doc/$binary"
link_target="../lib/$binary/$binary"

refresh_caches() {
    if command -v update-desktop-database >/dev/null && [[ -d "$datadir/applications" ]]; then
        update-desktop-database -q "$datadir/applications" ||
            echo "warning: update-desktop-database failed" >&2
    fi
    # Only an existing icon cache is refreshed: without one, the icon
    # folders are read directly.
    local icons="$datadir/icons/hicolor"
    if command -v gtk-update-icon-cache >/dev/null && [[ -f "$icons/icon-theme.cache" ]]; then
        gtk-update-icon-cache -q -t -f "$icons" ||
            echo "warning: gtk-update-icon-cache failed" >&2
    fi
}

# Copies through a temporary file and a rename, so a running copy of the
# app keeps its old file and a failed copy leaves no half-written one.
put() {
    local mode=$1 src=$2 dst=$3
    mkdir -p "$(dirname "$dst")"
    install -m "$mode" "$src" "$dst.new.$$"
    mv -f "$dst.new.$$" "$dst"
}

# Writes a desktop or service file with its Exec line pointed at this
# prefix's bin/ link.
put_exec() {
    local src=$1 dst=$2
    mkdir -p "$(dirname "$dst")"
    sed "s|^Exec=[^ ]*|Exec=$prefix/bin/$binary|" "$src" >"$dst.new.$$"
    chmod 644 "$dst.new.$$"
    mv -f "$dst.new.$$" "$dst"
}

if ((uninstall)); then
    if [[ -L "$prefix/bin/$binary" && "$(readlink "$prefix/bin/$binary")" == "$link_target" ]]; then
        rm -f "$prefix/bin/$binary"
    fi
    rm -f "$libdir/$binary" "$libdir/helper"
    rmdir "$libdir" 2>/dev/null || true
    rm -f "$datadir/applications/$desktop_name" "$datadir/dbus-1/services/$service_name"
    rm -f "$datadir"/icons/hicolor/*/apps/"$app_id".png \
        "$datadir"/icons/hicolor/*/apps/"$app_id".svg \
        "$datadir"/icons/hicolor/*/apps/"$app_id"-symbolic.svg
    rm -rf "$docdir"
    refresh_caches
    echo "Removed Nimbus from $prefix."
    exit 0
fi

for bin in "$binary" helper; do
    [[ -x "$here/lib/$binary/$bin" ]] || die "the package lacks lib/$binary/$bin"
done
if ! mkdir -p "$prefix" 2>/dev/null || [[ ! -w "$prefix" ]]; then
    die "cannot write to $prefix; for a system install, run it with sudo"
fi
if [[ -e "$prefix/bin/$binary" && ! -L "$prefix/bin/$binary" ]]; then
    die "$prefix/bin/$binary exists and is not this package's link; remove it first"
fi

put 755 "$here/lib/$binary/$binary" "$libdir/$binary"
put 755 "$here/lib/$binary/helper" "$libdir/helper"
mkdir -p "$prefix/bin"
ln -sfn "$link_target" "$prefix/bin/$binary"

put_exec "${desktops[0]}" "$datadir/applications/$desktop_name"
put_exec "${services[0]}" "$datadir/dbus-1/services/$service_name"
while IFS= read -r -d '' icon; do
    put 644 "$icon" "$datadir/icons/${icon#"$here/share/icons/"}"
done < <(find "$here/share/icons" -type f -print0)

# The documents are replaced as a whole, so none from an older version stay.
rm -rf "$docdir"
mkdir -p "$docdir"
cp -R "$here/share/doc/$binary/." "$docdir/"

refresh_caches
echo "Installed Nimbus in $prefix."
if [[ ":${PATH:-}:" != *":$prefix/bin:"* ]]; then
    echo "note: $prefix/bin is not on PATH; the desktop entry works without it."
fi
