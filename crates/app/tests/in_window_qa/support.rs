// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the in-window QA tests share: the GPUI window with the video
//! area, generated media, screen captures, the processes under the
//! test, and the harness's compositor.

#![allow(dead_code, reason = "each test uses its own part")]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app::in_window::InWindow;
use app::ui::mini_player::{Actions, Placement, card, placement};
use app::ui::video_area::{Hole, paint_around, video_area};
use gpui::{
    App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Render, Styled as _,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, canvas, div, px, rgb, size,
};

pub const WAIT: Duration = Duration::from_secs(40);
/// The root's background around the video's hole.
pub const BACKGROUND: u32 = 0x0020_2020;
/// The page under the mini player, and the bar under it.
pub const PAGE: u32 = 0x0033_6699;
pub const BAR_COLOUR: u32 = 0x0066_3399;
/// The bar's height, logical px, in the mini player's layout.
pub const BAR: f32 = 80.0;
/// The overlay over the box.
pub const OVERLAY: u32 = 0x0000_8040;

/// What the script thread and the window share.
#[derive(Default)]
pub struct Shared {
    /// The left panel's width, logical px.
    pub panel: AtomicU32,
    pub quit: AtomicBool,
    /// Frames GPUI drew.
    pub frames: AtomicU64,
    /// The window's size, logical px, and its scale (×1000).
    pub viewport: Mutex<(f32, f32)>,
    pub scale: AtomicU32,
    pub surface: Mutex<Option<InWindow>>,
    /// Shut the surface down when quitting (the app's `shut_video`).
    pub keep_surface: AtomicBool,
    /// The video is in the mini player's box, over a page and a bar, as
    /// the app's root lays them out.
    pub mini: AtomicBool,
    /// Where the box was laid out last, while `mini` is set.
    pub placement: Mutex<Option<Placement>>,
    /// The box's expand action ran (a click on the video).
    pub clicked: AtomicBool,
    /// An overlay, as the palette, over the box's top left corner.
    pub overlay: AtomicBool,
}

impl Shared {
    /// The window's subsurface and what plays in it, once it is there.
    pub fn in_window(&self) -> Result<InWindow, String> {
        wait_for("the subsurface", || self.surface.lock().unwrap().is_some())?;
        Ok(self.surface.lock().unwrap().clone().unwrap())
    }

    /// The window's size in logical px.
    pub fn viewport(&self) -> (f32, f32) {
        *self.viewport.lock().unwrap()
    }

    pub fn scale(&self) -> f32 {
        #[expect(clippy::cast_precision_loss)]
        let s = self.scale.load(Ordering::SeqCst) as f32;
        s / 1000.0
    }
}

struct View {
    shared: Arc<Shared>,
    surface: video::VideoSurface,
    hole: Hole,
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shared.quit.load(Ordering::SeqCst) {
            if !self.shared.keep_surface.load(Ordering::SeqCst) {
                self.surface.shutdown();
            }
            cx.quit();
        }
        window.request_animation_frame();
        self.shared.frames.fetch_add(1, Ordering::SeqCst);
        let viewport = window.viewport_size();
        *self.shared.viewport.lock().unwrap() =
            (f32::from(viewport.width), f32::from(viewport.height));
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        self.shared
            .scale
            .store((window.scale_factor() * 1000.0) as u32, Ordering::SeqCst);
        self.hole.clear();
        let hole = self.hole.clone();
        #[expect(clippy::cast_precision_loss)]
        let panel = self.shared.panel.load(Ordering::SeqCst) as f32;
        let content = if self.shared.mini.load(Ordering::SeqCst) {
            let at = placement(
                f32::from(viewport.width) - panel,
                f32::from(viewport.width),
                f32::from(viewport.height),
            );
            *self.shared.placement.lock().unwrap() = Some(at);
            let nothing: app::ui::mini_player::Action = Rc::new(|_, _| {});
            let shared = Arc::clone(&self.shared);
            let actions = Actions {
                expand: Rc::new(move |_, _| {
                    shared.clicked.store(true, Ordering::SeqCst);
                    shared.mini.store(false, Ordering::SeqCst);
                }),
                close: nothing.clone(),
                toggle_pause: nothing,
            };
            // As the app's root: the window opaque, the page in all its
            // room, the box floating over it, and the bar.
            window.set_background_appearance(WindowBackgroundAppearance::Opaque);
            app::ui::mini_player::new_frame(cx);
            // Over the box's top left corner, as the palette or a menu,
            // and drawn after it: it says so as it is laid out.
            let overlay = self.shared.overlay.load(Ordering::SeqCst).then(|| {
                // In the column, which starts after the panel.
                let left = f32::from(viewport.width) - panel - at.margin - at.width - 60.0;
                let top = f32::from(viewport.height)
                    - BAR
                    - at.margin
                    - app::ui::mini_player::CONTROLS
                    - at.height
                    - 60.0;
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(160.0))
                    .h(px(120.0))
                    .bg(rgb(OVERLAY))
                    .child(app::ui::mini_player::over_video())
            });
            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .bg(rgb(PAGE))
                        .child(card(at, self.surface.clone(), false, actions, cx)),
                )
                .child(div().h(px(BAR)).flex_none().bg(rgb(BAR_COLOUR)))
                .children(overlay)
        } else {
            window.set_background_appearance(WindowBackgroundAppearance::Transparent);
            div()
                .flex_1()
                .h_full()
                .child(video_area(self.surface.clone(), self.hole.clone()))
        };
        div()
            .size_full()
            .relative()
            .flex()
            .child(
                // The root's background, around the hole (as AppRoot).
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        paint_around(bounds, hole.get(), rgb(BACKGROUND), window);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(div().w(px(panel)).h_full().bg(rgb(0x0040_4040)))
            .child(content)
    }
}

/// Checks that the test talks only to the harness's compositor.
pub fn guard() {
    let out = std::env::var_os("HC_OUT").expect("HC_OUT: the harness's folder");
    let display = std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    assert!(
        Path::new(&display).is_absolute() && Path::new(&display).starts_with(&out),
        "WAYLAND_DISPLAY must be the harness's socket, by its absolute path"
    );
    assert!(std::env::var_os("DISPLAY").is_none(), "no X11 display");
    if let Some(niri) = std::env::var_os("HC_NIRI_SOCKET") {
        assert!(
            Path::new(&niri).starts_with(&out),
            "HC_NIRI_SOCKET must be the harness's"
        );
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("QA_LOG").unwrap_or_else(|_| "warn,video=info,player=info".into()),
        )
        .with_ansi(false)
        .with_writer(|| Tee)
        .try_init();
}

/// Everything logged, kept for [`warnings`] as it goes to standard error.
static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct Tee;

impl std::io::Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOG.lock().unwrap().extend_from_slice(buf);
        std::io::stderr().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

/// Every warning and error logged so far, whole: what a failure quotes,
/// so that a helper that did not start says why, whatever the output is
/// filtered for.
pub fn warnings() -> String {
    let log = LOG.lock().unwrap();
    String::from_utf8_lossy(&log)
        .lines()
        .filter(|l| l.contains(" WARN ") || l.contains(" ERROR "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A private folder like `$XDG_RUNTIME_DIR`, for the players' run
/// folders.
pub fn runtime_dir(root: &Path) -> PathBuf {
    let runtime = root.join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    runtime
}

pub fn helper() -> PathBuf {
    if let Some(path) = std::env::var_os("NIMBUS_TEST_HELPER") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("helper"))
        .find(|helper| helper.is_file())
        .unwrap_or_else(|| PathBuf::from("helper"))
}

/// Opens a 1280x720 window with the video area, runs `script` on its
/// own thread, and quits when it returns. Panics with its error.
pub fn run_window(
    panel: u32,
    script: impl FnOnce(&Arc<Shared>) -> Result<(), String> + Send + 'static,
) {
    let outcome = run_window_result(panel, script);
    if let Err(e) = outcome {
        panic!("{e}");
    }
}

/// As [`run_window`], returning the script's result.
pub fn run_window_result(
    panel: u32,
    script: impl FnOnce(&Arc<Shared>) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    run_window_with(panel, |_| {}, script)
}

/// As [`run_window_result`], with `setup` run in the app before the
/// window opens.
pub fn run_window_with(
    panel: u32,
    setup: impl FnOnce(&mut App) + 'static,
    script: impl FnOnce(&Arc<Shared>) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let helper = helper();
    assert!(helper.is_file(), "no helper at {}", helper.display());
    let shared = Arc::new(Shared {
        panel: AtomicU32::new(panel),
        ..Shared::default()
    });
    let result = Arc::new(Mutex::new(None));
    let (s, r) = (Arc::clone(&shared), Arc::clone(&result));
    let worker = std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| script(&s)))
            .unwrap_or_else(|p| {
                Err(p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "the script panicked".into()))
            });
        *r.lock().unwrap() = Some(outcome);
        s.quit.store(true, Ordering::SeqCst);
    });
    let window_shared = Arc::clone(&shared);
    gpui_platform::application().run(move |cx: &mut App| {
        setup(cx);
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
            // As the shell's attach_video: redraws and the watchdog's timer.
            app::in_window::keep_in_step(&surface, cx);
            *window_shared.surface.lock().unwrap() = Some(in_window);
            // As the app's shell: the subsurface goes before the window,
            // and the app quits with its last window.
            let closing = surface.clone();
            window.on_window_should_close(cx, move |_, _| {
                closing.shutdown();
                true
            });
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.new(|_| View {
                shared: window_shared,
                surface,
                hole: Hole::default(),
            })
        })
        .detach();
    });
    worker.join().unwrap();
    result.lock().unwrap().take().expect("the script ran")
}

pub fn wait_for(what: &str, done: impl FnMut() -> bool) -> Result<(), String> {
    wait_within(WAIT, what, done)
}

pub fn wait_within(
    limit: Duration,
    what: &str,
    mut done: impl FnMut() -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

// --- Media ----------------------------------------------------------

/// How a generated clip looks and sounds.
#[derive(Clone, Debug)]
pub struct ClipSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub secs: u32,
    /// Audio tracks: (frequency Hz, language).
    pub audio: Vec<(u32, &'static str)>,
    /// An embedded ASS subtitle track drawing a box of this colour
    /// (RGB), language `ja`.
    pub embedded_sub: Option<[u8; 3]>,
    /// A moving test pattern instead of the four quadrants.
    pub pattern: bool,
    /// Faint noise over the quadrants: their colours stay within what
    /// [`find`] takes, but the file is megabytes, as real episodes are.
    pub noisy: bool,
}

impl Default for ClipSpec {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
            secs: 30,
            audio: Vec::new(),
            embedded_sub: None,
            pattern: false,
            noisy: false,
        }
    }
}

/// An ASS file that draws a solid `colour` box at the top-left of the
/// picture for its whole length: a drawing needs no font, so libass
/// shows it in any sandbox.
pub fn ass_box(colour: [u8; 3], secs: u32) -> String {
    // ASS colours are &HBBGGRR&.
    let [r, g, b] = colour;
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Box,Sans,40,&H00{b:02X}{g:02X}{r:02X},&H00000000,&H00000000,&H00000000,\
         0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:00.00,{},Box,,0,0,0,,{{\\pos(160,90)\\p1}}m 0 0 l 320 0 320 180 0 180{{\\p0}}\n",
        ass_time(secs)
    )
}

/// An ASS file with one line of `text` in a system font, in `colour`,
/// large, for its whole length: it shows only where the font can be
/// read.
pub fn ass_text(colour: [u8; 3], text: &str, secs: u32) -> String {
    let [r, g, b] = colour;
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Text,DejaVu Sans,160,&H00{b:02X}{g:02X}{r:02X},&H00000000,&H00000000,&H00000000,\
         -1,0,0,0,100,100,0,0,1,0,0,5,0,0,0,1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:00.00,{},Text,,0,0,0,,{text}\n",
        ass_time(secs)
    )
}

fn ass_time(secs: u32) -> String {
    format!("{}:{:02}:{:02}.00", secs / 3600, secs / 60 % 60, secs % 60)
}

/// Makes the clip at `out` with ffmpeg: red, green / blue, white
/// quadrants (or a moving pattern), HEVC in Matroska.
pub fn clip(out: &Path, spec: &ClipSpec) -> PathBuf {
    let (w, h) = (spec.width / 2, spec.height / 2);
    let d = spec.secs;
    let r = spec.fps;
    let colour = |c: &str| format!("color=c={c}:s={w}x{h}:r={r}:d={d}");
    let dir = out.parent().unwrap();
    let sub = spec.embedded_sub.map(|c| {
        let path = dir.join(format!(
            "{}.embedded.ass",
            out.file_stem().unwrap().to_string_lossy()
        ));
        std::fs::write(&path, ass_box(c, d)).unwrap();
        path
    });
    for encoder in [
        ["-c:v", "hevc_nvenc", "-cq", "24"],
        ["-c:v", "libx265", "-crf", "24"],
    ] {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
        let video_inputs = if spec.pattern {
            cmd.args([
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=s={}x{}:r={r}:d={d}", spec.width, spec.height),
            ]);
            1
        } else {
            for c in ["0xff0000", "0x00ff00", "0x0000ff", "0xffffff"] {
                cmd.args(["-f", "lavfi", "-i", &colour(c)]);
            }
            4
        };
        for (freq, _) in &spec.audio {
            cmd.args([
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency={freq}:sample_rate=48000:duration={d}"),
            ]);
        }
        if let Some(sub) = &sub {
            cmd.arg("-i").arg(sub);
        }
        if spec.pattern {
            cmd.args(["-filter_complex", "[0]format=yuv420p[v]"]);
        } else {
            let noise = if spec.noisy {
                "noise=alls=10:allf=t,"
            } else {
                ""
            };
            cmd.args([
                "-filter_complex",
                &format!(
                    "[0][1][2][3]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0,{noise}\
                     scale=out_color_matrix=bt709:out_range=tv,format=yuv420p[v]"
                ),
            ]);
        }
        cmd.args(["-map", "[v]"]);
        for (i, (_, lang)) in spec.audio.iter().enumerate() {
            cmd.args(["-map", &format!("{}:a", video_inputs + i)]);
            cmd.args([format!("-metadata:s:a:{i}"), format!("language={lang}")]);
        }
        if sub.is_some() {
            cmd.args(["-map", &format!("{}:s", video_inputs + spec.audio.len())]);
            cmd.args(["-metadata:s:s:0", "language=ja", "-c:s", "ass"]);
        }
        if !spec.audio.is_empty() {
            cmd.args(["-c:a", "libopus", "-b:a", "48k"]);
        }
        cmd.args(["-color_primaries", "bt709", "-color_trc", "bt709"])
            .args(["-colorspace", "bt709", "-color_range", "tv"])
            .args(["-g", &(spec.fps).to_string()])
            .args(encoder)
            .arg(out);
        let status = cmd.status().expect("ffmpeg runs");
        if status.success() {
            if let Some(sub) = sub {
                let _ = std::fs::remove_file(sub);
            }
            return out.to_path_buf();
        }
    }
    panic!("ffmpeg could not make the clip");
}

// --- Captures -------------------------------------------------------

/// A screen capture, RGB.
pub struct Capture {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

pub fn capture() -> Result<Capture, String> {
    let out = Command::new("grim")
        .args(["-t", "ppm", "-"])
        .output()
        .map_err(|e| format!("grim: {e}"))?;
    if !out.status.success() {
        return Err("grim failed".into());
    }
    parse_ppm(&out.stdout).ok_or_else(|| "grim gave no P6 image".into())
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

pub type Box4 = (usize, usize, usize, usize);

/// The bounding box (x0, y0, x1, y1) of pixels close to `colour`, and
/// how many there are.
pub fn find(c: &Capture, colour: [u8; 3]) -> Option<(Box4, usize)> {
    let mut b: Option<Box4> = None;
    let mut n = 0;
    for y in 0..c.height {
        for x in 0..c.width {
            let i = (y * c.width + x) * 3;
            let near = (0..3).all(|k| c.rgb[i + k].abs_diff(colour[k]) <= 40);
            if near {
                n += 1;
                b = Some(b.map_or((x, y, x + 1, y + 1), |(x0, y0, x1, y1)| {
                    (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1))
                }));
            }
        }
    }
    b.map(|b| (b, n))
}

/// How many pixels are close to `colour`.
pub fn count(c: &Capture, colour: [u8; 3]) -> usize {
    find(c, colour).map_or(0, |(_, n)| n)
}

/// The four quadrants, in order, and the whole picture's size, or why
/// they are not there.
pub fn quadrants(c: &Capture) -> Result<(usize, usize), String> {
    let get = |name: &str, colour| {
        find(c, colour)
            .map(|(b, _)| b)
            .ok_or(format!("no {name} on screen"))
    };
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
pub fn expected(shared: &Shared, panel: u32) -> (usize, usize) {
    let (w, h) = shared.viewport();
    #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let area = video::Rect {
        x: panel as i32,
        y: 0,
        width: w as i32 - panel as i32,
        height: h as i32,
    };
    let fitted = video::fit(area);
    let scale = shared.scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let px = |v: i32| (v as f32 * scale).round() as usize;
    (px(fitted.width), px(fitted.height))
}

pub fn check_size(seen: (usize, usize), want: (usize, usize), when: &str) -> Result<(), String> {
    let close = |a: usize, b: usize| a.abs_diff(b) <= 6;
    if close(seen.0, want.0) && close(seen.1, want.1) {
        Ok(())
    } else {
        Err(format!(
            "{when}: the video is {seen:?} on screen, the area says {want:?}"
        ))
    }
}

/// The quadrants are on screen at the area's size for `panel`, within a
/// few tries (a frame may be on its way).
pub fn video_in_place(shared: &Shared, panel: u32, when: &str) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..10 {
        match capture().and_then(|c| quadrants(&c)) {
            Ok(seen) => match check_size(seen, expected(shared, panel), when) {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            },
            Err(e) => last = format!("{when}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(last)
}

// --- Processes ------------------------------------------------------

/// A process, from `/proc/<pid>/stat`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub comm: String,
    /// Clock ticks after boot: with the pid, names one process.
    pub start: u64,
}

pub fn proc_of(pid: u32) -> Option<Proc> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat[open + 1..close].to_owned();
    let rest: Vec<&str> = stat[close + 2..].split(' ').collect();
    // state ppid pgrp session tty tpgid flags minflt cminflt majflt
    // cmajflt utime stime cutime cstime priority nice threads itreal
    // starttime
    let state = rest.first()?;
    if *state == "Z" || *state == "X" {
        return None;
    }
    Some(Proc {
        pid,
        ppid: rest.get(1)?.parse().ok()?,
        pgid: rest.get(2)?.parse().ok()?,
        comm,
        start: rest.get(19)?.parse().ok()?,
    })
}

fn all_procs() -> Vec<Proc> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(proc_of)
        .collect()
}

/// The living processes below `root`.
pub fn descendants(root: u32) -> Vec<Proc> {
    let all = all_procs();
    let mut out = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for p in all.iter().filter(|p| p.ppid == parent) {
            frontier.push(p.pid);
            out.push(p.clone());
        }
    }
    out
}

/// The living processes below this one.
pub fn children() -> Vec<Proc> {
    descendants(std::process::id())
}

/// Whether `p` still lives (the same pid and start).
pub fn alive(p: &Proc) -> bool {
    proc_of(p.pid).is_some_and(|q| q.start == p.start)
}

/// The processes in process group `pgid`.
pub fn group(pgid: u32) -> Vec<Proc> {
    all_procs().into_iter().filter(|p| p.pgid == pgid).collect()
}

/// The helper's processes: those named `helper` below this one.
pub fn helpers() -> Vec<Proc> {
    children()
        .into_iter()
        .filter(|p| p.comm == "helper")
        .collect()
}

/// The mpv processes below this one.
pub fn mpvs() -> Vec<Proc> {
    children().into_iter().filter(|p| p.comm == "mpv").collect()
}

pub fn fd_count(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd")).map_or(0, Iterator::count)
}

/// Resident memory in KiB.
pub fn rss_kib(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        })
        .unwrap_or(0)
}

// --- The compositor -------------------------------------------------

/// `niri msg` on the harness's niri, never the session's.
pub fn niri(args: &[&str]) -> Result<String, String> {
    let socket = std::env::var_os("HC_NIRI_SOCKET").ok_or("no HC_NIRI_SOCKET")?;
    let out_dir = std::env::var_os("HC_OUT").ok_or("no HC_OUT")?;
    if !Path::new(&socket).starts_with(&out_dir) {
        return Err("HC_NIRI_SOCKET is not the harness's".into());
    }
    let out = Command::new("niri")
        .arg("msg")
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin")
        .env("NIRI_SOCKET", &socket)
        .output()
        .map_err(|e| format!("niri msg: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "niri msg {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

// --- A private sound server -----------------------------------------

/// The private `PipeWire` daemon's configuration: the native protocol,
/// a null sink driven by its own timer, and nothing that opens a sound
/// card. Only a session manager limited to linking (`-p policy`, no
/// hardware monitors) runs beside it.
const PIPEWIRE_CONF: &str = r"
context.properties = {
    core.daemon = true
    core.name = pipewire-0
    default.clock.rate = 48000
    support.dbus = false
    module.x11.bell = false
    mem.allow-mlock = false
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-access }
    { name = libpipewire-module-profiler }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
]
context.objects = [
    { factory = spa-node-factory
        args = {
            factory.name    = support.node.driver
            node.name       = Dummy-Driver
            node.group      = pipewire.dummy
            priority.driver = 20000
        }
    }
    { factory = adapter
        args = {
            factory.name    = support.null-audio-sink
            node.name       = qa-sink
            media.class     = Audio/Sink
            object.linger   = true
            audio.position  = [ FL FR ]
            node.driver     = true
            priority.driver = 1000
        }
    }
]
";

/// A `PipeWire` daemon of the test's own, with a null sink only, in the
/// harness's runtime folder: the helper's sound grant names its socket
/// there. Stopped by its PIDs when dropped.
pub struct SoundServer {
    runtime: PathBuf,
    home: PathBuf,
    daemon: std::process::Child,
    session: Option<std::process::Child>,
}

impl SoundServer {
    /// Starts it in `$XDG_RUNTIME_DIR`, which must be the harness's.
    pub fn start(scratch: &Path) -> Result<Self, String> {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("no runtime dir")?);
        let out = std::env::var_os("HC_OUT").ok_or("no HC_OUT")?;
        if !runtime.starts_with(&out) {
            return Err("XDG_RUNTIME_DIR is not the harness's".into());
        }
        if runtime.join("pipewire-0").exists() {
            return Err("a sound server already runs there".into());
        }
        let home = scratch.join("sound-home");
        std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        let conf = scratch.join("pipewire-qa.conf");
        std::fs::write(&conf, PIPEWIRE_CONF).map_err(|e| e.to_string())?;
        let log = |name: &str| {
            std::fs::File::create(scratch.join(name))
                .map_or_else(|_| std::process::Stdio::null(), std::process::Stdio::from)
        };
        let daemon = Command::new("pipewire")
            .arg("-c")
            .arg(&conf)
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("HOME", &home)
            .stdout(log("pipewire.log"))
            .stderr(log("pipewire.err"))
            .spawn()
            .map_err(|e| format!("pipewire: {e}"))?;
        let mut server = Self {
            runtime,
            home,
            daemon,
            session: None,
        };
        wait_for("the sound server's socket", || {
            server.runtime.join("pipewire-0").exists()
        })?;
        let session = Command::new("wireplumber")
            .args(["-p", "policy"])
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("XDG_RUNTIME_DIR", &server.runtime)
            .env("HOME", &server.home)
            .stdout(log("session.log"))
            .stderr(log("session.err"))
            .spawn()
            .map_err(|e| format!("wireplumber: {e}"))?;
        server.session = Some(session);
        std::thread::sleep(Duration::from_secs(1));
        server.only_ours()?;
        Ok(server)
    }

    fn tool(&self, program: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new("timeout")
            .arg("10")
            .arg(program)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("HOME", &self.home)
            .output()
            .map_err(|e| format!("{program}: {e}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The daemon's objects.
    pub fn dump(&self) -> Result<Vec<serde_json::Value>, String> {
        let text = self.tool("pw-dump", &[])?;
        serde_json::from_str(&text).map_err(|e| format!("pw-dump: {e}"))
    }

    /// The nodes: (id, `info.props`, state).
    pub fn nodes(&self) -> Result<Vec<(u64, serde_json::Value, String)>, String> {
        Ok(self
            .dump()?
            .into_iter()
            .filter(|o| o["type"] == "PipeWire:Interface:Node")
            .map(|o| {
                (
                    o["id"].as_u64().unwrap_or(0),
                    o["info"]["props"].clone(),
                    o["info"]["state"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect())
    }

    /// No sound card is reachable: the only sink is ours, and there are
    /// no devices.
    pub fn only_ours(&self) -> Result<(), String> {
        let dump = self.dump()?;
        let devices = dump
            .iter()
            .filter(|o| o["type"] == "PipeWire:Interface:Device")
            .count();
        let sinks: Vec<String> = self
            .nodes()?
            .into_iter()
            .filter(|(_, p, _)| p["media.class"] == "Audio/Sink")
            .map(|(_, p, _)| p["node.name"].as_str().unwrap_or("").to_owned())
            .collect();
        if devices > 0 || sinks != ["qa-sink"] {
            return Err(format!(
                "the sound server reaches more than its null sink: {devices} devices, sinks {sinks:?}"
            ));
        }
        Ok(())
    }

    /// The playback streams: (node id, properties, state).
    pub fn streams(&self) -> Result<Vec<(u64, serde_json::Value, String)>, String> {
        Ok(self
            .nodes()?
            .into_iter()
            .filter(|(_, p, _)| p["media.class"] == "Stream/Output/Audio")
            .collect())
    }

    /// Over `cycles` graph cycles, how many each follower node (by id)
    /// finished, and how many frames the clock moved.
    pub fn profile(&self, cycles: u32) -> Result<(BTreeMap<u64, u32>, u64), String> {
        let n = cycles.to_string();
        let text = self.tool("pw-profiler", &["-J", "-n", &n])?;
        let records: Vec<serde_json::Value> =
            serde_json::from_str(text.trim().trim_end_matches(','))
                .or_else(|_| {
                    // Older tools leave the array open.
                    serde_json::from_str(&format!("{}]", text.trim().trim_end_matches(',')))
                })
                .map_err(|e| format!("pw-profiler: {e}: {text:.300}"))?;
        let mut finished = BTreeMap::new();
        let mut positions = Vec::new();
        for r in &records {
            if r["type"] == "clock"
                && let Some(p) = r["position"].as_u64()
            {
                positions.push(p);
            }
            if r["type"] == "follower"
                && r["status"] == "finished"
                && let Some(id) = r["id"].as_u64()
            {
                *finished.entry(id).or_insert(0) += 1;
            }
        }
        let moved = match (positions.iter().min(), positions.iter().max()) {
            (Some(a), Some(b)) => b - a,
            _ => 0,
        };
        Ok((finished, moved))
    }
}

impl Drop for SoundServer {
    fn drop(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = session.kill();
            let _ = session.wait();
        }
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// Sends `signal` to `p`, a process below this one, if it is still the
/// same process.
pub fn signal(p: &Proc, signal: rustix::process::Signal) -> Result<(), String> {
    if !alive(p) || !descendants(std::process::id()).iter().any(|q| q == p) {
        return Err(format!("{p:?} is not a living process of this test"));
    }
    let pid = rustix::process::Pid::from_raw(i32::try_from(p.pid).map_err(|e| e.to_string())?)
        .ok_or("pid 0")?;
    rustix::process::kill_process(pid, signal).map_err(|e| e.to_string())
}
