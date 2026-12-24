// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The codec against the installed mpv, with no window and no sound
//! (`--vo=null --ao=null`), over a socket in a private temporary folder.
//! Skipped when mpv is not installed.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command as Process, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use player::ipc::{
    AddFlag, Client, Command, Demuxers, EndReason, Ended, Event, FileOptions, LoadMode, MediaTime,
    MediaTitle, OptionName, Property, PropertyValue, Scalar, SeekPrecision, SeekTarget, Setting,
    Target, TrackKind, connect,
};

const WAIT: Duration = Duration::from_secs(3);

struct Mpv(Child);

impl Drop for Mpv {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One second of 8 kHz mono 16-bit silence.
fn write_wav(path: &Path) {
    let samples: u32 = 8000;
    let data = samples * 2;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&8000u32.to_le_bytes());
    out.extend_from_slice(&16000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.resize(out.len() + data as usize, 0);
    std::fs::write(path, out).unwrap();
}

fn wait_for(events: &mpsc::Receiver<Event>, what: &str, want: impl Fn(&Event) -> bool) -> Event {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(left) {
            Ok(event) if want(&event) => return event,
            Ok(_) => {}
            Err(e) => panic!("no {what}: {e}"),
        }
    }
}

fn get(client: &Client, property: Property) -> PropertyValue {
    client.get(property, WAIT).unwrap()
}

struct Session {
    mpv: Mpv,
    client: Client,
    events: mpsc::Receiver<Event>,
    reader: thread::JoinHandle<Ended>,
}

/// Starts mpv idle and connects, or `None` when mpv is not installed.
fn start(dir: &Path) -> Option<Session> {
    let installed = Process::new("mpv")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if !installed {
        return None;
    }
    let socket = dir.join("ipc.sock");
    let child = Process::new("mpv")
        .args([
            "--idle=yes",
            "--no-config",
            "--vo=null",
            "--ao=null",
            "--no-terminal",
            "--ytdl=no",
            "--load-scripts=no",
        ])
        .arg(format!("--input-ipc-server={}", socket.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mpv = Mpv(child);

    let deadline = Instant::now() + WAIT;
    let stream = loop {
        match UnixStream::connect(&socket) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("mpv's socket did not open: {e}"),
        }
    };
    stream.set_write_timeout(Some(WAIT)).unwrap();
    let (client, event_loop) = connect(stream.try_clone().unwrap(), stream);
    let (tx, events) = mpsc::channel();
    let reader = thread::spawn(move || {
        event_loop.run(|e| {
            let _ = tx.send(e);
        })
    });
    Some(Session {
        mpv,
        client,
        events,
        reader,
    })
}

/// Loads a generated file, adds subtitles, and reads the result back.
fn load_and_inspect(client: &Client, events: &mpsc::Receiver<Event>, dir: &Path) {
    let media = dir.join("Example Show - 01.wav");
    write_wav(&media);
    let subs = dir.join("Example Show - 01.srt");
    std::fs::write(&subs, "1\n00:00:00,000 --> 00:00:00,900\nExample line\n").unwrap();

    client
        .run(
            &Command::LoadFile {
                target: Target::file(&media).unwrap(),
                mode: LoadMode::Replace,
                options: FileOptions {
                    demuxers: Demuxers::default(),
                    ..FileOptions::new(MediaTitle::new("Example Show").unwrap())
                },
            },
            WAIT,
        )
        .unwrap();
    wait_for(events, "start-file", |e| {
        matches!(e, Event::StartFile { entry: Some(_) })
    });
    wait_for(events, "file-loaded", |e| *e == Event::FileLoaded);
    client
        .run(&Command::Set(Setting::Pause(true)), WAIT)
        .unwrap();

    let PropertyValue::Time(duration) = get(client, Property::Duration) else {
        panic!("no duration");
    };
    assert!((duration.as_secs() - 1.0).abs() < 0.05, "{duration:?}");

    client
        .run(
            &Command::SubAdd {
                target: Target::file(&subs).unwrap(),
                flag: AddFlag::Select,
                title: Some("Example\nsubs".into()),
                lang: Some("en".into()),
            },
            WAIT,
        )
        .unwrap();
    let PropertyValue::Tracks(tracks) = get(client, Property::TrackList) else {
        panic!("no track list");
    };
    let audio = tracks.selected(TrackKind::Audio).expect("an audio track");
    assert!(!audio.external);
    let sub = tracks
        .selected(TrackKind::Sub)
        .expect("the added subtitles");
    assert!(sub.external);
    assert_eq!(sub.title.as_deref(), Some("Example subs"));
    assert_eq!(sub.lang.as_deref(), Some("en"));
}

#[test]
fn real_mpv_speaks_the_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let Some(session) = start(dir.path()) else {
        eprintln!("mpv is not installed; skipped");
        return;
    };
    let Session {
        mut mpv,
        client,
        events,
        reader,
    } = session;

    assert_eq!(
        get(&client, Property::IdleActive),
        PropertyValue::Flag(true)
    );
    assert_eq!(
        get(&client, Property::Option(OptionName::new("options/ytdl"))),
        PropertyValue::Scalar(Scalar::Bool(false))
    );
    let (time_pos, ticket) = client.observe(Property::TimePos).unwrap();
    ticket.wait(WAIT).unwrap();

    load_and_inspect(&client, &events, dir.path());

    // A number argument, a flag string, and the restart after it.
    client
        .run(
            &Command::Seek {
                to: SeekTarget::Absolute(MediaTime::from_secs(0.5).unwrap()),
                precision: SeekPrecision::Exact,
            },
            WAIT,
        )
        .unwrap();
    wait_for(&events, "playback-restart", |e| {
        *e == Event::PlaybackRestart
    });
    wait_for(&events, "time-pos near 0.5", |e| match e {
        Event::PropertyChange {
            observer,
            value: Some(PropertyValue::Time(t)),
            ..
        } => *observer == time_pos && (t.as_secs() - 0.5).abs() < 0.05,
        _ => false,
    });

    // Not media: mpv fails to load it.
    let broken = dir.path().join("Example Show - 02.mkv");
    std::fs::write(&broken, [0u8; 512]).unwrap();
    client
        .run(
            &Command::LoadFile {
                target: Target::file(&broken).unwrap(),
                mode: LoadMode::Replace,
                options: FileOptions {
                    demuxers: Demuxers::default(),
                    ..FileOptions::new(MediaTitle::new("Example Show").unwrap())
                },
            },
            WAIT,
        )
        .unwrap();
    wait_for(&events, "end-file with an error", |e| {
        matches!(
            e,
            Event::EndFile {
                reason: EndReason::Error,
                ..
            }
        )
    });

    assert!(matches!(
        client.get(
            Property::Option(OptionName::new("options/no-such-option")),
            WAIT
        ),
        Err(player::ipc::Error::Mpv(_))
    ));

    // The reply may lose the race with mpv closing the socket.
    let _ = client.run(&Command::Quit(None), WAIT);
    let ended = reader.join().unwrap();
    assert!(client.is_closed());
    let stats = ended.stats;
    assert_eq!(
        (stats.malformed, stats.oversized, stats.rejected),
        (0, 0, 0),
        "{stats:?}"
    );
    let exit = mpv.0.wait().unwrap();
    assert!(exit.success(), "{exit}");
}
