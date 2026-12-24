#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The S5e matrix: pacing modes x content rate x output refresh, every case
# in a fresh headless compositor with quiet logs. Needs `cargo build
# --release` here and in ../headless-compositor, and the media from
# gen-av-media.sh.
#
#   ./s5e-matrix.sh MEDIA_DIR OUT_DIR [case...]
# A case is MODE-FPS-HZ, e.g. present-audio-24-165; with no case, all.
# Output: OUT_DIR/<case>/ (harness logs, test.stdout, helper-report.json,
# analysis.json) and one summary line per case.
# Waits while the 1-minute load is above 16 (other work on the machine
# would show up as judder).

set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
media=$1
out=$2
shift 2
target="${CARGO_TARGET_DIR:-$here/target}"
bin="$target/release/s5b"
harness="$here/../headless-compositor/run.sh"
[[ -x $bin ]] || { echo "build first: $bin" >&2; exit 2; }
mkdir -p "$out"

declare -A modes=(
    # S5b's behaviour: swap reported on send, render does not block.
    [send-audio]="--swap send --block 0"
    [present-audio]="--swap present --block 1"
    [present-audio-vto0]="--swap present --block 1 --mpv video-timing-offset=0"
    # Display-sync needs a display rate, and vo_libmpv reports none: the
    # helper sets display-fps-override from the feedback (auto).
    [present-resample]="--swap present --block 1 --repeat-skip --mpv video-sync=display-resample --mpv display-fps-override=auto"
    [present-vdrop]="--swap present --block 1 --repeat-skip --mpv video-sync=display-vdrop --mpv display-fps-override=auto"
    [send-resample]="--swap send --block 1 --repeat-skip --mpv video-sync=display-resample --mpv display-fps-override=auto"
    # Round two: N frames in flight (--swap-credit), and audio-delay
    # following the measured lateness (--av-comp).
    [present-audio-c1]="--swap present --swap-credit 1 --block 1"
    [present-audio-c1-comp]="--swap present --swap-credit 1 --block 1 --av-comp"
    [present-resample-c1]="--swap present --swap-credit 1 --block 1 --repeat-skip --mpv video-sync=display-resample --mpv display-fps-override=auto"
    [present-resample-c2]="--swap present --swap-credit 2 --block 1 --repeat-skip --mpv video-sync=display-resample --mpv display-fps-override=auto"
    [present-resample-c2-comp]="--swap present --swap-credit 2 --block 1 --repeat-skip --mpv video-sync=display-resample --mpv display-fps-override=auto --av-comp"
    [present-audio-c2-comp]="--swap present --swap-credit 2 --block 1 --av-comp"
    [present-audio-c3-comp]="--swap present --swap-credit 3 --block 1 --av-comp"
    [present-resample-c3-comp]="--swap present --swap-credit 3 --block 1 --repeat-skip --mpv video-sync=display-resample --mpv display-fps-override=auto --av-comp"
    # The production helper's pacing (swap on send, render blocks to the
    # target time), with and without the audio-delay compensation.
    [send-audio-b1]="--swap send --block 1"
    [send-audio-b1-comp]="--swap send --block 1 --av-comp"
    [present-vdrop-c2]="--swap present --swap-credit 2 --block 1 --repeat-skip --mpv video-sync=display-vdrop --mpv display-fps-override=auto"
)
order=()
for m in ${S5E_MODES:-send-audio present-audio present-audio-vto0 present-resample present-vdrop send-resample}; do
    for f in 24 60; do
        for hz in 60 165; do
            order+=("$m-$f-$hz")
        done
    done
done
(($#)) && order=("$@")

wait_for_quiet() {
    local l
    while :; do
        read -r l _ </proc/loadavg
        ((${l%.*} < 16)) && return
        sleep 20
    done
}

for c in "${order[@]}"; do
    hz=${c##*-}
    rest=${c%-*}
    f=${rest##*-}
    mode=${rest%-*}
    [[ -n ${modes[$mode]:-} ]] || { echo "unknown mode $mode" >&2; exit 2; }
    case $f in
    24) file=av-1080p24.mkv fps=23.976 ;;
    60) file=av-1080p60.mkv fps=60 ;;
    *) echo "unknown fps $f" >&2; exit 2 ;;
    esac
    extra=()
    for a in ${modes[$mode]//HZ/$hz}; do extra+=(--helper-arg "$a"); done
    extra+=(--helper-arg --readback)
    # S5E_APP: more options for the app (e.g. --idle-parent); S5E_NO_MODE=1
    # leaves labwc's output at its default mode.
    read -ra app_extra <<<"${S5E_APP:-}"
    mode_args=(--labwc-mode "1280x720@$hz")
    [[ ${S5E_NO_MODE:-0} == 1 ]] && mode_args=()
    wait_for_quiet
    dir="$out/$c"
    rm -rf "$dir"
    HC_RUST_LOG=warn HC_MODE_BIN="${HC_MODE_BIN:-$here/../headless-compositor/target/release/hc-mode}" \
        "$harness" --quiet "${mode_args[@]}" --settle 1 --timeout 90 --out "$dir" \
        "$bin" --file "$media/$file" --size 1920x1080 --fps "$fps" \
        --phases "${S5E_PHASES:-steady}" --steady "${S5E_STEADY:-20}" --no-capture "${extra[@]}" "${app_extra[@]}" \
        >/dev/null 2>&1 || echo "$c: harness exit $?" >&2
    if python3 "$here/s5e-analyze.py" "$dir" "$fps" --hz "$hz" >"$dir/analysis.json" 2>"$dir/analysis.err"; then
        python3 - "$c" "$dir/analysis.json" <<'EOF'
import json, sys
a = json.load(open(sys.argv[2]))
c = a.get("cadence", {})
j = a.get("judder_ms", {}).get("residual") or {}
av = a["av"]["video_minus_audio_ms"] or {}
m = a["av"]["mpv_avsync_ms"] or {}
cp = a.get("commit_to_present_ms") or {}
pt = a.get("presented_minus_target_ms") or {}
print(f"{sys.argv[1]:28} hz={a['refresh_ms']['estimated_hz']} hist={c.get('histogram')} "
      f"c2p={cp.get('p50')}/{cp.get('p99')} p-t={pt.get('p50')} "
      f"off={c.get('off_ideal_pct')}% judder_sd={j.get('sd')} max={j.get('max')} "
      f"never={a['frames_never_shown']} av={av.get('p50')}+-{av.get('sd')} "
      f"avsync={m.get('p50')} drops={a['mpv']['frame_drop_count']} "
      f"vsync={a['mpv']['video_sync']} dfps={a['mpv']['display_fps']}/{a['mpv']['estimated_display_fps']}")
EOF
    else
        echo "$c: analysis failed, see $dir/analysis.err"
    fi
done
