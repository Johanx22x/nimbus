// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5a: libmpv renders headless (EGL device platform, no window
//! system) into a pool of FBOs whose memory is a dmabuf, then a second
//! process imports one of those dmabufs and reads it back.
//!
//! Usage:
//!   s5a-headless-render render --node /dev/dri/renderD128 --file F [options]
//!   s5a-headless-render import --node N    (started by `render`, fd 0 is the socket)
//!   s5a-headless-render probe --node N     (EGL/GL strings and extensions only)
//!
//! Options of `render`:
//!   --hwdec MODE        mpv hwdec (default no)
//!   --untimed           mpv untimed=yes: decode and render as fast as possible
//!   --frames N          stop after N rendered frames (default: end of file)
//!   --alloc export|gbm|gbm-linear
//!                       export: GL texture exported with EGL_MESA_image_dma_buf_export
//!                       gbm, gbm-linear: GBM buffer (driver's or LINEAR layout)
//!                       imported as the texture
//!   --format rgba8|rgb10a2   FBO texture format (default rgba8)
//!   --pool N            render targets (default 3)
//!   --verify-at K       hand frame K to the importer and compare (default 30, 0 = off)
//!   --import-node N     render node of the importing process (default --node)
//!   --quad              the file is the four-colour test pattern: check colours
//!   --no-drm-param      do not pass MPV_RENDER_PARAM_DRM_DISPLAY_V2
//!   --flip-y            MPV_RENDER_PARAM_FLIP_Y=1 (default 0)
//!   --gl-timer          wrap render() in a GL_TIME_ELAPSED query (clashes with mpv's own)
//!   --log LEVEL         mpv log level to collect (default info)
//!   --opt k=v           extra mpv option (repeatable)
//!   --peer-stdin        fd 0 is already a socket to an importer started by
//!                       someone else (S5c: the importer is outside the sandbox)
//!   --probes FILE       S5c: once playback is over, try each access in FILE
//!                       (see probes.rs) and report what was allowed

mod ffi;
mod gpu;
mod probes;

use std::ffi::{CString, c_char, c_int};
use std::io::{BufRead, BufReader, IoSlice, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde_json::{Value, json};

use ffi::*;
use gpu::{Gpu, fnv, fourcc_str, pixel};

const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("");
    let res = match mode {
        "render" => render(&args[1..]),
        "import" => import(&args[1..]),
        "probe" => probe(&args[1..]),
        _ => Err("usage: s5a-headless-render render|import|probe --node N ...".into()),
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn probe(args: &[String]) -> Result<(), String> {
    let node = arg(args, "--node").ok_or("--node")?;
    let g = Gpu::open(node)?;
    println!(
        "node {}\negl vendor {}\ngl {} / {}",
        g.node, g.egl_vendor, g.gl_renderer, g.gl_version
    );
    for e in [
        "EGL_MESA_image_dma_buf_export",
        "EGL_ANDROID_native_fence_sync",
        "EGL_EXT_image_dma_buf_import_modifiers",
        "EGL_KHR_surfaceless_context",
        "EGL_KHR_no_config_context",
    ] {
        println!("{e}: {}", g.has_ext(e));
    }
    let mods = g.import_modifiers(DRM_FORMAT_ABGR8888);
    println!("AB24 import modifiers ({}):", mods.len());
    for (m, ext) in mods {
        println!("  {m:#018x}{}", if ext { " external-only" } else { "" });
    }
    Ok(())
}

/// What `/proc/self/fd/N` points at: tells a dmabuf and a sync_file apart.
fn fd_kind(fd: RawFd) -> String {
    std::fs::read_link(format!("/proc/self/fd/{fd}"))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| e.to_string())
}

struct Plane {
    fd: OwnedFd,
    stride: u32,
    offset: u32,
}

struct Target {
    tex: u32,
    fbo: u32,
    image: Ptr,
    bo: Ptr,
    fourcc: u32,
    modifier: u64,
    planes: Vec<Plane>,
    size: u64,
}

fn make_target(
    g: &Gpu,
    w: i32,
    h: i32,
    alloc: &str,
    ifmt: u32,
    gbm: Ptr,
) -> Result<Target, String> {
    unsafe {
        let gl = &g.gl;
        let mut tex = 0;
        (gl.gen_textures)(1, &mut tex);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
        let (image, bo, fourcc, modifier, planes) = if alloc.starts_with("gbm") {
            let linear = if alloc == "gbm-linear" {
                GBM_BO_USE_LINEAR
            } else {
                0
            };
            let bo = gbm_bo_create(
                gbm,
                w as u32,
                h as u32,
                DRM_FORMAT_ABGR8888,
                GBM_BO_USE_RENDERING | linear,
            );
            if bo.is_null() {
                return Err(format!(
                    "gbm_bo_create({alloc}) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let n = gbm_bo_get_plane_count(bo);
            let modifier = gbm_bo_get_modifier(bo);
            let mut planes = Vec::new();
            for p in 0..n {
                let fd = gbm_bo_get_fd_for_plane(bo, p);
                if fd < 0 {
                    return Err("gbm_bo_get_fd_for_plane failed".into());
                }
                planes.push(Plane {
                    fd: OwnedFd::from_raw_fd(fd),
                    stride: gbm_bo_get_stride_for_plane(bo, p),
                    offset: gbm_bo_get_offset(bo, p),
                });
            }
            let image = import_image(g, w, h, gbm_bo_get_format(bo), modifier, &planes)?;
            (g.egl.image_target_texture)(GL_TEXTURE_2D, image);
            (image, bo, gbm_bo_get_format(bo), modifier, planes)
        } else {
            (gl.tex_storage_2d)(GL_TEXTURE_2D, 1, ifmt, w, h);
            let attribs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE];
            let image = (g.egl.create_image)(
                g.dpy,
                g.ctx,
                EGL_GL_TEXTURE_2D_KHR,
                tex as usize as Ptr,
                attribs.as_ptr(),
            );
            if image.is_null() {
                return Err(format!("eglCreateImageKHR(texture): {:#x}", eglGetError()));
            }
            let (mut fourcc, mut n) = (0, 0);
            let mut mods = [0u64; 4];
            if (g.egl.export_query)(g.dpy, image, &mut fourcc, &mut n, mods.as_mut_ptr()) == 0 {
                return Err(format!(
                    "eglExportDMABUFImageQueryMESA: {:#x}",
                    eglGetError()
                ));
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
                return Err(format!("eglExportDMABUFImageMESA: {:#x}", eglGetError()));
            }
            let mut planes = Vec::new();
            for p in 0..n as usize {
                // A plane may share the fd of plane 0 (-1 then); not seen here.
                planes.push(Plane {
                    fd: OwnedFd::from_raw_fd(fds[p]),
                    stride: strides[p] as u32,
                    offset: offsets[p] as u32,
                });
            }
            (image, null_mut(), fourcc as u32, mods[0], planes)
        };
        let mut fbo = 0;
        (gl.gen_framebuffers)(1, &mut fbo);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        let st = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
        if st != GL_FRAMEBUFFER_COMPLETE {
            return Err(format!("FBO incomplete: {st:#x}"));
        }
        let size = rustix::fs::seek(&planes[0].fd, rustix::fs::SeekFrom::End(0))
            .map_err(|e| format!("lseek dmabuf: {e}"))?;
        Ok(Target {
            tex,
            fbo,
            image,
            bo,
            fourcc,
            modifier,
            planes,
            size,
        })
    }
}

/// Imports a dmabuf as an EGLImage on `g`.
fn import_image(
    g: &Gpu,
    w: i32,
    h: i32,
    fourcc: u32,
    modifier: u64,
    planes: &[Plane],
) -> Result<Ptr, String> {
    let mut a = vec![
        EGL_WIDTH,
        w,
        EGL_HEIGHT,
        h,
        EGL_LINUX_DRM_FOURCC_EXT,
        fourcc as i32,
    ];
    for (i, p) in planes.iter().enumerate() {
        let [fd, off, pitch] = EGL_DMA_BUF_PLANE_FD_OFFSET_PITCH[i];
        let [lo, hi] = EGL_DMA_BUF_PLANE_MODIFIER[i];
        a.extend([
            fd,
            p.fd.as_raw_fd(),
            off,
            p.offset as i32,
            pitch,
            p.stride as i32,
            lo,
            modifier as u32 as i32,
            hi,
            (modifier >> 32) as u32 as i32,
        ]);
    }
    a.push(EGL_NONE);
    let img = unsafe {
        (g.egl.create_image)(
            g.dpy,
            null_mut(),
            EGL_LINUX_DMA_BUF_EXT,
            null_mut(),
            a.as_ptr(),
        )
    };
    if img.is_null() {
        return Err(format!("eglCreateImageKHR(dmabuf): {:#x}", unsafe {
            eglGetError()
        }));
    }
    Ok(img)
}

/// Samples at the centre of each quadrant: top-left, top-right,
/// bottom-left, bottom-right, with row 0 the top of the picture.
fn quadrants(px: &[u8], w: i32, h: i32) -> Vec<[u8; 4]> {
    [
        (w / 4, h / 4),
        (3 * w / 4, h / 4),
        (w / 4, 3 * h / 4),
        (3 * w / 4, 3 * h / 4),
    ]
    .iter()
    .map(|&(x, y)| pixel(px, w, x, y))
    .collect()
}

/// The quad file: red, green, blue, white, each within a tolerance that
/// covers limited-range YUV 4:2:0 and HEVC at a low quantiser.
fn quad_ok(s: &[[u8; 4]]) -> bool {
    let want = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    s.iter()
        .zip(want)
        .all(|(p, w)| (0..3).all(|c| (p[c] as i32 - w[c]).abs() <= 12))
}

struct Wake {
    m: Mutex<bool>,
    cv: Condvar,
}

unsafe extern "C" fn on_update(ctx: Ptr) {
    let w = unsafe { &*(ctx as *const Wake) };
    *w.m.lock().unwrap() = true;
    w.cv.notify_one();
}

unsafe extern "C" fn get_proc(_: Ptr, name: *const c_char) -> Ptr {
    unsafe { eglGetProcAddress(name) }
}

fn mpv_set(h: Ptr, k: &str, v: &str) -> Result<(), String> {
    let (k2, v2) = (CString::new(k).unwrap(), CString::new(v).unwrap());
    let r = unsafe { mpv_set_option_string(h, k2.as_ptr(), v2.as_ptr()) };
    if r < 0 {
        return Err(format!("option {k}={v}: {}", mpv_err(r)));
    }
    Ok(())
}

fn mpv_get(h: Ptr, k: &str) -> String {
    let k = CString::new(k).unwrap();
    unsafe {
        let p = mpv_get_property_string(h, k.as_ptr());
        let s = cstr(p);
        if !p.is_null() {
            mpv_free(p as Ptr);
        }
        s
    }
}

#[derive(Default)]
struct Stats(Vec<f64>);

impl Stats {
    fn summary(&self) -> Value {
        if self.0.is_empty() {
            return json!(null);
        }
        let mut v = self.0.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        json!({
            "n": v.len(),
            "min": round(v[0]), "median": round(q(0.5)), "p95": round(q(0.95)),
            "p99": round(q(0.99)), "max": round(v[v.len() - 1]),
        })
    }
}

fn round(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn render(args: &[String]) -> Result<(), String> {
    let node = arg(args, "--node").ok_or("--node")?.to_owned();
    let file = arg(args, "--file").ok_or("--file")?.to_owned();
    let hwdec = arg(args, "--hwdec").unwrap_or("no").to_owned();
    let alloc = arg(args, "--alloc").unwrap_or("export").to_owned();
    let ifmt = match arg(args, "--format").unwrap_or("rgba8") {
        "rgb10a2" => GL_RGB10_A2,
        _ => GL_RGBA8,
    };
    let pool_n: usize = arg(args, "--pool")
        .unwrap_or("3")
        .parse()
        .map_err(|_| "--pool")?;
    let max_frames: u64 = arg(args, "--frames")
        .map(|s| s.parse().unwrap())
        .unwrap_or(u64::MAX);
    let verify_at: u64 = arg(args, "--verify-at")
        .unwrap_or("30")
        .parse()
        .map_err(|_| "--verify-at")?;
    let import_node = arg(args, "--import-node").unwrap_or(&node).to_owned();
    let quad = flag(args, "--quad");
    let untimed = flag(args, "--untimed");
    let gl_timer = flag(args, "--gl-timer");
    let flip_y: c_int = if flag(args, "--flip-y") { 1 } else { 0 };

    let (w, h) = (3840, 2160);
    let t_setup = Instant::now();
    let g = Gpu::open(&node)?;
    let mut out = json!({
        "node": node, "hwdec_requested": hwdec, "alloc": alloc, "untimed": untimed,
        "egl_vendor": g.egl_vendor, "gl_renderer": g.gl_renderer, "gl_version": g.gl_version,
    });

    let render_fd = rustix::fs::open(
        node.as_str(),
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| format!("open {node}: {e}"))?;
    let gbm = if alloc.starts_with("gbm") {
        let d = unsafe { gbm_create_device(render_fd.as_raw_fd()) };
        if d.is_null() {
            return Err("gbm_create_device failed".into());
        }
        out["gbm_backend"] = json!(unsafe { cstr(gbm_device_get_backend_name(d)) });
        d
    } else {
        null_mut()
    };

    let mut targets = Vec::new();
    for _ in 0..pool_n {
        targets.push(make_target(&g, w, h, &alloc, ifmt, gbm)?);
    }
    let t0 = &targets[0];
    out["dmabuf"] = json!({
        "fourcc": fourcc_str(t0.fourcc), "modifier": format!("{:#018x}", t0.modifier),
        "planes": t0.planes.iter().map(|p| json!({"stride": p.stride, "offset": p.offset})).collect::<Vec<_>>(),
        "fd_size": t0.size, "stride_x_height": t0.planes[0].stride as u64 * h as u64,
        "fd_kind": fd_kind(t0.planes[0].fd.as_raw_fd()),
    });

    // The importer: another process, started now so its setup is not timed.
    let importer = if verify_at > 0 && flag(args, "--peer-stdin") {
        // S5c: the importer was started outside the sandbox; fd 0 is ours.
        let sock = unsafe { UnixStream::from_raw_fd(0) };
        Some((sock, None))
    } else if verify_at > 0 {
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["import", "--node", &import_node])
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .spawn()
            .map_err(|e| e.to_string())?;
        Some((ours, Some(child)))
    } else {
        None
    };

    // mpv: the same core options a helper would set; vo=libmpv is the
    // render API's own output.
    let mpv = unsafe { mpv_create() };
    if mpv.is_null() {
        return Err("mpv_create failed".into());
    }
    for (k, v) in [
        ("vo", "libmpv"),
        ("ao", "null"),
        ("hwdec", hwdec.as_str()),
        ("keep-open", "yes"),
        ("untimed", if untimed { "yes" } else { "no" }),
    ] {
        mpv_set(mpv, k, v)?;
    }
    for (i, a) in args.iter().enumerate() {
        if a == "--opt" {
            let (k, v) = args[i + 1].split_once('=').ok_or("--opt k=v")?;
            mpv_set(mpv, k, v)?;
        }
    }
    let r = unsafe { mpv_initialize(mpv) };
    if r < 0 {
        return Err(format!("mpv_initialize: {}", mpv_err(r)));
    }
    let log_level = CString::new(arg(args, "--log").unwrap_or("info")).unwrap();
    unsafe { mpv_request_log_messages(mpv, log_level.as_ptr()) };

    let mut init = MpvOpenglInitParams {
        get_proc_address: get_proc,
        get_proc_address_ctx: null_mut(),
    };
    let mut drm = MpvOpenglDrmParamsV2 {
        fd: -1,
        crtc_id: 0,
        connector_id: 0,
        atomic_request_ptr: null_mut(),
        render_fd: render_fd.as_raw_fd(),
    };
    let mut params = vec![
        MpvRenderParam {
            kind: MPV_RENDER_PARAM_API_TYPE,
            data: c"opengl".as_ptr() as Ptr,
        },
        MpvRenderParam {
            kind: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
            data: &mut init as *mut _ as Ptr,
        },
    ];
    if !flag(args, "--no-drm-param") {
        params.push(MpvRenderParam {
            kind: MPV_RENDER_PARAM_DRM_DISPLAY_V2,
            data: &mut drm as *mut _ as Ptr,
        });
    }
    params.push(MpvRenderParam {
        kind: MPV_RENDER_PARAM_INVALID,
        data: null_mut(),
    });
    let mut rc: Ptr = null_mut();
    let r = unsafe { mpv_render_context_create(&mut rc, mpv, params.as_mut_ptr()) };
    if r < 0 {
        return Err(format!("mpv_render_context_create: {}", mpv_err(r)));
    }
    let wake = Arc::new(Wake {
        m: Mutex::new(false),
        cv: Condvar::new(),
    });
    unsafe {
        mpv_render_context_set_update_callback(rc, Some(on_update), Arc::as_ptr(&wake) as Ptr)
    };
    out["setup_ms"] = json!(round(ms(t_setup.elapsed())));

    let cfile = CString::new(file.as_str()).unwrap();
    let cmd = [c"loadfile".as_ptr(), cfile.as_ptr(), std::ptr::null()];
    unsafe { mpv_command(mpv, cmd.as_ptr()) };

    let mut qs = [0u32; 1];
    unsafe { (g.gl.gen_queries)(1, qs.as_mut_ptr()) };
    let (mut cpu, mut gpu, mut fence_wait, mut total, mut interval) = (
        Stats::default(),
        Stats::default(),
        Stats::default(),
        Stats::default(),
        Stats::default(),
    );
    let mut frames = 0u64;
    let mut first: Option<Instant> = None;
    let mut last: Option<Instant> = None;
    let mut warnings: Vec<String> = Vec::new();
    let mut fence_kind = String::new();
    let mut long_gaps: Vec<Value> = Vec::new();
    let mut fence_pending_at_dup = 0u64;
    let mut done = false;
    let mut end_error = None;
    let t_load = Instant::now();
    let mut first_frame_ms = None;

    while !done {
        loop {
            let ev = unsafe { &*mpv_wait_event(mpv, 0.0) };
            match ev.event_id {
                MPV_EVENT_NONE => break,
                MPV_EVENT_LOG_MESSAGE => {
                    let m = unsafe { &*(ev.data as *const MpvEventLogMessage) };
                    let (pre, lvl, txt) = unsafe { (cstr(m.prefix), cstr(m.level), cstr(m.text)) };
                    let line = format!("[{pre}] {lvl}: {}", txt.trim_end());
                    let keep = matches!(lvl.as_str(), "fatal" | "error" | "warn")
                        || pre.contains("hwdec")
                        || [
                            "hardware", "vaapi", "VA", "libva", "cuda", "interop", "fail", "hwdec",
                        ]
                        .iter()
                        .any(|k| txt.contains(k));
                    if keep {
                        if warnings.len() < 80 {
                            warnings.push(line);
                        }
                    }
                }
                MPV_EVENT_END_FILE => {
                    end_error = Some(ev.error);
                    done = true;
                }
                MPV_EVENT_SHUTDOWN => done = true,
                _ => {}
            }
        }
        if done {
            break;
        }
        {
            let mut f = wake.m.lock().unwrap();
            if !*f {
                f = wake
                    .cv
                    .wait_timeout(f, Duration::from_millis(20))
                    .unwrap()
                    .0;
            }
            *f = false;
        }
        let flags = unsafe { mpv_render_context_update(rc) };
        if flags & MPV_RENDER_UPDATE_FRAME == 0 {
            if mpv_get(mpv, "eof-reached") == "yes" {
                break;
            }
            continue;
        }
        let t = &targets[(frames as usize) % pool_n];
        let mut fbo = MpvOpenglFbo {
            fbo: t.fbo as c_int,
            w,
            h,
            internal_format: ifmt as c_int,
        };
        // FLIP_Y=0 (the default) leaves row 0 of the buffer at the top of
        // the picture, as Wayland expects; 1 is for GL's default
        // framebuffer and puts the bottom row first (checked with --quad).
        let mut flip: c_int = flip_y;
        let mut block: c_int = 0;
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
        let ts = Instant::now();
        if let Some(l) = last {
            interval.0.push(ms(ts - l));
            if ms(ts - l) > 25.0 && long_gaps.len() < 20 {
                long_gaps.push(json!([frames, round(ms(ts - l))]));
            }
        }
        last = Some(ts);
        first.get_or_insert(ts);
        // Off by default: mpv runs its own GL_TIME_ELAPSED queries inside
        // render(), and nesting them is GL_INVALID_OPERATION (seen as
        // "after creating texture: OpenGL error" in mpv's log). The fence
        // signal time bounds the GPU time instead.
        if gl_timer {
            unsafe { (g.gl.begin_query)(GL_TIME_ELAPSED, qs[0]) };
        }
        let r = unsafe { mpv_render_context_render(rc, rp.as_mut_ptr()) };
        if gl_timer {
            unsafe { (g.gl.end_query)(GL_TIME_ELAPSED) };
        }
        let t_rendered = Instant::now();
        if r < 0 {
            return Err(format!("render: {}", mpv_err(r)));
        }
        // The producer-side fence: a sync_file that signals when the GPU
        // has finished this frame.
        let fattr = [
            EGL_SYNC_NATIVE_FENCE_FD_ANDROID,
            EGL_NO_NATIVE_FENCE_FD_ANDROID,
            EGL_NONE,
        ];
        let sync =
            unsafe { (g.egl.create_sync)(g.dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, fattr.as_ptr()) };
        if sync.is_null() {
            return Err(format!("eglCreateSyncKHR(native fence): {:#x}", unsafe {
                eglGetError()
            }));
        }
        unsafe { (g.gl.flush)() };
        let fence_fd = unsafe { (g.egl.dup_native_fence)(g.dpy, sync) };
        if fence_fd < 0 {
            return Err(format!("eglDupNativeFenceFDANDROID: {:#x}", unsafe {
                eglGetError()
            }));
        }
        let fence = unsafe { OwnedFd::from_raw_fd(fence_fd) };
        if fence_kind.is_empty() {
            fence_kind = fd_kind(fence_fd);
        }
        // Not yet signalled right after the flush: the fence is real.
        {
            let mut pf = [PollFd::new(&fence, PollFlags::IN)];
            let zero = rustix::event::Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if poll(&mut pf, Some(&zero)).unwrap_or(0) == 0 {
                fence_pending_at_dup += 1;
            }
        }
        frames += 1;
        let mut verify = None;
        if frames == verify_at {
            if let Some((sock, _)) = &importer {
                verify = Some(send_frame(sock, t, w, h, &fence)?);
            }
        }
        let tw = Instant::now();
        let mut pf = [PollFd::new(&fence, PollFlags::IN)];
        poll(&mut pf, None).map_err(|e| e.to_string())?;
        let t_signalled = Instant::now();
        let mut gpu_ns = 0u64;
        unsafe {
            if gl_timer {
                (g.gl.get_query_object_ui64v)(qs[0], GL_QUERY_RESULT, &mut gpu_ns);
            }
            (g.egl.destroy_sync)(g.dpy, sync);
            mpv_render_context_report_swap(rc);
        }
        cpu.0.push(ms(t_rendered - ts));
        if gl_timer {
            gpu.0.push(gpu_ns as f64 / 1e6);
        }
        fence_wait.0.push(ms(t_signalled - tw));
        total.0.push(ms(t_signalled - ts));
        if first_frame_ms.is_none() {
            first_frame_ms = Some(round(ms(t_signalled - t_load)));
            out["hwdec_current"] = json!(mpv_get(mpv, "hwdec-current"));
            out["hwdec_interop"] = json!(mpv_get(mpv, "hwdec-interop"));
            out["current_ao"] = json!(mpv_get(mpv, "current-ao"));
            out["audio_codec"] = json!(mpv_get(mpv, "audio-codec-name"));
            out["video_params"] = json!({
                "pixelformat": mpv_get(mpv, "video-params/pixelformat"),
                "hw_pixelformat": mpv_get(mpv, "video-params/hw-pixelformat"),
                "w": mpv_get(mpv, "video-params/w"), "h": mpv_get(mpv, "video-params/h"),
                "fps": mpv_get(mpv, "container-fps"),
            });
        }
        if frames == 60 {
            // Read again once playback is steady: hwdec may fall back late.
            out["hwdec_current_at_60"] = json!(mpv_get(mpv, "hwdec-current"));
        }
        if let Some(()) = verify {
            let (sock, _) = importer.as_ref().unwrap();
            let reply = read_reply(sock)?;
            unsafe { (g.gl.bind_framebuffer)(GL_FRAMEBUFFER, t.fbo) };
            let px = g.read_rgba(w, h);
            let ours = fnv(&px);
            let samples = quadrants(&px, w, h);
            let theirs = reply["hash"].as_u64();
            out["verify"] = json!({
                "frame": frames,
                "importer_node": import_node,
                "importer": reply,
                "producer_hash": ours,
                "hash_equal": theirs == Some(ours),
                "producer_quadrants": samples,
                "quad_colours_ok": if quad { json!(quad_ok(&samples)) } else { json!(null) },
                "not_blank": px.chunks(4).any(|p| p != &px[0..4]),
            });
        }
        if frames >= max_frames {
            break;
        }
    }
    let wall = match (first, last) {
        (Some(a), Some(b)) if frames > 1 => ms(b - a) / 1000.0,
        _ => 0.0,
    };
    out["frames"] = json!(frames);
    out["gaps_over_25ms_frame_ms"] = json!(long_gaps);
    out["first_frame_ms"] = json!(first_frame_ms);
    out["fps"] = json!(if wall > 0.0 {
        round((frames - 1) as f64 / wall)
    } else {
        0.0
    });
    out["frame_drop_count"] = json!(mpv_get(mpv, "frame-drop-count"));
    out["decoder_frame_drop_count"] = json!(mpv_get(mpv, "decoder-frame-drop-count"));
    out["end_file_error"] = json!(end_error.map(mpv_err));
    out["ms"] = json!({
        "render_call_cpu": cpu.summary(), "gpu_timer": gpu.summary(),
        "fence_wait": fence_wait.summary(), "render_to_signal": total.summary(),
        "interval": interval.summary(),
    });
    out["fence"] = json!({
        "fd_kind": fence_kind, "pending_right_after_flush": fence_pending_at_dup, "of": frames,
    });
    out["mpv_log"] = json!(warnings);
    if let Some(file) = arg(args, "--probes") {
        // While mpv, its threads and the EGL context are still alive.
        out["probes"] = probes::run(file)?;
    }

    // Teardown order: render context, mpv, then GL objects and EGL.
    unsafe {
        mpv_render_context_free(rc);
        mpv_terminate_destroy(mpv);
        for t in &targets {
            (g.gl.delete_framebuffers)(1, &t.fbo);
            (g.gl.delete_textures)(1, &t.tex);
            (g.egl.destroy_image)(g.dpy, t.image);
            if !t.bo.is_null() {
                gbm_bo_destroy(t.bo);
            }
        }
        if !gbm.is_null() {
            gbm_device_destroy(gbm);
        }
    }
    if let Some((sock, child)) = importer {
        drop(sock);
        if let Some(mut child) = child {
            let _ = child.wait();
        }
    }
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    Ok(())
}

/// Sends one render target and the frame's fence to the importer: a JSON
/// line with the layout, and the plane fds plus the fence over SCM_RIGHTS.
fn send_frame(
    sock: &UnixStream,
    t: &Target,
    w: i32,
    h: i32,
    fence: &OwnedFd,
) -> Result<(), String> {
    let msg = json!({
        "w": w, "h": h, "fourcc": t.fourcc, "modifier": t.modifier,
        "planes": t.planes.iter().map(|p| json!({"stride": p.stride, "offset": p.offset})).collect::<Vec<_>>(),
    });
    let line = format!("{msg}\n");
    let mut fds: Vec<_> = t.planes.iter().map(|p| p.fd.as_fd()).collect();
    fds.push(fence.as_fd());
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(5))];
    let mut cmsg = SendAncillaryBuffer::new(&mut space);
    if !cmsg.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err("cmsg too small".into());
    }
    sendmsg(
        sock,
        &[IoSlice::new(line.as_bytes())],
        &mut cmsg,
        SendFlags::empty(),
    )
    .map_err(|e| format!("sendmsg: {e}"))?;
    Ok(())
}

fn read_reply(sock: &UnixStream) -> Result<Value, String> {
    let mut line = String::new();
    BufReader::new(sock)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("importer reply {line:?}: {e}"))
}

/// The importing side: a fresh process and EGL display that only gets fds.
fn import(args: &[String]) -> Result<(), String> {
    let node = arg(args, "--node").ok_or("--node")?;
    // fd 0 is the socket from `render`.
    let sock = unsafe { UnixStream::from_raw_fd(0) };
    let reply = match import_one(node, &sock) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    };
    // S5c reads the importer's own view from its standard output.
    println!("{reply}");
    (&sock)
        .write_all(format!("{reply}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    // Wait for the producer to close the socket.
    let mut s = String::new();
    let _ = BufReader::new(&sock).read_line(&mut s);
    Ok(())
}

fn import_one(node: &str, sock: &UnixStream) -> Result<Value, String> {
    let g = Gpu::open(node)?;
    let mut buf = vec![0u8; 4096];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(5))];
    let mut cmsg = RecvAncillaryBuffer::new(&mut space);
    let n = recvmsg(
        sock,
        &mut [IoSliceMut::new(&mut buf)],
        &mut cmsg,
        RecvFlags::CMSG_CLOEXEC,
    )
    .map_err(|e| format!("recvmsg: {e}"))?
    .bytes;
    let mut fds: Vec<OwnedFd> = Vec::new();
    for m in cmsg.drain() {
        if let RecvAncillaryMessage::ScmRights(r) = m {
            fds.extend(r);
        }
    }
    let msg: Value = serde_json::from_slice(&buf[..n]).map_err(|e| e.to_string())?;
    let (w, h) = (
        msg["w"].as_i64().unwrap() as i32,
        msg["h"].as_i64().unwrap() as i32,
    );
    let fourcc = msg["fourcc"].as_u64().unwrap() as u32;
    let modifier = msg["modifier"].as_u64().unwrap();
    let layout = msg["planes"].as_array().unwrap();
    if fds.len() != layout.len() + 1 {
        return Err(format!(
            "got {} fds for {} planes + fence",
            fds.len(),
            layout.len()
        ));
    }
    let fence = fds.pop().unwrap();
    let fence_kind = fd_kind(fence.as_raw_fd());
    let planes: Vec<Plane> = fds
        .into_iter()
        .zip(layout)
        .map(|(fd, l)| Plane {
            fd,
            stride: l["stride"].as_u64().unwrap() as u32,
            offset: l["offset"].as_u64().unwrap() as u32,
        })
        .collect();
    let size = rustix::fs::seek(&planes[0].fd, rustix::fs::SeekFrom::End(0)).ok();
    let mods = g.import_modifiers(fourcc);
    let listed = mods.iter().find(|(m, _)| *m == modifier);
    // Wait on the producer's fence before reading: the cross-process sync.
    let tw = Instant::now();
    let mut pf = [PollFd::new(&fence, PollFlags::IN)];
    let ready = poll(
        &mut pf,
        Some(&rustix::event::Timespec {
            tv_sec: 2,
            tv_nsec: 0,
        }),
    )
    .map_err(|e| e.to_string())?;
    let fence_wait_ms = round(ms(tw.elapsed()));
    let image = import_image(&g, w, h, fourcc, modifier, &planes)?;
    unsafe {
        let gl = &g.gl;
        let mut tex = 0;
        (gl.gen_textures)(1, &mut tex);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (g.egl.image_target_texture)(GL_TEXTURE_2D, image);
        let e = (gl.get_error)();
        if e != 0 {
            return Err(format!("glEGLImageTargetTexture2DOES: GL error {e:#x}"));
        }
        let mut fbo = 0;
        (gl.gen_framebuffers)(1, &mut fbo);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        let st = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
        if st != GL_FRAMEBUFFER_COMPLETE {
            return Err(format!("import FBO incomplete: {st:#x}"));
        }
    }
    let t = Instant::now();
    let px = g.read_rgba(w, h);
    let read_ms = round(ms(t.elapsed()));
    Ok(json!({
        "ok": true,
        "gl_renderer": g.gl_renderer,
        "fd_size": size,
        "fence_kind": fence_kind,
        "fence_ready": ready == 1,
        "fence_wait_ms": fence_wait_ms,
        "modifier_listed": listed.is_some(),
        "external_only": listed.map(|l| l.1),
        "hash": fnv(&px),
        "quadrants": quadrants(&px, w, h),
        "readback_ms": read_ms,
    }))
}
