// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! External subtitles under the format whitelist, and fonts from the
//! per-file fonts folder, against the installed mpv (no window, no
//! sound). The whitelist (`--demuxer-lavf-o=format_whitelist=...`) keeps
//! libavformat from probing a file into a session description; these
//! check it still lets SRT, `WebVTT` and ASS through, for a Matroska and
//! an MP4 file, and that libass reads fonts from `sub-fonts-dir`. Skipped
//! when mpv or ffmpeg is missing.

// mpv started the Unix way, with the sandbox and stub scripts; the
// Windows process layer has its own tests (src/process/windows_tests.rs).
#![cfg(unix)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use domain::media::Container;
use player::ipc::{ScreenshotKind, TrackKind};
use player::{Control, ExternalTrack, Location, Media, Player, PlayerEvent};
use support::{MpvRig, WAIT, clip, have_ffmpeg, private_dir};

const SRT: &str = "1\n00:00:00,000 --> 00:00:09,000\nExample line\n";
const VTT: &str = "WEBVTT\n\n00:00:00.000 --> 00:00:09.000\nExample line\n";

fn ass(font: &str) -> String {
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 64\nPlayResY: 48\n\n[V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, Bold, Italic, Alignment\n\
         Style: Default,{font},16,&H00FFFFFF,0,0,2\n\n[Events]\n\
         Format: Layer, Start, End, Style, Text\n\
         Dialogue: 0,0:00:00.00,0:00:09.00,Default,Example line\n"
    )
}

/// Opens `media`, waits for it to load, and returns the state once its
/// one external subtitle track is listed; panics on any failure.
fn load_with_subs(rig: &MpvRig, media: Media, what: &str) -> player::Snapshot {
    let load = rig.player.open(media).unwrap();
    let got = rig.wait(what, |e| match e {
        PlayerEvent::FileLoaded { load: l } | PlayerEvent::Ended { load: l, .. } => *l == load,
        PlayerEvent::Failed { .. } => true,
        _ => false,
    });
    assert_eq!(got, PlayerEvent::FileLoaded { load }, "{what}");
    assert!(
        support::until(&rig.player, WAIT, |s| s.load == Some(load)
            && s.tracks.of_kind(TrackKind::Sub).count() == 1),
        "{what}: no subtitle track: {:?}",
        rig.player.snapshot()
    );
    rig.player.snapshot()
}

#[test]
fn srt_webvtt_and_ass_load_for_matroska_and_mp4() {
    if !have_ffmpeg() {
        return;
    }
    let Some(rig) = MpvRig::new(false) else {
        return;
    };
    let dir = private_dir();
    let mkv = dir.path().join("Example Show - 01.mkv");
    let mp4 = dir.path().join("Example Show - 01.mp4");
    assert!(clip(&mkv, 10, &["jpn"], &[], &[]));
    assert!(clip(&mp4, 10, &["jpn"], &[], &[]));
    let subs = [
        ("srt", SRT.to_owned()),
        ("vtt", VTT.to_owned()),
        ("ass", ass("Example Font")),
    ];
    for (file, container) in [(&mkv, Container::Matroska), (&mp4, Container::Mp4)] {
        for (ext, text) in &subs {
            let sub = dir.path().join(format!("Example Show - 01.{ext}"));
            fs::write(&sub, text).unwrap();
            let media = Media::new(
                Location::file(file).unwrap(),
                container,
                "Example Show - 01",
            )
            .unwrap()
            .subtitle(
                ExternalTrack::new(Location::file(&sub).unwrap())
                    .titled("Example Subs")
                    .selected(true),
            )
            .unwrap();
            let what = format!("{ext} on {container:?}");
            let s = load_with_subs(&rig, media, &what);
            let track = s.tracks.of_kind(TrackKind::Sub).next().unwrap();
            assert!(track.external && track.selected, "{what}: {track:?}");
            assert_eq!(track.title.as_deref(), Some("Example Subs"), "{what}");
        }
    }
    rig.player.shutdown();
}

/// A font of the system's with Latin glyphs, and its family name, or
/// `None` (then the font check is skipped).
fn system_font() -> Option<(PathBuf, String)> {
    let candidates = [
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    let path = candidates.iter().map(Path::new).find(|p| p.is_file())?;
    let out = Process::new("fc-scan")
        .args(["--format", "%{family[0]}"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let family = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!family.is_empty()).then(|| (path.to_path_buf(), family))
}

#[test]
fn fonts_come_from_the_fonts_folder_of_the_file() {
    if !have_ffmpeg() {
        return;
    }
    let Some((font, family)) = system_font() else {
        eprintln!("no known system font or no fc-scan; skipped");
        return;
    };
    let Some(rig) = MpvRig::new(true) else {
        return;
    };
    let dir = private_dir();
    let fonts = dir.path().join("fonts");
    fs::create_dir(&fonts).unwrap();
    let copy = fonts.join("Example-Font.ttf");
    fs::copy(&font, &copy).unwrap();
    let mkv = dir.path().join("Example Show - 01.mkv");
    assert!(clip(&mkv, 10, &["jpn"], &[], &[]));
    let sub = dir.path().join("Example Show - 01.ass");
    fs::write(&sub, ass(&family)).unwrap();
    let media = Media::new(
        Location::file(&mkv).unwrap(),
        Container::Matroska,
        "Example Show - 01",
    )
    .unwrap()
    .fonts_dir(&fonts)
    .unwrap()
    .subtitle(ExternalTrack::new(Location::file(&sub).unwrap()).selected(true))
    .unwrap();
    load_with_subs(&rig, media, "the styled subtitles");
    // With no window nothing is drawn; a screenshot with subtitles has
    // libass render them, choosing the font.
    rig.player
        .control(Control::Screenshot(ScreenshotKind::WithSubtitles))
        .unwrap();
    let log = rig.run_dir().unwrap().join("mpv.log");
    let copy = copy.to_str().unwrap();
    let loading = format!("Loading font file '{copy}'");
    let chosen = format!("fontselect: ({family}, 400, 0) -> ");
    let deadline = Instant::now() + WAIT;
    let text = loop {
        let text = fs::read_to_string(&log).unwrap_or_default();
        if text.contains(&chosen) || Instant::now() > deadline {
            break text;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(text.contains(&loading), "the fonts folder was not read");
    // The font loaded from the folder is a memory font, named without a
    // path; one from the system would be named by its path.
    let pick = text
        .lines()
        .find_map(|l| l.split_once(&chosen).map(|(_, to)| to.to_owned()))
        .expect("no font chosen for the style");
    assert!(!pick.starts_with('/'), "a system font was chosen: {pick}");
    let shots = fs::read_dir(rig.shot_folder()).unwrap().count();
    assert_eq!(shots, 1);
    rig.player.shutdown();
}
