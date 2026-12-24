// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//! The helper is killed in one of two ways, one test each:
//!
//! - as asked (`kill_helper`);
//! - by the watchdog itself. The video is paused and GPUI is idle, and
//!   `hostile-fence` (`spikes/hostile-fence`) puts a write fence that
//!   never signals in time on the buffer on screen. Only the app's
//!   timer (`keep_in_step`) can find it.
//!
//! A third test panics on GPUI's thread once the video shows, and checks
//! that the crate's panic hook shut the subsurface down before the
//! unwinding reached the view.
//!
//! The window draws only when the script asks, never by animation
//! frames, so that an idle GPUI is idle here as in the app.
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
//! The seam check runs the same way, with niri at a fractional scale and
//! a magenta backdrop, and `NIMBUS_TEST_SEAM=1` added to the test's
//! environment:
//!
//! ```text
//! HC_RUST_LOG=warn run.sh --out "$out" --timeout 300 \
//!     --scale 1.25 --backdrop ff00ff -- \
//!     /usr/bin/bash -c 'until [ -e "$HC_OUT/done" ]; do sleep 0.2; done' &
//! ```
//!
//! It refuses to run without `HC_OUT`, or with a `WAYLAND_DISPLAY` that
//! is not an absolute path inside it, or with an X11 `DISPLAY`.
//! `NIMBUS_TEST_HELPER` names the helper binary; by default it is the
//! first `helper` in a folder above the test's, `target/debug/helper`.
//! `NIMBUS_TEST_HOSTILE_FENCE` names the `hostile-fence` binary, which the
//! watchdog's test needs. With `NIMBUS_TEST_SEAM`, the captures are also
//! checked for a seam around the video. That needs the harness's
//! `--scale` and `--backdrop ff00ff` options (on `m4/harness-scale`).

// A Wayland subsurface: Linux only (ADR 0035).
#![cfg(target_os = "linux")]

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
    /// Bumped by the script for each frame it wants drawn.
    wake: AtomicU64,
    /// The next draw panics.
    panic: AtomicBool,
    /// Whether the subsurface was shut down when that panic's unwinding
    /// reached the view.
    shut_when_unwound: Mutex<Option<bool>>,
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
        if self.script.panic.load(Ordering::SeqCst) {
            let _seen = Unwound(Arc::clone(&self.script), self.surface.clone());
            panic!("a deliberate panic on GPUI's thread");
        }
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

/// Notes, as the panic unwinds through the view, whether the hook has
/// already shut the subsurface down.
struct Unwound(Arc<Script>, video::VideoSurface);

impl Drop for Unwound {
    fn drop(&mut self) {
        *self.0.shut_when_unwound.lock().unwrap() = Some(self.1.is_shut_down());
    }
}

fn helper() -> PathBuf {
    if let Some(path) = std::env::var_os("NIMBUS_TEST_HELPER") {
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
/// How the helper dies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// `kill_helper`.
    Asked,
    /// The watchdog, over a stalled buffer.
    Watchdog,
    /// No kill: a panic on GPUI's thread, which must shut the
    /// subsurface down before GPUI unwinds.
    Panic,
}

/// Has the window drawn again.
fn redraw(script: &Script) {
    script.wake.fetch_add(1, Ordering::SeqCst);
}

fn script(script: &Arc<Script>, clip: &Path, runtime: &Path, ending: Ending) -> Result<(), String> {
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
    redraw(script);
    av_sync(&surface, &player)?;
    std::thread::sleep(Duration::from_millis(500));
    let first = capture();
    check_size(quadrants(&first)?, expected(script, NARROW), "at first")?;
    if std::env::var_os("NIMBUS_TEST_SEAM").is_some() {
        seam(&first)?;
    }

    resizes(script, &surface)?;
    if ending == Ending::Panic {
        script.panic.store(true, Ordering::SeqCst);
        redraw(script);
        wait_for("the hook's shutdown", || surface.is_shut_down())?;
        if surface.live() {
            return Err("live after the panic".into());
        }
        player.shutdown();
        return Ok(());
    }
    let mut fence = None;
    match ending {
        Ending::Panic => unreachable!(),
        Ending::Asked => surface.kill_helper(),
        Ending::Watchdog => {
            player
                .control(player::Control::Pause)
                .map_err(|e| format!("{e:?}"))?;
            std::thread::sleep(Duration::from_millis(700));
            fence = Some(stall(&surface)?);
        }
    }
    let asked = Instant::now();
    let exited = exit(&events);
    if exited != Some(true) {
        return Err(format!("the helper's exit: {exited:?}"));
    }
    let killed = surface.stats().killed;
    eprintln!("killed {:?} after it was asked or stalled", asked.elapsed());
    match ending {
        Ending::Asked if killed != 1 => return Err(format!("{killed} kills")),
        Ending::Watchdog if killed != 1 => {
            return Err(format!("{killed} kills by the watchdog"));
        }
        _ => {}
    }
    if ending == Ending::Watchdog && asked.elapsed() > Duration::from_millis(2500) {
        return Err(format!("the watchdog took {:?}", asked.elapsed()));
    }
    if surface.live() || surface.showing() {
        return Err("the subsurface still shows the killed helper".into());
    }
    // GPUI goes on: 20 frames asked for in a second, one at a time.
    let before = script.frames.load(Ordering::SeqCst);
    for _ in 0..20 {
        redraw(script);
        std::thread::sleep(Duration::from_millis(50));
    }
    let drawn = script.frames.load(Ordering::SeqCst) - before;
    if drawn < 15 {
        return Err(format!(
            "GPUI drew {drawn} of 20 frames in the second after the kill"
        ));
    }
    if let Ok(q) = quadrants(&capture()) {
        return Err(format!(
            "the video is still on screen after the kill: {q:?}"
        ));
    }

    fall_back(&player, &events, clip)?;
    player.shutdown();
    if let Some(mut fence) = fence {
        let exit = fence.wait().map_err(|e| e.to_string())?;
        if !exit.success() {
            return Err(format!("hostile-fence: {exit}"));
        }
    }
    Ok(())
}

/// The helper hears when each frame was presented, and its A/V sync is
/// settled: `audio-delay`, read over the helper's IPC, holds still within
/// 0..=100 ms. It moves only when presentation is later than the helper's
/// hysteresis (8 ms) allows. This harness cannot say what a display would
/// do: nested niri stamps a frame when its own swap returns (s5e.md, "The
/// harness's presentation times"). While niri is idle, as with this
/// 30 fps clip and a window that draws only when asked, that is within
/// about 2 ms of the target, so here the delay stays 0. A 60 fps clip on
/// the 60 Hz output keeps niri busy and would read about 25 ms.
fn av_sync(surface: &video::VideoSurface, player: &player::HelperPlayer) -> Result<(), String> {
    let delay = || {
        let name = player::ipc::OptionName::new("options/audio-delay");
        match player.property(player::ipc::Property::Option(name), Duration::from_secs(2)) {
            Some(player::ipc::PropertyValue::Scalar(player::ipc::Scalar::Float(v))) => Some(v),
            _ => None,
        }
    };
    // Past the helper's first window: 60 presentations over 2 s.
    wait_for("60 presentations", || surface.stats().presented >= 60)?;
    std::thread::sleep(Duration::from_millis(2500));
    let mut values = Vec::new();
    for _ in 0..12 {
        let v = delay().ok_or("audio-delay could not be read")?;
        if values.last() != Some(&v) {
            values.push(v);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let presented = surface.stats().presented;
    eprintln!("audio-delay {values:?}, {presented} presented");
    let settled = values.len() <= 2 && values.iter().all(|v| (0.0..=0.1).contains(v));
    if !settled {
        return Err(format!("audio-delay did not settle: {values:?}"));
    }
    Ok(())
}

/// How the helper exited: killed or not, `None` if it did not.
fn exit(events: &async_channel::Receiver<PlayerEvent>) -> Option<bool> {
    let mut exited = None;
    let deadline = Instant::now() + WAIT;
    while exited.is_none() && Instant::now() < deadline {
        match events.try_recv() {
            Ok(PlayerEvent::Exited { killed, .. }) => exited = Some(killed),
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    exited
}

/// Resized, and back, and again.
fn resizes(script: &Script, surface: &video::VideoSurface) -> Result<(), String> {
    // Resized, and back, and again: each change is a sync hold.
    let placed = surface.stats().placed;
    for (i, panel) in [WIDE, NARROW, WIDE, NARROW, WIDE].into_iter().enumerate() {
        script.panel.store(panel, Ordering::SeqCst);
        redraw(script);
        std::thread::sleep(Duration::from_millis(if i == 4 { 800 } else { 250 }));
    }
    let resized = capture();
    check_size(quadrants(&resized)?, expected(script, WIDE), "resized")?;
    if std::env::var_os("NIMBUS_TEST_SEAM").is_some() {
        seam(&resized)?;
    }
    let stats = surface.stats();
    eprintln!("after the resizes: {stats:?}");
    if stats.placed < placed + 5 {
        return Err(format!(
            "{} geometry changes for 5 resizes",
            stats.placed - placed
        ));
    }
    // Each resize, a hold, unless the buffer on screen was not ready.
    if stats.holds + stats.sync_skipped < 5 || stats.holds < 3 {
        return Err(format!(
            "{} holds ({} skipped) for 5 resizes",
            stats.holds, stats.sync_skipped
        ));
    }
    if let Some(e) = surface.protocol_error() {
        return Err(format!("protocol error: {e}"));
    }
    if stats.not_ready > 0 {
        eprintln!("note: {} frames were not readable", stats.not_ready);
    }

    Ok(())
}

/// The next file, after the kill.
fn fall_back(
    player: &player::HelperPlayer,
    events: &async_channel::Receiver<PlayerEvent>,
    clip: &Path,
) -> Result<(), String> {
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
    Ok(())
}

/// Puts a write fence that signals only in 6 s on the buffer on screen,
/// through `hostile-fence`, and returns once it is on.
fn stall(surface: &video::VideoSurface) -> Result<std::process::Child, String> {
    use std::io::BufRead as _;
    let tool = std::env::var_os("NIMBUS_TEST_HOSTILE_FENCE")
        .ok_or("NIMBUS_TEST_HOSTILE_FENCE: the hostile-fence binary")?;
    let dmabuf = surface
        .on_screen_dmabuf()
        .ok_or("no buffer on screen to stall")?;
    let mut child = Command::new(tool)
        .arg("6000")
        .stdin(std::process::Stdio::from(dmabuf))
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("hostile-fence: {e}"))?;
    let mut line = String::new();
    let stdout = child.stdout.take().ok_or("no stdout")?;
    std::io::BufReader::new(stdout)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.trim() != "armed" {
        let _ = child.wait();
        return Err(format!("hostile-fence did not arm: {line:?}"));
    }
    Ok(child)
}

/// Fails if the compositor's backdrop shows around the video: the hole
/// and the subsurface out of step by a pixel at a fractional scale. For
/// this the compositor's backdrop must be magenta (`NIMBUS_TEST_SEAM`).
/// The pixels one and two outside the picture are checked where a
/// magenta tint cannot come from the picture's own edge: over red at
/// the top, over blue at the bottom, all down the left.
fn seam(c: &Capture) -> Result<(), String> {
    let (red, white) = (
        find(c, [255, 0, 0]).ok_or("no red")?,
        find(c, [255, 255, 255]).ok_or("no white")?,
    );
    let (x0, y0, x1, y1) = (red.0, red.1, white.2, white.3);
    let magenta = |x: usize, y: usize| {
        let at = (y * c.width + x) * 3;
        let rgb = [c.rgb[at], c.rgb[at + 1], c.rgb[at + 2]];
        let green = rgb[1].saturating_add(24);
        (rgb[0] > green && rgb[2] > green).then_some((x, y, rgb))
    };
    let (mid_x, mid_y) = (usize::midpoint(x0, x1), usize::midpoint(y0, y1));
    let mut points = Vec::new();
    for d in 1..=2 {
        if y0 >= d {
            points.extend((x0 + 2..mid_x - 2).map(|x| (x, y0 - d)));
        }
        if y1 + d <= c.height {
            points.extend((x0 + 2..mid_x - 2).map(|x| (x, y1 + d - 1)));
        }
        if x0 >= d {
            points.extend(
                (y0 + 2..y1 - 2)
                    .filter(|&y| y.abs_diff(mid_y) > 3)
                    .map(|y| (x0 - d, y)),
            );
        }
    }
    let bad: Vec<_> = points
        .into_iter()
        .filter_map(|(x, y)| magenta(x, y))
        .collect();
    eprintln!(
        "seam check: {} tinted pixels, first {:?}",
        bad.len(),
        bad.first()
    );
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "a seam around the video: {} pixels show the backdrop, first {:?}",
            bad.len(),
            bad.first()
        ))
    }
}

#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn video_plays_in_the_window_resizes_and_survives_a_killed_helper() {
    end_to_end(Ending::Asked);
}

#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim, the helper and hostile-fence"]
fn the_watchdog_kills_a_helper_whose_buffer_stalls_on_screen() {
    end_to_end(Ending::Watchdog);
}

#[test]
#[ignore = "needs the headless compositor, an NVIDIA GPU, ffmpeg, grim and the helper"]
fn a_panic_on_gpuis_thread_shuts_the_subsurface_down_first() {
    end_to_end(Ending::Panic);
}

fn end_to_end(ending: Ending) {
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
        let outcome = script(&s, &clip, &runtime, ending);
        *r.lock().unwrap() = Some(outcome);
        s.quit.store(true, Ordering::SeqCst);
    });
    let window_script = Arc::clone(&shared);
    let run = std::panic::AssertUnwindSafe(move || {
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
                app::in_window::keep_in_step(&surface, cx);
                *window_script.surface.lock().unwrap() = Some(in_window);
                cx.new(|cx| {
                    // Draws when the script asks: a poll, which draws nothing
                    // by itself.
                    let script = Arc::clone(&window_script);
                    cx.spawn(async move |view, cx| {
                        let mut seen = 0;
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(10))
                                .await;
                            let wake = script.wake.load(Ordering::SeqCst);
                            let quit = script.quit.load(Ordering::SeqCst);
                            if wake != seen || quit {
                                seen = wake;
                                if view.update(cx, |_, cx| cx.notify()).is_err() {
                                    break;
                                }
                            }
                        }
                    })
                    .detach();
                    View {
                        script: window_script,
                        surface,
                        hole: Hole::default(),
                    }
                })
            })
            .detach();
        });
    });
    let unwound = std::panic::catch_unwind(run);
    if ending == Ending::Panic {
        assert!(unwound.is_err(), "GPUI's thread panicked");
        // GPUI is gone: the script must not wait on it.
        shared.quit.store(true, Ordering::SeqCst);
        let shut = *shared.shut_when_unwound.lock().unwrap();
        assert_eq!(shut, Some(true), "shut down before the unwinding");
    } else if let Err(e) = unwound {
        std::panic::resume_unwind(e);
    }
    worker.join().unwrap();
    let outcome = result.lock().unwrap().take().expect("the script ran");
    if let Err(e) = outcome {
        panic!("{e}");
    }
}
