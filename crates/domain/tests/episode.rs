// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Episode numbers, ranges, positions and the watched rule.

use std::time::Duration;

use domain::episode::{
    EpisodeNumber, EpisodeRange, MAX_DURATION, MIN_WATCH_DURATION, PlaybackPosition, PositionError,
    Season, Watched, WatchedThreshold,
};
use domain::library::Number;
use domain::time::Timestamp;
use proptest::prelude::*;

fn ep(s: &str) -> EpisodeNumber {
    s.parse().expect("episode")
}

#[test]
fn episode_numbers_are_library_numbers() {
    assert_eq!(ep("12.5").number(), Number::from_thousandths(12_500));
    assert_eq!(
        EpisodeNumber::whole(3).map(EpisodeNumber::number),
        Number::whole(3)
    );
    assert_eq!(EpisodeNumber::whole(u32::MAX), None);
    assert_eq!(
        EpisodeNumber::from(Number::whole(0).unwrap()).to_string(),
        "0"
    );
    assert_eq!(ep("07").to_string(), "7");
    for bad in ["", "x", "1.", "-1", "1.2345", "1e3"] {
        assert!(bad.parse::<EpisodeNumber>().is_err(), "{bad:?}");
    }
    assert!(ep("12") < ep("12.5"));
}

#[test]
fn ranges_are_never_reversed() {
    let r = EpisodeRange::new(ep("1"), ep("12")).expect("in order");
    assert_eq!((r.start(), r.end()), (ep("1"), ep("12")));
    assert!(!r.is_single());
    assert_eq!(r.to_string(), "1-12");
    for (n, inside) in [
        ("0", false),
        ("1", true),
        ("6.5", true),
        ("12", true),
        ("12.001", false),
    ] {
        assert_eq!(r.contains(ep(n)), inside, "{n}");
    }
    assert_eq!(EpisodeRange::new(ep("3"), ep("2")), None);
    let one = EpisodeRange::single(ep("5"));
    assert_eq!(EpisodeRange::new(ep("5"), ep("5")), Some(one));
    assert!(one.is_single());
    assert_eq!(one.to_string(), "5");
}

#[test]
fn seasons_and_watched() {
    assert_eq!(Season::new(0).get(), 0);
    assert_eq!(Season::new(2).to_string(), "2");
    assert!(Season::new(1) < Season::new(2));
    let w = Watched {
        at: Timestamp::from_millis(5),
    };
    assert_eq!(w.at.as_millis(), 5);
}

#[test]
fn thresholds_are_fifty_to_a_hundred_percent() {
    let cases: [(f64, Option<u16>); 12] = [
        (0.85, Some(850)),
        (0.5, Some(500)),
        (1.0, Some(1000)),
        (0.8504, Some(850)),
        // Rounded, not cut: 849.6 is 850 and 999.6 is the end only.
        (0.8496, Some(850)),
        (0.9996, Some(1000)),
        (0.4999, None),
        (1.0001, None),
        (-0.85, None),
        (f64::NAN, None),
        (f64::INFINITY, None),
        (85.0, None),
    ];
    for (fraction, want) in cases {
        assert_eq!(
            WatchedThreshold::new(fraction).map(WatchedThreshold::permille),
            want,
            "{fraction}"
        );
    }
    assert_eq!(WatchedThreshold::from_permille(499), None);
    assert_eq!(WatchedThreshold::from_permille(1001), None);
    assert_eq!(WatchedThreshold::default(), WatchedThreshold::DEFAULT);
    assert!((WatchedThreshold::DEFAULT.get() - 0.85).abs() < 1e-12);
    assert!(WatchedThreshold::MIN < WatchedThreshold::MAX);
}

/// Position and duration in seconds, and the milliseconds kept or the
/// error.
type Case = (f64, f64, Result<(u32, u32), PositionError>);

#[test]
fn positions_from_the_player_are_checked() {
    let cases: [Case; 13] = [
        (90.5, 1440.0, Ok((90_500, 1_440_000))),
        (0.0, 1440.0, Ok((0, 1_440_000))),
        (-0.0, 1440.0, Ok((0, 1_440_000))),
        // Past the end is the end.
        (1441.2, 1440.0, Ok((1_440_000, 1_440_000))),
        (0.0001, 0.0019, Ok((0, 1))),
        (f64::NAN, 1440.0, Err(PositionError::NotFinite)),
        (10.0, f64::NAN, Err(PositionError::NotFinite)),
        (f64::INFINITY, 1440.0, Err(PositionError::NotFinite)),
        (-1.0, 1440.0, Err(PositionError::Negative)),
        (10.0, -1440.0, Err(PositionError::Negative)),
        (10.0, 48.0 * 3600.0 + 0.01, Err(PositionError::TooLong)),
        (1e300, 1440.0, Err(PositionError::TooLong)),
        (0.0, 0.0004, Err(PositionError::NoDuration)),
    ];
    for (position, duration, want) in cases {
        let got = PlaybackPosition::from_secs(position, duration)
            .map(|p| (p.position_millis(), p.duration_millis()));
        assert_eq!(got, want, "{position} of {duration}");
    }
    let max = PlaybackPosition::new(MAX_DURATION, MAX_DURATION).expect("48 h");
    assert_eq!(max.duration(), MAX_DURATION);
    assert_eq!(
        PlaybackPosition::from_millis(1, 172_800_001),
        Err(PositionError::TooLong)
    );
    assert_eq!(
        PlaybackPosition::from_millis(0, 0),
        Err(PositionError::NoDuration)
    );
    let p = PlaybackPosition::from_millis(30_000, 120_000).unwrap();
    assert_eq!(p.position(), Duration::from_secs(30));
    assert_eq!(p.duration(), Duration::from_mins(2));
    assert!((p.fraction() - 0.25).abs() < 1e-12);
    let messages: std::collections::HashSet<_> = [
        PositionError::NotFinite,
        PositionError::Negative,
        PositionError::TooLong,
        PositionError::NoDuration,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(messages.len(), 4);
}

#[test]
fn the_watched_rule() {
    let t = |f| WatchedThreshold::new(f).unwrap();
    let at = |pos_ms, dur_ms| PlaybackPosition::from_millis(pos_ms, dur_ms).unwrap();
    let cases = [
        ("at the threshold", at(85_000, 100_000), t(0.85), true),
        ("one ms short", at(84_999, 100_000), t(0.85), false),
        (
            "half way, lowest threshold",
            at(50_000, 100_000),
            t(0.5),
            true,
        ),
        ("end only, near the end", at(99_999, 100_000), t(1.0), false),
        ("end only, at the end", at(100_000, 100_000), t(1.0), true),
        (
            "exactly the minimum duration",
            at(60_000, 60_000),
            t(0.85),
            true,
        ),
        ("too short to count", at(59_999, 59_999), t(0.5), false),
        (
            "bogus one-second file at its end",
            at(1_000, 1_000),
            t(0.5),
            false,
        ),
        (
            "48 hours, at the threshold",
            at(146_880_000, 172_800_000),
            t(0.85),
            true,
        ),
    ];
    for (name, p, threshold, want) in cases {
        assert_eq!(p.is_watched(threshold), want, "{name}");
    }
    // The end of the file counts at any threshold, but not for a file
    // too short to count.
    assert!(at(1, 1_440_000).at_end().is_watched(WatchedThreshold::MAX));
    assert_eq!(
        at(1, 1_440_000).at_end().position(),
        Duration::from_mins(24)
    );
    assert!(!at(1, 30_000).at_end().is_watched(WatchedThreshold::MIN));
    assert_eq!(MIN_WATCH_DURATION, Duration::from_secs(60));
}

proptest! {
    #[test]
    fn any_floats_are_refused_or_in_range(position in any::<f64>(), duration in any::<f64>()) {
        if let Ok(p) = PlaybackPosition::from_secs(position, duration) {
            prop_assert!(p.duration_millis() > 0);
            prop_assert!(p.duration() <= MAX_DURATION);
            prop_assert!(p.position() <= p.duration());
            let f = p.fraction();
            prop_assert!((0.0..=1.0).contains(&f));
        } else {
            prop_assert!(
                !position.is_finite() || !duration.is_finite()
                    || position < 0.0 || duration < 0.0
                    || position > 172_800.0 || duration > 172_800.0
                    || duration < 0.001
            );
        }
    }

    #[test]
    fn watched_agrees_with_the_fraction(
        position in 0u64..=172_800_000,
        duration in 1u64..=172_800_000,
        permille in 500u16..=1000,
    ) {
        let p = PlaybackPosition::from_millis(position, duration).unwrap();
        let t = WatchedThreshold::from_permille(permille).unwrap();
        let by_fraction = p.fraction() >= t.get() - 1e-9;
        if p.is_watched(t) {
            prop_assert!(p.duration() >= MIN_WATCH_DURATION && by_fraction);
        }
        // Watched is monotonic in the position and in the threshold.
        if p.is_watched(t) {
            prop_assert!(p.at_end().is_watched(t));
            prop_assert!(p.is_watched(WatchedThreshold::MIN));
        }
        if duration >= 60_000 {
            prop_assert!(p.at_end().is_watched(WatchedThreshold::MAX));
        }
    }

    #[test]
    fn numbers_print_and_parse_back(thousandths in any::<u32>()) {
        let n = EpisodeNumber::new(Number::from_thousandths(thousandths));
        prop_assert_eq!(n.to_string().parse::<EpisodeNumber>(), Ok(n));
    }
}
