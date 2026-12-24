#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Run one Wayland test client against a disposable, headless compositor
# stack that this script starts and stops itself:
#
#   bwrap sandbox (own PID, network and IPC namespaces; no /run, /tmp or
#   /dev of the host except the NVIDIA GPU nodes)
#     labwc, wlroots headless backend, GLES on /dev/dri/renderD128
#       niri (the installed binary, smithay), winit backend: a window
#       on that labwc, GLES on the same NVIDIA GPU
#         the test, with WAYLAND_DISPLAY pointing at that niri
#
# The owner's compositor is unreachable from inside: its runtime dir is
# not mounted, the abstract X11 sockets live in another network
# namespace, and the Intel render node does not exist in the sandbox's
# /dev. See docs/spikes/headless-compositor.md.
#
# Usage: run.sh [options] [--] <test-binary> [args...]
#   --out DIR       where logs and results go (default: a new dir under
#                   $TMPDIR, or /var/tmp)
#   --settle SECS   wait this long after the test before checking that
#                   the compositor is still alive (default 3)
#   --timeout SECS  kill the test after this long (default 120)
#   --target T      niri (default) or labwc: which compositor the test
#                   connects to
#   --capture       take a PNG of the target's outputs after the test
#                   (grim, wlr-screencopy), into DIR/frame.png
#   --udmabuf       also expose /dev/udmabuf in the sandbox
#   --scale F       niri's output scale, e.g. 1.25 (default: niri's own)
#   --backdrop HEX  niri's backdrop colour, e.g. ff00ff, so that a test
#                   can tell it from its own pixels (default: niri's own)
#   --poison-guard  test only: record the instance's own labwc socket as
#                   one of the owner's, so the socket guard must refuse
#   --labwc-mode M  set labwc's output to M (WxH@HZ, e.g. 1280x720@165)
#                   before niri starts, with hc-mode (wlr-output-management);
#                   HC_MODE_BIN overrides target/release/hc-mode
#   --quiet         no debug logs from labwc, and niri at warn unless
#                   HC_RUST_LOG says otherwise: for timing runs (the debug
#                   logs can stall the stack on disk writeback, s5b.md)
#
# Exit status: the test's own status if the compositor survived;
#   70 the target compositor died or stopped answering (DIR/result says
#      how), 71 the harness could not start the stack, 72 refused to
#      start (a guard tripped).
# DIR/result holds key=value lines: test_exit, niri_alive, niri_status,
# niri_responsive, labwc_alive, and the instance's socket. The test gets
# WAYLAND_DISPLAY, XDG_RUNTIME_DIR, HC_OUT, HC_NIRI_SOCKET and HC_NIRI_PID.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

die() {
    echo "run.sh: $*" >&2
    exit 72
}

out=""
settle=3
timeout_s=120
target=niri
capture=0
udmabuf=0
poison=0
scale=""
backdrop=""
labwc_mode=""
quiet=0
while (($#)); do
    case "$1" in
    --out) out="$2"; shift 2 ;;
    --settle) settle="$2"; shift 2 ;;
    --timeout) timeout_s="$2"; shift 2 ;;
    --target) target="$2"; shift 2 ;;
    --capture) capture=1; shift ;;
    --udmabuf) udmabuf=1; shift ;;
    --scale) scale="$2"; shift 2 ;;
    --backdrop) backdrop="$2"; shift 2 ;;
    --poison-guard) poison=1; shift ;;
    --labwc-mode) labwc_mode="$2"; shift 2 ;;
    --quiet) quiet=1; shift ;;
    --) shift; break ;;
    -*) die "unknown option $1" ;;
    *) break ;;
    esac
done
(($#)) || die "usage: run.sh [options] [--] <test-binary> [args...]"
mode_bin=""
if [[ -n $labwc_mode ]]; then
    [[ $labwc_mode =~ ^[0-9]+x[0-9]+@[0-9.]+$ ]] || die "--labwc-mode must be WxH@HZ"
    mode_bin="$(realpath -e "${HC_MODE_BIN:-$here/target/release/hc-mode}")" ||
        die "hc-mode not found; build it (cargo build --release) or set HC_MODE_BIN"
fi
case "$target" in niri | labwc) ;; *) die "--target must be niri or labwc" ;; esac
[[ -z $scale || $scale =~ ^[0-9]+(\.[0-9]+)?$ ]] || die "--scale must be a number, like 1.25"
[[ -z $backdrop || $backdrop =~ ^[0-9a-fA-F]{6}$ ]] || die "--backdrop must be six hex digits, like ff00ff"

for tool in bwrap labwc niri; do
    command -v "$tool" >/dev/null || die "$tool is not installed"
done
((capture)) && { command -v grim >/dev/null || die "--capture needs grim"; }
[[ $(id -u) != 0 ]] || die "refusing to run as root"

test_bin="$(realpath -e "$1")" || die "test binary $1 not found"
shift
case "$test_bin" in
/tmp/* | /run/* | /dev/*) die "the test binary must not live under /tmp, /run or /dev: the sandbox hides them" ;;
esac

if [[ -z "$out" ]]; then
    base="${TMPDIR:-/var/tmp}"
    mkdir -p "$base"
    out="$(mktemp -d "$base/hc.XXXXXX")"
fi
mkdir -p "$out"
out="$(realpath -e "$out")"
case "$out" in
/tmp/* | /run/* | /dev/*) die "--out must not live under /tmp, /run or /dev: the sandbox hides them" ;;
esac

# Guard: the instance's runtime dir must not be (or be inside) the
# owner's. The owner's sockets are recorded by device and inode, so the
# inner script can refuse a socket that is one of them even if it was
# reached through a bind mount or a link.
owner_rt="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
rt="$out/run"
case "$rt/" in
"$owner_rt"/*) die "runtime dir $rt is inside the owner's $owner_rt" ;;
esac
rm -rf "$rt"
mkdir -p "$out/home"
mkdir -m 700 "$rt"
mkdir -p "$out/labwc"
: >"$out/owner-sockets"
if [[ -d "$owner_rt" ]]; then
    find "$owner_rt" -maxdepth 2 -type s -printf '%D:%i %p\n' 2>/dev/null >>"$out/owner-sockets" || true
fi
find /tmp/.X11-unix -maxdepth 1 -type s -printf '%D:%i %p\n' 2>/dev/null >>"$out/owner-sockets" || true

# The config, with --scale and --backdrop written in: a copy in $out,
# so the checked-in file never changes. niri's nested (winit) output is
# named "winit".
niri_config="$here/niri.kdl"
if [[ -n $scale || -n $backdrop ]]; then
    niri_config="$out/niri.kdl"
    cp "$here/niri.kdl" "$niri_config"
    if [[ -n $backdrop ]]; then
        grep -q '^layout {$' "$niri_config" ||
            die "niri.kdl has no 'layout {' line to put the backdrop in"
        sed -i "s/^layout {\$/layout {\n    background-color \"#$backdrop\"/" "$niri_config"
    fi
    if [[ -n $scale ]]; then
        printf '\noutput "winit" {\n    scale %s\n}\n' "$scale" >>"$niri_config"
    fi
fi

niri validate -c "$niri_config" >"$out/niri-validate.log" 2>&1 ||
    die "niri.kdl does not validate (niri would fall back to its default config); see $out/niri-validate.log"

# Only the NVIDIA GPU: its render node and the proprietary driver's
# control nodes. No primary (card) node, no Intel node.
dev_args=(--dev /dev)
for d in /dev/dri/renderD128 /dev/nvidiactl /dev/nvidia0 /dev/nvidia-modeset /dev/nvidia-uvm /dev/nvidia-uvm-tools; do
    [[ -e $d ]] && dev_args+=(--dev-bind "$d" "$d")
done
[[ -e /dev/dri/renderD128 ]] || die "/dev/dri/renderD128 does not exist"
((udmabuf)) && [[ -e /dev/udmabuf ]] && dev_args+=(--dev-bind /dev/udmabuf /dev/udmabuf)

set +e
bwrap \
    --die-with-parent --new-session \
    --unshare-all \
    --ro-bind / / \
    "${dev_args[@]}" \
    --proc /proc \
    --tmpfs /run --tmpfs /tmp \
    --bind "$out" "$out" \
    --clearenv \
    --setenv PATH /usr/local/bin:/usr/bin \
    --setenv HOME "$out/home" \
    --setenv XDG_RUNTIME_DIR "$rt" \
    --setenv XDG_CONFIG_HOME "$out/home/.config" \
    --setenv XDG_CACHE_HOME "$out/home/.cache" \
    --setenv XDG_STATE_HOME "$out/home/.state" \
    --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/10_nvidia.json \
    --setenv VK_DRIVER_FILES /usr/share/vulkan/icd.d/nvidia_icd.json \
    --setenv HC_OUT "$out" \
    --setenv HC_OWNER_RT "$owner_rt" \
    --setenv HC_SETTLE "$settle" \
    --setenv HC_TIMEOUT "$timeout_s" \
    --setenv HC_TARGET "$target" \
    --setenv HC_CAPTURE "$capture" \
    --setenv HC_POISON "$poison" \
    --setenv NO_COLOR 1 \
    --setenv HC_NIRI_CONFIG "$niri_config" \
    --setenv RUST_LOG "${HC_RUST_LOG:-$( ((quiet)) && echo warn || echo niri=debug,smithay=debug)}" \
    --setenv HC_LABWC_DEBUG "$( ((quiet)) || echo 1)" \
    --setenv HC_LABWC_MODE "$labwc_mode" \
    --setenv HC_MODE_BIN "$mode_bin" \
    -- bash "$here/inner.sh" "$test_bin" "$@"
status=$?
set -e
echo "run.sh: results in $out (exit $status)" >&2
exit "$status"
