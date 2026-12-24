// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Real played time, and when an episode counts as watched (ADR 0024).
//!
//! mpv reports position and duration for media that may be hostile: a
//! file can claim any duration and jump its timestamps anywhere. So the
//! position alone never marks an episode watched. [`WatchClock`] counts
//! what the viewer really covered:
//!
//! - **played time**: position advanced while playing (unpaused, not
//!   seeking, not waiting for data), bounded by the wall clock. Each step
//!   credits at most twice the wall time it took (times the speed), and
//!   the total never exceeds the playing wall time times the speed plus
//!   5%. A timestamp jump, or a position mpv reports on its own, adds at
//!   most what that bound allows;
//! - **sought time**: the forward distance of seeks the user asked for
//!   through Nimbus ([`WatchClock::user_seek`]). Seeks made in mpv's own
//!   window are not known to be the user's and add nothing.
//!
//! An episode is watched when its duration is at least
//! [`MIN_WATCH_DURATION`], the position is at or past the threshold (or
//! the end of the file was reached), and played plus sought time cover
//! the threshold's share of the duration, less [`COVER_SLACK`]. Once
//! watched it stays watched. A sample whose position is more than
//! [`OVERRUN_SECS`] past its duration is refused.

use std::time::{Duration, Instant};

use domain::episode::{MIN_WATCH_DURATION, WatchedThreshold};

use crate::ipc::MediaTime;

/// How much played plus sought time may fall short of the threshold:
/// the first frames after a load, a pause or a seek are not timed.
pub const COVER_SLACK: Duration = Duration::from_secs(3);

/// How far past its duration a position may be before the sample is
/// refused, in seconds.
pub const OVERRUN_SECS: f64 = 5.0;

/// The playing wall time, times the speed, is allowed this much more
/// media time in total: samples arrive with some jitter.
const RATE_TOLERANCE: f64 = 1.05;

/// One step may credit up to this many times its wall time (times the
/// speed), plus [`STEP_SLACK_SECS`]: a late sample followed by an early
/// one is jitter, not a jump.
const STEP_FACTOR: f64 = 2.0;

/// See [`STEP_FACTOR`], in seconds.
const STEP_SLACK_SECS: f64 = 0.5;

/// The speeds a step is timed with; others are clamped into it.
const SPEED: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// What the player reported at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// The position, if known.
    pub position: Option<MediaTime>,
    /// The duration, if known.
    pub duration: Option<MediaTime>,
    /// Playing: a file loaded, unpaused, not seeking, not waiting for
    /// data.
    pub playing: bool,
    /// The playback speed.
    pub speed: f64,
}

/// What a [`WatchClock`] has counted so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchProgress {
    /// Played time, with the credit carried over from earlier sessions.
    pub played: Duration,
    /// The forward distance of the user's own seeks.
    pub sought: Duration,
    /// The watched rule has held.
    pub watched: bool,
}

/// Counts real played time and the user's seeks for one load of one
/// file, and decides whether it counts as watched. Times are passed in,
/// so the clock is deterministic.
#[derive(Clone, Debug)]
pub struct WatchClock {
    threshold: WatchedThreshold,
    /// Played time from earlier sessions, in seconds.
    credit: f64,
    /// The sum of each step's credit.
    advanced: f64,
    /// The playing wall time times the speed, with the tolerance.
    budget: f64,
    sought: f64,
    /// The last playing sample: when, and where.
    last: Option<(Instant, f64)>,
    position: Option<f64>,
    duration: Option<f64>,
    eof: bool,
    watched: bool,
}

impl WatchClock {
    /// A clock for a new load.
    #[must_use]
    pub fn new(threshold: WatchedThreshold) -> Self {
        Self {
            threshold,
            credit: 0.0,
            advanced: 0.0,
            budget: 0.0,
            sought: 0.0,
            last: None,
            position: None,
            duration: None,
            eof: false,
            watched: false,
        }
    }

    /// Played time this file already had in earlier sessions, as
    /// [`WatchProgress::played`] reported then: a resumed episode does
    /// not start over. Only Nimbus's own earlier count belongs here, never
    /// a saved position.
    #[must_use]
    pub fn with_credit(mut self, played: Duration) -> Self {
        self.credit = played.min(domain::episode::MAX_DURATION).as_secs_f64();
        self
    }

    /// Takes a sample taken at `at`. Returns `false` when it is refused:
    /// its position is more than [`OVERRUN_SECS`] past its duration.
    pub fn sample(&mut self, at: Instant, sample: &Sample) -> bool {
        let position = sample.position.map(MediaTime::as_secs);
        let duration = sample.duration.map(MediaTime::as_secs).or(self.duration);
        if let (Some(p), Some(d)) = (position, duration)
            && p > d + OVERRUN_SECS
        {
            self.last = None;
            return false;
        }
        self.duration = duration;
        if position.is_some() {
            self.position = position;
        }
        match (sample.playing, position) {
            (true, Some(p)) => {
                if let Some((then, before)) = self.last {
                    let wall = at.saturating_duration_since(then).as_secs_f64();
                    let speed = if sample.speed.is_finite() {
                        sample.speed.clamp(*SPEED.start(), *SPEED.end())
                    } else {
                        1.0
                    };
                    let rate = wall * speed;
                    let moved = p - before;
                    if moved > 0.0 {
                        self.advanced += moved.min(rate * STEP_FACTOR + STEP_SLACK_SECS);
                    }
                    self.budget += rate * RATE_TOLERANCE;
                }
                self.last = Some((at, p));
            }
            _ => self.last = None,
        }
        self.check();
        true
    }

    /// The user asked for a seek to `to` (through Nimbus's controls). The
    /// forward distance from the current position counts as sought; a
    /// seek back counts nothing. The jump itself is never played time.
    pub fn user_seek(&mut self, to: MediaTime) {
        let mut to = to.as_secs();
        if let Some(d) = self.duration {
            to = to.min(d);
        }
        let from = self.position.unwrap_or(0.0);
        if to > from {
            self.sought += to - from;
        }
        self.position = Some(to);
        self.last = None;
        self.check();
    }

    /// Playback stopped being continuous (a seek mpv made on its own, a
    /// reload): the next sample starts a new step.
    pub fn interrupt(&mut self) {
        self.last = None;
    }

    /// The end of the file was reached. It counts as the threshold's
    /// position, never as played time.
    pub fn end_of_file(&mut self) {
        self.eof = true;
        self.last = None;
        if let Some(d) = self.duration {
            self.position = Some(d);
        }
        self.check();
    }

    /// Played time: the carried-over credit and this session's steps,
    /// bounded by the playing wall time.
    #[must_use]
    pub fn played(&self) -> Duration {
        secs(self.credit + self.advanced.min(self.budget))
    }

    /// The forward distance of the user's own seeks.
    #[must_use]
    pub fn sought(&self) -> Duration {
        secs(self.sought)
    }

    /// Whether the watched rule has held. It stays true.
    #[must_use]
    pub fn is_watched(&self) -> bool {
        self.watched
    }

    /// Played, sought and watched together.
    #[must_use]
    pub fn progress(&self) -> WatchProgress {
        WatchProgress {
            played: self.played(),
            sought: self.sought(),
            watched: self.watched,
        }
    }

    fn check(&mut self) {
        if self.watched {
            return;
        }
        let Some(duration) = self.duration else {
            return;
        };
        if duration < MIN_WATCH_DURATION.as_secs_f64() {
            return;
        }
        let need = duration * self.threshold.get();
        let reached = self.eof || self.position.is_some_and(|p| p >= need);
        let covered = self.played().as_secs_f64() + self.sought;
        self.watched = reached && covered + COVER_SLACK.as_secs_f64() >= need;
    }
}

/// `s` seconds as a duration, capped at 48 hours; zero for anything not
/// a positive number.
fn secs(s: f64) -> Duration {
    Duration::try_from_secs_f64(s.clamp(0.0, domain::episode::MAX_DURATION.as_secs_f64()))
        .unwrap_or(Duration::ZERO)
}

#[cfg(test)]
mod tests;
