#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""S5e: judder and A/V sync from one run of s5b with the S5e helper options.

    s5e-analyze.py CASE_DIR FPS [--hz NOMINAL] [--skip S]

Reads CASE_DIR/test.stdout (the bench report, its s5e_presented) and
CASE_DIR/helper-report.json (s5e_frames, s5e_fates, s5e_audio) and prints
one JSON object:

- refresh_ms: the output's refresh period, estimated from the video
  presentation times (the largest period that nearly every interval is a
  multiple of), and what the feedback reported;
- cadence: for every content frame (the test pattern's frame number that
  the helper read back), how many refreshes it stayed on screen, as a
  histogram, against the ideal (refresh rate / fps, so floor and ceil of
  it); the residual of each frame's first presentation against a straight
  line through all of them (judder, ms); frames never shown;
- present_intervals: histogram of intervals between consecutive video
  presentations, in refreshes;
- av: content time of each frame (N / fps) minus the audio position at the
  moment it was presented (mpv's audio-pts, interpolated at real-time
  rate from the nearest earlier sample): positive means the picture
  shows a later content time than the sound, so video leads. Also mpv's
  own `avsync` property, sampled every 20 ms.

The first S seconds (default 1.5) of presentations are skipped: start-up.
"""

import json
import math
import statistics
import sys
from collections import Counter


def pct(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, max(0, round((len(v) - 1) * p)))] if v else None


def summ(v):
    if not v:
        return None
    r = lambda x: round(x, 2)
    return {
        "n": len(v),
        "mean": r(statistics.fmean(v)),
        "sd": r(statistics.pstdev(v)),
        "p1": r(pct(v, 0.01)),
        "p50": r(pct(v, 0.5)),
        "p99": r(pct(v, 0.99)),
        "min": r(min(v)),
        "max": r(max(v)),
    }


def fit_period(intervals_ms, nominal_hz):
    """With a nominal rate: the period within -8 %..+3 % of it (the
    headless output runs a little slower than asked, see s5e.md) that
    leaves the smallest RMS residual from whole multiples."""
    p0 = 1e3 / nominal_hz
    best = None
    p = p0 * 0.92
    while p <= p0 * 1.03:
        r = math.sqrt(statistics.fmean([(d - round(d / p) * p) ** 2 for d in intervals_ms]))
        if best is None or r < best[0]:
            best = (r, p)
        p += 0.0005
    ks = [(d, round(d / best[1])) for d in intervals_ms]
    return sum(d * k for d, k in ks) / sum(k * k for _, k in ks if k)


def estimate_period(intervals_ms):
    """The refresh period: the intervals fall in clusters at whole
    multiples of it, so it is the smallest gap between two cluster
    centres (or the one centre), refined by least squares. The same as
    the helper's estimate_period_ns."""
    iv = sorted(d for d in intervals_ms if d > 1.0)
    centres = []
    start = 0
    for i in range(1, len(iv) + 1):
        if i == len(iv) or iv[i] - iv[i - 1] > 1.0:
            if (i - start) * 20 >= len(iv):
                centres.append(iv[(start + i) // 2])
            start = i
    if not centres:
        return None
    p = centres[0] if len(centres) == 1 else min(b - a for a, b in zip(centres, centres[1:]))
    ks = [(d, round(d / p)) for d in iv]
    return sum(d * k for d, k in ks) / sum(k * k for _, k in ks)


def main():
    case, fps = sys.argv[1], float(sys.argv[2])
    skip = float(sys.argv[sys.argv.index("--skip") + 1]) if "--skip" in sys.argv else 1.5
    rep = json.load(open(f"{case}/test.stdout"))
    hel = json.load(open(f"{case}/helper-report.json"))
    pres = sorted(rep["s5e_presented"], key=lambda r: r[2])
    frames = {seq: (num, flags) for seq, num, _target, _rendered, flags in hel["s5e_frames"]}
    targets = {seq: target for seq, _n, target, _r, _f in hel["s5e_frames"]}
    fates = hel["s5e_fates"]
    reported_refresh = sorted({f[3] for f in fates if f[3]})
    if not pres:
        print(json.dumps({"error": "nothing presented"}))
        return
    t_start = pres[0][2] + skip * 1e9
    pres = [p for p in pres if p[2] >= t_start]

    # Content frame number per presentation: a repeat shows the last one.
    shown = []
    last = None
    for seq, _committed, t in pres:
        num, _flags = frames.get(seq, (None, 0))
        if num is None:
            num = last
        if num is not None:
            shown.append((t, num, seq))
            last = num
    times = [t for t, _, _ in shown]
    intervals = [(b - a) / 1e6 for a, b in zip(times, times[1:])]
    nominal = float(sys.argv[sys.argv.index("--hz") + 1]) if "--hz" in sys.argv else None
    if not intervals:
        period = None
    elif nominal:
        period = fit_period(intervals, nominal)
    else:
        period = estimate_period(intervals)

    out = {
        "presentations": len(shown),
        "refresh_ms": {
            "estimated": round(period, 3) if period else None,
            "estimated_hz": round(1e3 / period, 2) if period else None,
            "reported_ns": reported_refresh[:4],
        },
        "fates": dict(Counter({1: "presented", 2: "discarded", 4: "dropped"}.get(f[1], f[1]) for f in fates)),
        "mpv": {k: hel.get(k) for k in (
            "video_sync", "display_fps", "estimated_display_fps", "vsync_jitter",
            "frame_drop_count", "vo_delayed_frame_count", "mistimed_frame_count",
            "mpv_options", "swap_on_present", "block", "frames_sent", "swap_credit",
            "av_comp_changes")},
        "repeats": rep["totals"].get("repeats"),
    }

    # Cadence: first presentation of each content frame.
    first = {}
    for t, num, _ in shown:
        first.setdefault(num, t)
    nums = sorted(first)
    # Ignore a wrap of the looped clip: keep the longest increasing run.
    if period:
        dur = []
        for a, b in zip(nums, nums[1:]):
            if b == a + 1:
                dur.append(round((first[b] - first[a]) / 1e6 / period))
        ratio = (1e3 / period) / fps
        ideal = sorted({math.floor(ratio), math.ceil(ratio)})
        hist = Counter(dur)
        # A frame rate that is not a multiple of the refresh shows as a
        # residual even with a perfect cadence: uniform over one period.
        out["quantisation_floor_sd_ms"] = round(period / math.sqrt(12), 2) if abs(ratio - round(ratio)) > 0.05 else 0
        out["cadence"] = {
            "ideal_refreshes_per_frame": round(ratio, 4),
            "ideal_values": ideal,
            "histogram": dict(sorted(hist.items())),
            "off_ideal": sum(n for k, n in hist.items() if k not in ideal),
            "off_ideal_pct": round(100 * sum(n for k, n in hist.items() if k not in ideal) / max(1, len(dur)), 2),
            "mean_refreshes": round(statistics.fmean(dur), 4) if dur else None,
        }
        out["present_intervals"] = dict(sorted(Counter(round(d / period) for d in intervals).items()))
    missing = [n for n in range(nums[0], nums[-1] + 1) if n not in first]
    out["frames_shown"] = len(nums)
    out["frames_never_shown"] = len(missing)
    # Judder: residual against a straight line (least squares) of first
    # presentation time over frame number.
    xs = nums
    ys = [first[n] / 1e6 for n in nums]
    if len(xs) > 2:
        mx, my = statistics.fmean(xs), statistics.fmean(ys)
        sxx = sum((x - mx) ** 2 for x in xs)
        slope = sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / sxx
        res = [y - (my + slope * (x - mx)) for x, y in zip(xs, ys)]
        out["judder_ms"] = {
            "fitted_frame_ms": round(slope, 4),
            "ideal_frame_ms": round(1e3 / fps, 4),
            "residual": summ(res),
        }
    # Commit to presentation, as the compositor reports it.
    commit = {seq: c for seq, c, _t in pres}
    out["commit_to_present_ms"] = summ([(t - commit[s]) / 1e6 for t, _, s in shown if commit.get(s)])
    # Presentation against mpv's target time.
    late = [(t - targets[s]) / 1e6 for t, _, s in shown if targets.get(s)]
    out["presented_minus_target_ms"] = summ(late)

    # A/V: audio samples (mono ns, audio-pts s).
    aud = [(a[0], float(a[1])) for a in hel["s5e_audio"] if a[1] not in ("", None)]
    avs = [float(a[2]) * 1e3 for a in hel["s5e_audio"] if a[2] not in ("", None) and a[0] >= t_start]
    offs = []
    j = 0
    for n in nums:
        t = first[n]
        while j + 1 < len(aud) and aud[j + 1][0] <= t:
            j += 1
        if not aud or aud[j][0] > t or t - aud[j][0] > 100e6:
            continue
        pos = aud[j][1] + (t - aud[j][0]) / 1e9
        off = (n / fps - pos) * 1e3
        if abs(off) < 1000:
            offs.append(off)
    out["av"] = {
        "video_minus_audio_ms": summ(offs),
        "mpv_avsync_ms": summ(avs),
    }
    print(json.dumps(out, indent=1))


if __name__ == "__main__":
    main()
