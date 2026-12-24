#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Tests the Windows release files on a Windows machine, in Git Bash: the
# release workflow runs it on a throwaway runner. It installs for the
# current user and uninstalls again, so do not run it where Nimbus is
# installed.
#
# Usage: packaging/windows/test-install.sh SETUP.EXE ZIP --expect-version V
#
# - The zip: unpacked in a temporary folder, `nimbus.exe --version` names
#   V, and the bundled `mpv.exe --version` runs.
# - The installer, run silently: the files are in
#   %LOCALAPPDATA%\Programs\Nimbus, the Start menu shortcut exists, the
#   nimbus:// scheme opens the installed nimbus.exe, and the installed
#   copy runs, also after installing over it.
# - The uninstaller, run silently: the files, the shortcut and the scheme
#   are gone.

set -euo pipefail

setup="" zip="" expect=""
while (($#)); do
    case "$1" in
    --expect-version)
        expect=${2:?"--expect-version needs a version"}
        shift
        ;;
    *.exe) setup=$1 ;;
    *.zip) zip=$1 ;;
    *)
        echo "usage: $0 SETUP.EXE ZIP --expect-version V" >&2
        exit 2
        ;;
    esac
    shift
done
if [[ -z "$setup" || -z "$zip" || -z "$expect" ]]; then
    echo "usage: $0 SETUP.EXE ZIP --expect-version V" >&2
    exit 2
fi
for tool in reg cygpath 7z; do
    if ! command -v "$tool" >/dev/null; then
        echo "error: $tool is needed; run this in Git Bash on Windows" >&2
        exit 1
    fi
done

fail() {
    echo "error: $*" >&2
    exit 1
}

# Runs a native program without Git Bash rewriting its /switches.
native() {
    MSYS2_ARG_CONV_EXCL='*' "$@"
}

check_runs() {
    local dir=$1 out
    out=$("$dir/nimbus.exe" --version) || fail "$dir/nimbus.exe --version failed"
    [[ "$out" == *"$expect"* ]] || fail "$dir/nimbus.exe --version printed '$out', not $expect"
    out=$("$dir/mpv.exe" --no-config --version) || fail "$dir/mpv.exe --version failed"
    [[ "$out" == "mpv "* ]] || fail "$dir/mpv.exe --version printed '${out%%$'\n'*}'"
    echo "ok: $dir runs (${out%%$'\n'*})"
}

key='HKCU\Software\Classes\nimbus'
apps='HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Nimbus'
app=$(cygpath -u "$LOCALAPPDATA")/Programs/Nimbus
shortcut=$(cygpath -u "$APPDATA")"/Microsoft/Windows/Start Menu/Programs/Nimbus.lnk"
if [[ -e "$app" ]] || native reg query "$key" >/dev/null 2>&1; then
    fail "Nimbus is already installed for this user; this test would remove it"
fi

# 1. The portable zip.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
7z x -bd -bso0 -o"$tmp" "$zip" >/dev/null
unpacked=("$tmp"/*/)
((${#unpacked[@]} == 1)) || fail "the zip does not hold exactly one folder"
for file in nimbus.exe mpv.exe doc/LICENSE doc/THIRD-PARTY-CRATES.txt doc/mpv/NOTICE.txt; do
    [[ -s "${unpacked[0]}$file" ]] || fail "the zip has no $file"
done
check_runs "${unpacked[0]%/}"

# 2. The installer.
native "$setup" /S || fail "the installer failed"
for file in nimbus.exe mpv.exe uninstall.exe doc/LICENSE doc/mpv/NOTICE.txt; do
    [[ -s "$app/$file" ]] || fail "the install has no $file"
done
[[ -f "$shortcut" ]] || fail "no Start menu shortcut at $shortcut"
command=$(native reg query "$key\\shell\\open\\command" /ve) || fail "$key has no open command"
want="\"$(cygpath -w "$app")\\nimbus.exe\" \"%1\""
[[ "$command" == *"$want"* ]] || fail "the open command is not $want: $command"
native reg query "$key" /v "URL Protocol" >/dev/null || fail "$key is not marked as a URL protocol"
native reg query "$apps" /v UninstallString >/dev/null || fail "no entry in Settings > Apps ($apps)"
echo "ok: installed in $app, with the shortcut and the nimbus:// scheme"
check_runs "$app"

# Again over the first: an update in place runs the old uninstaller first.
native "$setup" /S || fail "installing over the first install failed"
check_runs "$app"
native reg query "$apps" /v UninstallString >/dev/null || fail "the update lost the Settings > Apps entry"

# 3. The uninstaller. It copies itself away and returns at once, so wait
# for it to finish.
native "$app/uninstall.exe" /S || fail "the uninstaller failed"
for _ in $(seq 120); do
    if [[ ! -e "$app/nimbus.exe" && ! -e "$app/uninstall.exe" ]] &&
        ! native reg query "$key" >/dev/null 2>&1; then
        break
    fi
    sleep 1
done
[[ ! -e "$app/nimbus.exe" ]] || fail "the uninstaller left $app/nimbus.exe"
[[ ! -e "$shortcut" ]] || fail "the uninstaller left the shortcut"
for left in "$key" "$apps"; do
    if native reg query "$left" >/dev/null 2>&1; then
        fail "the uninstaller left $left"
    fi
done
leftover=$(find "$app" -type f 2>/dev/null | head -5 || true)
[[ -z "$leftover" ]] || fail "the uninstaller left files: $leftover"
echo "ok: uninstalled without leftovers"
