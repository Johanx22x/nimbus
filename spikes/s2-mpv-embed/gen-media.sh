#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Generates the S2 test media with ffmpeg: moving test patterns, two audio
# tracks, one embedded and one external .ass subtitle track. Nothing here is
# committed; run it once before the bench.
#
#   ./gen-media.sh [OUT_DIR]     default: target/media
set -euo pipefail

out=${1:-target/media}
dur=${DUR:-30}
mkdir -p "$out"

# Encoder: NVENC when it really works (a one-frame test encode: being listed
# in -encoders is not enough without a usable GPU), libx264/libx265 otherwise.
if ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=256x256:rate=1 \
  -frames:v 1 -c:v h264_nvenc -f null - 2>/dev/null; then
  h264=(-c:v h264_nvenc -preset p4 -rc vbr -cq 23)
  hevc=(-c:v hevc_nvenc -preset p4 -rc vbr -cq 25)
else
  h264=(-c:v libx264 -preset veryfast -crf 23)
  hevc=(-c:v libx265 -preset veryfast -crf 25)
fi

ass="$out/dialogue.ass"
cat >"$ass" <<'ASS'
[Script Info]
Title: Spike S2 test subtitles
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Sans,72,&H00FFFFFF,&H000000FF,&H00000000,&H64000000,-1,0,0,0,100,100,0,0,1,4,2,2,60,60,60,1
Style: Sign,Sans,56,&H0000E0FF,&H000000FF,&H00202020,&H00000000,0,0,0,0,100,100,0,0,1,3,0,8,60,60,60,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:10:00.00,Default,,0,0,0,,The lighthouse keeper counts the waves.
Dialogue: 0,0:00:00.00,0:10:00.00,Sign,,0,0,0,,{\pos(960,120)}Harbour of Example Bay
ASS

# The embedded track says something else, so a track switch is visible.
srt="$out/embedded.srt"
printf '1\n00:00:00,000 --> 00:10:00,000\nEmbedded track: the tide comes in at dawn.\n' >"$srt"

gen() { # name size rate codec-args... (extra -pix_fmt for 10-bit)
  local name=$1 size=$2 rate=$3; shift 3
  local file="$out/$name.mkv"
  [[ -s $file ]] && { echo "exists: $file"; return; }
  echo "generating $file"
  # Encode to a temporary name and rename at the end, so an interrupted run
  # never leaves a partial file that a later run takes as done.
  local tmp="$out/.$name.tmp.mkv"
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=$size:rate=$rate:duration=$dur" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=$dur" \
    -f lavfi -i "sine=frequency=660:sample_rate=48000:duration=$dur" \
    -i "$srt" \
    -map 0:v -map 1:a -map 2:a -map 3:s \
    "$@" -g "$rate" -c:a libopus -b:a 96k -c:s srt \
    -metadata title="Example Bay, episode 1" \
    -metadata:s:a:0 language=eng -metadata:s:a:0 title="Low tone" \
    -metadata:s:a:1 language=jpn -metadata:s:a:1 title="High tone" \
    -metadata:s:s:0 language=eng -metadata:s:s:0 title="Embedded" \
    "$tmp"
  mv -f "$tmp" "$file"
}

gen h264-1080p60 1920x1080 60 "${h264[@]}"
gen hevc-1080p60 1920x1080 60 "${hevc[@]}"
gen h264-2160p60 3840x2160 60 "${h264[@]}"
gen hevc-2160p60 3840x2160 60 "${hevc[@]}"
# The common case for the app: 1080p, 23.976 fps, 10-bit HEVC.
gen hevc10-1080p24 1920x1080 24000/1001 "${hevc[@]}" -pix_fmt p010le
ls -la "$out"
