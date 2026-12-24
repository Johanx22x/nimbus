// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The easing model behind smooth wheel scrolling, free of GPUI so it can
//! be tested with a synthetic clock.
//!
//! Each wheel notch moves the *target*. The shown position then travels
//! from where it is now to the new target along an ease-out cubic curve
//! that lasts a fixed time. A burst of notches therefore reads as one
//! motion: the target accumulates and the motion never jumps back, and it
//! always settles exactly on the target one settle time after the last
//! notch (docs/spikes/s1.md, "Wheel scrolling").

use std::time::{Duration, Instant};

/// How long one motion lasts after the last notch. Issue #3 asks for
/// 120–200 ms, tuned by hand at the M1 design review.
pub const DEFAULT_SETTLE: Duration = Duration::from_millis(150);

/// One axis of an eased scroll position.
#[derive(Clone, Debug)]
pub struct AxisEase {
    from: f32,
    target: f32,
    start: Option<Instant>,
    settle: Duration,
}

impl AxisEase {
    /// A position at rest at `value`.
    #[must_use]
    pub fn at(value: f32, settle: Duration) -> Self {
        Self {
            from: value,
            target: value,
            start: None,
            settle,
        }
    }

    /// The position the motion ends on.
    #[must_use]
    pub fn target(&self) -> f32 {
        self.target
    }

    /// The position to show at `now`.
    #[must_use]
    pub fn sample(&self, now: Instant) -> f32 {
        let Some(start) = self.start else {
            return self.target;
        };
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= self.settle || self.settle.is_zero() {
            return self.target;
        }
        let s = elapsed.as_secs_f32() / self.settle.as_secs_f32();
        self.from + (self.target - self.from) * ease_out_cubic(s)
    }

    /// Whether the motion has ended at `now`.
    #[must_use]
    pub fn is_settled(&self, now: Instant) -> bool {
        self.start
            .is_none_or(|start| now.saturating_duration_since(start) >= self.settle)
    }

    /// Adds `delta` to the target, clamped to `min..=max`, and continues the
    /// motion from the position shown at `now`. Returns whether the target
    /// moved, so a caller at a bound can let the event go to an outer view.
    pub fn push(&mut self, delta: f32, now: Instant, min: f32, max: f32) -> bool {
        let target = (self.target + delta).clamp(min, max);
        // Exact on purpose: a clamped target is bit-identical at the bound.
        #[allow(clippy::float_cmp)]
        if target == self.target {
            return false;
        }
        self.from = self.sample(now);
        self.target = target;
        self.start = Some(now);
        true
    }

    /// Stops any motion and rests at `value`. Used when something else moved
    /// the view, such as a touchpad, a scrollbar or `scroll_to_item`.
    pub fn jump_to(&mut self, value: f32) {
        self.from = value;
        self.target = value;
        self.start = None;
    }
}

/// `1 - (1 - s)³`: starts at full speed, so a notch responds at once, and
/// slows to a stop. Monotonic on `0..=1`, so the motion never overshoots.
fn ease_out_cubic(s: f32) -> f32 {
    let inv = 1.0 - s.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[cfg(test)]
// "Ends exactly on the target" is the requirement, so compare exactly.
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    const NOTCH: f32 = -40.0;
    const FRAME: Duration = Duration::from_millis(4);

    /// Notches at the given times, sampled every frame until the motion ends.
    fn run(notch_times_ms: &[u64]) -> (Vec<(Duration, f32)>, f32) {
        let t0 = Instant::now();
        let mut ease = AxisEase::at(0.0, DEFAULT_SETTLE);
        let mut samples = Vec::new();
        let mut notches = notch_times_ms.iter().peekable();
        let end = notch_times_ms.last().copied().unwrap_or(0) + 400;
        let mut t = 0;
        while t <= end {
            while notches.next_if(|&&n| n <= t).is_some() {
                ease.push(NOTCH, t0 + Duration::from_millis(t), -10_000.0, 0.0);
            }
            let now = t0 + Duration::from_millis(t);
            samples.push((now - t0, ease.sample(now)));
            t += u64::try_from(FRAME.as_millis()).unwrap();
        }
        (samples, ease.target())
    }

    #[test]
    fn a_burst_of_notches_is_monotonic_and_settles_exactly_on_time() {
        let times = [0, 32, 64, 96];
        let (samples, target) = run(&times);
        assert_eq!(target, NOTCH * 4.0);

        for pair in samples.windows(2) {
            assert!(
                pair[1].1 <= pair[0].1,
                "moved backwards between {:?} and {:?}",
                pair[0],
                pair[1]
            );
        }

        let last_notch = Duration::from_millis(96);
        let settled_at = samples
            .iter()
            .find(|(_, value)| *value == target)
            .map(|(t, _)| *t)
            .expect("the motion never reached the target");
        // Sampled every frame, so it shows on the first frame at or after
        // the settle time.
        assert!(
            settled_at <= last_notch + DEFAULT_SETTLE + FRAME,
            "settled at {settled_at:?}"
        );
        // Still moving shortly before the budget ends: it is an animation,
        // not a jump.
        assert!(settled_at + FRAME * 3 > last_notch + DEFAULT_SETTLE);
        assert!(samples.iter().all(|(t, v)| *t < settled_at || *v == target));
    }

    #[test]
    fn the_first_notch_responds_on_the_next_frame() {
        let (samples, _) = run(&[0]);
        let first_frame = samples[1].1;
        // Ease-out: about 8 % of the way after one 4 ms frame, not a slow start.
        assert!(first_frame < NOTCH * 0.05, "{first_frame}");
        assert!(first_frame > NOTCH, "jumped straight to the target");
    }

    #[test]
    fn a_new_notch_continues_from_the_shown_position() {
        let t0 = Instant::now();
        let mut ease = AxisEase::at(0.0, DEFAULT_SETTLE);
        ease.push(NOTCH, t0, -1000.0, 0.0);
        let mid = t0 + Duration::from_millis(50);
        let shown = ease.sample(mid);
        ease.push(NOTCH, mid, -1000.0, 0.0);
        assert_eq!(ease.sample(mid), shown, "the motion jumped on retarget");
        assert_eq!(ease.target(), NOTCH * 2.0);
    }

    #[test]
    fn the_target_is_clamped_and_a_push_at_the_bound_reports_no_move() {
        let t0 = Instant::now();
        let mut ease = AxisEase::at(0.0, DEFAULT_SETTLE);
        assert!(!ease.push(40.0, t0, -100.0, 0.0), "moved past the top");
        assert!(ease.push(-150.0, t0, -100.0, 0.0));
        assert_eq!(ease.target(), -100.0);
        assert_eq!(ease.sample(t0 + DEFAULT_SETTLE), -100.0);
    }

    #[test]
    fn jump_to_stops_the_motion() {
        let t0 = Instant::now();
        let mut ease = AxisEase::at(0.0, DEFAULT_SETTLE);
        ease.push(NOTCH, t0, -1000.0, 0.0);
        ease.jump_to(-300.0);
        assert!(ease.is_settled(t0));
        assert_eq!(ease.sample(t0), -300.0);
    }
}
