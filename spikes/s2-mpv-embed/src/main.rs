// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S2: mpv video inside a GPUI window, through a Wayland subsurface.
//!
//! Usage:
//!   s2-mpv-embed [--file F] [--sub S]   interactive: watch and use the keys
//!   s2-mpv-embed --bench                plays the test media, prints a report
//!
//! Options:
//!   --media DIR     test media from gen-media.sh (default target/media)
//!   --above         put the video above GPUI's surface instead of below
//!   --hwdec MODE    mpv hwdec (default auto)
//!   --no-cap        lift GPUI's 30 fps cap for unfocused windows
//!   --volume N      mpv volume (default 0: the bench runs silently)
//!   --scale-check   bench only the 1080p H.264 file (quick runs)
//!   --timing-offset S  mpv video-timing-offset (default 0)
//!   --shot-dir DIR  where screenshots go (default target/shots)
//!
//! Keys: space pause, f fullscreen, s/a cycle subtitle/audio track,
//! left/right seek 5 s, [ ] speed, q quit.

const USAGE: &str = "\
Usage:
  s2-mpv-embed [--file F] [--sub S]   interactive: watch and use the keys
  s2-mpv-embed --bench                plays the test media, prints a report

Options:
  --media DIR        test media from gen-media.sh (default target/media)
  --above            put the video above GPUI's surface instead of below
  --hwdec MODE       mpv hwdec (default auto)
  --no-cap           lift GPUI's 30 fps cap for unfocused windows
  --volume N         mpv volume (default 0: the bench runs silently)
  --scale-check      bench only the 1080p H.264 file (quick runs)
  --timing-offset S  mpv video-timing-offset (default 0)
  --shot-dir DIR     where screenshots go (default target/shots)

Environment: S2_TRACE=FILE writes a timing trace at exit.

Keys: space pause, f fullscreen, s/a cycle subtitle/audio track,
left/right seek 5 s, [ ] speed, q quit.";

mod bench;
mod mpv;
mod trace;
mod video;

use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, Window, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, canvas, div, prelude::*, px, rgb, rgba, size,
};
use gpui_platform::application;

use crate::{
    mpv::{Event, Mpv},
    video::{Geometry, VideoSurface},
};

#[derive(Clone)]
pub struct Opts {
    pub bench: bool,
    pub media: PathBuf,
    pub file: Option<PathBuf>,
    pub sub: Option<PathBuf>,
    pub above: bool,
    pub hwdec: String,
    pub no_cap: bool,
    pub volume: String,
    pub quick: bool,
    pub timing_offset: String,
    pub shot_dir: PathBuf,
}

/// What the mpv event thread publishes for the UI and the bench.
#[derive(Default, Clone)]
pub struct Status {
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub loaded: u64,
    pub restarts: u64,
    pub ended: u64,
}

pub struct Player {
    pub mpv: Arc<Mpv>,
    pub status: Mutex<Status>,
    pub cv: Condvar,
    pub logs: Mutex<Vec<String>>,
    pub quit: AtomicBool,
    /// Times of GPUI renders, to measure the overlay's frame rate.
    pub gpui_frames: Mutex<Vec<Instant>>,
    pub video: Mutex<Option<Arc<VideoSurface>>>,
}

impl Player {
    pub fn video(&self) -> Arc<VideoSurface> {
        self.video.lock().unwrap().clone().expect("video surface")
    }

    /// Waits until `pick(status)` passes `after`, or the timeout.
    pub fn wait_for(&self, after: u64, pick: fn(&Status) -> u64, timeout: Duration) -> bool {
        let st = self.status.lock().unwrap();
        let (_st, r) = self
            .cv
            .wait_timeout_while(st, timeout, |s| pick(s) <= after)
            .unwrap();
        !r.timed_out()
    }
}

fn spawn_event_thread(player: Arc<Player>) {
    let mut events = player.mpv.events().expect("one event reader");
    std::thread::Builder::new()
        .name("mpv-events".into())
        .spawn(move || {
            loop {
                match events.wait_event(0.05) {
                    Event::Log {
                        prefix,
                        level,
                        text,
                    } => {
                        let line = format!("[{prefix}] {level}: {}", text.trim_end());
                        if level == "error" || level == "fatal" || level == "warn" {
                            eprintln!("mpv {line}");
                        }
                        trace::event(|| format!("mpv {line}"));
                        player.logs.lock().unwrap().push(line);
                    }
                    Event::Other(id) => {
                        let mut st = player.status.lock().unwrap();
                        match id {
                            mpv::EVENT_FILE_LOADED => st.loaded += 1,
                            mpv::EVENT_PLAYBACK_RESTART => st.restarts += 1,
                            mpv::EVENT_END_FILE => st.ended += 1,
                            mpv::EVENT_SHUTDOWN => return,
                            mpv::EVENT_NONE => {}
                            _ => {}
                        }
                        drop(st);
                        player.cv.notify_all();
                    }
                }
                let time_pos = player.mpv.get_f64("time-pos").unwrap_or(0.0);
                let duration = player.mpv.get_f64("duration").unwrap_or(0.0);
                let paused = player.mpv.get("pause").as_deref() == Some("yes");
                let mut st = player.status.lock().unwrap();
                st.time_pos = time_pos;
                st.duration = duration;
                st.paused = paused;
            }
        })
        .expect("spawn mpv event thread");
}

struct PlayerView {
    player: Arc<Player>,
    video: Arc<VideoSurface>,
    focus: FocusHandle,
    started: Instant,
    first_frame: bool,
}

impl PlayerView {
    fn key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mpv = &self.player.mpv;
        let r = match ev.keystroke.key.as_str() {
            "space" => mpv.command(&["cycle", "pause"]),
            "f" => {
                window.toggle_fullscreen();
                Ok(())
            }
            "s" => mpv.command(&["cycle", "sid"]),
            "a" => mpv.command(&["cycle", "aid"]),
            "left" => mpv.command(&["seek", "-5"]),
            "right" => mpv.command(&["seek", "5"]),
            "[" => mpv.command(&["multiply", "speed", "0.8"]),
            "]" => mpv.command(&["multiply", "speed", "1.25"]),
            "q" => {
                self.video.shutdown();
                cx.quit();
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("{e}");
        }
    }
}

impl Render for PlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.player.quit.load(Ordering::Relaxed) {
            // Stop EGL before GPUI closes the wl_display it shares.
            self.video.shutdown();
            cx.quit();
        }
        let now = Instant::now();
        if !self.first_frame {
            self.first_frame = true;
            println!("scale factor: {}", window.scale_factor());
            window.focus(&self.focus, cx);
        }
        self.player.gpui_frames.lock().unwrap().push(now);
        self.video.parent_feedback();
        // The overlay animates all the time, so its smoothness can be judged
        // while the video plays.
        window.request_animation_frame();

        let st = self.player.status.lock().unwrap().clone();
        let t = (now - self.started).as_secs_f32();
        let progress = if st.duration > 0.0 {
            (st.time_pos / st.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let video = self.video.clone();
        let panel = rgb(0x1b_2029);

        let video_area = div()
            .flex_1()
            .h_full()
            .relative()
            // Transparent: the subsurface below shows through this hole.
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let x0 = bounds.origin.x.as_f32().floor();
                        let y0 = bounds.origin.y.as_f32().floor();
                        let x1 = (bounds.origin.x + bounds.size.width).as_f32().ceil();
                        let y1 = (bounds.origin.y + bounds.size.height).as_f32().ceil();
                        video.place(Geometry {
                            x: x0 as i32,
                            y: y0 as i32,
                            w: (x1 - x0) as i32,
                            h: (y1 - y0) as i32,
                            scale: window.scale_factor(),
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top_3()
                    .left_3()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgba(0x0000_0099))
                    .text_color(rgb(0xffffff))
                    .text_sm()
                    .child("GPUI overlay"),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(72.0))
                    .px_4()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_2()
                    .bg(rgba(0x0000_00aa))
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .text_color(rgb(0xffffff))
                            .text_sm()
                            .child(if st.paused { "Paused" } else { "Playing" })
                            .child(format!("{:.1} / {:.1} s", st.time_pos, st.duration)),
                    )
                    .child(
                        div()
                            .relative()
                            .h(px(6.0))
                            .w_full()
                            .rounded_sm()
                            .bg(rgba(0xffff_ff40))
                            .child(
                                div()
                                    .absolute()
                                    .h_full()
                                    .w(gpui::relative(progress))
                                    .rounded_sm()
                                    .bg(rgb(0x4d_a3ff)),
                            )
                            // A marker that sweeps every 2 s: stutter in the
                            // overlay is easy to see on it.
                            .child(
                                div()
                                    .absolute()
                                    .top(px(-5.0))
                                    .left(gpui::relative((t / 2.0).fract()))
                                    .size(px(16.0))
                                    .rounded_full()
                                    .bg(rgb(0xff_c840)),
                            ),
                    ),
            );

        div()
            .id("root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .font_family("Sans")
            .child(
                div()
                    .h(px(44.0))
                    .px_4()
                    .flex()
                    .items_center()
                    .bg(panel)
                    .text_color(rgb(0xd0_d6de))
                    .child("Example Bay, episode 1"),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .child(
                        div()
                            .w(px(240.0))
                            .h_full()
                            .p_4()
                            .bg(panel)
                            .text_color(rgb(0x9a_a4b1))
                            .text_sm()
                            .child("Episodes"),
                    )
                    .child(video_area),
            )
            .child(div().h(px(36.0)).bg(panel))
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,gpui_renderer_wgpu=info"),
    )
    .init();
    let args: Vec<String> = std::env::args().collect();
    let has = |n: &str| args.iter().any(|a| a == n);
    if has("--help") || has("-h") {
        println!("{}", USAGE);
        return;
    }
    let opts = Opts {
        bench: has("--bench"),
        media: arg(&args, "--media")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/media")),
        file: arg(&args, "--file").map(PathBuf::from),
        sub: arg(&args, "--sub").map(PathBuf::from),
        above: has("--above"),
        hwdec: arg(&args, "--hwdec").unwrap_or_else(|| "auto".into()),
        no_cap: has("--no-cap"),
        volume: arg(&args, "--volume").unwrap_or_else(|| "0".into()),
        quick: has("--scale-check"),
        timing_offset: arg(&args, "--timing-offset").unwrap_or_else(|| "0".into()),
        shot_dir: arg(&args, "--shot-dir")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/shots")),
    };
    // Screenshots go under the build directory, never to a shared /tmp.
    let shot_dir = opts.shot_dir.clone();
    std::fs::create_dir_all(&shot_dir).expect("create the screenshot directory");
    let mpv = Mpv::new(&[
        ("vo", "libmpv"),
        ("hwdec", &opts.hwdec),
        ("volume", &opts.volume),
        ("keep-open", "yes"),
        ("loop-file", if opts.bench { "no" } else { "inf" }),
        ("terminal", "no"),
        ("screenshot-directory", &shot_dir.to_string_lossy()),
        ("audio-pitch-correction", "yes"),
        // With the default offset (50 ms) mpv_render_context_render blocks
        // until the frame's display time, which would also block a resize
        // that waits for the render thread. 0 makes mpv signal frames when
        // they are due instead (documented alternative in render.h).
        ("video-timing-offset", &opts.timing_offset),
    ])
    .unwrap_or_else(|e| panic!("mpv: {e}"));
    let player = Arc::new(Player {
        mpv: Arc::new(mpv),
        status: Mutex::new(Status::default()),
        cv: Condvar::new(),
        logs: Mutex::new(Vec::new()),
        quit: AtomicBool::new(false),
        gpui_frames: Mutex::new(Vec::new()),
        video: Mutex::new(None),
    });
    spawn_event_thread(player.clone());

    let focused_before = bench::niri_focused_window();
    let opts2 = opts.clone();
    let player_main = player.clone();
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(760.0)), cx);
        let player2 = player.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some("teno-s2".into()),
                inactive_frame_interval: if opts2.no_cap {
                    None
                } else {
                    Some(Duration::from_micros(33_333))
                },
                ..Default::default()
            },
            move |window, cx| {
                let video = Arc::new(
                    VideoSurface::new(window, player2.mpv.clone(), opts2.above, true)
                        .unwrap_or_else(|e| panic!("video surface: {e}")),
                );
                *player2.video.lock().unwrap() = Some(video.clone());
                // Closing the window from the compositor (close-window, a
                // key binding) skips the view: GPUI drops the window and,
                // with it the last one, quits and disconnects the display.
                // Both hooks run before that, so EGL and our event thread
                // stop while the wl_display is still connected.
                let v = video.clone();
                window.on_window_should_close(cx, move |_, _| {
                    v.shutdown();
                    true
                });
                let v = video.clone();
                cx.on_window_closed(move |_, _| v.shutdown()).detach();
                if opts2.bench {
                    bench::start(player2.clone(), opts2.clone(), focused_before);
                } else {
                    let file = opts2
                        .file
                        .clone()
                        .unwrap_or_else(|| opts2.media.join("h264-1080p60.mkv"));
                    let sub = opts2
                        .sub
                        .clone()
                        .unwrap_or_else(|| opts2.media.join("dialogue.ass"));
                    let mpv = player2.mpv.clone();
                    let player3 = player2.clone();
                    std::thread::spawn(move || {
                        if !player3.video().wait_ready(Duration::from_secs(5)) {
                            eprintln!("video surface not ready after 5 s");
                        }
                        let loaded = player3.status.lock().unwrap().loaded;
                        if let Err(e) = mpv.command(&["loadfile", &file.to_string_lossy()]) {
                            eprintln!("{e}");
                        }
                        if player3.wait_for(loaded, |s| s.loaded, Duration::from_secs(5))
                            && sub.exists()
                        {
                            let _ = mpv.command(&["sub-add", &sub.to_string_lossy(), "select"]);
                        }
                    });
                }
                let focus = cx.focus_handle();
                cx.new(|_| PlayerView {
                    player: player2,
                    video,
                    focus,
                    started: Instant::now(),
                    first_frame: false,
                })
            },
        )
        .detach_and_log_err(cx);
    });
    if let Some(v) = player_main.video.lock().unwrap().take() {
        v.shutdown();
    }
}
