#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails if Teno's app links the render crate (ADR 0034). Rendering, EGL
# and libmpv live in the player helper, a process of its own in a
# sandbox; the app only receives its frames.
#
# Two checks, from both ends of the graph:
# - `cargo tree -i render`: the only workspace crate that depends on
#   render, directly or not, is the helper (dev-dependencies aside: the
#   player's tests may read frames back);
# - `cargo tree -p app`: neither render nor the helper is in the app's
#   graph.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

edges=normal,build
bad=0

dependents=$(cargo tree --locked --workspace -e "$edges" -i render --prefix none |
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

if cargo tree --locked -p app -e "$edges" --prefix none |
    awk '{print $1}' | grep -qxE 'render|helper'; then
    echo "error: the app links the render crate or the helper" >&2
    bad=1
fi

if [[ $bad -eq 0 ]]; then
    echo "link policy: the app does not link render"
fi
exit "$bad"
