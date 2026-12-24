#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails if Nimbus's app links the render crate (ADR 0034). Rendering, EGL
# and libmpv live in the player helper, a process of its own in a
# sandbox; the app only receives its frames.
#
# Two checks, from both ends of the graph, with every feature on so a
# dependency behind a feature is seen too:
# - `cargo tree -i render`: the only workspace crate that depends on
#   render, directly or not, is the helper (dev-dependencies aside: the
#   helper's tests read frames back);
# - `cargo tree -p app`: neither render nor the helper is in the app's
#   graph.
#
# With `--binary PATH` (CI's test job, after building the app), a third:
# the built app's dynamic section names neither libmpv nor libgbm, so a
# link added outside cargo's graph (a build script, a linker flag) is
# caught too.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

edges=normal,build
bad=0

dependents=$(cargo tree --locked --workspace --all-features -e "$edges" -i render --prefix none |
    awk '{print $1}' | sort -u)
for crate in $dependents; do
    case "$crate" in
    render | helper) ;;
    *)
        echo "error: $crate depends on the render crate; only the helper may" >&2
        bad=1
        ;;
    esac
done

if cargo tree --locked -p app --all-features -e "$edges" --prefix none |
    awk '{print $1}' | grep -qxE 'render|helper'; then
    echo "error: the app links the render crate or the helper" >&2
    bad=1
fi

if [[ "${1:-}" == "--binary" ]]; then
    binary=${2:?"--binary needs the app's path"}
    needed=$(readelf -d "$binary" | awk '/\(NEEDED\)/ {print $NF}' | tr -d '[]')
    if [[ -z "$needed" ]]; then
        echo "error: no NEEDED entries read from $binary" >&2
        bad=1
    fi
    for lib in $needed; do
        case "$lib" in
        libmpv.so* | libgbm.so*)
            echo "error: the app links $lib" >&2
            bad=1
            ;;
        esac
    done
fi

if [[ $bad -eq 0 ]]; then
    echo "link policy: the app does not link render"
fi
exit "$bad"
