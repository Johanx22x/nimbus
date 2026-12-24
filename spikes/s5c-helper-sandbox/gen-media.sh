#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Generates the S5c test media with ffmpeg: synthetic patterns and a sine
# tone only. Nothing here is committed.
#
#   ./gen-media.sh OUT_DIR
set -euo pipefail
out=$1
mkdir -p "$out"
enc=(-c:v hevc_nvenc -preset p4 -rc vbr -cq 20 -g 30)
q=(-hide_banner -loglevel error -y)
quad=(
  -f lavfi -i color=c=0xff0000:s=1920x1080:r=30:d=3
  -f lavfi -i color=c=0x00ff00:s=1920x1080:r=30:d=3
  -f lavfi -i color=c=0x0000ff:s=1920x1080:r=30:d=3
  -f lavfi -i color=c=0xffffff:s=1920x1080:r=30:d=3
)
filter="[0][1][2][3]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"
tags=(-color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv)
# Four solid quadrants (red, green / blue, white), 4K HEVC, no audio: the
# read-back checks colours and orientation.
nice -n 15 ffmpeg "${q[@]}" "${quad[@]}" -filter_complex "$filter" "${tags[@]}" \
  "${enc[@]}" "$out/quad-2160p30.mkv"
# The same with a quiet 440 Hz Opus track, for the audio output.
nice -n 15 ffmpeg "${q[@]}" "${quad[@]}" -f lavfi -i sine=frequency=440:duration=3 \
  -filter_complex "$filter[v]" -map "[v]" -map 4:a "${tags[@]}" \
  "${enc[@]}" -c:a libopus -b:a 64k "$out/quad-audio-2160p30.mkv"
ls -la "$out"
