#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the two Windows release files (docs/release.md):
#
#   nimbus-<version>-windows-x86_64-setup.exe  the per-user installer
#                                              (packaging/windows/nimbus.nsi)
#   nimbus-<version>-windows-x86_64.zip        the portable copy
#
# Both hold the same files:
#
#   nimbus.exe
#   mpv.exe and the DLLs it loads    they sit beside nimbus.exe, which
#                                    looks for mpv.exe there
#   doc/                             LICENSE, LICENSES/, third-party.md,
#                                    THIRD-PARTY-CRATES.txt, README.md,
#                                    CHANGELOG.md
#   doc/mpv/                         NOTICE.txt and the licence files of
#                                    every mpv package
#
# Usage: scripts/package-windows.sh --exe FILE --mpv DIR --crates FILE
#                                   [--out DIR] [--makensis COMMAND] [--no-installer]
#
#   --exe     the nimbus.exe to ship
#   --mpv     the folder packaging/windows/fetch-mpv.sh wrote
#   --crates  THIRD-PARTY-CRATES.txt, from cargo-about for the Windows
#             target (docs/release.md)
#   --makensis  NSIS 3's compiler, makensis.exe (default: makensis on PATH)
#
# It runs in Git Bash on Windows, where it converts the paths it gives
# makensis.exe with cygpath; elsewhere --makensis must take the same
# paths, or --no-installer skips the installer.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

usage() {
    echo "usage: $0 --exe FILE --mpv DIR --crates FILE [--out DIR] [--makensis COMMAND] [--no-installer]" >&2
    exit 2
}

exe="" mpv="" crates="" out=dist makensis=makensis installer=1
while (($#)); do
    case "$1" in
    --exe | --mpv | --crates | --out | --makensis)
        [[ $# -ge 2 ]] || usage
        declare "${1#--}=$2"
        shift
        ;;
    --no-installer) installer=0 ;;
    *) usage ;;
    esac
    shift
done
[[ -n "$exe" && -n "$mpv" && -n "$crates" ]] || usage
if [[ ! -f "$exe" ]]; then
    echo "error: $exe is missing" >&2
    exit 1
fi
if [[ ! -f "$mpv/bin/mpv.exe" || ! -f "$mpv/doc/mpv/NOTICE.txt" ]]; then
    echo "error: $mpv is not a folder fetch-mpv.sh wrote" >&2
    exit 1
fi
if [[ ! -s "$crates" ]]; then
    echo "error: $crates is missing or empty" >&2
    exit 1
fi

version=$(cargo metadata --locked --no-deps --format-version 1 |
    jq -r '.packages[] | select(.name == "app") | .version')
if [[ -z "$version" || "$version" == null ]]; then
    echo "error: cannot read the app crate's version" >&2
    exit 1
fi
# The installer's file version takes numbers only: 0.1.0-beta.2 is 0.1.0.
numeric=${version%%[-+]*}
name="nimbus-$version-windows-x86_64"

mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d "${TMPDIR:-/tmp}/nimbus-package.XXXXXX")
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
mkdir -p "$root/doc/LICENSES"

cp "$exe" "$root/nimbus.exe"
cp "$mpv"/bin/* "$root/"
cp -R "$mpv/doc/mpv" "$root/doc/mpv"
cp LICENSE "$root/doc/LICENSE"
cp LICENSES/* "$root/doc/LICENSES/"
cp docs/third-party.md "$root/doc/third-party.md"
cp "$crates" "$root/doc/THIRD-PARTY-CRATES.txt"
for file in README.md CHANGELOG.md; do
    if [[ -f "$file" ]]; then
        cp "$file" "$root/doc/$file"
    fi
done

# Fixed times, so that the zip depends only on the files.
epoch=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
find "$root" -exec touch -d "@$epoch" {} +

zip="$out/$name.zip"
rm -f "$zip"
if command -v 7z >/dev/null; then
    (cd "$stage" && 7z a -tzip -mx=9 -bd -bso0 "$zip" "$name" >/dev/null)
else
    (cd "$stage" && bsdtar --format zip -cf "$zip" "$name")
fi
echo "$zip"

# $INSTDIR and ${STAGE} in the lists are NSIS's, not the shell's.
# shellcheck disable=SC2016
if ((installer)); then
    winpath() {
        if command -v cygpath >/dev/null; then cygpath -w "$1"; else printf '%s\n' "$1"; fi
    }
    # Every staged file by name, for the installer and the uninstaller: the
    # uninstaller removes those files, then the folders if they are empty.
    files="$stage/files.nsh"
    unfiles="$stage/unfiles.nsh"
    : >"$files"
    : >"$unfiles"
    while IFS= read -r dir; do
        rel=${dir#"$root"}
        sub=${rel//\//\\}
        printf 'SetOutPath "$INSTDIR%s"\n' "$sub" >>"$files"
        while IFS= read -r file; do
            base=${file##*/}
            if [[ "$base" == *[\"\$\`]* ]]; then
                echo "error: $file has a name NSIS cannot quote" >&2
                exit 1
            fi
            printf 'File "${STAGE}%s\\%s"\n' "$sub" "$base" >>"$files"
            printf 'Delete "$INSTDIR%s\\%s"\n' "$sub" "$base" >>"$unfiles"
        done < <(find "$dir" -mindepth 1 -maxdepth 1 -type f | LC_ALL=C sort)
    done < <(find "$root" -type d | LC_ALL=C sort)
    # Folders deepest first; the install folder itself is the uninstall
    # section's.
    while IFS= read -r dir; do
        rel=${dir#"$root"}
        printf 'RMDir "$INSTDIR%s"\n' "${rel//\//\\}" >>"$unfiles"
    done < <(find "$root" -mindepth 1 -type d | LC_ALL=C sort -r)

    "$makensis" -V2 \
        "-DVERSION=$version" \
        "-DNUMERIC=$numeric" \
        "-DSTAGE=$(winpath "$root")" \
        "-DFILES=$(winpath "$files")" \
        "-DUNFILES=$(winpath "$unfiles")" \
        "-DOUTFILE=$(winpath "$out/$name-setup.exe")" \
        "$(winpath "$PWD/packaging/windows/nimbus.nsi")"
    if [[ ! -s "$out/$name-setup.exe" ]]; then
        echo "error: makensis wrote no $out/$name-setup.exe" >&2
        exit 1
    fi
    echo "$out/$name-setup.exe"
fi
