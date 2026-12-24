// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, Instant};

use domain::episode::WatchedThreshold;

use super::*;
use crate::contract::{EndReason, ExternalTrack, Location};
use crate::ipc::{Chapter, ObserverId, SeekPrecision, Track, TrackId, TrackKind};

const LOAD: LoadId = LoadId(1);
const ENTRY: PlaylistEntryId = PlaylistEntryId(5);

fn t(secs: f64) -> MediaTime {
    MediaTime::from_secs(secs).unwrap()
}

fn at(start: Instant, secs: f64) -> Instant {
    start + Duration::from_secs_f64(secs)
}

fn change(property: Property, value: Option<PropertyValue>) -> Event {
    Event::PropertyChange {
        observer: ObserverId(1),
        property,
        value,
    }
}

fn flag(property: Property, on: bool) -> Event {
    change(property, Some(PropertyValue::Flag(on)))
}

fn pos(secs: f64) -> Event {
    change(Property::TimePos, Some(PropertyValue::Time(t(secs))))
}

fn events(mirror: &mut Mirror) -> Vec<PlayerEvent> {
    mirror
        .take_out()
        .into_iter()
        .filter_map(|o| match o {
            Out::Event(e) => Some(e),
            Out::State(_) => None,
        })
        .collect()
}

/// A mirror with a loaded file of `duration` seconds, playing from 0.
fn loaded(start: Instant, duration: f64, tracks: Vec<(bool, ExternalTrack)>) -> Mirror {
    let mut m = Mirror::new();
    m.begin(LOAD, None);
    m.loading(
        LOAD,
        Some(ENTRY),
        WatchClock::new(WatchedThreshold::DEFAULT),
        tracks,
    );
    m.event(start, Event::StartFile { entry: Some(ENTRY) });
    assert!(m.event(start, Event::FileLoaded).is_some());
    m.event(
        start,
        change(Property::Duration, Some(PropertyValue::Time(t(duration)))),
    );
    m.event(start, pos(0.0));
    let _ = m.take_out();
    m
}

/// Plays from `from` to `to` seconds of wall time, a sample every 250 ms.
fn play(m: &mut Mirror, start: Instant, from: f64, to: f64) {
    let mut p = from;
    while p <= to {
        m.event(at(start, p), pos(p));
        p += 0.25;
    }
}

#[test]
fn a_file_loads_only_after_its_own_start() {
    let start = Instant::now();
    let mut m = Mirror::new();
    m.begin(LOAD, Some(t(30.0)));
    assert_eq!(m.state.load, Some(LOAD));
    assert_eq!(m.state.position, Some(t(30.0)));
    assert!(!m.state.idle && m.dirty);
    let track =
        ExternalTrack::new(Location::file(&crate::test_paths::abs("/media/a.srt")).unwrap());
    m.loading(
        LOAD,
        Some(ENTRY),
        WatchClock::new(WatchedThreshold::DEFAULT),
        vec![(true, track.clone())],
    );
    // A replaced file's late events: another entry, then its file-loaded.
    m.event(
        start,
        Event::StartFile {
            entry: Some(PlaylistEntryId(4)),
        },
    );
    assert_eq!(m.event(start, Event::FileLoaded), None);
    assert!(!m.state.loaded);
    m.event(start, Event::StartFile { entry: Some(ENTRY) });
    let got = m.event(start, Event::FileLoaded);
    assert_eq!(got, Some((LOAD, vec![(true, track)])));
    assert!(m.state.loaded);
    // Only once.
    assert_eq!(m.event(start, Event::FileLoaded), None);
}

#[test]
fn properties_fill_the_snapshot() {
    let start = Instant::now();
    let mut m = loaded(start, 1440.0, Vec::new());
    let track = Track {
        id: TrackId::new(1).unwrap(),
        kind: TrackKind::Audio,
        lang: Some("ja".into()),
        title: None,
        default: true,
        forced: false,
        external: false,
        selected: true,
    };
    let tracks = TrackList {
        tracks: vec![track],
        truncated: false,
    };
    let chapters = ChapterList {
        chapters: vec![Chapter {
            title: None,
            time: t(0.0),
        }],
        truncated: false,
    };
    for e in [
        flag(Property::Pause, true),
        flag(Property::PausedForCache, true),
        flag(Property::Seeking, true),
        flag(Property::IdleActive, true),
        flag(Property::Mute, true),
        change(
            Property::TrackList,
            Some(PropertyValue::Tracks(tracks.clone())),
        ),
        change(
            Property::ChapterList,
            Some(PropertyValue::Chapters(chapters.clone())),
        ),
        change(Property::Chapter, Some(PropertyValue::Chapter(Some(0)))),
        change(Property::Speed, Some(PropertyValue::Number(1.5))),
        change(Property::Volume, Some(PropertyValue::Number(40.0))),
        change(
            Property::MediaTitle,
            Some(PropertyValue::Text(Some("Example".into()))),
        ),
    ] {
        m.dirty = false;
        m.event(start, e);
        assert!(m.dirty);
    }
    let s = &m.state;
    assert!(s.paused && s.buffering && s.seeking && s.idle && s.muted);
    assert_eq!(s.tracks, tracks);
    assert_eq!(s.chapters, chapters);
    assert_eq!(s.chapter, Some(0));
    assert_eq!((s.speed, s.volume), (1.5, 40.0));
    assert_eq!(s.title.as_deref(), Some("Example"));
    // Unavailable values clear them.
    for p in [
        Property::Pause,
        Property::PausedForCache,
        Property::Seeking,
        Property::Mute,
        Property::TrackList,
        Property::ChapterList,
        Property::Chapter,
        Property::MediaTitle,
        Property::Duration,
        Property::TimePos,
    ] {
        m.event(start, change(p, None));
    }
    let s = &m.state;
    assert!(!s.paused && !s.buffering && !s.seeking && !s.muted);
    assert_eq!(s.tracks, TrackList::default());
    assert_eq!(s.chapters, ChapterList::default());
    assert_eq!((s.chapter, s.title.as_deref()), (None, None));
    assert_eq!((s.position, s.duration), (None, None));
    // A value of the wrong kind leaves speed and volume as they were.
    m.event(start, change(Property::Speed, None));
    m.event(
        start,
        change(Property::Volume, Some(PropertyValue::Flag(true))),
    );
    assert_eq!((m.state.speed, m.state.volume), (1.5, 40.0));
    // A property the snapshot does not mirror changes nothing.
    m.dirty = false;
    m.event(start, flag(Property::EofReached, false));
    assert!(m.dirty);
    m.dirty = false;
    m.event(start, change(Property::Sid, None));
    assert!(!m.dirty);
}

#[test]
fn playing_long_enough_is_watched_once() {
    let start = Instant::now();
    let mut m = loaded(start, 100.0, Vec::new());
    play(&mut m, start, 0.0, 80.0);
    assert!(!m.state.progress.watched);
    assert_eq!(events(&mut m), []);
    play(&mut m, start, 80.25, 90.0);
    assert!(m.state.progress.watched);
    let got = events(&mut m);
    assert_eq!(got.len(), 1);
    assert!(matches!(got[0], PlayerEvent::Watched { load: LOAD, progress } if progress.watched));
    play(&mut m, start, 90.25, 95.0);
    assert_eq!(events(&mut m), []);
}

#[test]
fn time_paused_buffering_or_seeking_is_not_played() {
    let start = Instant::now();
    for blocker in [Property::Pause, Property::PausedForCache, Property::Seeking] {
        let mut m = loaded(start, 1440.0, Vec::new());
        play(&mut m, start, 0.0, 10.0);
        m.event(at(start, 10.0), flag(blocker, true));
        // The position runs on while blocked (a hostile file, or a seek).
        let mut p = 10.0;
        while p < 600.0 {
            m.event(at(start, p), pos(p));
            p += 0.25;
        }
        let played = m.state.progress.played;
        assert!(played <= Duration::from_secs(11), "{blocker:?} {played:?}");
    }
}

#[test]
fn a_seek_mpv_makes_breaks_the_step() {
    let start = Instant::now();
    let mut m = loaded(start, 1440.0, Vec::new());
    play(&mut m, start, 0.0, 10.0);
    let before = m.state.progress.played;
    m.event(at(start, 10.0), Event::Seek);
    // Half a second later, 1.2 s further: within one step's cap, so only
    // the seek event keeps it from counting.
    m.event(at(start, 10.5), pos(11.2));
    assert_eq!(m.state.progress.played, before);
    assert_eq!(m.state.progress.sought, Duration::ZERO);
    // Playing on from there counts again.
    m.event(at(start, 10.75), pos(11.45));
    assert!(m.state.progress.played > before);
}

#[test]
fn the_end_is_reached_once_per_arrival() {
    let start = Instant::now();
    let mut m = loaded(start, 100.0, Vec::new());
    m.event(start, flag(Property::EofReached, true));
    assert_eq!(events(&mut m), [PlayerEvent::EndReached { load: LOAD }]);
    assert!(m.state.eof);
    m.event(start, flag(Property::EofReached, true));
    assert_eq!(events(&mut m), []);
    m.event(start, flag(Property::EofReached, false));
    m.event(start, flag(Property::EofReached, true));
    assert_eq!(events(&mut m), [PlayerEvent::EndReached { load: LOAD }]);
    // Not before the file loaded.
    let mut m = Mirror::new();
    m.begin(LOAD, None);
    m.loading(
        LOAD,
        None,
        WatchClock::new(WatchedThreshold::DEFAULT),
        Vec::new(),
    );
    m.event(start, flag(Property::EofReached, true));
    assert_eq!(events(&mut m), []);
}

#[test]
fn the_end_after_user_seeks_is_watched() {
    let start = Instant::now();
    let mut m = loaded(start, 1440.0, Vec::new());
    play(&mut m, start, 0.0, 5.0);
    let seek = Control::Seek {
        to: SeekTo::Relative(1400.0),
        precision: SeekPrecision::Default,
    };
    let to = m.seek_target(seek).unwrap();
    assert!((to - 1405.0).abs() < 0.01);
    m.user_seek(to);
    assert!(m.state.progress.watched);
    let got = events(&mut m);
    assert!(matches!(got[..], [PlayerEvent::Watched { .. }]), "{got:?}");
    assert!(m.state.progress.sought >= Duration::from_secs(1399));
}

#[test]
fn seek_targets_and_clamping() {
    let start = Instant::now();
    let mut m = loaded(start, 100.0, Vec::new());
    m.event(start, pos(10.0));
    let rel = |d| Control::Seek {
        to: SeekTo::Relative(d),
        precision: SeekPrecision::Default,
    };
    assert_eq!(m.seek_target(rel(5.0)), Some(15.0));
    assert_eq!(m.seek_target(rel(-5.0)), Some(5.0));
    let abs = Control::Seek {
        to: SeekTo::Absolute(t(42.0)),
        precision: SeekPrecision::Exact,
    };
    assert_eq!(m.seek_target(abs), Some(42.0));
    assert_eq!(m.seek_target(Control::Chapter(Step::Previous)), None);
    assert_eq!(m.seek_target(Control::Play), None);
    m.event(
        start,
        change(
            Property::ChapterList,
            Some(PropertyValue::Chapters(ChapterList {
                chapters: vec![
                    Chapter {
                        title: None,
                        time: t(0.0),
                    },
                    Chapter {
                        title: None,
                        time: t(60.0),
                    },
                ],
                truncated: false,
            })),
        ),
    );
    assert_eq!(m.seek_target(Control::Chapter(Step::Next)), Some(60.0));
    // Past the end counts up to the end; before the start counts nothing.
    m.user_seek(500.0);
    assert_eq!(m.state.progress.sought, Duration::from_secs(90));
    m.user_seek(-50.0);
    assert_eq!(m.state.progress.sought, Duration::from_secs(90));
}

#[test]
fn end_file_ends_only_its_own_load() {
    let start = Instant::now();
    for (reason, want) in [
        (MpvEnd::Error, EndReason::Failed),
        (MpvEnd::Quit, EndReason::Quit),
        (MpvEnd::Stop, EndReason::Stopped),
        (MpvEnd::Eof, EndReason::Stopped),
    ] {
        let mut m = loaded(start, 100.0, Vec::new());
        let end = |entry| Event::EndFile {
            reason,
            entry: Some(entry),
            error: None,
        };
        m.event(start, end(PlaylistEntryId(4)));
        assert_eq!(events(&mut m), []);
        assert!(m.current.is_some());
        m.event(start, end(ENTRY));
        let out = m.take_out();
        assert!(
            matches!(&out[0], Out::State(s) if s.load.is_none()),
            "{out:?}"
        );
        assert!(matches!(
            out[1],
            Out::Event(PlayerEvent::Ended { load: LOAD, reason: r, .. }) if r == want
        ));
        assert!(m.current.is_none());
        assert_eq!(m.state.load, None);
    }
}

#[test]
fn playback_restarts_are_reported_once_loaded() {
    let start = Instant::now();
    let mut m = Mirror::new();
    m.event(start, Event::PlaybackRestart);
    m.begin(LOAD, None);
    m.loading(
        LOAD,
        Some(ENTRY),
        WatchClock::new(WatchedThreshold::DEFAULT),
        Vec::new(),
    );
    m.event(start, Event::PlaybackRestart);
    assert_eq!(events(&mut m), []);
    let mut m = loaded(start, 100.0, Vec::new());
    m.event(start, Event::PlaybackRestart);
    assert_eq!(
        events(&mut m),
        [PlayerEvent::PlaybackRestart { load: LOAD }]
    );
}

#[test]
fn refusals_and_the_process_going_away() {
    let start = Instant::now();
    let mut m = Mirror::new();
    m.begin(LoadId(3), None);
    m.refused(LoadId(3), EndReason::Failed);
    assert_eq!(m.state.load, None);
    // A refusal of a load that was never begun leaves the state alone.
    let mut m = loaded(start, 100.0, Vec::new());
    m.refused(LoadId(9), EndReason::Unavailable);
    assert_eq!(m.state.load, Some(LOAD));
    let got = events(&mut m);
    assert!(matches!(
        got[..],
        [PlayerEvent::Ended {
            load: LoadId(9),
            reason: EndReason::Unavailable,
            ..
        }]
    ));

    m.state.running = true;
    let exit = PlayerEvent::Exited {
        requested: false,
        killed: false,
        signal: Some(9),
    };
    m.gone(EndReason::Exited, exit.clone());
    let out = m.take_out();
    assert_eq!(out.last(), Some(&Out::Event(exit)));
    // A state before each event: the first still running, the one
    // before the exit not.
    let states: Vec<bool> = out
        .iter()
        .filter_map(|o| match o {
            Out::State(s) => Some(s.running),
            Out::Event(_) => None,
        })
        .collect();
    assert_eq!(states, [true, false]);
    assert!(matches!(&out[2], Out::State(s) if !s.running));
    assert!(matches!(
        out[1],
        Out::Event(PlayerEvent::Ended {
            load: LOAD,
            reason: EndReason::Exited,
            ..
        })
    ));
    assert!(!m.state.running && m.state.idle && m.dirty);
    assert_eq!(m.load(), None);
}

#[test]
fn mpvs_pause_outlives_the_file_it_was_set_in() {
    // `keep-open` pauses at the end; mpv reports no change when the next
    // file loads, so the mirror must not forget it.
    let start = Instant::now();
    let mut m = loaded(start, 100.0, Vec::new());
    m.event(start, flag(Property::Pause, true));
    m.event(start, flag(Property::EofReached, true));
    m.finish(EndReason::Replaced);
    assert!(m.state.paused, "the load ended, mpv is still paused");
    m.begin(LoadId(2), None);
    assert!(m.state.paused, "a new load shows mpv paused until it says");
    m.event(start, flag(Property::Pause, false));
    assert!(!m.state.paused);
    // Buffering, by contrast, is the file's.
    m.event(start, flag(Property::PausedForCache, true));
    m.begin(LoadId(3), None);
    assert!(!m.state.buffering);
}
