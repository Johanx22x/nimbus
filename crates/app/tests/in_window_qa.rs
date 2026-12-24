// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end QA of video in the window (M4, ADR 0035), flow by flow,
//! as the app plays: a library scanned from a folder, `Playback` on the
//! in-window player, the real helper in its real sandbox on the NVIDIA
//! render node, and a GPUI window with the video area.
//!
//! Like `in_window.rs`, every test needs the disposable headless
//! compositor (`spikes/headless-compositor`), an NVIDIA GPU, ffmpeg,
//! grim and the helper binary, so all are ignored by default. Run one
//! test per compositor instance, by name, with `--test-threads 1`, as
//! `in_window.rs` says. `qa_audio_*` needs a private sound server too
//! (see its docs). All the media are generated here, with fictional
//! names; no network is used beyond loopback.

// A Wayland subsurface: Linux only (ADR 0035).
#![cfg(target_os = "linux")]

#[path = "in_window_qa/support.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use domain::ids::ChapterId;
use domain::time::Timestamp;
use player::ipc::{MediaTime, SeekPrecision, TrackKind, TrackSelection};
use player::process::{LaunchOptions, MpvBinary};
use player::{Control, Player, PlayerEvent, SeekTo, Snapshot, VideoOutput};
use storage::Store;
use support::{
    ClipSpec, Proc, Shared, capture, children, clip, count, fd_count, helpers, mpvs, quadrants,
    rss_kib, run_window, video_in_place, wait_for, wait_within,
};

use app::services::playback::{Playback, ProgressSink, StoreSink};

const PANEL: u32 = 200;

// --- The rig --------------------------------------------------------

/// A library folder of one work, its database, and playback on the
/// in-window player.
struct Rig {
    _dir: tempfile::TempDir,
    root: PathBuf,
    runtime: PathBuf,
    store: Store,
    playback: Arc<Playback>,
    player: Arc<player::HelperPlayer>,
    events: Arc<Mutex<Vec<PlayerEvent>>>,
    pump: Option<std::thread::JoinHandle<()>>,
}

/// The window player, for when the helper cannot play.
fn fallback(runtime: &Path) -> Option<(MpvBinary, LaunchOptions)> {
    let path = std::env::var_os("PATH");
    let binary = MpvBinary::find_in(None, path.as_deref()).ok()?;
    Some((binary, LaunchOptions::new(runtime, runtime)))
}

impl Rig {
    /// Episodes `files` (made by `make` into the work's folder), scanned
    /// into a new library as the app scans it.
    fn new(
        shared: &Shared,
        make: impl FnOnce(&Path),
        sound: bool,
        with_fallback: bool,
    ) -> Result<Self, String> {
        Self::recording(shared, make, sound, with_fallback, |store| {
            Arc::new(StoreSink(store.clone()))
        })
    }

    /// [`Rig::new`], playback recorded by the sink `sink` makes.
    fn recording(
        shared: &Shared,
        make: impl FnOnce(&Path),
        sound: bool,
        with_fallback: bool,
        sink: impl FnOnce(&Store) -> Arc<dyn ProgressSink>,
    ) -> Result<Self, String> {
        // Not hidden (`.tmpXXXX`): the sandbox grants the files beside an
        // episode only in a folder with no hidden part.
        let dir = tempfile::Builder::new()
            .prefix("qa-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let root = dir.path().join("Anime");
        let work = root.join("Example Show");
        std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        make(&work);
        let runtime = support::runtime_dir(dir.path());
        let store = Store::open(dir.path().join("library.sqlite3")).map_err(|e| e.to_string())?;
        rescan(&store, &root)?;
        let in_window = shared.in_window()?;
        let fallback = if with_fallback {
            fallback(&runtime)
        } else {
            None
        };
        let player = Arc::new(
            in_window
                .player(&runtime, true, sound, fallback)
                .map_err(|e| e.to_string())?,
        );
        let playback = Arc::new(Playback::new(
            Arc::clone(&player) as Arc<dyn Player>,
            store.clone(),
            sink(&store),
            Arc::new(|| Timestamp::from_system_time(std::time::SystemTime::now())),
        ));
        let events = Arc::new(Mutex::new(Vec::new()));
        let pump = pump(&playback, player.events(), &events);
        Ok(Self {
            _dir: dir,
            root,
            runtime,
            store,
            playback,
            player,
            events,
            pump: Some(pump),
        })
    }

    /// The episodes, by number.
    fn episodes(&self) -> Result<Vec<ChapterId>, String> {
        let works = self.store.works(None).map_err(|e| e.to_string())?;
        let mut all = Vec::new();
        for work in works {
            let mut chapters = self.store.chapters(work.id).map_err(|e| e.to_string())?;
            chapters.sort_by_key(|c| c.number);
            all.extend(chapters.into_iter().map(|c| c.id));
        }
        Ok(all)
    }

    fn snapshot(&self) -> Snapshot {
        self.player.snapshot()
    }

    fn position(&self) -> f64 {
        self.snapshot().position.map_or(-1.0, MediaTime::as_secs)
    }

    fn send(&self, control: Control) -> Result<(), String> {
        self.player
            .control(control)
            .map_err(|e| format!("{control:?}: {e:?}"))
    }

    fn seen(&self, what: impl Fn(&PlayerEvent) -> bool) -> bool {
        self.events.lock().unwrap().iter().any(what)
    }

    fn wait_event(&self, what: &str, f: impl Fn(&PlayerEvent) -> bool) -> Result<(), String> {
        wait_for(what, || self.seen(&f)).map_err(|e| format!("{e}; events: {}", self.log()))
    }

    fn clear_events(&self) {
        self.events.lock().unwrap().clear();
    }

    /// The events so far, without states.
    fn log(&self) -> String {
        let events = self.events.lock().unwrap();
        let shown: Vec<String> = events
            .iter()
            .filter(|e| !matches!(e, PlayerEvent::State(_)))
            .map(|e| format!("{e:?}"))
            .collect();
        shown.join(", ")
    }

    /// Plays episode `n` (from 0) and waits for its first frames.
    fn play(&self, shared: &Shared, n: usize) -> Result<(), String> {
        let episodes = self.episodes()?;
        let chapter = *episodes.get(n).ok_or("no such episode")?;
        let surface = shared.in_window()?.surface;
        let before = surface.stats().shown;
        self.playback
            .play_chapter(chapter, "Example Show")
            .map_err(|e| format!("play: {e}"))?;
        wait_for("frames on the subsurface", || {
            surface.showing() && surface.stats().shown >= before + 20
        })
        .map_err(|e| {
            format!(
                "{e}: {:?}; events: {}; warnings:\n{}",
                surface.stats(),
                self.log(),
                support::warnings()
            )
        })
    }

    /// Quits the player as the app does when it quits, and waits for the
    /// pump to end.
    fn finish(mut self) -> Result<(), String> {
        self.playback.quit();
        if let Some(pump) = self.pump.take() {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !pump.is_finished() {
                if Instant::now() > deadline {
                    return Err("the player did not quit within 10 s".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = pump.join();
        }
        Ok(())
    }
}

/// Scans `root` into `store` as the library service does.
fn rescan(store: &Store, root: &Path) -> Result<(), String> {
    let scanned = app::services::scan::scan(root, &app::services::scan::KnownFiles::new())
        .map_err(|e| e.to_string())?;
    store
        .upsert_library(
            scanned,
            Timestamp::from_system_time(std::time::SystemTime::now()),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Follows the player's events into `playback`, as `Playback::follow`
/// does, keeping each for the test.
fn pump(
    playback: &Arc<Playback>,
    events: async_channel::Receiver<PlayerEvent>,
    seen: &Arc<Mutex<Vec<PlayerEvent>>>,
) -> std::thread::JoinHandle<()> {
    let playback = Arc::clone(playback);
    let seen = Arc::clone(seen);
    std::thread::spawn(move || {
        while let Ok(event) = events.recv_blocking() {
            playback.handle(&event);
            let quit = matches!(
                event,
                PlayerEvent::Exited {
                    requested: true,
                    ..
                }
            );
            seen.lock().unwrap().push(event);
            if quit {
                break;
            }
        }
    })
}

fn quad(dir: &Path, name: &str, spec: &ClipSpec) -> PathBuf {
    clip(&dir.join(name), spec)
}

/// Waits until `f` holds of the snapshot.
fn wait_state(rig: &Rig, what: &str, f: impl Fn(&Snapshot) -> bool) -> Result<(), String> {
    wait_for(what, || f(&rig.snapshot())).map_err(|e| format!("{e}: {:?}", rig.snapshot()))
}

fn seek_to(secs: f64) -> Control {
    Control::Seek {
        to: SeekTo::Absolute(MediaTime::from_secs(secs).unwrap()),
        precision: SeekPrecision::Exact,
    }
}

/// No helper or mpv is left below this process, within `limit`.
fn none_left(limit: Duration, when: &str) -> Result<(), String> {
    wait_within(limit, "no helper or mpv left", || {
        helpers().is_empty() && mpvs().is_empty()
    })
    .map_err(|e| format!("{when}: {e}: {:?}", children()))
}

fn no_protocol_error(shared: &Shared) -> Result<(), String> {
    match shared.in_window()?.surface.protocol_error() {
        Some(e) => Err(format!("protocol error: {e}")),
        None => Ok(()),
    }
}

// --- 1. A local file ------------------------------------------------

/// An episode of a library folder plays in the window; a seek lands
/// where asked and frames go on; pause stops the frames and the clock;
/// play starts both again.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_local_file_plays_seeks_pauses_and_resumes() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
            },
            false,
            false,
        )?;
        rig.play(shared, 0)?;
        std::thread::sleep(Duration::from_millis(500));
        video_in_place(shared, PANEL, "at first")?;
        let surface = shared.in_window()?.surface;

        // Seek forward, exactly.
        rig.send(seek_to(20.0))?;
        wait_state(&rig, "the seek", |s| {
            s.position
                .is_some_and(|p| (20.0..23.0).contains(&p.as_secs()))
                && !s.seeking
        })?;
        let shown = surface.stats().shown;
        wait_for("frames after the seek", || {
            surface.stats().shown >= shown + 15
        })?;
        video_in_place(shared, PANEL, "after the seek")?;
        eprintln!("after the seek: {:?}", rig.snapshot().position);

        // And back.
        rig.send(seek_to(2.0))?;
        wait_state(&rig, "the seek back", |s| {
            s.position
                .is_some_and(|p| (2.0..5.0).contains(&p.as_secs()))
                && !s.seeking
        })?;

        // Pause: no new frames, the clock stands.
        rig.send(Control::Pause)?;
        wait_state(&rig, "the pause", |s| s.paused)?;
        std::thread::sleep(Duration::from_millis(300));
        let (shown, at) = (surface.stats().shown, rig.position());
        std::thread::sleep(Duration::from_secs(2));
        let (shown2, at2) = (surface.stats().shown, rig.position());
        eprintln!("paused: frames {shown} -> {shown2}, position {at} -> {at2}");
        if shown2 > shown + 2 {
            return Err(format!("{} frames came while paused", shown2 - shown));
        }
        if (at2 - at).abs() > 0.05 {
            return Err(format!("the clock moved while paused: {at} -> {at2}"));
        }
        // Still on screen while paused.
        video_in_place(shared, PANEL, "paused")?;

        // A seek while paused shows the frame it lands on.
        rig.send(seek_to(10.0))?;
        wait_state(&rig, "the seek while paused", |s| {
            s.position
                .is_some_and(|p| (10.0..10.5).contains(&p.as_secs()))
                && !s.seeking
        })?;
        wait_for("the frame the paused seek landed on", || {
            surface.stats().shown > shown2
        })?;
        let (shown2, at2) = (surface.stats().shown, rig.position());

        // Resume.
        rig.send(Control::Play)?;
        wait_state(&rig, "the resume", |s| !s.paused)?;
        std::thread::sleep(Duration::from_secs(2));
        let (shown3, at3) = (surface.stats().shown, rig.position());
        eprintln!("resumed: frames {shown2} -> {shown3}, position {at2} -> {at3}");
        if shown3 < shown2 + 40 {
            return Err(format!("{} frames in 2 s after resuming", shown3 - shown2));
        }
        if at3 - at2 < 1.5 {
            return Err(format!("the clock moved {:.2} s in 2 s", at3 - at2));
        }
        no_protocol_error(shared)?;
        eprintln!("stats: {:?}", surface.stats());
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 2. The next episode --------------------------------------------

/// The next episode in the same folder plays on the same helper: its
/// sandbox already grants the folder. One in another folder needs a new
/// helper, and the old one is gone, its process group too.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_next_episode_keeps_the_helper_and_another_folder_replaces_it() {
    support::guard();
    run_window(PANEL, |shared| {
        let spec = ClipSpec {
            secs: 10,
            ..ClipSpec::default()
        };
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &spec);
                quad(work, "Example Show - 02.mkv", &spec);
            },
            false,
            false,
        )?;
        rig.play(shared, 0)?;
        let first = helpers();
        if first.len() != 1 {
            return Err(format!("helpers while playing: {first:?}"));
        }
        let helper = first[0].clone();
        let group = support::group(helper.pgid);
        eprintln!("first helper {helper:?}, its group {group:?}");

        // The next one, as the bar's Next does.
        let next = rig.playback.play_next().map_err(|e| e.to_string())?;
        if next.is_none() {
            return Err("no next episode".into());
        }
        let surface = shared.in_window()?.surface;
        let shown = surface.stats().shown;
        wait_for("frames of the next episode", || {
            surface.stats().shown >= shown + 20
        })?;
        let now = helpers();
        if now != first {
            return Err(format!(
                "the next episode changed the helper: {first:?} -> {now:?}"
            ));
        }
        video_in_place(shared, PANEL, "next episode")?;

        // An episode of another work, in another folder.
        let other = rig.root.join("Another Show");
        std::fs::create_dir_all(&other).map_err(|e| e.to_string())?;
        quad(&other, "Another Show - 01.mkv", &spec);
        rescan(&rig.store, &rig.root)?;
        let episodes = rig.episodes()?;
        let new = episodes
            .iter()
            .copied()
            .find(|c| {
                rig.store
                    .chapter(*c)
                    .ok()
                    .flatten()
                    .is_some_and(|f| f.file.path.starts_with("Another Show"))
            })
            .ok_or("no episode of the other work")?;
        let shown = surface.stats().shown;
        rig.playback
            .play_chapter(new, "Another Show")
            .map_err(|e| e.to_string())?;
        wait_for("frames from the new helper", || {
            surface.showing() && surface.stats().shown >= shown + 20
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let after = helpers();
        eprintln!("after the other folder: {after:?}");
        if after.len() != 1 || after[0] == helper {
            return Err(format!("helpers after another folder: {after:?}"));
        }
        if support::alive(&helper) {
            return Err(format!("the old helper {helper:?} still lives"));
        }
        let left: Vec<Proc> = group
            .iter()
            .filter(|p| support::alive(p))
            .cloned()
            .collect();
        if !left.is_empty() {
            return Err(format!("the old helper's group lives on: {left:?}"));
        }
        video_in_place(shared, PANEL, "another folder")?;
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 3. Subtitles and tracks -----------------------------------------

const MAGENTA: [u8; 3] = [255, 0, 255];
const CYAN: [u8; 3] = [0, 255, 255];

/// An `.ass` file beside the episode is found by the scan and played
/// as a track; the embedded subtitle and the second audio track are
/// chosen over IPC, and the picture shows the subtitle chosen.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn qa_external_subtitles_and_track_switches() {
    support::guard();
    run_window(PANEL, |shared| {
        let spec = ClipSpec {
            audio: vec![(440, "jpn"), (880, "eng")],
            embedded_sub: Some(CYAN),
            secs: 120,
            ..ClipSpec::default()
        };
        // Audio tracks are only chosen with an audio output to play them.
        let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
        let _sound = support::SoundServer::start(scratch.path())?;
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &spec);
                std::fs::write(
                    work.join("Example Show - 01.en.ass"),
                    support::ass_box(MAGENTA, 120),
                )
                .unwrap();
            },
            true,
            false,
        )?;
        rig.play(shared, 0)?;
        wait_state(&rig, "the tracks", |s| {
            s.tracks.of_kind(TrackKind::Sub).count() == 2
                && s.tracks.of_kind(TrackKind::Audio).count() == 2
        })?;
        let tracks = rig.snapshot().tracks;
        eprintln!("tracks: {:#?}", tracks.tracks);
        let external = tracks
            .of_kind(TrackKind::Sub)
            .find(|t| t.external)
            .ok_or("the .ass beside the episode is not a track")?
            .id;
        let embedded = tracks
            .of_kind(TrackKind::Sub)
            .find(|t| !t.external)
            .ok_or("no embedded subtitle")?
            .id;
        let audio: Vec<_> = tracks.of_kind(TrackKind::Audio).map(|t| t.id).collect();

        let on_screen = |want: [u8; 3], not: [u8; 3], what: &str| -> Result<(), String> {
            let mut last = (0, 0);
            for _ in 0..15 {
                let c = capture()?;
                last = (count(&c, want), count(&c, not));
                if last.0 > 10_000 && last.1 < 100 {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(format!(
                "{what}: {last:?} px of the wanted and the other colour"
            ))
        };

        // Pick the external one, then the embedded one, then none.
        rig.send(Control::SubtitleTrack(TrackSelection::Id(external)))?;
        wait_state(&rig, "the external subtitle", |s| {
            s.tracks
                .selected(TrackKind::Sub)
                .is_some_and(|t| t.id == external)
        })?;
        on_screen(MAGENTA, CYAN, "the external subtitle")?;
        rig.send(Control::SubtitleTrack(TrackSelection::Id(embedded)))?;
        wait_state(&rig, "the embedded subtitle", |s| {
            s.tracks
                .selected(TrackKind::Sub)
                .is_some_and(|t| t.id == embedded)
        })?;
        on_screen(CYAN, MAGENTA, "the embedded subtitle")?;
        rig.send(Control::SubtitleTrack(TrackSelection::Off))?;
        wait_state(&rig, "no subtitle", |s| {
            s.tracks.selected(TrackKind::Sub).is_none()
        })?;
        std::thread::sleep(Duration::from_millis(600));
        let c = capture()?;
        let (m, cy) = (count(&c, MAGENTA), count(&c, CYAN));
        if m > 100 || cy > 100 {
            return Err(format!("subtitles off, yet {m} magenta and {cy} cyan px"));
        }
        quadrants(&c)?;

        // The second audio track, then the first.
        for id in [audio[1], audio[0]] {
            rig.send(Control::AudioTrack(TrackSelection::Id(id)))?;
            wait_state(&rig, "the audio track", |s| {
                s.tracks
                    .selected(TrackKind::Audio)
                    .is_some_and(|t| t.id == id)
            })?;
            let at = rig.position();
            std::thread::sleep(Duration::from_secs(1));
            if rig.position() - at < 0.5 {
                return Err(format!("playback stalled after the audio switch to {id:?}"));
            }
        }
        let failed: Vec<String> = rig
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, PlayerEvent::Failed { .. }))
            .map(|e| format!("{e:?}"))
            .collect();
        if !failed.is_empty() {
            return Err(format!("controls failed: {failed:?}"));
        }
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 4. A torrent stream ---------------------------------------------

/// The stream server's piece length here.
const PIECE: usize = 256 * 1024;

/// A fictional multi-file .torrent with real piece hashes, so the engine
/// serves its bytes.
fn torrent_of(name: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    use sha1::{Digest as _, Sha1};
    fn bstr(out: &mut Vec<u8>, s: &[u8]) {
        out.extend(format!("{}:", s.len()).bytes());
        out.extend(s);
    }
    let all: Vec<u8> = files.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    let mut info = b"d5:filesl".to_vec();
    for (path, data) in files {
        info.extend(format!("d6:lengthi{}e4:pathl", data.len()).bytes());
        bstr(&mut info, path.as_bytes());
        info.extend(b"ee");
    }
    info.push(b'e');
    bstr(&mut info, b"name");
    bstr(&mut info, name.as_bytes());
    bstr(&mut info, b"piece length");
    info.extend(format!("i{PIECE}e").bytes());
    let pieces: Vec<u8> = all
        .chunks(PIECE)
        .flat_map(|c| Sha1::digest(c).to_vec())
        .collect();
    bstr(&mut info, b"pieces");
    bstr(&mut info, &pieces);
    info.push(b'e');
    let mut out = b"d4:info".to_vec();
    out.extend(info);
    out.push(b'e');
    out
}

/// The engine's streams, as the download service hands them to
/// playback.
struct EngineStreams {
    engine: Arc<torrent::fake::FakeEngine>,
    hashes: Mutex<std::collections::BTreeMap<domain::ids::DownloadId, domain::download::InfoHash>>,
    /// The files each download selects, for those files are added to.
    selected: Mutex<std::collections::BTreeMap<domain::ids::DownloadId, Vec<usize>>>,
    /// Where files added are recorded, as the download service records
    /// them.
    store: Option<Store>,
}

impl app::services::playback::Streams for EngineStreams {
    fn start(
        &self,
        _: domain::ids::DownloadId,
    ) -> Result<(), app::services::downloads::DownloadError> {
        Ok(())
    }

    fn open(
        &self,
        download: domain::ids::DownloadId,
        file: usize,
    ) -> Result<torrent::StreamHandle, app::services::downloads::DownloadError> {
        use torrent::Engine as _;
        let hash = *self
            .hashes
            .lock()
            .unwrap()
            .get(&download)
            .ok_or(app::services::downloads::DownloadError::NotFound)?;
        self.engine
            .stream(hash, file)
            .map_err(app::services::downloads::DownloadError::Engine)
    }

    fn stop(&self, _: domain::ids::DownloadId) {}

    fn keep(
        &self,
        _: domain::ids::DownloadId,
    ) -> Result<(), app::services::downloads::DownloadError> {
        Ok(())
    }

    fn add(
        &self,
        download: domain::ids::DownloadId,
        files: &[(u32, Option<domain::download::AnimeFile>)],
        entries: &[(u32, domain::tracker::RemoteId)],
    ) -> Result<(), app::services::downloads::DownloadError> {
        use torrent::Engine as _;
        let hash = *self
            .hashes
            .lock()
            .unwrap()
            .get(&download)
            .ok_or(app::services::downloads::DownloadError::NotFound)?;
        let mut selected = self.selected.lock().unwrap();
        let all = selected.entry(download).or_default();
        all.extend(files.iter().map(|(i, _)| *i as usize));
        all.sort_unstable();
        all.dedup();
        self.engine
            .select(hash, all)
            .map_err(app::services::downloads::DownloadError::Engine)?;
        if let Some(store) = &self.store {
            store.download_select_anime_files(download, files)?;
            if !entries.is_empty() {
                store.download_set_entries(download, entries)?;
            }
        }
        Ok(())
    }
}

/// A cached download of one episode and its subtitles in `store` and
/// `engine`, its pieces arriving from a fake swarm at `rate` bytes a
/// second after the first `head` bytes.
fn stream_download(
    store: &Store,
    engine: &torrent::fake::FakeEngine,
    episode: &[u8],
    subs: &[u8],
    seed: u8,
) -> Result<(domain::ids::DownloadId, domain::download::InfoHash, usize), String> {
    stream_download_for(store, engine, episode, subs, seed, None)
}

/// [`stream_download`] of episode `seed`, picked for `target`.
fn stream_download_for(
    store: &Store,
    engine: &torrent::fake::FakeEngine,
    episode: &[u8],
    subs: &[u8],
    seed: u8,
    target: Option<domain::download::DownloadTarget>,
) -> Result<(domain::ids::DownloadId, domain::download::InfoHash, usize), String> {
    use domain::download::{
        AnimeFile, DownloadPurpose, DownloadSource, FileRole, NewDownload, NewFile,
    };
    use torrent::Engine as _;
    let video_name = format!("Example Stream - 0{seed}.mkv");
    let subs_name = format!("Example Stream - 0{seed}.en.ass");
    let bytes = torrent_of(
        "Example Stream",
        &[(&video_name, episode), (&subs_name, subs)],
    );
    let metainfo =
        torrent::metainfo::Metainfo::from_torrent(&bytes).map_err(|e| format!("{e:?}"))?;
    let file = |index: u32, name: &str, size: usize, role, companion_of| NewFile {
        index,
        rel_path: PathBuf::from(name),
        size: size as u64,
        selected: true,
        volumes: None,
        anime: Some(AnimeFile {
            role,
            companion_of,
            season: None,
            episodes: (role == FileRole::Video)
                .then(|| domain::episode::EpisodeNumber::whole(u32::from(seed)))
                .flatten()
                .map(domain::episode::EpisodeRange::single),
        }),
    };
    let added = store
        .download_add(
            &NewDownload {
                info_hash: metainfo.info_hashes.primary(),
                kind: domain::library::MediaKind::Anime,
                name: "Example Stream".into(),
                source: DownloadSource::Torrent(bytes.clone()),
                feed: None,
                release_title: format!("Example Stream - 0{seed}"),
                target,
                work: None,
                work_title: Some("Example Stream".into()),
                added_at: Timestamp::from_system_time(std::time::SystemTime::now()),
                purpose: DownloadPurpose::Cache,
            },
            vec![
                file(0, &video_name, episode.len(), FileRole::Video, None),
                file(1, &subs_name, subs.len(), FileRole::Subtitle, Some(0)),
            ],
        )
        .map_err(|e| e.to_string())?;
    let hash = engine
        .add(torrent::AddRequest {
            metainfo,
            selected: vec![0, 1],
            paused: false,
            peers: Vec::new(),
            seeding: None,
            root: torrent::RootKind::Cache,
        })
        .map_err(|e| format!("{e:?}"))?;
    let all = [episode, subs].concat();
    engine.set_data(hash, all).map_err(|e| format!("{e:?}"))?;
    engine.set_peers(hash, 3).map_err(|e| format!("{e:?}"))?;
    Ok((added.id, hash, episode.len()))
}

/// Pieces arriving as from a swarm: the first `head` bytes of the
/// video at once, then `chunk` bytes every 100 ms, the subtitles first.
fn swarm(
    engine: &Arc<torrent::fake::FakeEngine>,
    hash: domain::download::InfoHash,
    len: usize,
    head: usize,
    chunk: usize,
) -> std::thread::JoinHandle<()> {
    let engine = Arc::clone(engine);
    std::thread::spawn(move || {
        let _ = engine.receive(hash, 1, 0..u64::MAX);
        // The tail too, as an engine fetches what the player asks for
        // first: Matroska's index is at the end.
        let _ = engine.receive(hash, 0, len.saturating_sub(head) as u64..len as u64);
        let mut at = 0;
        let mut step = head;
        while at < len {
            let end = (at + step).min(len);
            if engine.receive(hash, 0, at as u64..end as u64).is_err() {
                return;
            }
            at = end;
            step = chunk;
            std::thread::sleep(Duration::from_millis(100));
        }
    })
}

/// A cached episode streams from the engine through Nimbus's local stream
/// server while its pieces still arrive; the helper reaches the server
/// only by the port the sandbox grants (Landlock's TCP rule), so a
/// stream on another server's port needs a new helper.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn qa_a_torrent_stream_plays_in_the_window() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(shared, |_| {}, false, false)?;
        let media = tempfile::Builder::new()
            .prefix("qa-media-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let episode = std::fs::read(quad(
            media.path(),
            "one.mkv",
            &ClipSpec {
                secs: 60,
                noisy: true,
                ..ClipSpec::default()
            },
        ))
        .map_err(|e| e.to_string())?;
        let subs = support::ass_box(MAGENTA, 60).into_bytes();
        eprintln!("the episode: {} bytes", episode.len());

        let engine = Arc::new(torrent::fake::FakeEngine::new());
        let (id, hash, len) = stream_download(&rig.store, &engine, &episode, &subs, 1)?;
        let streams = Arc::new(EngineStreams {
            engine: Arc::clone(&engine),
            hashes: Mutex::new([(id, hash)].into()),
            selected: Mutex::default(),
            store: None,
        });
        rig.playback.set_streams(Arc::clone(&streams) as _);
        // The first MiB, then about five times the clip's rate: the
        // whole file is in only after some 12 s of playing.
        let rate = episode.len() / 60 * 5 / 10;
        let arrivals = swarm(&engine, hash, len, 1024 * 1024, rate.max(512));
        let companions = [app::services::playback::StreamedCompanion {
            file: 1,
            role: domain::library::CompanionRole::Subtitle,
            language: Some("en".into()),
            label: None,
        }];
        let surface = shared.in_window()?.surface;
        let asked = Instant::now();
        rig.playback
            .play_stream(
                id,
                0,
                &companions,
                "Example Stream",
                None,
                &torrent::Cancel::new(),
            )
            .map_err(|e| format!("play_stream: {e}"))?;
        wait_for("frames of the stream", || {
            surface.showing() && surface.stats().shown >= 10
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let status = rig.playback.current().stream;
        eprintln!("first frames {:?} after Play; {status:?}", asked.elapsed());
        if status
            .as_ref()
            .is_none_or(|s| s.phase == torrent::StreamPhase::Complete)
        {
            return Err(format!("the stream was whole before it played: {status:?}"));
        }
        video_in_place(shared, PANEL, "streaming")?;
        let first = helpers();
        eprintln!(
            "streaming on {first:?}; {:?}",
            rig.playback.current().stream
        );
        // The companion subtitles came over the same server.
        wait_state(&rig, "the stream's subtitle track", |s| {
            s.tracks.of_kind(TrackKind::Sub).any(|t| t.external)
        })?;
        let at = rig.position();
        std::thread::sleep(Duration::from_secs(3));
        if rig.position() - at < 2.0 {
            return Err(format!(
                "the stream stalled: {at} -> {}; {:?}",
                rig.position(),
                rig.snapshot()
            ));
        }
        // A seek ahead of what has arrived waits for it, then plays on.
        rig.send(seek_to(45.0))?;
        wait_state(&rig, "the seek in the stream", |s| {
            s.position.is_some_and(|p| p.as_secs() >= 45.0) && !s.seeking && !s.buffering
        })?;
        let shown = surface.stats().shown;
        wait_for("frames after the seek", || {
            surface.stats().shown >= shown + 20
        })?;
        let _ = arrivals.join();

        // A second download on another server: another port.
        let other = Arc::new(torrent::fake::FakeEngine::new());
        let (id2, hash2, len2) = stream_download(&rig.store, &other, &episode, &subs, 2)?;
        let streams2 = Arc::new(EngineStreams {
            engine: Arc::clone(&other),
            hashes: Mutex::new([(id2, hash2)].into()),
            selected: Mutex::default(),
            store: None,
        });
        rig.playback.set_streams(Arc::clone(&streams2) as _);
        other
            .receive(hash2, 0, 0..len2 as u64)
            .map_err(|e| format!("{e:?}"))?;
        other
            .receive(hash2, 1, 0..u64::MAX)
            .map_err(|e| format!("{e:?}"))?;
        let shown = surface.stats().shown;
        rig.playback
            .play_stream(id2, 0, &[], "Example Stream", None, &torrent::Cancel::new())
            .map_err(|e| format!("second play_stream: {e}"))?;
        wait_for("frames of the second stream", || {
            surface.showing() && surface.stats().shown >= shown + 20
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let second = helpers();
        eprintln!("the second stream on {second:?}");
        if second.len() != 1 || first.first() == second.first() {
            return Err(format!(
                "a stream on another port kept the helper: {first:?} -> {second:?}"
            ));
        }
        video_in_place(shared, PANEL, "the second stream")?;
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

/// The fake tracker, listing "Example Stream" (12 episodes) as watching
/// at 3, and the sync engine signed in to it with its lists read.
fn tracked(store: &Store, dir: &Path) -> Result<app::services::sync::Engine, String> {
    use tracker::{ListStatus, MediaKind, UserId, Viewer, fake};
    let fake = Arc::new(fake::FakeTracker::new(Viewer {
        id: UserId(7),
        name: "example-viewer".into(),
        display_adult: None,
        title_language: None,
        avatar: None,
    }));
    fake.put_entry(fake::entry(
        MediaKind::Anime,
        12,
        "Example Stream",
        ListStatus::Current,
        3,
    ));
    let token =
        tracker::AccessToken::parse("fake-session-token-0001").map_err(|e| e.to_string())?;
    let mut engine = app::services::sync::Engine::new(
        store.clone(),
        fake,
        Box::new(app::services::session::Fixed(Some(token))),
        dir.join("backups"),
    );
    engine.cycle(std::time::SystemTime::now());
    Ok(engine)
}

/// A cached stream of episode 4 watched to its end reaches the fake
/// tracker's outbox, with episode 5's stream next: the card is due at
/// the end and the next episode plays. The play button follows mpv
/// throughout: playing after the load, paused and resumed, waiting for
/// data on a seek ahead of the swarm, paused at the end (keep-open), and
/// playing again after the next load.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn qa_a_stream_watched_to_the_end_is_queued_and_the_next_plays() {
    use app::services::playback::{Episode, NextSource, SyncSink};
    use app::ui::now_playing::next::{PlayButton, due, play_button};
    support::guard();
    run_window(PANEL, |shared| {
        let media = tempfile::Builder::new()
            .prefix("qa-media-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let engine_dir = tempfile::Builder::new()
            .prefix("qa-sync-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let sync = Arc::new(Mutex::new(None));
        let made = Arc::clone(&sync);
        let rig = Rig::recording(
            shared,
            |_| {},
            false,
            false,
            |store| {
                let engine = tracked(store, engine_dir.path());
                let sink: Arc<dyn ProgressSink> = match &engine {
                    Ok(e) => Arc::new(SyncSink {
                        store: store.clone(),
                        key: Some(e.key().clone()),
                        signed: e.signed_in_account(),
                        image_hosts: tracker::DEFAULT_IMAGE_HOSTS,
                        sync: None,
                    }),
                    Err(_) => Arc::new(StoreSink(store.clone())),
                };
                *made.lock().unwrap() = Some(engine);
                sink
            },
        )?;
        let engine = sync.lock().unwrap().take().ok_or("no engine")??;
        let key = engine.key().clone();
        let target = domain::download::DownloadTarget {
            tracker: key.clone(),
            remote_id: app::services::convert::to_domain_remote(tracker::RemoteId(12)),
        };
        let episode = std::fs::read(quad(
            media.path(),
            "one.mkv",
            &ClipSpec {
                secs: 70,
                noisy: true,
                ..ClipSpec::default()
            },
        ))
        .map_err(|e| e.to_string())?;
        let subs = support::ass_box(MAGENTA, 70).into_bytes();
        let swarm = Arc::new(torrent::fake::FakeEngine::new());
        let (four, hash4, len) =
            stream_download_for(&rig.store, &swarm, &episode, &subs, 4, Some(target.clone()))?;
        let (five, hash5, len5) =
            stream_download_for(&rig.store, &swarm, &episode, &subs, 5, Some(target))?;
        rig.playback.set_streams(Arc::new(EngineStreams {
            engine: Arc::clone(&swarm),
            hashes: Mutex::new([(four, hash4), (five, hash5)].into()),
            selected: Mutex::default(),
            store: None,
        }) as _);
        let receive = |hash, file, range: std::ops::Range<u64>| {
            swarm
                .receive(hash, file, range)
                .map_err(|e| format!("{e:?}"))
        };
        // Episode 5 is whole; episode 4 has its subtitles, its first
        // fifth and its index at the end.
        receive(hash5, 0, 0..len5 as u64)?;
        receive(hash5, 1, 0..u64::MAX)?;
        receive(hash4, 1, 0..u64::MAX)?;
        let head = (len / 5) as u64;
        receive(hash4, 0, 0..head)?;
        receive(hash4, 0, (len - len / 20) as u64..len as u64)?;

        let surface = shared.in_window()?.surface;
        rig.playback
            .play_stream(
                four,
                0,
                &[],
                "Example Stream",
                None,
                &torrent::Cancel::new(),
            )
            .map_err(|e| format!("play_stream: {e}"))?;
        wait_for("frames of episode 4", || {
            surface.showing() && surface.stats().shown >= 10
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let button =
            |what: &str, want: PlayButton| wait_state(&rig, what, |s| play_button(s) == want);
        button("playing after the load", PlayButton::Pause)?;
        let next = rig.playback.current().next;
        if !matches!(
            next.as_ref().map(|n| &n.source),
            Some(NextSource::Cached { download, file: 0, .. }) if *download == five
        ) {
            return Err(format!("episode 5 is not next: {next:?}"));
        }

        rig.send(Control::Pause)?;
        button("paused", PlayButton::Play)?;
        rig.send(Control::Play)?;
        button("resumed", PlayButton::Pause)?;

        // A seek past what has arrived waits for data, unpaused.
        rig.send(seek_to(50.0))?;
        button("waiting for data", PlayButton::Buffering)?;
        if rig.snapshot().paused {
            return Err("waiting for data reads as paused".into());
        }
        receive(hash4, 0, head..len as u64)?;
        wait_state(&rig, "the seek done", |s| {
            s.position.is_some_and(|p| p.as_secs() >= 50.0) && !s.seeking && !s.buffering
        })?;
        button("playing after the wait", PlayButton::Pause)?;

        rig.clear_events();
        rig.send(seek_to(66.0))?;
        rig.wait_event("the end of episode 4", |e| {
            matches!(e, PlayerEvent::EndReached { .. })
        })?;
        if !due(&rig.snapshot()) {
            return Err(format!(
                "the card is not due at the end: {:?}",
                rig.snapshot()
            ));
        }
        button("paused at the end", PlayButton::Play)?;
        let queued = rig
            .store
            .outbox_dequeue(&key, 10)
            .map_err(|e| e.to_string())?;
        eprintln!("queued: {queued:?}");
        let to_twelve = domain::outbox::OutboxTarget::Remote {
            kind: domain::library::MediaKind::Anime,
            id: app::services::convert::to_domain_remote(tracker::RemoteId(12)),
        };
        if queued.len() != 1 || queued[0].target != to_twelve || queued[0].update.chapters != 4 {
            return Err(format!("not one update to 4 for the entry: {queued:?}"));
        }

        // What the card plays when its count ends.
        let shown = surface.stats().shown;
        rig.playback
            .play_next()
            .map_err(|e| format!("play_next: {e}"))?
            .ok_or("nothing played next")?;
        wait_for("frames of episode 5", || {
            surface.showing() && surface.stats().shown >= shown + 20
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let playing = rig.playback.playing();
        if playing
            != Some(Episode::Streamed {
                download: five,
                file: 0,
            })
        {
            return Err(format!("episode 5 does not play: {playing:?}"));
        }
        button("playing after the next load", PlayButton::Pause)?;
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

/// A cached batch of episodes 4 and 5 with their subtitles, picked for
/// `target`, that fetches episode 4 only, as Play on episode 4 leaves
/// it; all its bytes are in.
fn batch_download(
    store: &Store,
    engine: &torrent::fake::FakeEngine,
    four: &[u8],
    five: &[u8],
    subs: &[u8],
    target: domain::download::DownloadTarget,
) -> Result<(domain::ids::DownloadId, domain::download::InfoHash), String> {
    use domain::download::{
        AnimeFile, DownloadPurpose, DownloadSource, FileRole, NewDownload, NewFile,
    };
    use torrent::Engine as _;
    let names = [
        "Example Stream - 04.mkv",
        "Example Stream - 04.en.ass",
        "Example Stream - 05.mkv",
        "Example Stream - 05.en.ass",
    ];
    let data = [four, subs, five, subs];
    let bytes = torrent_of(
        "Example Stream (Batch)",
        &[
            (names[0], data[0]),
            (names[1], data[1]),
            (names[2], data[2]),
            (names[3], data[3]),
        ],
    );
    let metainfo =
        torrent::metainfo::Metainfo::from_torrent(&bytes).map_err(|e| format!("{e:?}"))?;
    let files = (0u32..4)
        .map(|index| NewFile {
            index,
            rel_path: PathBuf::from(names[index as usize]),
            size: data[index as usize].len() as u64,
            selected: index < 2,
            volumes: None,
            anime: match index {
                0 => Some(AnimeFile {
                    role: FileRole::Video,
                    companion_of: None,
                    season: None,
                    episodes: domain::episode::EpisodeNumber::whole(4)
                        .map(domain::episode::EpisodeRange::single),
                }),
                1 => Some(AnimeFile {
                    role: FileRole::Subtitle,
                    companion_of: Some(0),
                    season: None,
                    episodes: None,
                }),
                _ => None,
            },
        })
        .collect();
    let added = store
        .download_add(
            &NewDownload {
                info_hash: metainfo.info_hashes.primary(),
                kind: domain::library::MediaKind::Anime,
                name: "Example Stream (Batch)".into(),
                source: DownloadSource::Torrent(bytes.clone()),
                feed: None,
                release_title: "Example Stream (Batch)".into(),
                target: Some(target),
                work: None,
                work_title: Some("Example Stream".into()),
                added_at: Timestamp::from_system_time(std::time::SystemTime::now()),
                purpose: DownloadPurpose::Cache,
            },
            files,
        )
        .map_err(|e| e.to_string())?;
    store
        .download_set_state(
            added.id,
            domain::download::DownloadState::Downloading,
            None,
            Timestamp::from_system_time(std::time::SystemTime::now()),
        )
        .map_err(|e| e.to_string())?;
    let hash = engine
        .add(torrent::AddRequest {
            metainfo,
            selected: vec![0, 1],
            paused: false,
            peers: Vec::new(),
            seeding: None,
            root: torrent::RootKind::Cache,
        })
        .map_err(|e| format!("{e:?}"))?;
    engine
        .set_data(hash, data.concat())
        .map_err(|e| format!("{e:?}"))?;
    engine.set_peers(hash, 3).map_err(|e| format!("{e:?}"))?;
    for (file, d) in data.iter().enumerate() {
        engine
            .receive(hash, file, 0..d.len() as u64)
            .map_err(|e| format!("{e:?}"))?;
    }
    Ok((added.id, hash))
}

/// Episode 4 of a cached batch that skips episode 5: the next episode
/// is the batch's own file, and Next streams it from the same torrent,
/// with its subtitles, into the window (ADR 0038, 2026-12-24).
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_the_next_episode_of_a_batch_streams_from_the_same_torrent() {
    use app::services::playback::{Episode, NextSource};
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(shared, |_| {}, false, false)?;
        let media = tempfile::Builder::new()
            .prefix("qa-media-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let clip_of = |name: &str| {
            std::fs::read(quad(
                media.path(),
                name,
                &ClipSpec {
                    secs: 20,
                    ..ClipSpec::default()
                },
            ))
            .map_err(|e| e.to_string())
        };
        let (four, five) = (clip_of("four.mkv")?, clip_of("five.mkv")?);
        let subs = support::ass_box(MAGENTA, 20).into_bytes();
        let target = domain::download::DownloadTarget {
            tracker: domain::tracker::TrackerKey::new("example-tracker")
                .map_err(|e| e.to_string())?,
            remote_id: app::services::convert::to_domain_remote(tracker::RemoteId(12)),
        };
        let engine = Arc::new(torrent::fake::FakeEngine::new());
        let (batch, hash) = batch_download(&rig.store, &engine, &four, &five, &subs, target)?;
        rig.playback.set_streams(Arc::new(EngineStreams {
            engine: Arc::clone(&engine),
            hashes: Mutex::new([(batch, hash)].into()),
            selected: Mutex::new([(batch, vec![0, 1])].into()),
            store: Some(rig.store.clone()),
        }) as _);
        let companion = |file| app::services::playback::StreamedCompanion {
            file,
            role: domain::library::CompanionRole::Subtitle,
            language: Some("en".into()),
            label: None,
        };
        let surface = shared.in_window()?.surface;
        rig.playback
            .play_stream(
                batch,
                0,
                &[companion(1)],
                "Example Stream – 4",
                None,
                &torrent::Cancel::new(),
            )
            .map_err(|e| format!("play_stream: {e}"))?;
        wait_for("frames of episode 4", || {
            surface.showing() && surface.stats().shown >= 10
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let next = rig.playback.current().next;
        if !matches!(
            next.as_ref().map(|n| &n.source),
            Some(NextSource::Torrent { download, file: 2, companions, .. })
                if *download == batch && *companions == [companion(3)]
        ) {
            return Err(format!("the batch's episode 5 is not next: {next:?}"));
        }
        let shown = surface.stats().shown;
        rig.playback
            .play_next()
            .map_err(|e| format!("play_next: {e}"))?
            .ok_or("nothing played next")?;
        wait_for("frames of episode 5", || {
            surface.showing() && surface.stats().shown >= shown + 20
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        let playing = rig.playback.playing();
        if playing
            != Some(Episode::Streamed {
                download: batch,
                file: 2,
            })
        {
            return Err(format!("episode 5 of the batch does not play: {playing:?}"));
        }
        let files = rig.store.download_files(batch).map_err(|e| e.to_string())?;
        if !files.iter().all(|f| f.selected) {
            return Err(format!("episode 5 was not added to the batch: {files:?}"));
        }
        wait_state(&rig, "episode 5's subtitle track", |s| {
            s.tracks.of_kind(TrackKind::Sub).any(|t| t.external)
        })?;
        video_in_place(shared, PANEL, "the batch's next episode")?;
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 5. Resizes, maximise, fullscreen, scale --------------------------

/// The area resized 60 times in a second, niri changing the window's
/// width back and forth, fullscreen on and off, and the output's scale
/// at 1.25: the video stays in the area, frames go on, GPUI goes on
/// drawing, and no protocol error ends the connection.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_resize_storm_fullscreen_and_fractional_scale() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(
                    work,
                    "Example Show - 01.mkv",
                    &ClipSpec {
                        secs: 120,
                        ..ClipSpec::default()
                    },
                );
            },
            false,
            false,
        )?;
        let idle = shared.frames.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(1));
        eprintln!(
            "GPUI frames in 1 s before playing: {}",
            shared.frames.load(Ordering::SeqCst) - idle
        );
        rig.play(shared, 0)?;
        let surface = shared.in_window()?.surface;
        let check = |what: &str, panel: u32| -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(800));
            video_in_place(shared, panel, what)?;
            no_protocol_error(shared)?;
            let (shown, drawn) = (surface.stats().shown, shared.frames.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_secs(1));
            let (shown2, drawn2) = (surface.stats().shown, shared.frames.load(Ordering::SeqCst));
            eprintln!(
                "{what}: {} video frames, {} GPUI frames in 1 s; viewport {:?} scale {}; {:?}",
                shown2 - shown,
                drawn2 - drawn,
                shared.viewport(),
                shared.scale(),
                surface.stats()
            );
            if shown2 - shown < 20 || drawn2 - drawn < 20 {
                return Err(format!(
                    "{what}: {} video and {} GPUI frames in 1 s",
                    shown2 - shown,
                    drawn2 - drawn
                ));
            }
            Ok(())
        };

        // The area, 60 times in a second.
        for i in 0..60u32 {
            shared.panel.store(PANEL + (i * 37) % 500, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(16));
        }
        shared.panel.store(PANEL, Ordering::SeqCst);
        check("after the area storm", PANEL)?;

        // The window, by the compositor.
        let windows = support::niri(&["windows"])?;
        eprintln!("niri windows: {windows}");
        for i in 0..20 {
            let width = if i % 2 == 0 { "60%" } else { "100%" };
            support::niri(&["action", "set-column-width", width])?;
            std::thread::sleep(Duration::from_millis(50));
        }
        support::niri(&["action", "set-column-width", "70%"])?;
        check("after the window storm, at 70%", PANEL)?;
        support::niri(&["action", "maximize-column"])?;
        check("maximised", PANEL)?;

        support::niri(&["action", "fullscreen-window"])?;
        check("fullscreen", PANEL)?;
        support::niri(&["action", "fullscreen-window"])?;
        check("fullscreen and back", PANEL)?;

        let outputs = support::niri(&["outputs"])?;
        eprintln!("niri outputs: {outputs}");
        support::niri(&["output", "winit", "scale", "1.25"])?;
        wait_for("the window at scale 1.25", || {
            (shared.scale() - 1.25).abs() < 0.01
        })?;
        check("at scale 1.25", PANEL)?;
        for i in 0..30u32 {
            shared.panel.store(PANEL + (i * 53) % 400, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(16));
        }
        shared.panel.store(PANEL + 101, Ordering::SeqCst);
        check("an odd area at scale 1.25", PANEL + 101)?;
        support::niri(&["action", "fullscreen-window"])?;
        check("fullscreen at scale 1.25", PANEL + 101)?;
        support::niri(&["action", "fullscreen-window"])?;
        support::niri(&["output", "winit", "scale", "1"])?;
        wait_for("the window at scale 1", || {
            (shared.scale() - 1.0).abs() < 0.01
        })?;
        check("back at scale 1", PANEL + 101)?;
        let stats = surface.stats();
        eprintln!("final: {stats:?}");
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 6. Where video plays --------------------------------------------

/// Settings → Player → Video switched between the window and a window
/// of its own, as the services do it: the player is made again once
/// nothing plays, the old one let go. Each switch leaves no player of
/// the other kind behind, the subsurface is free when mpv has its own
/// window, and video comes back to the window after.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn qa_switching_where_video_plays() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
                quad(work, "Example Show - 02.mkv", &ClipSpec::default());
            },
            false,
            true,
        )?;
        let surface = shared.in_window()?.surface;
        rig.play(shared, 0)?;
        let helper = helpers();

        // "A window of its own", chosen while playing: it waits until
        // nothing plays (Services::start_playback); then the player is
        // let go and made again.
        rig.playback.stop();
        wait_state(&rig, "the stop", |s| s.load.is_none())?;
        let Rig {
            _dir,
            root: _,
            runtime,
            store,
            playback,
            player,
            events: _,
            pump: pumping,
        } = rig;
        playback.let_go();
        drop(playback);
        drop(player);
        if let Some(pumping) = pumping {
            let _ = pumping.join();
        }
        none_left(Duration::from_secs(5), "after letting the helper player go")?;
        if surface.live() || surface.showing() {
            return Err(format!(
                "the subsurface still has a session after its player went: live {} showing {}",
                surface.live(),
                surface.showing()
            ));
        }
        eprintln!("the helper {helper:?} is gone");

        let (binary, options) = fallback(&runtime).ok_or("no mpv for the window player")?;
        let window: Arc<dyn Player> =
            Arc::new(player::MpvPlayer::new(binary, options).map_err(|e| e.to_string())?);
        let separate = Arc::new(Playback::new(
            Arc::clone(&window),
            store.clone(),
            Arc::new(StoreSink(store.clone())),
            Arc::new(|| Timestamp::from_system_time(std::time::SystemTime::now())),
        ));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let pumped = pump(&separate, window.events(), &seen);
        let episodes = {
            let work = store.works(None).map_err(|e| e.to_string())?[0].id;
            let mut c = store.chapters(work).map_err(|e| e.to_string())?;
            c.sort_by_key(|c| c.number);
            c.into_iter().map(|c| c.id).collect::<Vec<_>>()
        };
        separate
            .play_chapter(episodes[1], "Example Show")
            .map_err(|e| e.to_string())?;
        wait_for("mpv in its own window", || {
            window
                .snapshot()
                .position
                .is_some_and(|p| p.as_secs() > 1.0)
        })?;
        let mpv = mpvs();
        eprintln!("mpv in its own window: {mpv:?}; helpers {:?}", helpers());
        if mpv.len() != 1 || !helpers().is_empty() {
            return Err(format!("players: mpv {mpv:?}, helpers {:?}", helpers()));
        }
        if surface.live() || surface.showing() {
            return Err("the subsurface shows while mpv has its own window".into());
        }
        // Back to the window, between plays.
        separate.stop();
        wait_for("the window player's stop", || {
            window.snapshot().load.is_none()
        })?;
        separate.let_go();
        drop(separate);
        drop(window);
        let _ = pumped.join();
        none_left(Duration::from_secs(5), "after letting mpv go")?;

        let in_window = shared.in_window()?;
        let back: Arc<dyn Player> = Arc::new(
            in_window
                .player(&runtime, true, false, fallback(&runtime))
                .map_err(|e| e.to_string())?,
        );
        let again = Arc::new(Playback::new(
            Arc::clone(&back),
            store.clone(),
            Arc::new(StoreSink(store.clone())),
            Arc::new(|| Timestamp::from_system_time(std::time::SystemTime::now())),
        ));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let pumped = pump(&again, back.events(), &seen);
        let shown = surface.stats().shown;
        again
            .play_chapter(episodes[0], "Example Show")
            .map_err(|e| e.to_string())?;
        wait_for("frames in the window again", || {
            surface.showing() && surface.stats().shown >= shown + 20
        })
        .map_err(|e| format!("{e}: {:?}; {:?}", surface.stats(), seen.lock().unwrap()))?;
        video_in_place(shared, PANEL, "back in the window")?;
        if !mpvs().is_empty() {
            return Err(format!("an mpv is left: {:?}", mpvs()));
        }
        no_protocol_error(shared)?;
        again.quit();
        let _ = pumped.join();
        drop(again);
        drop(back);
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 7. A killed helper -----------------------------------------------

/// A helper killed while it plays, by the watchdog's path and by a
/// signal from outside (a crash): GPUI goes on drawing, the video goes,
/// and the next Play plays: in mpv's own window after the watchdog's
/// kill (for good), and as the design says after a crash.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_a_killed_helper_and_play_again() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
                quad(work, "Example Show - 02.mkv", &ClipSpec::default());
            },
            false,
            true,
        )?;
        let surface = shared.in_window()?.surface;
        rig.play(shared, 0)?;

        // A crash: SIGKILL from outside.
        let first = helpers();
        let victim = first.first().ok_or("no helper")?.clone();
        rig.clear_events();
        support::signal(&victim, rustix::process::Signal::KILL)?;
        rig.wait_event("the crashed helper's exit", |e| {
            matches!(e, PlayerEvent::Exited { .. })
        })?;
        wait_for("the video gone after the crash", || !surface.showing())?;
        let drawn = shared.frames.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(1));
        let drawn = shared.frames.load(Ordering::SeqCst) - drawn;
        if drawn < 20 {
            return Err(format!(
                "GPUI drew {drawn} frames in the second after the crash"
            ));
        }
        eprintln!("after the crash: {}", rig.log());
        if support::alive(&victim) {
            return Err("the killed helper lives".into());
        }

        // Play again after the crash.
        rig.clear_events();
        let shown = surface.stats().shown;
        rig.playback
            .play_chapter(rig.episodes()?[1], "Example Show")
            .map_err(|e| e.to_string())?;
        wait_for("a player after the crash", || {
            (surface.showing() && surface.stats().shown >= shown + 20) || !mpvs().is_empty()
        })
        .map_err(|e| format!("{e}; {}", rig.log()))?;
        std::thread::sleep(Duration::from_secs(1));
        let after_crash = if mpvs().is_empty() {
            "the helper"
        } else {
            "mpv's window"
        };
        eprintln!(
            "after the crash, Play went to {after_crash}: helpers {:?} mpv {:?}; {}",
            helpers(),
            mpvs(),
            rig.log()
        );
        if after_crash == "the helper" {
            video_in_place(shared, PANEL, "a new helper after the crash")?;
        }

        // The watchdog's kill, of a helper if one plays.
        if after_crash == "the helper" {
            rig.clear_events();
            surface.kill_helper();
            rig.wait_event("the watchdog's kill", |e| {
                matches!(e, PlayerEvent::Exited { killed: true, .. })
            })?;
            wait_for("the video gone after the kill", || !surface.showing())?;
            rig.clear_events();
            rig.playback
                .play_chapter(rig.episodes()?[0], "Example Show")
                .map_err(|e| e.to_string())?;
            rig.wait_event("the window player in its place", |e| {
                matches!(e, PlayerEvent::Output(VideoOutput::Window))
            })?;
            wait_for("mpv in its own window", || {
                rig.snapshot().position.is_some_and(|p| p.as_secs() > 1.0)
            })?;
            if mpvs().len() != 1 || !helpers().is_empty() {
                return Err(format!(
                    "after the kill: mpv {:?}, helpers {:?}",
                    mpvs(),
                    helpers()
                ));
            }
        }
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")?;
        // mpv's own window covered ours (a new column in niri, which
        // then sends ours no frame callbacks); once it is gone, GPUI
        // draws again.
        std::thread::sleep(Duration::from_millis(500));
        let drawn = shared.frames.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(1));
        let drawn = shared.frames.load(Ordering::SeqCst) - drawn;
        if drawn < 20 {
            return Err(format!("GPUI drew {drawn} frames in the last second"));
        }
        Ok(())
    });
}

// --- 8. Quitting while playing ----------------------------------------

/// The app quits while it plays, as Nimbus does: the subsurface is shut
/// down and the player told to quit when the app quits, and the process
/// then exits without waiting for anything. It must exit within a few
/// seconds and leave no helper, bubblewrap or mpv behind, and the
/// compositor must have seen no protocol error. The playing app is this
/// test binary run again (`qa_quit_child`), watched from here.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_quitting_while_playing() {
    support::guard();
    let dir = tempfile::Builder::new()
        .prefix("qa-quit-")
        .tempdir()
        .unwrap();
    for mode in ["exit", "gentle", "close"] {
        let gentle = mode;
        let marks = dir.path().join(mode);
        std::fs::create_dir_all(&marks).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "qa_quit_child", "--nocapture"])
            .env("QA_CHILD", &marks)
            .env("QA_CHILD_MODE", mode)
            .spawn()
            .unwrap();
        let pid = child.id();
        // Its processes, recorded while it plays.
        let deadline = Instant::now() + Duration::from_secs(90);
        while !marks.join("playing").exists() {
            assert!(Instant::now() < deadline, "the child never played");
            assert!(child.try_wait().unwrap().is_none(), "the child ended early");
            std::thread::sleep(Duration::from_millis(50));
        }
        let below = support::descendants(pid);
        eprintln!("the playing app's processes: {below:?}");
        assert!(
            below.iter().any(|p| p.comm == "helper"),
            "no helper below the child: {below:?}"
        );
        std::fs::write(marks.join("quit"), b"").unwrap();
        let asked = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if asked.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                panic!("the app did not exit within 10 s of quitting ({gentle})");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let took = asked.elapsed();
        eprintln!("{gentle}: exited {status:?} {took:?} after the quit");
        // Its processes, now orphans if anything is left.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut left: Vec<Proc>;
        loop {
            left = below
                .iter()
                .filter(|p| support::alive(p))
                .cloned()
                .collect();
            if left.is_empty() || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let gone_after = asked.elapsed();
        assert!(
            left.is_empty(),
            "left behind 5 s after the app exited ({gentle}): {left:?}"
        );
        eprintln!("{gentle}: everything gone {gone_after:?} after the quit");
        let log = std::fs::read_to_string(marks.join("log")).unwrap_or_default();
        assert!(status.success(), "the app failed: {log}");
        assert!(
            !log.contains("protocol error"),
            "a protocol error at quit: {log}"
        );
    }
    let out = std::env::var_os("HC_OUT").unwrap();
    let niri = std::fs::read_to_string(Path::new(&out).join("niri.log")).unwrap_or_default();
    let bad: Vec<&str> = niri
        .lines()
        .filter(|l| l.contains("protocol error") || l.contains("Protocol error"))
        .collect();
    assert!(bad.is_empty(), "niri saw protocol errors: {bad:?}");
}

/// SIGTERM, then SIGINT, while the app plays: each quits as Ctrl-Q does
/// (`shell::quit_on_signals`). The process exits within about half a
/// second, and its helper, bubblewrap and mpv are gone a second after
/// the signal. Before, a signal ended the process at once and the helper
/// lived on for seconds, until it saw its pipe close.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_a_signal_quits_while_playing() {
    support::guard();
    let dir = tempfile::Builder::new()
        .prefix("qa-signal-")
        .tempdir()
        .unwrap();
    for name in ["TERM", "INT"] {
        let marks = dir.path().join(name);
        std::fs::create_dir_all(&marks).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "qa_quit_child", "--nocapture"])
            .env("QA_CHILD", &marks)
            .env("QA_CHILD_MODE", "signal")
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(90);
        while !marks.join("playing").exists() {
            assert!(Instant::now() < deadline, "the child never played");
            assert!(child.try_wait().unwrap().is_none(), "the child ended early");
            std::thread::sleep(Duration::from_millis(50));
        }
        let below = support::descendants(pid);
        assert!(
            below.iter().any(|p| p.comm == "helper"),
            "no helper below the child: {below:?}"
        );
        let sent = Instant::now();
        let status = std::process::Command::new("/usr/bin/kill")
            .args([format!("-{name}"), pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "kill -{name} failed");
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if sent.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                panic!("the app did not exit within 10 s of SIG{name}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let exited = sent.elapsed();
        eprintln!("SIG{name}: exited {status:?} {exited:?} after the signal");
        std::thread::sleep(Duration::from_secs(1).saturating_sub(sent.elapsed()));
        let left: Vec<Proc> = below
            .iter()
            .filter(|p| support::alive(p))
            .cloned()
            .collect();
        assert!(left.is_empty(), "left 1 s after SIG{name}: {left:?}");
        let log = std::fs::read_to_string(marks.join("log")).unwrap_or_default();
        assert!(
            status.success(),
            "SIG{name} killed the app rather than quitting it ({status:?}): {log}"
        );
        assert!(
            exited < Duration::from_millis(1500),
            "SIG{name}: the app took {exited:?} to exit"
        );
    }
}

/// The playing app for `qa_quitting_while_playing`; nothing without
/// `QA_CHILD`.
#[test]
#[ignore = "run by qa_quitting_while_playing"]
fn qa_quit_child() {
    let Some(marks) = std::env::var_os("QA_CHILD").map(PathBuf::from) else {
        return;
    };
    support::guard();
    let mode = std::env::var("QA_CHILD_MODE").unwrap_or_default();
    let gentle = mode == "gentle";
    let close = mode == "close";
    let signal = mode == "signal";
    let rig: Arc<Mutex<Option<Rig>>> = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&rig);
    let quitting = Arc::clone(&rig);
    let m = marks.clone();
    // Written when the app quits: a signal's quit ends the script.
    let quit_mark = marks.join("app-quit");
    // As the shell's quit handler: the subsurface goes before GPUI's
    // connection.
    let surface: Arc<Mutex<Option<video::VideoSurface>>> = Arc::default();
    let (shown, shut) = (Arc::clone(&surface), Arc::clone(&surface));
    let outcome = support::run_window_with(
        PANEL,
        move |cx| {
            // As the services: the player quits when the app does.
            let quit_mark = quit_mark.clone();
            cx.on_app_quit(move |_| {
                if let Some(rig) = quitting.lock().unwrap().as_ref() {
                    rig.playback.quit();
                }
                if let Some(surface) = shut.lock().unwrap().as_ref() {
                    surface.shutdown();
                }
                let _ = std::fs::write(&quit_mark, b"");
                async {}
            })
            .detach();
            if signal {
                // As the shell: a signal quits as Ctrl-Q does, which
                // saves the window's geometry first.
                cx.set_global(app::prefs::Prefs::new(
                    app::settings::SettingsStore::memory(),
                ));
                app::shell::quit_on_signals(cx);
            }
        },
        move |shared| {
            let playing = Rig::new(
                shared,
                |work| {
                    quad(work, "Example Show - 01.mkv", &ClipSpec::default());
                },
                false,
                false,
            )?;
            playing.play(shared, 0)?;
            *shown.lock().unwrap() = Some(shared.in_window()?.surface);
            let playback = Arc::clone(&playing.playback);
            *kept.lock().unwrap() = Some(playing);
            std::fs::write(m.join("playing"), b"").map_err(|e| e.to_string())?;
            wait_within(Duration::from_secs(60), "the quit", || {
                m.join("quit").exists() || m.join("app-quit").exists()
            })?;
            if signal {
                // The app quit on its own: nothing more to do.
                return Ok(());
            }
            let error = shared.in_window()?.surface.protocol_error();
            if let Some(e) = error {
                return Err(format!("protocol error: {e}"));
            }
            if close {
                // The compositor closes the window, as its close button
                // or key does: the shell's handlers shut the subsurface
                // and quit.
                shared.keep_surface.store(true, Ordering::SeqCst);
                // The parent sees whether the app then quits.
                return support::niri(&["action", "close-window"]).map(drop);
            }
            // The app's quit: on_app_quit tells the player to quit, the
            // subsurface is shut down, then GPUI quits.
            playback.quit();
            Ok(())
        },
    );
    let log = match &outcome {
        Ok(()) => "ok".to_owned(),
        Err(e) => e.clone(),
    };
    let _ = std::fs::write(marks.join("log"), &log);
    if gentle {
        // Everything dropped, as when the app's globals go.
        drop(rig.lock().unwrap().take());
        std::process::exit(i32::from(outcome.is_err()));
    }
    // As main returning: no destructors for what the app still holds.
    std::mem::forget(rig);
    std::process::exit(i32::from(outcome.is_err()));
}

// --- 9. Audio ---------------------------------------------------------

/// The helper plays sound through the `PipeWire` socket it is granted: a
/// playback stream appears in the (private, null-sink-only) sound server,
/// linked and running; its graph cycles finish while it plays and stop
/// while paused, and the clock moves at real time. Nothing is recorded.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim, the helper, pipewire and wireplumber"]
fn qa_audio_goes_to_pipewire() {
    support::guard();
    run_window(PANEL, |shared| {
        let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
        let sound = support::SoundServer::start(scratch.path())?;
        let rig = Rig::new(
            shared,
            |work| {
                quad(
                    work,
                    "Example Show - 01.mkv",
                    &ClipSpec {
                        secs: 60,
                        audio: vec![(440, "jpn")],
                        ..ClipSpec::default()
                    },
                );
            },
            true,
            false,
        )?;
        rig.play(shared, 0)?;
        wait_state(&rig, "the audio track", |s| {
            s.tracks.selected(TrackKind::Audio).is_some()
        })?;
        let mut streams = Vec::new();
        wait_for("a playback stream in the sound server", || {
            streams = sound.streams().unwrap_or_default();
            streams.iter().any(|(_, _, state)| state == "running")
        })
        .map_err(|e| format!("{e}: {streams:?}"))?;
        sound.only_ours()?;
        let (stream, props, _) = streams
            .iter()
            .find(|(_, _, s)| s == "running")
            .cloned()
            .ok_or("no running stream")?;
        eprintln!("the helper's stream {stream}: {props}");
        if streams.len() != 1 {
            return Err(format!("{} playback streams: {streams:?}", streams.len()));
        }

        let (finished, moved) = sound.profile(50)?;
        let at = rig.position();
        eprintln!("playing: cycles finished {finished:?}, the clock moved {moved} frames");
        let ours = finished.get(&stream).copied().unwrap_or(0);
        if ours < 45 || moved < 40 * 1024 {
            return Err(format!(
                "playing, the stream finished {ours} of 50 cycles; the clock moved {moved}"
            ));
        }
        std::thread::sleep(Duration::from_secs(2));
        let played = rig.position() - at;
        if !(1.0..4.0).contains(&played) {
            return Err(format!("the clock moved {played:.2} s in about 3 s"));
        }

        // Paused: the stream stops taking cycles.
        rig.send(Control::Pause)?;
        wait_state(&rig, "the pause", |s| s.paused)?;
        std::thread::sleep(Duration::from_millis(500));
        let (finished, _) = sound.profile(20).unwrap_or_default();
        let paused = finished.get(&stream).copied().unwrap_or(0);
        let state = sound
            .streams()?
            .into_iter()
            .find(|(id, _, _)| *id == stream)
            .map(|(_, _, s)| s);
        eprintln!("paused: the stream finished {paused} cycles; state {state:?}");
        if paused > 2 {
            return Err(format!("paused, the stream still finished {paused} cycles"));
        }
        rig.send(Control::Play)?;
        wait_state(&rig, "the resume", |s| !s.paused)?;
        std::thread::sleep(Duration::from_millis(500));
        let (finished, _) = sound.profile(30)?;
        let resumed = finished.get(&stream).copied().unwrap_or(0);
        eprintln!("resumed: the stream finished {resumed} of 30 cycles");
        if resumed < 25 {
            return Err(format!(
                "resumed, the stream finished {resumed} of 30 cycles"
            ));
        }
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")?;
        drop(sound);
        Ok(())
    });
}

// --- 10. A long run ---------------------------------------------------

/// Ten minutes of 1080p60 in the window: frames keep coming at the
/// clip's rate, and neither Nimbus's nor the helper's descriptors or
/// memory grow. `QA_LONG_SECS` shortens it.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper; ten minutes"]
fn qa_long_run_1080p60() {
    support::guard();
    let secs: u64 = std::env::var("QA_LONG_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    run_window(PANEL, move |shared| {
        let clip_secs = u32::try_from(secs + 30).unwrap_or(630);
        let rig = Rig::new(
            shared,
            |work| {
                quad(
                    work,
                    "Example Show - 01.mkv",
                    &ClipSpec {
                        width: 1920,
                        height: 1080,
                        fps: 60,
                        secs: clip_secs,
                        pattern: true,
                        ..ClipSpec::default()
                    },
                );
            },
            false,
            false,
        )?;
        rig.play(shared, 0)?;
        let surface = shared.in_window()?.surface;
        let helper = helpers().first().cloned().ok_or("no helper")?;
        let me = std::process::id();
        let sample = || {
            (
                fd_count(me),
                rss_kib(me),
                fd_count(helper.pid),
                rss_kib(helper.pid),
                surface.stats(),
            )
        };
        // Warm up: the first minute fills caches and pools.
        std::thread::sleep(Duration::from_secs(secs.min(60) / 2));
        let start = sample();
        let started = Instant::now();
        let mut samples = vec![start];
        eprintln!(
            "t=0: app fds {} rss {} KiB, helper fds {} rss {} KiB",
            start.0, start.1, start.2, start.3
        );
        while started.elapsed() < Duration::from_secs(secs) {
            std::thread::sleep(Duration::from_secs(30).min(Duration::from_secs(secs)));
            let s = sample();
            eprintln!(
                "t={:>3}: app fds {} rss {} KiB, helper fds {} rss {} KiB, shown {}, not ready {}, held {}",
                started.elapsed().as_secs(),
                s.0,
                s.1,
                s.2,
                s.3,
                s.4.shown,
                s.4.not_ready,
                s.4.held
            );
            if !support::alive(&helper) {
                return Err(format!("the helper died at {:?}", started.elapsed()));
            }
            samples.push(s);
        }
        let end = *samples.last().unwrap();
        let elapsed = started.elapsed().as_secs_f64();
        #[expect(clippy::cast_precision_loss)]
        let fps = (end.4.shown - start.4.shown) as f64 / elapsed;
        eprintln!(
            "{fps:.1} frames a second over {elapsed:.0} s; final {:?}",
            end.4
        );
        if fps < 54.0 {
            return Err(format!("{fps:.1} frames a second of a 60 fps clip"));
        }
        if end.0 > start.0 + 8 || end.2 > start.2 + 8 {
            return Err(format!(
                "descriptors grew: app {} -> {}, helper {} -> {}",
                start.0, end.0, start.2, end.2
            ));
        }
        // Memory: within 15 % (and 64 MiB) of the start.
        let grew = |a: u64, b: u64| b > a + (a * 15 / 100).max(64 * 1024);
        if grew(start.1, end.1) || grew(start.3, end.3) {
            return Err(format!(
                "memory grew: app {} -> {} KiB, helper {} -> {} KiB",
                start.1, end.1, start.3, end.3
            ));
        }
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- GPUI's frame rate while video plays --------------------------------

/// GPUI's frames and the video's frames shown, in one second.
fn rates(shared: &Shared, surface: &video::VideoSurface) -> (u64, u64) {
    let (drawn, shown) = (shared.frames.load(Ordering::SeqCst), surface.stats().shown);
    std::thread::sleep(Duration::from_secs(1));
    (
        shared.frames.load(Ordering::SeqCst) - drawn,
        surface.stats().shown - shown,
    )
}

/// GPUI's frames in one second.
fn gpui_rate(shared: &Shared) -> u64 {
    let before = shared.frames.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(1));
    shared.frames.load(Ordering::SeqCst) - before
}

/// While video plays in the window, nothing of ours holds GPUI's frames
/// back: GPUI's frames and the video's add up to what the compositor
/// draws in a second when idle.
///
/// They add up, rather than GPUI keeping its own rate, because of the
/// harness: niri's winit backend draws the output once for every commit
/// that comes, each draw taking one refresh of the parent, and sends
/// frame callbacks only after a draw. So each subsurface commit takes
/// one of GPUI's frames: measured, GPUI drew 60 − the video's rate (5,
/// 10, 15, 24 and 30 fps clips) and 60 with the subsurface kept in sync
/// mode. niri's tty backend gathers the commits of one refresh into one
/// draw (`RedrawState::WaitingForVBlank`) and sends the frame callbacks
/// once a refresh, so on a desktop GPUI keeps its rate; that is read in
/// niri 26.04's source, not measured here.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_video_in_the_window_holds_back_no_ui_frames() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
                quad(
                    work,
                    "Example Show - 02.mkv",
                    &ClipSpec {
                        fps: 15,
                        ..ClipSpec::default()
                    },
                );
            },
            false,
            false,
        )?;
        let surface = shared.in_window()?.surface;
        std::thread::sleep(Duration::from_millis(500));
        let idle = gpui_rate(shared);
        let mut seen = Vec::new();
        for (episode, fps) in [(0, 30), (1, 15)] {
            rig.play(shared, episode)?;
            std::thread::sleep(Duration::from_millis(500));
            let (drawn, shown) = rates(shared, &surface);
            eprintln!(
                "a {fps} fps video: GPUI drew {drawn} and the video showed {shown} frames \
                 in 1 s; {idle} when idle"
            );
            seen.push((fps, drawn, shown));
        }
        rig.send(Control::Pause)?;
        wait_state(&rig, "the pause", |s| s.paused)?;
        std::thread::sleep(Duration::from_millis(500));
        let paused = gpui_rate(shared);
        eprintln!("paused: GPUI drew {paused}");
        rig.finish()?;
        for (fps, drawn, shown) in seen {
            if drawn + shown + 8 < idle || shown + 3 < fps {
                return Err(format!(
                    "a {fps} fps video: GPUI drew {drawn} and the video showed {shown} \
                     frames in 1 s, {idle} when idle"
                ));
            }
        }
        if paused + 8 < idle {
            return Err(format!(
                "paused, GPUI drew {paused} frames in 1 s, {idle} when idle"
            ));
        }
        Ok(())
    });
}

// --- Subtitles in a system font -----------------------------------------

const YELLOW: [u8; 3] = [255, 255, 0];

/// A text subtitle beside the episode, in a font of the system's: the
/// helper's sandbox can read the system fonts, so the line shows.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_text_subtitles_show_in_a_system_font() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
                std::fs::write(
                    work.join("Example Show - 01.en.ass"),
                    support::ass_text(YELLOW, "MMMM", 30),
                )
                .unwrap();
            },
            false,
            false,
        )?;
        rig.play(shared, 0)?;
        let sub = rig
            .snapshot()
            .tracks
            .of_kind(TrackKind::Sub)
            .find(|t| t.external)
            .map(|t| t.id)
            .ok_or("no external subtitle track")?;
        rig.send(Control::SubtitleTrack(TrackSelection::Id(sub)))?;
        wait_state(&rig, "the subtitle", |s| {
            s.tracks
                .selected(TrackKind::Sub)
                .is_some_and(|t| t.id == sub)
        })?;
        let mut seen = 0;
        for _ in 0..15 {
            seen = count(&capture()?, YELLOW);
            if seen > 5_000 {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("{seen} px of the subtitle's text on screen");
        if seen <= 5_000 {
            return Err(format!("the text subtitle shows {seen} px"));
        }
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- A hidden window ------------------------------------------------------

/// The window out of sight for seconds while video plays (another
/// workspace): GPUI's frames stop, but the buffer on screen is readable,
/// so the watchdog leaves the helper alone, and the video is back when
/// the window is.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_a_hidden_window_keeps_its_helper() {
    support::guard();
    run_window(PANEL, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
            },
            false,
            false,
        )?;
        rig.play(shared, 0)?;
        let surface = shared.in_window()?.surface;
        let helper = helpers().first().cloned().ok_or("no helper")?;
        support::niri(&["action", "focus-workspace-down"])?;
        std::thread::sleep(Duration::from_millis(500));
        let hidden = gpui_rate(shared);
        std::thread::sleep(Duration::from_secs(4));
        eprintln!(
            "hidden: GPUI drew {hidden} frames a second; {:?}; helper alive {}",
            surface.stats(),
            support::alive(&helper)
        );
        if surface.stats().killed > 0 || !support::alive(&helper) {
            return Err(format!(
                "the watchdog killed the helper of a hidden window: {:?}; {}",
                surface.stats(),
                rig.log()
            ));
        }
        support::niri(&["action", "focus-workspace-up"])?;
        let shown = surface.stats().shown;
        wait_for("frames once the window is back", || {
            surface.stats().shown >= shown + 20
        })?;
        video_in_place(shared, PANEL, "back from the other workspace")?;
        if helpers() != [helper.clone()] {
            return Err(format!("the helper changed: {:?}", helpers()));
        }
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- Episodes asked for in a hurry -----------------------------------------

/// Play pressed again and again on episodes of two folders, each needing
/// its own helper: in the end one helper plays the last one asked for,
/// none of the others is left, and the window shows it.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn qa_plays_in_a_hurry_leave_one_helper() {
    support::guard();
    run_window(PANEL, |shared| {
        let spec = ClipSpec {
            secs: 20,
            ..ClipSpec::default()
        };
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &spec);
                let other = work.parent().unwrap().join("Another Show");
                std::fs::create_dir_all(&other).unwrap();
                quad(&other, "Another Show - 01.mkv", &spec);
            },
            false,
            false,
        )?;
        let episodes = rig.episodes()?;
        if episodes.len() != 2 {
            return Err(format!("{} episodes", episodes.len()));
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, gap) in [50u64, 300, 0, 120, 600, 10, 250, 0]
            .into_iter()
            .enumerate()
        {
            rig.playback
                .play_chapter(episodes[i % 2], "Example")
                .map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(gap));
            seen.extend(helpers().into_iter().map(|p| (p.pid, p.start)));
        }
        let surface = shared.in_window()?.surface;
        let shown = surface.stats().shown;
        wait_for("frames of the last one", || {
            surface.showing() && surface.stats().shown >= shown + 30
        })
        .map_err(|e| format!("{e}: {:?}; {}", surface.stats(), rig.log()))?;
        std::thread::sleep(Duration::from_secs(2));
        let now = helpers();
        eprintln!(
            "{} helpers were seen; now {now:?}; {:?}",
            seen.len(),
            surface.stats()
        );
        if now.len() != 1 {
            return Err(format!("helpers after the hurry: {now:?}"));
        }
        let last = rig
            .playback
            .playing()
            .ok_or("nothing plays after the hurry")?;
        if last != app::services::playback::Episode::Chapter(episodes[1]) {
            return Err(format!("the last one asked for does not play: {last:?}"));
        }
        video_in_place(shared, PANEL, "after the hurry")?;
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
}

// --- 10. The bar over the video and its keys ---------------------------

/// What the window answers the script: the app's own state.
#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    fullscreen: bool,
    paused: bool,
    position: Option<f64>,
    /// Where the seek bar's thumb is.
    thumb: Option<f64>,
}

/// What the script asks of the window.
enum Ask {
    /// A key, through GPUI's dispatch: its key map and the app's actions.
    Key(&'static str),
    /// A seek, as a release on the seek bar makes it.
    SeekTo(f64),
    Sample(std::sync::mpsc::Sender<Sample>),
    Quit,
}

/// The whole app's root over the real helper: the video takes the whole
/// fullscreen window and the bar floats over its foot, reserving no
/// strip (the video's bottom quadrants reach the window's last row, and
/// the bar's pixels cover the middle of it). Keys pause, play and seek;
/// a seek's thumb never shows the old position on its way; and the bar
/// fades out after a quiet spell, showing the video under it.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn qa_controls_over_the_video() {
    use app::{
        i18n::I18n,
        images::ImageCache,
        in_window::{InWindow, InWindowGlobal},
        prefs::Prefs,
        services::{PlayerState, Services, worker::Event},
        settings::SettingsStore,
        theme::Theme,
        ui::root::AppRoot,
    };
    use gpui::{AppContext as _, Bounds, Keystroke, WindowBounds, WindowOptions, px, size};
    type Ready = Option<(Arc<Playback>, InWindow)>;
    // A video colour after the encoder: within a few levels.
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 8);

    support::guard();
    let dir = tempfile::Builder::new()
        .prefix("qa-controls-")
        .tempdir()
        .unwrap();
    let root = dir.path().join("Anime");
    let work = root.join("Example Show");
    std::fs::create_dir_all(&work).unwrap();
    quad(
        &work,
        "Example Show - 01.mkv",
        &ClipSpec {
            secs: 60,
            ..ClipSpec::default()
        },
    );
    let runtime = support::runtime_dir(dir.path());
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    rescan(&store, &root).unwrap();
    let work_id = store.works(None).unwrap()[0].id;
    let chapter = store.chapters(work_id).unwrap()[0].id;
    let (ask, asked) = async_channel::unbounded::<Ask>();
    let ready: Arc<Mutex<Ready>> = Arc::default();
    let helper = support::helper();

    let seen = Arc::clone(&ready);
    let script = std::thread::spawn(move || -> Result<(), String> {
        let sample = || -> Result<Sample, String> {
            let (tx, rx) = std::sync::mpsc::channel();
            ask.send_blocking(Ask::Sample(tx))
                .map_err(|e| e.to_string())?;
            rx.recv_timeout(Duration::from_secs(5))
                .map_err(|e| e.to_string())
        };
        let key = |k| ask.send_blocking(Ask::Key(k)).map_err(|e| e.to_string());
        let until = |what: &str, f: &dyn Fn(Sample) -> bool| -> Result<Sample, String> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let s = sample()?;
                if f(s) {
                    return Ok(s);
                }
                if Instant::now() > deadline {
                    return Err(format!("timed out waiting for {what}: {s:?}"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for("the window", || seen.lock().unwrap().is_some())?;
        let (playback, in_window) = seen.lock().unwrap().clone().unwrap();
        let surface = in_window.surface.clone();
        let outcome = (|| -> Result<(), String> {
            playback
                .play_chapter(chapter, "Example Show")
                .map_err(|e| format!("play: {e}"))?;
            wait_for("frames on the subsurface", || {
                surface.showing() && surface.stats().shown >= 20
            })?;
            until("playing", &|s| !s.paused && s.position.is_some())?;

            // f: fullscreen, only the video and the bar.
            key("f")?;
            until("fullscreen", &|s| s.fullscreen)?;
            std::thread::sleep(Duration::from_millis(600));
            let c = capture()?;
            let (w, h) = (c.width, c.height);
            let blue = support::find(&c, [0, 0, 255]).ok_or("no blue on screen")?.0;
            let white = support::find(&c, [255, 255, 255])
                .ok_or("no white on screen")?
                .0;
            eprintln!("fullscreen {w}x{h}: blue {blue:?}, white {white:?}");
            if blue.3 + 3 < h || white.3 + 3 < h {
                return Err(format!(
                    "the video stops short of the window's foot: blue {blue:?}, white {white:?}, {w}x{h}"
                ));
            }
            let pixel = |x: usize, y: usize| {
                let i = (y * c.width + x) * 3;
                [c.rgb[i], c.rgb[i + 1], c.rgb[i + 2]]
            };
            let under_bar = pixel(w / 2, h - 60);
            if near(under_bar, [0, 0, 255]) || near(under_bar, [255, 255, 255]) {
                return Err(format!("no bar over the video's foot: {under_bar:?}"));
            }

            // Space pauses and plays.
            key("space")?;
            until("paused", &|s| s.paused)?;
            key("space")?;
            until("playing again", &|s| !s.paused)?;

            // Right seeks 5 s on.
            let from = sample()?.position.unwrap_or(0.0);
            key("right")?;
            until("the key's seek", &|s| {
                s.position.is_some_and(|p| p >= from + 4.0)
            })?;

            // A seek from the seek bar: the thumb goes there and stays.
            let from = sample()?.position.unwrap_or(0.0);
            let target = (from + 25.0).min(55.0);
            ask.send_blocking(Ask::SeekTo(target))
                .map_err(|e| e.to_string())?;
            let started = Instant::now();
            let mut lowest = f64::MAX;
            let mut samples = 0;
            while started.elapsed() < Duration::from_millis(1500) {
                let s = sample()?;
                lowest = lowest.min(s.thumb.unwrap_or(0.0));
                samples += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            eprintln!(
                "seek to {target:.1} from {from:.1}: thumb at least {lowest:.2} in {samples} samples"
            );
            if lowest < target - 1.0 {
                return Err(format!(
                    "the thumb went back to {lowest:.2} on its way to {target:.1}"
                ));
            }
            until("the bar's seek", &|s| {
                s.position.is_some_and(|p| p >= target - 1.0)
            })?;

            // Undisturbed, the bar fades out and the video shows under it.
            std::thread::sleep(Duration::from_millis(3500));
            let c = capture()?;
            let pixel = |x: usize, y: usize| {
                let i = (y * c.width + x) * 3;
                [c.rgb[i], c.rgb[i + 1], c.rgb[i + 2]]
            };
            let (left, right) = (pixel(w / 2 - 40, h - 60), pixel(w / 2 + 40, h - 60));
            if !near(left, [0, 0, 255]) || !near(right, [255, 255, 255]) {
                return Err(format!(
                    "the bar did not hide: {left:?} and {right:?} where the video is"
                ));
            }

            // Escape leaves fullscreen.
            key("escape")?;
            until("windowed", &|s| !s.fullscreen)?;
            Ok(())
        })();
        playback.quit();
        let _ = ask.send_blocking(Ask::Quit);
        outcome
    });

    let shared = Arc::clone(&ready);
    gpui_platform::application().run(move |cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(app::shell::key_bindings());
        let bounds = Bounds::centered(None, size(px(1280.0), px(720.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let services_slot: std::rc::Rc<std::cell::RefCell<Option<gpui::Entity<Services>>>> =
            std::rc::Rc::default();
        let slot = std::rc::Rc::clone(&services_slot);
        let opening = cx.open_window(options, move |window, cx| {
            let in_window =
                InWindow::attach_with(window, helper).expect("the video subsurface attaches");
            app::in_window::keep_in_step(&in_window.surface, cx);
            cx.set_global(InWindowGlobal(Some(in_window.clone())));
            let closing = in_window.surface.clone();
            window.on_window_should_close(cx, move |_, _| {
                closing.shutdown();
                true
            });
            let player = Arc::new(
                in_window
                    .player(&runtime, true, false, None)
                    .expect("the player starts"),
            );
            let playback = Arc::new(Playback::new(
                player as Arc<dyn Player>,
                store.clone(),
                Arc::new(StoreSink(store)),
                Arc::new(|| Timestamp::from_system_time(std::time::SystemTime::now())),
            ));
            let (now_tx, now_rx) = async_channel::unbounded();
            playback
                .follow(move |now| {
                    let _ = now_tx.send_blocking(now);
                })
                .expect("playback follows the player");
            let services = cx.new(|_| Services::detached());
            services.update(cx, |s, cx| {
                s.apply(
                    Event::Player(PlayerState::Ready {
                        version: player::process::MIN_VERSION,
                        path: PathBuf::from("/usr/bin/mpv"),
                        playback: Arc::clone(&playback),
                    }),
                    cx,
                );
            });
            let feeding = services.clone();
            cx.spawn(async move |cx| {
                while let Ok(now) = now_rx.recv().await {
                    feeding.update(cx, |s, cx| s.apply(Event::NowPlaying(Arc::new(now)), cx));
                }
            })
            .detach();
            *slot.borrow_mut() = Some(services.clone());
            *shared.lock().unwrap() = Some((playback, in_window));
            let images = cx.new(|_| ImageCache::new(64 * 1024 * 1024));
            cx.new(|cx| AppRoot::new(images, services, window, cx))
        });
        cx.spawn(async move |cx| {
            let Ok(handle) = opening.await else {
                cx.update(|cx| cx.quit());
                return;
            };
            let services = services_slot
                .borrow()
                .clone()
                .expect("the window was built");
            while let Ok(ask) = asked.recv().await {
                match ask {
                    Ask::Key(k) => {
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            window.dispatch_keystroke(Keystroke::parse(k).unwrap(), cx);
                        });
                    }
                    Ask::SeekTo(to) => {
                        let _ = handle.update(cx, |root, _, cx| {
                            root.now_playing().update(cx, |b, cx| b.seek_to(to, cx));
                        });
                    }
                    Ask::Sample(reply) => {
                        let _ = handle.update(cx, |root, window, cx| {
                            let snapshot = services
                                .read(cx)
                                .now_playing()
                                .map_or_else(Snapshot::default, |n| n.snapshot.clone());
                            let _ = reply.send(Sample {
                                fullscreen: window.is_fullscreen(),
                                paused: snapshot.paused,
                                position: snapshot.position.map(MediaTime::as_secs),
                                thumb: root.now_playing().read(cx).thumb_at(&snapshot),
                            });
                        });
                    }
                    Ask::Quit => {
                        cx.update(|cx| {
                            if let Some(global) = cx.try_global::<InWindowGlobal>()
                                && let Some(in_window) = &global.0
                            {
                                in_window.surface.shutdown();
                            }
                            cx.quit();
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    });
    let outcome = script.join().unwrap();
    none_left(Duration::from_secs(5), "after quitting").unwrap();
    outcome.unwrap();
}

// --- The mini player ------------------------------------------------

/// The mini player's video, in physical px (x0, y0, x1, y1): at the
/// column's bottom right, above its buttons and the bar, or along the
/// column's foot for a strip.
fn mini_box(shared: &Shared) -> Result<support::Box4, String> {
    let at = shared
        .placement
        .lock()
        .unwrap()
        .ok_or("the box was never laid out")?;
    let (w, h) = shared.viewport();
    #[expect(clippy::cast_precision_loss)]
    let panel = shared.panel.load(Ordering::SeqCst) as f32;
    let right = w - at.margin;
    let bottom = h - support::BAR - at.margin - app::ui::mini_player::CONTROLS;
    let left = if at.strip { panel } else { right - at.width };
    let scale = shared.scale();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f32| (v * scale).round() as usize;
    Ok((px(left), px(bottom - at.height), px(right), px(bottom)))
}

/// A capture's pixel at (x, y).
fn pixel(c: &support::Capture, x: usize, y: usize) -> [u8; 3] {
    let i = (y * c.width + x) * 3;
    [c.rgb[i], c.rgb[i + 1], c.rgb[i + 2]]
}

fn rgb(v: u32) -> [u8; 3] {
    let [_, r, g, b] = v.to_be_bytes();
    [r, g, b]
}

fn like(p: [u8; 3], want: [u8; 3]) -> bool {
    (0..3).all(|k| p[k].abs_diff(want[k]) <= 6)
}

const VIDEO: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];

/// The video fills the box, nothing of it shows outside, and around it
/// the page shows in all its room: beside the box and above it. The
/// buttons' strip is under the video, and the bar under that.
fn check_box(shared: &Shared, c: &support::Capture) -> Result<(), String> {
    let (x0, y0, x1, y1) = mini_box(shared)?;
    quadrants(c)?;
    let (red, _) = support::find(c, [255, 0, 0]).ok_or("no red")?;
    let (white, _) = support::find(c, [255, 255, 255]).ok_or("no white")?;
    let near = |a: usize, b: usize| a.abs_diff(b) <= 4;
    if !(near(red.0, x0) && near(red.1, y0) && near(white.2, x1) && near(white.3, y1)) {
        return Err(format!(
            "the video is at {:?}, the box at {:?}",
            (red.0, red.1, white.2, white.3),
            (x0, y0, x1, y1)
        ));
    }
    let mut leaks = 0;
    for y in 0..c.height {
        for x in 0..c.width {
            let inside = x + 2 >= x0 && x < x1 + 2 && y + 2 >= y0 && y < y1 + 2;
            if !inside && VIDEO.iter().any(|&v| like(pixel(c, x, y), v)) {
                leaks += 1;
            }
        }
    }
    if leaks > 0 {
        return Err(format!("{leaks} pixels of video outside the box"));
    }
    let scale = shared.scale();
    let (width, height) = shared.viewport();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f32| (v * scale).round() as usize;
    #[expect(clippy::cast_precision_loss)]
    let panel = shared.panel.load(Ordering::SeqCst) as f32;
    let (mid_x, mid_y) = (usize::midpoint(x0, x1), usize::midpoint(y0, y1));
    let strip_y = y1 + px(app::ui::mini_player::CONTROLS / 2.0);
    let mut checks = vec![
        // The page above the box, at both ends of the column.
        (px(panel + 10.0), y0 / 2, support::PAGE, "the page"),
        (px(width - 10.0), y0 / 2, support::PAGE, "the page"),
        (
            mid_x,
            y0.saturating_sub(px(40.0)),
            support::PAGE,
            "the page",
        ),
        // The bar.
        (
            px(width - 10.0),
            px(height - support::BAR / 2.0),
            support::BAR_COLOUR,
            "the bar",
        ),
    ];
    if x0 > px(panel + 20.0) {
        // Beside the box, at its height: the page, not a band.
        checks.push((px(panel + 10.0), mid_y, support::PAGE, "the page beside"));
        checks.push((x0 - px(40.0), mid_y, support::PAGE, "the page beside"));
    }
    for (x, y, want, what) in checks {
        if !like(pixel(c, x, y), rgb(want)) {
            return Err(format!("{what} at ({x}, {y}) is {:?}", pixel(c, x, y)));
        }
    }
    // The buttons' strip, under the video: GPUI's card, neither the
    // page nor the video.
    let strip = pixel(c, mid_x, strip_y);
    if like(strip, rgb(support::PAGE)) || VIDEO.iter().any(|&v| like(strip, v)) {
        return Err(format!(
            "no buttons' strip under the video at ({mid_x}, {strip_y}): {strip:?}"
        ));
    }
    Ok(())
}

/// An overlay over the box: none of the video anywhere, the overlay drawn
/// over the box's corner, and the rest of the box GPUI's black.
fn check_overlaid(shared: &Shared, c: &support::Capture) -> Result<(), String> {
    let (x0, y0, x1, y1) = mini_box(shared)?;
    for (v, colour) in VIDEO.iter().enumerate() {
        let n = support::count(c, *colour);
        if n > 0 {
            return Err(format!(
                "{n} pixels of the video's colour {v} under the overlay"
            ));
        }
    }
    let scale = shared.scale();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f32| (v * scale).round() as usize;
    // The overlay reaches 100 px into the box from its top left corner;
    // the box's bottom right is its black card.
    let (inside, card) = (
        (x0 + px(20.0), y0 + px(20.0)),
        (x1 - px(10.0), y1 - px(10.0)),
    );
    if !like(pixel(c, inside.0, inside.1), rgb(support::OVERLAY)) {
        return Err(format!(
            "the overlay over the box at {inside:?} is {:?}",
            pixel(c, inside.0, inside.1)
        ));
    }
    if !like(pixel(c, card.0, card.1), [0, 0, 0]) {
        return Err(format!(
            "the box's card at {card:?} is {:?}",
            pixel(c, card.0, card.1)
        ));
    }
    Ok(())
}

/// The full view, as before the box: the video at the area's size and
/// none of the page.
fn check_full(shared: &Shared, c: &support::Capture) -> Result<(), String> {
    let seen = quadrants(c)?;
    support::check_size(seen, support::expected(shared, PANEL), "full")?;
    let page = support::count(c, rgb(support::PAGE));
    if page > 0 {
        return Err(format!("{page} pixels of the page in the full view"));
    }
    Ok(())
}

/// Within a few tries (a frame may be on its way), `check` holds.
fn settles(
    shared: &Shared,
    when: &str,
    check: impl Fn(&Shared, &support::Capture) -> Result<(), String>,
) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..10 {
        match capture().and_then(|c| check(shared, &c)) {
            Ok(()) => return Ok(()),
            Err(e) => last = format!("{when}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(last)
}

/// From the moment `change` runs, every capture for `span` shows either
/// the full view or the box, whole: never the page over the video where
/// the box is, nor the video through the page. Returns how many were
/// taken of each.
fn transition(
    shared: &Shared,
    when: &str,
    span: Duration,
    change: impl FnOnce(),
) -> Result<(usize, usize), String> {
    change();
    let start = Instant::now();
    let (mut full, mut mini) = (0, 0);
    while start.elapsed() < span {
        let c = capture()?;
        let as_full = check_full(shared, &c);
        let as_box = check_box(shared, &c);
        match (as_full, as_box) {
            (Ok(()), _) => full += 1,
            (_, Ok(())) => mini += 1,
            (Err(f), Err(b)) => {
                return Err(format!(
                    "{when}: a capture after {:?} is neither view: full: {f}; box: {b}",
                    start.elapsed()
                ));
            }
        }
    }
    eprintln!("{when}: {full} captures of the full view, {mini} of the box");
    Ok((full, mini))
}

/// Each geometry change since `before` went through the sync hold, and
/// none waited out the hold's limit.
fn held(surface: &video::VideoSurface, before: video::Stats, changes: u64) -> Result<(), String> {
    let now = surface.stats();
    eprintln!("after the geometry changes: {now:?}");
    if now.placed < before.placed + changes {
        return Err(format!(
            "{} geometry changes for {changes}",
            now.placed - before.placed
        ));
    }
    if now.holds + now.sync_skipped < before.holds + before.sync_skipped + changes {
        return Err(format!(
            "{} holds ({} skipped) for {changes} changes",
            now.holds - before.holds,
            now.sync_skipped - before.sync_skipped
        ));
    }
    if now.hold_timeouts != 0 {
        return Err(format!("{} holds timed out", now.hold_timeouts));
    }
    if let Some(e) = surface.protocol_error() {
        return Err(format!("protocol error: {e}"));
    }
    Ok(())
}

/// A left click at (x, y), logical px of the output, through the
/// harness compositor's virtual pointer (the harness's own niri, which
/// `support::guard` checked). The window fills the output.
fn click(x: f32, y: f32, output: (f32, f32)) -> Result<(), String> {
    use wayland_client::protocol::wl_registry;
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols_wlr::virtual_pointer::v1::client::{
        zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    };

    #[derive(Default)]
    struct Globals(Option<ZwlrVirtualPointerManagerV1>);
    impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
                && interface == "zwlr_virtual_pointer_manager_v1"
            {
                state.0 = Some(registry.bind(name, 1, qh, ()));
            }
        }
    }
    wayland_client::delegate_noop!(Globals: ignore ZwlrVirtualPointerManagerV1);
    wayland_client::delegate_noop!(Globals: ignore ZwlrVirtualPointerV1);

    const BTN_LEFT: u32 = 0x110;
    let conn = Connection::connect_to_env().map_err(|e| format!("connect: {e}"))?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut globals = Globals::default();
    queue
        .roundtrip(&mut globals)
        .map_err(|e| format!("roundtrip: {e}"))?;
    let manager = globals
        .0
        .clone()
        .ok_or("no virtual pointer in the compositor")?;
    let pointer = manager.create_virtual_pointer(None, &qh, ());
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |v: f32| v.round() as u32;
    let mut time = 1;
    let mut step = |f: &dyn Fn(u32)| {
        f(time);
        pointer.frame();
        time += 20;
    };
    step(&|t| pointer.motion_absolute(t, at(x), at(y), at(output.0), at(output.1)));
    step(&|t| {
        pointer.button(
            t,
            BTN_LEFT,
            wayland_client::protocol::wl_pointer::ButtonState::Pressed,
        );
    });
    step(&|t| {
        pointer.button(
            t,
            BTN_LEFT,
            wayland_client::protocol::wl_pointer::ButtonState::Released,
        );
    });
    pointer.destroy();
    queue
        .roundtrip(&mut globals)
        .map_err(|e| format!("roundtrip: {e}"))?;
    Ok(())
}

/// The video goes into the floating box over a page and comes back,
/// with no capture in between showing neither view whole. The panel
/// beside it, and then the window, are resized while it is in the box.
/// A click on the video, over the subsurface, reaches GPUI and expands.
/// Every change goes through the sync hold.
#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
#[expect(clippy::too_many_lines, reason = "one flow, step by step")]
fn qa_mini_player_floats_resizes_and_expands() {
    support::guard();
    let setup = |cx: &mut gpui::App| {
        cx.set_global(app::theme::Theme::shelf_dark("sans-serif".into()));
        cx.set_global(app::i18n::I18n::new("en"));
    };
    let outcome = support::run_window_with(PANEL, setup, |shared| {
        let rig = Rig::new(
            shared,
            |work| {
                quad(work, "Example Show - 01.mkv", &ClipSpec::default());
            },
            false,
            false,
        )?;
        rig.play(shared, 0)?;
        std::thread::sleep(Duration::from_millis(500));
        settles(shared, "full, at first", check_full)?;
        let surface = shared.in_window()?.surface;

        // Into the box: each capture, one view or the other.
        let before = surface.stats();
        let (_, boxed) = transition(shared, "into the box", Duration::from_millis(1200), || {
            shared.mini.store(true, Ordering::SeqCst);
        })?;
        if boxed == 0 {
            return Err("the box never showed".into());
        }
        settles(shared, "in the box", check_box)?;
        held(&surface, before, 1)?;
        if surface.stats().restacked != before.restacked + 1 {
            return Err("the subsurface was not stacked above".into());
        }

        // In and out, a capture at a different moment after each change,
        // from at once to a few frames later: grim takes longer than a
        // frame, so one transition alone is sampled only a few times.
        let before = surface.stats();
        for delay in [0u64, 8, 16, 25, 40, 60, 90] {
            for (mini, what) in [(false, "out of the box"), (true, "into the box")] {
                shared.mini.store(mini, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(delay));
                let c = capture()?;
                if let (Err(f), Err(b)) = (check_full(shared, &c), check_box(shared, &c)) {
                    return Err(format!(
                        "{what}, {delay} ms after: neither view: full: {f}; box: {b}"
                    ));
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        held(&surface, before, 14)?;
        settles(shared, "in the box after the flips", check_box)?;

        // An overlay over the box's corner, as the palette: the video goes,
        // the overlay draws over the box's black card, and the video comes
        // back when it closes.
        let before = surface.stats();
        shared.overlay.store(true, Ordering::SeqCst);
        settles(shared, "under an overlay", check_overlaid)?;
        shared.overlay.store(false, Ordering::SeqCst);
        settles(shared, "the overlay closed", check_box)?;
        held(&surface, before, 0)?;

        // The panel beside it grows and shrinks: the box keeps its corner
        // and its size.
        for panel in [420, PANEL, 420, PANEL] {
            shared.panel.store(panel, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(400));
            settles(shared, &format!("beside a panel of {panel}"), check_box)?;
        }
        let at = shared.placement.lock().unwrap().ok_or("no box")?;
        if at.strip || (at.width - app::ui::mini_player::WIDTH).abs() > 0.5 {
            return Err(format!("the box changed size: {at:?}"));
        }

        // The window narrows under the strip width, and widens back.
        let wide = shared.viewport();
        let before = surface.stats();
        support::niri(&["action", "set-column-width", "560"])?;
        wait_for("the narrow window", || shared.viewport().0 < 600.0)?;
        std::thread::sleep(Duration::from_millis(600));
        let at = shared.placement.lock().unwrap().ok_or("no strip")?;
        if !at.strip {
            return Err(format!("a narrow window has a box: {at:?}"));
        }
        settles(shared, "a strip in a narrow window", check_box)?;
        support::niri(&["action", "set-column-width", "100%"])?;
        wait_for("the wide window", || shared.viewport() == wide)?;
        std::thread::sleep(Duration::from_millis(600));
        settles(shared, "the window wide again", check_box)?;
        held(&surface, before, 2)?;

        // Back to the full view, and into the box again.
        let before = surface.stats();
        let (full, _) = transition(shared, "back to full", Duration::from_millis(1200), || {
            shared.mini.store(false, Ordering::SeqCst);
        })?;
        if full == 0 {
            return Err("the full view never came back".into());
        }
        settles(shared, "expanded", check_full)?;
        held(&surface, before, 1)?;
        transition(
            shared,
            "into the box again",
            Duration::from_millis(800),
            || {
                shared.mini.store(true, Ordering::SeqCst);
            },
        )?;
        settles(shared, "in the box again", check_box)?;

        // A click on the video: GPUI hears it through the subsurface,
        // which takes no input, and expands.
        let (x0, y0, x1, y1) = mini_box(shared)?;
        let scale = shared.scale();
        #[expect(clippy::cast_precision_loss)]
        let logical = |v: usize| v as f32 / scale;
        let before = surface.stats();
        transition(
            shared,
            "a click on the video",
            Duration::from_millis(1200),
            || {
                let _ = click(
                    logical(usize::midpoint(x0, x1)),
                    logical(usize::midpoint(y0, y1)),
                    shared.viewport(),
                )
                .map_err(|e| eprintln!("click: {e}"));
            },
        )?;
        if !shared.clicked.load(Ordering::SeqCst) {
            return Err("the click on the video never reached GPUI".into());
        }
        settles(shared, "expanded by the click", check_full)?;
        held(&surface, before, 1)?;
        no_protocol_error(shared)?;
        rig.finish()?;
        none_left(Duration::from_secs(5), "after quitting")
    });
    if let Err(e) = outcome {
        panic!("{e}");
    }
}
