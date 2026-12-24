// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Client-side rate limiter for one API.
//!
//! Tracker-agnostic. A token bucket refilled at `limit` requests per
//! minute, with a small burst, so requests spread out instead of using the
//! whole minute's budget at once (trackers may also have a burst limiter).
//! The server's own numbers win: the limit follows the last
//! `X-RateLimit-Limit`, an exhausted `X-RateLimit-Remaining` pauses until
//! the window can have refilled, and a 429 blocks every request until its
//! `Retry-After` (or `X-RateLimit-Reset`) has passed.
//!
//! Time is passed in, so the logic is tested without sleeping.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Largest burst allowed even when the bucket is full.
const MAX_BURST: f64 = 3.0;
/// Fallback when a 429 carries no usable header.
const DEFAULT_BACKOFF: Duration = Duration::from_secs(60);
/// The longest wait the server can impose on us (ADR 0006).
pub const MAX_BACKOFF: Duration = Duration::from_secs(3600);

/// A token bucket for one API, fed back by the server's headers.
#[derive(Debug)]
pub struct Limiter {
    per_minute: f64,
    tokens: f64,
    last: Instant,
    blocked_until: Option<Instant>,
}

/// The rate-limit headers of one response, already parsed.
#[derive(Debug, Default, Clone, Copy)]
pub struct Observed {
    /// `X-RateLimit-Limit`: requests per minute.
    pub limit: Option<u32>,
    /// `X-RateLimit-Remaining`.
    pub remaining: Option<u32>,
    /// `Retry-After`, in seconds.
    pub retry_after: Option<u64>,
    /// `X-RateLimit-Reset`, a Unix timestamp.
    pub reset_at: Option<u64>,
    /// The response was HTTP 429.
    pub too_many: bool,
}

impl Limiter {
    /// Starts with the given limit and a full (small) burst.
    #[must_use]
    pub fn new(per_minute: u32, now: Instant) -> Self {
        Self {
            per_minute: f64::from(per_minute.max(1)),
            tokens: MAX_BURST,
            last: now,
            blocked_until: None,
        }
    }

    fn refill(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + dt * self.per_minute / 60.0).min(MAX_BURST);
        self.last = now;
    }

    /// How long to wait before the next request may go out. Call again
    /// after waiting; `Duration::ZERO` means go, and takes one token.
    pub fn wait_time(&mut self, now: Instant) -> Duration {
        if let Some(until) = self.blocked_until {
            if now < until {
                return until - now;
            }
            self.blocked_until = None;
        }
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Duration::ZERO
        } else {
            Duration::from_secs_f64((1.0 - self.tokens) * 60.0 / self.per_minute)
        }
    }

    /// How long the server's last block still lasts, without taking a
    /// token. `None` when nothing blocks.
    #[must_use]
    pub fn blocked_for(&self, now: Instant) -> Option<Duration> {
        self.blocked_until
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    /// Feeds back what the server said.
    pub fn observe(&mut self, o: Observed, now: Instant, wall: SystemTime) {
        if let Some(limit) = o.limit.filter(|l| *l > 0) {
            self.per_minute = f64::from(limit);
        }
        if o.too_many {
            let from_retry = o.retry_after.map(Duration::from_secs);
            let from_reset = o.reset_at.and_then(|ts| {
                let now_unix = wall.duration_since(UNIX_EPOCH).ok()?.as_secs();
                Some(Duration::from_secs(ts.saturating_sub(now_unix)))
            });
            // The server's values are not trusted blindly: an absurd wait
            // would block for years, and an overflow would panic.
            let wait = from_retry
                .or(from_reset)
                .unwrap_or(DEFAULT_BACKOFF)
                .min(MAX_BACKOFF);
            self.blocked_until = Some(now.checked_add(wait).unwrap_or(now + MAX_BACKOFF));
            self.tokens = 0.0;
        } else if o.remaining == Some(0) {
            // Budget spent: nothing until a full window could have passed.
            self.tokens = 0.0;
            self.blocked_until = Some(now + Duration::from_secs(60));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreads_requests_after_the_burst() {
        let t0 = Instant::now();
        let mut l = Limiter::new(30, t0);
        for _ in 0..3 {
            assert_eq!(l.wait_time(t0), Duration::ZERO);
        }
        // 30/min: one token every 2 s.
        let w = l.wait_time(t0);
        assert!((w.as_secs_f64() - 2.0).abs() < 1e-6, "{w:?}");
        assert_eq!(l.wait_time(t0 + Duration::from_secs(2)), Duration::ZERO);
    }

    #[test]
    fn follows_the_server_limit() {
        let t0 = Instant::now();
        let mut l = Limiter::new(30, t0);
        for _ in 0..3 {
            l.wait_time(t0);
        }
        l.observe(
            Observed {
                limit: Some(90),
                ..Observed::default()
            },
            t0,
            SystemTime::now(),
        );
        let w = l.wait_time(t0);
        assert!((w.as_secs_f64() - 60.0 / 90.0).abs() < 1e-6, "{w:?}");
    }

    #[test]
    fn a_429_blocks_for_retry_after() {
        let t0 = Instant::now();
        let mut l = Limiter::new(30, t0);
        l.observe(
            Observed {
                too_many: true,
                retry_after: Some(30),
                ..Observed::default()
            },
            t0,
            SystemTime::now(),
        );
        assert_eq!(l.wait_time(t0), Duration::from_secs(30));
        assert!(l.wait_time(t0 + Duration::from_secs(29)) > Duration::ZERO);
        // After the block, the bucket refills from empty: 30 s gave it 15
        // tokens' worth, capped at the burst.
        assert_eq!(l.wait_time(t0 + Duration::from_secs(30)), Duration::ZERO);
    }

    #[test]
    fn a_429_without_retry_after_uses_reset_then_default() {
        let t0 = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(1_000);
        let mut l = Limiter::new(30, t0);
        l.observe(
            Observed {
                too_many: true,
                reset_at: Some(1_045),
                ..Observed::default()
            },
            t0,
            wall,
        );
        assert_eq!(l.wait_time(t0), Duration::from_secs(45));
        let mut l = Limiter::new(30, t0);
        l.observe(
            Observed {
                too_many: true,
                ..Observed::default()
            },
            t0,
            wall,
        );
        assert_eq!(l.wait_time(t0), DEFAULT_BACKOFF);
    }

    #[test]
    fn blocked_for_reports_without_consuming() {
        let t0 = Instant::now();
        let mut l = Limiter::new(30, t0);
        assert_eq!(l.blocked_for(t0), None);
        l.observe(
            Observed {
                too_many: true,
                retry_after: Some(20),
                ..Observed::default()
            },
            t0,
            SystemTime::now(),
        );
        assert_eq!(l.blocked_for(t0), Some(Duration::from_secs(20)));
        assert_eq!(l.blocked_for(t0), Some(Duration::from_secs(20)));
        assert_eq!(l.blocked_for(t0 + Duration::from_secs(20)), None);
    }

    #[test]
    fn remaining_zero_pauses() {
        let t0 = Instant::now();
        let mut l = Limiter::new(30, t0);
        l.observe(
            Observed {
                remaining: Some(0),
                ..Observed::default()
            },
            t0,
            SystemTime::now(),
        );
        assert_eq!(l.wait_time(t0), Duration::from_secs(60));
    }

    #[test]
    fn absurd_retry_after_is_clamped_not_a_panic() {
        let now = Instant::now();
        let mut l = Limiter::new(30, now);
        l.observe(
            Observed {
                too_many: true,
                retry_after: Some(u64::MAX),
                ..Observed::default()
            },
            now,
            SystemTime::now(),
        );
        assert_eq!(l.blocked_until, Some(now + MAX_BACKOFF));
    }
}
