// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The codec against scripted mpv peers, in memory.

use std::io::{self, Cursor, Write};
#[cfg(unix)]
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::thread;
use std::time::Duration;

use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;

const WAIT: Duration = Duration::from_secs(5);

/// A writer the test can read back.
#[derive(Clone, Default)]
struct Sent(Arc<Mutex<Vec<u8>>>);

impl Write for Sent {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sent {
    fn requests(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.is_empty() || text.ends_with('\n'));
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

/// The arguments of the one request `command` encodes to.
#[cfg(unix)]
fn encode(command: &Command) -> Value {
    let sent = Sent::default();
    let (client, _loop) = connect(io::empty(), sent.clone());
    let ticket = client.send(command).unwrap();
    let requests = sent.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["request_id"], json!(ticket.request_id()));
    requests[0]["command"].clone()
}

/// Feeds `input` to a fresh loop and collects its events and its end.
fn read_all(client_setup: impl FnOnce(&Client), input: &str) -> (Vec<Event>, Ended) {
    let (client, event_loop) = connect(Cursor::new(input.as_bytes().to_vec()), io::sink());
    client_setup(&client);
    let mut events = Vec::new();
    let ended = event_loop.run(|e| events.push(e));
    (events, ended)
}

fn events_of(input: &str) -> (Vec<Event>, Stats) {
    let (events, ended) = read_all(|_| {}, input);
    (events, ended.stats)
}

/// Sends `get_property` for `property` as request 1, feeds `reply` as
/// the answer to it, and returns the outcome.
fn get_with_reply(property: Property, data: &str) -> Result<Option<PropertyValue>, Error> {
    let input = format!("{{\"request_id\":1,\"error\":\"success\",\"data\":{data}}}\n");
    let (client, event_loop) = connect(Cursor::new(input.into_bytes()), io::sink());
    let ticket = client.send(&Command::Get(property)).unwrap();
    assert_eq!(ticket.request_id(), 1);
    let _ = event_loop.run(|_| {});
    ticket.wait(WAIT)
}

fn value_of(property: Property, data: &str) -> Option<PropertyValue> {
    match get_with_reply(property, data) {
        Ok(v) => v,
        Err(Error::Rejected) => None,
        Err(e) => panic!("unexpected {e:?}"),
    }
}

fn tracks_of(data: &str) -> TrackList {
    match value_of(Property::TrackList, data) {
        Some(PropertyValue::Tracks(t)) => t,
        other => panic!("not a track list: {other:?}"),
    }
}

fn shown(s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && !s
            .chars()
            .any(|c| c.is_control() || domain::text::is_invisible(c))
}

// Framing.

#[test]
fn lines_are_split_and_capped() {
    let input = b"one\n\nabcdefghij\n12345678\ntwo\nlast".to_vec();
    let mut r = LineReader::with_max(Cursor::new(input), 8);
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"one")));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"")));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::TooLong));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"12345678")));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"two")));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"last")));
    assert_eq!(r.next_frame().unwrap(), None);
    assert_eq!(r.next_frame().unwrap(), None);
}

#[test]
fn an_unterminated_long_line_ends_as_too_long() {
    let mut r = LineReader::with_max(Cursor::new(vec![b'x'; 100]), 8);
    assert_eq!(r.next_frame().unwrap(), Some(Frame::TooLong));
    assert_eq!(r.next_frame().unwrap(), None);
}

/// A reader that hands out one byte at a time, so lines cross many
/// buffer fills.
struct Trickle(Cursor<Vec<u8>>);

impl io::Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(1);
        self.0.read(&mut buf[..n])
    }
}

#[test]
fn lines_split_across_reads_are_whole() {
    let input = b"abc\nabcdefghijk\nxyz\n".to_vec();
    let mut r = LineReader::with_max(Trickle(Cursor::new(input)), 8);
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"abc")));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::TooLong));
    assert_eq!(r.next_frame().unwrap(), Some(Frame::Line(b"xyz")));
    assert_eq!(r.next_frame().unwrap(), None);
}

#[test]
fn a_huge_line_is_skipped_and_the_next_one_read() {
    let mut input = vec![b'{'; MAX_LINE_BYTES + 1];
    input.extend_from_slice(b"\n{\"event\":\"seek\"}\n");
    let (events, ended) = read_all(|_| {}, std::str::from_utf8(&input).unwrap());
    assert_eq!(events, [Event::Seek]);
    assert_eq!(ended.stats.oversized, 1);
    assert_eq!(ended.stats.lines, 2);
    assert!(matches!(ended.cause, EndCause::Eof));
}

#[test]
fn a_line_at_the_cap_is_read() {
    let event = "{\"event\":\"seek\"}";
    let line = format!("{event}{}\n", " ".repeat(MAX_LINE_BYTES - event.len()));
    let (events, stats) = events_of(&line);
    assert_eq!(events, [Event::Seek]);
    assert_eq!(stats.oversized, 0);
}

// Commands.

fn title(t: &str) -> MediaTitle {
    MediaTitle::new(t).unwrap()
}

// The paths checked are Unix paths; `windows_paths_are_on_a_drive` is the
// Windows side.
#[cfg(unix)]
#[test]
#[expect(clippy::too_many_lines, reason = "one case per command, in one table")]
fn commands_are_arrays_of_typed_arguments() {
    let file = Target::file_path(Path::new("/media/Example Show/01, part 1.mkv")).unwrap();
    let url = Target::loopback("http://127.0.0.1:41234/stream/abc?t=x%20y").unwrap();
    let id = TrackId::new(3).unwrap();
    let cases = [
        (
            Command::LoadFile {
                target: file.clone(),
                mode: LoadMode::Replace,
                options: FileOptions::new(title("Example Show - 01")),
            },
            json!([
                "loadfile",
                "/media/Example Show/01, part 1.mkv",
                "replace",
                -1,
                "force-media-title=%17%Example Show - 01"
            ]),
        ),
        (
            Command::LoadFile {
                target: file.clone(),
                mode: LoadMode::Replace,
                options: FileOptions {
                    demuxers: Demuxers::MATROSKA,
                    start: Some(MediaTime::from_secs(61.25).unwrap()),
                    hr_seek: Some(HrSeek::No),
                    ..FileOptions::new(title("A, b=c [d] \"e\" %3% é"))
                },
            },
            json!([
                "loadfile",
                "/media/Example Show/01, part 1.mkv",
                "replace",
                -1,
                "demuxer=mkv,sub-demuxer=lavf,audio-demuxer=lavf,\
                 force-media-title=%21%A, b=c [d] \"e\" %3% é,start=61.250,hr-seek=no"
            ]),
        ),
        (
            Command::LoadFile {
                target: file.clone(),
                mode: LoadMode::Append,
                options: FileOptions {
                    demuxers: Demuxers {
                        main: Some(Demuxer::Lavf),
                        sub: None,
                        audio: Some(Demuxer::Mkv),
                    },
                    ..FileOptions::new(title("x"))
                },
            },
            json!([
                "loadfile",
                "/media/Example Show/01, part 1.mkv",
                "append",
                -1,
                "demuxer=lavf,audio-demuxer=mkv,force-media-title=%1%x"
            ]),
        ),
        (
            Command::LoadFile {
                target: url,
                mode: LoadMode::AppendPlay,
                options: FileOptions {
                    demuxers: Demuxers::for_container(domain::media::Container::Mp4),
                    ..FileOptions::new(title("Example Show - 02"))
                },
            },
            json!([
                "loadfile",
                "http://127.0.0.1:41234/stream/abc?t=x%20y",
                "append+play",
                -1,
                "demuxer=lavf,sub-demuxer=lavf,audio-demuxer=lavf,force-media-title=%17%Example Show - 02"
            ]),
        ),
        (
            Command::ChapterStep(Step::Next),
            json!(["add", "chapter", 1]),
        ),
        (
            Command::ChapterStep(Step::Previous),
            json!(["add", "chapter", -1]),
        ),
        (Command::FrameStep(Step::Next), json!(["frame-step"])),
        (
            Command::FrameStep(Step::Previous),
            json!(["frame-back-step"]),
        ),
        (
            Command::Screenshot(ScreenshotKind::WithSubtitles),
            json!(["screenshot", "subtitles"]),
        ),
        (
            Command::Screenshot(ScreenshotKind::Window),
            json!(["screenshot", "window"]),
        ),
        (
            Command::Set(Setting::SubVisibility(false)),
            json!(["set_property", "sub-visibility", false]),
        ),
        (
            Command::Set(Setting::SubDelay(-1.5)),
            json!(["set_property", "sub-delay", -1.5]),
        ),
        (
            Command::Set(Setting::WindowScale(0.5)),
            json!(["set_property", "window-scale", 0.5]),
        ),
        (
            Command::Seek {
                to: SeekTarget::Absolute(MediaTime::from_secs(90.5).unwrap()),
                precision: SeekPrecision::Exact,
            },
            json!(["seek", 90.5, "absolute+exact"]),
        ),
        (
            Command::Seek {
                to: SeekTarget::Relative(-10.0),
                precision: SeekPrecision::Default,
            },
            json!(["seek", -10.0, "relative"]),
        ),
        (
            Command::Seek {
                to: SeekTarget::Percent(50.0),
                precision: SeekPrecision::Keyframes,
            },
            json!(["seek", 50.0, "absolute-percent+keyframes"]),
        ),
        (
            Command::Set(Setting::Pause(true)),
            json!(["set_property", "pause", true]),
        ),
        (
            Command::Set(Setting::Sid(TrackSelection::Off)),
            json!(["set_property", "sid", "no"]),
        ),
        (
            Command::Set(Setting::Aid(TrackSelection::Id(id))),
            json!(["set_property", "aid", 3]),
        ),
        (
            Command::Set(Setting::ForceMediaTitle(
                "Example\nShow\u{200b} - 01".into(),
            )),
            json!(["set_property", "force-media-title", "Example Show - 01"]),
        ),
        (
            Command::Set(Setting::HrSeek(HrSeek::Yes)),
            json!(["set_property", "hr-seek", "yes"]),
        ),
        (
            Command::Get(Property::TrackList),
            json!(["get_property", "track-list"]),
        ),
        (
            Command::Get(Property::Option(OptionName::new("options/load-scripts"))),
            json!(["get_property", "options/load-scripts"]),
        ),
        (
            Command::Cycle {
                property: Cyclable::Sub,
                direction: Direction::Down,
            },
            json!(["cycle", "sub", "down"]),
        ),
        (
            Command::SubAdd {
                target: file.clone(),
                flag: AddFlag::Auto,
                title: None,
                lang: Some("en".into()),
            },
            json!([
                "sub-add",
                "/media/Example Show/01, part 1.mkv",
                "auto",
                "",
                "en"
            ]),
        ),
        (
            Command::AudioAdd {
                target: file,
                flag: AddFlag::Cached,
                title: Some("Commentary".into()),
                lang: None,
            },
            json!([
                "audio-add",
                "/media/Example Show/01, part 1.mkv",
                "cached",
                "Commentary"
            ]),
        ),
        (Command::SubRemove(id), json!(["sub-remove", 3])),
        (Command::Stop, json!(["stop"])),
        (Command::Quit(None), json!(["quit"])),
        (Command::Quit(Some(4)), json!(["quit", 4])),
    ];
    for (command, expected) in cases {
        assert_eq!(encode(&command), expected, "{}", command.name());
    }
}

// The paths checked are Unix paths; `windows_paths_are_on_a_drive` is the
// Windows side.
#[cfg(unix)]
#[test]
fn request_lines_hold_one_newline_at_the_end() {
    let sent = Sent::default();
    let (client, _loop) = connect(io::empty(), sent.clone());
    let target = Target::file_path(Path::new("/media/a\u{2028}b.mkv")).unwrap();
    client
        .send(&Command::SubAdd {
            target,
            flag: AddFlag::Select,
            title: Some("line\nbreak\r\u{1b}[31m".into()),
            lang: None,
        })
        .unwrap();
    let bytes = sent.0.lock().unwrap().clone();
    assert_eq!(bytes.split(|&b| b == b'\n').count(), 2);
    assert_eq!(bytes.last(), Some(&b'\n'));
    let sent_title = &sent.requests()[0]["command"][3];
    assert_eq!(sent_title, &json!("line break [31m"));
}

#[test]
fn out_of_range_arguments_are_refused_before_sending() {
    let sent = Sent::default();
    let (client, _loop) = connect(io::empty(), sent.clone());
    let bad = [
        Command::Seek {
            to: SeekTarget::Relative(f64::NAN),
            precision: SeekPrecision::Default,
        },
        Command::Seek {
            to: SeekTarget::Relative(MAX_MEDIA_SECONDS),
            precision: SeekPrecision::Default,
        },
        Command::Seek {
            to: SeekTarget::Percent(100.5),
            precision: SeekPrecision::Default,
        },
        Command::Set(Setting::Volume(-1.0)),
        Command::Set(Setting::Volume(f64::INFINITY)),
        Command::Set(Setting::Speed(0.0)),
        Command::Set(Setting::Speed(f64::NAN)),
        Command::Set(Setting::SubDelay(600.5)),
        Command::Set(Setting::SubDelay(f64::NAN)),
        Command::Set(Setting::WindowScale(0.05)),
        Command::Set(Setting::WindowScale(4.5)),
    ];
    for command in &bad {
        assert!(
            matches!(client.send(command), Err(Error::Encode(_))),
            "{command:?}"
        );
    }
    assert_eq!(sent.requests(), Vec::<Value>::new());
    assert_eq!(client.pending(), 0);
}

#[test]
fn media_titles_are_never_empty_and_never_shown() {
    assert_eq!(MediaTitle::new(" \n\u{200b}"), None);
    assert_eq!(MediaTitle::new(""), None);
    let t = MediaTitle::new("Example\nShow - 01").unwrap();
    assert_eq!(t.as_str(), "Example Show - 01");
    let shown = format!("{t:?}");
    assert_eq!(shown, "MediaTitle(<17 bytes>)");
    let long = "é".repeat(400);
    assert!(MediaTitle::new(&long).unwrap().as_str().len() <= MAX_TEXT_BYTES);
}

// The paths checked are Unix paths; `windows_paths_are_on_a_drive` is the
// Windows side.
#[cfg(unix)]
#[test]
fn fonts_folders_are_real_folders() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.ttf");
    std::fs::write(&file, b"x").unwrap();
    let fonts = FontsDir::new(dir.path()).unwrap();
    assert_eq!(format!("{fonts:?}"), "FontsDir(..)");
    assert_eq!(FontsDir::new(&file), Err(TargetError::NotRegularFile));
    assert_eq!(
        FontsDir::new(&dir.path().join("missing")),
        Err(TargetError::Unreadable)
    );
    assert_eq!(
        FontsDir::new(Path::new("/proc/self")),
        Err(TargetError::NotRegularFile)
    );
    let options = FileOptions {
        fonts_dir: Some(fonts),
        ..FileOptions::new(title("x"))
    };
    let path = std::fs::canonicalize(dir.path()).unwrap();
    let path = path.to_str().unwrap();
    assert_eq!(
        options.encode(),
        format!(
            "force-media-title=%1%x,sub-fonts-dir=%{}%{path}",
            path.len()
        )
    );
}

// The paths checked are Unix paths; `windows_paths_are_on_a_drive` is the
// Windows side.
#[cfg(unix)]
#[test]
fn targets_are_local_files_or_loopback_urls() {
    for ok in ["/a.mkv", "/media/Example Manga/vol 1/ep [01].mkv"] {
        assert!(Target::file_path(Path::new(ok)).unwrap().is_file());
    }
    for (bad, err) in [
        ("a.mkv", TargetError::NotAbsolute),
        ("av://lavfi:testsrc", TargetError::NotAbsolute),
        ("fd://3", TargetError::NotAbsolute),
        ("-", TargetError::NotAbsolute),
        ("/a\nb.mkv", TargetError::BadCharacter),
        ("/a\u{7f}.mkv", TargetError::BadCharacter),
    ] {
        assert_eq!(Target::file_path(Path::new(bad)), Err(err), "{bad:?}");
    }
    assert_eq!(
        Target::file_path(Path::new(&format!("/{}", "a".repeat(4096)))),
        Err(TargetError::TooLong)
    );

    for ok in ["http://127.0.0.1:1/", "http://[::1]:65535/s/t?k=v&x=%41"] {
        assert!(!Target::loopback(ok).unwrap().is_file());
    }
    for (bad, err) in [
        ("http://feed.example.test:80/a", TargetError::NotLoopback),
        ("https://127.0.0.1:443/a", TargetError::NotLoopback),
        ("http://127.0.0.1/a", TargetError::NotLoopback),
        ("http://127.0.0.1:0/a", TargetError::NotLoopback),
        ("http://127.0.0.1:65536/a", TargetError::NotLoopback),
        ("http://127.0.0.1:000080/a", TargetError::NotLoopback),
        (
            "http://127.0.0.1:80@feed.example.test/a",
            TargetError::NotLoopback,
        ),
        ("http://127.0.0.1:80", TargetError::NotLoopback),
        ("http://127.0.0.10:80/a", TargetError::NotLoopback),
        ("http://127.0.0.1:80/a b", TargetError::BadCharacter),
        ("http://127.0.0.1:80/a\"b", TargetError::BadCharacter),
        ("http://127.0.0.1:80/a\\b", TargetError::BadCharacter),
        ("http://127.0.0.1:80/é", TargetError::BadCharacter),
    ] {
        assert_eq!(Target::loopback(bad), Err(err), "{bad:?}");
    }
    let long = format!("http://127.0.0.1:80/{}", "a".repeat(2048));
    assert_eq!(Target::loopback(&long), Err(TargetError::TooLong));
}

// Unix sockets, links or /proc.
#[cfg(unix)]
#[test]
fn file_targets_are_canonical_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let real = std::fs::canonicalize(dir.path()).unwrap();
    let media = real.join("Example Show - 01.mkv");
    std::fs::write(&media, b"not really video").unwrap();
    let link = real.join("link.mkv");
    std::os::unix::fs::symlink(&media, &link).unwrap();

    let expected = Target::file_path(&media).unwrap();
    assert_eq!(Target::file(&media).unwrap(), expected);
    // A link and a path with `..` are resolved to the file itself.
    assert_eq!(Target::file(&link).unwrap(), expected);
    let dotted = real.join("sub").join("..").join("Example Show - 01.mkv");
    std::fs::create_dir(real.join("sub")).unwrap();
    assert_eq!(Target::file(&dotted).unwrap(), expected);

    // A folder would play as a playlist of its files.
    assert_eq!(Target::file(&real), Err(TargetError::NotRegularFile));
    assert_eq!(
        Target::file(&real.join("missing.mkv")),
        Err(TargetError::Unreadable)
    );
    std::os::unix::fs::symlink(real.join("gone"), real.join("dangling")).unwrap();
    assert_eq!(
        Target::file(&real.join("dangling")),
        Err(TargetError::Unreadable)
    );
    for special in [
        "/dev/null",
        "/dev/zero",
        "/proc/self/status",
        "/proc/self/fd/0",
    ] {
        assert!(Target::file(Path::new(special)).is_err(), "{special}");
    }
    // An open descriptor that points at a regular file resolves to that
    // file, which is then checked like any other path.
    let open = std::fs::File::open(&media).unwrap();
    let fd_link = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&open));
    assert_eq!(Target::file(Path::new(&fd_link)).unwrap(), expected);
}

#[test]
fn targets_never_show_in_debug_output() {
    let url = Target::loopback("http://127.0.0.1:8080/s?token=secret").unwrap();
    let file = Target::file_path(&crate::test_paths::abs("/home/someone/secret.mkv")).unwrap();
    let command = Command::LoadFile {
        target: url,
        mode: LoadMode::Replace,
        options: FileOptions {
            demuxers: Demuxers::MP4,
            ..FileOptions::new(title("Example secret title"))
        },
    };
    let shown = format!("{command:?} {file:?}");
    assert!(!shown.contains("secret"), "{shown}");
    assert!(!shown.contains("127.0.0.1"), "{shown}");
}

#[test]
fn debug_output_never_shows_text_from_media() {
    let secret = "Example Secret Title";
    let commands = [
        Command::Set(Setting::ForceMediaTitle(secret.into())),
        Command::SubAdd {
            target: Target::file_path(&crate::test_paths::abs("/media/Example Secret Title.ass"))
                .unwrap(),
            flag: AddFlag::Select,
            title: Some(secret.into()),
            lang: Some(secret.into()),
        },
        Command::AudioAdd {
            target: Target::file_path(&crate::test_paths::abs("/media/Example Secret Title.mka"))
                .unwrap(),
            flag: AddFlag::Auto,
            title: Some(secret.into()),
            lang: None,
        },
    ];
    for command in &commands {
        let shown = format!("{command:?}");
        assert!(!shown.contains("Secret"), "{shown}");
        assert!(
            shown.contains("bytes>") || shown.contains("Target"),
            "{shown}"
        );
    }

    let tracks = tracks_of(&format!(
        r#"[{{"id":1,"type":"sub","lang":"{secret}","title":"{secret}"}}]"#
    ));
    let chapters = value_of(
        Property::ChapterList,
        &format!(r#"[{{"title":"{secret}","time":1.0}}]"#),
    )
    .unwrap();
    let metadata = value_of(Property::Metadata, &format!(r#"{{"title":"{secret}"}}"#)).unwrap();
    let title = value_of(Property::MediaTitle, &format!(r#""{secret}""#)).unwrap();
    let option = value_of(
        Property::Option(OptionName::new("options/force-media-title")),
        &format!(r#""{secret}""#),
    )
    .unwrap();
    let event = Event::EndFile {
        reason: EndReason::Error,
        entry: None,
        error: Some(secret.into()),
    };
    let change = Event::PropertyChange {
        observer: ObserverId(1),
        property: Property::MediaTitle,
        value: Some(title.clone()),
    };
    let shown = format!(
        "{tracks:?} {:?} {chapters:?} {metadata:?} {title:?} {option:?} {event:?} {change:?}",
        tracks.tracks[0]
    );
    assert!(!shown.contains("Secret"), "{shown}");
    assert!(shown.contains("<20 bytes>"), "{shown}");
}

// Replies.

// Unix sockets, links or /proc.
#[cfg(unix)]
#[test]
fn replies_are_matched_by_id_in_any_order() {
    let (client, event_loop) = {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let reader = ours.try_clone().unwrap();
        let (client, event_loop) = connect(reader, ours);
        let peer = thread::spawn(move || {
            let mut lines = BufReader::new(theirs.try_clone().unwrap()).lines();
            let mut theirs = theirs;
            let mut asked = Vec::new();
            for _ in 0..3 {
                let request: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
                asked.push(request);
            }
            // Answer in reverse, with an event and a stray reply between.
            for request in asked.iter().rev() {
                let id = &request["request_id"];
                let data = match request["command"][1].as_str() {
                    Some("time-pos") => json!(12.25),
                    Some("pause") => json!(true),
                    _ => json!(null),
                };
                writeln!(theirs, "{{\"event\":\"seek\"}}").unwrap();
                writeln!(theirs, "{{\"request_id\":999,\"error\":\"success\"}}").unwrap();
                writeln!(
                    theirs,
                    "{}",
                    json!({"request_id": id, "error": "success", "data": data})
                )
                .unwrap();
            }
        });
        (client, (event_loop, peer))
    };
    let (event_loop, peer) = event_loop;
    let reader = thread::spawn(move || {
        let mut events = Vec::new();
        let ended = event_loop.run(|e| events.push(e));
        (events, ended)
    });
    let pos = client.send(&Command::Get(Property::TimePos)).unwrap();
    let pause = client.send(&Command::Get(Property::Pause)).unwrap();
    let stop = client.send(&Command::Stop).unwrap();
    assert_eq!(stop.wait(WAIT).unwrap(), None);
    assert_eq!(pause.wait(WAIT).unwrap(), Some(PropertyValue::Flag(true)));
    assert_eq!(
        pos.wait(WAIT).unwrap(),
        Some(PropertyValue::Time(MediaTime::from_secs(12.25).unwrap()))
    );
    peer.join().unwrap();
    let (events, ended) = reader.join().unwrap();
    assert_eq!(events, [Event::Seek, Event::Seek, Event::Seek]);
    assert_eq!(ended.stats.unmatched, 3);
    assert!(matches!(ended.cause, EndCause::Eof));
}

#[test]
fn errors_from_mpv_are_mapped_and_never_kept_as_text() {
    let input = "{\"request_id\":1,\"error\":\"property unavailable\"}\n\
                 {\"request_id\":2,\"error\":\"\\u001b[2Jsomething http://feed.example.test\"}\n\
                 {\"request_id\":3,\"error\":\"error running command\",\"data\":5}\n";
    let (client, event_loop) = connect(Cursor::new(input.as_bytes().to_vec()), io::sink());
    let a = client.send(&Command::Get(Property::Duration)).unwrap();
    let b = client.send(&Command::Stop).unwrap();
    let c = client.send(&Command::Stop).unwrap();
    let _ = event_loop.run(|_| {});
    assert!(matches!(
        a.wait(WAIT),
        Err(Error::Mpv(MpvError::PropertyUnavailable))
    ));
    assert!(matches!(b.wait(WAIT), Err(Error::Mpv(MpvError::Other))));
    assert!(matches!(
        c.wait(WAIT),
        Err(Error::Mpv(MpvError::CommandFailed))
    ));
}

#[test]
fn a_loadfile_reply_carries_the_new_entry() {
    let input = "{\"request_id\":1,\"error\":\"success\",\"data\":{\"playlist_entry_id\":4}}\n\
                 {\"request_id\":2,\"error\":\"success\",\"data\":{\"playlist_entry_id\":-4}}\n\
                 {\"request_id\":3,\"error\":\"success\"}\n\
                 {\"request_id\":4,\"error\":\"success\",\"data\":{\"playlist_entry_id\":4}}\n";
    let (client, event_loop) = connect(Cursor::new(input.as_bytes().to_vec()), io::sink());
    let load = Command::LoadFile {
        target: Target::file_path(&crate::test_paths::abs("/media/a.mkv")).unwrap(),
        mode: LoadMode::Replace,
        options: FileOptions::new(title("x")),
    };
    let tickets: Vec<Ticket> = (0..3).map(|_| client.send(&load).unwrap()).collect();
    let stop = client.send(&Command::Stop).unwrap();
    let _ = event_loop.run(|_| {});
    let got: Vec<_> = tickets.into_iter().map(|t| t.wait(WAIT).unwrap()).collect();
    assert_eq!(
        got,
        [Some(PropertyValue::Entry(PlaylistEntryId(4))), None, None]
    );
    assert_eq!(
        format!("{:?}", PropertyValue::Entry(PlaylistEntryId(4))),
        "Entry(PlaylistEntryId(4))"
    );
    // Other commands ignore the data.
    assert_eq!(stop.wait(WAIT).unwrap(), None);
}

// Unix sockets, links or /proc.
#[cfg(unix)]
#[test]
fn a_reply_without_data_to_a_get_is_unavailable() {
    use std::io::BufRead;
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (client, event_loop) = connect(ours.try_clone().unwrap(), ours);
    let reader = thread::spawn(move || event_loop.run(|_| {}));
    // mpv's side answers only once the request has come: a reply read
    // before the request is sent matches nothing.
    let mpv = thread::spawn(move || {
        let mut request = String::new();
        io::BufReader::new(&theirs).read_line(&mut request).unwrap();
        assert!(request.contains("\"request_id\":1"), "{request}");
        (&theirs)
            .write_all(b"{\"request_id\":1,\"error\":\"success\"}\n")
            .unwrap();
        theirs
    });
    let got = client.get(Property::MediaTitle, WAIT);
    drop(mpv.join().unwrap());
    reader.join().unwrap();
    assert!(matches!(
        got,
        Err(Error::Mpv(MpvError::PropertyUnavailable))
    ));
}

#[test]
fn at_most_256_requests_wait() {
    let (client, _loop) = connect(io::empty(), io::sink());
    let mut tickets: Vec<Ticket> = (0..MAX_PENDING)
        .map(|_| client.send(&Command::Stop).unwrap())
        .collect();
    assert!(matches!(client.send(&Command::Stop), Err(Error::Busy)));
    assert_eq!(client.pending(), MAX_PENDING);
    // A timed-out or dropped ticket frees its slot.
    let first = tickets.remove(0);
    assert!(matches!(
        first.wait(Duration::from_millis(1)),
        Err(Error::Timeout)
    ));
    drop(tickets.pop());
    assert_eq!(client.pending(), MAX_PENDING - 2);
    assert!(client.send(&Command::Stop).is_ok());
}

// Unix sockets, links or /proc.
#[cfg(unix)]
#[test]
fn the_end_of_the_stream_wakes_every_waiter() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (client, event_loop) = connect(ours.try_clone().unwrap(), ours);
    let ticket = client.send(&Command::Get(Property::TimePos)).unwrap();
    let reader = thread::spawn(move || event_loop.run(|_| {}));
    drop(theirs);
    assert!(matches!(ticket.wait(WAIT), Err(Error::Closed)));
    let ended = reader.join().unwrap();
    // The peer closed with our request unread, which a Unix socket may
    // report as a reset rather than an end.
    assert!(matches!(ended.cause, EndCause::Eof | EndCause::Io(_)));
    assert!(client.is_closed());
    assert!(matches!(client.send(&Command::Stop), Err(Error::Closed)));
    assert_eq!(client.pending(), 0);
}

#[test]
fn a_failed_write_frees_the_slot() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (client, _loop) = connect(io::empty(), Broken);
    assert!(matches!(client.send(&Command::Stop), Err(Error::Io(_))));
    assert_eq!(client.pending(), 0);
}

/// A write that fails part way must not glue its fragment to the next
/// request: mpv would refuse the joined line and the next waiter would
/// time out.
#[test]
fn a_torn_write_does_not_spoil_the_next_request() {
    /// Takes the first 10 bytes of the first request, then fails it;
    /// writes everything after that.
    #[derive(Clone, Default)]
    struct TearsOnce(Sent, Arc<Mutex<bool>>);
    impl Write for TearsOnce {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut torn = self.1.lock().unwrap();
            if *torn {
                return self.0.write(buf);
            }
            *torn = true;
            self.0.write(&buf[..10])?;
            Err(io::ErrorKind::TimedOut.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let out = TearsOnce::default();
    let (client, _loop) = connect(io::empty(), out.clone());
    assert!(matches!(client.send(&Command::Stop), Err(Error::Io(_))));
    let ticket = client.send(&Command::Get(Property::Pause)).unwrap();
    let bytes = out.0.0.lock().unwrap().clone();
    let text = String::from_utf8(bytes).unwrap();
    let last = text.lines().last().unwrap();
    let request: Value = serde_json::from_str(last).unwrap();
    assert_eq!(request["request_id"], json!(ticket.request_id()));
    assert_eq!(request["command"], json!(["get_property", "pause"]));
}

/// mpv reads an empty `force-media-title` as unset and falls back to
/// the file name, which for a stream is the last segment of its URL
/// (checked against mpv 0.42). A title that cleans to nothing is
/// refused, so the URL never becomes the window title by accident.
#[test]
fn a_title_that_cleans_to_nothing_is_refused() {
    let sent = Sent::default();
    let (client, _loop) = connect(io::empty(), sent.clone());
    for title in ["", " ", "\u{200b}\u{202e}", "\n\t"] {
        let command = Command::Set(Setting::ForceMediaTitle(title.into()));
        assert!(
            matches!(
                client.send(&command),
                Err(Error::Encode(EncodeError::Empty("media title")))
            ),
            "{title:?}"
        );
    }
    assert_eq!(sent.requests(), Vec::<Value>::new());
}

// Events and observers.

#[test]
fn events_are_typed() {
    let input = "{\"event\":\"start-file\",\"playlist_entry_id\":7}\n\
        {\"event\":\"file-loaded\"}\n\
        {\"event\":\"playback-restart\"}\n\
        {\"event\":\"seek\"}\n\
        {\"event\":\"idle\"}\n\
        {\"event\":\"end-file\",\"reason\":\"error\",\"playlist_entry_id\":7,\"file_error\":\"loading\\nfailed\"}\n\
        {\"event\":\"end-file\",\"reason\":\"eof\"}\n\
        {\"event\":\"end-file\",\"reason\":\"sideways\",\"playlist_entry_id\":-3}\n\
        {\"event\":\"shutdown\"}\n";
    let (events, stats) = events_of(input);
    let entry = Some(PlaylistEntryId(7));
    assert_eq!(
        events,
        [
            Event::StartFile { entry },
            Event::FileLoaded,
            Event::PlaybackRestart,
            Event::Seek,
            Event::Idle,
            Event::EndFile {
                reason: EndReason::Error,
                entry,
                error: Some("loading failed".into()),
            },
            Event::EndFile {
                reason: EndReason::Eof,
                entry: None,
                error: None,
            },
            Event::EndFile {
                reason: EndReason::Unknown,
                entry: None,
                error: None,
            },
            Event::Shutdown,
        ]
    );
    assert_eq!(stats.lines, 9);
    assert_eq!(
        stats,
        Stats {
            lines: 9,
            ..Stats::default()
        }
    );
}

#[test]
fn unknown_events_are_dropped_and_counted() {
    let input = "{\"event\":\"video-reconfig\"}\n\
        {\"event\":\"made-up\"}\n\
        {\"event\":\"\"}\n\
        {\"event\":\"file-loaded\"}\n";
    let (events, stats) = events_of(input);
    assert_eq!(events, [Event::FileLoaded]);
    assert_eq!(stats.unknown_events, 2);
}

#[test]
fn property_changes_reach_only_their_observer() {
    let input = "{\"event\":\"property-change\",\"id\":1,\"name\":\"time-pos\",\"data\":3.5}\n\
        {\"event\":\"property-change\",\"id\":1,\"name\":\"time-pos\"}\n\
        {\"event\":\"property-change\",\"id\":1,\"name\":\"path\",\"data\":\"/secret\"}\n\
        {\"event\":\"property-change\",\"id\":9,\"name\":\"time-pos\",\"data\":1}\n\
        {\"event\":\"property-change\",\"id\":1,\"name\":\"time-pos\",\"data\":-7}\n\
        {\"event\":\"property-change\",\"id\":2,\"name\":\"pause\",\"data\":\"yes\"}\n\
        {\"event\":\"property-change\",\"id\":2,\"name\":\"pause\",\"data\":true}\n\
        {\"event\":\"property-change\",\"name\":\"pause\",\"data\":true}\n";
    let mut ids = Vec::new();
    let (events, ended) = read_all(
        |client| {
            ids.push(client.observe(Property::TimePos).unwrap().0);
            ids.push(client.observe(Property::Pause).unwrap().0);
        },
        input,
    );
    assert_eq!(ids, [ObserverId(1), ObserverId(2)]);
    assert_eq!(
        events,
        [
            Event::PropertyChange {
                observer: ids[0],
                property: Property::TimePos,
                value: Some(PropertyValue::Time(MediaTime::from_secs(3.5).unwrap())),
            },
            Event::PropertyChange {
                observer: ids[0],
                property: Property::TimePos,
                value: None,
            },
            Event::PropertyChange {
                observer: ids[1],
                property: Property::Pause,
                value: Some(PropertyValue::Flag(true)),
            },
        ]
    );
    let stats = ended.stats;
    assert_eq!(
        (stats.unmatched, stats.rejected, stats.malformed),
        (2, 2, 1)
    );
}

#[test]
fn observing_sends_the_id_and_a_refusal_forgets_it() {
    let sent = Sent::default();
    let input = "{\"request_id\":1,\"error\":\"property not found\"}\n\
        {\"event\":\"property-change\",\"id\":1,\"name\":\"duration\",\"data\":5}\n";
    let (client, event_loop) = connect(Cursor::new(input.as_bytes().to_vec()), sent.clone());
    let (id, ticket) = client.observe(Property::Duration).unwrap();
    assert_eq!(
        sent.requests()[0]["command"],
        json!(["observe_property", id.get(), "duration"])
    );
    let mut events = Vec::new();
    let ended = event_loop.run(|e| events.push(e));
    assert!(matches!(
        ticket.wait(WAIT),
        Err(Error::Mpv(MpvError::PropertyNotFound))
    ));
    assert_eq!(events, Vec::<Event>::new());
    assert_eq!(ended.stats.unmatched, 1);
}

#[test]
fn a_refusal_after_the_ticket_is_dropped_still_frees_the_slot() {
    let input = "{\"request_id\":1,\"error\":\"property not found\"}\n\
        {\"request_id\":2,\"error\":\"success\"}\n\
        {\"event\":\"property-change\",\"id\":1,\"name\":\"duration\",\"data\":5}\n\
        {\"event\":\"property-change\",\"id\":2,\"name\":\"pause\",\"data\":true}\n";
    let (client, event_loop) = connect(Cursor::new(input.as_bytes().to_vec()), io::sink());
    // Both tickets are dropped before mpv answers.
    let (_refused, ticket) = client.observe(Property::Duration).unwrap();
    drop(ticket);
    let (accepted, ticket) = client.observe(Property::Pause).unwrap();
    drop(ticket);
    let mut events = Vec::new();
    let ended = event_loop.run(|e| events.push(e));
    // The refused one is gone: its change is dropped. The accepted one
    // still reports.
    assert_eq!(
        events,
        vec![Event::PropertyChange {
            observer: accepted,
            property: Property::Pause,
            value: Some(PropertyValue::Flag(true)),
        }]
    );
    assert_eq!(ended.stats.unmatched, 1);
    // Only the accepted one holds a slot.
    assert_eq!(client.observers(), 1);
}

#[test]
fn unobserved_properties_stop_arriving() {
    let input = "{\"event\":\"property-change\",\"id\":1,\"name\":\"pause\",\"data\":true}\n";
    let (events, ended) = read_all(
        |client| {
            let (id, _) = client.observe(Property::Pause).unwrap();
            let _ = client.unobserve(id).unwrap();
        },
        input,
    );
    assert_eq!(events, Vec::<Event>::new());
    assert_eq!(ended.stats.unmatched, 1);
}

#[test]
fn at_most_64_observers() {
    let (client, _loop) = connect(io::empty(), io::sink());
    let ids: Vec<_> = (0..MAX_OBSERVERS)
        .map(|_| client.observe(Property::Pause).unwrap().0)
        .collect();
    assert!(matches!(
        client.observe(Property::Pause),
        Err(Error::TooManyObservers)
    ));
    let _ = client.unobserve(ids[0]).unwrap();
    assert!(client.observe(Property::Pause).is_ok());
}

// Values.

#[test]
fn times_are_range_checked() {
    let time = |s: f64| Some(PropertyValue::Time(MediaTime::from_secs(s).unwrap()));
    assert_eq!(value_of(Property::TimePos, "0"), time(0.0));
    assert_eq!(value_of(Property::TimePos, "-0.0"), time(0.0));
    assert_eq!(value_of(Property::TimePos, "-0.04"), time(0.0));
    assert_eq!(value_of(Property::TimePos, "1439.9"), time(1439.9));
    assert_eq!(value_of(Property::TimePos, "-1"), None);
    assert_eq!(value_of(Property::TimePos, "-1e300"), None);
    assert_eq!(value_of(Property::Duration, "172800"), None);
    assert_eq!(value_of(Property::Duration, "172799.5"), time(172_799.5));
    assert_eq!(value_of(Property::Duration, "1e308"), None);
    assert_eq!(value_of(Property::Duration, "\"12\""), None);
    assert_eq!(value_of(Property::Duration, "[1]"), None);
    // JSON has no NaN or infinity; mpv cannot send one.
    assert!(matches!(
        get_with_reply(Property::Duration, "NaN"),
        Err(Error::Closed)
    ));
    assert_eq!(MediaTime::from_secs(f64::NAN), None);
    assert_eq!(MediaTime::from_secs(f64::INFINITY), None);
    assert_eq!(
        MediaTime::from_secs(-0.0)
            .map(MediaTime::as_secs)
            .map(f64::is_sign_positive),
        Some(true)
    );
}

#[test]
fn the_decoder_name_is_one_word_of_mpvs_spelling() {
    use PropertyValue as V;
    let name = |s: &str| Some(V::Text(Some(s.to_owned())));
    assert_eq!(
        value_of(Property::HwdecCurrent, r#""nvdec""#),
        name("nvdec")
    );
    assert_eq!(
        value_of(Property::HwdecCurrent, r#""vaapi-copy""#),
        name("vaapi-copy")
    );
    assert_eq!(value_of(Property::HwdecCurrent, r#""no""#), name("no"));
    for bad in [
        r#""""#,
        r#""NVDEC""#,
        r#""nv dec""#,
        r#""nvdec\n""#,
        r#""aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa""#,
        "true",
        "1",
    ] {
        assert_eq!(value_of(Property::HwdecCurrent, bad), None, "{bad}");
    }
    assert_eq!(
        value_of(
            Property::HwdecCurrent,
            r#""aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa""#
        ),
        name("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(Property::HwdecCurrent.name(), "hwdec-current");
}

#[test]
fn other_numbers_are_range_checked() {
    use PropertyValue as V;
    assert_eq!(value_of(Property::Volume, "100"), Some(V::Number(100.0)));
    assert_eq!(value_of(Property::Volume, "-1"), None);
    assert_eq!(value_of(Property::Volume, "1001"), None);
    assert_eq!(value_of(Property::Speed, "0"), None);
    assert_eq!(value_of(Property::Speed, "1.5"), Some(V::Number(1.5)));
    assert_eq!(
        value_of(Property::CacheBufferingState, "100"),
        Some(V::Percent(100))
    );
    assert_eq!(value_of(Property::CacheBufferingState, "101"), None);
    assert_eq!(value_of(Property::CacheBufferingState, "50.5"), None);
    assert_eq!(value_of(Property::Chapter, "-1"), Some(V::Chapter(None)));
    assert_eq!(
        value_of(Property::Chapter, "255"),
        Some(V::Chapter(Some(255)))
    );
    assert_eq!(value_of(Property::Chapter, "256"), None);
    assert_eq!(value_of(Property::Chapter, "-2"), None);
    let id = |n| V::Track(TrackSelection::Id(TrackId::new(n).unwrap()));
    assert_eq!(
        value_of(Property::Sid, "false"),
        Some(V::Track(TrackSelection::Off))
    );
    assert_eq!(
        value_of(Property::Sid, "\"no\""),
        Some(V::Track(TrackSelection::Off))
    );
    assert_eq!(
        value_of(Property::Aid, "\"auto\""),
        Some(V::Track(TrackSelection::Auto))
    );
    assert_eq!(value_of(Property::Aid, "2"), Some(id(2)));
    assert_eq!(value_of(Property::Aid, "0"), None);
    assert_eq!(value_of(Property::Aid, "65536"), None);
    assert_eq!(value_of(Property::Vid, "true"), None);
    assert_eq!(value_of(Property::Pause, "1"), None);
}

#[test]
fn option_values_are_scalars() {
    let p = Property::Option(OptionName::new("options/keep-open"));
    assert_eq!(
        value_of(p, "\"yes\""),
        Some(PropertyValue::Scalar(Scalar::Text("yes".into())))
    );
    assert_eq!(
        value_of(p, "false"),
        Some(PropertyValue::Scalar(Scalar::Bool(false)))
    );
    assert_eq!(
        value_of(p, "-3"),
        Some(PropertyValue::Scalar(Scalar::Int(-3)))
    );
    assert_eq!(
        value_of(p, "0.5"),
        Some(PropertyValue::Scalar(Scalar::Float(0.5)))
    );
    assert_eq!(
        value_of(p, "\"\\u0000\""),
        Some(PropertyValue::Scalar(Scalar::Text(String::new())))
    );
    assert_eq!(
        value_of(p, "[]"),
        Some(PropertyValue::Scalar(Scalar::List(Vec::new())))
    );
    assert_eq!(
        value_of(p, r#"["auto-safe","a\u0000",""]"#),
        Some(PropertyValue::Scalar(Scalar::List(vec![
            "auto-safe".into(),
            "a".into(),
            String::new(),
        ])))
    );
    assert_eq!(value_of(p, r#"[{"name":"null"}]"#), None);
    assert_eq!(value_of(p, r#"["a",1]"#), None);
    let long: Vec<&str> = vec!["\"v\""; MAX_METADATA_ENTRIES + 1];
    assert_eq!(value_of(p, &format!("[{}]", long.join(","))), None);
    let full: Vec<&str> = vec!["\"v\""; MAX_METADATA_ENTRIES];
    assert!(value_of(p, &format!("[{}]", full.join(","))).is_some());
    assert_eq!(
        value_of(p, "{}"),
        Some(PropertyValue::Scalar(Scalar::Pairs(Vec::new())))
    );
    assert_eq!(
        value_of(p, r#"{"format_whitelist":"mov,matroska","x\n":"a\u0000"}"#),
        Some(PropertyValue::Scalar(Scalar::Pairs(vec![
            ("format_whitelist".into(), "mov,matroska".into()),
            ("x".into(), "a".into()),
        ])))
    );
    assert_eq!(value_of(p, r#"{"a":1}"#), None);
    assert_eq!(value_of(p, r#"{"\u200b":"a"}"#), None);
    let many: Vec<String> = (0..=MAX_METADATA_ENTRIES)
        .map(|i| format!("\"k{i}\":\"v\""))
        .collect();
    assert_eq!(value_of(p, &format!("{{{}}}", many.join(","))), None);
    let most: Vec<String> = (0..MAX_METADATA_ENTRIES)
        .map(|i| format!("\"k{i}\":\"v\""))
        .collect();
    assert!(value_of(p, &format!("{{{}}}", most.join(","))).is_some());
}

#[test]
#[should_panic(expected = "option name character")]
fn option_names_are_checked() {
    let _ = OptionName::new("options/bad name");
}

#[test]
#[should_panic(expected = "option name prefix")]
fn option_names_live_in_the_options_namespace() {
    // `path` holds the current file's path or stream URL.
    let _ = OptionName::new("path");
}

#[test]
#[should_panic(expected = "option name character")]
fn option_names_cannot_leave_the_namespace() {
    let _ = OptionName::new("options/../path");
}

#[test]
fn denied_option_names_are_refused() {
    for name in OptionName::DENIED {
        let full: &'static str = Box::leak(format!("options/{name}").into_boxed_str());
        let refused = std::panic::catch_unwind(|| OptionName::new(full));
        assert!(refused.is_err(), "{name} was accepted");
    }
    // A name that only starts like a denied one is fine.
    assert_eq!(
        OptionName::new("options/playlist-start").as_str(),
        "options/playlist-start"
    );
}

#[test]
fn media_title_and_metadata_are_cleaned_and_capped() {
    let long = "é".repeat(MAX_TEXT_BYTES);
    let data = json!(format!("\u{1b}]0;Example\u{202e} Show\r\n{long}")).to_string();
    let Some(PropertyValue::Text(Some(title))) = value_of(Property::MediaTitle, &data) else {
        panic!("no title");
    };
    assert!(title.len() <= MAX_TEXT_BYTES && shown(&title), "{title:?}");
    assert!(title.starts_with("]0;Example Show é"), "{title:?}");
    assert_eq!(
        value_of(Property::MediaTitle, "\"\\u200b\""),
        Some(PropertyValue::Text(None))
    );

    let mut tags = serde_json::Map::new();
    tags.insert("Title".into(), json!("Example\tEpisode"));
    tags.insert("blank".into(), json!(" \u{200b} "));
    tags.insert("number".into(), json!(5));
    tags.insert("x\u{200b}".into(), json!("dup a"));
    tags.insert("x".into(), json!("dup b"));
    for i in 0..100 {
        tags.insert(format!("z{i:03}"), json!("v"));
    }
    let Some(PropertyValue::Metadata(meta)) =
        value_of(Property::Metadata, &Value::Object(tags).to_string())
    else {
        panic!("no metadata");
    };
    assert!(meta.truncated);
    assert_eq!(meta.get("title"), Some("Example Episode"));
    assert_eq!(meta.get("blank"), None);
    assert_eq!(meta.get("number"), None);
    assert_eq!(meta.tags.iter().filter(|(k, _)| k == "x").count(), 1);
    assert!(meta.tags.len() <= MAX_METADATA_ENTRIES);
    for (k, v) in &meta.tags {
        assert!(shown(k) && k.len() <= MAX_TAG_BYTES);
        assert!(shown(v) && v.len() <= MAX_TEXT_BYTES);
    }
}

#[test]
fn the_track_list_is_typed_and_cleaned() {
    let data = json!([
        {"id": 1, "type": "video", "default": true, "selected": true, "codec": "x",
         "external-filename": "/secret/path"},
        {"id": 1, "type": "audio", "lang": "jpn", "title": "Main\u{0}", "selected": true},
        {"id": 2, "type": "audio", "lang": "eng", "title": "  ", "forced": "yes"},
        {"id": 1, "type": "sub", "lang": "x".repeat(200), "title": "Signs\n& Songs",
         "forced": true, "external": true},
        {"id": 1, "type": "sub", "title": "duplicate"},
        {"id": 0, "type": "sub"},
        {"id": 3, "type": "data"},
        {"id": "4", "type": "sub"},
        {"type": "sub"},
        "not an object",
        {"id": 70000, "type": "audio"},
    ])
    .to_string();
    let list = tracks_of(&data);
    assert!(!list.truncated);
    let id = |n| TrackId::new(n).unwrap();
    assert_eq!(
        list.tracks,
        [
            Track {
                id: id(1),
                kind: TrackKind::Video,
                lang: None,
                title: None,
                default: true,
                forced: false,
                external: false,
                selected: true,
            },
            Track {
                id: id(1),
                kind: TrackKind::Audio,
                lang: Some("jpn".into()),
                title: Some("Main".into()),
                default: false,
                forced: false,
                external: false,
                selected: true,
            },
            Track {
                id: id(2),
                kind: TrackKind::Audio,
                lang: Some("eng".into()),
                title: None,
                default: false,
                forced: false,
                external: false,
                selected: false,
            },
            Track {
                id: id(1),
                kind: TrackKind::Sub,
                lang: Some("x".repeat(MAX_TAG_BYTES)),
                title: Some("Signs & Songs".into()),
                default: false,
                forced: true,
                external: true,
                selected: false,
            },
        ]
    );
    assert_eq!(list.selected(TrackKind::Audio).map(|t| t.id), Some(id(1)));
    assert_eq!(list.selected(TrackKind::Sub), None);
    assert_eq!(list.of_kind(TrackKind::Audio).count(), 2);
}

#[test]
fn lists_are_capped_at_256_entries() {
    let many: Vec<Value> = (1..=1000)
        .map(|i| json!({"id": i, "type": "sub"}))
        .collect();
    let list = tracks_of(&Value::Array(many).to_string());
    assert_eq!(list.tracks.len(), MAX_LIST_ENTRIES);
    assert!(list.truncated);

    let chapters: Vec<Value> = (0..300)
        .map(|i| json!({"title": format!("Part {i}"), "time": f64::from(i) * 60.0}))
        .collect();
    let Some(PropertyValue::Chapters(list)) =
        value_of(Property::ChapterList, &Value::Array(chapters).to_string())
    else {
        panic!("no chapters");
    };
    assert_eq!(list.chapters.len(), MAX_LIST_ENTRIES);
    assert!(list.truncated);
    assert_eq!(list.chapters[1].title.as_deref(), Some("Part 1"));
}

#[test]
fn chapters_without_a_valid_time_are_dropped() {
    let data = json!([
        {"title": "Opening", "time": 0},
        {"title": "Bad", "time": -5},
        {"title": "Late", "time": 1e12},
        {"title": "None"},
        {"time": 90.0, "title": 7},
    ])
    .to_string();
    let Some(PropertyValue::Chapters(list)) = value_of(Property::ChapterList, &data) else {
        panic!("no chapters");
    };
    assert_eq!(
        list.chapters,
        [
            Chapter {
                title: Some("Opening".into()),
                time: MediaTime::ZERO,
            },
            Chapter {
                title: None,
                time: MediaTime::from_secs(90.0).unwrap(),
            },
        ]
    );
}

#[test]
fn chapters_come_sorted_by_their_start() {
    let data = json!([
        {"title": "Late", "time": 30.0},
        {"title": "Early", "time": 5.0},
        {"title": "Same", "time": 30.0},
    ])
    .to_string();
    let Some(PropertyValue::Chapters(list)) = value_of(Property::ChapterList, &data) else {
        panic!("no chapters");
    };
    let order: Vec<_> = list
        .chapters
        .iter()
        .map(|c| (c.title.as_deref(), c.time.as_secs()))
        .collect();
    assert!(!list.truncated);
    // Stable: equal starts keep mpv's order.
    assert_eq!(
        order,
        [
            (Some("Early"), 5.0),
            (Some("Late"), 30.0),
            (Some("Same"), 30.0)
        ]
    );
}

#[test]
fn broken_utf8_loses_only_the_bad_bytes() {
    let mut line = b"{\"request_id\":1,\"error\":\"success\",\"data\":[{\"id\":1,\"type\":\"sub\",\"title\":\"Ex\xffample\"}]}\n".to_vec();
    line.extend_from_slice(b"{\"event\":\"seek\"}\n");
    let (client, event_loop) = connect(Cursor::new(line), io::sink());
    let ticket = client.send(&Command::Get(Property::TrackList)).unwrap();
    let mut events = Vec::new();
    let _ = event_loop.run(|e| events.push(e));
    let Some(PropertyValue::Tracks(list)) = ticket.wait(WAIT).unwrap() else {
        panic!("no tracks");
    };
    assert_eq!(list.tracks[0].title.as_deref(), Some("Ex\u{fffd}ample"));
    assert_eq!(events, [Event::Seek]);
}

/// Lines a confused or compromised mpv might send. None may panic, block,
/// answer the wrong request or pass an unchecked value on.
const HOSTILE: &[&str] = &[
    "",
    " ",
    "\0",
    "#comment",
    "null",
    "[]",
    "[{\"event\":\"seek\"}]",
    "\"event\"",
    "{",
    "{\"event\":5}",
    "{\"event\":null}",
    "{\"event\":\"seek\"",
    "{\"error\":\"success\"}",
    "{\"error\":7,\"request_id\":1}",
    "{\"request_id\":-1,\"error\":\"success\",\"data\":1}",
    "{\"request_id\":1.5,\"error\":\"success\",\"data\":1}",
    "{\"request_id\":\"1\",\"error\":\"success\",\"data\":1}",
    "{\"request_id\":18446744073709551616,\"error\":\"success\"}",
    "{\"request_id\":1,\"error\":\"success\",\"data\":-1e400}",
    "{\"request_id\":1,\"error\":\"success\",\"data\":1e400}",
    "{\"request_id\":1,\"error\":\"success\",\"data\":NaN}",
    "{\"request_id\":1,\"error\":\"success\",\"data\":Infinity}",
    "{\"event\":\"property-change\",\"id\":\"1\",\"name\":\"time-pos\",\"data\":1}",
    "{\"event\":\"property-change\",\"id\":1,\"name\":5,\"data\":1}",
    "{\"event\":\"property-change\",\"id\":1,\"name\":\"time-pos\",\"data\":{\"a\":1}}",
    "{\"event\":\"end-file\",\"reason\":[\"eof\"],\"playlist_entry_id\":\"7\",\"file_error\":{}}",
    "{\"event\":\"start-file\",\"playlist_entry_id\":1e300}",
    "{\"event\":\"start-file\",\"playlist_entry_id\":9223372036854775808}",
    "\u{feff}{\"event\":\"seek\"}",
    "{\"event\":\"seek\",\"event\":\"made-up\"}",
    "{\"event\":\"\\ud800\"}",
];

#[test]
fn a_hostile_corpus_is_contained() {
    let depth = "[".repeat(10_000);
    let mut input = String::new();
    for line in HOSTILE.iter().copied().chain([depth.as_str()]) {
        input.push_str(line);
        input.push('\n');
    }
    let (events, ended) = read_all(
        |client| {
            let _ = client.observe(Property::TimePos).unwrap();
        },
        &input,
    );
    for event in &events {
        match event {
            Event::StartFile { entry } => assert!(entry.is_none()),
            Event::EndFile {
                reason,
                entry,
                error,
            } => {
                assert_eq!(
                    (*reason, *entry, error.as_deref()),
                    (EndReason::Unknown, None, None)
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    let stats = ended.stats;
    assert_eq!(stats.lines, HOSTILE.len() as u64 + 1);
    assert_eq!(stats.rejected, 1);
    assert!(
        stats.malformed + stats.unknown_events + stats.unmatched >= 20,
        "{stats:?}"
    );
}

#[test]
fn every_hostile_line_as_a_reply_to_each_property_is_contained() {
    let properties = [
        Property::TimePos,
        Property::Duration,
        Property::Pause,
        Property::Volume,
        Property::Speed,
        Property::CacheBufferingState,
        Property::Chapter,
        Property::Sid,
        Property::TrackList,
        Property::ChapterList,
        Property::MediaTitle,
        Property::Metadata,
        Property::HwdecCurrent,
        Property::Option(OptionName::new("options/vo")),
    ];
    let data = [
        "null",
        "true",
        "-1",
        "0",
        "1e300",
        "\"\"",
        "\"\\u001b\"",
        "[]",
        "{}",
        "[null,1,\"a\",{\"id\":-1}]",
        "{\"a\":[{\"b\":{}}]}",
    ];
    for property in properties {
        for d in data {
            match get_with_reply(property, d) {
                Ok(Some(value)) => check_value(&value),
                Ok(None) | Err(Error::Rejected | Error::Mpv(_)) => {}
                Err(e) => panic!("{property:?} {d}: {e:?}"),
            }
        }
    }
}

/// The invariants every value leaving the crate keeps.
fn check_value(value: &PropertyValue) {
    let time = |t: &MediaTime| {
        let s = t.as_secs();
        assert!(
            s.is_finite() && (0.0..MAX_MEDIA_SECONDS).contains(&s),
            "{s}"
        );
    };
    let text = |t: &Option<String>, max| {
        if let Some(t) = t {
            assert!(shown(t) && t.len() <= max, "{t:?}");
        }
    };
    match value {
        PropertyValue::Time(t) => time(t),
        PropertyValue::Number(n) => assert!(n.is_finite()),
        PropertyValue::Percent(p) => assert!(*p <= 100),
        PropertyValue::Text(t) => text(t, MAX_TEXT_BYTES),
        PropertyValue::Tracks(list) => {
            assert!(list.tracks.len() <= MAX_LIST_ENTRIES);
            for track in &list.tracks {
                text(&track.title, MAX_TEXT_BYTES);
                text(&track.lang, MAX_TAG_BYTES);
            }
        }
        PropertyValue::Chapters(list) => {
            assert!(list.chapters.len() <= MAX_LIST_ENTRIES);
            for chapter in &list.chapters {
                time(&chapter.time);
                text(&chapter.title, MAX_TEXT_BYTES);
            }
        }
        PropertyValue::Metadata(meta) => {
            assert!(meta.tags.len() <= MAX_METADATA_ENTRIES);
            for (k, v) in &meta.tags {
                assert!(shown(k) && k.len() <= MAX_TAG_BYTES);
                assert!(shown(v) && v.len() <= MAX_TEXT_BYTES);
            }
        }
        PropertyValue::Scalar(Scalar::Text(t)) => {
            assert!(t.len() <= MAX_TEXT_BYTES && (t.is_empty() || shown(t)));
        }
        PropertyValue::Scalar(Scalar::Float(f)) => assert!(f.is_finite()),
        PropertyValue::Scalar(Scalar::Pairs(pairs)) => {
            assert!(pairs.len() <= MAX_METADATA_ENTRIES);
            for (k, v) in pairs {
                assert!(shown(k) && k.len() <= MAX_TAG_BYTES);
                assert!(v.len() <= MAX_TEXT_BYTES && (v.is_empty() || shown(v)));
            }
        }
        PropertyValue::Scalar(Scalar::List(items)) => {
            assert!(items.len() <= MAX_METADATA_ENTRIES);
            for v in items {
                assert!(v.len() <= MAX_TEXT_BYTES && (v.is_empty() || shown(v)));
            }
        }
        _ => {}
    }
}

fn input_newlines(lines: &[Vec<u8>]) -> u64 {
    lines
        .iter()
        .map(|l| l.split(|&b| b == b'\n').count() as u64)
        .sum()
}

proptest! {
    #[test]
    fn any_title_comes_out_shown_and_capped(title in any::<String>(), lang in any::<String>()) {
        let data = json!([{"id": 1, "type": "sub", "title": title, "lang": lang}]).to_string();
        let list = tracks_of(&data);
        prop_assert_eq!(list.tracks.len(), 1);
        check_value(&PropertyValue::Tracks(list));
    }

    #[test]
    fn any_bytes_are_contained(lines in proptest::collection::vec(any::<Vec<u8>>(), 0..8)) {
        let mut input = Vec::new();
        for line in &lines {
            input.extend_from_slice(line);
            input.push(b'\n');
        }
        let (client, event_loop) = connect(Cursor::new(input), io::sink());
        let ticket = client.send(&Command::Get(Property::TrackList)).unwrap();
        let _observer = client.observe(Property::Metadata).unwrap();
        let mut events = Vec::new();
        let ended = event_loop.run(|e| events.push(e));
        let newlines = input_newlines(&lines);
        prop_assert!(ended.stats.lines <= newlines);
        for event in events {
            if let Event::PropertyChange { value: Some(value), .. } = event {
                check_value(&value);
            }
        }
        if let Ok(Some(value)) = ticket.wait(Duration::ZERO) {
            check_value(&value);
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_paths_are_on_a_drive() {
    for ok in [
        r"C:\media\a.mkv",
        r"\\?\D:\Example Show\01.mkv",
        "c:/media/a.mkv",
    ] {
        assert!(Target::file_path(Path::new(ok)).unwrap().is_file(), "{ok}");
    }
    let canonical = Target::file_path(Path::new(r"\\?\C:\media\a.mkv")).unwrap();
    assert_eq!(canonical.local_path(), Some(Path::new(r"C:\media\a.mkv")));
    for bad in [
        "/media/a.mkv",
        r"\media\a.mkv",
        "a.mkv",
        "C:a.mkv",
        r"\\.\pipe\x",
        r"\\?\UNC\server\share\a.mkv",
        r"\\server\share\a.mkv",
        "fd://3",
        "av://lavfi:testsrc",
        "-",
    ] {
        assert_eq!(
            Target::file_path(Path::new(bad)),
            Err(TargetError::NotAbsolute),
            "{bad}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mkv");
    std::fs::write(&file, b"x").unwrap();
    assert!(Target::file(&file).unwrap().is_file());
    assert!(FontsDir::new(dir.path()).is_ok());
    assert_eq!(FontsDir::new(&file), Err(TargetError::NotRegularFile));
    assert_eq!(Target::file(dir.path()), Err(TargetError::NotRegularFile));
}
