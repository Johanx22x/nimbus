#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails if any tracked file or commit message matches the content denylist:
# the repository ships a tool and never points to sources of content.
#
# Patterns: one case-insensitive extended regex per line, read from the
# CONTENT_DENYLIST variable (CI secret) or from the file given as $1 (local).
# They are never printed, so the list stays out of logs.
#
# Optional: BASE_SHA limits the commit-message check to BASE_SHA..HEAD.
# IS_FORK=true downgrades a missing denylist to a warning, since forks do
# not receive secrets; the maintainer review still applies.

set -euo pipefail

patterns=$(mktemp)
trap 'rm -f "$patterns"' EXIT

if [[ $# -ge 1 ]]; then
    grep -v -e '^\s*$' -e '^\s*#' "$1" >"$patterns" || true
else
    printf '%s\n' "${CONTENT_DENYLIST:-}" | grep -v -e '^\s*$' -e '^\s*#' >"$patterns" || true
fi

if [[ ! -s "$patterns" ]]; then
    if [[ "${IS_FORK:-false}" == "true" ]]; then
        echo "warning: no denylist available in a fork; skipping the content check" >&2
        exit 0
    fi
    echo "error: the content denylist is empty or missing" >&2
    exit 1
fi

# A broken pattern makes grep exit 2, which would read as "no match" below.
# Fail closed instead.
rc=0
grep -q -i -E -f "$patterns" </dev/null || rc=$?
if [[ $rc -gt 1 ]]; then
    echo "error: the content denylist has an invalid pattern" >&2
    exit 1
fi

status=0

# Tracked files. Only file:line is reported, never the matching text.
if matches=$(git grep -n -I -i -E -f "$patterns" -- . ':!LICENSE' ':!LICENSES/' | cut -d: -f1,2); then
    echo "error: denylisted content in tracked files:" >&2
    printf '%s\n' "$matches" | sed 's/^/  /' >&2
    status=1
fi

# Commit messages in the range under review.
range="HEAD"
if [[ -n "${BASE_SHA:-}" && "${BASE_SHA}" != "0000000000000000000000000000000000000000" ]] \
    && git cat-file -e "${BASE_SHA}^{commit}" 2>/dev/null; then
    range="${BASE_SHA}..HEAD"
fi
while read -r sha; do
    if grep -q -i -E -f "$patterns" <<<"$(git log -1 --format=%B "$sha")"; then
        echo "error: denylisted content in the message of commit $sha" >&2
        status=1
    fi
done < <(git rev-list "$range")

if [[ $status -eq 0 ]]; then
    echo "content policy: clean"
fi
exit $status
