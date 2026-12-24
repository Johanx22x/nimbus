#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# S5e's test media: gen-media.sh's frame-numbered pattern, plus a flash and
# a beep once per "second" of content, 30 s long, 1080p, 23.976 and 60 fps.
#
# - Video: the 32x18 grid of gen-media.sh (frame number N in the top and
#   bottom bands); the middle band is white on every frame where
#   N mod K == 0 (K = 24 at 23.976 fps, 60 at 60 fps) and the grey ramp
#   otherwise.
# - Audio: 48 kHz stereo Opus, a 1 kHz beep of 100 ms starting at each of
#   those frames' times (every 1.001 s at 23.976, every 1 s at 60), silence
#   between.
#
# The helper reads N back from what it rendered, so each presented frame
# has a content time N / fps to set against the audio clock.
#
#   ./gen-av-media.sh OUT_DIR
set -euo pipefail
out=$1
mkdir -p "$out"
q=(-hide_banner -loglevel error -y)
bit='mod(floor(N/pow(2,floor(X/2))),2)'
band='lt(Y,4)+gte(Y,14)'
for spec in 24000/1001:24:1.001:av-1080p24 60:60:1:av-1080p60; do
    IFS=: read -r rate k period name <<<"$spec"
    flash="eq(mod(N,$k),0)"
    mid="if($flash,255,mod(X*8+N*4,256))"
    geq="geq=r='if($band,255*$bit,$mid)':g='if($band,0,$mid)':b='if($band,255*(1-$bit),$mid)'"
    nice -n 15 ffmpeg "${q[@]}" \
        -f lavfi -i "color=c=black:s=32x18:r=$rate:d=30,format=rgb24,$geq" \
        -f lavfi -i "aevalsrc='if(lt(mod(t,$period),0.1),0.5*sin(2*PI*1000*t),0)|if(lt(mod(t,$period),0.1),0.5*sin(2*PI*1000*t),0)':s=48000:d=30" \
        -vf "scale=1920:1080:flags=neighbor,format=yuv420p" \
        -c:v hevc_nvenc -preset p4 -rc vbr -cq 18 -g 30 \
        -c:a libopus -b:a 96k -shortest "$out/$name.mkv"
done
ls -la "$out"
