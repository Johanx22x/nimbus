// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Option (b)'s cost: Teno copies every frame the helper sends into a
//! buffer only Teno holds, so the helper can never fence what the
//! compositor samples.
//!
//! In one process, on the given render node: a "helper" buffer
//! (exported dmabuf, as the helper makes them), imported back through
//! EGL as Teno would import it, and a "Teno" buffer (another exported
//! dmabuf, what Teno would attach). Each iteration blits the whole
//! frame with `glBlitFramebuffer`, makes a native fence and waits on it,
//! with a GL timer query around the blit. Then the same with a hostile
//! write fence on the source, to see whether the copy waits on the
//! source's implicit fence (`DMA_BUF_IOCTL_IMPORT_SYNC_FILE`).
//!
//! `s5b-helper --copy-bench --node N --size WxH [--iters 300]`; prints
//! JSON. No socket, no window, no compositor.

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use serde_json::{Value, json};

use crate::ffi::*;
use crate::gpu::Gpu;
use crate::hostile_fence::HostileFence;
use crate::{Target, import_write_fence, make_target};

const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_NEAREST_U: u32 = 0x2600;
type BlitFramebuffer = unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32);

/// Imports `t`'s dmabuf as a texture with an FBO: what Teno would do with
/// each slot the helper sends.
fn import_as_fbo(g: &Gpu, t: &Target, w: i32, h: i32) -> Result<u32, String> {
    let mut a = vec![
        EGL_WIDTH,
        w,
        EGL_HEIGHT,
        h,
        EGL_LINUX_DRM_FOURCC_EXT,
        t.fourcc as i32,
    ];
    for (i, (fd, stride, offset)) in t.planes.iter().enumerate() {
        let [f, o, p] = EGL_DMA_BUF_PLANE_FD_OFFSET_PITCH[i];
        let [lo, hi] = EGL_DMA_BUF_PLANE_MODIFIER[i];
        a.extend([
            f,
            fd.as_raw_fd(),
            o,
            *offset as i32,
            p,
            *stride as i32,
            lo,
            t.modifier as u32 as i32,
            hi,
            (t.modifier >> 32) as u32 as i32,
        ]);
    }
    a.push(EGL_NONE);
    // SAFETY: GL/EGL calls on the current context; `a` outlives the call.
    unsafe {
        let img = (g.egl.create_image)(
            g.dpy,
            null_mut(),
            EGL_LINUX_DMA_BUF_EXT,
            null_mut(),
            a.as_ptr(),
        );
        if img.is_null() {
            return Err(format!("import: {:#x}", eglGetError()));
        }
        let gl = &g.gl;
        let mut tex = 0;
        (gl.gen_textures)(1, &mut tex);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (g.egl.image_target_texture)(GL_TEXTURE_2D, img);
        let mut fbo = 0;
        (gl.gen_framebuffers)(1, &mut fbo);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        if (gl.check_framebuffer_status)(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE {
            return Err("imported FBO incomplete".into());
        }
        Ok(fbo)
    }
}

/// One copy: blit, native fence, wait. Returns (CPU submit ms, wall ms
/// until the fence signalled or `limit`, GPU ms from the timer query,
/// signalled?).
fn copy_once(
    g: &Gpu,
    blit: BlitFramebuffer,
    src: u32,
    dst: u32,
    w: i32,
    h: i32,
    q: u32,
    limit: Duration,
) -> Result<(f64, f64, Option<f64>, bool), String> {
    let t0 = Instant::now();
    // SAFETY: GL/EGL calls on the current context.
    let fence = unsafe {
        let gl = &g.gl;
        (gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, src);
        (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, dst);
        (gl.begin_query)(GL_TIME_ELAPSED, q);
        blit(0, 0, w, h, 0, 0, w, h, GL_COLOR_BUFFER_BIT, GL_NEAREST_U);
        (gl.end_query)(GL_TIME_ELAPSED);
        let attr = [
            EGL_SYNC_NATIVE_FENCE_FD_ANDROID,
            EGL_NO_NATIVE_FENCE_FD_ANDROID,
            EGL_NONE,
        ];
        let s = (g.egl.create_sync)(g.dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, attr.as_ptr());
        (gl.flush)();
        let fd = (g.egl.dup_native_fence)(g.dpy, s);
        (g.egl.destroy_sync)(g.dpy, s);
        if fd < 0 {
            return Err(format!("fence: {:#x}", eglGetError()));
        }
        OwnedFd::from_raw_fd(fd)
    };
    let submit = t0.elapsed().as_secs_f64() * 1000.0;
    let ts = rustix::event::Timespec {
        tv_sec: limit.as_secs() as i64,
        tv_nsec: limit.subsec_nanos() as i64,
    };
    let mut pf = [PollFd::new(&fence, PollFlags::IN)];
    let signalled = poll(&mut pf, Some(&ts)).unwrap_or(0) > 0;
    let wall = t0.elapsed().as_secs_f64() * 1000.0;
    let gpu = signalled.then(|| {
        let mut ns = 0u64;
        // SAFETY: the query ended above and its work has completed.
        unsafe { (g.gl.get_query_object_ui64v)(q, GL_QUERY_RESULT, &mut ns) };
        ns as f64 / 1e6
    });
    Ok((submit, wall, gpu, signalled))
}

fn summary(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| (v[((v.len() - 1) as f64 * q).round() as usize] * 1000.0).round() / 1000.0;
    json!({"n": v.len(), "p50": p(0.5), "p99": p(0.99), "max": p(1.0)})
}

pub fn run(node: &str, w: i32, h: i32, iters: usize) -> Result<(), String> {
    let g = Gpu::open(node)?;
    // SAFETY: entry point of the declared signature.
    let blit: BlitFramebuffer = unsafe { proc("glBlitFramebuffer") };
    let helper_buf = make_target(&g, w, h)?;
    let teno_buf = make_target(&g, w, h)?;
    // Something to copy that does not compress: noise. (A cleared,
    // single-colour buffer copies far faster than a real frame.)
    type TexSubImage = unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, Ptr);
    type GetAttachment = unsafe extern "C" fn(u32, u32, u32, *mut i32);
    let mut noise = vec![0u8; (w * h * 4) as usize];
    let mut x = 0x2545_f491_4f6c_dd1du64;
    for b in noise.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let n = b.len();
        b.copy_from_slice(&x.to_le_bytes()[..n]);
    }
    // SAFETY: GL calls on the current context; `noise` covers w*h RGBA.
    unsafe {
        let sub: TexSubImage = proc("glTexSubImage2D");
        let att: GetAttachment = proc("glGetFramebufferAttachmentParameteriv");
        (g.gl.bind_framebuffer)(GL_FRAMEBUFFER, helper_buf.fbo);
        let mut tex = 0;
        att(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, 0x8CD1, &mut tex);
        (g.gl.bind_texture)(GL_TEXTURE_2D, tex as u32);
        (g.gl.pixel_storei)(0x0CF5, 1); // GL_UNPACK_ALIGNMENT
        sub(
            GL_TEXTURE_2D,
            0,
            0,
            0,
            w,
            h,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            noise.as_mut_ptr().cast(),
        );
        (g.gl.finish)();
        if (g.gl.get_error)() != 0 {
            return Err("uploading the noise failed".into());
        }
    }
    let src = import_as_fbo(&g, &helper_buf, w, h)?;
    let mut q = 0;
    // SAFETY: as above.
    unsafe { (g.gl.gen_queries)(1, &mut q) };
    let (mut submit, mut wall, mut gpu) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..iters + 10 {
        let (s, wl, gp, ok) =
            copy_once(&g, blit, src, teno_buf.fbo, w, h, q, Duration::from_secs(1))?;
        if !ok {
            return Err("a plain copy did not finish within 1 s".into());
        }
        if i >= 10 {
            submit.push(s);
            wall.push(wl);
            gpu.extend(gp);
        }
    }
    // The same copy with a write fence on the source that stays pending
    // for 1 s: does the copy wait for it?
    let (mut guard, fence) = HostileFence::new()?;
    let ioc = import_write_fence(helper_buf.planes[0].0.as_fd(), fence.as_fd());
    let (s, wl, _, ok) = copy_once(
        &g,
        blit,
        src,
        teno_buf.fbo,
        w,
        h,
        q,
        Duration::from_millis(1000),
    )?;
    guard.signal();
    let fenced = json!({
        "import": ioc.map(|_| "ok".to_string()).unwrap_or_else(|e| e.to_string()),
        "submit_ms": s, "waited_ms": wl, "copy_finished_while_source_fenced": ok,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "node": node, "size": [w, h], "iters": iters,
            "fourcc": helper_buf.fourcc, "modifier": format!("{:#x}", helper_buf.modifier),
            "copy_submit_ms": summary(submit),
            "copy_submit_to_signalled_ms": summary(wall),
            "copy_gpu_ms": summary(gpu),
            "with_pending_write_fence_on_source": fenced,
        }))
        .unwrap()
    );
    std::mem::forget(guard); // see the helper: destroying it breaks EGL here
    Ok(())
}
