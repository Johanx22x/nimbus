// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A/V sync across the hop: how late the compositor shows the frames,
//! turned into mpv's `audio-delay` (spike S5e, `docs/spikes/s5e.md`).
//!
//! The render thread blocks in `mpv_render_context_render` until each
//! frame's target time and reports the swap right after sending it,
//! which paces playback with the ideal cadence. mpv then takes each frame
//! as shown at its target time, so its own `avsync` reads 0 while the
//! picture is really late by the compositor's latency: 9 ms on a 160 Hz
//! output and 25 ms on a 61 Hz one in S5e's measurements. Teno reports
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
//! - **Bounds**: [`MIN_DELAY`]..=[`MAX_DELAY`]. Teno is trusted, but a
//!   wrong clock should not push the sound a second away.
//!
//! Rejected (s5e.md): reporting the swap at the presentation instead,
//! which halves the frame rate once the presentation takes two refreshes
//! (libmpv's flip waits for one more swap after each draw); and doing the
//! compensation in Teno over the IPC socket, which has the same data but
//! no path from the frames thread to the player worker.
//!
//! `audio-delay` is the helper's from now on: a user A/V offset, if Teno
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
const KEEP: usize = 32;

#[derive(Clone, Copy, Debug)]
struct Sent {
    sequence: u64,
    pts_ns: u64,
    /// When it left, `CLOCK_MONOTONIC` ns.
    at_ns: u64,
}

/// The lateness of the presentations, and the delay last asked for.
#[derive(Debug, Default)]
pub struct AvSync {
    sent: VecDeque<Sent>,
    /// (presented at, lateness) of the current window.
    late: Vec<(u64, i64)>,
    applied: i64,
}

impl AvSync {
    /// Frame `sequence` was sent at `now_ns` to be shown at `pts_ns`
    /// (both `CLOCK_MONOTONIC`); a frame with no target (`pts_ns` 0) is
    /// not measured.
    pub fn sent(&mut self, sequence: u64, pts_ns: u64, now_ns: u64) {
        if pts_ns == 0 {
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
    /// Returns the new audio delay in nanoseconds when it should change.
    ///
    /// A presentation earlier than the frame's send is an older pool's
    /// frame of the same sequence (Teno's report crossed the pool reset)
    /// and is ignored.
    pub fn fate(&mut self, sequence: u64, time_ns: Option<u64>) -> Option<i64> {
        let at = self.sent.iter().position(|s| s.sequence == sequence)?;
        let sent = self.sent[at];
        // Older frames have had their fate, or never will.
        self.sent.drain(..=at);
        let time_ns = time_ns.filter(|&t| t >= sent.at_ns)?;
        let late = i64::try_from(i128::from(time_ns) - i128::from(sent.pts_ns)).ok()?;
        self.late.push((time_ns, late));
        let first = self.late.first().map_or(time_ns, |l| l.0);
        if self.late.len() < MIN_SAMPLES || time_ns - first < WINDOW {
            return None;
        }
        let mut values: Vec<i64> = self.late.drain(..).map(|l| l.1).collect();
        values.sort_unstable();
        let median = values[values.len() / 2].clamp(MIN_DELAY, MAX_DELAY);
        if (median - self.applied).abs() <= HYSTERESIS {
            return None;
        }
        self.applied = median;
        Some(median)
    }
}

/// The delay the render thread wants the core thread to set: the render
/// thread may not call a property itself (ADR 0034).
#[derive(Debug)]
pub struct DelayRequest(AtomicI64);

const NONE: i64 = i64::MIN;

impl Default for DelayRequest {
    fn default() -> Self {
        Self(AtomicI64::new(NONE))
    }
}

impl DelayRequest {
    /// Asks for `ns`; a request not taken yet is replaced.
    pub fn put(&self, ns: i64) {
        self.0.store(ns.max(NONE + 1), Ordering::Release);
    }

    /// The delay asked for since the last take, if any.
    pub fn take(&self) -> Option<i64> {
        let ns = self.0.swap(NONE, Ordering::AcqRel);
        (ns != NONE).then_some(ns)
    }

    /// Whether a request waits to be taken.
    #[cfg(test)]
    pub fn pending(&self) -> bool {
        self.0.load(Ordering::Acquire) != NONE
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

    /// Sends and shows `n` frames of `period` ms, each `late` ms after
    /// its target, starting at sequence `from` and time `t0`; returns
    /// every delay asked for.
    fn play(av: &mut AvSync, from: u64, n: u64, t0: u64, period: u64, late: u64) -> Vec<i64> {
        let mut asked = Vec::new();
        for i in 0..n {
            let pts = t0 + i * period * MS;
            av.sent(from + i, pts, pts - MS);
            asked.extend(av.fate(from + i, Some(pts + late * MS)));
        }
        asked
    }

    #[test]
    fn the_delay_follows_the_median_lateness_once_a_window_is_full() {
        let mut av = AvSync::default();
        // 60 frames at 24 fps (2.4 s), 25 ms late: one window, one change.
        let asked = play(&mut av, 1, 60, 1_000 * MS, 41, 25);
        assert_eq!(asked, [25 * MS_I]);
        // Within the hysteresis: nothing to change.
        assert_eq!(play(&mut av, 61, 60, 3_500 * MS, 41, 32), []);
        // Moved by more than it: changed.
        assert_eq!(play(&mut av, 121, 60, 6_000 * MS, 41, 9), [9 * MS_I]);
    }

    #[test]
    fn a_window_needs_both_its_samples_and_its_time() {
        let mut av = AvSync::default();
        // 120 frames in 1.2 s: enough samples, not enough time.
        assert_eq!(play(&mut av, 1, 120, 1_000 * MS, 10, 30), []);
        let mut av = AvSync::default();
        // 59 frames over 4 s: enough time, not enough samples.
        assert_eq!(play(&mut av, 1, 59, 1_000 * MS, 70, 30), []);
        assert_eq!(play(&mut av, 60, 1, 5_200 * MS, 70, 30), [30 * MS_I]);
    }

    #[test]
    fn the_median_ignores_outliers_and_the_bounds_hold() {
        let mut av = AvSync::default();
        let mut asked = Vec::new();
        for i in 0..61u64 {
            let pts = 1_000 * MS + i * 40 * MS;
            av.sent(i + 1, pts, pts - MS);
            // A few presentations a second late (a hold, a stall).
            let late = if i % 10 == 0 { 1_000 } else { 20 };
            asked.extend(av.fate(i + 1, Some(pts + late * MS)));
        }
        assert_eq!(asked, [20 * MS_I]);
        let mut av = AvSync::default();
        assert_eq!(
            play(&mut av, 1, 61, 1_000 * MS, 40, 900),
            [MAX_DELAY],
            "at most MAX_DELAY"
        );
    }

    #[test]
    fn frames_not_shown_and_strangers_are_not_measured() {
        let mut av = AvSync::default();
        av.sent(1, 1_000 * MS, 999 * MS);
        // Not a frame sent.
        assert_eq!(av.fate(7, Some(1_010 * MS)), None);
        assert_eq!(av.late, []);
        // Not shown.
        assert_eq!(av.fate(1, None), None);
        assert_eq!(av.late, []);
        // Already had its fate.
        assert_eq!(av.fate(1, Some(1_010 * MS)), None);
        assert_eq!(av.late, []);
        // No target time.
        av.sent(2, 0, 1_000 * MS);
        assert_eq!(av.fate(2, Some(1_010 * MS)), None);
        assert_eq!(av.late, []);
    }

    #[test]
    fn a_report_that_crossed_a_pool_reset_is_ignored() {
        let mut av = AvSync::default();
        av.sent(5, 1_000 * MS, 990 * MS);
        av.sent(1, 1_040 * MS, 1_030 * MS);
        av.reset();
        // The old pool's frame 5 is forgotten.
        assert_eq!(av.fate(5, Some(1_060 * MS)), None);
        assert_eq!(av.late, []);
        // The new pool's frame 1, sent at 2 s.
        av.sent(1, 2_010 * MS, 2_000 * MS);
        // The old pool's frame 1, shown at 1.5 s: before this one left.
        assert_eq!(av.fate(1, Some(1_500 * MS)), None);
        assert_eq!(av.late, []);
        av.sent(2, 2_050 * MS, 2_040 * MS);
        assert_eq!(av.fate(2, Some(2_060 * MS)), None);
        assert_eq!(av.late, [(2_060 * MS, 10 * MS_I)]);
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
    fn the_value_is_in_seconds() {
        assert_eq!(audio_delay_value(25_300_000), "0.0253");
        assert_eq!(audio_delay_value(-100_000_000), "-0.1000");
        assert_eq!(audio_delay_value(0), "0.0000");
    }
}
