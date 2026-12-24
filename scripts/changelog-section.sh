#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Prints the section of CHANGELOG.md for one version, without its
# heading: the release notes (docs/release.md). Fails if the section is
# missing or empty, so a release never goes out without notes.
#
# Headings may read `## [0.1.0-beta.1] - 2026-12-24` (Keep a Changelog),
# `## 0.1.0-beta.1` or `## v0.1.0-beta.1`.
#
# Usage: scripts/changelog-section.sh VERSION [CHANGELOG]

set -euo pipefail

version=${1:?"usage: $0 VERSION [CHANGELOG]"}
file=${2:-CHANGELOG.md}
[[ -f "$file" ]] || {
    echo "error: $file not found" >&2
    exit 1
}

notes=$(awk -v v="$version" '
    /^## / {
        if (found) exit
        h = $2
        gsub(/^\[|\]$/, "", h)
        sub(/^v/, "", h)
        if (h == v) { found = 1; next }
    }
    found { print }
    END { if (!found) exit 3 }
' "$file") || {
    echo "error: $file has no section for $version" >&2
    exit 1
}
# Trim blank lines at both ends.
notes=$(printf '%s\n' "$notes" | sed -e '/./,$!d' | tac | sed -e '/./,$!d' | tac)
if [[ -z "$notes" ]]; then
    echo "error: the section for $version in $file is empty" >&2
    exit 1
fi
printf '%s\n' "$notes"
