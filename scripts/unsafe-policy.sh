#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails if unsafe code, or a lint that allows it, appears in the workspace
# anywhere but the render crate's FFI modules (ADR 0033), the video
# crate's FFI module (ADR 0035) and the winsys crate's Win32 modules
# (ADR 0039, ADR 0041).
#
# The compiler already enforces `unsafe_code = "forbid"` in every crate
# that inherits the workspace lints. This catches what it cannot: an
# `allow(unsafe_code)` or unsafe block in those crates outside their
# FFI code, and a crate manifest that changes the lint.
#
# Checked: tracked Rust files under crates/ (comment lines skipped) and
# the crates' Cargo.toml files. Spikes, fuzz targets and vendored crates
# are outside the workspace's rules and not checked.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# Path prefixes: a folder (trailing slash) or one file.
allowed_code=('crates/render/src/ffi/' 'crates/video/src/ffi.rs' 'crates/winsys/src/ffi.rs' 'crates/winsys/src/fs.rs')
allowed_manifests=('crates/render/Cargo.toml' 'crates/video/Cargo.toml' 'crates/winsys/Cargo.toml')
code='(^|[^A-Za-z0-9_])unsafe[[:space:]]*(\{|fn[[:space:]]|impl[[:space:]]|extern[[:space:]]|trait[[:space:]])|#\[unsafe\(|(allow|expect)\([^)]*unsafe_code'

bad=0
while IFS= read -r -d '' file; do
    allowed=0
    for prefix in "${allowed_code[@]}"; do
        if [[ "$prefix" == */ ]]; then
            [[ "$file" == "$prefix"* ]] && allowed=1
        else
            [[ "$file" == "$prefix" ]] && allowed=1
        fi
    done
    ((allowed)) && continue
    if grep -nE "$code" "$file" | grep -vE '^[0-9]+:[[:space:]]*//' ; then
        echo "error: unsafe code outside ${allowed_code[*]}: $file" >&2
        bad=1
    fi
done < <(git ls-files -z -- 'crates/*.rs' 'crates/**/*.rs')

while IFS= read -r -d '' manifest; do
    allowed=0
    for allowed_manifest in "${allowed_manifests[@]}"; do
        [[ "$manifest" == "$allowed_manifest" ]] && allowed=1
    done
    ((allowed)) && continue
    if grep -nE 'unsafe_code' "$manifest"; then
        echo "error: $manifest changes the unsafe_code lint" >&2
        bad=1
    fi
done < <(git ls-files -z -- 'crates/*/Cargo.toml')

if ((bad)); then
    exit 1
fi
echo "unsafe policy: clean"
