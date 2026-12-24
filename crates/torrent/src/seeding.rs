// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! When a finished download stops seeding (ADR 0019).
//!
//! A torrent seeds once every selected file is in, until its upload
//! ratio or its seeding time reaches a limit, whichever comes first, or
//! the user stops it. The limits are the engine-wide default in
//! [`crate::NetworkSettings::seeding`], or a torrent's own
//! ([`crate::AddRequest::seeding`], [`crate::Engine::set_seeding`]).
//! [`seeding_done`] is the rule itself, with no state; both engines run
//! it on every stats tick and move a torrent that is done to
//! [`crate::TorrentState::Finished`], which is final: the engine no
//! longer uploads it, keeps its files where they are, and never seeds it
//! again, after a restart included. The download service places the
//! files, then removes the engine copy ([`crate::Engine::remove`]).
//!
//! The ratio is the bytes uploaded over every run, divided by the size
//! of the selected files: a download resumed from disk counts its size,
//! not what it fetched this time. The seeding time counts only while the
//! torrent is seeding, not while paused or while the app is closed. Both
//! are saved with the torrent's state, so they carry over a restart; the
//! seeding time is saved at least every [`SAVE_EVERY`] while seeding, and
//! whenever the torrent stops, so a crash loses at most that much.

use std::fmt;
#[cfg(any(test, feature = "test-support"))]
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// An upload ratio, in hundredths: `Ratio::from_hundredths(150)` is 1.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ratio(u32);

impl Ratio {
    /// A ratio of `hundredths / 100`.
    #[must_use]
    pub const fn from_hundredths(hundredths: u32) -> Self {
        Self(hundredths)
    }

    /// The ratio in hundredths.
    #[must_use]
    pub const fn hundredths(self) -> u32 {
        self.0
    }

    /// The ratio as a number, for display.
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 100.0
    }

    /// Whether `uploaded` bytes over `size` bytes reach this ratio.
    #[must_use]
    pub fn reached(self, uploaded: u64, size: u64) -> bool {
        u128::from(uploaded) * 100 >= u128::from(self.0) * u128::from(size)
    }
}

impl fmt::Display for Ratio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:02}", self.0 / 100, self.0 % 100)
    }
}

/// When seeding stops: at the first limit reached. `None` is no limit of
/// that kind; with both `None`, a torrent seeds until the user stops it.
/// A limit of zero means no seeding at all: the torrent finishes as soon
/// as its files are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SeedLimits {
    /// Stop once the upload ratio reaches this.
    pub ratio: Option<Ratio>,
    /// Stop once the torrent has seeded this long.
    pub time: Option<Duration>,
}

impl SeedLimits {
    /// The default (ADR 0019, proposed): a ratio of 1.0 or 72 hours of
    /// seeding, whichever comes first.
    pub const DEFAULT: Self = Self {
        ratio: Some(Ratio::from_hundredths(100)),
        time: Some(Duration::from_hours(72)),
    };

    /// Seed until the user stops it.
    pub const UNLIMITED: Self = Self {
        ratio: None,
        time: None,
    };

    /// Do not seed: finish as soon as the files are in.
    pub const NONE: Self = Self {
        ratio: Some(Ratio::from_hundredths(0)),
        time: None,
    };
}

impl SeedLimits {
    /// The limits a torrent with no limits of its own follows, when the
    /// engine's default is `self`. A private torrent (BEP 27) keeps the
    /// time limit but has no ratio limit: the trackers that mark
    /// torrents private usually count the ratio, and stopping at one
    /// would hurt the user's standing there. Unless the default is no
    /// seeding at all, which stays, or has no time limit, which keeps
    /// the ratio so the torrent still stops by itself (ADR 0019).
    #[must_use]
    pub const fn default_for(self, private: bool) -> Self {
        match (private, self.ratio, self.time) {
            (false, ..) | (_, _, None) => self,
            (true, Some(r), _) if r.hundredths() == 0 => self,
            (true, _, Some(time)) => Self {
                ratio: None,
                time: Some(time),
            },
        }
    }

    /// Whether a torrent following this default has no ratio limit only
    /// because it is `private`: the default has one, and
    /// [`SeedLimits::default_for`] took it away.
    #[must_use]
    pub const fn waives_ratio(self, private: bool) -> bool {
        self.ratio.is_some() && self.default_for(private).ratio.is_none()
    }
}

impl Default for SeedLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Why a torrent stopped seeding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeedEnd {
    /// Its ratio reached the limit.
    Ratio,
    /// It seeded as long as the limit.
    Time,
    /// The user stopped it ([`crate::Engine::stop_seeding`]).
    Stopped,
}

impl fmt::Display for SeedEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ratio => "ratio reached",
            Self::Time => "seeding time reached",
            Self::Stopped => "stopped by the user",
        })
    }
}

/// The policy: whether a torrent whose selected files (`size` bytes) are
/// all in, which has uploaded `uploaded` bytes and seeded for `seeding`,
/// is done seeding under `limits`, and why. The ratio is checked first.
/// A torrent with nothing selected (`size` 0) never counts as done by
/// ratio unless the ratio limit is zero.
#[must_use]
pub fn seeding_done(
    limits: &SeedLimits,
    uploaded: u64,
    size: u64,
    seeding: Duration,
) -> Option<SeedEnd> {
    if limits.ratio.is_some_and(|r| r.reached(uploaded, size)) {
        return Some(SeedEnd::Ratio);
    }
    if limits.time.is_some_and(|t| seeding >= t) {
        return Some(SeedEnd::Time);
    }
    None
}

/// How often the seeding time and upload count of a seeding torrent are
/// saved, at least.
pub const SAVE_EVERY: Duration = Duration::from_mins(1);

/// A monotonic time source for the seeding time. The engines take one so
/// tests can move time on by hand.
pub trait Clock: Send + Sync + fmt::Debug {
    /// Time since some fixed point; never goes back.
    fn now(&self) -> Duration;
}

/// The system's monotonic clock.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// A clock starting now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
}

/// A clock that moves only when told, for tests (feature
/// `test-support`).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub struct ManualClock(Mutex<Duration>);

#[cfg(any(test, feature = "test-support"))]
impl ManualClock {
    /// A clock at zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves the clock on by `by`.
    pub fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *now = now.saturating_add(by);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Clock for ManualClock {
    fn now(&self) -> Duration {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The running counts behind a torrent's ratio and seeding time, between
/// two looks at it.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    /// When the torrent was last seen seeding, by the engine's clock.
    seen_at: Option<Duration>,
    /// The engine's own upload counter at the last look.
    last_raw: u64,
    /// When the counts were last saved.
    saved_at: Option<Duration>,
    /// Whether the counts changed since then.
    dirty: bool,
}

impl Meter {
    /// The bytes uploaded since the last look, given the engine's counter
    /// now. librqbit restarts its counter from zero each time a torrent
    /// starts again, so the counter of a new run (`new_run`), or one lower
    /// than last time, counts whole: a torrent paused and started again
    /// between two looks may have counted past the old run already.
    pub fn uploaded(&mut self, raw: u64, new_run: bool) -> u64 {
        let added = if !new_run && raw >= self.last_raw {
            raw - self.last_raw
        } else {
            raw
        };
        self.last_raw = raw;
        self.dirty |= added > 0;
        added
    }

    /// The seeding time since the last look: the time since then when the
    /// torrent was seeding then and now, nothing otherwise.
    pub fn seeded(&mut self, seeding: bool, now: Duration) -> Duration {
        let added = match (seeding, self.seen_at) {
            (true, Some(then)) => now.saturating_sub(then),
            _ => Duration::ZERO,
        };
        self.seen_at = seeding.then_some(now);
        self.dirty |= !added.is_zero();
        added
    }

    /// Whether the counts are due to be saved: they changed, and the last
    /// save is [`SAVE_EVERY`] old. Marks them saved when they are.
    pub fn save_due(&mut self, now: Duration) -> bool {
        let saved_at = *self.saved_at.get_or_insert(now);
        if self.dirty && now.saturating_sub(saved_at) >= SAVE_EVERY {
            self.saved(now);
            true
        } else {
            false
        }
    }

    /// Marks the counts saved.
    pub fn saved(&mut self, now: Duration) {
        self.saved_at = Some(now);
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HOUR: Duration = Duration::from_hours(1);

    #[test]
    fn whichever_limit_comes_first() {
        let limits = SeedLimits {
            ratio: Some(Ratio::from_hundredths(150)),
            time: Some(HOUR),
        };
        assert_eq!(seeding_done(&limits, 149, 100, HOUR / 2), None);
        assert_eq!(
            seeding_done(&limits, 150, 100, HOUR / 2),
            Some(SeedEnd::Ratio)
        );
        assert_eq!(seeding_done(&limits, 10, 100, HOUR), Some(SeedEnd::Time));
        // Both at once: the ratio is named.
        assert_eq!(seeding_done(&limits, 200, 100, HOUR), Some(SeedEnd::Ratio));
    }

    #[test]
    fn a_private_torrent_has_no_ratio_limit_by_default() {
        let private = SeedLimits::DEFAULT.default_for(true);
        assert_eq!(private.ratio, None);
        assert_eq!(private.time, SeedLimits::DEFAULT.time);
        assert_eq!(SeedLimits::DEFAULT.default_for(false), SeedLimits::DEFAULT);
        // No seeding stays no seeding, with or without a time limit.
        assert_eq!(SeedLimits::NONE.default_for(true), SeedLimits::NONE);
        let none_with_time = SeedLimits {
            time: Some(HOUR),
            ..SeedLimits::NONE
        };
        assert_eq!(none_with_time.default_for(true), none_with_time);
        // Without a time limit the ratio stays, so it still stops.
        let ratio_only = SeedLimits {
            ratio: Some(Ratio::from_hundredths(100)),
            time: None,
        };
        assert_eq!(ratio_only.default_for(true), ratio_only);
        assert_eq!(
            SeedLimits::UNLIMITED.default_for(true),
            SeedLimits::UNLIMITED
        );
        // Only the first takes a ratio away.
        assert!(SeedLimits::DEFAULT.waives_ratio(true));
        assert!(!SeedLimits::DEFAULT.waives_ratio(false));
        assert!(!SeedLimits::NONE.waives_ratio(true));
        assert!(!ratio_only.waives_ratio(true));
        assert!(!SeedLimits::UNLIMITED.waives_ratio(true));
    }

    #[test]
    fn no_limits_seed_forever_and_zero_does_not_seed() {
        let big = Duration::from_hours(24 * 365 * 100);
        assert_eq!(seeding_done(&SeedLimits::UNLIMITED, u64::MAX, 1, big), None);
        assert_eq!(
            seeding_done(&SeedLimits::NONE, 0, 100, Duration::ZERO),
            Some(SeedEnd::Ratio)
        );
        let no_time = SeedLimits {
            ratio: None,
            time: Some(Duration::ZERO),
        };
        assert_eq!(
            seeding_done(&no_time, 0, 100, Duration::ZERO),
            Some(SeedEnd::Time)
        );
    }

    #[test]
    fn the_default_is_one_to_one_or_three_days() {
        let d = SeedLimits::default();
        assert_eq!(d, SeedLimits::DEFAULT);
        assert_eq!(seeding_done(&d, 99, 100, 71 * HOUR), None);
        assert_eq!(seeding_done(&d, 100, 100, HOUR), Some(SeedEnd::Ratio));
        assert_eq!(seeding_done(&d, 0, 100, 72 * HOUR), Some(SeedEnd::Time));
    }

    #[test]
    fn ratios_print_with_two_decimals() {
        assert_eq!(Ratio::from_hundredths(105).to_string(), "1.05");
        assert_eq!(Ratio::from_hundredths(7).to_string(), "0.07");
        assert!((Ratio::from_hundredths(250).as_f64() - 2.5).abs() < f64::EPSILON);
    }

    #[test]
    fn the_meter_survives_counter_restarts() {
        let mut m = Meter::default();
        assert_eq!(m.uploaded(100, false), 100);
        assert_eq!(m.uploaded(150, false), 50);
        // The engine started the torrent again: its counter is back at 0.
        assert_eq!(m.uploaded(30, false), 30);
        assert_eq!(m.uploaded(30, false), 0);
        // Started again between two looks, and past the old counter.
        assert_eq!(m.uploaded(80, true), 80);
        assert_eq!(m.uploaded(90, false), 10);
    }

    #[test]
    fn the_meter_counts_only_time_seen_seeding() {
        let mut m = Meter::default();
        let t = |s| Duration::from_secs(s);
        assert_eq!(m.seeded(true, t(10)), Duration::ZERO, "first look");
        assert_eq!(m.seeded(true, t(15)), t(5));
        assert_eq!(m.seeded(false, t(100)), Duration::ZERO, "paused");
        assert_eq!(
            m.seeded(true, t(200)),
            Duration::ZERO,
            "the pause is not counted"
        );
        assert_eq!(m.seeded(true, t(201)), t(1));
    }

    #[test]
    fn saves_are_spaced_and_only_when_something_changed() {
        let mut m = Meter::default();
        let t = |s| Duration::from_secs(s);
        assert!(!m.save_due(t(0)));
        m.seeded(true, t(0));
        m.seeded(true, t(30));
        assert!(!m.save_due(t(30)), "too soon");
        m.seeded(true, t(60));
        assert!(m.save_due(t(60)));
        assert!(!m.save_due(t(200)), "nothing new");
        m.uploaded(1, false);
        assert!(m.save_due(t(200)));
    }

    proptest! {
        #[test]
        fn ratio_matches_exact_arithmetic(
            hundredths in 0u32..100_000,
            uploaded in any::<u64>(),
            size in 0u64..(1 << 40),
        ) {
            let r = Ratio::from_hundredths(hundredths);
            let exact = u128::from(uploaded) * 100 >= u128::from(hundredths) * u128::from(size);
            prop_assert_eq!(r.reached(uploaded, size), exact);
        }

        #[test]
        fn more_upload_or_time_never_undoes_done(
            ratio in proptest::option::of(0u32..1000),
            time in proptest::option::of(0u64..1_000_000),
            uploaded in 0u64..(1 << 40),
            size in 1u64..(1 << 40),
            secs in 0u64..2_000_000,
            more_up in 0u64..(1 << 40),
            more_secs in 0u64..1_000_000,
        ) {
            let limits = SeedLimits {
                ratio: ratio.map(Ratio::from_hundredths),
                time: time.map(Duration::from_secs),
            };
            let before = seeding_done(&limits, uploaded, size, Duration::from_secs(secs));
            let after = seeding_done(
                &limits,
                uploaded + more_up,
                size,
                Duration::from_secs(secs + more_secs),
            );
            prop_assert!(before.is_none() || after.is_some());
        }
    }
}
