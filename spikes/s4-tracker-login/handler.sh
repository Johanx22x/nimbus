#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Registers or removes the spike's handler for teno:// URIs, for the
# current user only. Touches exactly two things:
#   ~/.local/share/applications/teno-s4-spike.desktop   (created / removed)
#   ~/.config/mimeapps.list, the line x-scheme-handler/teno=...  (set / removed)
#
# Usage: handler.sh install | uninstall | status

set -euo pipefail

name=teno-s4-spike.desktop
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
desktop="$apps/$name"
mimeapps="${XDG_CONFIG_HOME:-$HOME/.config}/mimeapps.list"
bin="$(cd "$(dirname "$0")" && pwd)/target/release/s4-tracker-login"

case "${1:-}" in
install)
    [[ -x "$bin" ]] || { echo "build first: cargo build --release" >&2; exit 1; }
    # xdg-open splits Exec on spaces and does not understand quotes.
    [[ "$bin" != *[[:space:]\"\'\\]* ]] || { echo "binary path has spaces or quotes" >&2; exit 1; }
    mkdir -p "$apps"
    cat >"$desktop" <<EOF
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
[Desktop Entry]
Type=Application
Name=Teno S4 spike (login handler)
Exec=$bin handle-uri %u
MimeType=x-scheme-handler/teno;
NoDisplay=true
Terminal=false
EOF
    xdg-mime default "$name" x-scheme-handler/teno
    echo "installed: $desktop"
    echo "default for x-scheme-handler/teno: $(xdg-mime query default x-scheme-handler/teno)"
    ;;
uninstall)
    if [[ -f "$desktop" ]]; then
        rm -- "$desktop"
        echo "removed: $desktop"
    fi
    if [[ -f "$mimeapps" ]] && grep -q "^x-scheme-handler/teno=$name;\?$" "$mimeapps"; then
        sed -i "\|^x-scheme-handler/teno=$name;\?$|d" "$mimeapps"
        echo "removed the x-scheme-handler/teno line from $mimeapps"
    fi
    echo "default for x-scheme-handler/teno now: '$(xdg-mime query default x-scheme-handler/teno)'"
    ;;
status)
    [[ -f "$desktop" ]] && echo "desktop file: $desktop" || echo "desktop file: none"
    echo "default for x-scheme-handler/teno: '$(xdg-mime query default x-scheme-handler/teno)'"
    ;;
*)
    echo "usage: $0 install | uninstall | status" >&2
    exit 2
    ;;
esac
