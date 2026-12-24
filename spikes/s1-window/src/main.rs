// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S1: a GPUI window with a virtualised grid of 500 generated covers.
//!
//! Usage:
//!   s1-window            interactive: scroll by hand and look
//!   s1-window --bench    scrolls by itself for 10 s, prints frame stats, quits
//!
//! Bench options, to isolate causes:
//!   --retain     keep every decoded cover (RetainAllImageCache)
//!   --no-text    no titles under the covers
//!   --font NAME  set the font family explicitly
//!   --covers N   number of covers (default 500)
//!   --no-images  same layout with plain colour blocks instead of images
//!
//! Interactive option:
//!   --smooth     animate wheel scrolling (each notch eases in over ~40 ms)
//!   --hz N       monitor refresh rate, for the missed-vsync count (default 165)
//!
//! Covers are generated here (gradients), so the spike uses no third-party
//! images. They are PNG-encoded and handed to GPUI as bytes, so GPUI's own
//! decode path is exercised as it will be with real cover files.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, Image, ImageFormat, UniformListScrollHandle, Window, WindowBounds,
    WindowOptions, div, img, point, prelude::*, px, rgb, size, uniform_list,
};
use gpui_platform::application;

const DEFAULT_COVERS: usize = 500;
const COLUMNS: usize = 6;
const COVER_W: u32 = 240;
const COVER_H: u32 = 360;
const ROW_H: f32 = 400.0;
const BENCH_SECS: u64 = 10;
/// Pixels per frame in bench mode: about 2.7 screens a second at 165 Hz.
const BENCH_SPEED: f32 = 18.0;

#[derive(Clone)]
struct Opts {
    bench: bool,
    retain: bool,
    text: bool,
    font: Option<String>,
    covers: usize,
    hz: f64,
    images: bool,
    smooth: bool,
}

struct Grid {
    opts: Opts,
    covers: Vec<Arc<Image>>,
    scroll: UniformListScrollHandle,
    started: Instant,
    first_frame: Option<Duration>,
    bench: Option<Bench>,
    smooth: Smooth,
}

/// Wheel smoothing without intercepting events: the list still applies each
/// notch at once; every frame we show a position that eases towards it.
#[derive(Default)]
struct Smooth {
    shown: f32,
    target: f32,
    last: Option<Instant>,
}

struct Bench {
    start: Option<Instant>,
    last: Option<Instant>,
    intervals: Vec<Duration>,
    offset: f32,
}

impl Render for Grid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        if self.first_frame.is_none() {
            self.first_frame = Some(now - self.started);
            println!("scale factor: {}", window.scale_factor());
        }

        if self.opts.smooth && self.bench.is_none() {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let current = handle.offset().y.as_f32();
            let sm = &mut self.smooth;
            // Anything other than the value we set last frame is a new scroll.
            if (current - sm.shown).abs() > 0.01 {
                sm.target += current - sm.shown;
            }
            let dt = sm.last.map_or(0.0, |l| (now - l).as_secs_f32());
            sm.last = Some(now);
            // Frame-rate independent exponential ease, time constant 40 ms.
            let k = 1.0 - (-dt / 0.040).exp();
            sm.shown += (sm.target - sm.shown) * k;
            if (sm.target - sm.shown).abs() < 0.5 {
                sm.shown = sm.target;
            } else {
                window.request_animation_frame();
            }
            handle.set_offset(point(px(0.0), px(sm.shown)));
        }

        if let Some(bench) = self.bench.as_mut() {
            let start = *bench.start.get_or_insert(now);
            if let Some(last) = bench.last {
                bench.intervals.push(now - last);
            }
            bench.last = Some(now);

            let rows = self.opts.covers.div_ceil(COLUMNS) as f32;
            // If everything fits on screen there is nothing to scroll, and the
            // numbers would describe a still image: refuse to report them.
            let max = rows * ROW_H - window.viewport_size().height.as_f32();
            if max <= 0.0 {
                eprintln!("bench: the content fits on screen; use more covers");
                cx.quit();
            }
            bench.offset += BENCH_SPEED;
            if bench.offset > max {
                bench.offset = 0.0;
            }
            self.scroll
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.0), px(-bench.offset)));

            if now - start >= Duration::from_secs(BENCH_SECS) {
                println!("scale factor at the end: {}", window.scale_factor());
                report(
                    self.first_frame.unwrap_or_default(),
                    &bench.intervals,
                    self.opts.hz,
                );
                cx.quit();
            }
            window.request_animation_frame();
        }

        let covers = self.covers.clone();
        let text = self.opts.text;
        let images = self.opts.images;
        let list = uniform_list(
            "covers",
            self.opts.covers.div_ceil(COLUMNS),
            cx.processor(move |_this, range: std::ops::Range<usize>, _window, _cx| {
                range
                    .map(|row| {
                        div()
                            .id(row)
                            .h(px(ROW_H))
                            .flex()
                            .gap_4()
                            .px_4()
                            .items_center()
                            .children((0..COLUMNS).filter_map(|col| {
                                let ix = row * COLUMNS + col;
                                covers.get(ix).map(|cover| {
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(if images {
                                            img(cover.clone())
                                                .w(px(COVER_W as f32))
                                                .h(px(COVER_H as f32))
                                                .rounded_md()
                                                .into_any_element()
                                        } else {
                                            div()
                                                .w(px(COVER_W as f32))
                                                .h(px(COVER_H as f32))
                                                .rounded_md()
                                                .bg(rgb(0x2a_3a4f + (ix as u32 * 0x0305) % 0x40))
                                                .into_any_element()
                                        })
                                        .when(text, |this| {
                                            this.child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xd0_d6de))
                                                    .child(format!("Example title {ix}")),
                                            )
                                        })
                                })
                            }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();

        let root = div().size_full().bg(rgb(0x14_1820));
        let root = match &self.opts.font {
            Some(font) => root.font_family(font.clone()),
            None => root,
        };
        if self.opts.retain {
            root.child(
                gpui::image_cache(gpui::retain_all("covers-cache"))
                    .size_full()
                    .child(list),
            )
        } else {
            root.child(list)
        }
    }
}

fn report(first_frame: Duration, intervals: &[Duration], hz: f64) {
    // Late frames per second of the run, to see whether they cluster.
    let all: Vec<f64> = intervals.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    let mut sorted = all.clone();
    sorted.sort_by(f64::total_cmp);
    let med = sorted[sorted.len() / 2];
    let (mut t, mut sec, mut buckets) = (0.0, 0usize, vec![0usize; BENCH_SECS as usize + 1]);
    for &m in &all {
        t += m;
        sec = ((t / 1000.0) as usize).min(BENCH_SECS as usize);
        if m > med * 1.5 {
            buckets[sec] += 1;
        }
    }
    let _ = sec;
    println!("late frames per second: {buckets:?}");
    // Stats without the first second (start-up decoding).
    let mut acc = 0.0;
    let warm: Vec<Duration> = intervals
        .iter()
        .filter(|d| {
            acc += d.as_secs_f64();
            acc > 1.0
        })
        .copied()
        .collect();
    let intervals = &warm[..];
    println!("-- excluding the first second --");
    let mut ms: Vec<f64> = intervals.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    ms.sort_by(f64::total_cmp);
    let pct = |p: f64| ms[((ms.len() as f64 - 1.0) * p).round() as usize];
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    let median = pct(0.5);
    let late = ms.iter().filter(|&&m| m > median * 1.5).count();
    println!(
        "first frame after start: {:.1} ms",
        first_frame.as_secs_f64() * 1000.0
    );
    println!("frames: {}  mean fps: {:.1}", ms.len(), 1000.0 / mean);
    println!(
        "interval ms  p50 {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}",
        median,
        pct(0.95),
        pct(0.99),
        ms[ms.len() - 1]
    );
    println!(
        "late frames (>1.5x median): {late} ({:.2}%)",
        late as f64 * 100.0 / ms.len() as f64
    );
    // A missed vsync shows up as an interval of about two refresh periods.
    let period = 1000.0 / hz;
    let missed = ms.iter().filter(|&&m| m > period * 1.5).count();
    let expected = (ms.iter().sum::<f64>() / period).round();
    println!(
        "missed vsync (>{:.1} ms): {missed} ({:.2}%)  frames {}/{expected:.0} expected",
        period * 1.5,
        missed as f64 * 100.0 / ms.len() as f64,
        ms.len()
    );
    println!("rss: {}", rss().unwrap_or_else(|| "unknown".into()));
}

fn rss() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .map(|l| l.trim_start_matches("VmRSS:").trim().to_string())
}

/// A gradient cover with a hue per index, PNG-encoded. Generated in parallel.
fn arg<T: std::str::FromStr>(args: &[String], name: &str) -> Option<T> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1)?.parse().ok())
}

fn generate_covers(count: usize) -> Vec<Arc<Image>> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = count.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..count)
            .step_by(chunk)
            .map(|start| {
                s.spawn(move || {
                    (start..(start + chunk).min(count))
                        .map(cover)
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    })
}

fn cover(ix: usize) -> Arc<Image> {
    let hue = (ix as f32 * 137.5) % 360.0;
    let buf = image::RgbImage::from_fn(COVER_W, COVER_H, |x, y| {
        let t = y as f32 / COVER_H as f32;
        let s = x as f32 / COVER_W as f32;
        let (r, g, b) = hsv(hue + 40.0 * t, 0.55 + 0.3 * s, 0.35 + 0.5 * (1.0 - t));
        image::Rgb([r, g, b])
    });
    let mut png = Vec::new();
    buf.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("PNG encoding of an in-memory image cannot fail");
    Arc::new(Image::from_bytes(ImageFormat::Png, png))
}

fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |f: f32| ((f + m) * 255.0) as u8;
    (to(r), to(g), to(b))
}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,gpui_renderer_wgpu=info"),
    )
    .init();
    let started = Instant::now();
    let args: Vec<String> = std::env::args().collect();
    let opts = Opts {
        bench: args.iter().any(|a| a == "--bench"),
        retain: args.iter().any(|a| a == "--retain"),
        text: !args.iter().any(|a| a == "--no-text"),
        font: args
            .iter()
            .position(|a| a == "--font")
            .and_then(|i| args.get(i + 1).cloned()),
        covers: arg(&args, "--covers").unwrap_or(DEFAULT_COVERS),
        hz: arg(&args, "--hz").unwrap_or(165.0),
        images: !args.iter().any(|a| a == "--no-images"),
        smooth: args.iter().any(|a| a == "--smooth"),
    };
    let bench = opts.bench;

    let gen_start = Instant::now();
    let covers = generate_covers(opts.covers);
    println!(
        "generated {} covers in {:.0} ms",
        covers.len(),
        gen_start.elapsed().as_secs_f64() * 1000.0
    );

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1680.0), px(1000.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // GPUI caps unfocused windows at 30 fps by default (33.3 ms).
                // The bench lifts the cap so focus cannot skew the numbers.
                inactive_frame_interval: if bench {
                    None
                } else {
                    Some(Duration::from_micros(33_333))
                },
                ..Default::default()
            },
            move |_, cx| {
                cx.new(|_| Grid {
                    opts,
                    covers,
                    scroll: UniformListScrollHandle::new(),
                    started,
                    first_frame: None,
                    smooth: Smooth::default(),
                    bench: bench.then(|| Bench {
                        start: None,
                        last: None,
                        intervals: Vec::new(),
                        offset: 0.0,
                    }),
                })
            },
        )
        .detach_and_log_err(cx);
    });
}
