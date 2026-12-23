#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The S5b matrix, every case in a fresh headless compositor
# (spikes/headless-compositor/run.sh). Needs `cargo build --release` and
# the media from gen-media.sh.
#
#   ./run-matrix.sh MEDIA_DIR OUT_DIR [case...]
# Output: OUT_DIR/<case>/ (harness logs, test.stdout = the JSON report,
# helper-report.json) and a summary table on stdout.

set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
media=$1
out=$2
shift 2
bin="${CARGO_TARGET_DIR:-$here/target}/release/s5b"
harness="$here/../headless-compositor/run.sh"
[[ -x $bin ]] || { echo "build first: $bin" >&2; exit 2; }
mkdir -p "$out"

declare -A cases=(
    [n-1080p24]="count-1080p24.mkv 1920x1080 23.976"
    [n-1080p60]="count-1080p60.mkv 1920x1080 60"
    [n-2160p24]="count-2160p24.mkv 3840x2160 23.976"
    [n-2160p60]="count-2160p60.mkv 3840x2160 60"
    [pool3-2160p60]="count-2160p60.mkv 3840x2160 60 --pool 3"
    [nofence-2160p60]="count-2160p60.mkv 3840x2160 60 --no-fence-wait"
    [early-2160p60]="count-2160p60.mkv 3840x2160 60 --pool 3 --ignore-release"
    [early-nofence-2160p60]="count-2160p60.mkv 3840x2160 60 --pool 3 --ignore-release --no-fence-wait"
    [graceful-2160p60]="count-2160p60.mkv 3840x2160 60 --phases steady,resize"
    [hostile-1080p60]="count-1080p60.mkv 1920x1080 60 --no-capture --phases hostile-desync,hostile-resize,hostile-late-resize,kill"
    [hostile-nocheck-1080p60]="count-1080p60.mkv 1920x1080 60 --no-capture --no-readiness-check --phases hostile-desync,hostile-resize,hostile-late-resize,kill"
)
order=(n-1080p24 n-1080p60 n-2160p24 n-2160p60 pool3-2160p60 nofence-2160p60 early-2160p60 early-nofence-2160p60 graceful-2160p60 hostile-1080p60 hostile-nocheck-1080p60)
(($#)) && order=("$@")

for c in "${order[@]}"; do
    read -r file size fps extra <<<"${cases[$c]} "
    # shellcheck disable=SC2086 # extra is a list of flags
    "$harness" --settle 3 --timeout 120 --out "$out/$c" \
        "$bin" --file "$media/$file" --size "$size" --fps "$fps" $extra \
        >/dev/null 2>&1 || echo "$c: harness exit $?" >&2
done

python3 -I - "$out" "${order[@]}" <<'PY'
import json, sys, os
out, cases = sys.argv[1], sys.argv[2:]
print("| case | steady presented | distinct | hitches | render→commit p50/p99 ms | commit→present p50 | resize presented | holds p50/max ms | held drops | captures (frames/torn/backward) | early reuse | kill: window survived | compositor |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|---|")
for c in cases:
    d = os.path.join(out, c)
    res = dict(l.strip().split("=", 1) for l in open(os.path.join(d, "result")) if "=" in l)
    comp = "ok" if res.get("niri_responsive") == "1" else "**died**"
    try:
        r = json.load(open(os.path.join(d, "test.stdout")))
    except Exception as e:
        print(f"| {c} | no report ({e}) | | | | | | | | | | | {comp} |"); continue
    p = r["phases"]; s = p.get("steady", {}); z = p.get("resize", {})
    lat = s.get("latency_ms", {}); rc = lat.get("render_to_commit") or {}; cp = lat.get("commit_to_present") or {}
    caps = [p[k]["captures"] for k in ("steady", "resize") if k in p]
    cf = sum(x["frames"] for x in caps); ct = sum(x["torn"] for x in caps); cb = sum(x["backward_jumps"] for x in caps)
    hold = z.get("hold_ms") or {}
    kill = p.get("kill", {}).get("window_survived", "n/a")
    if not s:
        h = " ".join(f"{k}: GPUI gap {p[k]['gpui_worst_gap_ms']} ms, not-ready drops {p[k]['not_ready_drops']}, sync skipped {p[k]['sync_skipped']};" for k in p if k.startswith("hostile"))
        print(f"| {c} | {h} | | | | | | | | | | {kill} | {comp} |"); continue
    print(f"| {c} | {s.get('presented')}/{s.get('expected')} ({s.get('presented_pct')} %) | {s.get('distinct_frames')} | {s.get('hitches_over_1_5_periods')} | {rc.get('p50')}/{rc.get('p99')} | {cp.get('p50')} | {z.get('presented_pct')} % | {hold.get('p50')}/{hold.get('max')} | {z.get('held_drops')} | {cf}/{ct}/{cb} | {r['totals']['early_reuse']} | {kill} | {comp} |")
PY
