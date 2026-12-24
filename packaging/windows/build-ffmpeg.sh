#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Rebuilds FFmpeg's DLLs without librtmp, from MSYS2's own source package
# of the FFmpeg that packaging/windows/mpv.lock pins (docs/third-party.md).
#
# MSYS2's FFmpeg links librtmp (rtmpdump), which implements an encrypted
# RTMP handshake that has been treated as circumvention, and avformat
# imports it directly. Nimbus never plays RTMP. This build is the same
# release with MSYS2's patches and configure options, except that
# `--enable-librtmp` is left out (FFmpeg's own RTMP code stays, unused),
# that the programs and the static libraries are not built (only the DLLs
# are shipped), and that the toolchain's C++ runtime, which avfilter's few
# C++ files need, is linked in rather than shipped as more DLLs.
#
# Usage: packaging/windows/build-ffmpeg.sh --source FILE --sysroot DIR
#                                          --toolchain DIR --out DIR
#
#   --source     mingw-w64-ffmpeg-<version>.src.tar.zst, as fetch-mpv.sh
#                checked it
#   --sysroot    a folder holding ucrt64/{include,lib} of the pinned MSYS2
#                packages FFmpeg builds against (fetch-mpv.sh lays it out)
#   --toolchain  an llvm-mingw UCRT toolchain for x86_64
#   --out        the folder to write the DLLs to
#
# Needs bsdtar, patch, make, nasm and pkg-config.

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
for tool in bsdtar patch make nasm pkg-config; do
    if ! command -v "$tool" >/dev/null; then
        echo "error: $tool is needed" >&2
        exit 1
    fi
done
sysroot=$(cd "$sysroot" && pwd)
toolchain=$(cd "$toolchain" && pwd)
mkdir -p "$out"
out=$(cd "$out" && pwd)
host=x86_64-w64-mingw32
if [[ ! -x "$toolchain/bin/$host-clang" ]]; then
    echo "error: $toolchain has no $host-clang" >&2
    exit 1
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/ffmpeg.XXXXXX")
trap 'rm -rf "$work"' EXIT

# MSYS2's prepare(): its pathtools and its one patch.
bsdtar -xf "$source" -C "$work"
pkg="$work/mingw-w64-ffmpeg"
tarballs=("$pkg"/ffmpeg-*.tar.xz)
if ((${#tarballs[@]} != 1)) || [[ ! -f "${tarballs[0]}" ]]; then
    echo "error: $source holds no single FFmpeg tarball" >&2
    exit 1
fi
bsdtar -xf "${tarballs[0]}" -C "$work"
srcs=("$work"/ffmpeg-*/)
src=${srcs[0]%/}
cp "$pkg"/pathtools.c "$pkg"/pathtools.h "$src/libavfilter/"
patches=("$pkg"/*.patch)
for p in "${patches[@]}"; do
    patch -d "$src" -Nbp1 -s -i "$p"
done
# The options MSYS2's build() passes, read from the PKGBUILD so that a new
# source package cannot drift from this list unnoticed.
mapfile -t msys2 < <(sed -n '/common_config+=(/,/)/p' "$pkg/PKGBUILD" |
    grep -o -- '--[a-z0-9_-]*\(=[^ ]*\)\?' | sort -u)
if ((${#msys2[@]} < 40)) || [[ " ${msys2[*]} " != *" --enable-librtmp "* ]]; then
    echo "error: cannot read MSYS2's configure options from its PKGBUILD" >&2
    exit 1
fi
options=()
for option in "${msys2[@]}"; do
    [[ "$option" == --enable-librtmp ]] || options+=("$option")
done

export PATH="$toolchain/bin:$PATH"
export PKG_CONFIG_LIBDIR="$sysroot/ucrt64/lib/pkgconfig"
export PKG_CONFIG_SYSROOT_DIR="$sysroot"
unset PKG_CONFIG_PATH
export GIT_DIR=/dev/null

mkdir -p "$work/build"
(
    cd "$work/build"
    "$src/configure" \
        --prefix=/ucrt64 \
        --enable-cross-compile \
        --target-os=mingw32 \
        --arch=x86_64 \
        --cross-prefix="$host-" \
        --cc="$host-clang" \
        --cxx="$host-clang++" \
        --pkg-config=pkg-config \
        --extra-cflags="-I$sysroot/ucrt64/include" \
        --extra-ldflags="-L$sysroot/ucrt64/lib -static-libstdc++ -static-libgcc" \
        "${options[@]}" \
        --enable-shared \
        --disable-static \
        --disable-programs \
        --logfile=config.log >/dev/null || {
        tail -40 config.log >&2
        exit 1
    }
    make -s -j"${CARGO_BUILD_JOBS:-4}" >/dev/null
    make -s DESTDIR="$work/install" install >/dev/null
)

dlls=("$work"/install/ucrt64/bin/*.dll)
if ((${#dlls[@]} < 7)); then
    echo "error: the build wrote ${#dlls[@]} DLLs, not FFmpeg's seven" >&2
    exit 1
fi
for dll in "${dlls[@]}"; do
    "$toolchain/bin/$host-strip" "$dll"
    if grep -qi 'DLL Name: librtmp' < <("$toolchain/bin/llvm-objdump" -p "$dll"); then
        echo "error: ${dll##*/} still imports librtmp" >&2
        exit 1
    fi
    cp "$dll" "$out/"
    echo "$out/${dll##*/}"
done
