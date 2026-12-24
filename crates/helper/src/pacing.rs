// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A/V sync across the hop: how late the compositor shows the frames,
//! turned into mpv's `audio-delay` (spike S5e, `docs/spikes/s5e.md`).
//!
//! The render thread blocks in `mpv_render_context_render` until each
//! frame's target time and reports the swap right after sending it,
//! which paces playback with the ideal cadence. mpv then takes each frame
//! as shown at its target time, so its own `avsync` reads 0 while the
//! picture is really late by the compositor's latency: 9 ms on a 160 Hz
//! output and 25 ms on a 61 Hz one in S5e's measurements. Nimbus reports
//! when each frame was shown ([`frame::ToHelper::FramePresented`]), and
//! [`AvSync`] delays the audio by the median lateness.
//!
//! - **The window**: at least [`MIN_SAMPLES`] presentations spanning at
//!   least [`WINDOW`]. At 60 fps on a 61.3 Hz output the lateness swings
//!   by 11 ms with the beat of the two rates (about 0.8 s); S5e's 1 s
//!   window chased it with 12 changes in 20 s.
//! - **Hysteresis**: the delay changes only when the median moves by more
//!   than [`HYSTERESIS`]. Each change makes mpv resync the audio, a small
//!   audible step, so steady playback gets one at start-up.
//! - **Bounds**: [`MIN_DELAY`]..=[`MAX_DELAY`]. Nimbus is trusted, but a
//!   wrong clock should not push the sound a second away.
//! - **What is measured**: frames with a target time that left in time.
//!   Redraws carry none (mpv's `vo.c` sets a redraw's pts to 0, and the
//!   render thread zeroes any frame flagged as one), and a frame that
//!   left more than [`LEFT_LATE`] after its target (a seek, a load, a
//!   stall) measures the helper, not the compositor. Without the refresh
//!   period, which Nimbus does not send, "one refresh" is bounded by
//!   [`LEFT_LATE`]: every output above 20 Hz refreshes within it.
//! - **Order**: reports may come out of order (Nimbus drops a frame it
//!   never committed before an earlier one is shown), so each report
//!   takes only its own frame; frames that never get one are forgotten
//!   after [`KEEP`] more.
//! - **Applied**: the delay compared with is the one mpv accepted
//!   ([`DelayRequest::confirm`]), so a refused set is asked for again at
//!   the next window.
//!
//! Rejected (s5e.md): reporting the swap at the presentation instead,
//! which halves the frame rate once the presentation takes two refreshes
//! (libmpv's flip waits for one more swap after each draw); and doing the
//! compensation in Nimbus over the IPC socket, which has the same data but
//! no path from the frames thread to the player worker.
//!
//! `audio-delay` is the helper's from now on: a user A/V offset, if Nimbus
//! ever offers one, must come here as a term to add, or the two would
//! overwrite each other.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};

/// Presentations per window, at least.
pub const MIN_SAMPLES: usize = 60;
/// The time a window spans, at least, in nanoseconds.
pub const WINDOW: u64 = 2_000_000_000;
/// The least change of the median that moves the delay, in nanoseconds.
pub const HYSTERESIS: i64 = 8_000_000;
/// The earliest audio-delay set: the picture early by 100 ms.
pub const MIN_DELAY: i64 = -100_000_000;
/// The latest audio-delay set: 500 ms.
pub const MAX_DELAY: i64 = 500_000_000;
/// Frames sent remembered for their fate: more than the pool and the
/// presentation latency keep in flight.
pub const KEEP: usize = 32;
/// A frame that left later than this after its target is not measured,
/// in nanoseconds.
pub const LEFT_LATE: u64 = 50_000_000;
/// Samples a window holds at most; the oldest go first. A window fills
/// at [`MIN_SAMPLES`] and [`WINDOW`], so this is reached only by a rate
/// above 500 frames a second.
pub const MAX_SAMPLES: usize = 1024;

#[derive(Clone, Copy, Debug)]
struct Sent {
    sequence: u64,
    pts_ns: u64,
    /// When it left, `CLOCK_MONOTONIC` ns.
    at_ns: u64,
}

/// The lateness of the presentations.
#[derive(Debug, Default)]
pub struct AvSync {
    sent: VecDeque<Sent>,
    /// (presented at, lateness) of the current window.
    late: VecDeque<(u64, i64)>,
}

impl AvSync {
    /// Frame `sequence` was sent at `now_ns` to be shown at `pts_ns`
    /// (both `CLOCK_MONOTONIC`). A frame with no target (`pts_ns` 0) or
    /// that left more than [`LEFT_LATE`] after it is not measured.
    pub fn sent(&mut self, sequence: u64, pts_ns: u64, now_ns: u64) {
        if pts_ns == 0 || now_ns.saturating_sub(pts_ns) > LEFT_LATE {
            return;
        }
        if self.sent.len() == KEEP {
            self.sent.pop_front();
        }
        self.sent.push_back(Sent {
            sequence,
            pts_ns,
            at_ns: now_ns,
        });
    }

    /// A new pool: its sequences start again, so the frames sent so far
    /// are forgotten. The window and the delay stay: the latency is the
    /// output's, not the pool's.
    pub fn reset(&mut self) {
        self.sent.clear();
    }

    /// Frame `sequence` was shown at `time_ns`, or not at all (`None`).
    /// Returns the window it completed, if it did: with the audio delay
    /// in nanoseconds to ask for ([`Window::ask`]) when the median is
    /// more than [`HYSTERESIS`] from `applied`, the delay mpv has now.
    ///
    /// A presentation earlier than the frame's send is an older pool's
    /// frame of the same sequence (a report that crossed the pool reset)
    /// and is ignored.
    pub fn fate(&mut self, sequence: u64, time_ns: Option<u64>, applied: i64) -> Option<Window> {
        let at = self.sent.iter().position(|s| s.sequence == sequence)?;
        // Only this frame: an earlier one's report may still come.
        let sent = self.sent.remove(at)?;
        let time_ns = time_ns.filter(|&t| t >= sent.at_ns)?;
        let late = i64::try_from(i128::from(time_ns) - i128::from(sent.pts_ns)).ok()?;
        if self.late.len() == MAX_SAMPLES {
            self.late.pop_front();
        }
        self.late.push_back((time_ns, late));
        let first = self.late.front().map_or(time_ns, |l| l.0);
        if self.late.len() < MIN_SAMPLES || time_ns.saturating_sub(first) < WINDOW {
            return None;
        }
        let mut values: Vec<i64> = self.late.drain(..).map(|l| l.1).collect();
        values.sort_unstable();
        let at = |q: usize| values[(values.len() - 1) * q / 100];
        let median = values[values.len() / 2];
        let clamped = median.clamp(MIN_DELAY, MAX_DELAY);
        Some(Window {
            count: values.len(),
            span_ns: time_ns.saturating_sub(first),
            median_ns: median,
            p10_ns: at(10),
            p90_ns: at(90),
            applied_ns: applied,
            ask: (clamped.abs_diff(applied) > HYSTERESIS.unsigned_abs()).then_some(clamped),
        })
    }
}

/// A full window of presentations: how late the compositor showed the
/// frames (presented minus target), and what came of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// Presentations in it.
    pub count: usize,
    /// From its first presentation to its last.
    pub span_ns: u64,
    /// The median lateness, before the bounds.
    pub median_ns: i64,
    /// The 10th percentile.
    pub p10_ns: i64,
    /// The 90th percentile.
    pub p90_ns: i64,
    /// The delay mpv had.
    pub applied_ns: i64,
    /// The delay to ask for, if it should change.
    pub ask: Option<i64>,
}

impl std::fmt::Display for Window {
    /// The debug readout's line (`NIMBUS_DEBUG_AVSYNC=1`, `main.rs`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[expect(clippy::cast_precision_loss, reason = "milliseconds for a log line")]
        let ms = |ns: i64| ns as f64 / 1e6;
        #[expect(clippy::cast_precision_loss, reason = "seconds for a log line")]
        let span = self.span_ns as f64 / 1e9;
        write!(
            f,
            "avsync window: n={} span={span:.2}s presented-target median={:+.2}ms \
             p10={:+.2}ms p90={:+.2}ms audio-delay={:+.2}ms",
            self.count,
            ms(self.median_ns),
            ms(self.p10_ns),
            ms(self.p90_ns),
            ms(self.applied_ns),
        )?;
        match self.ask {
            Some(ns) => write!(f, " -> {:+.2}ms", ms(ns)),
            None => write!(f, " (kept)"),
        }
    }
}

/// The delay the render thread wants the core thread to set (the render
/// thread may not call a property itself, ADR 0034), and the one mpv
/// accepted last.
#[derive(Debug)]
pub struct DelayRequest {
    wanted: AtomicI64,
    applied: AtomicI64,
}

const NONE: i64 = i64::MIN;

impl Default for DelayRequest {
    fn default() -> Self {
        Self {
            wanted: AtomicI64::new(NONE),
            // mpv's default `audio-delay`.
            applied: AtomicI64::new(0),
        }
    }
}

impl DelayRequest {
    /// Asks for `ns`; a request not taken yet is replaced.
    pub fn put(&self, ns: i64) {
        self.wanted.store(ns.max(NONE + 1), Ordering::Release);
    }

    /// The delay asked for since the last take, if any.
    pub fn take(&self) -> Option<i64> {
        let ns = self.wanted.swap(NONE, Ordering::AcqRel);
        (ns != NONE).then_some(ns)
    }

    /// mpv accepted `ns`.
    pub fn confirm(&self, ns: i64) {
        self.applied.store(ns, Ordering::Release);
    }

    /// The delay mpv accepted last.
    pub fn applied(&self) -> i64 {
        self.applied.load(Ordering::Acquire)
    }

    /// Takes the delay asked for, if any, and has `set` set it as
    /// `audio-delay`'s value; it counts as applied only if `set` succeeds,
    /// so a refused one is asked for again at the next window.
    pub fn apply<E>(&self, set: impl FnOnce(&str) -> Result<(), E>) {
        if let Some(ns) = self.take()
            && set(&audio_delay_value(ns)).is_ok()
        {
            self.confirm(ns);
        }
    }

    /// Whether a request waits to be taken.
    #[cfg(test)]
    pub fn pending(&self) -> bool {
        self.wanted.load(Ordering::Acquire) != NONE
    }
}

/// `audio-delay`'s value for `ns`, in seconds as mpv parses it.
#[must_use]
pub fn audio_delay_value(ns: i64) -> String {
    #[expect(
        clippy::cast_precision_loss,
        reason = "bounded to a second, far inside f64's exact range"
    )]
    let seconds = ns as f64 / 1e9;
    format!("{seconds:.4}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const MS_I: i64 = 1_000_000;

    /// A/V sync with mpv accepting every delay asked for.
    #[derive(Default)]
    struct Rig {
        av: AvSync,
        applied: i64,
    }

    impl Rig {
        fn fate(&mut self, sequence: u64, time_ns: Option<u64>) -> Option<i64> {
            let asked = self
                .av
                .fate(sequence, time_ns, self.applied)
                .and_then(|w| w.ask);
            if let Some(ns) = asked {
                self.applied = ns;
            }
            asked
        }

        /// Sends and shows `n` frames of `period` ms, each `late` ms
        /// after its target, starting at sequence `from` and time `t0`;
        /// returns every delay asked for.
        fn play(&mut self, from: u64, n: u64, t0: u64, period: u64, late: u64) -> Vec<i64> {
            let mut asked = Vec::new();
            for i in 0..n {
                let pts = t0 + i * period * MS;
                self.av.sent(from + i, pts, pts - MS);
                asked.extend(self.fate(from + i, Some(pts + late * MS)));
            }
            asked
        }
    }

    #[test]
    fn the_delay_follows_the_median_lateness_once_a_window_is_full() {
        let mut r = Rig::default();
        // 60 frames at 24 fps (2.4 s), 25 ms late: one window, one change.
        let asked = r.play(1, 60, 1_000 * MS, 41, 25);
        assert_eq!(asked, [25 * MS_I]);
        // Within the hysteresis: nothing to change.
        assert_eq!(r.play(61, 60, 3_500 * MS, 41, 32), []);
        // Moved by more than it: changed.
        assert_eq!(r.play(121, 60, 6_000 * MS, 41, 9), [9 * MS_I]);
    }

    #[test]
    fn a_delay_mpv_refused_is_asked_for_again() {
        let mut av = AvSync::default();
        let mut asked = Vec::new();
        for window in 0..2u64 {
            for i in 0..60u64 {
                let seq = window * 60 + i + 1;
                let pts = 1_000 * MS + seq * 41 * MS;
                av.sent(seq, pts, pts - MS);
                // Never applied: mpv still has 0.
                asked.extend(av.fate(seq, Some(pts + 25 * MS), 0).and_then(|w| w.ask));
            }
        }
        assert_eq!(asked, [25 * MS_I, 25 * MS_I]);
    }

    #[test]
    fn a_window_needs_both_its_samples_and_its_time() {
        let mut r = Rig::default();
        // 120 frames in 1.2 s: enough samples, not enough time.
        assert_eq!(r.play(1, 120, 1_000 * MS, 10, 30), []);
        let mut r = Rig::default();
        // 59 frames over 4 s: enough time, not enough samples.
        assert_eq!(r.play(1, 59, 1_000 * MS, 70, 30), []);
        assert_eq!(r.play(60, 1, 5_200 * MS, 70, 30), [30 * MS_I]);
    }

    #[test]
    fn a_window_holds_at_most_max_samples() {
        let mut r = Rig::default();
        // 1500 frames 1 ms apart: the first 476 are dropped, so the
        // window spans 1024 ms only, and is not full yet.
        assert_eq!(r.play(1, 1_500, 1_000 * MS, 1, 30), []);
        assert_eq!(r.av.late.len(), MAX_SAMPLES);
        assert_eq!(r.av.late[0].0, (1_000 + 476 + 30) * MS);
        // A time before the window's first (a clock gone backwards)
        // fills nothing, and does not overflow.
        r.av.sent(5_000, 2 * MS, MS);
        assert_eq!(r.fate(5_000, Some(3 * MS)), None);
    }

    #[test]
    fn the_median_ignores_outliers_and_the_bounds_hold() {
        let mut r = Rig::default();
        let mut asked = Vec::new();
        for i in 0..61u64 {
            let pts = 1_000 * MS + i * 40 * MS;
            r.av.sent(i + 1, pts, pts - MS);
            // A few presentations a second late (a hold, a stall).
            let late = if i % 10 == 0 { 1_000 } else { 20 };
            asked.extend(r.fate(i + 1, Some(pts + late * MS)));
        }
        assert_eq!(asked, [20 * MS_I]);
        let mut r = Rig::default();
        assert_eq!(
            r.play(1, 61, 1_000 * MS, 40, 900),
            [MAX_DELAY],
            "at most MAX_DELAY"
        );
    }

    #[test]
    fn frames_not_shown_and_strangers_are_not_measured() {
        let mut r = Rig::default();
        r.av.sent(1, 1_000 * MS, 999 * MS);
        // Not a frame sent.
        assert_eq!(r.fate(7, Some(1_010 * MS)), None);
        assert_eq!(r.av.late, []);
        // Not shown.
        assert_eq!(r.fate(1, None), None);
        assert_eq!(r.av.late, []);
        // Already had its fate.
        assert_eq!(r.fate(1, Some(1_010 * MS)), None);
        assert_eq!(r.av.late, []);
        // No target time.
        r.av.sent(2, 0, 1_000 * MS);
        assert_eq!(r.fate(2, Some(1_010 * MS)), None);
        assert_eq!(r.av.late, []);
    }

    #[test]
    fn frames_that_left_late_are_not_measured() {
        let mut r = Rig::default();
        // Sent 51 ms after its target (a seek, a stall): not measured.
        r.av.sent(1, 1_000 * MS, 1_051 * MS);
        assert_eq!(r.fate(1, Some(1_060 * MS)), None);
        assert_eq!(r.av.late, []);
        // 50 ms after it still is.
        r.av.sent(2, 1_100 * MS, 1_150 * MS);
        assert_eq!(r.fate(2, Some(1_160 * MS)), None);
        assert_eq!(r.av.late, [(1_160 * MS, 60 * MS_I)]);
    }

    #[test]
    fn reports_out_of_order_each_take_their_own_frame() {
        let mut r = Rig::default();
        r.av.sent(1, 1_000 * MS, 990 * MS);
        r.av.sent(2, 1_010 * MS, 1_000 * MS);
        // Frame 2 was dropped unseen before frame 1's presentation came.
        assert_eq!(r.fate(2, None), None);
        assert_eq!(r.fate(1, Some(1_020 * MS)), None);
        assert_eq!(r.av.late, [(1_020 * MS, 20 * MS_I)]);
        // Frames that never get a report are forgotten after KEEP more.
        for seq in 10..10 + KEEP as u64 {
            r.av.sent(seq, 2_000 * MS, 1_990 * MS);
        }
        assert_eq!(r.av.sent.len(), KEEP);
        r.av.sent(100, 2_000 * MS, 1_990 * MS);
        assert_eq!(r.av.sent.len(), KEEP);
        assert_eq!(r.fate(10, Some(2_010 * MS)), None);
        assert_eq!(r.av.late.len(), 1, "frame 10 was forgotten");
    }

    #[test]
    fn a_report_that_crossed_a_pool_reset_is_ignored() {
        let mut r = Rig::default();
        r.av.sent(5, 1_000 * MS, 990 * MS);
        r.av.sent(1, 1_040 * MS, 1_030 * MS);
        r.av.reset();
        // The old pool's frame 5 is forgotten.
        assert_eq!(r.fate(5, Some(1_060 * MS)), None);
        assert_eq!(r.av.late, []);
        // The new pool's frame 1, sent at 2 s.
        r.av.sent(1, 2_010 * MS, 2_000 * MS);
        // The old pool's frame 1, shown at 1.5 s: before this one left.
        assert_eq!(r.fate(1, Some(1_500 * MS)), None);
        assert_eq!(r.av.late, []);
        r.av.sent(2, 2_050 * MS, 2_040 * MS);
        assert_eq!(r.fate(2, Some(2_060 * MS)), None);
        assert_eq!(r.av.late, [(2_060 * MS, 10 * MS_I)]);
    }

    #[test]
    fn only_the_last_request_is_taken_once() {
        let r = DelayRequest::default();
        assert_eq!(r.take(), None);
        r.put(5);
        r.put(-7);
        assert_eq!(r.take(), Some(-7));
        assert_eq!(r.take(), None);
        r.put(i64::MIN);
        assert_eq!(r.take(), Some(i64::MIN + 1));
    }

    #[test]
    fn a_delay_counts_as_applied_only_once_mpv_takes_it() {
        let r = DelayRequest::default();
        assert_eq!(r.applied(), 0);
        r.put(25_300_000);
        r.apply(|_| Err(()));
        assert_eq!(r.applied(), 0, "refused");
        assert!(!r.pending(), "taken");
        r.put(25_300_000);
        let mut set = None;
        r.apply(|v| {
            set = Some(v.to_owned());
            Ok::<_, ()>(())
        });
        assert_eq!(set.as_deref(), Some("0.0253"));
        assert_eq!(r.applied(), 25_300_000);
        // Nothing asked: nothing set.
        r.apply(|_| -> Result<(), ()> { panic!("nothing to set") });
    }

    #[test]
    fn a_full_window_reports_its_spread_and_what_came_of_it() {
        let mut av = AvSync::default();
        let mut windows = Vec::new();
        // 100 frames at 25 ms, late by 1..=100 ms, mpv at 5 ms.
        for i in 0..100u64 {
            let pts = 1_000 * MS + i * 25 * MS;
            av.sent(i + 1, pts, pts - MS);
            windows.extend(av.fate(i + 1, Some(pts + (i + 1) * MS), 5 * MS_I));
        }
        // The window filled at the 78th (2 s from the first).
        let [w] = windows.as_slice() else {
            panic!("{windows:?}");
        };
        assert_eq!(
            *w,
            Window {
                count: 78,
                span_ns: 2_002 * MS,
                median_ns: 40 * MS_I,
                p10_ns: 8 * MS_I,
                p90_ns: 70 * MS_I,
                applied_ns: 5 * MS_I,
                ask: Some(40 * MS_I),
            }
        );
        assert_eq!(
            w.to_string(),
            "avsync window: n=78 span=2.00s presented-target median=+40.00ms \
             p10=+8.00ms p90=+70.00ms audio-delay=+5.00ms -> +40.00ms"
        );
        let kept = Window { ask: None, ..*w };
        assert!(kept.to_string().ends_with("audio-delay=+5.00ms (kept)"));
    }

    #[test]
    fn the_value_is_in_seconds() {
        assert_eq!(audio_delay_value(25_300_000), "0.0253");
        assert_eq!(audio_delay_value(-100_000_000), "-0.1000");
        assert_eq!(audio_delay_value(0), "0.0000");
    }
}
