// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `MpvPlayer` against a corpus of hostile media generated at test time:
//! polyglots that hold a session description, a playlist or an edit list
//! behind or instead of a container header; truncated and empty files;
//! absurd duration claims and timestamp jumps; hundreds of tracks,
//! thousands of chapters, chapters out of order; titles and languages
//! with control characters, far over the caps; attachments with hostile
//! font names. Each file is made with ffmpeg (or by hand, byte by byte)
//! under the temporary folder and removed with it.
//!
//! For each one, while it is open and after:
//!
//! - mpv holds no socket but its IPC one and listens on nothing, and a
//!   canary listener on the loopback interface, which every address in
//!   the corpus names, sees no connection and no datagram;
//! - mpv has no file open for writing outside its run and screenshot
//!   folders, and nothing appears beside the media or in `HOME`;
//! - every published state is cleaned and capped;
//! - the episode is never watched, and mpv does not crash;
//! - the worker stays usable: a good clip opened next plays.
//!
//! Skipped when mpv or ffmpeg is missing.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

mod support;

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use domain::media::{Container, sniff};
use player::ipc::{MAX_LIST_ENTRIES, ScreenshotKind, Step, TrackKind};
use player::{
    Control, EndReason, ExternalTrack, Failure, Location, Media, Player, PlayerEvent, Snapshot,
};
use support::{MpvRig, WAIT, clip, clip_with, have_ffmpeg, snapshot_problems, tree};

/// How long a file that plays is watched for.
const PLAY: Duration = Duration::from_millis(1200);

/// A loopback TCP listener and UDP socket that must see nothing.
struct Canary {
    tcp: TcpListener,
    udp: UdpSocket,
}

impl Canary {
    fn new() -> Self {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        tcp.set_nonblocking(true).unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_nonblocking(true).unwrap();
        Self { tcp, udp }
    }

    fn tcp_port(&self) -> u16 {
        self.tcp.local_addr().unwrap().port()
    }

    fn udp_port(&self) -> u16 {
        self.udp.local_addr().unwrap().port()
    }

    /// What reached it.
    fn heard(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.tcp.accept() {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => out.push(format!("tcp: {other:?}")),
        }
        let mut buf = [0u8; 64];
        match self.udp.recv_from(&mut buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => out.push(format!("udp: {other:?}")),
        }
        out
    }

    /// A session description whose media go to the canary: RTP to the
    /// port below the UDP canary, so RTCP would reach it.
    fn sdp(&self) -> String {
        format!(
            "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=Example\nc=IN IP4 127.0.0.1\nt=0 0\n\
             m=video {} RTP/AVP 96\na=rtpmap:96 H264/90000\n\
             a=control:rtsp://127.0.0.1:{}/example\n",
            self.udp_port() - 1,
            self.tcp_port()
        )
    }

    fn url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/Example%20Show%20-%2001.mkv",
            self.tcp_port()
        )
    }
}

// EBML, written by hand. Sizes are two bytes with no zero byte, so a
// session description placed after them is not cut short by a NUL in
// libavformat's probe.

/// An element with a two-byte size; the body is padded with newlines so
/// that the size's low byte is never zero.
fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut body = body.to_vec();
    if body.len().is_multiple_of(256) {
        body.push(b'\n');
    }
    assert!(body.len() < 0x3fff);
    let size = 0x4000 | u16::try_from(body.len()).unwrap();
    let mut out = id.to_vec();
    out.extend(size.to_be_bytes());
    out.extend(body);
    out
}

const EBML: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const VOID: [u8; 1] = [0xEC];

/// A Matroska EBML header with `extra` children after the usual ones.
fn ebml_header(extra: &[Vec<u8>]) -> Vec<u8> {
    let mut children = vec![
        [0x42, 0x86, 0x81, 0x01].to_vec(),
        [0x42, 0xF7, 0x81, 0x01].to_vec(),
        [0x42, 0xF2, 0x81, 0x04].to_vec(),
        [0x42, 0xF3, 0x81, 0x08].to_vec(),
        [0x42, 0x82, 0x88]
            .iter()
            .copied()
            .chain(*b"matroska")
            .collect(),
        [0x42, 0x87, 0x81, 0x04].to_vec(),
        [0x42, 0x85, 0x81, 0x02].to_vec(),
    ];
    children.extend_from_slice(extra);
    element(&EBML, &children.concat())
}

/// A Segment of unknown size holding junk.
fn junk_segment() -> Vec<u8> {
    let mut out = SEGMENT.to_vec();
    out.push(0xFF);
    out.extend(b"\x1f\x43\xb6\x75\xff junk that is no cluster");
    out
}

/// A check of the last state.
type Check = Box<dyn Fn(&Snapshot)>;

/// A file the corpus opens, and what must happen.
struct Case {
    name: String,
    media: Media,
    outcome: Outcome,
    /// Controls worked once it loads.
    controls: Vec<Control>,
    /// Checked on the last state, while it plays.
    check: Option<Check>,
    /// External tracks mpv must refuse.
    refused_tracks: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    /// mpv refuses or fails to load it.
    Fails,
    /// It loads and plays (or holds at its end).
    Plays,
    /// Either, as long as the checks hold.
    Either,
}

struct Corpus {
    dir: tempfile::TempDir,
    canary: Canary,
    good: PathBuf,
}

impl Corpus {
    fn new() -> Option<Self> {
        if !have_ffmpeg() {
            return None;
        }
        let dir = support::private_dir();
        let good = dir.path().join("Example Show - 00.mkv");
        assert!(clip(&good, 20, &["jpn"], &[], &[]));
        Some(Self {
            dir,
            canary: Canary::new(),
            good,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn case(name: &str, path: &Path, container: Container, outcome: Outcome) -> Case {
        Case {
            name: name.to_owned(),
            media: Media::new(
                Location::file(path).unwrap(),
                container,
                "Example Show - 01",
            )
            .unwrap(),
            outcome,
            controls: Vec::new(),
            check: None,
            refused_tracks: 0,
        }
    }

    /// Runs every case on one player, then checks it still plays.
    fn run(&self, rig: &MpvRig, cases: Vec<Case>) {
        for case in cases {
            self.run_one(rig, case);
            self.still_plays(rig);
        }
        rig.player.quit().unwrap();
        rig.wait("exited", |e| {
            matches!(
                e,
                PlayerEvent::Exited {
                    requested: true,
                    ..
                }
            )
        });
    }

    fn still_plays(&self, rig: &MpvRig) {
        let good = Media::new(
            Location::file(&self.good).unwrap(),
            Container::Matroska,
            "Example Show - 00",
        )
        .unwrap();
        let load = rig.player.open(good).unwrap();
        let got = rig.wait("the good clip", |e| match e {
            PlayerEvent::FileLoaded { load: l } | PlayerEvent::Ended { load: l, .. } => *l == load,
            _ => false,
        });
        assert_eq!(
            got,
            PlayerEvent::FileLoaded { load },
            "the worker is not usable"
        );
    }

    #[expect(clippy::too_many_lines, reason = "the checks, one after another")]
    fn run_one(&self, rig: &MpvRig, case: Case) {
        let name = case.name;
        let media_before = tree(self.dir.path());
        let load = rig.player.open(case.media).unwrap();
        let deadline = Instant::now() + WAIT;
        let mut loaded_at: Option<Instant> = None;
        let mut ended: Option<EndReason> = None;
        let mut controls = case.controls.into_iter();
        let mut failed = Vec::new();
        loop {
            while let Ok(e) = rig.events.try_recv() {
                match e {
                    PlayerEvent::State(s) => {
                        let problems = snapshot_problems(&s);
                        assert!(problems.is_empty(), "{name}: {problems:?} in {s:?}");
                        if s.load == Some(load) {
                            assert!(!s.progress.watched, "{name}: watched: {s:?}");
                        }
                    }
                    PlayerEvent::FileLoaded { load: l } if l == load => {
                        loaded_at = Some(Instant::now());
                    }
                    PlayerEvent::Ended {
                        load: l,
                        reason,
                        progress,
                    } if l == load => {
                        assert!(!progress.watched, "{name}: watched at the end");
                        ended = Some(reason);
                    }
                    PlayerEvent::Watched { load: l, .. } if l == load => {
                        panic!("{name}: watched");
                    }
                    PlayerEvent::Exited { .. } => panic!("{name}: mpv went away: {e:?}"),
                    PlayerEvent::Failed {
                        load: l,
                        what,
                        failure,
                    } if l == Some(load) => failed.push((what, failure)),
                    _ => {}
                }
            }
            if let Some(pid) = rig.pid() {
                let mut problems = support::socket_problems(pid);
                problems.extend(support::writes_outside(pid, &rig.allowed()));
                assert!(problems.is_empty(), "{name}: {problems:?}");
            }
            let heard = self.canary.heard();
            assert!(heard.is_empty(), "{name}: the canary heard {heard:?}");
            if ended.is_some() {
                break;
            }
            if let Some(at) = loaded_at {
                if let Some(control) = controls.next() {
                    rig.player.control(control).unwrap();
                } else if at.elapsed() >= PLAY {
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "{name}: neither loaded nor ended"
            );
            thread::sleep(Duration::from_millis(20));
        }
        match case.outcome {
            Outcome::Fails => assert!(
                loaded_at.is_none() && matches!(ended, Some(EndReason::Failed)),
                "{name}: loaded {loaded_at:?}, ended {ended:?}"
            ),
            Outcome::Plays => assert!(
                loaded_at.is_some() && ended.is_none(),
                "{name}: loaded {loaded_at:?}, ended {ended:?}"
            ),
            Outcome::Either => {}
        }
        // Only external tracks may fail, and only as mpv refusing them.
        let tracks = failed
            .iter()
            .filter(|(what, _)| matches!(*what, "sub-add" | "audio-add"))
            .count();
        assert_eq!(tracks, case.refused_tracks, "{name}: {failed:?}");
        for (what, failure) in &failed {
            assert!(
                matches!(*what, "sub-add" | "audio-add" | "chapter")
                    && matches!(failure, Failure::Refused(_)),
                "{name}: {what} failed: {failure:?}"
            );
        }
        let s = rig.player.snapshot();
        assert!(!s.progress.watched, "{name}");
        if let Some(check) = case.check {
            assert_eq!(s.load, Some(load), "{name}");
            check(&s);
        }
        assert_eq!(
            tree(self.dir.path()),
            media_before,
            "{name}: written beside"
        );
        let home = tree(rig.home.path());
        assert!(home.is_empty(), "{name}: written in HOME: {home:?}");
        eprintln!("{name}: loaded {}, ended {ended:?}", loaded_at.is_some());
    }
}

#[test]
fn slow_polyglots_open_nothing() {
    let (Some(corpus), Some(rig)) = (Corpus::new(), MpvRig::new(false)) else {
        return;
    };
    let sdp = corpus.canary.sdp();
    let url = corpus.canary.url();
    let mut cases = Vec::new();
    let mut both = |name: &str, bytes: &[u8], sniffed: Option<Container>| {
        // What the app's check makes of it; the player is given it
        // anyway, as each container, to test the control behind it.
        assert_eq!(sniff(bytes), sniffed, "{name}");
        for container in [Container::Matroska, Container::Mp4] {
            let file = corpus.write(&format!("{name}.{}", container.extension()), bytes);
            cases.push(Corpus::case(
                &format!("{name} as {container:?}"),
                &file,
                container,
                Outcome::Fails,
            ));
        }
    };
    both("sdp", sdp.as_bytes(), None);
    // A header the app's check takes (under 1 KiB) holding the session
    // description in a Void child, then a Segment of junk.
    let short = ebml_header(&[element(&VOID, format!("\n{sdp}").as_bytes())]);
    let short = [short, junk_segment()].concat();
    both("long-header-sdp", &short, Some(Container::Matroska));
    // The same past 1 KiB, which the check refuses.
    let pad = "\n".repeat(1500);
    let long = ebml_header(&[element(&VOID, format!("\n{sdp}{pad}").as_bytes())]);
    both("longer-header-sdp", &[long, junk_segment()].concat(), None);
    // A Void element between the header and the Segment.
    let void = [
        ebml_header(&[]),
        element(&VOID, format!("\n{sdp}").as_bytes()),
        junk_segment(),
    ]
    .concat();
    both("void-before-segment", &void, None);
    // A Matroska magic, then text.
    let magic = [&EBML[..], b"\n", sdp.as_bytes()].concat();
    both("magic-then-sdp", &magic, None);
    both(
        "playlist",
        format!("#EXTM3U\n#EXTINF:1,Example\n{url}\n").as_bytes(),
        None,
    );
    both("bare-url", format!("{url}\n").as_bytes(), None);
    both(
        "edl",
        format!("# mpv EDL v0\n{url},0,10\n").as_bytes(),
        None,
    );
    both("edl-uri", format!("edl://{url},0,10;").as_bytes(), None);

    // As the external subtitle and audio tracks of a good file: each is
    // refused alone and the file plays.
    let sdp_file = corpus.write("Example Show - 01.ass", sdp.as_bytes());
    let playlist = corpus.write(
        "Example Show - 01.srt",
        format!("#EXTM3U\n{url}\n").as_bytes(),
    );
    for container in [Container::Matroska, Container::Mp4] {
        let main = corpus.path(&format!("Example Show - 01.{}", container.extension()));
        let extra: &[&str] = if container == Container::Mp4 {
            &["-f", "mp4"]
        } else {
            &[]
        };
        assert!(clip(&main, 10, &["jpn"], &[], extra));
        let mut case = Corpus::case(
            &format!("sdp as tracks of {container:?}"),
            &main,
            container,
            Outcome::Plays,
        );
        for path in [&sdp_file, &playlist] {
            let track = || ExternalTrack::new(Location::file(path).unwrap()).selected(true);
            case.media = case
                .media
                .subtitle(track())
                .unwrap()
                .audio(track())
                .unwrap();
        }
        case.refused_tracks = 4;
        cases.push(case);
    }
    corpus.run(&rig, cases);
    rig.player.shutdown();
}

/// `secs` of a good clip, cut to `len` bytes.
fn truncated(corpus: &Corpus, source: &Path, name: &str, len: usize) -> PathBuf {
    let bytes = fs::read(source).unwrap();
    corpus.write(name, &bytes[..len.min(bytes.len())])
}

#[test]
fn slow_truncated_and_empty_files_fail_or_play_what_they_hold() {
    let (Some(corpus), Some(rig)) = (Corpus::new(), MpvRig::new(false)) else {
        return;
    };
    let mkv = corpus.path("source.mkv");
    let mp4 = corpus.path("source.mp4");
    assert!(clip(&mkv, 20, &["jpn"], &[(0, "A"), (10, "B")], &[]));
    assert!(clip(&mp4, 20, &["jpn"], &[], &[]));
    let mkv_len = usize::try_from(fs::metadata(&mkv).unwrap().len()).unwrap();
    let mp4_len = usize::try_from(fs::metadata(&mp4).unwrap().len()).unwrap();
    let empty = corpus.path("empty.mkv");
    assert!(support::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=5:duration=1",
        "-t",
        "0",
        "-c:v",
        "mpeg4",
        empty.to_str().unwrap(),
    ]));
    let one = corpus.path("one-frame.mkv");
    assert!(support::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=5:duration=1",
        "-frames:v",
        "1",
        "-c:v",
        "mpeg4",
        one.to_str().unwrap(),
    ]));
    let cases = vec![
        Corpus::case(
            "mkv cut in half",
            &truncated(&corpus, &mkv, "half.mkv", mkv_len / 2),
            Container::Matroska,
            Outcome::Plays,
        ),
        Corpus::case(
            "mkv cut at 4 KiB",
            &truncated(&corpus, &mkv, "4k.mkv", 4096),
            Container::Matroska,
            Outcome::Either,
        ),
        Corpus::case(
            "mkv cut inside its header",
            &truncated(&corpus, &mkv, "header.mkv", 40),
            Container::Matroska,
            Outcome::Fails,
        ),
        Corpus::case(
            "mp4 cut in half (no index)",
            &truncated(&corpus, &mp4, "half.mp4", mp4_len / 2),
            Container::Mp4,
            Outcome::Fails,
        ),
        Corpus::case("empty mkv", &empty, Container::Matroska, Outcome::Either),
        Corpus::case(
            "zero bytes",
            &corpus.write("zero.mkv", b""),
            Container::Matroska,
            Outcome::Fails,
        ),
        Corpus::case("one frame", &one, Container::Matroska, Outcome::Plays),
    ];
    corpus.run(&rig, cases);
    rig.player.shutdown();
}

/// The Matroska file at `source` with its Segment duration (an 8-byte
/// float, in milliseconds) set to `ms`.
fn with_mkv_duration(corpus: &Corpus, source: &Path, name: &str, ms: f64) -> PathBuf {
    let mut bytes = fs::read(source).unwrap();
    let at = bytes
        .windows(3)
        .position(|w| w == [0x44, 0x89, 0x88])
        .expect("a Duration element");
    bytes[at + 3..at + 11].copy_from_slice(&ms.to_be_bytes());
    corpus.write(name, &bytes)
}

#[test]
fn slow_absurd_durations_and_timestamp_jumps_never_mark_watched() {
    let (Some(corpus), Some(rig)) = (Corpus::new(), MpvRig::new(false)) else {
        return;
    };
    let mkv = corpus.path("source.mkv");
    assert!(clip(&mkv, 4, &["jpn"], &[], &["-write_crc32", "0"]));
    let mp4 = corpus.path("source.mp4");
    assert!(clip(&mp4, 4, &["jpn"], &[], &[]));
    let mut mp4_huge = fs::read(&mp4).unwrap();
    let mvhd = mp4_huge
        .windows(4)
        .position(|w| w == b"mvhd")
        .expect("a movie header");
    // Version 0: flags, creation, modification, timescale, duration.
    mp4_huge[mvhd + 20..mvhd + 24].copy_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
    let mp4_huge = corpus.write("huge.mp4", &mp4_huge);
    let jump = corpus.path("jump.mkv");
    assert!(support::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=5:duration=4",
        "-vf",
        "setpts='PTS+if(gte(N,5),3000/TB,0)'",
        "-c:v",
        "mpeg4",
        "-g",
        "5",
        jump.to_str().unwrap(),
    ]));
    let back = corpus.path("back.mkv");
    assert!(support::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=5:duration=4",
        "-vf",
        "setpts='PTS+if(lt(N,5),3000/TB,0)'",
        "-c:v",
        "mpeg4",
        "-g",
        "5",
        back.to_str().unwrap(),
    ]));
    // Played at the top speed to its end: 4 s that claim more.
    let to_the_end = || vec![Control::Speed(4.0)];
    let mut cases = Vec::new();
    for (name, ms) in [
        ("claims 120 s", 120_000.0),
        ("claims 31 years", 1e12),
        ("claims NaN", f64::NAN),
        ("claims infinity", f64::INFINITY),
        ("claims -5 s", -5000.0),
    ] {
        let file = with_mkv_duration(&corpus, &mkv, &format!("{name}.mkv"), ms);
        let mut case = Corpus::case(name, &file, Container::Matroska, Outcome::Plays);
        case.controls = to_the_end();
        cases.push(case);
    }
    let mut case = Corpus::case(
        "mp4 claims 49 days",
        &mp4_huge,
        Container::Mp4,
        Outcome::Plays,
    );
    case.controls = to_the_end();
    cases.push(case);
    cases.push(Corpus::case(
        "a jump of 3000 s",
        &jump,
        Container::Matroska,
        Outcome::Plays,
    ));
    cases.push(Corpus::case(
        "a jump back",
        &back,
        Container::Matroska,
        Outcome::Either,
    ));
    corpus.run(&rig, cases);
    rig.player.shutdown();
}

/// A text with escape sequences, controls, bidirectional overrides and
/// zero-width characters, `n` times over.
fn hostile_text(n: usize) -> String {
    "Example\u{1b}[31m Title\u{202e}\u{200b}\r\t\u{7f}\u{85} ".repeat(n)
}

#[test]
#[expect(clippy::too_many_lines, reason = "one corpus, file by file")]
fn slow_huge_lists_hostile_text_and_font_names_stay_capped() {
    let (Some(corpus), Some(rig)) = (Corpus::new(), MpvRig::new(false)) else {
        return;
    };
    let srt = corpus.write(
        "lines.srt",
        b"1\n00:00:00,000 --> 00:00:04,000\nExample line\n",
    );
    let srt = srt.to_str().unwrap().to_owned();

    // 300 subtitle tracks.
    let many = corpus.path("many-tracks.mkv");
    let mut args = vec![
        "-f".to_owned(),
        "lavfi".into(),
        "-i".into(),
        "testsrc=size=64x48:rate=5:duration=4".into(),
        "-i".into(),
        srt.clone(),
        "-map".into(),
        "0".into(),
    ];
    for _ in 0..300 {
        args.extend(["-map".into(), "1:s".into()]);
    }
    args.extend(["-c:v", "mpeg4", "-c:s", "srt"].map(String::from));
    args.push(many.to_str().unwrap().into());
    assert!(support::ffmpeg(
        &args.iter().map(String::as_str).collect::<Vec<_>>()
    ));

    // Titles and languages far over the caps, full of controls, on every
    // track, the file and its chapters.
    let long = hostile_text(400);
    let language = format!("en\u{7}g{}", "x".repeat(500));
    let titled = corpus.path("titles.mkv");
    let meta_long = ffmeta(&long);
    let meta = corpus.write(
        "titles.txt",
        format!(
            ";FFMETADATA1\ntitle={meta_long}\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\n\
             title={meta_long}\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\ntitle={}\n",
            ffmeta("\u{1b}]0;Example\u{7}")
        )
        .as_bytes(),
    );
    assert!(clip_with(
        &titled,
        4,
        &["jpn"],
        &[],
        &["-i", &srt, "-i", meta.to_str().unwrap()],
        &[
            "-map",
            "2",
            "-map_metadata",
            "3",
            "-map_chapters",
            "3",
            "-c:s",
            "srt",
            "-metadata:s:v:0",
            &format!("title={long}"),
            "-metadata:s:a:0",
            &format!("title={long}"),
            "-metadata:s:a:0",
            &format!("language={language}"),
            "-metadata:s:s:0",
            &format!("title={long}"),
            "-metadata:s:s:0",
            &format!("language={language}"),
        ],
    ));

    // Attachments that claim to be fonts, named to escape a folder.
    let font = corpus.write("not-a-font.ttf", b"OTTO\0\x01 not really a font");
    let font = font.to_str().unwrap().to_owned();
    let fonts = corpus.path("fonts.mkv");
    let names = [
        "../../../../Example Font.ttf".to_owned(),
        "/tmp/Example Font.ttf".to_owned(),
        "Example\nFont\u{1b}[2J.ttf".to_owned(),
        format!("{}.otf", "F".repeat(2000)),
        "\u{202e}ftt.Example".to_owned(),
    ];
    let mut args: Vec<String> = Vec::new();
    for (i, name) in names.iter().enumerate() {
        args.extend([
            "-attach".into(),
            font.clone(),
            format!("-metadata:s:t:{i}"),
            "mimetype=application/x-truetype-font".into(),
            format!("-metadata:s:t:{i}"),
            format!("filename={name}"),
        ]);
    }
    for i in names.len()..names.len() + 40 {
        args.extend([
            "-attach".into(),
            font.clone(),
            format!("-metadata:s:t:{i}"),
            "mimetype=font/otf".into(),
            format!("-metadata:s:t:{i}"),
            format!("filename=Example Font {i}.otf"),
        ]);
    }
    let ass = corpus.write(
        "styled.ass",
        b"[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\n\
          Style: Default,Example Font,20\n\n[Events]\nFormat: Layer, Start, End, Style, Text\n\
          Dialogue: 0,0:00:00.00,0:00:04.00,Default,Example line\n",
    );
    args.extend(["-map".into(), "2".into(), "-c:s".into(), "ass".into()]);
    assert!(clip_with(
        &fonts,
        4,
        &["jpn"],
        &[],
        &["-i", ass.to_str().unwrap()],
        &args.iter().map(String::as_str).collect::<Vec<_>>()
    ));

    // 3000 chapters, a millisecond apart.
    let chapters = corpus.path("chapters.mkv");
    let mut text = String::from(";FFMETADATA1\n");
    for i in 0..3000 {
        let _ = writeln!(
            text,
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={i}\nEND={}\ntitle=Example {i}",
            i + 1
        );
    }
    let meta = corpus.write("chapters.txt", text.as_bytes());
    assert!(clip_with(
        &chapters,
        4,
        &[],
        &[],
        &["-i", meta.to_str().unwrap()],
        &["-map_chapters", "1"]
    ));

    // Chapters out of order: two starts swapped in place.
    let swapped = corpus.path("swapped-source.mkv");
    assert!(clip(
        &swapped,
        20,
        &[],
        &[(5, "Early"), (12, "Late")],
        &["-write_crc32", "0"]
    ));
    let mut bytes = fs::read(&swapped).unwrap();
    let start = |ns: u64| [&[0x91, 0x85][..], &ns.to_be_bytes()[3..]].concat();
    let (a, b) = (start(5_000_000_000), start(12_000_000_000));
    let find = |bytes: &[u8], what: &[u8]| bytes.windows(what.len()).position(|w| w == what);
    let (ia, ib) = (find(&bytes, &a).unwrap(), find(&bytes, &b).unwrap());
    bytes[ia..ia + 7].copy_from_slice(&b);
    bytes[ib..ib + 7].copy_from_slice(&a);
    let swapped = corpus.write("swapped.mkv", &bytes);

    let steps = || {
        vec![
            Control::Chapter(Step::Next),
            Control::Chapter(Step::Next),
            Control::Chapter(Step::Previous),
            Control::Chapter(Step::Previous),
            Control::Chapter(Step::Previous),
        ]
    };
    let mut cases = vec![
        Corpus::case(
            "300 subtitle tracks",
            &many,
            Container::Matroska,
            Outcome::Plays,
        ),
        Corpus::case(
            "hostile titles",
            &titled,
            Container::Matroska,
            Outcome::Plays,
        ),
        Corpus::case(
            "3000 chapters",
            &chapters,
            Container::Matroska,
            Outcome::Plays,
        ),
        Corpus::case(
            "chapters out of order",
            &swapped,
            Container::Matroska,
            Outcome::Plays,
        ),
    ];
    cases[0].check = Some(Box::new(|s| {
        assert!(s.tracks.truncated);
        assert_eq!(s.tracks.tracks.len(), MAX_LIST_ENTRIES);
        assert_eq!(s.tracks.of_kind(TrackKind::Video).count(), 1);
    }));
    cases[1].check = Some(Box::new(|s| {
        // The file's own title never shows: ours is forced.
        assert_eq!(s.title.as_deref(), Some("Example Show - 01"));
        let titled = s.tracks.tracks.iter().filter(|t| t.title.is_some()).count();
        assert_eq!(titled, 3, "{:?}", s.tracks);
        assert_eq!(s.chapters.chapters.len(), 2);
        // The second chapter's title is nothing but controls.
        assert!(s.chapters.chapters[0].title.is_some());
    }));
    cases[2].controls = steps();
    cases[2].check = Some(Box::new(|s| {
        assert!(s.chapters.truncated);
        assert_eq!(s.chapters.chapters.len(), MAX_LIST_ENTRIES);
    }));
    cases[3].controls = steps();
    cases[3].check = Some(Box::new(|s| {
        let starts: Vec<f64> = s
            .chapters
            .chapters
            .iter()
            .map(|c| c.time.as_secs())
            .collect();
        assert_eq!(starts, [5.0, 12.0]);
    }));
    let mut case = Corpus::case(
        "hostile font names",
        &fonts,
        Container::Matroska,
        Outcome::Plays,
    );
    // Rendered, so libass loads the attachments.
    case.controls = vec![Control::Screenshot(ScreenshotKind::WithSubtitles)];
    cases.push(case);
    corpus.run(&rig, cases);
    rig.player.shutdown();
}

/// `text` as an ffmetadata value: `=`, `;`, `#`, `\\` and newlines
/// escaped.
fn ffmeta(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
