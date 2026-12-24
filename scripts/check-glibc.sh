#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails if a binary needs a newer glibc than MAX, read from the symbol
# versions in its dynamic symbol table. The release is built on an old
# base so that it runs on the distributions that base supports
# (docs/release.md): a binary built on a newer one can need GLIBC_2.4x
# for even a maths function.
#
# Usage: scripts/check-glibc.sh MAX BINARY...

set -euo pipefail

max=${1:?"usage: $0 MAX BINARY..."}
shift
(($#)) || {
    echo "usage: $0 MAX BINARY..." >&2
    exit 2
}

status=0
for binary in "$@"; do
    newest=$(objdump -T "$binary" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/^GLIBC_//' | sort -uV | tail -n1)
    if [[ -z "$newest" ]]; then
        echo "error: no GLIBC_ symbol versions read from $binary" >&2
        status=1
    elif [[ "$(printf '%s\n%s\n' "$newest" "$max" | sort -V | tail -n1)" != "$max" ]]; then
        echo "error: $binary needs GLIBC_$newest, newer than $max" >&2
        status=1
    else
        echo "$binary: GLIBC_$newest (at most $max)"
    fi
done
exit "$status"
