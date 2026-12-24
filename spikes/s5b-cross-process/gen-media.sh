#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Generates the S5b test media with ffmpeg: a frame-numbered pattern, no
# audio. Nothing here is committed.
#
# Every frame is a 32x18 grid scaled up with nearest-neighbour:
#   rows 0-3 and 14-17: the frame number N in binary, 16 bits, bit b in
#     columns 2b and 2b+1, red for 1 and blue for 0. Top and bottom carry
#     the same number, so a capture where they differ shows a torn frame;
#   rows 4-13: a grey ramp that moves with N, so every frame differs.
#
#   ./gen-media.sh OUT_DIR
set -euo pipefail
out=$1
mkdir -p "$out"
q=(-hide_banner -loglevel error -y)
bit='mod(floor(N/pow(2,floor(X/2))),2)'
band='lt(Y,4)+gte(Y,14)'
ramp='mod(X*8+N*4,256)'
geq="geq=r='if($band,255*$bit,$ramp)':g='if($band,0,$ramp)':b='if($band,255*(1-$bit),$ramp)'"
for spec in 1920x1080:24000/1001:1080p24 1920x1080:60:1080p60 3840x2160:24000/1001:2160p24 3840x2160:60:2160p60; do
    IFS=: read -r size rate name <<<"$spec"
    nice -n 15 ffmpeg "${q[@]}" -f lavfi -i "color=c=black:s=32x18:r=$rate:d=20,format=rgb24,$geq" \
        -vf "scale=${size/x/:}:flags=neighbor,format=yuv420p" \
        -c:v hevc_nvenc -preset p4 -rc vbr -cq 18 -g 30 "$out/count-$name.mkv"
done
ls -la "$out"
