// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime episodes: their numbers, seasons, playback position and the
//! watched rule.
//!
//! An episode number is a [`Number`] in thousandths, like a chapter
//! number, so an episode file is a chapter row and the progress and sync
//! code work as they are.
//!
//! The watched rule: an episode counts as watched once playback reaches
//! the user's threshold (50–100% of the duration) or the end of the file,
//! and only when the duration is at least [`MIN_WATCH_DURATION`]. That
//! minimum guards against a file with a bogus duration marking an episode
//! watched at once. Positions and durations come from the player, which
//! parses hostile media, so they are range-checked when they are built:
//! no NaN, no negative values and nothing over [`MAX_DURATION`].

use std::error::Error;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::ParseError;
use crate::library::Number;
use crate::time::Timestamp;

/// The shortest duration an episode can be marked watched at.
pub const MIN_WATCH_DURATION: Duration = Duration::from_secs(60);

/// The longest position or duration accepted: 48 hours.
pub const MAX_DURATION: Duration = Duration::from_hours(48);

/// An episode number, such as `3` or `12.5`. Episode 0 exists (prologues).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeNumber(Number);

impl EpisodeNumber {
    /// Wraps a number.
    #[must_use]
    pub const fn new(number: Number) -> Self {
        Self(number)
    }

    /// A whole episode number; `None` past the range of [`Number`].
    #[must_use]
    pub const fn whole(n: u32) -> Option<Self> {
        match Number::whole(n) {
            Some(number) => Some(Self(number)),
            None => None,
        }
    }

    /// The number, as stored in a chapter row.
    #[must_use]
    pub const fn number(self) -> Number {
        self.0
    }
}

impl From<Number> for EpisodeNumber {
    fn from(number: Number) -> Self {
        Self(number)
    }
}

impl fmt::Display for EpisodeNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for EpisodeNumber {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse()
            .map(Self)
            .map_err(|_| ParseError::new("episode", s))
    }
}

/// One episode or a run of them, such as `5` or `1-12`. Never empty and
/// never reversed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EpisodeRange {
    start: EpisodeNumber,
    end: EpisodeNumber,
}

impl EpisodeRange {
    /// The episodes from `start` to `end`, both included; `None` when
    /// `end` comes before `start`.
    #[must_use]
    pub fn new(start: EpisodeNumber, end: EpisodeNumber) -> Option<Self> {
        (start <= end).then_some(Self { start, end })
    }

    /// One episode.
    #[must_use]
    pub const fn single(episode: EpisodeNumber) -> Self {
        Self {
            start: episode,
            end: episode,
        }
    }

    /// The first episode.
    #[must_use]
    pub const fn start(self) -> EpisodeNumber {
        self.start
    }

    /// The last episode; equal to [`Self::start`] for one episode.
    #[must_use]
    pub const fn end(self) -> EpisodeNumber {
        self.end
    }

    /// Whether this is one episode.
    #[must_use]
    pub fn is_single(self) -> bool {
        self.start == self.end
    }

    /// Whether `episode` falls inside the range, ends included.
    #[must_use]
    pub fn contains(self, episode: EpisodeNumber) -> bool {
        self.start <= episode && episode <= self.end
    }
}

impl fmt::Display for EpisodeRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_single() {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end)
        }
    }
}

/// A season number. Season 0 holds the specials, as tracker and library
/// conventions number them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Season(u32);

impl Season {
    /// Wraps a season number.
    #[must_use]
    pub const fn new(n: u32) -> Self {
        Self(n)
    }

    /// The season number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Season {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An episode was watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Watched {
    /// When the watched rule was first met.
    pub at: Timestamp,
}

/// The fraction of an episode's duration that counts as watched: 50% to
/// 100%, kept in thousandths so it compares exactly. 100% means the end
/// of the file only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WatchedThreshold(u16);

impl WatchedThreshold {
    /// The lowest threshold, 50%.
    pub const MIN: Self = Self(500);
    /// The highest threshold, 100%: the end of the file.
    pub const MAX: Self = Self(1000);
    /// The default, 85%: credits and previews usually sit in the last
    /// 10–15%.
    pub const DEFAULT: Self = Self(850);

    /// A threshold from a fraction such as `0.85`, as the settings file
    /// holds it, rounded to thousandths; `None` outside 0.5–1.0 or NaN.
    #[must_use]
    pub fn new(fraction: f64) -> Option<Self> {
        if !(0.5..=1.0).contains(&fraction) {
            return None;
        }
        // In range, so the product is 500.0..=1000.0 and fits.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the range was checked above"
        )]
        let permille = (fraction * 1000.0).round() as u16;
        Self::from_permille(permille)
    }

    /// A threshold in thousandths: `850` is 85%; `None` outside 500–1000.
    #[must_use]
    pub const fn from_permille(permille: u16) -> Option<Self> {
        if permille >= Self::MIN.0 && permille <= Self::MAX.0 {
            Some(Self(permille))
        } else {
            None
        }
    }

    /// The threshold in thousandths.
    #[must_use]
    pub const fn permille(self) -> u16 {
        self.0
    }

    /// The threshold as a fraction, such as `0.85`.
    #[must_use]
    pub fn get(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

impl Default for WatchedThreshold {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A position or duration the player reported that cannot be real.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionError {
    /// NaN or infinite.
    NotFinite,
    /// Below zero.
    Negative,
    /// Over [`MAX_DURATION`].
    TooLong,
    /// A duration of zero: nothing to measure against.
    NoDuration,
}

impl fmt::Display for PositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFinite => "a playback time that is not a number",
            Self::Negative => "a negative playback time",
            Self::TooLong => "a playback time over 48 hours",
            Self::NoDuration => "a duration of zero",
        })
    }
}

impl Error for PositionError {}

/// Where playback is in an episode, and how long the episode is, both in
/// whole milliseconds.
///
/// Built only from checked values: a duration over zero and at most
/// [`MAX_DURATION`], and a position at most the duration. A position past
/// the end, as a player may report at the end of a file, is taken as the
/// end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaybackPosition {
    position_ms: u32,
    duration_ms: u32,
}

impl PlaybackPosition {
    /// A position and a duration.
    ///
    /// # Errors
    ///
    /// [`PositionError::TooLong`] when either is over [`MAX_DURATION`],
    /// [`PositionError::NoDuration`] when the duration is under 1 ms.
    pub fn new(position: Duration, duration: Duration) -> Result<Self, PositionError> {
        let position_ms = millis(position)?;
        let duration_ms = millis(duration)?;
        if duration_ms == 0 {
            return Err(PositionError::NoDuration);
        }
        Ok(Self {
            position_ms: position_ms.min(duration_ms),
            duration_ms,
        })
    }

    /// A position and a duration in seconds, as the player reports them.
    ///
    /// # Errors
    ///
    /// [`PositionError::NotFinite`] for NaN or an infinity,
    /// [`PositionError::Negative`] below zero, and the errors of
    /// [`Self::new`].
    pub fn from_secs(position: f64, duration: f64) -> Result<Self, PositionError> {
        Self::new(secs(position)?, secs(duration)?)
    }

    /// A position and a duration in milliseconds, as storage keeps them.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::new`].
    pub fn from_millis(position: u64, duration: u64) -> Result<Self, PositionError> {
        Self::new(
            Duration::from_millis(position),
            Duration::from_millis(duration),
        )
    }

    /// The same episode at its end, for when the player reports the end of
    /// the file: that counts as watched whatever the threshold, though
    /// still only for a duration of at least [`MIN_WATCH_DURATION`].
    #[must_use]
    pub const fn at_end(self) -> Self {
        Self {
            position_ms: self.duration_ms,
            duration_ms: self.duration_ms,
        }
    }

    /// The position.
    #[must_use]
    pub fn position(self) -> Duration {
        Duration::from_millis(self.position_ms.into())
    }

    /// The duration.
    #[must_use]
    pub fn duration(self) -> Duration {
        Duration::from_millis(self.duration_ms.into())
    }

    /// The position in milliseconds.
    #[must_use]
    pub const fn position_millis(self) -> u32 {
        self.position_ms
    }

    /// The duration in milliseconds, never zero.
    #[must_use]
    pub const fn duration_millis(self) -> u32 {
        self.duration_ms
    }

    /// How far into the episode playback is, from 0.0 to 1.0.
    #[must_use]
    pub fn fraction(self) -> f64 {
        f64::from(self.position_ms) / f64::from(self.duration_ms)
    }

    /// Whether the watched rule holds: a duration of at least
    /// [`MIN_WATCH_DURATION`] and the position at or past `threshold`.
    ///
    /// Whether the position was reached by playback or by a seek the user
    /// made is the caller's to know; this only checks the numbers.
    #[must_use]
    pub fn is_watched(self, threshold: WatchedThreshold) -> bool {
        // Exact in integers: both sides stay under 2^38.
        self.duration() >= MIN_WATCH_DURATION
            && u64::from(self.position_ms) * 1000
                >= u64::from(threshold.permille()) * u64::from(self.duration_ms)
    }
}

/// Whole milliseconds of `d`, rounded down; refused over [`MAX_DURATION`].
fn millis(d: Duration) -> Result<u32, PositionError> {
    if d > MAX_DURATION {
        return Err(PositionError::TooLong);
    }
    // 48 h is 172,800,000 ms, well inside `u32`.
    u32::try_from(d.as_millis()).map_err(|_| PositionError::TooLong)
}

fn secs(s: f64) -> Result<Duration, PositionError> {
    if !s.is_finite() {
        return Err(PositionError::NotFinite);
    }
    if s < 0.0 {
        return Err(PositionError::Negative);
    }
    // `-0.0` passes the check above and is zero.
    Duration::try_from_secs_f64(s.abs()).map_err(|_| PositionError::TooLong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millisecond_conversion_rounds_down_and_caps() {
        assert_eq!(millis(Duration::from_micros(1_999)), Ok(1));
        assert_eq!(millis(MAX_DURATION), Ok(172_800_000));
        assert_eq!(
            millis(MAX_DURATION + Duration::from_nanos(1)),
            Err(PositionError::TooLong)
        );
        assert_eq!(secs(-0.0), Ok(Duration::ZERO));
        assert_eq!(secs(f64::MAX), Err(PositionError::TooLong));
    }
}
