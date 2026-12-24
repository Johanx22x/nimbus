#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the S5a matrix: each line is one fresh process with one mpv, one
# GPU and one hwdec mode. Results are JSON files in OUT_DIR.
#
#   ./run.sh MEDIA_DIR OUT_DIR
set -uo pipefail
media=$1 out=$2
bin=target/release/s5a-headless-render
nv=/dev/dri/renderD128 intel=/dev/dri/renderD129
mkdir -p "$out"

run() { # name args...
  local name=$1; shift
  # Wait while the machine is busy (1-minute load above 16).
  while (( $(cut -d. -f1 /proc/loadavg) > 16 )); do sleep 10; done
  echo "== $name"
  # Software decode is capped at 4 threads to stay light on a shared desktop.
  timeout 90 nice -n 15 "$bin" render "$@" --opt vd-lavc-threads=4 >"$out/$name.json" 2>"$out/$name.err"
  echo "rc=$?"
}

hevc=$media/hevc-2160p60.mkv hevc10=$media/hevc10-2160p24.mkv quad=$media/quad-2160p30.mkv

# NVIDIA: decode modes, real time and as fast as possible.
for hw in nvdec nvdec-copy auto-safe vaapi no; do
  run "nv-$hw-rt" --node $nv --hwdec $hw --no-drm-param --verify-at 0 --file "$hevc"
  run "nv-$hw-untimed" --node $nv --hwdec $hw --no-drm-param --verify-at 0 --untimed --file "$hevc"
done
run nv-vaapi-drm-rt --node $nv --hwdec vaapi --verify-at 0 --file "$hevc"
run nv-nvdec-10bit-rgba8 --node $nv --hwdec nvdec --no-drm-param --verify-at 0 --file "$hevc10"
run nv-nvdec-10bit-rgb10a2 --node $nv --hwdec nvdec --no-drm-param --verify-at 0 --format rgb10a2 --file "$hevc10"
# Readback in another process: same GPU, then across GPUs.
run nv-gbm --node $nv --alloc gbm --hwdec nvdec --no-drm-param --verify-at 10 --quad --file "$quad"
run nv-verify-quad --node $nv --hwdec nvdec --no-drm-param --verify-at 10 --quad --file "$quad"
run nv-verify-testsrc --node $nv --hwdec nvdec --no-drm-param --verify-at 30 --frames 60 --file "$hevc"
run nv-verify-quad-to-intel --node $nv --import-node $intel --hwdec nvdec --no-drm-param --verify-at 10 --quad --file "$quad"
run nv-gbm-linear --node $nv --alloc gbm-linear --hwdec nvdec --no-drm-param --verify-at 10 --quad --file "$quad"

# Intel iGPU: VA-API through DRM_DISPLAY_V2.render_fd, then software decode.
for hw in vaapi vaapi-copy auto-safe no; do
  run "intel-$hw-rt" --node $intel --hwdec $hw --verify-at 0 --file "$hevc"
  run "intel-$hw-untimed" --node $intel --hwdec $hw --verify-at 0 --untimed --file "$hevc"
done
run intel-vaapi-nodrm-rt --node $intel --hwdec vaapi --no-drm-param --verify-at 0 --file "$hevc"
run intel-verify-quad --node $intel --hwdec no --verify-at 10 --quad --file "$quad"
run intel-verify-quad-to-nv --node $intel --import-node $nv --hwdec no --verify-at 10 --quad --file "$quad"
run intel-gbm-linear --node $intel --alloc gbm-linear --hwdec no --verify-at 10 --quad --file "$quad"
run intel-gbm-linear-to-nv --node $intel --import-node $nv --alloc gbm-linear --hwdec no --verify-at 10 --quad --file "$quad"
