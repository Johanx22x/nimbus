#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs one S5b case many times in fresh headless compositors and watches
# niri for an event-loop stall: its log (debug level, written every frame
# while video plays) not growing for STALL_S seconds. On a stall it dumps,
# for every process the run started (labwc, niri, s5b, s5b-helper), each
# thread's state, wchan, syscall and kernel stack where readable, then
# user stacks with eu-stack and gdb. Only processes under the run.sh this
# script started are touched, by PID.
#
#   ./stall-loop.sh OUT_DIR RUNS [s5b args...]
# Output: OUT_DIR/<n>/ per run (harness output, stall-*.txt on a stall)
# and one line per run on stdout.

set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out=$1
runs=$2
shift 2
bin="${CARGO_TARGET_DIR:-$here/target}/release/s5b"
harness="$here/../headless-compositor/run.sh"
stall_s=${STALL_S:-2.5}
mkdir -p "$out"

descendants() {
    local p=$1 c
    # shellcheck disable=SC2013 # the children files are lists of words
    for c in $(cat /proc/"$p"/task/*/children 2>/dev/null); do
        echo "$c"
        descendants "$c"
    done
}

dump() {
    local root=$1 file=$2 p t
    {
        echo "== stall dump at $(date +%T.%N)"
        for p in $(descendants "$root"); do
            [[ -r /proc/$p/comm ]] || continue
            echo "### pid $p $(cat /proc/"$p"/comm 2>/dev/null)"
            for t in /proc/"$p"/task/*; do
                echo "  tid ${t##*/} $(cat "$t"/comm 2>/dev/null)" \
                    "state=$(awk '{print $3}' "$t"/stat 2>/dev/null)" \
                    "wchan=$(cat "$t"/wchan 2>/dev/null)" \
                    "syscall=$(cat "$t"/syscall 2>/dev/null)"
                sed 's/^/      /' "$t"/stack 2>/dev/null || true
            done
        done
    } >"$file" 2>&1
    for p in $(descendants "$root"); do
        case "$(cat /proc/"$p"/comm 2>/dev/null)" in
        niri | s5b | s5b-helper)
            echo "### eu-stack $p $(cat /proc/"$p"/comm)" >>"$file"
            timeout 30 eu-stack -p "$p" >>"$file" 2>&1 || true
            ;;
        esac
    done
    for p in $(descendants "$root"); do
        if [[ "$(cat /proc/"$p"/comm 2>/dev/null)" == niri ]]; then
            echo "### gdb $p niri" >>"$file"
            timeout 60 gdb -q -batch -p "$p" -ex 'thread apply all bt' >>"$file" 2>&1 || true
        fi
    done
}

for ((i = 1; i <= runs; i++)); do
    d="$out/$i"
    "$harness" --settle 1 --timeout "${RUN_TIMEOUT:-90}" --out "$d" "$bin" "$@" >/dev/null 2>&1 &
    root=$!
    log="$d/niri.log"
    last=-1
    since=$(date +%s.%N)
    stalled=0
    while kill -0 "$root" 2>/dev/null; do
        sleep 0.25
        size=$(stat -c %s "$log" 2>/dev/null || echo 0)
        now=$(date +%s.%N)
        if [[ $size != "$last" ]]; then
            last=$size
            since=$now
            continue
        fi
        # Only count a stall while the test client still runs (not during
        # start-up or teardown).
        comms=$(for p in $(descendants "$root"); do cat /proc/"$p"/comm 2>/dev/null || true; done)
        grep -qx s5b <<<"$comms" || continue
        if awk -v a="$now" -v b="$since" -v s="$stall_s" 'BEGIN{exit !(a-b>s)}'; then
            stalled=$((stalled + 1))
            if ((stalled <= 2)); then
                dump "$root" "$d/stall-$stalled-a.txt"
                sleep 1
                dump "$root" "$d/stall-$stalled-b.txt"
            fi
            # Count the next stall only after the log moves again.
            since=$now
            last=-2
        fi
    done
    wait "$root" || true
    echo "run $i stalled=$stalled $(grep -h niri_responsive "$d/result" 2>/dev/null)"
done
