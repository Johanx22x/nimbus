#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The part of run.sh that runs inside the sandbox: start labwc headless,
# start niri nested in it, check the guards, run the test, check that
# the compositors survived, stop them. Not meant to be run directly.

set -uo pipefail

out="$HC_OUT"
rt="$XDG_RUNTIME_DIR"
result="$out/result"
: >"$result"
labwc_pid=""
niri_pid=""

note() { echo "$1=$2" >>"$result"; }
log() { echo "inner: $*" >&2; }
refuse() {
    log "refusing: $*"
    note refused "$*"
    exit 72
}
fail() {
    log "harness failure: $*"
    note harness_error "$*"
    exit 71
}

# shellcheck disable=SC2329 # invoked by the EXIT trap
cleanup() {
    for pid in $niri_pid $labwc_pid; do
        kill -TERM "$pid" 2>/dev/null
    done
    sleep 0.5
    for pid in $niri_pid $labwc_pid; do
        kill -KILL "$pid" 2>/dev/null
    done
    wait 2>/dev/null
}
trap cleanup EXIT

# --- guards: nothing of the owner's session is reachable from here
[[ -z ${WAYLAND_DISPLAY:-} && -z ${WAYLAND_SOCKET:-} && -z ${DISPLAY:-} && -z ${NIRI_SOCKET:-} ]] ||
    refuse "a display variable leaked into the sandbox"
[[ ! -e $HC_OWNER_RT ]] || refuse "the owner's runtime dir $HC_OWNER_RT is visible"
[[ ! -e /dev/dri/renderD129 ]] || refuse "the Intel render node is visible"
case "$rt/" in
"$out"/*) ;;
*) refuse "XDG_RUNTIME_DIR $rt is not inside $out" ;;
esac

# The socket a client would connect to for WAYLAND_DISPLAY=$1. Refuse
# anything that is not a plain name inside our runtime dir, or that is
# one of the owner's sockets by device and inode.
check_socket() {
    local name="$1" path real id
    [[ $name =~ ^wayland-[0-9]+$ ]] || refuse "unexpected socket name $name"
    path="$rt/$name"
    real="$(realpath -e "$path")" || refuse "socket $path does not exist"
    case "$real" in
    "$rt"/*) ;;
    *) refuse "socket $path resolves to $real, outside $rt" ;;
    esac
    [[ -S $real ]] || refuse "$real is not a socket"
    id="$(stat -L -c '%d:%i' "$real")"
    if [[ $HC_POISON == 1 ]]; then
        echo "$id (poisoned by --poison-guard) $real" >>"$out/owner-sockets"
    fi
    if grep -q "^$id " "$out/owner-sockets"; then
        refuse "socket $real is the owner's ($(grep "^$id " "$out/owner-sockets"))"
    fi
}

wait_for_new_socket() {
    # $1: names to ignore; prints the first new wayland-N socket.
    local ignore="$1" s n
    for _ in $(seq 1 100); do
        for s in "$rt"/wayland-*; do
            [[ -S $s ]] || continue
            n="${s##*/}"
            [[ " $ignore " == *" $n "* ]] && continue
            echo "$n"
            return 0
        done
        sleep 0.1
    done
    return 1
}

# --- labwc, headless, on the NVIDIA render node
WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1 WLR_RENDERER=gles2 \
    WLR_RENDER_DRM_DEVICE=/dev/dri/renderD128 \
    labwc -C "$out/labwc" ${HC_LABWC_DEBUG:+-d} >"$out/labwc.log" 2>&1 &
labwc_pid=$!
labwc_sock="$(wait_for_new_socket "")" || fail "labwc did not create a socket; see labwc.log"
check_socket "$labwc_sock"
note labwc_socket "$rt/$labwc_sock"

# --- the output's mode, if asked (run.sh --labwc-mode): before niri
# starts, so niri's winit window is made at that rate.
if [[ -n ${HC_LABWC_MODE:-} ]]; then
    WAYLAND_DISPLAY="$labwc_sock" "$HC_MODE_BIN" "$HC_LABWC_MODE" >"$out/mode.log" 2>&1 ||
        fail "could not set the output mode $HC_LABWC_MODE; see mode.log"
    note labwc_mode "$(tail -1 "$out/mode.log")"
fi

# --- niri nested in it
WAYLAND_DISPLAY="$labwc_sock" niri -c "$HC_NIRI_CONFIG" >"$out/niri.log" 2>&1 &
niri_pid=$!
niri_sock="$(wait_for_new_socket "$labwc_sock")" || fail "niri did not create a socket; see niri.log"
check_socket "$niri_sock"
note niri_socket "$rt/$niri_sock"
niri_ipc=""
for _ in $(seq 1 50); do
    niri_ipc="$(find "$rt" -maxdepth 1 -name "niri.$niri_sock.*.sock" -print -quit)"
    [[ -n $niri_ipc ]] && break
    sleep 0.1
done
[[ -n $niri_ipc ]] || fail "niri has no IPC socket; see niri.log"
ping_niri() { NIRI_SOCKET="$niri_ipc" timeout 5 niri msg version >/dev/null 2>&1; }
ping_niri || fail "niri does not answer on its IPC socket"
# The dmabuf global is created once the renderer is up; give it a frame.
sleep 0.3

case "$HC_TARGET" in
niri) target_sock="$niri_sock" ;;
labwc) target_sock="$labwc_sock" ;;
esac
check_socket "$target_sock"
note target "$HC_TARGET $rt/$target_sock"

# --- the test
WAYLAND_DISPLAY="$target_sock" HC_NIRI_SOCKET="$niri_ipc" HC_NIRI_PID="$niri_pid" \
    timeout --kill-after=5 "$HC_TIMEOUT" "$@" >"$out/test.stdout" 2>"$out/test.stderr"
test_exit=$?
note test_exit "$test_exit"

sleep "$HC_SETTLE"

if [[ $HC_CAPTURE == 1 ]]; then
    if WAYLAND_DISPLAY="$target_sock" timeout 10 grim "$out/frame.png" 2>>"$out/grim.log"; then
        note frame "$out/frame.png"
    else
        note frame failed
    fi
fi

# Running and not a zombie (an unreaped dead child still answers kill -0).
alive() {
    local st
    st="$(cat "/proc/$1/stat" 2>/dev/null)" || return 1
    st="${st##*) }"
    [[ ${st%% *} != Z ]]
}

dead=0
# Ask first: a compositor that is dying answers neither, and by the
# time the ping has timed out its process state is settled.
responsive=0
ping_niri && responsive=1
note niri_responsive "$responsive"
if alive "$niri_pid"; then
    note niri_alive 1
else
    wait "$niri_pid"
    note niri_status "$?"
    note niri_alive 0
    niri_pid=""
    responsive=0
fi
[[ $HC_TARGET == niri && $responsive == 0 ]] && dead=1
if alive "$labwc_pid"; then note labwc_alive 1; else
    wait "$labwc_pid"
    note labwc_alive 0
    note labwc_status "$?"
    dead=1
    labwc_pid=""
fi

((dead)) && exit 70
exit "$test_exit"
