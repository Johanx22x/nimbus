#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The S5d live matrix on the disposable headless compositor
# (spikes/headless-compositor/run.sh): every case and every request
# (create, create_immed) gets a fresh compositor, so one crash cannot
# hide another. NVIDIA buffers only (plus udmabuf/memfd, which the
# compositor imports on the NVIDIA GPU); no Intel node exists in the
# sandbox.
#
# Usage: headless-matrix.sh [--settle SECS] [case-id...]
# Needs: cargo build --release --bin probe (CARGO_TARGET_DIR honoured).
# Output: a Markdown table on stdout; per-run dirs under $TMPDIR/s5d-matrix.

set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
harness="$here/../headless-compositor/run.sh"
probe="${CARGO_TARGET_DIR:-$here/target}/release/probe"
[[ -x $probe ]] || { echo "build the probe first: $probe" >&2; exit 2; }
settle=5
if [[ ${1:-} == --settle ]]; then settle="$2"; shift 2; fi
base="${TMPDIR:-/var/tmp}/s5d-matrix"
rm -rf "$base"
mkdir -p "$base"

"$harness" --udmabuf --settle 0 --out "$base/list" "$probe" --list >/dev/null 2>&1
ids=("$@")
if ((${#ids[@]} == 0)); then
    mapfile -t ids < <(cut -f1 "$base/list/test.stdout")
fi

# One cell: the probe's verdict for that request, and what happened to
# the compositor afterwards.
cell() {
    local dir="$1" col="$2" status="$3" row verdict comp imports
    row="$(grep '^| ' "$dir/test.stdout" | tail -n1 || true)"
    verdict="$(awk -F' \\| ' -v c="$col" '{print $c}' <<<"$row" | sed 's/ |$//')"
    [[ -n $verdict ]] || verdict="probe exit $(grep '^test_exit=' "$dir/result" | cut -d= -f2)"
    if [[ $status == 70 ]]; then
        comp="**compositor died**: $(grep -E '^(niri|labwc)_(alive|status|responsive)=' "$dir/result" | tr '\n' ' ')"
    else
        comp="compositor ok"
    fi
    imports="$(grep -c 'error importing dmabuf' "$dir/niri.log" || true)"
    echo "$verdict; $comp; import errors $imports"
}

echo "| id | case | validator | create | create_immed |"
echo "|---|---|---|---|---|"
for id in "${ids[@]}"; do
    what="$(awk -F'\t' -v i="$id" '$1==i {print $2}' "$base/list/test.stdout")"
    cells=()
    validator=""
    for mode in create immed; do
        dir="$base/$id-$mode"
        set +e
        "$harness" --udmabuf --settle "$settle" --out "$dir" \
            "$probe" --may-crash-compositor --case "$id" --mode "$mode" >/dev/null 2>&1
        status=$?
        set -e
        col=4
        [[ $mode == immed ]] && col=5
        cells+=("$(cell "$dir" "$col" "$status")")
        [[ -n $validator ]] || validator="$(grep '^| ' "$dir/test.stdout" | tail -n1 | awk -F' \\| ' '{print $3}')"
    done
    echo "| $id | $what | $validator | ${cells[0]} | ${cells[1]} |"
done
