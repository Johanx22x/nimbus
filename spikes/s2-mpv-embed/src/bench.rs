// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `--bench` run: plays each test file focused and unfocused, then
//! resizes, fullscreens and moves the window between outputs while a 4K file
//! plays, then checks part of the player contract. Prints one report.
//!
//! Window actions go through `niri msg` and only ever target this process's
//! own window (looked up by PID). Focus is handed back at the end.

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{Opts, Player};

const SETTLE: Duration = Duration::from_millis(1500);
const PHASE: Duration = Duration::from_secs(8);

pub fn niri_focused_window() -> Option<u64> {
    let out = Command::new("niri")
        .args(["msg", "--json", "focused-window"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("id")?.as_u64()
}

fn niri_window_workspace(id: u64) -> Option<u64> {
    let out = Command::new("niri")
        .args(["msg", "--json", "windows"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.as_array()?
        .iter()
        .find_map(|w| (w.get("id")?.as_u64()? == id).then(|| w.get("workspace_id")?.as_u64())?)
}

/// Whether our window is the active column of the active workspace on its
/// output. niri's IPC has no on-screen flag; with one window per screen
/// width this is the nearest proxy: a non-active column may be scrolled out
/// of view, and a hidden window's buffers are discarded.
fn niri_own_in_view() -> bool {
    let Some((id, ws)) = niri_own_window() else {
        return false;
    };
    let Ok(out) = Command::new("niri")
        .args(["msg", "--json", "workspaces"])
        .output()
    else {
        return false;
    };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    v.as_array().into_iter().flatten().any(|w| {
        w.get("id").and_then(|x| x.as_u64()) == Some(ws)
            && w.get("is_active").and_then(|x| x.as_bool()) == Some(true)
            && w.get("active_window_id").and_then(|x| x.as_u64()) == Some(id)
    })
}

fn niri_own_window() -> Option<(u64, u64)> {
    let out = Command::new("niri")
        .args(["msg", "--json", "windows"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let me = std::process::id() as u64;
    v.as_array()?.iter().find_map(|w| {
        (w.get("pid")?.as_u64()? == me)
            .then(|| Some((w.get("id")?.as_u64()?, w.get("workspace_id")?.as_u64()?)))?
    })
}

fn niri_output_of_workspace(ws: u64) -> Option<String> {
    let out = Command::new("niri")
        .args(["msg", "--json", "workspaces"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.as_array()?.iter().find_map(|w| {
        (w.get("id")?.as_u64()? == ws).then(|| w.get("output")?.as_str().map(String::from))?
    })
}

fn niri_outputs() -> Vec<String> {
    let Ok(out) = Command::new("niri")
        .args(["msg", "--json", "outputs"])
        .output()
    else {
        return Vec::new();
    };
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v.as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default()
}

fn niri(args: &[&str]) {
    let mut full = vec!["msg", "action"];
    full.extend_from_slice(args);
    match Command::new("niri").args(&full).output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => eprintln!(
            "niri {args:?}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("niri {args:?}: {e}"),
    }
}

/// GPU utilisation samples from nvidia-smi: (time, gpu %, decoder %).
type GpuSamples = Arc<Mutex<Vec<(Instant, f64, f64)>>>;

fn start_gpu_sampler() -> (Option<std::process::Child>, GpuSamples) {
    let samples: GpuSamples = Arc::default();
    let child = Command::new("nvidia-smi")
        .args([
            "--query-gpu=utilization.gpu,utilization.decoder",
            "--format=csv,noheader,nounits",
            "-lms",
            "250",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok();
    let mut child = child;
    if let Some(stdout) = child.as_mut().and_then(|c| c.stdout.take()) {
        let s = samples.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let mut it = line.split(',').map(|x| x.trim().parse::<f64>());
                if let (Some(Ok(g)), Some(Ok(d))) = (it.next(), it.next()) {
                    s.lock().unwrap().push((Instant::now(), g, d));
                }
            }
        });
    }
    (child, samples)
}

fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // Fields after the parenthesised name; utime and stime are 14 and 15.
    let rest = stat.rsplit_once(')').map_or("", |(_, r)| r);
    let f: Vec<&str> = rest.split_whitespace().collect();
    let p = |i: usize| f.get(i).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
    p(11) + p(12)
}

#[derive(Clone)]
struct Snap {
    t: Instant,
    drops: i64,
    delayed: i64,
    dec_drops: i64,
    vid_n: usize,
    vid_disc: u64,
    par_n: usize,
    rendered: u64,
    render_n: usize,
    cpu: u64,
    gpui_n: usize,
    geom: u64,
    waits_n: usize,
    timeouts: u64,
    holds_n: usize,
    hold_timeouts: u64,
    visible: Duration,
    focused: bool,
    in_view: bool,
}

fn snap(p: &Player) -> Snap {
    // Ask niri first: never hold the stats lock across a subprocess.
    let focused =
        niri_focused_window().is_some_and(|f| niri_own_window().is_some_and(|(o, _)| o == f));
    let in_view = niri_own_in_view();
    let mpv = &p.mpv;
    let int = |n: &str| mpv.get(n).and_then(|s| s.parse().ok()).unwrap_or(-1);
    let v = p.video();
    let s = v.stats.lock().unwrap();
    Snap {
        t: Instant::now(),
        drops: int("frame-drop-count"),
        delayed: int("vo-delayed-frame-count"),
        dec_drops: int("decoder-frame-drop-count"),
        vid_n: s.video.times.len(),
        vid_disc: s.video.discarded,
        par_n: s.parent.times.len(),
        rendered: s.rendered,
        render_n: s.render_ms.len(),
        cpu: cpu_ticks(),
        gpui_n: p.gpui_frames.lock().unwrap().len(),
        geom: s.geometry_changes,
        waits_n: s.sync_wait_ms.len(),
        timeouts: s.sync_timeouts,
        holds_n: s.hold_ms.len(),
        hold_timeouts: s.hold_timeouts,
        visible: s.visible_total(),
        focused,
        in_view,
    }
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn intervals_ms(times: &[u64]) -> Vec<f64> {
    times
        .windows(2)
        .map(|w| (w[1].saturating_sub(w[0])) as f64 / 1e6)
        .collect()
}

struct Ctx {
    p: Arc<Player>,
    gpu: GpuSamples,
    rows: Vec<String>,
}

impl Ctx {
    fn measure(&mut self, label: &str, fps: f64, dur: Duration, during: impl FnOnce()) {
        let speed = self.p.mpv.get_f64("speed").unwrap_or(1.0);
        let a = snap(&self.p);
        crate::trace::event(|| {
            format!(
                "phase {label}: time-pos {:?} pause {:?} eof {:?}",
                self.p.mpv.get("time-pos"),
                self.p.mpv.get("pause"),
                self.p.mpv.get("eof-reached")
            )
        });
        during();
        let elapsed = a.t.elapsed();
        if elapsed < dur {
            std::thread::sleep(dur - elapsed);
        }
        let b = snap(&self.p);
        self.row(label, fps * speed, &a, &b);
    }

    fn row(&mut self, label: &str, fps: f64, a: &Snap, b: &Snap) {
        let dt = (b.t - a.t).as_secs_f64();
        let v = self.p.video();
        let s = v.stats.lock().unwrap();
        let presented = b.vid_n - a.vid_n;
        let expected = fps * dt;
        let mut iv = intervals_ms(&s.video.times[a.vid_n..b.vid_n]);
        let period = 1000.0 / fps;
        let hitches = iv.iter().filter(|&&m| m > period * 1.5).count();
        let p50 = pct(&mut iv, 0.5);
        let p99 = pct(&mut iv, 0.99);
        let max = iv.last().copied().unwrap_or(f64::NAN);
        let gpui_presented = b.par_n - a.par_n;
        let gpui_rendered = b.gpui_n - a.gpui_n;
        let mut rms = s.render_ms[a.render_n..b.render_n].to_vec();
        let r50 = pct(&mut rms, 0.5);
        let r99 = pct(&mut rms, 0.99);
        let mut waits = s.sync_wait_ms[a.waits_n..b.waits_n].to_vec();
        let w50 = pct(&mut waits, 0.5);
        let wmax = pct(&mut waits, 1.0);
        let mut holds = s.hold_ms[a.holds_n..b.holds_n].to_vec();
        let h50 = pct(&mut holds, 0.5);
        let hmax = pct(&mut holds, 1.0);
        drop(s);
        let cpu = (b.cpu - a.cpu) as f64 / 100.0 / dt * 100.0;
        let g = self.gpu.lock().unwrap();
        let in_win: Vec<_> = g
            .iter()
            .filter(|(t, _, _)| *t >= a.t && *t <= b.t)
            .collect();
        let n = in_win.len().max(1) as f64;
        let gpu = in_win.iter().map(|x| x.1).sum::<f64>() / n;
        let dec = in_win.iter().map(|x| x.2).sum::<f64>() / n;
        let on_output = (b.visible - a.visible).as_secs_f64() * 100.0 / dt;
        let both = |x: bool, y: bool| match (x, y) {
            (true, true) => "yes",
            (false, false) => "no",
            _ => "changed",
        };
        let focus = both(a.focused, b.focused);
        let view = both(a.in_view, b.in_view);
        let line = format!(
            "{label:<34} focused {focus:<7} in view {view:<7} on output {on_output:>3.0}%  presented {presented:>5}/{expected:>5.0} ({:>5.1}%)  hitches {hitches:>3}  \
             iv p50/p99/max {p50:>5.1}/{p99:>5.1}/{max:>5.1} ms  drops vo {} delayed {} dec {}  \
             discarded {}  renders {} ({r50:.2}/{r99:.2} ms)  gpui {:.0}/{:.0} fps (rendered/presented)  \
             geom {} wait p50/max {w50:.2}/{wmax:.2} ms timeouts {}  hold p50/max {h50:.1}/{hmax:.1} ms timeouts {}  cpu {cpu:.0}%  gpu {gpu:.0}% dec {dec:.0}%",
            presented as f64 * 100.0 / expected,
            b.drops - a.drops,
            b.delayed - a.delayed,
            b.dec_drops - a.dec_drops,
            b.vid_disc - a.vid_disc,
            b.rendered - a.rendered,
            gpui_rendered as f64 / dt,
            gpui_presented as f64 / dt,
            b.geom - a.geom,
            b.timeouts - a.timeouts,
            b.hold_timeouts - a.hold_timeouts,
        );
        println!("{line}");
        self.rows.push(line);
    }

    fn load(&self, file: &str, sub: Option<&str>) -> bool {
        let st = self.p.status.lock().unwrap().clone();
        if let Err(e) = self.p.mpv.command(&["loadfile", file]) {
            eprintln!("{e}");
            return false;
        }
        if !self
            .p
            .wait_for(st.loaded, |s| s.loaded, Duration::from_secs(10))
        {
            eprintln!("timeout loading {file}");
            return false;
        }
        if let Some(sub) = sub {
            let _ = self.p.mpv.command(&["sub-add", sub, "select"]);
        }
        self.p
            .wait_for(st.restarts, |s| s.restarts, Duration::from_secs(10))
    }
}

pub fn start(p: Arc<Player>, opts: Opts, focused_before: Option<u64>) {
    std::thread::Builder::new()
        .name("bench".into())
        .spawn(move || {
            run(&p, &opts, focused_before);
            p.quit.store(true, std::sync::atomic::Ordering::Relaxed);
        })
        .expect("spawn bench thread");
}

fn run(p: &Arc<Player>, opts: &Opts, focused_before: Option<u64>) {
    let (mut child, gpu) = start_gpu_sampler();
    let mut c = Ctx {
        p: p.clone(),
        gpu,
        rows: Vec::new(),
    };
    // Wait for the window to map and get its niri id.
    let mut own = None;
    for _ in 0..50 {
        own = niri_own_window();
        if own.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !p.video().wait_ready(Duration::from_secs(5)) {
        eprintln!("video surface not ready after 5 s");
    }
    println!("niri window: {own:?}, focused before: {focused_before:?}");
    // Unfocusing by focusing the previous window can scroll ours out of
    // view on the same output, and a hidden surface gets no presentations.
    // So the player moves to another output first: there it stays visible
    // while the previous window takes focus back.
    let prev_output = focused_before
        .and_then(niri_window_workspace)
        .and_then(niri_output_of_workspace);
    if let (Some((id, _)), Some(prev_output)) = (own, prev_output.as_ref())
        && let Some(other) = niri_outputs().into_iter().find(|o| o != prev_output)
    {
        niri(&["move-window-to-monitor", "--id", &id.to_string(), &other]);
        std::thread::sleep(Duration::from_millis(500));
        niri(&["focus-window", "--id", &id.to_string()]);
        // A moved window keeps a narrow column; give the video room.
        niri(&["set-window-width", "--id", &id.to_string(), "90%"]);
        own = niri_own_window();
        println!("moved the player to {other}; previous window is on {prev_output}");
    }
    std::thread::sleep(SETTLE);
    let v = p.video();
    println!(
        "scale factor {}; video geometry {:?}",
        v.geometry().map_or(f32::NAN, |g| g.scale),
        v.geometry()
    );
    c.measure(
        "idle player (no file), focused",
        60.0,
        Duration::from_secs(3),
        || {},
    );

    let media = opts.media.clone();
    let sub = media.join("dialogue.ass");
    let sub = sub.to_string_lossy().into_owned();
    let all = [
        ("h264-1080p60", 60.0),
        ("hevc-1080p60", 60.0),
        ("hevc10-1080p24", 24000.0 / 1001.0),
        ("h264-2160p60", 60.0),
        ("hevc-2160p60", 60.0),
    ];
    let files: &[(&str, f64)] = if opts.quick { &all[..1] } else { &all };
    let id = own.map(|(i, _)| i.to_string());
    for &(name, fps) in files {
        let path = media.join(format!("{name}.mkv"));
        if !c.load(&path.to_string_lossy(), Some(&sub)) {
            continue;
        }
        std::thread::sleep(SETTLE);
        let mpv = &p.mpv;
        println!(
            "{name}: geometry {:?} hwdec-current={} codec={} pixfmt={} hw-pixfmt={} container-fps={} vo={}",
            p.video().geometry(),
            mpv.get("hwdec-current").unwrap_or_default(),
            mpv.get("video-codec").unwrap_or_default(),
            mpv.get("video-params/pixelformat").unwrap_or_default(),
            mpv.get("video-params/hw-pixelformat").unwrap_or_default(),
            mpv.get("container-fps").unwrap_or_default(),
            mpv.get("current-vo").unwrap_or_default(),
        );
        c.measure(&format!("{name} focused"), fps, PHASE, || {});
        if let (Some(prev), Some(id)) = (focused_before, &id) {
            niri(&["focus-window", "--id", &prev.to_string()]);
            std::thread::sleep(Duration::from_millis(300));
            c.measure(&format!("{name} unfocused"), fps, PHASE, || {});
            niri(&["focus-window", "--id", id]);
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    // Geometry changes while the heaviest file plays.
    let heavy = if opts.quick {
        "h264-1080p60"
    } else {
        "hevc-2160p60"
    };
    if let Some(id) = id.as_deref()
        && c.load(
            &media.join(format!("{heavy}.mkv")).to_string_lossy(),
            Some(&sub),
        )
    {
        // The geometry phases take longer than the 30 s file.
        let _ = p.mpv.set("loop-file", "inf");
        std::thread::sleep(SETTLE);
        let here = own.and_then(|(_, ws)| niri_output_of_workspace(ws));
        let other = niri_outputs()
            .into_iter()
            .find(|o| Some(o) != here.as_ref());
        // Each action twice: focused (GPUI at the refresh rate) and
        // unfocused (GPUI capped at 30 fps), since the sync handover depends
        // on GPUI's commits.
        for focused in [true, false] {
            let tag = if focused { "focused" } else { "unfocused" };
            if !focused {
                let Some(prev) = focused_before else { break };
                niri(&["focus-window", "--id", &prev.to_string()]);
                std::thread::sleep(Duration::from_millis(300));
            }
            c.measure(
                &format!("{heavy} resize x10, {tag}"),
                60.0,
                Duration::from_secs(7),
                || {
                    for i in 0..10 {
                        let w = if i % 2 == 0 { "90%" } else { "60%" };
                        niri(&["set-window-width", "--id", id, w]);
                        std::thread::sleep(Duration::from_millis(600));
                    }
                },
            );
            c.measure(
                &format!("{heavy} fullscreen on+off, {tag}"),
                60.0,
                Duration::from_secs(7),
                || {
                    niri(&["fullscreen-window", "--id", id]);
                    std::thread::sleep(Duration::from_secs(3));
                    niri(&["fullscreen-window", "--id", id]);
                },
            );
            if let (Some(here), Some(other)) = (&here, &other) {
                c.measure(
                    &format!("{heavy} move {here}->{other}->{here}, {tag}"),
                    60.0,
                    Duration::from_secs(7),
                    || {
                        niri(&["move-window-to-monitor", "--id", id, other]);
                        std::thread::sleep(Duration::from_secs(3));
                        niri(&["move-window-to-monitor", "--id", id, here]);
                        std::thread::sleep(Duration::from_millis(300));
                        // Moved unfocused, the window lands next to the
                        // output's active column, out of view. Focusing it
                        // makes it the active column there; handing focus
                        // back then leaves it in view but unfocused.
                        niri(&["focus-window", "--id", id]);
                        if !focused && let Some(prev) = focused_before {
                            std::thread::sleep(Duration::from_millis(200));
                            niri(&["focus-window", "--id", &prev.to_string()]);
                        }
                    },
                );
            }
        }
        niri(&["focus-window", "--id", id]);
        std::thread::sleep(Duration::from_millis(300));
        // Narrower than the side panel: the video area has no width, and
        // the subsurface must unmap instead of sending a zero-size viewport.
        c.measure(
            &format!("{heavy} narrower than the side panel"),
            60.0,
            Duration::from_secs(5),
            || {
                niri(&["set-window-width", "--id", id, "150"]);
                std::thread::sleep(Duration::from_secs(2));
                let g = p.video().geometry();
                println!("narrow window: video geometry {g:?}");
                niri(&["set-window-width", "--id", id, "90%"]);
            },
        );
    }

    contract(&c, &media, &sub, &opts.shot_dir);

    if let Some(prev) = focused_before {
        niri(&["focus-window", "--id", &prev.to_string()]);
    }
    println!("rss: {}", rss().unwrap_or_default());
    let v = p.video();
    let s = v.stats.lock().unwrap();
    println!(
        "presentation clock id {} refresh {} ns; video zero-copy {} of {}; errors {:?}",
        s.clock_id,
        s.video.refresh_ns,
        s.video.zero_copy,
        s.video.times.len(),
        s.errors
    );
    drop(s);
    crate::trace::dump();
    if let Some(ch) = child.as_mut() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
}

fn check(name: &str, ok: bool, detail: String) {
    println!(
        "contract {:<36} {}  {detail}",
        name,
        if ok { "PASS" } else { "FAIL" }
    );
}

fn contract(c: &Ctx, media: &std::path::Path, sub: &str, shot_dir: &std::path::Path) {
    let p = &c.p;
    let mpv = &p.mpv;
    let file = media.join("h264-1080p60.mkv");
    if !c.load(&file.to_string_lossy(), Some(sub)) {
        check("load", false, String::new());
        return;
    }
    std::thread::sleep(Duration::from_millis(800));
    let get = |n: &str| mpv.get(n).unwrap_or_default();
    let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));

    // Subtitle tracks: 1 is embedded, 2 is the external .ass. The embedded
    // track's only event starts at 0 s; after a mid-file switch mpv may
    // need a refresh seek to show it, which the check reports.
    let _ = mpv.set("sid", "1");
    let poll = || {
        for _ in 0..10 {
            sleep(200);
            let t = get("sub-text");
            if !t.is_empty() {
                return t;
            }
        }
        String::new()
    };
    let mut t1 = poll();
    let mut refreshed = false;
    if t1.is_empty() {
        let _ = mpv.command(&["seek", "0", "relative+exact"]);
        refreshed = true;
        t1 = poll();
    }
    println!("sid=1 text needed a refresh seek: {refreshed}");
    let _ = mpv.set("sid", "2");
    sleep(400);
    let t2 = get("sub-text");
    check(
        "sid switch (embedded -> external)",
        t1.contains("Embedded") && t2.contains("lighthouse"),
        format!("sid=1 {t1:?}; sid=2 {t2:?}"),
    );

    // Subtitles reach the render path: read back pixels with and without.
    let _ = mpv.set("pause", "yes");
    sleep(300);
    let v = p.video();
    let _ = mpv.set("sub-visibility", "no");
    sleep(300);
    let off = v.probe();
    let _ = mpv.set("sub-visibility", "yes");
    sleep(300);
    let on = v.probe();
    match (off, on) {
        (Some(a), Some(b)) if a.w == b.w && a.h == b.h => {
            let (mut n, mut x0, mut y0, mut x1, mut y1) = (0usize, a.w, a.h, 0, 0);
            for y in 0..a.h {
                for x in 0..a.w {
                    let i = ((y * a.w + x) * 4) as usize;
                    let d: i32 = (0..3)
                        .map(|k| (a.rgba[i + k] as i32 - b.rgba[i + k] as i32).abs())
                        .sum();
                    if d > 60 {
                        n += 1;
                        x0 = x0.min(x);
                        x1 = x1.max(x);
                        // glReadPixels rows start at the bottom.
                        let yy = a.h - 1 - y;
                        y0 = y0.min(yy);
                        y1 = y1.max(yy);
                    }
                }
            }
            check(
                "subtitles drawn in the render path",
                n > 1000,
                format!(
                    "{n} pixels change with sub-visibility, bbox x {x0}..{x1} y {y0}..{y1} of {}x{}",
                    a.w, a.h
                ),
            );
        }
        _ => check(
            "subtitles drawn in the render path",
            false,
            "probe failed".into(),
        ),
    }
    let _ = mpv.set("pause", "no");

    // Audio track switch.
    let _ = mpv.set("aid", "2");
    sleep(500);
    let lang = get("current-tracks/audio/lang");
    check(
        "aid switch",
        get("aid") == "2" && lang == "jpn",
        format!("aid={} lang={lang}", get("aid")),
    );

    // Speed with pitch correction: playback rate and the inserted filter.
    let logs_before = p.logs.lock().unwrap().len();
    let _ = mpv.set("speed", "1.5");
    sleep(700);
    let t0 = (Instant::now(), mpv.get_f64("time-pos").unwrap_or(0.0));
    sleep(2000);
    let rate = (mpv.get_f64("time-pos").unwrap_or(0.0) - t0.1) / t0.0.elapsed().as_secs_f64();
    let scaletempo = p.logs.lock().unwrap()[logs_before..]
        .iter()
        .find(|l| l.contains("scaletempo"))
        .cloned();
    check(
        "speed 1.5 + audio-pitch-correction",
        (rate - 1.5).abs() < 0.08 && scaletempo.is_some(),
        format!(
            "measured rate {rate:.3}; filter log: {}",
            scaletempo.unwrap_or_else(|| "none".into())
        ),
    );
    let _ = mpv.set("speed", "1");

    // Seek: time to playback restart, and where it landed.
    let restarts = p.status.lock().unwrap().restarts;
    let t = Instant::now();
    let _ = mpv.command(&["seek", "20", "absolute"]);
    let ok = p.wait_for(restarts, |s| s.restarts, Duration::from_secs(5));
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let pos = mpv.get_f64("time-pos").unwrap_or(-1.0);
    check(
        "seek 20 s absolute",
        ok && (pos - 20.0).abs() < 0.5,
        format!("restart after {ms:.0} ms, time-pos {pos:.2}"),
    );

    // Screenshots in each mode.
    for mode in ["video", "subtitles", "window"] {
        let path = shot_dir.join(format!("s2-shot-{mode}-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let r = mpv.command(&["screenshot-to-file", &path.to_string_lossy(), mode]);
        let dims = std::fs::read(&path).ok().and_then(|b| {
            (b.len() > 24).then(|| {
                let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
                let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
                (w, h, b.len())
            })
        });
        check(
            &format!("screenshot {mode}"),
            r.is_ok() && dims.is_some(),
            format!("{r:?} {dims:?} {}", path.display()),
        );
        let _ = std::fs::remove_file(&path);
    }
}

fn rss() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .map(|l| l.trim_start_matches("VmRSS:").trim().to_string())
}
