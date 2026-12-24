#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Generates the S5a/S5f test media with ffmpeg: synthetic patterns only,
# no audio. Nothing here is committed.
#
#   ./gen-media.sh OUT_DIR
set -euo pipefail
out=$1
mkdir -p "$out"
enc=(-c:v hevc_nvenc -preset p4 -rc vbr)
q=(-hide_banner -loglevel error -y)

# 4K60 8-bit HEVC, the moving test pattern.
nice -n 15 ffmpeg "${q[@]}" -f lavfi -i testsrc2=size=3840x2160:rate=60:duration=10 \
  "${enc[@]}" -cq 25 -g 60 "$out/hevc-2160p60.mkv"
# 4K 23.976 10-bit HEVC (Main 10).
nice -n 15 ffmpeg "${q[@]}" -f lavfi -i testsrc2=size=3840x2160:rate=24000/1001:duration=10 \
  -pix_fmt p010le "${enc[@]}" -cq 25 -g 24 "$out/hevc10-2160p24.mkv"
# Four solid quadrants (red, green / blue, white), BT.709 limited range and
# tagged as such, so the read-back can check colours and orientation.
nice -n 15 ffmpeg "${q[@]}" \
  -f lavfi -i color=c=0xff0000:s=1920x1080:r=30:d=3 \
  -f lavfi -i color=c=0x00ff00:s=1920x1080:r=30:d=3 \
  -f lavfi -i color=c=0x0000ff:s=1920x1080:r=30:d=3 \
  -f lavfi -i color=c=0xffffff:s=1920x1080:r=30:d=3 \
  -filter_complex "[0][1][2][3]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p" \
  -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv \
  "${enc[@]}" -cq 20 -g 30 "$out/quad-2160p30.mkv"
ls -la "$out"
