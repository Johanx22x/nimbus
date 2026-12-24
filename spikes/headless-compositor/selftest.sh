#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks the harness itself: the stack offers what the spikes need, a
# dmabuf on a subsurface reaches the output (and its absence is seen),
# and every guard refuses when it should. Run after
# `cargo build --release` in this directory (CARGO_TARGET_DIR honoured).

set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bin="${CARGO_TARGET_DIR:-$here/target}/release"
base="${TMPDIR:-/var/tmp}/hc-selftest"
rm -rf "$base"
mkdir -p "$base"
fails=0

expect() {
    # expect NAME WANTED_EXIT run.sh-args...
    local name="$1" want="$2" got
    shift 2
    "$here/run.sh" --settle 0 --out "$base/$name" "$@" >/dev/null 2>"$base/$name.err"
    got=$?
    if [[ $got == "$want" ]]; then
        echo "ok   $name (exit $got)"
    else
        echo "FAIL $name: exit $got, wanted $want (see $base/$name)"
        fails=$((fails + 1))
    fi
}

expect check-niri 0 "$bin/hc-check"
expect check-labwc 0 --target labwc "$bin/hc-check"
expect smoke-niri 0 --capture "$bin/hc-smoke"
expect smoke-niri-no-child 1 "$bin/hc-smoke" --skip-child
expect smoke-labwc 0 --target labwc "$bin/hc-smoke"
# A test that kills the compositor must come back as 70, not as its own
# status. HC_NIRI_PID is the niri this run started (SIGKILL, so that
# no core dump lands in the host's journal).
expect compositor-killed 70 /usr/bin/bash -c 'kill -KILL "$HC_NIRI_PID"'
# Guards.
expect guard-owner-socket 72 --poison-guard /usr/bin/true
XDG_RUNTIME_DIR="$base" expect guard-runtime-inside-owner 72 /usr/bin/true
expect guard-hidden-binary 72 /dev/null

((fails == 0)) && echo "selftest: all passed" || echo "selftest: $fails failed"
exit $((fails > 0))
