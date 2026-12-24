// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5b: S2's GPUI window and video subsurface, with the frames
//! rendered by the S5a helper in another process and passed over a
//! socket (`video.rs`). Runs a scripted bench and prints a JSON report.
//!
//! Run it only inside spikes/headless-compositor/run.sh unless the owner
//! said otherwise.

const USAGE: &str = "\
Usage: s5b --file F --size WxH --fps F [options]

Options:
  --pool N            helper pool size, 3 or 4 (default 4)
  --hwdec MODE        helper's mpv hwdec (default auto-safe)
  --ignore-release    helper reuses slots without waiting for release
  --no-fence-wait     commit without waiting on the frame's fence
  --phases LIST       steady,resize,hostile-desync,hostile-resize,
                      hostile-late-resize,hostile-race,kill
  --race-iters N      tries in the hostile-race phase (16)
  --race-fence-ms MS  how long a race fence stays pending (800; 0 is the
                      control: same steps, the fence signals at once)
  --race-steps N, --race-step-us US
                      race delays: 0, US, .. (N-1)*US, cycled (8, 200)
  --hostile-repeat N  run the three hostile phases N times (1)
                      (default steady,resize,kill)
  --no-readiness-check  turn off the mitigation that never commits a buffer
                      that is not ready and skips sync mode while the one
                      on screen is not (on by default)
  --hostile-ms MS     how long the hostile phases' fence stays pending (3000)
  --steady S          seconds of steady playback (default 8)
  --no-capture        no screencopy captures (on the real desktop)
  --helper PATH       the helper binary (default: next to this one)
  --out DIR           where the helper writes its report (default $HC_OUT or .)
  --helper-arg A      pass A to the helper (repeatable; S5e: --swap present,
                      --mpv K=V, --block 0|1, --readback, --repeat-skip)
  --idle-parent       GPUI redraws twice a second instead of every frame
                      (S5e: the compositor's load sets the harness's
                      presentation times, see s5e.md)";

mod video;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, FocusHandle, Window, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, canvas, div, prelude::*, px, rgb, rgba, size,
};
use gpui_platform::application;
use s5b_cross_process::{
    pattern::{self, Decoded},
    proto::{HostileMode, monotonic_ns},
};
use serde_json::{Value, json};

use crate::video::{Geometry, HelperSpec, Rec, VideoSurface};

#[derive(Clone)]
struct Opts {
    spec: HelperSpec,
    fps: f64,
    fence_wait: bool,
    phases: Vec<String>,
    steady: f64,
    capture: bool,
    readiness_check: bool,
    hostile_ms: u32,
    race_iters: u32,
    hostile_repeat: u32,
    race_steps: u32,
    race_fence_ms: u32,
    race_step_us: u32,
}

struct Ui {
    /// GPUI draws only on a slow timer, not on every animation frame.
    idle_parent: bool,
    panel_w: AtomicU32,
    quit: AtomicBool,
    video: Mutex<Option<Arc<VideoSurface>>>,
}

struct View {
    ui: Arc<Ui>,
    video: Arc<VideoSurface>,
    focus: FocusHandle,
    first: bool,
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.ui.quit.load(Ordering::Relaxed) {
            self.video.shutdown();
            cx.quit();
        }
        if !self.first {
            self.first = true;
            window.focus(&self.focus, cx);
        }
        self.video.parent_feedback();
        if !self.ui.idle_parent {
            window.request_animation_frame();
        }
        let video = self.video.clone();
        let panel = rgb(0x1b_2029);
        let panel_w = self.ui.panel_w.load(Ordering::Relaxed) as f32;
        let video_area = div()
            .flex_1()
            .h_full()
            .relative()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), _, _| {
                        let x0 = bounds.origin.x.as_f32().floor();
                        let y0 = bounds.origin.y.as_f32().floor();
                        let x1 = (bounds.origin.x + bounds.size.width).as_f32().ceil();
                        let y1 = (bounds.origin.y + bounds.size.height).as_f32().ceil();
                        video.place(Geometry {
                            x: x0 as i32,
                            y: y0 as i32,
                            w: (x1 - x0) as i32,
                            h: (y1 - y0) as i32,
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            // GPUI overlay in the middle band only, so it never covers
            // the pattern's number bands.
            .child(
                div()
                    .absolute()
                    .top(gpui::relative(0.45))
                    .left_3()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgba(0x0000_0099))
                    .text_color(rgb(0xffffff))
                    .text_sm()
                    .child("GPUI overlay"),
            );
        div()
            .size_full()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .font_family("Sans")
            .child(div().h(px(32.0)).bg(panel))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .child(div().w(px(panel_w)).h_full().bg(panel))
                    .child(video_area),
            )
            .child(div().h(px(24.0)).bg(panel))
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let args: Vec<String> = std::env::args().collect();
    let has = |n: &str| args.iter().any(|a| a == n);
    if has("--help") || arg(&args, "--file").is_none() {
        println!("{USAGE}");
        return;
    }
    let video_size = arg(&args, "--size")
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .expect("--size WxH");
    let exe = std::env::current_exe().unwrap();
    let out_dir = arg(&args, "--out")
        .or_else(|| std::env::var("HC_OUT").ok())
        .unwrap_or_else(|| ".".into());
    let opts = Opts {
        spec: HelperSpec {
            exe: arg(&args, "--helper")
                .map(PathBuf::from)
                .unwrap_or_else(|| exe.with_file_name("s5b-helper")),
            file: arg(&args, "--file").unwrap(),
            size: video_size,
            pool: arg(&args, "--pool").map_or(4, |s| s.parse().expect("--pool")),
            hwdec: arg(&args, "--hwdec").unwrap_or_else(|| "auto-safe".into()),
            ignore_release: has("--ignore-release"),
            report: Some(format!("{out_dir}/helper-report.json")),
            extra: args
                .windows(2)
                .filter(|w| w[0] == "--helper-arg")
                .map(|w| w[1].clone())
                .collect(),
        },
        fps: arg(&args, "--fps").map_or(60.0, |s| s.parse().expect("--fps")),
        fence_wait: !has("--no-fence-wait"),
        phases: arg(&args, "--phases")
            .unwrap_or_else(|| "steady,resize,kill".into())
            .split(',')
            .map(str::to_string)
            .collect(),
        steady: arg(&args, "--steady").map_or(8.0, |s| s.parse().expect("--steady")),
        capture: !has("--no-capture"),
        readiness_check: {
            if has("--trace-place") {
                video::TRACE_PLACE.store(true, Ordering::Relaxed);
            }
            !has("--no-readiness-check")
        },
        hostile_repeat: arg(&args, "--hostile-repeat")
            .map_or(1, |s| s.parse().expect("--hostile-repeat")),
        race_fence_ms: arg(&args, "--race-fence-ms")
            .map_or(800, |s| s.parse().expect("--race-fence-ms")),
        race_steps: arg(&args, "--race-steps").map_or(8, |s| s.parse().expect("--race-steps")),
        race_step_us: arg(&args, "--race-step-us")
            .map_or(200, |s| s.parse().expect("--race-step-us")),
        race_iters: arg(&args, "--race-iters").map_or(16, |s| s.parse().expect("--race-iters")),
        hostile_ms: arg(&args, "--hostile-ms").map_or(3000, |s| s.parse().expect("--hostile-ms")),
    };
    let ui = Arc::new(Ui {
        idle_parent: has("--idle-parent"),
        panel_w: AtomicU32::new(200),
        quit: AtomicBool::new(false),
        video: Mutex::new(None),
    });
    let ui_main = ui.clone();
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(720.0)), cx);
        let ui2 = ui.clone();
        let opts2 = opts.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some("teno-s5b".into()),
                ..Default::default()
            },
            move |window, cx| {
                let video = Arc::new(
                    VideoSurface::new(
                        window,
                        opts2.spec.clone(),
                        opts2.fence_wait,
                        opts2.readiness_check,
                    )
                    .unwrap_or_else(|e| panic!("video surface: {e}")),
                );
                *ui2.video.lock().unwrap() = Some(video.clone());
                let v = video.clone();
                window.on_window_should_close(cx, move |_, _| {
                    v.shutdown();
                    true
                });
                let v = video.clone();
                cx.on_window_closed(move |_, _| v.shutdown()).detach();
                let (ui3, v3, o3) = (ui2.clone(), video.clone(), opts2.clone());
                std::thread::spawn(move || {
                    let report = bench(&ui3, &v3, &o3);
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                    ui3.quit.store(true, Ordering::SeqCst);
                });
                let focus = cx.focus_handle();
                cx.new(|cx| {
                    if ui2.idle_parent {
                        // Still draw now and then: the quit flag and the
                        // resize phases are read in render.
                        cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor()
                                    .timer(Duration::from_millis(500))
                                    .await;
                                if this.update(cx, |_, cx| cx.notify()).is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    View {
                        ui: ui2,
                        video,
                        focus,
                        first: false,
                    }
                })
            },
        )
        .detach_and_log_err(cx);
    });
    if let Some(v) = ui_main.video.lock().unwrap().take() {
        v.shutdown();
    }
}

// ---------------------------------------------------------------- bench

fn summary(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return json!(null);
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let q = |p: f64| (v[((v.len() - 1) as f64 * p).round() as usize] * 100.0).round() / 100.0;
    json!({"n": v.len(), "p50": q(0.5), "p95": q(0.95), "p99": q(0.99), "max": q(1.0)})
}

fn ms(a: u64, b: u64) -> f64 {
    (b as f64 - a as f64) / 1e6
}

/// Video frames presented in [t0, t1), against the content's rate.
fn phase_video(recs: &[Rec], t0: u64, t1: u64, fps: f64) -> Value {
    let r: Vec<&Rec> = recs
        .iter()
        .filter(|r| r.presented >= t0 && r.presented < t1)
        .collect();
    let expected = fps * (t1 - t0) as f64 / 1e9;
    let period = 1e3 / fps;
    let mut times: Vec<u64> = r.iter().map(|r| r.presented).collect();
    times.sort();
    let hitches = times
        .windows(2)
        .filter(|w| ms(w[0], w[1]) > 1.5 * period)
        .count();
    let worst = times
        .windows(2)
        .map(|w| ms(w[0], w[1]))
        .fold(0.0f64, f64::max);
    let mut seqs: Vec<u64> = r.iter().map(|r| r.seq).collect();
    seqs.sort();
    seqs.dedup();
    json!({
        "presented": r.len(),
        "distinct_frames": seqs.len(),
        "expected": expected.round(),
        "presented_pct": (r.len() as f64 / expected * 1000.0).round() / 10.0,
        "hitches_over_1_5_periods": hitches,
        "worst_gap_ms": (worst * 10.0).round() / 10.0,
        "latency_ms": {
            "render_to_receive": summary(r.iter().map(|x| ms(x.rendered, x.received)).collect()),
            "receive_to_fence": summary(r.iter().map(|x| ms(x.received, x.fenced)).collect()),
            "fence_to_commit": summary(r.iter().map(|x| ms(x.fenced, x.committed)).collect()),
            "render_to_commit": summary(r.iter().map(|x| ms(x.rendered, x.committed)).collect()),
            "commit_to_present": summary(r.iter().map(|x| ms(x.committed, x.presented)).collect()),
            "render_to_present": summary(r.iter().map(|x| ms(x.rendered, x.presented)).collect()),
        },
    })
}

/// GPUI's own frames in [t0, t1): how many, and the longest gap
/// (including from t0 to the first and from the last to t1): a frozen
/// window shows as a long gap.
fn parent_gaps(times: &[u64], t0: u64, t1: u64) -> Value {
    let mut t: Vec<u64> = times
        .iter()
        .copied()
        .filter(|&x| x >= t0 && x < t1)
        .collect();
    t.sort();
    let mut pts = vec![t0];
    pts.extend(&t);
    pts.push(t1);
    let worst = pts
        .windows(2)
        .map(|w| ms(w[0], w[1]))
        .fold(0.0f64, f64::max);
    json!({"gpui_frames": t.len(), "gpui_worst_gap_ms": (worst * 10.0).round() / 10.0})
}

fn capture_once() -> Option<pattern::Frame> {
    let out = std::process::Command::new("grim")
        .args(["-t", "ppm", "-"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| pattern::parse_ppm(&out.stdout))
        .flatten()
}

/// Captures and decodes until `stop`.
fn capture_loop(stop: Arc<AtomicBool>, out: Arc<Mutex<Vec<(u64, Decoded)>>>) {
    while !stop.load(Ordering::Relaxed) {
        let t = monotonic_ns();
        let d = capture_once().map_or(Decoded::Missing, |f| pattern::decode(&f));
        out.lock().unwrap().push((t, d));
    }
}

fn capture_report(caps: &[(u64, Decoded)], t0: u64, t1: u64) -> Value {
    let c: Vec<Decoded> = caps
        .iter()
        .filter(|(t, _)| *t >= t0 && *t < t1)
        .map(|(_, d)| *d)
        .collect();
    let (mut frames, mut torn, mut missing, mut unreadable) = (0, 0, 0, 0);
    let mut backwards = Vec::new();
    let mut torn_examples = Vec::new();
    let mut last: Option<u16> = None;
    for d in &c {
        match *d {
            Decoded::Frame(n) => {
                frames += 1;
                if let Some(l) = last
                    && n < l
                {
                    backwards.push((l, n));
                }
                last = Some(n);
            }
            Decoded::Torn { top, bottom } => {
                torn += 1;
                if torn_examples.len() < 5 {
                    torn_examples.push((top, bottom));
                }
            }
            Decoded::Missing => missing += 1,
            Decoded::Unreadable => unreadable += 1,
        }
    }
    json!({
        "captures": c.len(), "frames": frames, "torn": torn, "torn_examples": torn_examples,
        "backward_jumps": backwards.len(), "backward_examples": backwards.iter().take(5).collect::<Vec<_>>(),
        "missing": missing, "unreadable": unreadable,
    })
}

fn bench(ui: &Ui, v: &VideoSurface, o: &Opts) -> Value {
    let mut report = json!({
        "file": o.spec.file, "size": [o.spec.size.0, o.spec.size.1], "fps": o.fps,
        "pool": o.spec.pool, "fence_wait": o.fence_wait, "readiness_check": o.readiness_check, "ignore_release": o.spec.ignore_release,
        "node": v.node,
    });
    // First frame on screen, counted from the helper's spawn.
    let t_start = Instant::now();
    while v.stats().presented.is_empty() && t_start.elapsed() < Duration::from_secs(10) {
        if v.stats().helper_gone.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    {
        let s = v.stats();
        report["first_frame_ms_from_spawn"] = json!(
            s.presented
                .first()
                .map(|r| ms(s.spawned_ns, r.presented).round())
        );
        report["clock_id"] = json!(s.clock_id);
    }
    // Let start-up settle (S5a: mpv drops a burst at the start).
    std::thread::sleep(Duration::from_millis(1000));

    let caps = Arc::new(Mutex::new(Vec::new()));
    let stop_caps = Arc::new(AtomicBool::new(false));
    let cap_thread = o.capture.then(|| {
        let (s, c) = (stop_caps.clone(), caps.clone());
        std::thread::spawn(move || capture_loop(s, c))
    });

    let mut phases = serde_json::Map::new();
    if o.phases.iter().any(|p| p == "steady") {
        let t0 = monotonic_ns();
        std::thread::sleep(Duration::from_secs_f64(o.steady));
        let t1 = monotonic_ns();
        let mut p = phase_video(&v.stats().presented, t0, t1, o.fps);
        p["captures"] = capture_report(&caps.lock().unwrap(), t0, t1);
        phases.insert("steady".into(), p);
    }
    if o.phases.iter().any(|p| p == "resize") {
        let g0 = v.stats().geometry_changes;
        let (h0, d0) = {
            let s = v.stats();
            (s.held_drops, s.discarded)
        };
        let t0 = monotonic_ns();
        for i in 0..10 {
            ui.panel_w
                .store(if i % 2 == 0 { 420 } else { 200 }, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(600));
        }
        let t1 = monotonic_ns();
        let mut p = phase_video(&v.stats().presented, t0, t1, o.fps);
        let s = v.stats();
        p["geometry_changes"] = json!(s.geometry_changes - g0);
        p["held_drops"] = json!(s.held_drops - h0);
        p["discarded"] = json!(s.discarded - d0);
        p["hold_ms"] = summary(s.hold_ms.clone());
        p["hold_timeouts"] = json!(s.hold_timeouts);
        drop(s);
        p["captures"] = capture_report(&caps.lock().unwrap(), t0, t1);
        phases.insert("resize".into(), p);
    }
    let hostile = ["hostile-desync", "hostile-resize", "hostile-late-resize"];
    let rounds: Vec<(u32, &str)> = (0..o.hostile_repeat)
        .flat_map(|r| hostile.iter().map(move |p| (r, *p)))
        .collect();
    for (round, phase) in rounds {
        if !o.phases.iter().any(|p| p == phase) {
            continue;
        }
        let (n0, s0, d0) = {
            let s = v.stats();
            (s.not_ready_drops, s.sync_skipped, s.presented.len())
        };
        let t0 = monotonic_ns();
        v.send_hostile(
            o.hostile_ms,
            if phase == "hostile-late-resize" {
                HostileMode::Late
            } else {
                HostileMode::Next
            },
        );
        if phase != "hostile-desync" {
            // Let the hostile frame be committed, then resize while its
            // buffer is not ready: S2's sync/hold path.
            std::thread::sleep(Duration::from_millis(300));
            for i in 0..4 {
                ui.panel_w
                    .store(if i % 2 == 0 { 420 } else { 200 }, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let wait = Duration::from_millis(u64::from(o.hostile_ms) + 1500);
        let elapsed = Duration::from_nanos(monotonic_ns() - t0);
        std::thread::sleep(wait.saturating_sub(elapsed));
        let t1 = monotonic_ns();
        let s = v.stats();
        let mut p = parent_gaps(&s.parent_presented, t0, t1);
        let video: Vec<u64> = s.presented[d0..].iter().map(|r| r.presented).collect();
        let vg = parent_gaps(&video, t0, t1);
        p["video_frames"] = vg["gpui_frames"].clone();
        p["video_worst_gap_ms"] = vg["gpui_worst_gap_ms"].clone();
        p["not_ready_drops"] = json!(s.not_ready_drops - n0);
        p["slowest_commit_to_present_ms"] = json!(
            s.presented[d0..]
                .iter()
                .map(|r| ms(r.committed, r.presented))
                .fold(0.0f64, f64::max)
                .round()
        );
        p["sync_skipped"] = json!(s.sync_skipped - s0);
        p["hold_timeouts_total"] = json!(s.hold_timeouts);
        p["connection_error"] = json!(v.connection_error());
        drop(s);
        let key = if round == 0 {
            phase.to_string()
        } else {
            format!("{phase}#{round}")
        };
        phases.insert(key, p);
    }
    if o.phases.iter().any(|p| p == "hostile-race") {
        // The fence lands on a normal frame `race_step_us` steps after
        // the helper sent it: around Teno's fence wait, readiness check
        // and commit (0..1.4 ms by default).
        // Each try resizes while the fence is pending.
        let mut tries = Vec::new();
        let fence_ms = o.race_fence_ms;
        for i in 0..o.race_iters {
            let us = (i % o.race_steps) * o.race_step_us;
            let (n0, s0, d0) = {
                let s = v.stats();
                (s.not_ready_drops, s.sync_skipped, s.presented.len())
            };
            let t0 = monotonic_ns();
            v.send_hostile(fence_ms, HostileMode::Race(us));
            std::thread::sleep(Duration::from_millis(60));
            for k in 0..3 {
                ui.panel_w
                    .store(if k % 2 == 0 { 420 } else { 200 }, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(150));
            }
            std::thread::sleep(Duration::from_millis(800 + 300 - 510));
            let t1 = monotonic_ns();
            let s = v.stats();
            let mut p = parent_gaps(&s.parent_presented, t0, t1);
            p["delay_us"] = json!(us);
            p["not_ready_drops"] = json!(s.not_ready_drops - n0);
            p["sync_skipped"] = json!(s.sync_skipped - s0);
            p["slowest_commit_to_present_ms"] = json!(
                s.presented[d0..]
                    .iter()
                    .map(|r| ms(r.committed, r.presented))
                    .fold(0.0f64, f64::max)
                    .round()
            );
            drop(s);
            tries.push(p);
        }
        let worst = tries
            .iter()
            .map(|p| p["gpui_worst_gap_ms"].as_f64().unwrap_or(0.0))
            .fold(0.0f64, f64::max);
        let frozen = tries
            .iter()
            .filter(|p| p["gpui_worst_gap_ms"].as_f64().unwrap_or(0.0) > 150.0)
            .count();
        phases.insert(
            "hostile-race".into(),
            json!({"tries": tries, "gpui_worst_gap_ms": worst, "tries_with_gpui_gap_over_150ms": frozen}),
        );
    }
    stop_caps.store(true, Ordering::Relaxed);
    if let Some(t) = cap_thread {
        let _ = t.join();
    }
    if o.phases.iter().any(|p| p == "hostile-kill") {
        // A fence that would stay pending for 10 minutes, the resize that
        // freezes GPUI on it, then the helper killed by PID: does the
        // fence (and so the window) come back when its process dies?
        let t0 = monotonic_ns();
        v.send_hostile(600_000, HostileMode::Next);
        std::thread::sleep(Duration::from_millis(300));
        for i in 0..4 {
            ui.panel_w
                .store(if i % 2 == 0 { 420 } else { 200 }, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(250));
        }
        std::thread::sleep(Duration::from_millis(1000));
        let tk = monotonic_ns();
        let pid = v.kill_helper();
        std::thread::sleep(Duration::from_secs(4));
        let t1 = monotonic_ns();
        let s = v.stats();
        let before = parent_gaps(&s.parent_presented, t0, tk);
        let after = parent_gaps(&s.parent_presented, tk, t1);
        let first_after = s
            .parent_presented
            .iter()
            .filter(|&&t| t >= tk)
            .min()
            .map(|&t| ms(tk, t));
        drop(s);
        phases.insert(
            "hostile-kill".into(),
            json!({"killed_pid": pid, "before_kill": before, "after_kill": after,
                   "first_gpui_frame_after_kill_ms": first_after}),
        );
    }
    if o.phases.iter().any(|p| p == "kill") {
        let t0 = monotonic_ns();
        let pid = v.kill_helper();
        std::thread::sleep(Duration::from_secs(2));
        let s = v.stats();
        let after = s.parent_presented.iter().filter(|&&t| t > t0).count();
        phases.insert(
            "kill".into(),
            json!({
                "killed_pid": pid,
                "helper_gone": s.helper_gone.as_ref().map(|(_, w)| w.clone()),
                "gpui_frames_presented_in_2s_after": after,
                "connection_error": v.connection_error(),
                "window_survived": after > 0 && v.connection_error().is_none(),
            }),
        );
    }
    report["phases"] = Value::Object(phases);
    let s = v.stats();
    report["totals"] = json!({
        "received": s.received, "committed": s.committed, "presented": s.presented.len(),
        "discarded": s.discarded, "zero_copy": s.zero_copy,
        "held_drops": s.held_drops, "unmapped_drops": s.unmapped_drops,
        "early_reuse": s.early_reuse,
        "not_ready_drops": s.not_ready_drops, "sync_skipped": s.sync_skipped,
        "not_ready_at_receive": s.not_ready_at_receive,
        "releases_forwarded": s.releases_forwarded,
        "buffers_created": s.buffers_created, "buffers_failed": s.buffers_failed,
        "rejected": s.rejected, "errors": s.errors,
        "fence_signalled_at_receive": s.fence_signalled_at_receive,
        "fence_wait_ms": summary(s.fence_wait_ms.clone()), "fence_timeouts": s.fence_timeouts,
        "gpui_frames_presented": s.parent_presented.len(),
        "helper_pid": s.helper_pid,
        "repeats": s.repeats,
    });
    // S5e: every presented video frame, for s5e-analyze.py.
    report["s5e_presented"] = json!(
        s.presented
            .iter()
            .map(|r| (r.seq, r.committed, r.presented))
            .collect::<Vec<_>>()
    );
    report
}
