// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A seek on its way: where the seek bar's thumb stays until mpv gets
//! there.
//!
//! The bar draws the position mpv last reported, which lags a seek by a
//! report or more (the player publishes every 250 ms). Without this, a
//! release on a new point drew the thumb back at the old position for a
//! moment, then at the new one. So the thumb shows the target while a
//! seek is pending, and the pending seek ends at the first of:
//!
//! - a report near the target, not seeking;
//! - the end of a seek mpv reported (`seeking` on, then off), wherever
//!   it landed: a keyframe seek may land seconds away;
//! - [`SETTLE`] without a report of a seek under way, or [`GIVE_UP`] in
//!   any case, so a seek mpv dropped never holds the thumb.

use std::time::{Duration, Instant};

/// How close a report must be to the target to count as there, seconds.
pub const NEAR: f64 = 1.5;
/// How long a seek mpv never reported may hold the thumb.
pub const SETTLE: Duration = Duration::from_secs(1);
/// How long any seek may hold the thumb.
pub const GIVE_UP: Duration = Duration::from_secs(5);

/// A seek sent and not yet seen through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingSeek {
    /// Where to, seconds.
    target: f64,
    since: Instant,
    /// mpv reported the seek under way.
    seen_seeking: bool,
}

impl PendingSeek {
    /// A seek to `target` seconds, sent at `now`.
    #[must_use]
    pub fn new(target: f64, now: Instant) -> Self {
        Self {
            target,
            since: now,
            seen_seeking: false,
        }
    }

    /// Where to, seconds.
    #[must_use]
    pub fn target(&self) -> f64 {
        self.target
    }

    /// A report at `now` of `position` and whether mpv is `seeking`:
    /// whether the seek is still pending.
    pub fn report(&mut self, position: Option<f64>, seeking: bool, now: Instant) -> bool {
        if seeking {
            self.seen_seeking = true;
        }
        let age = now.saturating_duration_since(self.since);
        if age >= GIVE_UP {
            return false;
        }
        if seeking {
            return true;
        }
        let near = position.is_some_and(|p| (p - self.target).abs() <= NEAR);
        !(near || self.seen_seeking || age >= SETTLE)
    }

    /// When it ends if no report comes: what the bar's timer waits for.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.since + if self.seen_seeking { GIVE_UP } else { SETTLE }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{GIVE_UP, PendingSeek, SETTLE};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_seek_holds_until_a_report_near_its_target() {
        let t0 = Instant::now();
        let mut s = PendingSeek::new(600.0, t0);
        // The reports from before the seek still say 120 s.
        assert!(s.report(Some(120.0), false, t0 + ms(100)));
        assert!(s.report(Some(120.5), false, t0 + ms(350)));
        // There.
        assert!(!s.report(Some(600.4), false, t0 + ms(600)));
    }

    #[test]
    fn a_seek_mpv_reported_ends_with_it_wherever_it_landed() {
        let t0 = Instant::now();
        let mut s = PendingSeek::new(600.0, t0);
        assert!(s.report(Some(120.0), true, t0 + ms(200)));
        assert_eq!(s.deadline(), t0 + GIVE_UP, "a seek under way may take long");
        assert!(s.report(Some(120.0), true, t0 + ms(1500)), "still seeking");
        // A keyframe 4 s before the target.
        assert!(!s.report(Some(596.0), false, t0 + ms(1700)));
    }

    #[test]
    fn a_seek_never_reported_lets_go() {
        let t0 = Instant::now();
        let mut s = PendingSeek::new(600.0, t0);
        assert_eq!(s.deadline(), t0 + SETTLE);
        assert!(s.report(Some(120.0), false, t0 + ms(999)));
        assert!(!s.report(Some(120.0), false, t0 + SETTLE));
        // Nor does a seek that never ends hold for ever.
        let mut stuck = PendingSeek::new(600.0, t0);
        assert!(stuck.report(None, true, t0 + ms(10)));
        assert!(!stuck.report(None, true, t0 + GIVE_UP));
    }
}
