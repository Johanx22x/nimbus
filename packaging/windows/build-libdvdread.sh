#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Rebuilds libdvdread-8.dll without libdvdcss, from MSYS2's own source
# package of the libdvdread that packaging/windows/mpv.lock pins
# (docs/third-party.md).
#
# MSYS2's libdvdread links libdvdcss, which circumvents DVD encryption, and
# mpv.exe imports libdvdread directly, so neither can simply be left out.
# This build is the same upstream release, configured as MSYS2 configures
# it except for `-Dlibdvdcss=disabled`, so the bundle carries no libdvdcss.
# (libdvdread would still load one at run time if a user put it beside
# mpv.exe; Nimbus never ships it.)
#
# Usage: packaging/windows/build-libdvdread.sh --source FILE --sysroot DIR
#                                              --toolchain DIR --out DIR
#
#   --source     mingw-w64-libdvdread-<version>.src.tar.zst, as fetch-mpv.sh
#                checked it
#   --toolchain  an llvm-mingw UCRT toolchain for x86_64 (the release
#                workflow pins one by SHA-256)
#   --sysroot    unused: libdvdread needs nothing but Windows (it is the
#                interface every rebuild script takes, fetch-mpv.sh)
#   --out        the folder to write the DLL to
#
# Needs bsdtar, meson and ninja.

set -euo pipefail

source="" sysroot="" toolchain="" out=""
while (($#)); do
    case "$1" in
    --source | --sysroot | --toolchain | --out)
        [[ $# -ge 2 ]] || { echo "$1 needs a value" >&2; exit 2; }
        declare "${1#--}=$2"
        shift
        ;;
    *)
        echo "usage: $0 --source FILE --sysroot DIR --toolchain DIR --out DIR" >&2
        exit 2
        ;;
    esac
    shift
done
if [[ -z "$source" || -z "$sysroot" || -z "$toolchain" || -z "$out" ]]; then
    echo "usage: $0 --source FILE --sysroot DIR --toolchain DIR --out DIR" >&2
    exit 2
fi
toolchain=$(cd "$toolchain" && pwd)
for tool in bsdtar meson ninja; do
    if ! command -v "$tool" >/dev/null; then
        echo "error: $tool is needed" >&2
        exit 1
    fi
done
cc="$toolchain/bin/x86_64-w64-mingw32-clang"
if [[ ! -x "$cc" ]]; then
    echo "error: $toolchain has no x86_64-w64-mingw32-clang" >&2
    exit 1
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/libdvdread.XXXXXX")
trap 'rm -rf "$work"' EXIT

# The upstream tarball inside the source package; MSYS2 applies no patch.
bsdtar -xf "$source" -C "$work"
tarballs=("$work"/mingw-w64-libdvdread/libdvdread-*.tar.gz)
if ((${#tarballs[@]} != 1)) || [[ ! -f "${tarballs[0]}" ]]; then
    echo "error: $source holds no single libdvdread tarball" >&2
    exit 1
fi
if grep -q '\.patch' <(bsdtar -tf "$source"); then
    echo "error: $source carries patches this build does not apply" >&2
    exit 1
fi
bsdtar -xf "${tarballs[0]}" -C "$work"
src=("$work"/libdvdread-*/)

cat >"$work/cross.ini" <<EOF
[binaries]
c = '$cc'
ar = '$toolchain/bin/x86_64-w64-mingw32-ar'
strip = '$toolchain/bin/x86_64-w64-mingw32-strip'
windres = '$toolchain/bin/x86_64-w64-mingw32-windres'

[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF

# MSYS2's options (PKGBUILD) but libdvdcss; release, not plain, so that
# the build is optimised without MSYS2's makepkg flags.
meson setup "$work/build" "${src[0]}" \
    --cross-file "$work/cross.ini" \
    --wrap-mode=nodownload \
    --buildtype=release \
    --strip \
    -Ddefault_library=shared \
    -Dlibdvdcss=disabled >/dev/null
ninja -C "$work/build" >/dev/null

dll=("$work"/build/src/libdvdread-*.dll)
if ((${#dll[@]} != 1)) || [[ ! -f "${dll[0]}" ]]; then
    echo "error: the build wrote no single libdvdread DLL" >&2
    exit 1
fi
imports=$("$toolchain/bin/llvm-objdump" -p "${dll[0]}" | awk '/DLL Name:/ { print tolower($3) }')
if grep -q dvdcss <<<"$imports"; then
    echo "error: the rebuilt libdvdread still imports libdvdcss" >&2
    exit 1
fi
mkdir -p "$out"
cp "${dll[0]}" "$out/"
echo "$out/${dll[0]##*/}"
