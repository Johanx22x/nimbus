#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the S5c matrix: each line is one fresh helper in one sandbox with
# one set of grants. Results are JSON files in OUT_DIR; each line's rc
# says whether everything held (0) or not (1).
#
#   ./run.sh HELPER MEDIA_DIR OUT_DIR
set -uo pipefail
helper=$1 media=$2 out=$3
bin=target/release/s5c-helper-sandbox
mkdir -p "$out"
quad=$media/quad-2160p30.mkv audio=$media/quad-audio-2160p30.mkv
# The proposed helper profile: one GPU's render node and the NVIDIA
# nodes NVDEC needs; in sysfs the DRM class, that GPU's PCI device and
# the two NVIDIA modules.
nv=/dev/dri/renderD128,/dev/nvidiactl,/dev/nvidia0,/dev/nvidia-uvm
gpu=$(readlink -f /sys/class/drm/renderD128/device)
sys=/sys/class/drm,$gpu,/sys/module/nvidia,/sys/module/nvidia_uvm
narrow=(--devices "$nv" --sys "$sys")

run() { # name args...
  local name=$1; shift
  while (( $(cut -d. -f1 /proc/loadavg) > 16 )); do sleep 10; done
  timeout 120 nice -n 15 "$@" >"$out/$name.json" 2>"$out/$name.err"
  echo "$name rc=$?"
}
s5c() { echo "$bin" --helper "$helper"; }

for m in off landlock bubblewrap; do
  # The proposed profile, the file read directly.
  run "$m-file" $(s5c) --mode $m --file "$quad" "${narrow[@]}" --want-hwdec nvdec
  # Streamed from a loopback port, the only one granted.
  run "$m-stream" $(s5c) --mode $m --serve "$quad" "${narrow[@]}" --want-hwdec nvdec
  # Teno's hwdec setting.
  run "$m-auto-safe" $(s5c) --mode $m --file "$quad" "${narrow[@]}" --hwdec auto-safe \
    --want-hwdec nvdec
  # Audio to PipeWire through the session's socket, silent.
  run "$m-audio" $(s5c) --mode $m --file "$audio" "${narrow[@]}" --want-hwdec nvdec \
    --pipewire env --opt ao=pipewire --opt volume=0
  # Audio through a restricted socket from PipeWire's security context
  # (pw-container runs one command line, through the shell).
  run "$m-audio-restricted" pw-container "$(s5c) --mode $m --file $audio \
    --devices $nv --sys $sys --want-hwdec nvdec --pipewire env --opt ao=pipewire \
    --opt volume=0"
done

for m in landlock bubblewrap; do
  # The wide grants (every /dev/nvidia* node, all of /sys).
  run "$m-wide" $(s5c) --mode $m --file "$quad" --want-hwdec nvdec
  # Each device taken away in turn, with zero-copy and copy-back NVDEC.
  for d in /dev/dri/renderD128 /dev/nvidiactl /dev/nvidia0 /dev/nvidia-uvm; do
    rest=$(tr ',' '\n' <<<"$nv" | grep -vx "$d" | paste -sd,)
    for hw in nvdec nvdec-copy; do
      run "$m-without-$(basename "$d")-$hw" $(s5c) --mode $m --file "$quad" \
        --devices "$rest" --sys "$sys" --hwdec $hw --want-hwdec $hw
    done
  done
  # /dev/dri not listable.
  run "$m-no-dri-list" $(s5c) --mode $m --file "$quad" "${narrow[@]}" --list "" \
    --want-hwdec nvdec
  # Each sysfs path taken away in turn, and none at all.
  for s in $(tr ',' ' ' <<<"$sys"); do
    rest=$(tr ',' '\n' <<<"$sys" | grep -vx "$s" | paste -sd,)
    run "$m-without-sys-$(basename "$s")" $(s5c) --mode $m --file "$quad" \
      --devices "$nv" --sys "$rest" --want-hwdec nvdec
  done
  run "$m-no-sys" $(s5c) --mode $m --file "$quad" --devices "$nv" --sys "" --want-hwdec nvdec
done
