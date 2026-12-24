#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails if the repository, or the commits under review, contain anything
# that matches the content denylist: the repository ships a tool and never
# points to sources of content (ADR 0004).
#
# Checked: tracked file contents and paths at HEAD; for every commit in
# BASE_SHA..HEAD, its message, its added lines and its file paths (so
# content added and then deleted in the same pull request is still caught);
# and binary files added outside assets/, which no pattern can read.
#
# Patterns: one case-insensitive extended regex per line, read from the
# CONTENT_DENYLIST variable (CI secret) or from the file given as $1 (local).
# Patterns are never printed, and grep errors are silenced because they
# quote the pattern. Any grep error fails the check: a broken pattern must
# never read as "no match".
#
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

broken() {
    echo "error: the content denylist has a pattern that $1 rejects" >&2
    exit 1
}

# Match stdin against the patterns. Returns 0 on a match and 1 on none;
# exits the script on a grep error. No -q: with pipefail, an early exit
# races with the writer and can lose a match.
matches_denylist() {
    local rc=0
    grep -i -E -f "$patterns" >/dev/null 2>&1 || rc=$?
    ((rc > 1)) && broken "grep"
    return "$rc"
}

# Both engines must accept every pattern before anything is scanned.
rc=0
grep -i -E -f "$patterns" </dev/null >/dev/null 2>&1 || rc=$?
((rc > 1)) && broken "grep"
rc=0
git grep -q -i -E -f "$patterns" -- ':(exclude)*' >/dev/null 2>&1 || rc=$?
((rc > 1)) && broken "git grep"

status=0
fail() {
    echo "error: $1" >&2
    status=1
}

# 1. Tracked file contents at HEAD. Only file:line is reported.
rc=0
hits=$(git grep -n -I -i -E -f "$patterns" -- . ':!LICENSE' ':!LICENSES/' 2>/dev/null | cut -d: -f1,2) || rc=$?
# With pipefail, rc is git grep's status unless cut failed.
((rc > 1)) && broken "git grep"
if [[ -n "$hits" ]]; then
    fail "denylisted content in tracked files:"
    printf '%s\n' "$hits" | sed 's/^/  /' >&2
fi

# 2. Tracked paths at HEAD.
if git ls-files | matches_denylist; then
    fail "a tracked file path matches the denylist"
fi

# 3. Every commit in the range under review.
range="HEAD"
base=""
if [[ -n "${BASE_SHA:-}" && "${BASE_SHA}" != "0000000000000000000000000000000000000000" ]] \
    && git cat-file -e "${BASE_SHA}^{commit}" 2>/dev/null; then
    range="${BASE_SHA}..HEAD"
    base="${BASE_SHA}"
fi
while read -r sha; do
    if git log -1 --format=%B "$sha" | matches_denylist; then
        fail "denylisted content in the message of commit $sha"
    fi
    if git show --format= --no-color --no-ext-diff -U0 "$sha" -- . ':!LICENSE' ':!LICENSES/' \
        | grep '^+' | grep -v '^+++ ' | matches_denylist; then
        fail "denylisted content added in commit $sha"
    fi
    if git diff-tree --no-commit-id --name-only -r --root "$sha" | matches_denylist; then
        fail "a file path in commit $sha matches the denylist"
    fi
done < <(git rev-list "$range")

# 4. Binary files cannot be scanned: they live only under assets/, where
# each one carries its provenance (docs/third-party.md).
if [[ -n "$base" ]]; then
    binaries=$(git diff --numstat --diff-filter=AM "$base" HEAD | awk -F'\t' '$1 == "-" && $2 == "-" { print $3 }')
else
    binaries=$(git ls-files | while read -r f; do
        if [[ -f "$f" ]] && ! grep -Iq . "$f" 2>/dev/null && [[ -s "$f" ]]; then printf '%s\n' "$f"; fi
    done)
fi
outside=$(printf '%s\n' "$binaries" | grep -v -e '^$' -e '^assets/' || true)
if [[ -n "$outside" ]]; then
    fail "binary files outside assets/ (they cannot be scanned):"
    printf '%s\n' "$outside" | sed 's/^/  /' >&2
fi

if [[ $status -eq 0 ]]; then
    echo "content policy: clean"
fi
exit $status
