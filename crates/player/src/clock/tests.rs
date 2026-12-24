// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, Instant};

use domain::episode::WatchedThreshold;
use proptest::prelude::*;

use super::{COVER_SLACK, Sample, WatchClock};
use crate::ipc::MediaTime;

const EPISODE: f64 = 24.0 * 60.0;

fn t(secs: f64) -> MediaTime {
    MediaTime::from_secs(secs).unwrap()
}

fn sample(position: f64, duration: f64, playing: bool) -> Sample {
    Sample {
        position: Some(t(position)),
        duration: Some(t(duration)),
        playing,
        speed: 1.0,
    }
}

/// Plays from `from` to `to` at speed 1, one sample every 250 ms, with
/// the wall clock in step. Returns the wall time at the end.
fn play(clock: &mut WatchClock, start: Instant, wall: f64, from: f64, to: f64) -> f64 {
    let mut wall = wall;
    let mut pos = from;
    while pos < to {
        clock.sample(at(start, wall), &sample(pos, EPISODE, true));
        pos += 0.25;
        wall += 0.25;
    }
    clock.sample(at(start, wall), &sample(to, EPISODE, true));
    wall
}

fn at(start: Instant, secs: f64) -> Instant {
    start + Duration::from_secs_f64(secs)
}

#[test]
fn playing_to_the_threshold_is_watched_and_just_short_is_not() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    let wall = play(&mut clock, start, 0.0, 0.0, EPISODE * 0.80);
    assert!(!clock.is_watched());
    play(&mut clock, start, wall, EPISODE * 0.80, EPISODE * 0.86);
    assert!(clock.is_watched());
    let played = clock.played().as_secs_f64();
    assert!((played - EPISODE * 0.86).abs() < 1.0, "{played}");
    assert_eq!(clock.sought(), Duration::ZERO);
}

#[test]
fn a_jump_mpv_reports_on_its_own_is_not_watched_time() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    let wall = play(&mut clock, start, 0.0, 0.0, 60.0);
    // The file's timestamps jump to the end while playing.
    clock.sample(
        at(start, wall + 0.25),
        &sample(EPISODE - 1.0, EPISODE, true),
    );
    clock.end_of_file();
    assert!(!clock.is_watched());
    assert!(clock.played().as_secs_f64() < 62.0);
}

#[test]
fn a_seek_the_user_made_counts_and_the_end_then_counts() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    let wall = play(&mut clock, start, 0.0, 0.0, 30.0);
    clock.user_seek(t(EPISODE - 60.0));
    assert!(clock.is_watched());
    assert_eq!(clock.sought(), Duration::from_secs_f64(EPISODE - 90.0));
    // Playing on adds played time only from the new position.
    play(&mut clock, start, wall, EPISODE - 60.0, EPISODE - 50.0);
    assert!(clock.played().as_secs_f64() < 41.0);
}

#[test]
fn a_seek_back_counts_nothing() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    play(&mut clock, start, 0.0, 0.0, 100.0);
    clock.user_seek(t(10.0));
    assert_eq!(clock.sought(), Duration::ZERO);
}

#[test]
fn a_seek_past_the_end_counts_up_to_the_end() {
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    clock.sample(Instant::now(), &sample(0.0, 100.0, false));
    clock.user_seek(t(500.0));
    assert_eq!(clock.sought(), Duration::from_secs(100));
}

#[test]
fn the_end_of_file_alone_is_not_watched() {
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    clock.sample(Instant::now(), &sample(0.0, EPISODE, true));
    clock.end_of_file();
    assert!(!clock.is_watched());
}

#[test]
fn the_end_of_file_counts_for_the_full_threshold_once_covered() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::MAX);
    play(&mut clock, start, 0.0, 0.0, EPISODE - 0.5);
    assert!(!clock.is_watched());
    clock.end_of_file();
    assert!(clock.is_watched());
}

#[test]
fn pauses_add_no_played_time() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    let wall = play(&mut clock, start, 0.0, 0.0, 10.0);
    // An hour paused, then the position moves while paused.
    clock.sample(at(start, wall + 1.0), &sample(10.0, EPISODE, false));
    clock.sample(at(start, wall + 3600.0), &sample(900.0, EPISODE, false));
    // Playing resumes from a position mpv moved on its own.
    clock.sample(at(start, wall + 3600.25), &sample(1300.0, EPISODE, true));
    clock.sample(at(start, wall + 3600.5), &sample(1300.25, EPISODE, true));
    assert!(clock.played().as_secs_f64() < 10.6, "{:?}", clock.played());
    assert!(!clock.is_watched());
}

#[test]
fn short_files_are_never_watched() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::MIN);
    let mut wall = 0.0;
    let mut pos = 0.0;
    while pos <= 59.0 {
        clock.sample(at(start, wall), &sample(pos, 59.5, true));
        pos += 0.25;
        wall += 0.25;
    }
    clock.end_of_file();
    assert!(!clock.is_watched());
}

#[test]
fn a_position_far_past_the_duration_is_refused() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    assert!(clock.sample(start, &sample(100.0, 200.0, true)));
    assert!(!clock.sample(at(start, 0.25), &sample(205.5, 200.0, true)));
    // Within the overrun it is taken.
    assert!(clock.sample(at(start, 0.5), &sample(204.0, 200.0, true)));
    // The refused sample broke the step: only 0.25 s was credited.
    assert!(clock.played().as_secs_f64() <= 0.75);
}

#[test]
fn credit_from_an_earlier_session_carries_over() {
    let start = Instant::now();
    let mut clock =
        WatchClock::new(WatchedThreshold::DEFAULT).with_credit(Duration::from_secs(1000));
    play(&mut clock, start, 0.0, 1000.0, EPISODE * 0.86);
    assert!(clock.is_watched());
}

#[test]
fn watched_stays_watched() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    clock.sample(start, &sample(0.0, 100.0, false));
    clock.user_seek(t(90.0));
    assert!(clock.is_watched());
    clock.sample(at(start, 1.0), &sample(0.0, 10_000.0, true));
    clock.user_seek(t(0.0));
    assert!(clock.is_watched());
    assert!(clock.progress().watched);
}

#[test]
fn unknown_duration_is_never_watched() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    let s = Sample {
        position: Some(t(0.0)),
        duration: None,
        playing: true,
        speed: 1.0,
    };
    clock.sample(start, &s);
    clock.user_seek(t(5000.0));
    clock.end_of_file();
    assert!(!clock.is_watched());
}

#[test]
fn speed_is_clamped_and_a_bad_speed_counts_as_one() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    let fast = |p: f64, speed: f64| Sample {
        position: Some(t(p)),
        duration: Some(t(EPISODE)),
        playing: true,
        speed,
    };
    clock.sample(start, &fast(0.0, 100.0));
    clock.sample(at(start, 1.0), &fast(100.0, 100.0));
    // At most 4 s of media per second, with the tolerance.
    assert!(clock.played().as_secs_f64() <= 4.0 * 1.05 + 1e-9);
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    clock.sample(start, &fast(0.0, f64::NAN));
    clock.sample(at(start, 1.0), &fast(100.0, f64::NAN));
    assert!(clock.played().as_secs_f64() <= 1.05 + 1e-9);
}

#[test]
fn wall_time_going_backwards_credits_nothing() {
    let start = at(Instant::now(), 100.0);
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    clock.sample(start, &sample(0.0, EPISODE, true));
    clock.sample(
        start.checked_sub(Duration::from_secs(50)).unwrap(),
        &sample(30.0, EPISODE, true),
    );
    assert_eq!(clock.played(), Duration::ZERO);
}

#[derive(Clone, Debug)]
enum Step {
    /// A sample after `wall` seconds.
    Sample {
        wall: f64,
        position: f64,
        duration: Option<f64>,
        playing: bool,
        speed: f64,
    },
    Seek(f64),
    Interrupt,
    Eof,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        8 => (
            0.0..5.0f64,
            0.0..200_000.0f64,
            prop::option::of(prop_oneof![0.0..200_000.0f64, Just(1.0), Just(60.0), Just(172_799.0)]),
            any::<bool>(),
            prop_oneof![Just(1.0), 0.0..10.0f64, Just(f64::NAN)],
        )
            .prop_map(|(wall, position, duration, playing, speed)| Step::Sample {
                wall,
                position,
                duration,
                playing,
                speed,
            }),
        1 => (0.0..172_000.0f64).prop_map(Step::Seek),
        1 => Just(Step::Interrupt),
        1 => Just(Step::Eof),
    ]
}

/// Runs `steps`, and returns the clock with the playing wall time (times
/// the clamped speed) that elapsed between playing samples.
fn run(threshold: WatchedThreshold, steps: &[Step]) -> (WatchClock, f64, bool) {
    let start = Instant::now();
    let mut clock = WatchClock::new(threshold);
    let mut wall = 0.0;
    let mut playing_budget = 0.0;
    let mut last_playing = false;
    let mut seeked = false;
    for s in steps {
        match s {
            Step::Sample {
                wall: dt,
                position,
                duration,
                playing,
                speed,
            } => {
                wall += dt;
                let sample = Sample {
                    position: MediaTime::from_secs(*position),
                    duration: duration.and_then(MediaTime::from_secs),
                    playing: *playing,
                    speed: *speed,
                };
                let accepted = clock.sample(at(start, wall), &sample);
                if accepted && *playing && last_playing {
                    let speed = if speed.is_finite() {
                        speed.clamp(0.25, 4.0)
                    } else {
                        1.0
                    };
                    playing_budget += dt * speed;
                }
                last_playing = accepted && *playing;
            }
            Step::Seek(to) => {
                clock.user_seek(MediaTime::from_secs(*to).unwrap());
                seeked = true;
                last_playing = false;
            }
            Step::Interrupt => {
                clock.interrupt();
                last_playing = false;
            }
            Step::Eof => {
                clock.end_of_file();
                last_playing = false;
            }
        }
    }
    (clock, playing_budget, seeked)
}

fn threshold() -> impl Strategy<Value = WatchedThreshold> {
    (500u16..=1000).prop_map(|p| WatchedThreshold::from_permille(p).unwrap())
}

proptest! {
    /// Whatever mpv reports, played time never exceeds the wall time
    /// spent playing, times the speed, plus the tolerance.
    #[test]
    fn played_time_is_bounded_by_the_wall_clock(
        threshold in threshold(),
        steps in prop::collection::vec(step(), 0..200),
    ) {
        let (clock, budget, _) = run(threshold, &steps);
        prop_assert!(clock.played().as_secs_f64() <= budget * 1.05 + 1e-6);
    }

    /// Without a seek of the user's, nothing is watched before enough
    /// wall time was spent playing to cover the threshold.
    #[test]
    fn no_watched_without_real_playing_time(
        threshold in threshold(),
        steps in prop::collection::vec(step().prop_filter("no user seek", |s| !matches!(s, Step::Seek(_))), 0..200),
    ) {
        let (clock, budget, _) = run(threshold, &steps);
        if clock.is_watched() {
            // The largest duration any sample reported bounds what was
            // needed from below: the threshold of at least 60 s.
            let least_need = 60.0 * threshold.get();
            prop_assert!(budget * 1.05 + COVER_SLACK.as_secs_f64() >= least_need);
        }
    }

    /// Watched never goes back, and the counts never go down.
    #[test]
    fn progress_is_monotonic(
        threshold in threshold(),
        steps in prop::collection::vec(step(), 1..100),
    ) {
        let mut previous = None;
        for n in 1..=steps.len() {
            let (clock, _, _) = run(threshold, &steps[..n]);
            let now = clock.progress();
            if let Some(before) = previous {
                let before: super::WatchProgress = before;
                prop_assert!(now.played >= before.played);
                prop_assert!(now.sought >= before.sought);
                prop_assert!(now.watched || !before.watched);
            }
            previous = Some(now);
        }
    }

    /// Honest playback at a steady rate, with sample jitter, is watched
    /// once it passes the threshold, whatever the threshold.
    #[test]
    fn honest_playback_is_watched_past_the_threshold(
        threshold in threshold(),
        duration in 60.0..10_000.0f64,
        jitter in prop::collection::vec(-0.05..0.05f64, 64),
    ) {
        let start = Instant::now();
        let mut clock = WatchClock::new(threshold);
        let stop = (duration * threshold.get() + 1.0).min(duration);
        let mut pos = 0.0;
        let mut i = 0;
        while pos < stop {
            let wall = pos + jitter[i % jitter.len()] + 0.05;
            clock.sample(at(start, wall), &sample(pos, duration, true));
            pos += 0.25;
            i += 1;
        }
        if stop >= duration {
            clock.end_of_file();
        } else {
            clock.sample(at(start, stop + 0.05), &sample(stop, duration, true));
        }
        prop_assert!(clock.is_watched(), "{:?}", clock.progress());
    }
}

#[test]
fn boundaries_of_the_overrun_and_the_minimum() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    // Exactly the overrun past the end is still taken.
    assert!(clock.sample(start, &sample(205.0, 200.0, false)));
    // Exactly the 60 s minimum can be watched.
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    clock.sample(start, &sample(0.0, 60.0, false));
    clock.user_seek(t(55.0));
    assert!(clock.is_watched());
}

#[test]
fn one_step_credits_up_to_twice_its_wall_time() {
    let start = Instant::now();
    let mut clock = WatchClock::new(WatchedThreshold::DEFAULT);
    // Ten seconds "playing" with the position stuck, then a 3 s jump in
    // one second: the budget allows it, the step cap does not.
    let mut wall = 0.0;
    while wall <= 10.0 {
        clock.sample(at(start, wall), &sample(100.0, EPISODE, true));
        wall += 0.25;
    }
    clock.sample(at(start, wall + 0.75), &sample(103.0, EPISODE, true));
    let played = clock.played().as_secs_f64();
    assert!((played - 2.5).abs() < 1e-6, "{played}");
}
