// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video in the window, end to end (ADR 0035), as the app does it.
//!
//! A GPUI window attaches the video subsurface (`app::in_window`) and
//! draws the app's video area (`app::ui::video_area`). The real player
//! helper, in its real sandbox, plays a generated clip of four coloured
//! quadrants. The screen is then captured with wlr-screencopy (`grim`),
//! and the quadrants are found where the area says the video is:
//!
//! - after the first frames;
//! - after the area is resized, again and again (the sync hold);
//! - after the helper is killed: GPUI goes on drawing, the video is
//!   gone, and the player falls back for good.
//!
//! The test needs a compositor, an NVIDIA GPU, ffmpeg, grim and the
//! helper binary, so it is ignored by default. It runs only against
//! the disposable headless compositor (`spikes/headless-compositor`),
//! never a desktop session's. The test process runs outside that
//! harness's sandbox, because the helper's binary checks need the real
//! owners of `/` and `/usr`, which a user namespace shows as `nobody`.
//! The harness only holds the compositor:
//!
//! ```text
//! cargo build -p helper && cargo test -p app --test in_window --no-run
//! HC_RUST_LOG=warn run.sh --out "$out" --timeout 300 -- \
//!     /usr/bin/bash -c 'until [ -e "$HC_OUT/done" ]; do sleep 0.2; done' &
//! # once "$out/result" names the target socket:
//! env -i PATH=/usr/bin HOME="$out/home" XDG_RUNTIME_DIR="$out/run" \
//!     WAYLAND_DISPLAY="$out/run/wayland-1" HC_OUT="$out" \
//!     VK_DRIVER_FILES=/usr/share/vulkan/icd.d/nvidia_icd.json \
//!     __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/10_nvidia.json \
//!     <the test binary> --ignored --nocapture
//! touch "$out/done"
//! ```
//!
//! It refuses to run without `HC_OUT`, or with a `WAYLAND_DISPLAY` that
//! is not an absolute path inside it, or with an X11 `DISPLAY`.
//! `TENO_TEST_HELPER` names the helper binary; by default it is the
//! first `helper` in a folder above the test's, `target/debug/helper`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app::in_window::InWindow;
use app::ui::video_area::{Hole, paint_around, video_area};
use domain::media::Container;
use gpui::{
    App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Render, Styled as _,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, canvas, div, px, rgb, size,
};
use player::{EndReason, Location, Media, Player, PlayerEvent};

/// The left panel's widths the area is resized between, logical px.
const NARROW: u32 = 200;
const WIDE: u32 = 420;
const WAIT: Duration = Duration::from_secs(40);

/// What the script thread and the window share.
#[derive(Default)]
struct Script {
    panel: AtomicU32,
    quit: AtomicBool,
    /// Frames GPUI drew.
    frames: AtomicU64,
    /// The window's size, logical px, and its scale (×1000).
    viewport: Mutex<(f32, f32)>,
    scale: AtomicU32,
    surface: Mutex<Option<InWindow>>,
}

struct View {
    script: Arc<Script>,
    surface: video::VideoSurface,
    hole: Hole,
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.script.quit.load(Ordering::SeqCst) {
            self.surface.shutdown();
            cx.quit();
        }
        window.request_animation_frame();
        self.script.frames.fetch_add(1, Ordering::SeqCst);
        let viewport = window.viewport_size();
        *self.script.viewport.lock().unwrap() =
            (f32::from(viewport.width), f32::from(viewport.height));
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        self.script
            .scale
            .store((window.scale_factor() * 1000.0) as u32, Ordering::SeqCst);
        self.hole.clear();
        let hole = self.hole.clone();
        #[expect(clippy::cast_precision_loss)]
        let panel = self.script.panel.load(Ordering::SeqCst) as f32;
        div()
            .size_full()
            .relative()
            .flex()
            .child(
                // The root's background, around the hole (as AppRoot).
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        paint_around(bounds, hole.get(), rgb(0x0020_2020), window);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(div().w(px(panel)).h_full().bg(rgb(0x0040_4040)))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .child(video_area(self.surface.clone(), self.hole.clone())),
            )
    }
}

fn helper() -> PathBuf {
    if let Some(path) = std::env::var_os("TENO_TEST_HELPER") {
        return PathBuf::from(path);
    }
    // The profile's folder (`target/debug`) holds the binaries; the
    // test is somewhere under it.
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("helper"))
        .find(|helper| helper.is_file())
        .unwrap_or_else(|| PathBuf::from("helper"))
}

/// Red, green / blue, white quadrants, 1280x720, 30 fps, 30 s, HEVC.
fn clip(dir: &Path) -> PathBuf {
    let out = dir.join("quad.mkv");
    let colour = |c: &str| format!("color=c={c}:s=640x360:r=30:d=30");
    for encoder in [
        ["-c:v", "hevc_nvenc", "-cq", "20"],
        ["-c:v", "libx265", "-crf", "16"],
    ] {
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(["-f", "lavfi", "-i", &colour("0xff0000")])
            .args(["-f", "lavfi", "-i", &colour("0x00ff00")])
            .args(["-f", "lavfi", "-i", &colour("0x0000ff")])
            .args(["-f", "lavfi", "-i", &colour("0xffffff")])
            .args([
                "-filter_complex",
                "[0][1][2][3]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0,\
                 scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
            ])
            .args(["-color_primaries", "bt709", "-color_trc", "bt709"])
            .args(["-colorspace", "bt709", "-color_range", "tv", "-g", "30"])
            .args(encoder)
            .arg(&out)
            .status()
            .expect("ffmpeg runs");
        if status.success() {
            return out;
        }
    }
    panic!("ffmpeg could not make the clip");
}

/// A screen capture, RGB.
struct Capture {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

fn capture() -> Capture {
    let out = Command::new("grim")
        .args(["-t", "ppm", "-"])
        .output()
        .expect("grim runs");
    assert!(out.status.success(), "grim failed");
    parse_ppm(&out.stdout).expect("a P6 image")
}

fn parse_ppm(data: &[u8]) -> Option<Capture> {
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while data.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while !data.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        fields.push(std::str::from_utf8(&data[start..i]).ok()?.to_owned());
    }
    i += 1;
    if fields[0] != "P6" || fields[3] != "255" {
        return None;
    }
    let width = fields[1].parse().ok()?;
    let height = fields[2].parse().ok()?;
    let rgb = data.get(i..i + width * height * 3)?.to_vec();
    Some(Capture { width, height, rgb })
}

/// The bounding box (x0, y0, x1, y1) of pixels close to `colour`.
fn find(c: &Capture, colour: [u8; 3]) -> Option<(usize, usize, usize, usize)> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for y in 0..c.height {
        for x in 0..c.width {
            let i = (y * c.width + x) * 3;
            let near = (0..3).all(|k| c.rgb[i + k].abs_diff(colour[k]) <= 40);
            if near {
                b = Some(b.map_or((x, y, x + 1, y + 1), |(x0, y0, x1, y1)| {
                    (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1))
                }));
            }
        }
    }
    b
}

/// The four quadrants, in order, and the whole picture's size, or why
/// they are not there.
fn quadrants(c: &Capture) -> Result<(usize, usize), String> {
    let get = |name: &str, colour| find(c, colour).ok_or(format!("no {name} on screen"));
    let red = get("red", [255, 0, 0])?;
    let green = get("green", [0, 255, 0])?;
    let blue = get("blue", [0, 0, 255])?;
    let white = get("white", [255, 255, 255])?;
    let near = |a: usize, b: usize| a.abs_diff(b) <= 4;
    let ok = near(red.2, green.0)
        && near(red.3, blue.1)
        && near(green.3, white.1)
        && near(blue.2, white.0)
        && near(red.1, green.1)
        && near(red.0, blue.0);
    if !ok {
        return Err(format!(
            "quadrants out of place: red {red:?} green {green:?} blue {blue:?} white {white:?}"
        ));
    }
    Ok((white.2 - red.0, white.3 - red.1))
}

/// Where the area puts the video for `panel`, in physical px.
fn expected(script: &Script, panel: u32) -> (usize, usize) {
    let (w, h) = *script.viewport.lock().unwrap();
    #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let area = video::Rect {
        x: panel as i32,
        y: 0,
        width: w as i32 - panel as i32,
        height: h as i32,
    };
    let fitted = video::fit(area);
    #[expect(clippy::cast_precision_loss)]
    let scale = script.scale.load(Ordering::SeqCst) as f32 / 1000.0;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let px = |v: i32| (v as f32 * scale).round() as usize;
    (px(fitted.width), px(fitted.height))
}

fn check_size(seen: (usize, usize), want: (usize, usize), when: &str) -> Result<(), String> {
    // The quadrants' edges are found to within a few pixels of the
    // picture's, which is scaled from the buffer.
    let close = |a: usize, b: usize| a.abs_diff(b) <= 6;
    if close(seen.0, want.0) && close(seen.1, want.1) {
        Ok(())
    } else {
        Err(format!(
            "{when}: the video is {seen:?} on screen, the area says {want:?}"
        ))
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + WAIT;
    while !done() {
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// The script, on its own thread while GPUI runs.
fn script(script: &Arc<Script>, clip: &Path, runtime: &Path) -> Result<(), String> {
    wait_for("the subsurface", || {
        script.surface.lock().unwrap().is_some()
    })?;
    let in_window = script.surface.lock().unwrap().clone().unwrap();
    let surface = in_window.surface.clone();
    let player = in_window
        .player(runtime, true, false, None)
        .map_err(|e| e.to_string())?;
    let events = player.events();
    let media = Media::new(
        Location::file(clip).unwrap(),
        Container::Matroska,
        "Quadrants",
    )
    .map_err(|e| format!("{e:?}"))?;
    let _ = player.open(media).map_err(|e| format!("{e:?}"))?;

    // The first frames.
    wait_for("frames on the subsurface", || {
        surface.showing() && surface.stats().shown >= 30
    })
    .map_err(|e| {
        let seen: Vec<PlayerEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        format!("{e}: {:?}; events {seen:?}", surface.stats())
    })?;
    std::thread::sleep(Duration::from_millis(500));
    check_size(quadrants(&capture())?, expected(script, NARROW), "at first")?;

    // Resized, and back, and again: each change is a sync hold.
    let placed = surface.stats().placed;
    for (i, panel) in [WIDE, NARROW, WIDE, NARROW, WIDE].into_iter().enumerate() {
        script.panel.store(panel, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(if i == 4 { 800 } else { 250 }));
    }
    check_size(quadrants(&capture())?, expected(script, WIDE), "resized")?;
    let stats = surface.stats();
    eprintln!("after the resizes: {stats:?}");
    if stats.placed < placed + 5 {
        return Err(format!(
            "{} geometry changes for 5 resizes",
            stats.placed - placed
        ));
    }
    if let Some(e) = surface.protocol_error() {
        return Err(format!("protocol error: {e}"));
    }
    if stats.not_ready > 0 {
        eprintln!("note: {} frames were not readable", stats.not_ready);
    }

    // The helper killed, as the watchdog does: GPUI goes on.
    surface.kill_helper();
    let mut exited = None;
    let deadline = Instant::now() + WAIT;
    while exited.is_none() && Instant::now() < deadline {
        match events.try_recv() {
            Ok(PlayerEvent::Exited { killed, .. }) => exited = Some(killed),
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    if exited != Some(true) {
        return Err(format!("the helper's exit: {exited:?}"));
    }
    if surface.live() || surface.showing() {
        return Err("the subsurface still shows the killed helper".into());
    }
    let before = script.frames.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(1));
    let drawn = script.frames.load(Ordering::SeqCst) - before;
    if drawn < 20 {
        return Err(format!(
            "GPUI drew {drawn} frames in the second after the kill"
        ));
    }
    if let Ok(q) = quadrants(&capture()) {
        return Err(format!(
            "the video is still on screen after the kill: {q:?}"
        ));
    }

    // The fall back is for good: no helper for the next file, and no
    // window player was given, so it is unavailable.
    let media = Media::new(Location::file(clip).unwrap(), Container::Matroska, "Again")
        .map_err(|e| format!("{e:?}"))?;
    let load = player.open(media).map_err(|e| format!("{e:?}"))?;
    let deadline = Instant::now() + WAIT;
    loop {
        if Instant::now() > deadline {
            return Err("the second load never ended".into());
        }
        match events.try_recv() {
            Ok(PlayerEvent::Output(output)) => {
                return Err(format!("the second load got an output: {output:?}"));
            }
            Ok(PlayerEvent::Ended {
                load: l, reason, ..
            }) if l == load => {
                if reason != EndReason::Unavailable {
                    return Err(format!("the second load ended {reason:?}"));
                }
                break;
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    player.shutdown();
    Ok(())
}

#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn video_plays_in_the_window_resizes_and_survives_a_killed_helper() {
    // Only the disposable compositor, named by an absolute path inside
    // its own folder: never a session's.
    let out = std::env::var_os("HC_OUT").expect("HC_OUT: the harness's folder");
    let display = std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    assert!(
        Path::new(&display).is_absolute() && Path::new(&display).starts_with(&out),
        "WAYLAND_DISPLAY must be the harness's socket, by its absolute path"
    );
    assert!(std::env::var_os("DISPLAY").is_none(), "no X11 display");
    let _ = tracing_subscriber::fmt()
        .with_env_filter("warn,video=info,player=info")
        .with_writer(std::io::stderr)
        .try_init();
    let root = tempfile::tempdir().unwrap();
    let runtime = root.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let clip = clip(root.path());
    let helper = helper();
    assert!(helper.is_file(), "no helper at {}", helper.display());

    let shared = Arc::new(Script {
        panel: AtomicU32::new(NARROW),
        ..Script::default()
    });
    let result = Arc::new(Mutex::new(None));
    let (s, r) = (Arc::clone(&shared), Arc::clone(&result));
    let worker = std::thread::spawn(move || {
        let outcome = script(&s, &clip, &runtime);
        *r.lock().unwrap() = Some(outcome);
        s.quit.store(true, Ordering::SeqCst);
    });
    let window_script = Arc::clone(&shared);
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(720.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let in_window = InWindow::attach_with(window, helper.clone())
                .expect("the video subsurface attaches");
            let surface = in_window.surface.clone();
            *window_script.surface.lock().unwrap() = Some(in_window);
            cx.new(|_| View {
                script: window_script,
                surface,
                hole: Hole::default(),
            })
        })
        .detach();
    });
    worker.join().unwrap();
    let outcome = result.lock().unwrap().take().expect("the script ran");
    if let Err(e) = outcome {
        panic!("{e}");
    }
}
