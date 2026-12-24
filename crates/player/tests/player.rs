// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `MpvPlayer` against the installed mpv, with no window and no sound
//! (`--vo=null --ao=null`), on short clips generated with ffmpeg under
//! the temporary folder and removed afterwards. Skipped when mpv or
//! ffmpeg is missing.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

mod support;

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use domain::media::Container;
use player::ipc::{MediaTime, SeekPrecision, Step, TrackKind};
use player::process::{LaunchOptions, MpvBinary, Output};
use player::{
    Control, EndReason, ExternalTrack, Failure, Location, Media, MpvPlayer, Player, PlayerError,
    PlayerEvent, SeekTo, Snapshot,
};

const WAIT: Duration = Duration::from_secs(10);

/// A title with every character mpv's option lists treat specially.
const TITLE: &str = "Example Show, Part=1 [\"Pilot\"] %4% - 01";

struct Clips {
    _dir: tempfile::TempDir,
    mkv: PathBuf,
    mp4: PathBuf,
    srt: PathBuf,
}

fn private_dir() -> tempfile::TempDir {
    // Not hidden (`.tmp…`): the sandbox never grants beside a file in a
    // hidden folder, nor screenshots there.
    let dir = tempfile::Builder::new()
        .prefix("nimbus-")
        .tempdir()
        .unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn ffmpeg(args: &[&str]) -> bool {
    Process::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A 20 s Matroska clip with two audio tracks (Japanese, English) and two
/// chapters, a 20 s MP4 clip, and an SRT file; or `None` without ffmpeg.
fn clips() -> Option<Clips> {
    let dir = private_dir();
    let path = |name: &str| dir.path().join(name);
    let meta = path("chapters.txt");
    fs::write(
        &meta,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=8000\ntitle=Opening\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=8000\nEND=20000\ntitle=Part A\n",
    )
    .unwrap();
    let (mkv, mp4, srt) = (
        path("Example Show - 01.mkv"),
        path("Example Show - 02.mp4"),
        path("Example Show - 01.srt"),
    );
    let made = ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=160x120:rate=10:duration=20",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=20",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=220:duration=20",
        "-i",
        meta.to_str().unwrap(),
        "-map",
        "0",
        "-map",
        "1",
        "-map",
        "2",
        "-map_metadata",
        "3",
        "-map_chapters",
        "3",
        "-c:v",
        "mpeg4",
        "-g",
        "10",
        "-c:a",
        "aac",
        "-metadata:s:a:0",
        "language=jpn",
        "-metadata:s:a:1",
        "language=eng",
        mkv.to_str().unwrap(),
    ]) && ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=160x120:rate=10:duration=20",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=330:duration=20",
        "-c:v",
        "mpeg4",
        "-g",
        "10",
        "-c:a",
        "aac",
        mp4.to_str().unwrap(),
    ]);
    if !made {
        eprintln!("no usable ffmpeg; skipped");
        return None;
    }
    fs::write(&srt, "1\n00:00:00,000 --> 00:00:19,000\nExample line\n").unwrap();
    Some(Clips {
        _dir: dir,
        mkv,
        mp4,
        srt,
    })
}

struct Rig {
    player: MpvPlayer,
    events: async_channel::Receiver<PlayerEvent>,
    runtime: tempfile::TempDir,
    _shots: tempfile::TempDir,
    _home: tempfile::TempDir,
}

fn rig() -> Option<Rig> {
    let binary = match MpvBinary::find(None) {
        Ok(binary) => binary,
        Err(e) => {
            eprintln!("no usable mpv ({e}); skipped");
            return None;
        }
    };
    let runtime = private_dir();
    let shots = private_dir();
    let home = private_dir();
    let env = vec![
        (OsString::from("HOME"), home.path().as_os_str().to_owned()),
        (OsString::from("LANG"), OsString::from("C.UTF-8")),
    ];
    let options = LaunchOptions::new(runtime.path(), shots.path())
        .output(Output::Headless)
        .sandbox(player::process::sandbox::for_tests())
        .environment(env);
    let player = MpvPlayer::new(binary, options).unwrap();
    let events = player.events();
    Some(Rig {
        player,
        events,
        runtime,
        _shots: shots,
        _home: home,
    })
}

impl Rig {
    /// Waits for an event `want` accepts, skipping the rest.
    fn wait(&self, what: &str, want: impl Fn(&PlayerEvent) -> bool) -> PlayerEvent {
        let deadline = Instant::now() + WAIT;
        loop {
            match self.events.try_recv() {
                Ok(e) if want(&e) => return e,
                Ok(_) => {}
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("no {what}: {e}"),
            }
        }
    }

    /// Waits for a published state `want` accepts.
    fn state(&self, what: &str, want: impl Fn(&Snapshot) -> bool) -> Snapshot {
        match self.wait(what, |e| matches!(e, PlayerEvent::State(s) if want(s))) {
            PlayerEvent::State(s) => *s,
            _ => unreachable!(),
        }
    }

    /// The run folders mpv processes have now.
    fn run_dirs(&self) -> usize {
        run_dirs(self.runtime.path())
    }
}

/// The run folders under `runtime`.
fn run_dirs(runtime: &Path) -> usize {
    fs::read_dir(runtime.join(domain::product::BINARY).join("player")).map_or(0, Iterator::count)
}

fn t(secs: f64) -> MediaTime {
    MediaTime::from_secs(secs).unwrap()
}

fn seek(to: f64) -> Control {
    Control::Seek {
        to: SeekTo::Absolute(t(to)),
        precision: SeekPrecision::Exact,
    }
}

fn near(a: Option<MediaTime>, b: f64) -> bool {
    a.is_some_and(|a| (a.as_secs() - b).abs() < 1.0)
}

/// The PIDs of this process's `mpv` children that run in a folder under
/// `runtime` (mpv's working folder is its run folder): tests in one
/// process each have their own.
fn mpv_children(runtime: &Path) -> Vec<u32> {
    support::mpv_children(runtime)
}

fn mkv(clips: &Clips) -> Media {
    Media::new(
        Location::file(&clips.mkv).unwrap(),
        Container::Matroska,
        TITLE,
    )
    .unwrap()
}

#[test]
#[expect(clippy::too_many_lines, reason = "one session, step by step")]
fn real_mpv_plays_seeks_lists_tracks_and_reaches_the_end() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let media = mkv(&clips)
        .subtitle(
            ExternalTrack::new(Location::file(&clips.srt).unwrap())
                .titled("Example Subs")
                .lang("en")
                .selected(true),
        )
        .unwrap()
        .start_at(t(2.0));
    // Nothing runs before the first open; audio settings made before it
    // are kept for it.
    assert_eq!(rig.run_dirs(), 0);
    rig.player.control(Control::Volume(30.0)).unwrap();
    rig.player.control(Control::Mute(true)).unwrap();
    rig.player.control(Control::Speed(1.25)).unwrap();
    // Those are not failures; a control that needs a file is.
    rig.player.control(Control::Play).unwrap();
    let failed = rig.wait("failed", |e| matches!(e, PlayerEvent::Failed { .. }));
    assert_eq!(
        failed,
        PlayerEvent::Failed {
            load: None,
            what: "play",
            failure: Failure::NotLoaded
        }
    );
    assert_eq!(mpv_children(rig.runtime.path()), Vec::<u32>::new());
    let load = rig.player.open(media).unwrap();
    rig.wait("file-loaded", |e| *e == PlayerEvent::FileLoaded { load });
    rig.state("the kept audio settings", |s| {
        (s.volume - 30.0).abs() < 0.01 && s.muted && (s.speed - 1.25).abs() < 0.01
    });
    rig.player.control(Control::Mute(false)).unwrap();
    let s = rig.state("the tracks", |s| {
        s.tracks.of_kind(TrackKind::Sub).count() == 1 && s.title.is_some() && s.duration.is_some()
    });
    assert!(s.running && s.loaded && !s.idle);
    assert_eq!(s.load, Some(load));
    // The title came through whole, commas, brackets and all.
    assert_eq!(s.title.as_deref(), Some(TITLE));
    assert!(near(s.duration, 20.0), "{:?}", s.duration);
    assert!(s.position.is_some_and(|p| p.as_secs() >= 1.0));
    let audio: Vec<_> = s.tracks.of_kind(TrackKind::Audio).collect();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[0].lang.as_deref(), Some("jpn"));
    assert_eq!(audio[1].lang.as_deref(), Some("eng"));
    let sub = s.tracks.of_kind(TrackKind::Sub).next().unwrap();
    let sub_id = sub.id;
    assert!(sub.external && sub.selected);
    assert_eq!(sub.title.as_deref(), Some("Example Subs"));
    assert_eq!(s.chapters.chapters.len(), 2);
    assert_eq!(rig.run_dirs(), 1);

    // Seeks: absolute, then a chapter step forward (both the user's).
    rig.player.control(seek(5.0)).unwrap();
    rig.wait("restart", |e| *e == PlayerEvent::PlaybackRestart { load });
    rig.state("the seek", |s| near(s.position, 5.0) && !s.seeking);
    rig.player.control(Control::Chapter(Step::Next)).unwrap();
    let s = rig.state("the chapter", |s| {
        near(s.position, 8.0) && s.chapter == Some(1)
    });
    assert!(
        s.progress.sought >= Duration::from_secs(5),
        "{:?}",
        s.progress
    );
    // A relative seek forward counts as sought.
    let before = rig.player.snapshot().progress.sought;
    rig.player
        .control(Control::Seek {
            to: SeekTo::Relative(3.0),
            precision: SeekPrecision::Keyframes,
        })
        .unwrap();
    let s = rig.state("the relative seek", |s| s.progress.sought > before);
    let gained = s.progress.sought.checked_sub(before).unwrap();
    assert!(
        gained > Duration::from_millis(2500) && gained < Duration::from_millis(3500),
        "{gained:?}"
    );
    assert_eq!(rig.player.snapshot().load, Some(load));
    // A subtitle switch refreshes with a seek in place.
    rig.player
        .control(Control::SubtitleTrack(player::ipc::TrackSelection::Id(
            sub_id,
        )))
        .unwrap();
    rig.wait("the refresh", |e| {
        *e == PlayerEvent::PlaybackRestart { load }
    });
    rig.player.control(Control::Pause).unwrap();
    rig.state("paused", |s| s.paused);
    rig.player.control(Control::Volume(40.0)).unwrap();
    rig.player
        .control(Control::AudioTrack(player::ipc::TrackSelection::Id(
            audio[1].id,
        )))
        .unwrap();
    let s = rig.state("the audio switch", |s| {
        (s.volume - 40.0).abs() < 0.01
            && s.tracks
                .selected(TrackKind::Audio)
                .is_some_and(|t| t.id == audio[1].id)
    });
    assert!(s.paused);
    for control in [
        Control::SubtitleVisible(false),
        Control::SubtitleDelay(0.5),
        Control::FrameStep(Step::Next),
        Control::KeyframeSeeks(true),
        Control::Speed(1.5),
        Control::Play,
    ] {
        rig.player.control(control).unwrap();
    }

    // To the end: mpv holds the last frame, the load goes on.
    rig.player.control(seek(19.5)).unwrap();
    rig.wait("the end", |e| *e == PlayerEvent::EndReached { load });
    let s = rig.state("eof", |s| s.eof);
    assert_eq!(s.load, Some(load));
    // A 20 s clip is under the 60 s minimum: never watched.
    assert!(!s.progress.watched);
    // No control failed on the way.
    while let Ok(e) = rig.events.try_recv() {
        assert!(!matches!(e, PlayerEvent::Failed { .. }), "{e:?}");
    }

    rig.player.stop().unwrap();
    let ended = rig.wait("ended", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load: l, reason: EndReason::Stopped, .. } if l == load
    ));
    rig.state("idle", |s| s.idle && !s.loaded && s.load.is_none());
    assert_eq!(rig.player.dropped_events(), 0);
    rig.player.shutdown();
    assert_eq!(mpv_children(rig.runtime.path()), Vec::<u32>::new());
    assert_eq!(run_dirs(rig.runtime.path()), 0);
}

#[test]
fn dropping_the_player_ends_mpv_and_states_come_at_most_four_a_second() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let load = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| *e == PlayerEvent::FileLoaded { load });
    while rig.events.try_recv().is_ok() {}
    // Playing for two seconds changes the position every frame.
    let started = Instant::now();
    let mut states = 0;
    while started.elapsed() < Duration::from_secs(2) {
        if let Ok(PlayerEvent::State(_)) = rig.events.try_recv() {
            states += 1;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!((4..=9).contains(&states), "{states}");
    let runtime = rig.runtime.path().to_path_buf();
    assert_eq!(mpv_children(&runtime).len(), 1);
    assert_eq!(format!("{:?}", rig.player), "MpvPlayer { .. }");
    let Rig {
        player,
        runtime: _keep,
        ..
    } = rig;
    drop(player);
    let deadline = Instant::now() + WAIT;
    while !mpv_children(&runtime).is_empty() {
        assert!(Instant::now() < deadline, "mpv outlived its player");
        thread::sleep(Duration::from_millis(20));
    }
}

/// The sandbox grants the folder of the file it was started for: the
/// next episode beside it plays in the same process, a file in another
/// folder in a new one, started for that folder.
#[test]
fn a_file_in_another_folder_gets_an_mpv_of_its_own() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    if !matches!(
        player::process::sandbox::for_tests(),
        player::process::Sandbox::Auto
            | player::process::Sandbox::Landlock
            | player::process::Sandbox::Bubblewrap
    ) {
        eprintln!("no sandbox: one process plays everything; skipped");
        return;
    }
    let elsewhere = private_dir();
    let moved = elsewhere.path().join("Other Show - 01.mkv");
    fs::copy(&clips.mkv, &moved).unwrap();
    let play = |path: &Path, title: &str| {
        let load = rig
            .player
            .open(Media::new(Location::file(path).unwrap(), Container::Matroska, title).unwrap())
            .unwrap();
        // No exit is reported for a process that was replaced.
        rig.wait("file-loaded", |e| {
            assert!(!matches!(e, PlayerEvent::Exited { .. }), "{e:?}");
            *e == PlayerEvent::FileLoaded { load }
        });
        let pids = mpv_children(rig.runtime.path());
        assert_eq!(pids.len(), 1, "{pids:?}");
        pids[0]
    };
    let first = play(&clips.mkv, "Example Show - 01");
    assert_eq!(play(&clips.mkv, "Example Show - 01"), first);
    let other = play(&moved, "Other Show - 01");
    assert_ne!(other, first);
    // The process started for the other folder cannot reach the first.
    let back = play(&clips.mkv, "Example Show - 01");
    assert_ne!(back, other);
}

#[test]
fn real_mpv_is_reused_restarted_after_a_kill_and_quits() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let first = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: first }
    });
    let pids = mpv_children(rig.runtime.path());
    assert_eq!(pids.len(), 1);

    // The next episode goes to the same process.
    let mp4 = Media::new(
        Location::file(&clips.mp4).unwrap(),
        Container::Mp4,
        "Example Show - 02",
    )
    .unwrap();
    let second = rig.player.open(mp4).unwrap();
    let ended = rig.wait("replaced", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load, reason: EndReason::Replaced, .. } if load == first
    ));
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: second }
    });
    rig.state("the mp4", |s| {
        s.title.as_deref() == Some("Example Show - 02")
    });
    assert_eq!(mpv_children(rig.runtime.path()), pids);
    // The MP4 has no chapters: mpv refuses a chapter step.
    rig.player.control(Control::Chapter(Step::Next)).unwrap();
    let failed = rig.wait("refused", |e| matches!(e, PlayerEvent::Failed { .. }));
    assert_eq!(
        failed,
        PlayerEvent::Failed {
            load: Some(second),
            what: "chapter",
            failure: Failure::Refused(player::ipc::MpvError::CommandFailed)
        }
    );

    // Killed from outside: the load ends, the run folder goes.
    let status = Process::new("kill")
        .args(["-KILL", &pids[0].to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let ended = rig.wait("ended", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load, reason: EndReason::Exited, .. } if load == second
    ));
    let exited = rig.wait("exited", |e| matches!(e, PlayerEvent::Exited { .. }));
    assert_eq!(
        exited,
        PlayerEvent::Exited {
            requested: false,
            killed: false,
            signal: Some(9)
        }
    );
    assert!(!rig.player.snapshot().running);
    assert_eq!(rig.run_dirs(), 0);

    // Controls with no mpv fail without starting one.
    rig.player.control(Control::Play).unwrap();
    let failed = rig.wait("failed", |e| matches!(e, PlayerEvent::Failed { .. }));
    assert_eq!(
        failed,
        PlayerEvent::Failed {
            load: None,
            what: "play",
            failure: Failure::NotLoaded
        }
    );
    assert_eq!(mpv_children(rig.runtime.path()), Vec::<u32>::new());

    // The next open starts a new process.
    let third = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: third }
    });
    let again = mpv_children(rig.runtime.path());
    assert_eq!(again.len(), 1);
    assert_ne!(again, pids);

    rig.player.quit().unwrap();
    let ended = rig.wait("ended", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load, reason: EndReason::Quit, .. } if load == third
    ));
    let exited = rig.wait("exited", |e| matches!(e, PlayerEvent::Exited { .. }));
    assert!(matches!(
        exited,
        PlayerEvent::Exited {
            requested: true,
            killed: false,
            ..
        }
    ));
    assert_eq!(mpv_children(rig.runtime.path()), Vec::<u32>::new());
    assert_eq!(rig.run_dirs(), 0);
    rig.player.shutdown();
}

#[test]
fn real_mpv_refuses_what_fails_its_checks() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let dir = clips.mkv.parent().unwrap().to_path_buf();
    // A folder, which mpv would play as a playlist of its files.
    let folder = Media::new(Location::file(&dir).unwrap(), Container::Matroska, "x").unwrap();
    let load = rig.player.open(folder).unwrap();
    let ended = rig.wait("refused", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load: l, reason: EndReason::Refused(_), .. } if l == load
    ));
    assert!(
        mpv_children(rig.runtime.path()).is_empty(),
        "mpv started for a refused file"
    );
    // A fonts "folder" that is a file.
    let bad_fonts = mkv(&clips).fonts_dir(&clips.srt).unwrap();
    rig.player.open(bad_fonts).unwrap();
    let ended = rig.wait("refused", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended {
            reason: EndReason::Refused(_),
            ..
        }
    ));

    // A file that is not what its container says fails in mpv.
    let fake = dir.join("Example Show - 03.mkv");
    fs::write(&fake, b"not a video").unwrap();
    let load = rig
        .player
        .open(Media::new(Location::file(&fake).unwrap(), Container::Matroska, "x").unwrap())
        .unwrap();
    let ended = rig.wait("failed", |e| matches!(e, PlayerEvent::Ended { .. }));
    assert!(matches!(
        ended,
        PlayerEvent::Ended { load: l, reason: EndReason::Failed, .. } if l == load
    ));

    // A missing external track fails alone; the file plays.
    let media = mkv(&clips)
        .fonts_dir(&dir)
        .unwrap()
        .audio(ExternalTrack::new(
            Location::file(Path::new("/nonexistent/Example Show - 01.mka")).unwrap(),
        ))
        .unwrap();
    let load = rig.player.open(media).unwrap();
    let failed = rig.wait("failed", |e| matches!(e, PlayerEvent::Failed { .. }));
    assert!(matches!(
        failed,
        PlayerEvent::Failed {
            what: "audio-add",
            failure: Failure::BadLocation(_),
            ..
        }
    ));
    rig.wait("file-loaded", |e| *e == PlayerEvent::FileLoaded { load });
    assert_eq!(
        rig.player.control(Control::Volume(1000.0)),
        Err(PlayerError::Invalid(player::ipc::EncodeError::OutOfRange(
            "volume"
        )))
    );
    rig.player.shutdown();
}

#[test]
fn a_quick_replacement_gets_its_own_load_events_and_tracks() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    // Started once, so both opens below reach a running mpv back to back.
    let warm = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: warm }
    });
    let first = rig.player.open(mkv(&clips)).unwrap();
    let mp4 = Media::new(
        Location::file(&clips.mp4).unwrap(),
        Container::Mp4,
        "Example Show - 02",
    )
    .unwrap()
    .subtitle(ExternalTrack::new(Location::file(&clips.srt).unwrap()).selected(true))
    .unwrap();
    let second = rig.player.open(mp4).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: second }
    });
    let s = rig.state("the mp4 with its subtitles", |s| {
        s.title.as_deref() == Some("Example Show - 02")
            && s.tracks.of_kind(TrackKind::Sub).count() == 1
    });
    assert_eq!(s.load, Some(second));
    assert_eq!(s.tracks.of_kind(TrackKind::Audio).count(), 1);
    // The subtitles went to the second file. (The race where the first
    // file's late `file-loaded` is taken for the second is rare against a
    // real mpv; the mirror's unit tests cover it.)
    assert!(s.tracks.of_kind(TrackKind::Sub).next().unwrap().external);
    let _ = first;
    rig.player.shutdown();
}

#[test]
fn track_choices_made_in_one_episode_do_not_reach_the_next() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let first = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: first }
    });
    let s = rig.state("two audio tracks", |s| {
        s.load == Some(first) && s.tracks.of_kind(TrackKind::Audio).count() == 2
    });
    let audio: Vec<_> = s.tracks.of_kind(TrackKind::Audio).cloned().collect();
    let auto = s.tracks.selected(TrackKind::Audio).unwrap().id;
    let other = audio.iter().find(|t| t.id != auto).unwrap().id;
    rig.player
        .control(Control::AudioTrack(player::ipc::TrackSelection::Id(other)))
        .unwrap();
    rig.state("the other audio track", |s| {
        s.tracks
            .selected(TrackKind::Audio)
            .is_some_and(|t| t.id == other)
    });
    // The next episode starts from mpv's own choice again, not the track
    // id picked for the last one (track ids are per file).
    let next = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: next }
    });
    let s = rig.state("the next episode's tracks", |s| {
        s.load == Some(next) && s.tracks.selected(TrackKind::Audio).is_some()
    });
    assert_eq!(s.tracks.selected(TrackKind::Audio).unwrap().id, auto);
    rig.player.shutdown();
}

#[test]
fn a_refused_open_stops_what_played() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let first = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: first }
    });
    rig.state("playing", |s| s.load == Some(first) && !s.idle);
    // A folder is refused before mpv sees it: the first load ends as
    // replaced, and mpv must not go on playing it with no load to
    // account for it.
    let dir = clips.mkv.parent().unwrap();
    let folder = Media::new(Location::file(dir).unwrap(), Container::Matroska, "x").unwrap();
    let refused = rig.player.open(folder).unwrap();
    rig.wait("refused", |e| {
        matches!(e, PlayerEvent::Ended { load, reason: EndReason::Refused(_), .. } if *load == refused)
    });
    rig.state("idle", |s| {
        s.idle && s.load.is_none() && s.position.is_none()
    });
    rig.player.shutdown();
}

#[test]
fn an_open_right_after_quit_is_not_ended_by_the_old_process() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let first = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: first }
    });
    // Back to back: the old process's own exit notice reaches the worker
    // after the new process has started, and must not be taken for it.
    rig.player.quit().unwrap();
    let next = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: next }
    });
    thread::sleep(Duration::from_secs(1));
    while let Ok(e) = rig.events.try_recv() {
        assert!(
            !matches!(e, PlayerEvent::Ended { load, .. } if load == next),
            "{e:?}"
        );
    }
    let s = rig.player.snapshot();
    assert!(s.running && s.loaded && s.load == Some(next), "{s:?}");
    rig.player.shutdown();
}

/// The play button follows mpv's `pause`: the end of a file pauses mpv
/// (`keep-open`), and the next episode, or one opened while paused,
/// plays, with the snapshot saying so.
#[test]
fn the_next_file_plays_and_says_so_after_the_end_or_a_pause() {
    let (Some(clips), Some(rig)) = (clips(), rig()) else {
        return;
    };
    let first = rig.player.open(mkv(&clips)).unwrap();
    rig.wait("file-loaded", |e| {
        *e == PlayerEvent::FileLoaded { load: first }
    });
    rig.player.control(seek(19.5)).unwrap();
    rig.wait("the end", |e| *e == PlayerEvent::EndReached { load: first });
    let s = rig.state("paused at the end", |s| s.eof && s.paused);
    assert_eq!(s.load, Some(first));
    for round in ["after the end", "after a pause"] {
        let next = rig.player.open(mkv(&clips)).unwrap();
        rig.wait("file-loaded", |e| {
            *e == PlayerEvent::FileLoaded { load: next }
        });
        let s = rig.state(round, |s| {
            s.load == Some(next) && s.position.is_some_and(|p| p.as_secs() >= 1.5)
        });
        assert!(!s.paused, "{round}: {s:?}");
        rig.player.control(Control::Pause).unwrap();
        rig.state("paused", |s| s.load == Some(next) && s.paused);
    }
    rig.player.shutdown();
}
