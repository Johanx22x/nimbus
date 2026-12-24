// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use async_channel::Receiver;
use domain::episode::WatchedThreshold;
use domain::media::Container;

use super::*;
use crate::ipc::{Chapter, SeekPrecision, Step};

fn media(title: &str) -> Media {
    let location = Location::file(&crate::test_paths::abs(
        "/media/Example Show/Example Show - 01.mkv",
    ))
    .unwrap();
    Media::new(location, Container::Matroska, title).unwrap()
}

fn t(secs: f64) -> MediaTime {
    MediaTime::from_secs(secs).unwrap()
}

/// The events queued so far, without the states.
fn events(rx: &Receiver<PlayerEvent>) -> Vec<PlayerEvent> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if !matches!(e, PlayerEvent::State(_)) {
            out.push(e);
        }
    }
    out
}

fn seek(to: f64) -> Control {
    Control::Seek {
        to: SeekTo::Absolute(t(to)),
        precision: SeekPrecision::Default,
    }
}

#[test]
fn an_open_loads_plays_and_reaches_the_end() {
    let player = FakePlayer::new();
    let rx = player.events();
    player.script(FakeMedia::lasting(120.0));
    let load = player.open(media("Example Show - 01")).unwrap();
    assert_eq!(
        events(&rx),
        [
            PlayerEvent::FileLoaded { load },
            PlayerEvent::PlaybackRestart { load }
        ]
    );
    let s = player.snapshot();
    assert!(s.loaded && s.running && !s.idle);
    assert_eq!(s.position, Some(MediaTime::ZERO));
    assert_eq!(s.duration, Some(t(120.0)));

    player.advance(Duration::from_secs(60));
    assert_eq!(player.snapshot().position, Some(t(60.0)));
    assert_eq!(events(&rx), []);
    player.advance(Duration::from_secs(50));
    let watched = events(&rx);
    assert!(
        matches!(watched[..], [PlayerEvent::Watched { load: l, progress }] if l == load && progress.watched),
        "{watched:?}"
    );
    player.advance(Duration::from_secs(20));
    assert_eq!(events(&rx), [PlayerEvent::EndReached { load }]);
    let s = player.snapshot();
    assert!(s.eof && s.progress.watched);
    assert_eq!(s.position, Some(t(120.0)));
    // Held at the end: more time changes nothing.
    player.advance(Duration::from_secs(5));
    assert_eq!(events(&rx), []);
}

#[test]
fn states_come_at_the_tick_rate() {
    let player = FakePlayer::new();
    let rx = player.events();
    player.open(media("x")).unwrap();
    while rx.try_recv().is_ok() {}
    player.advance(Duration::from_secs(1));
    let mut states = 0;
    while let Ok(e) = rx.try_recv() {
        assert!(matches!(e, PlayerEvent::State(_)));
        states += 1;
    }
    assert_eq!(states, 4);
}

#[test]
fn pausing_stops_the_timeline_and_the_clock() {
    let player = FakePlayer::new();
    player.open(media("x")).unwrap();
    player.advance(Duration::from_secs(10));
    player.control(Control::Pause).unwrap();
    player.advance(Duration::from_secs(600));
    let s = player.snapshot();
    assert_eq!(s.position, Some(t(10.0)));
    assert!(s.paused);
    assert!(s.progress.played <= Duration::from_secs(11));
    player.control(Control::TogglePause).unwrap();
    assert!(!player.snapshot().paused);
    player.control(Control::FrameStep(Step::Next)).unwrap();
    assert!(player.snapshot().paused);
    player.control(Control::Play).unwrap();
    player.set_buffering(true);
    player.advance(Duration::from_secs(5));
    assert_eq!(player.snapshot().position, Some(t(10.0)));
    player.set_buffering(false);
    player.advance(Duration::from_secs(5));
    assert_eq!(player.snapshot().position, Some(t(15.0)));
}

#[test]
fn a_user_seek_counts_and_a_jump_does_not() {
    let player = FakePlayer::new();
    let rx = player.events();
    let load = player.open(media("x")).unwrap();
    player.advance(Duration::from_secs(30));
    player.jump(t(1400.0));
    assert_eq!(player.snapshot().position, Some(t(1400.0)));
    player.advance(Duration::from_secs(40));
    assert!(!player.snapshot().progress.watched);
    let _ = events(&rx);

    let load2 = player.open(media("x")).unwrap();
    assert_ne!(load, load2);
    let ended = events(&rx);
    assert!(matches!(
        ended[0],
        PlayerEvent::Ended {
            load: l,
            reason: EndReason::Replaced,
            ..
        } if l == load
    ));
    player.advance(Duration::from_secs(5));
    player.control(seek(1300.0)).unwrap();
    let s = player.snapshot();
    assert!(s.progress.watched);
    assert_eq!(s.position, Some(t(1300.0)));
    let got = events(&rx);
    assert!(got.contains(&PlayerEvent::PlaybackRestart { load: load2 }));
    assert!(
        got.iter()
            .any(|e| matches!(e, PlayerEvent::Watched { load, .. } if *load == load2))
    );
}

#[test]
fn a_relative_seek_past_the_end_lands_at_the_end() {
    let player = FakePlayer::new();
    let rx = player.events();
    player.script(FakeMedia::lasting(100.0));
    let load = player.open(media("x")).unwrap();
    let _ = events(&rx);
    player
        .control(Control::Seek {
            to: SeekTo::Relative(500.0),
            precision: SeekPrecision::Exact,
        })
        .unwrap();
    let s = player.snapshot();
    assert_eq!(s.position, Some(t(100.0)));
    assert!(s.eof);
    assert!(events(&rx).contains(&PlayerEvent::EndReached { load }));
    // A seek back plays on.
    player
        .control(Control::Seek {
            to: SeekTo::Relative(-150.0),
            precision: SeekPrecision::Default,
        })
        .unwrap();
    let s = player.snapshot();
    assert_eq!(s.position, Some(MediaTime::ZERO));
    assert!(!s.eof);
}

#[test]
fn a_short_file_is_never_watched() {
    let player = FakePlayer::new();
    let rx = player.events();
    player.script(FakeMedia::lasting(45.0));
    let load = player.open(media("x")).unwrap();
    player.advance(Duration::from_secs(60));
    let got = events(&rx);
    assert!(got.contains(&PlayerEvent::EndReached { load }));
    assert!(!got.iter().any(|e| matches!(e, PlayerEvent::Watched { .. })));
}

#[test]
fn a_bogus_duration_change_does_not_make_watched() {
    let player = FakePlayer::new();
    player.open(media("x")).unwrap();
    player.advance(Duration::from_secs(20));
    // The file now claims to be 61 s long: 85% is passed by position,
    // but only 20 s were played.
    player.set_duration(Some(t(61.0)));
    assert_eq!(player.snapshot().duration, Some(t(61.0)));
    player.jump(t(60.0));
    assert!(!player.snapshot().progress.watched);
}

#[test]
fn open_failures_end_the_load_with_their_reason() {
    let player = FakePlayer::new();
    let rx = player.events();
    for (outcome, reason) in [
        (FakeOutcome::FailsToLoad, EndReason::Failed),
        (FakeOutcome::Unavailable, EndReason::Unavailable),
        (
            FakeOutcome::Refused(TargetError::NotRegularFile),
            EndReason::Refused(TargetError::NotRegularFile),
        ),
    ] {
        player.script(FakeMedia::default().with_outcome(outcome));
        let load = player.open(media("x")).unwrap();
        let got = events(&rx);
        assert!(
            matches!(got[..], [PlayerEvent::Ended { load: l, reason: r, .. }] if l == load && r == reason),
            "{got:?}"
        );
        assert!(!player.snapshot().loaded);
        assert_eq!(player.snapshot().load, None);
        // mpv ran for the file it could not load, and not when it could
        // not start.
        assert_eq!(
            player.snapshot().running,
            outcome == FakeOutcome::FailsToLoad,
            "{outcome:?}"
        );
    }
    assert!(!player.snapshot().running);
}

#[test]
fn stop_quit_and_exit_end_the_load() {
    let player = FakePlayer::new();
    let rx = player.events();
    let load = player.open(media("x")).unwrap();
    let _ = events(&rx);
    player.stop().unwrap();
    assert!(matches!(
        events(&rx)[..],
        [PlayerEvent::Ended {
            reason: EndReason::Stopped,
            load: l,
            ..
        }] if l == load
    ));
    let s = player.snapshot();
    assert!(s.idle && s.running && !s.loaded);

    let load = player.open(media("x")).unwrap();
    let _ = events(&rx);
    player.quit().unwrap();
    assert_eq!(
        events(&rx),
        [
            PlayerEvent::Ended {
                load,
                reason: EndReason::Quit,
                progress: crate::clock::WatchProgress::default()
            },
            PlayerEvent::Exited {
                requested: true,
                killed: false,
                signal: None
            }
        ]
    );
    assert!(!player.snapshot().running);
    // Quitting again does nothing more.
    player.quit().unwrap();
    assert_eq!(events(&rx), []);

    let load = player.open(media("x")).unwrap();
    let _ = events(&rx);
    player.exit(true, Some(9));
    assert_eq!(
        events(&rx),
        [
            PlayerEvent::Ended {
                load,
                reason: EndReason::Exited,
                progress: crate::clock::WatchProgress::default()
            },
            PlayerEvent::Exited {
                requested: false,
                killed: true,
                signal: Some(9)
            }
        ]
    );
    assert!(player.snapshot().idle);
}

#[test]
fn controls_without_a_file_fail_and_audio_settings_do_not() {
    let player = FakePlayer::new();
    let rx = player.events();
    player.control(Control::Play).unwrap();
    assert_eq!(
        events(&rx),
        [PlayerEvent::Failed {
            load: None,
            what: "play",
            failure: Failure::NotLoaded
        }]
    );
    player.control(Control::Volume(50.0)).unwrap();
    player.control(Control::Mute(true)).unwrap();
    player.control(Control::Speed(1.5)).unwrap();
    assert_eq!(events(&rx), []);
    // Kept for the next load.
    player.open(media("x")).unwrap();
    let s = player.snapshot();
    assert_eq!((s.volume, s.muted, s.speed), (50.0, true, 1.5));
    player.advance(Duration::from_secs(2));
    assert_eq!(player.snapshot().position, Some(t(3.0)));
}

#[test]
fn refused_busy_closed_and_invalid() {
    let player = FakePlayer::new();
    let rx = player.events();
    let load = player.open(media("x")).unwrap();
    let _ = events(&rx);
    player.refuse_controls(Some(MpvError::PropertyUnavailable));
    player.control(Control::Pause).unwrap();
    assert_eq!(
        events(&rx),
        [PlayerEvent::Failed {
            load: Some(load),
            what: "pause",
            failure: Failure::Refused(MpvError::PropertyUnavailable)
        }]
    );
    assert!(!player.snapshot().paused);
    player.refuse_controls(None);
    assert_eq!(
        player.control(Control::Volume(500.0)),
        Err(PlayerError::Invalid(crate::ipc::EncodeError::OutOfRange(
            "volume"
        )))
    );
    player.set_busy(true);
    assert_eq!(player.open(media("x")), Err(PlayerError::Busy));
    assert_eq!(player.control(Control::Play), Err(PlayerError::Busy));
    assert_eq!(player.stop(), Err(PlayerError::Busy));
    assert_eq!(player.quit(), Err(PlayerError::Busy));
    player.set_busy(false);
    player.close();
    assert_eq!(player.open(media("x")), Err(PlayerError::Closed));
    assert_eq!(player.control(Control::Play), Err(PlayerError::Closed));
}

#[test]
fn calls_are_recorded() {
    let player = FakePlayer::new();
    let stream = Location::loopback("http://127.0.0.1:4000/s/1").unwrap();
    let sub = ExternalTrack::new(Location::file(&crate::test_paths::abs("/media/a.ass")).unwrap());
    let m = Media::new(stream, Container::Mp4, "Example Show - 02")
        .unwrap()
        .start_at(t(42.0))
        .keyframe_seeks(true)
        .subtitle(sub.clone())
        .unwrap()
        .subtitle(sub.clone())
        .unwrap()
        .audio(sub)
        .unwrap();
    let load = player.open(m).unwrap();
    player.control(Control::Mute(true)).unwrap();
    player.stop().unwrap();
    assert_eq!(
        player.calls(),
        [
            Call::Open {
                load,
                title: "Example Show - 02".into(),
                stream: true,
                start: Some(t(42.0)),
                subtitles: 2,
                audio: 1,
                keyframe_seeks: true
            },
            Call::Control(Control::Mute(true)),
            Call::Stop
        ]
    );
}

#[test]
fn external_tracks_are_listed_after_the_embedded_ones() {
    let player = FakePlayer::new();
    let embedded = Track {
        id: TrackId::new(1).unwrap(),
        kind: TrackKind::Sub,
        lang: Some("ja".into()),
        title: None,
        default: true,
        forced: false,
        external: false,
        selected: true,
    };
    player.script(FakeMedia::default().with_tracks(TrackList {
        tracks: vec![embedded],
        truncated: false,
    }));
    let sub = ExternalTrack::new(Location::file(&crate::test_paths::abs("/media/a.ass")).unwrap())
        .titled("Example\nSigns")
        .lang("en")
        .selected(true);
    let audio =
        ExternalTrack::new(Location::file(&crate::test_paths::abs("/media/a.mka")).unwrap());
    let m = media("x").subtitle(sub).unwrap().audio(audio).unwrap();
    player.open(m).unwrap();
    let tracks = player.snapshot().tracks;
    let subs: Vec<_> = tracks.of_kind(TrackKind::Sub).collect();
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[1].id.get(), 2);
    assert_eq!(subs[1].title.as_deref(), Some("Example Signs"));
    assert_eq!(subs[1].lang.as_deref(), Some("en"));
    assert!(subs[1].external && subs[1].selected && !subs[0].selected);
    let audio = tracks.selected(TrackKind::Audio);
    assert!(audio.is_none());
    assert_eq!(tracks.of_kind(TrackKind::Audio).next().unwrap().id.get(), 1);

    player
        .control(Control::SubtitleTrack(TrackSelection::Id(
            TrackId::new(1).unwrap(),
        )))
        .unwrap();
    let tracks = player.snapshot().tracks;
    assert_eq!(tracks.selected(TrackKind::Sub).unwrap().id.get(), 1);
    player
        .control(Control::SubtitleTrack(TrackSelection::Auto))
        .unwrap();
    assert_eq!(
        player
            .snapshot()
            .tracks
            .selected(TrackKind::Sub)
            .unwrap()
            .id
            .get(),
        1
    );
    player
        .control(Control::SubtitleTrack(TrackSelection::Off))
        .unwrap();
    assert!(player.snapshot().tracks.selected(TrackKind::Sub).is_none());
    player
        .control(Control::AudioTrack(TrackSelection::Id(
            TrackId::new(1).unwrap(),
        )))
        .unwrap();
    assert!(
        player
            .snapshot()
            .tracks
            .selected(TrackKind::Audio)
            .is_some()
    );
}

#[test]
fn chapter_steps_seek_like_mpv_and_count_forward_as_sought() {
    let player = FakePlayer::new();
    let rx = player.events();
    let chapter = |secs: f64| Chapter {
        title: None,
        time: t(secs),
    };
    player.script(FakeMedia::lasting(1440.0).with_chapters(ChapterList {
        chapters: vec![chapter(0.0), chapter(90.0), chapter(1300.0)],
        truncated: false,
    }));
    let load = player.open(media("x")).unwrap();
    player.advance(Duration::from_secs(10));
    player.control(Control::Chapter(Step::Next)).unwrap();
    assert_eq!(player.snapshot().position, Some(t(90.0)));
    assert_eq!(player.snapshot().progress.sought, Duration::from_secs(80));
    player.control(Control::Chapter(Step::Previous)).unwrap();
    assert_eq!(player.snapshot().position, Some(MediaTime::ZERO));
    // From the first chapter, back to the start.
    player.control(Control::Chapter(Step::Previous)).unwrap();
    assert_eq!(player.snapshot().position, Some(MediaTime::ZERO));
    player.control(Control::Chapter(Step::Next)).unwrap();
    player.control(Control::Chapter(Step::Next)).unwrap();
    assert_eq!(player.snapshot().position, Some(t(1300.0)));
    player.control(Control::Chapter(Step::Previous)).unwrap();
    assert_eq!(player.snapshot().position, Some(t(90.0)));
    let _ = events(&rx);
    // After the last chapter: the end of the file.
    player.control(Control::Chapter(Step::Next)).unwrap();
    player.control(Control::Chapter(Step::Next)).unwrap();
    assert_eq!(player.snapshot().position, Some(t(1440.0)));
    assert!(events(&rx).contains(&PlayerEvent::EndReached { load }));

    // Without chapters mpv refuses.
    player.open(media("x")).unwrap();
    let _ = events(&rx);
    for step in [Step::Next, Step::Previous] {
        player.control(Control::Chapter(step)).unwrap();
        assert!(matches!(
            events(&rx)[..],
            [PlayerEvent::Failed {
                what: "chapter",
                failure: Failure::Refused(MpvError::CommandFailed),
                ..
            }]
        ));
    }
}

#[test]
fn a_resumed_load_starts_there_and_keeps_its_credit() {
    let player = FakePlayer::new();
    let rx = player.events();
    let m = media("x")
        .start_at(t(600.0))
        .played_before(Duration::from_secs(600))
        .watched_threshold(WatchedThreshold::from_permille(900).unwrap());
    let load = player.open(m).unwrap();
    assert_eq!(player.snapshot().position, Some(t(600.0)));
    player.advance(Duration::from_secs(690));
    assert!(!player.snapshot().progress.watched);
    // More states than the queue holds: start from an empty one.
    let _ = events(&rx);
    player.advance(Duration::from_secs(10));
    assert!(player.snapshot().progress.watched);
    assert!(
        events(&rx)
            .iter()
            .any(|e| matches!(e, PlayerEvent::Watched { load: l, .. } if *l == load))
    );
}

#[test]
fn a_full_queue_drops_and_counts() {
    let player = FakePlayer::new();
    assert_eq!(player.dropped_events(), 0);
    assert_eq!(format!("{player:?}"), "FakePlayer { .. }");
    player.open(media("x")).unwrap();
    player.advance(Duration::from_secs(300));
    assert!(player.dropped_events() > 0);
    // The state is still there.
    assert_eq!(player.snapshot().position, Some(t(300.0)));
}

#[test]
fn states_never_crowd_out_the_end_of_a_load() {
    let player = FakePlayer::new();
    let rx = player.events();
    let load = player.open(media("x")).unwrap();
    // A consumer that stalls for a long episode: the states pile up.
    player.advance(Duration::from_mins(50));
    player.stop().unwrap();
    // The states are in the snapshot anyway; the end of the load, with
    // its final counts, is not, so it must still arrive.
    let ended = events(&rx)
        .into_iter()
        .any(|e| matches!(e, PlayerEvent::Ended { load: l, .. } if l == load));
    assert!(ended);
    assert!(player.dropped_events() > 0);
}
