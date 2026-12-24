// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The S5a helper as its own process: libmpv renders headless into a pool
//! of exported dmabufs, and every frame goes to Teno over the socket on
//! fd 0 (`proto.rs`): the pool once, then "frame ready" with its fence.
//! A slot is rendered into again only after Teno forwarded its release.
//!
//! Usage: s5b-helper --node N --file F --size WxH [--pool N] [--hwdec M]
//!                   [--ignore-release] [--report PATH]
//!                   [--swap send|present] [--block 0|1] [--mpv K=V]...
//!                   [--readback] [--repeat-skip] [--ao A]
//!
//! S5e (pacing):
//! - `--swap present` calls `mpv_render_context_report_swap` when Teno
//!   forwards the frame's presentation feedback (`TNPF`), instead of
//!   right after sending it (`send`, the default and S5b's behaviour).
//! - `--block` is `MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME` (default 1, as
//!   in the production helper; S5b ran with 0).
//! - `--mpv K=V` sets any mpv option (video-sync, video-timing-offset,
//!   display-fps-override, ...). `display-fps-override=auto` sets it at
//!   run time from the refresh the first presentation feedback reports.
//! - `--readback` reads one row of each rendered frame back (synchronous
//!   `glReadPixels`, which waits for the GPU like the production helper's
//!   fence wait) and decodes the frame number of the test pattern.
//! - `--repeat-skip`: a frame mpv marks as a repeat (display-sync modes)
//!   is not rendered again; Teno is asked to show the last one again
//!   (`TNRP`) and its feedback counts as the swap.
//! - The report gets one record per frame sent and samples of the audio
//!   clock, for `s5e-analyze.py`.
//!
//! `--ignore-release` reuses slots round-robin without waiting for their
//! release: the early-reuse experiment.
//!
//! On Teno's test request (`TNHF`, ms) the next frame is a hostile one:
//! a sync_file that stays pending for that many ms (`hostile_fence.rs`)
//! is put on the slot's dmabuf as a write fence with
//! `DMA_BUF_IOCTL_IMPORT_SYNC_FILE`, and the frame is sent without any
//! fence. Until it signals, the helper renders nothing more, so the
//! hostile frame stays the latest one.

#[allow(dead_code, clippy::all)]
#[path = "../copy_bench.rs"]
mod copy_bench;
#[allow(dead_code, clippy::all)]
#[path = "../../../s5a-headless-render/src/ffi.rs"]
mod ffi;
#[allow(dead_code)]
#[path = "../../../s5a-headless-render/src/gpu.rs"]
mod gpu;
#[path = "../hostile_fence.rs"]
mod hostile_fence;

use std::ffi::{CString, c_char, c_int};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::ptr::null_mut;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use s5b_cross_process::proto::{self, FrameReady, HostileMode, Release};
use s5d_dmabuf_validate::wire::{FrameMsg, MAX_PLANES, WirePlane};
use serde_json::json;

use ffi::*;

#[repr(C)]
struct MpvRenderFrameInfo {
    flags: u64,
    target_time: i64,
}

const MPV_RENDER_PARAM_NEXT_FRAME_INFO: c_int = 11;
const MPV_RENDER_PARAM_SKIP_RENDERING: c_int = 13;
const FRAME_INFO_REPEAT: u64 = 4;

#[link(name = "mpv")]
unsafe extern "C" {
    fn mpv_get_time_ns(h: Ptr) -> i64;
    fn mpv_render_context_get_info(ctx: Ptr, param: MpvRenderParam) -> c_int;
    fn mpv_set_property_string(h: Ptr, name: *const c_char, data: *const c_char) -> c_int;
}

#[derive(Default)]
struct AvComp {
    late: Vec<f64>,
    delay: f64,
    changes: Vec<(u64, f64)>,
}

/// The output's refresh period from presentation times (ns): the
/// intervals fall in clusters at whole multiples of it, so it is the
/// smallest gap between two cluster centres (or the one centre), refined
/// by least squares over all the intervals.
fn estimate_period_ns(times: &[u64]) -> Option<f64> {
    let mut iv: Vec<f64> = times
        .windows(2)
        .map(|w| w[1] as f64 - w[0] as f64)
        .filter(|d| *d > 1e6)
        .collect();
    iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut centres = Vec::new();
    let mut start = 0;
    for i in 1..=iv.len() {
        if i == iv.len() || iv[i] - iv[i - 1] > 1e6 {
            if (i - start) * 20 >= iv.len() {
                centres.push(iv[(start + i) / 2]);
            }
            start = i;
        }
    }
    let p = match centres.len() {
        0 => return None,
        1 => centres[0],
        _ => centres
            .windows(2)
            .map(|w| w[1] - w[0])
            .fold(f64::MAX, f64::min),
    };
    let (num, den) = iv.iter().fold((0.0, 0.0), |(n, d), &x| {
        let k = (x / p).round();
        (n + x * k, d + k * k)
    });
    (den > 0.0).then(|| num / den)
}

/// The test pattern's frame number from one RGBA row of a band
/// (gen-media.sh: bit b in columns 2b and 2b+1 of 32, red 1, blue 0).
fn decode_row(row: &[u8], w: usize) -> Option<u16> {
    let mut n = 0u16;
    for bit in 0..16 {
        let x = ((2 * bit + 1) * w) / 32;
        let p = &row[x * 4..x * 4 + 4];
        let (r, b) = (p[0], p[2]);
        if r > 170 && b < 80 {
            n |= 1 << bit;
        } else if !(b > 170 && r < 80) {
            return None;
        }
    }
    Some(n)
}
use gpu::Gpu;
use hostile_fence::HostileFence;

struct Target {
    fbo: u32,
    fourcc: u32,
    modifier: u64,
    /// fd, stride, offset per plane.
    planes: Vec<(OwnedFd, u32, u32)>,
}

/// One texture with immutable storage, exported as a dmabuf (S5a's
/// `export` path), and its FBO.
fn make_target(g: &Gpu, w: i32, h: i32) -> Result<Target, String> {
    // SAFETY: plain GL/EGL calls on the current context; every pointer
    // passed lives across its call.
    unsafe {
        let gl = &g.gl;
        let mut tex = 0;
        (gl.gen_textures)(1, &mut tex);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
        (gl.tex_storage_2d)(GL_TEXTURE_2D, 1, GL_RGBA8, w, h);
        let attribs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE];
        let image = (g.egl.create_image)(
            g.dpy,
            g.ctx,
            EGL_GL_TEXTURE_2D_KHR,
            tex as usize as Ptr,
            attribs.as_ptr(),
        );
        if image.is_null() {
            return Err(format!("eglCreateImageKHR: {:#x}", eglGetError()));
        }
        let (mut fourcc, mut n) = (0, 0);
        let mut mods = [0u64; 4];
        if (g.egl.export_query)(g.dpy, image, &mut fourcc, &mut n, mods.as_mut_ptr()) == 0 {
            return Err(format!("export query: {:#x}", eglGetError()));
        }
        let mut fds = [-1; 4];
        let mut strides = [0; 4];
        let mut offsets = [0; 4];
        if (g.egl.export)(
            g.dpy,
            image,
            fds.as_mut_ptr(),
            strides.as_mut_ptr(),
            offsets.as_mut_ptr(),
        ) == 0
        {
            return Err(format!("export: {:#x}", eglGetError()));
        }
        let planes = (0..n as usize)
            .map(|p| {
                (
                    OwnedFd::from_raw_fd(fds[p]),
                    strides[p] as u32,
                    offsets[p] as u32,
                )
            })
            .collect();
        let mut fbo = 0;
        (gl.gen_framebuffers)(1, &mut fbo);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        if (gl.check_framebuffer_status)(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE {
            return Err("FBO incomplete".into());
        }
        Ok(Target {
            fbo,
            fourcc: fourcc as u32,
            modifier: mods[0],
            planes,
        })
    }
}

/// _IOW('b', 3, struct dma_buf_import_sync_file { u32 flags; s32 fd; })
const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::c_ulong =
    (1 << 30) | (8 << 16) | ((b'b' as libc::c_ulong) << 8) | 3;
const DMA_BUF_SYNC_WRITE: u32 = 2;

#[repr(C)]
struct ImportSyncFile {
    flags: u32,
    fd: i32,
}

/// Puts `fence` on `dmabuf` as a write fence. The one ioctl, on fds we own.
fn import_write_fence(dmabuf: BorrowedFd<'_>, fence: BorrowedFd<'_>) -> std::io::Result<()> {
    let arg = ImportSyncFile {
        flags: DMA_BUF_SYNC_WRITE,
        fd: fence.as_raw_fd(),
    };
    // SAFETY: a valid dmabuf fd and a pointer to a live struct of the
    // layout the ioctl number encodes.
    let r = unsafe { libc::ioctl(dmabuf.as_raw_fd(), DMA_BUF_IOCTL_IMPORT_SYNC_FILE, &arg) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Puts a fence that stays pending on `dmabuf`, and says what happened.
fn hostile_fence_on(
    dmabuf: &OwnedFd,
    slot: usize,
    late: bool,
) -> Result<(HostileFence, String), String> {
    let (guard, fence) = HostileFence::new()?;
    let fifty = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    let mut pf = [PollFd::new(&fence, PollFlags::IN)];
    let pending = poll(&mut pf, Some(&fifty)).unwrap_or(0) == 0;
    let ioc = import_write_fence(dmabuf.as_fd(), fence.as_fd());
    let mut df = [PollFd::new(dmabuf, PollFlags::IN)];
    let busy = poll(&mut df, Some(&fifty)).unwrap_or(0) == 0;
    let what = if late {
        "late fence on shown"
    } else {
        "hostile frame on"
    };
    Ok((
        guard,
        format!(
            "{what} slot {slot}: sync_file pending after 50 ms {pending}, import {}, \
             dmabuf not readable after 50 ms {busy}",
            match ioc {
                Ok(()) => "ok".to_string(),
                Err(e) => e.to_string(),
            }
        ),
    ))
}

struct Wake {
    m: Mutex<bool>,
    cv: Condvar,
    /// S5e: also an eventfd, so the loop can poll it with the socket and
    /// read a presentation feedback the moment it comes (a condvar wait
    /// with a 10 ms timeout delayed report_swap by up to 10 ms, which
    /// capped display-sync's flips near 60 Hz).
    efd: OwnedFd,
}

unsafe extern "C" fn on_update(ctx: Ptr) {
    // SAFETY: ctx is the Arc<Wake> that outlives the render context.
    let w = unsafe { &*(ctx as *const Wake) };
    *w.m.lock().unwrap() = true;
    w.cv.notify_one();
    let _ = rustix::io::write(&w.efd, &1u64.to_ne_bytes());
}

unsafe extern "C" fn get_proc(_: Ptr, name: *const c_char) -> Ptr {
    // SAFETY: mpv passes a NUL-terminated name.
    unsafe { eglGetProcAddress(name) }
}

fn mpv_set(h: Ptr, k: &str, v: &str) -> Result<(), String> {
    let (k2, v2) = (CString::new(k).unwrap(), CString::new(v).unwrap());
    // SAFETY: valid handle and strings.
    let r = unsafe { mpv_set_option_string(h, k2.as_ptr(), v2.as_ptr()) };
    if r < 0 {
        return Err(format!("option {k}={v}: {}", mpv_err(r)));
    }
    Ok(())
}

fn mpv_get(h: Ptr, k: &str) -> String {
    let k = CString::new(k).unwrap();
    // SAFETY: valid handle; the returned string is freed with mpv_free.
    unsafe {
        let p = mpv_get_property_string(h, k.as_ptr());
        let s = cstr(p);
        if !p.is_null() {
            mpv_free(p as Ptr);
        }
        s
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("s5b-helper: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let node = arg(&args, "--node").ok_or("--node")?;
    if args.iter().any(|a| a == "--copy-bench") {
        let (w, h) = arg(&args, "--size")
            .and_then(|s| {
                let (a, b) = s.split_once('x')?;
                Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
            })
            .ok_or("--size WxH")?;
        let iters = arg(&args, "--iters").map_or(300, |s| s.parse().unwrap_or(300));
        return copy_bench::run(&node, w, h, iters);
    }
    let file = arg(&args, "--file").ok_or("--file")?;
    let (w, h) = arg(&args, "--size")
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
        })
        .ok_or("--size WxH")?;
    let pool_n: usize = arg(&args, "--pool")
        .map_or(Ok(4), |s| s.parse())
        .map_err(|_| "--pool")?;
    let hwdec = arg(&args, "--hwdec").unwrap_or_else(|| "auto-safe".into());
    let ignore_release = args.iter().any(|a| a == "--ignore-release");
    let report = arg(&args, "--report");
    let swap_on_present = arg(&args, "--swap").as_deref() == Some("present");
    let block_flag: c_int = arg(&args, "--block").map_or(1, |s| s.parse().unwrap_or(1));
    let readback = args.iter().any(|a| a == "--readback");
    let swap_credit: u32 = arg(&args, "--swap-credit").map_or(0, |s| s.parse().unwrap_or(0));
    let av_comp = args.iter().any(|a| a == "--av-comp");
    let repeat_skip = args.iter().any(|a| a == "--repeat-skip");
    let ao = arg(&args, "--ao").unwrap_or_else(|| "null".into());
    let extra: Vec<(String, String)> = args
        .windows(2)
        .filter(|w| w[0] == "--mpv")
        .filter_map(|w| {
            w[1].split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    let fps_auto = extra
        .iter()
        .any(|(k, v)| k == "display-fps-override" && v == "auto");

    // SAFETY: fd 0 is the socket Teno passed as stdin; we own it from here.
    let sock = unsafe { OwnedFd::from_raw_fd(0) };
    let sock_fd: BorrowedFd<'_> = sock.as_fd();

    let g = Gpu::open(&node)?;
    let mut targets = Vec::new();
    for _ in 0..pool_n {
        targets.push(make_target(&g, w, h)?);
    }
    for (slot, t) in targets.iter().enumerate() {
        let mut planes = [WirePlane::default(); MAX_PLANES];
        for (p, (_, stride, offset)) in planes.iter_mut().zip(&t.planes) {
            *p = WirePlane {
                offset: *offset,
                stride: *stride,
            };
        }
        let msg = FrameMsg {
            slot: slot as u32,
            width: w as u32,
            height: h as u32,
            fourcc: t.fourcc,
            modifier: t.modifier,
            n_planes: t.planes.len() as u32,
            planes,
        };
        let fds: Vec<BorrowedFd<'_>> = t.planes.iter().map(|(fd, _, _)| fd.as_fd()).collect();
        proto::send_buffer(sock_fd, &msg, &fds).map_err(|e| format!("send buffer: {e}"))?;
    }

    // SAFETY (this block and the loop below): libmpv's C API with a valid
    // handle and INVALID-terminated parameter arrays; the GL context made
    // current by Gpu::open stays current on this thread.
    let mpv = unsafe { mpv_create() };
    if mpv.is_null() {
        return Err("mpv_create failed".into());
    }
    for (k, v) in [
        ("vo", "libmpv"),
        ("ao", ao.as_str()),
        ("hwdec", hwdec.as_str()),
        ("keep-open", "no"),
        // Loops, so long hostile runs keep video playing; the normal
        // bench is shorter than the 20 s test media, and the helper ends
        // when Teno closes the socket.
        ("loop-file", "inf"),
        ("terminal", "no"),
    ] {
        mpv_set(mpv, k, v)?;
    }
    for (k, v) in &extra {
        if !(k == "display-fps-override" && v == "auto") {
            mpv_set(mpv, k, v)?;
        }
    }
    if unsafe { mpv_initialize(mpv) } < 0 {
        return Err("mpv_initialize failed".into());
    }
    let mut init = MpvOpenglInitParams {
        get_proc_address: get_proc,
        get_proc_address_ctx: null_mut(),
    };
    let mut params = [
        MpvRenderParam {
            kind: MPV_RENDER_PARAM_API_TYPE,
            data: c"opengl".as_ptr() as Ptr,
        },
        MpvRenderParam {
            kind: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
            data: &mut init as *mut _ as Ptr,
        },
        MpvRenderParam {
            kind: MPV_RENDER_PARAM_INVALID,
            data: null_mut(),
        },
    ];
    let mut rc: Ptr = null_mut();
    if unsafe { mpv_render_context_create(&mut rc, mpv, params.as_mut_ptr()) } < 0 {
        return Err("mpv_render_context_create failed".into());
    }
    let wake = Arc::new(Wake {
        m: Mutex::new(false),
        cv: Condvar::new(),
        efd: rustix::event::eventfd(
            0,
            rustix::event::EventfdFlags::NONBLOCK | rustix::event::EventfdFlags::CLOEXEC,
        )
        .map_err(|e| format!("eventfd: {e}"))?,
    });
    unsafe {
        mpv_render_context_set_update_callback(rc, Some(on_update), Arc::as_ptr(&wake) as Ptr)
    };
    let cfile = CString::new(file.as_str()).unwrap();
    let cmd = [c"loadfile".as_ptr(), cfile.as_ptr(), std::ptr::null()];
    unsafe { mpv_command(mpv, cmd.as_ptr()) };

    // --swap-credit N: N swaps reported up front, so that with --swap
    // present mpv's VO waits for the presentation of the frame N before
    // the one it is flipping, not of that frame: N frames in flight.
    for _ in 0..swap_credit {
        unsafe { mpv_render_context_report_swap(rc) };
    }
    let mut free = vec![true; pool_n];
    let mut seq = 0u64;
    let (mut releases, mut stalls, mut stall_ms) = (0u64, 0u64, 0f64);
    let mut render_ms = Vec::new();
    let mut next = 0usize;
    let mut teno_gone = false;
    let t0 = Instant::now();
    let mut hostile_next: Option<(u32, HostileMode)> = None;
    // A race fence, made ahead (making one takes a Vulkan instance), to
    // be put on the next normal frame `us` after it is sent.
    let mut race_armed: Option<(u32, u32, HostileFence, OwnedFd)> = None;
    let mut last_slot: Option<usize> = None;
    let mut hostile_until: Option<(Instant, HostileFence)> = None;
    let mut hostile_log: Vec<String> = Vec::new();
    let mut retired: Vec<HostileFence> = Vec::new();
    // S5e records: per frame sent (seq, frame number, target time and
    // render time on CLOCK_MONOTONIC ns, mpv's frame-info flags), the
    // fates Teno reported (seq, fate, presented, refresh), and the audio
    // clock (CLOCK_MONOTONIC ns, audio-pts, avsync, time-pos).
    let mut frames_log: Vec<(u64, Option<u16>, i64, u64, u64)> = Vec::new();
    let mut fates_log: Vec<(u64, u32, u64, u32)> = Vec::new();
    let mut audio_log: Vec<(u64, String, String, String)> = Vec::new();
    let mut last_audio = Instant::now();
    let mut fps_set = false;
    let mut swaps = 0u64;
    let mut row = vec![0u8; w as usize * 4];
    // CLOCK_MONOTONIC minus mpv's clock, both ns (mpv's clock has its own
    // origin). NEXT_FRAME_INFO's target_time is documented in
    // mpv_get_time_us() units, but mpv 0.42 fills it with the frame's
    // pts in mp_time_ns() units: nanoseconds (measured, and
    // vo_libmpv.c sets `target_time = frame->pts`).
    let mpv_offset_ns = |h: Ptr| -> i64 {
        let a = proto::monotonic_ns() as i64;
        let m = unsafe { mpv_get_time_ns(h) };
        let b = proto::monotonic_ns() as i64;
        (a + b) / 2 - m
    };
    // --av-comp: audio-delay follows the measured lateness of the
    // presentation against mpv's target time (median of the last 60),
    // changed only when it moves by more than 4 ms.
    let mut comp = AvComp::default();
    let on_fate = |p: proto::Presented,
                   fates_log: &mut Vec<(u64, u32, u64, u32)>,
                   fps_set: &mut bool,
                   swaps: &mut u64,
                   frames_log: &[(u64, Option<u16>, i64, u64, u64)],
                   comp: &mut AvComp| {
        fates_log.push((p.seq, p.fate, p.presented_ns, p.refresh_ns));
        if av_comp && p.fate == proto::FATE_PRESENTED {
            let target = frames_log
                .iter()
                .rev()
                .take(16)
                .find(|f| f.0 == p.seq)
                .map_or(0, |f| f.2);
            if target > 0 {
                comp.late.push(p.presented_ns as f64 - target as f64);
            }
            if comp.late.len() >= 60 {
                comp.late.sort_by(|a, b| a.partial_cmp(b).unwrap());
                let median = comp.late[comp.late.len() / 2] / 1e9;
                comp.late.clear();
                if (median - comp.delay).abs() > 0.004 {
                    comp.delay = median;
                    comp.changes.push((proto::monotonic_ns(), median));
                    let v = CString::new(format!("{median:.4}")).unwrap();
                    unsafe { mpv_set_property_string(mpv, c"audio-delay".as_ptr(), v.as_ptr()) };
                }
            }
        }
        // The refresh the compositor reports, else (niri's winit backend
        // reports 0) an estimate from 120 presentation intervals.
        let refresh_ns = if p.refresh_ns > 0 {
            Some(f64::from(p.refresh_ns))
        } else {
            let times: Vec<u64> = fates_log
                .iter()
                .filter(|f| f.1 == proto::FATE_PRESENTED)
                .map(|f| f.2)
                .collect();
            (times.len() > 120)
                .then(|| estimate_period_ns(&times))
                .flatten()
        };
        if fps_auto
            && !*fps_set
            && let Some(r) = refresh_ns
        {
            *fps_set = true;
            let fps = format!("{:.6}", 1e9 / r);
            eprintln!("s5b-helper: display-fps-override={fps}");
            let (k, v) = (c"display-fps-override", CString::new(fps).unwrap());
            unsafe { mpv_set_property_string(mpv, k.as_ptr(), v.as_ptr()) };
        }
        if swap_on_present {
            unsafe { mpv_render_context_report_swap(rc) };
            *swaps += 1;
        }
    };
    'outer: loop {
        // mpv events: stop at the end of the file.
        loop {
            let ev = unsafe { &*mpv_wait_event(mpv, 0.0) };
            match ev.event_id {
                MPV_EVENT_NONE => break,
                MPV_EVENT_END_FILE | MPV_EVENT_SHUTDOWN => break 'outer,
                _ => {}
            }
        }
        // Releases that came in meanwhile.
        loop {
            match proto::recv_release(sock_fd, true) {
                Ok(Release::Slot(s, _)) if (s as usize) < pool_n => {
                    free[s as usize] = true;
                    releases += 1;
                }
                Ok(Release::Slot(..)) => return Err("release of an unknown slot".into()),
                Ok(Release::Hostile { ms, mode }) => hostile_next = Some((ms, mode)),
                Ok(Release::Presented(p)) => on_fate(
                    p,
                    &mut fates_log,
                    &mut fps_set,
                    &mut swaps,
                    &frames_log,
                    &mut comp,
                ),
                Ok(Release::Nothing) => break,
                Ok(Release::Eof) | Err(_) => {
                    teno_gone = true;
                    break 'outer;
                }
            }
        }
        if !*wake.m.lock().unwrap() {
            let mut pf = [
                PollFd::new(&sock, PollFlags::IN),
                PollFd::new(&wake.efd, PollFlags::IN),
            ];
            let _ = poll(
                &mut pf,
                Some(&rustix::event::Timespec {
                    tv_sec: 0,
                    tv_nsec: 10_000_000,
                }),
            );
        }
        let mut buf = [0u8; 8];
        let _ = rustix::io::read(&wake.efd, &mut buf);
        *wake.m.lock().unwrap() = false;
        if last_audio.elapsed() >= Duration::from_millis(20) {
            last_audio = Instant::now();
            audio_log.push((
                proto::monotonic_ns(),
                mpv_get(mpv, "audio-pts"),
                mpv_get(mpv, "avsync"),
                mpv_get(mpv, "time-pos"),
            ));
        }
        if let Some((until, _)) = &hostile_until
            && Instant::now() >= *until
        {
            let (_, mut f) = hostile_until.take().unwrap();
            f.signal();
            hostile_log.push(format!("signalled at {:.3} s", t0.elapsed().as_secs_f64()));
            // Destroying the Vulkan instance leaves our EGL display
            // uninitialised (EGL_NOT_INITIALIZED on the next call) with
            // this driver, so it lives until the end.
            retired.push(f);
        }
        if let Some((ms, HostileMode::Race(us))) = hostile_next {
            hostile_next = None;
            let (g, f) = HostileFence::new()?;
            race_armed = Some((ms, us, g, f));
        }
        if let Some((ms, HostileMode::Late)) = hostile_next
            && let Some(slot) = last_slot
        {
            hostile_next = None;
            let (guard, line) = hostile_fence_on(&targets[slot].planes[0].0, slot, true)?;
            hostile_until = Some((Instant::now() + Duration::from_millis(ms.into()), guard));
            hostile_log.push(format!("{line} at {:.3} s", t0.elapsed().as_secs_f64()));
        }
        let flags = unsafe { mpv_render_context_update(rc) };
        if flags & MPV_RENDER_UPDATE_FRAME == 0 || hostile_until.is_some() {
            continue;
        }
        let mut info = MpvRenderFrameInfo {
            flags: 0,
            target_time: 0,
        };
        unsafe {
            mpv_render_context_get_info(
                rc,
                MpvRenderParam {
                    kind: MPV_RENDER_PARAM_NEXT_FRAME_INFO,
                    data: &mut info as *mut _ as Ptr,
                },
            )
        };
        let target_mono = if info.target_time > 0 {
            info.target_time + mpv_offset_ns(mpv)
        } else {
            0
        };
        if repeat_skip && info.flags & FRAME_INFO_REPEAT != 0 && last_slot.is_some() {
            // The same picture again: mpv counts it as rendered, Teno
            // shows the last buffer again and its feedback is the swap.
            let mut skip: c_int = 1;
            let mut block: c_int = block_flag;
            let mut rp = [
                MpvRenderParam {
                    kind: MPV_RENDER_PARAM_SKIP_RENDERING,
                    data: &mut skip as *mut _ as Ptr,
                },
                MpvRenderParam {
                    kind: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                    data: &mut block as *mut _ as Ptr,
                },
                MpvRenderParam {
                    kind: MPV_RENDER_PARAM_INVALID,
                    data: null_mut(),
                },
            ];
            unsafe { mpv_render_context_render(rc, rp.as_mut_ptr()) };
            seq += 1;
            frames_log.push((seq, None, target_mono, proto::monotonic_ns(), info.flags));
            if proto::send_repeat(sock_fd, seq).is_err() {
                teno_gone = true;
                break;
            }
            if !swap_on_present {
                unsafe { mpv_render_context_report_swap(rc) };
            }
            continue;
        }
        // A slot to render into: the next free one, or with
        // --ignore-release simply the next one.
        let slot = if ignore_release {
            let s = next;
            next = (next + 1) % pool_n;
            s
        } else {
            let ts = Instant::now();
            let mut counted = false;
            loop {
                if let Some(s) = (0..pool_n).map(|i| (next + i) % pool_n).find(|&s| free[s]) {
                    next = (s + 1) % pool_n;
                    break s;
                }
                if !counted {
                    stalls += 1;
                    counted = true;
                }
                // Wait for a release (it is the only thing that can free a
                // slot); give up on this frame after 200 ms.
                let mut pf = [PollFd::new(&sock, PollFlags::IN)];
                let _ = poll(
                    &mut pf,
                    Some(&rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 20_000_000,
                    }),
                );
                match proto::recv_release(sock_fd, true) {
                    Ok(Release::Slot(s, _)) if (s as usize) < pool_n => {
                        free[s as usize] = true;
                        releases += 1;
                    }
                    Ok(Release::Nothing) => {}
                    Ok(Release::Presented(p)) => on_fate(
                        p,
                        &mut fates_log,
                        &mut fps_set,
                        &mut swaps,
                        &frames_log,
                        &mut comp,
                    ),
                    Ok(Release::Hostile { ms, mode }) => hostile_next = Some((ms, mode)),
                    _ => {
                        teno_gone = true;
                        break 'outer;
                    }
                }
                if ts.elapsed() > Duration::from_millis(200) {
                    stall_ms += ts.elapsed().as_secs_f64() * 1000.0;
                    continue 'outer;
                }
            }
        };
        let t = &targets[slot];
        if let Some((ms, HostileMode::Next)) = hostile_next {
            hostile_next = None;
            let (guard, line) = hostile_fence_on(&t.planes[0].0, slot, false)?;
            hostile_until = Some((Instant::now() + Duration::from_millis(ms.into()), guard));
            hostile_log.push(format!("{line} at {:.3} s", t0.elapsed().as_secs_f64()));
            last_slot = Some(slot);
            free[slot] = false;
            seq += 1;
            let frame = FrameReady {
                slot: slot as u32,
                seq,
                rendered_ns: proto::monotonic_ns(),
            };
            // No fence: a hostile helper would not send the one it set.
            if proto::send_frame(sock_fd, &frame, None).is_err() {
                teno_gone = true;
                break;
            }
            continue;
        }
        last_slot = Some(slot);
        let mut fbo = MpvOpenglFbo {
            fbo: t.fbo as c_int,
            w,
            h,
            internal_format: GL_RGBA8 as c_int,
        };
        let mut flip: c_int = 0;
        let mut block: c_int = block_flag;
        let mut rp = [
            MpvRenderParam {
                kind: MPV_RENDER_PARAM_OPENGL_FBO,
                data: &mut fbo as *mut _ as Ptr,
            },
            MpvRenderParam {
                kind: MPV_RENDER_PARAM_FLIP_Y,
                data: &mut flip as *mut _ as Ptr,
            },
            MpvRenderParam {
                kind: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: &mut block as *mut _ as Ptr,
            },
            MpvRenderParam {
                kind: MPV_RENDER_PARAM_INVALID,
                data: null_mut(),
            },
        ];
        let tr = Instant::now();
        if unsafe { mpv_render_context_render(rc, rp.as_mut_ptr()) } < 0 {
            return Err("render failed".into());
        }
        let fattr = [
            EGL_SYNC_NATIVE_FENCE_FD_ANDROID,
            EGL_NO_NATIVE_FENCE_FD_ANDROID,
            EGL_NONE,
        ];
        let sync =
            unsafe { (g.egl.create_sync)(g.dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, fattr.as_ptr()) };
        if sync.is_null() {
            return Err(format!("eglCreateSyncKHR failed: {:#x}", unsafe {
                eglGetError()
            }));
        }
        unsafe { (g.gl.flush)() };
        let fence_fd = unsafe { (g.egl.dup_native_fence)(g.dpy, sync) };
        unsafe { (g.egl.destroy_sync)(g.dpy, sync) };
        if fence_fd < 0 {
            return Err("eglDupNativeFenceFDANDROID failed".into());
        }
        // SAFETY: a fresh fd from the driver, owned from here.
        let fence = unsafe { OwnedFd::from_raw_fd(fence_fd) };
        let rendered_ns = proto::monotonic_ns();
        render_ms.push(tr.elapsed().as_secs_f64() * 1000.0);
        let number = if readback {
            unsafe {
                (g.gl.bind_framebuffer)(GL_FRAMEBUFFER, t.fbo);
                (g.gl.pixel_storei)(GL_PACK_ALIGNMENT, 1);
                (g.gl.read_pixels)(
                    0,
                    h / 9,
                    w,
                    1,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    row.as_mut_ptr() as Ptr,
                );
            }
            decode_row(&row, w as usize)
        } else {
            None
        };
        free[slot] = false;
        seq += 1;
        frames_log.push((seq, number, target_mono, rendered_ns, info.flags));
        let frame = FrameReady {
            slot: slot as u32,
            seq,
            rendered_ns,
        };
        if proto::send_frame(sock_fd, &frame, Some(fence.as_fd())).is_err() {
            teno_gone = true;
            break;
        }
        if let Some((ms, us, guard, hf)) = race_armed.take() {
            let sent = Instant::now();
            while sent.elapsed() < Duration::from_micros(us.into()) {
                std::hint::spin_loop();
            }
            let ioc = import_write_fence(t.planes[0].0.as_fd(), hf.as_fd());
            let at = sent.elapsed().as_micros();
            let zero = rustix::event::Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let mut df = [PollFd::new(&t.planes[0].0, PollFlags::IN)];
            let busy = poll(&mut df, Some(&zero)).unwrap_or(0) == 0;
            hostile_until = Some((Instant::now() + Duration::from_millis(ms.into()), guard));
            hostile_log.push(format!(
                "race fence on slot {slot} seq {seq}, {at} us after the frame was sent (asked {us}): import {}, dmabuf busy {busy}, at {:.3} s",
                match ioc {
                    Ok(()) => "ok".to_string(),
                    Err(e) => e.to_string(),
                },
                t0.elapsed().as_secs_f64()
            ));
        }
        if !swap_on_present {
            unsafe { mpv_render_context_report_swap(rc) };
        }
    }
    let wall = t0.elapsed().as_secs_f64();
    render_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| {
        render_ms
            .get(((render_ms.len().max(1) - 1) as f64 * p) as usize)
            .copied()
    };
    let out = json!({
        "frames_sent": seq,
        "releases": releases,
        "stalls_waiting_for_release": stalls,
        "frames_given_up_ms": stall_ms,
        "teno_gone": teno_gone,
        "wall_s": wall,
        "render_ms_p50": pct(0.5), "render_ms_p99": pct(0.99),
        "hwdec_current": mpv_get(mpv, "hwdec-current"),
        "hostile": hostile_log,
        "frame_drop_count": mpv_get(mpv, "frame-drop-count"),
        "vo_delayed_frame_count": mpv_get(mpv, "vo-delayed-frame-count"),
        "mistimed_frame_count": mpv_get(mpv, "mistimed-frame-count"),
        "video_sync": mpv_get(mpv, "video-sync"),
        "display_fps": mpv_get(mpv, "display-fps"),
        "estimated_display_fps": mpv_get(mpv, "estimated-display-fps"),
        "vsync_jitter": mpv_get(mpv, "vsync-jitter"),
        "swap_on_present": swap_on_present, "block": block_flag, "swaps_on_present": swaps,
        "mpv_options": extra.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
        "swap_credit": swap_credit, "av_comp_changes": comp.changes,
        "s5e_frames": frames_log, "s5e_fates": fates_log, "s5e_audio": audio_log,
        "buffer": {"fourcc": targets[0].fourcc, "modifier": format!("{:#x}", targets[0].modifier),
                   "stride": targets[0].planes[0].1, "size": [w, h]},
    });
    // Written before the teardown, which can take long enough for Teno
    // to give up waiting and kill us.
    if let Some(p) = report {
        std::fs::write(p, serde_json::to_string_pretty(&out).unwrap())
            .map_err(|e| e.to_string())?;
    }
    // Never leave the fence pending (signal() comes first in Drop).
    if let Some((_, f)) = hostile_until.as_mut() {
        f.signal();
    }
    unsafe {
        mpv_render_context_free(rc);
        mpv_terminate_destroy(mpv);
    }
    drop(hostile_until);
    drop(retired);
    Ok(())
}
