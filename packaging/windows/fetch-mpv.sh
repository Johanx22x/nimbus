#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Downloads the mpv build pinned in packaging/windows/mpv.lock, checks
# every file against its SHA-256, and lays it out for the Windows package
# (docs/release.md):
#
#   <out>/bin/                mpv.exe and the DLLs it loads, which the
#                             package puts beside nimbus.exe
#   <out>/doc/mpv/NOTICE.txt  each package, its version, its licence and
#                             its source package
#   <out>/doc/mpv/licenses/   each package's licence files
#   <out>/source/             the source packages of the bundled files,
#                             the lock and the rebuild scripts
#   <out>/build-source/       the source packages of what the rebuilds
#                             compiled against, but for those in source/
#
# A `rebuild` line in the lock names a file that is built from its
# package's source package instead, by the script the line names, with the
# lock's pinned toolchain and the `sysroot` packages: libdvdread without
# libdvdcss, and FFmpeg without librtmp (docs/third-party.md). Every import
# of every bundled file is then checked: it must be bundled too, or a
# Windows DLL the lock lists.
#
# --source-tar NAME and --build-source-tar NAME also write <out>/NAME, a
# tar of source/ or of build-source/: the release assets that carry mpv's
# corresponding source.
#
# Usage: packaging/windows/fetch-mpv.sh --out DIR [--source-tar NAME]
#                                       [--build-source-tar NAME]
#
# Needs curl, bsdtar (libarchive), git and sha256sum, and for the rebuilds
# meson, ninja, make, patch, nasm, pkg-config and a host C compiler.
# MPV_MIRROR replaces the lock's mirror, for an MSYS2 mirror that holds the
# same files.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

lock=packaging/windows/mpv.lock
out=""
source_tar=""
build_source_tar=""
while (($#)); do
    case "$1" in
    --out)
        out=${2:?"--out needs a folder"}
        shift
        ;;
    --source-tar)
        source_tar=${2:?"--source-tar needs a file name"}
        shift
        ;;
    --build-source-tar)
        build_source_tar=${2:?"--build-source-tar needs a file name"}
        shift
        ;;
    *)
        echo "usage: $0 --out DIR [--source-tar NAME] [--build-source-tar NAME]" >&2
        exit 2
        ;;
    esac
    shift
done
if [[ -z "$out" ]]; then
    echo "usage: $0 --out DIR [--source-tar NAME] [--build-source-tar NAME]" >&2
    exit 2
fi
if [[ "$source_tar" == */* || "$build_source_tar" == */* ]]; then
    echo "error: --source-tar takes a file name, not a path" >&2
    exit 2
fi
for tool in curl bsdtar git sha256sum; do
    if ! command -v "$tool" >/dev/null; then
        echo "error: $tool is needed" >&2
        exit 1
    fi
done
if [[ -e "$out/bin" || -e "$out/doc" || -e "$out/source" || -e "$out/build-source" ]]; then
    echo "error: $out already holds a fetched build; use an empty folder" >&2
    exit 1
fi

mirror=$(awk '$1 == "mirror" { print $2 }' "$lock")
mirror=${MPV_MIRROR:-$mirror}
if [[ -z "$mirror" ]]; then
    echo "error: $lock names no mirror" >&2
    exit 1
fi

cache="$out/.cache"
mkdir -p "$cache/sysroot-packages" "$out/bin" "$out/doc/mpv/licenses" "$out/source" "$out/build-source"

# A downloaded file is kept only once its checksum matches the lock.
declare -A checksum=()
fetch() {
    local path=$1 sum=$2 dir=$3
    local file="$dir/${path##*/}"
    if [[ -f "$file" ]] && echo "$sum  $file" | sha256sum --check --status; then
        return
    fi
    curl -fsSL --retry 5 --retry-all-errors --speed-limit 10000 --speed-time 60 \
        -o "$file.part" "$mirror/$path"
    if ! echo "$sum  $file.part" | sha256sum --check --status; then
        echo "error: $path does not match its SHA-256 in $lock" >&2
        rm -f "$file.part"
        exit 1
    fi
    mv "$file.part" "$file"
}

# Pass 1: download and check every binary and source package.
packages=()
while read -r kind binary binary_sum source source_sum _; do
    [[ "$kind" == pkg ]] || continue
    if [[ ! "$binary_sum" =~ ^[0-9a-f]{64}$ || ! "$source_sum" =~ ^[0-9a-f]{64}$ ]]; then
        echo "error: a pkg line in $lock has a malformed checksum" >&2
        exit 1
    fi
    echo "fetching ${binary##*/}"
    fetch "$binary" "$binary_sum" "$cache"
    if [[ -z "${checksum[$source]:-}" ]]; then
        echo "fetching ${source##*/}"
        fetch "$source" "$source_sum" "$out/source"
        checksum[$source]=$source_sum
    fi
    packages+=("$binary $source")
done <"$lock"
if ((${#packages[@]} == 0)); then
    echo "error: $lock pins no package" >&2
    exit 1
fi

# The packages the rebuilds compile against, laid out as a sysroot, and
# their source packages.
sysroot="$cache/sysroot"
mkdir -p "$sysroot"
while read -r kind binary binary_sum source source_sum _; do
    [[ "$kind" == sysroot ]] || continue
    if [[ ! "$binary_sum" =~ ^[0-9a-f]{64}$ || ! "$source_sum" =~ ^[0-9a-f]{64}$ ]]; then
        echo "error: a sysroot line in $lock has a malformed checksum" >&2
        exit 1
    fi
    echo "fetching ${binary##*/}"
    fetch "$binary" "$binary_sum" "$cache/sysroot-packages"
    bsdtar -xf "$cache/sysroot-packages/${binary##*/}" -C "$sysroot" --exclude '.*'
    if [[ -z "${checksum[$source]:-}" ]]; then
        echo "fetching ${source##*/}"
        fetch "$source" "$source_sum" "$out/build-source"
        checksum[$source]=$source_sum
    fi
done <"$lock"

# The package's name, version and licence, from its .PKGINFO.
pkginfo() {
    bsdtar -xOf "$cache/${1##*/}" .PKGINFO | awk -v key="$2" '
        $1 == key && $2 == "=" { sub(/^[^=]*= /, ""); values = values (values ? " " : "") $0 }
        END { print values }'
}

# Pass 2: the files to bundle, each from its checked package, or rebuilt
# from its checked source package.
declare -A source_of=()
for entry in "${packages[@]}"; do
    read -r binary source <<<"$entry"
    source_of[$binary]=$source
done
toolchain=""
read -r _ toolchain_url toolchain_sum _ < <(awk '$1 == "toolchain"' "$lock") || true
files=0
rebuilt=()
while read -r kind binary path script_name _; do
    [[ "$kind" == file || "$kind" == rebuild ]] || continue
    if [[ "$path" != ucrt64/bin/* || "$path" == *..* || "$path" == */*/*/* ]]; then
        echo "error: $lock lists $path, outside ucrt64/bin/" >&2
        exit 1
    fi
    dll=${path##*/}
    if [[ "$kind" == file ]]; then
        bsdtar -xOf "$cache/${binary##*/}" "$path" >"$out/bin/$dll"
    else
        script="packaging/windows/${script_name:-}"
        if [[ "${script_name:-}" != build-*.sh || ! -x "$script" || -z "${source_of[$binary]:-}" ]]; then
            echo "error: $lock rebuilds $dll with '${script_name:-}', which is not a build script here" >&2
            exit 1
        fi
        if [[ -z "$toolchain" ]]; then
            url=${toolchain_url:-} sum=${toolchain_sum:-}
            if [[ -z "${url:-}" || ! "${sum:-}" =~ ^[0-9a-f]{64}$ ]]; then
                echo "error: $lock pins no toolchain for the rebuilds" >&2
                exit 1
            fi
            echo "fetching ${url##*/}"
            curl -fsSL --retry 5 --retry-all-errors -o "$cache/${url##*/}" "$url"
            if ! echo "$sum  $cache/${url##*/}" | sha256sum --check --status; then
                echo "error: ${url##*/} does not match its SHA-256 in $lock" >&2
                exit 1
            fi
            mkdir -p "$cache/toolchain"
            bsdtar -xf "$cache/${url##*/}" -C "$cache/toolchain" --strip-components 1
            toolchain="$cache/toolchain"
        fi
        # One run per package: FFmpeg's script builds all its DLLs at once.
        built="$cache/rebuilt/${binary##*/}"
        if [[ ! -d "$built" ]]; then
            echo "rebuilding ${source_of[$binary]##*/} with $script_name"
            "$script" --source "$out/source/${source_of[$binary]##*/}" --sysroot "$sysroot" \
                --toolchain "$toolchain" --out "$built" >/dev/null
            cp "$script" "$out/source/"
            rebuilt+=("$binary $script_name")
        fi
        if [[ ! -f "$built/$dll" ]]; then
            echo "error: $script_name did not build $dll" >&2
            exit 1
        fi
        cp "$built/$dll" "$out/bin/$dll"
    fi
    files=$((files + 1))
done <"$lock"
if [[ ! -s "$out/bin/mpv.exe" ]]; then
    echo "error: $lock does not bundle mpv.exe" >&2
    exit 1
fi

# Every import is bundled or a Windows DLL the lock names, so that nothing
# dropped (libdvdcss, librtmp) is needed and nothing else is missing.
objdump=objdump
if [[ -n "$toolchain" ]]; then objdump="$toolchain/bin/llvm-objdump"; fi
declare -A have=()
for file in "$out"/bin/*; do
    name=${file##*/}
    have[${name,,}]=1
done
while read -r kind dll _; do
    if [[ "$kind" == system ]]; then have[${dll,,}]=1; fi
done <"$lock"
missing=""
for file in "$out"/bin/*; do
    while read -r dll; do
        if [[ -z "${have[$dll]:-}" ]]; then missing+="  ${file##*/} imports $dll"$'\n'; fi
    done < <("$objdump" -p "$file" | awk '/DLL Name:/ { print tolower($3) }')
done
if [[ -n "$missing" ]]; then
    echo "error: imports that are neither bundled nor Windows's:" >&2
    printf '%s' "$missing" >&2
    exit 1
fi

# Pass 3: licence files, from the package or else from its source.
notice="$out/doc/mpv/NOTICE.txt"
mpv_version=$(pkginfo "$(awk '$1 == "pkg" && $2 ~ /-mpv-[0-9]/ { print $2 }' "$lock")" pkgver)
{
    echo "mpv for Windows, bundled with Nimbus"
    echo
    echo "mpv.exe (mpv $mpv_version) and the DLLs beside it come from MSYS2 UCRT64"
    echo "packages, unchanged, except the ones marked \"rebuilt\" below, which"
    echo "Nimbus builds from the same MSYS2 source package with the script beside"
    echo "it in the source asset. Each one's exact corresponding source is its"
    echo "MSYS2 source package, published with the same Nimbus release in the"
    echo "asset whose name ends in -windows-mpv-source.tar; the source packages"
    echo "of what the rebuilds compiled against are in the asset whose name ends"
    echo "in -windows-mpv-build-source.tar. The licence files of each package"
    echo "are in licenses/<package>/. The packages:"
    echo
    printf '%-50s %-28s %s\n' "Package" "Version" "Licence"
} >"$notice"
for entry in "${packages[@]}"; do
    read -r binary source <<<"$entry"
    name=$(pkginfo "$binary" pkgname)
    version=$(pkginfo "$binary" pkgver)
    licence=$(pkginfo "$binary" license)
    printf '%-50s %-28s %s\n' "$name" "$version" "$licence" >>"$notice"
    printf '%-50s source: %s\n' "" "${source##*/}" >>"$notice"
    for entry_rebuilt in "${rebuilt[@]}"; do
        if [[ "${entry_rebuilt%% *}" == "$binary" ]]; then
            printf '%-50s rebuilt by Nimbus from that source with %s\n' "" "${entry_rebuilt#* }" >>"$notice"
        fi
    done
    dest="$out/doc/mpv/licenses/$name"
    mkdir -p "$dest"
    if grep -q '^ucrt64/share/licenses/.*[^/]$' < <(bsdtar -tf "$cache/${binary##*/}"); then
        bsdtar -xf "$cache/${binary##*/}" -C "$dest" --strip-components 3 'ucrt64/share/licenses/*'
    fi
done
while read -r kind binary source inner member _; do
    [[ "$kind" == licence ]] || continue
    name=$(pkginfo "$binary" pkgname)
    dest="$out/doc/mpv/licenses/$name/${member##*/}"
    if [[ "$inner" == git:* ]]; then
        # A bare repository in the source package, at the pinned commit.
        repo=${inner#git:}
        commit=${repo##*@}
        repo=${repo%@*}
        if [[ ! -d "$cache/$repo" ]]; then
            bsdtar -xf "$out/source/${source##*/}" -C "$cache" "$repo"
        fi
        git --git-dir "$cache/$repo" show "$commit:$member" >"$dest"
    else
        bsdtar -xOf "$out/source/${source##*/}" "$inner" | bsdtar -xOf - "$member" >"$dest"
    fi
done <"$lock"
for entry in "${packages[@]}"; do
    read -r binary _ <<<"$entry"
    name=$(pkginfo "$binary" pkgname)
    if [[ -z "$(find "$out/doc/mpv/licenses/$name" -type f -print -quit)" ]]; then
        echo "error: no licence file for $name" >&2
        exit 1
    fi
done

cp "$lock" "$out/source/mpv.lock"
cat >"$out/source/README.txt" <<EOF
The exact corresponding source of the mpv build bundled with Nimbus for
Windows: one MSYS2 source package (makepkg --allsource) for each binary
package listed in mpv.lock, which pins both by SHA-256. Each holds the
PKGBUILD, the patches and the upstream sources it was built from; see
https://www.msys2.org/ for how to rebuild one. The build-*.sh scripts
rebuild the DLLs mpv.lock marks "rebuild" from those source packages, as
the Windows release does, against the packages mpv.lock marks "sysroot";
the source packages of those are in the -build-source.tar asset, but for
the ones already here.
EOF

# A source package both lists name is kept in source/ only.
for file in "$out"/build-source/*; do
    if [[ -f "$out/source/${file##*/}" ]]; then rm -f "$file"; fi
done
epoch=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
write_tar() {
    tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$epoch" \
        --format=gnu -C "$out" -cf "$out/$1" "$2"
    echo "$out/$1"
}
if [[ -n "$source_tar" ]]; then write_tar "$source_tar" source; fi
if [[ -n "$build_source_tar" ]]; then write_tar "$build_source_tar" build-source; fi
rm -rf "$cache"
echo "mpv $mpv_version: $files files from ${#packages[@]} packages in $out/bin"
