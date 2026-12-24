// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! libmpv's OpenGL render API on an EGL [`Context`].
//!
//! - **Update callback.** mpv calls it from its own threads, and nothing
//!   may be done in it but signal the render thread (`render.h`). It
//!   writes to an eventfd ([`UpdateSignal`]), so the helper can `poll` the
//!   signal together with its frame socket. The fd number itself is the
//!   callback's context pointer: nothing is dereferenced in the callback,
//!   and the eventfd is closed only after `mpv_render_context_free`, after
//!   which mpv calls back no more.
//!   Rejected: a mutex and condition variable as in S5a; a thread waiting
//!   on a condvar cannot also wait on a socket.
//! - **Advanced control** ([`RenderParams::advanced_control`],
//!   `MPV_RENDER_PARAM_ADVANCED_CONTROL`): direct rendering and GPU
//!   screenshots, recommended by `render.h`. It commits the caller to the
//!   threading rules there: the render thread calls only `mpv_render_*`
//!   and must never wait for the core (no [`crate::Mpv::get_property`] on
//!   that thread, no lock shared with a thread that does), and
//!   [`RenderContext::update`] must follow each signal. Breaking them
//!   deadlocks, it is not memory-unsafe.
//! - **Orientation.** `MPV_RENDER_PARAM_FLIP_Y` is always 0: row 0 of the
//!   buffer is the top of the picture, as Wayland expects (S5a finding 5).
//! - **Timing.** [`RenderOptions::block_for_target_time`] off lets the
//!   caller pace frames itself with [`FrameInfo::target_time_ns`].
//!
//! The render context is `!Send` (it holds the EGL context's `Rc`): all
//! `mpv_render_*` calls happen on the thread whose GL context mpv uses,
//! one at a time, which `render.h` requires.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_int};
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec};

use super::egl::{Context, ContextInner};
use super::mpv::{Core, Handle, mpv_error};
use super::sys::{self, Ptr};
use super::target::RenderTarget;
use crate::Error;

/// Becomes readable when mpv asks for [`RenderContext::update`].
#[derive(Debug)]
pub struct UpdateSignal {
    fd: OwnedFd,
}

impl UpdateSignal {
    fn new() -> Result<Self, Error> {
        let fd = rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(|e| Error::Os {
                call: "eventfd",
                source: e.into(),
            })?;
        Ok(Self { fd })
    }

    /// Waits until mpv signalled, at most `timeout` (`None`: forever), and
    /// clears the signal. `true` if it had signalled.
    ///
    /// # Errors
    /// `poll` fails.
    pub fn wait(&self, timeout: Option<Duration>) -> Result<bool, Error> {
        let ts = timeout.map(|t| Timespec {
            tv_sec: t.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: t.subsec_nanos().into(),
        });
        let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
        let n = rustix::event::poll(&mut fds, ts.as_ref()).map_err(|e| Error::Os {
            call: "poll",
            source: e.into(),
        })?;
        if n == 0 {
            return Ok(false);
        }
        self.clear();
        Ok(true)
    }

    /// Clears the signal without waiting (after a `poll` of its own).
    pub fn clear(&self) {
        let mut buf = [0u8; 8];
        // Non-blocking: an eventfd with no signal is EAGAIN, which is fine.
        let _ = rustix::io::read(&self.fd, &mut buf);
    }
}

impl AsFd for UpdateSignal {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// The update callback: one write to the eventfd whose number is `ctx`.
unsafe extern "C" fn on_update(ctx: Ptr) {
    let fd = RawFd::try_from(ctx as usize).unwrap_or(-1);
    if fd < 0 {
        return;
    }
    // SAFETY: the fd is the UpdateSignal's eventfd, which the render
    // context keeps open until after mpv_render_context_free, the last
    // point mpv can call this.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    // A full counter (EAGAIN) still leaves it readable; nothing to do.
    let _ = rustix::io::write(fd, &1u64.to_ne_bytes());
}

/// mpv's `get_proc_address`: EGL's, for GL entry points.
unsafe extern "C" fn get_proc_address(_ctx: Ptr, name: *const c_char) -> Ptr {
    // SAFETY: mpv passes a NUL-terminated name.
    unsafe { sys::eglGetProcAddress(name) }
}

/// How the render context is made.
#[derive(Debug, Default)]
pub struct RenderParams {
    /// `MPV_RENDER_PARAM_ADVANCED_CONTROL` (see the module docs).
    pub advanced_control: bool,
    /// An open render node for `MPV_RENDER_PARAM_DRM_DISPLAY_V2`: VA-API
    /// interop needs it (Intel), NVDEC does not. Kept open as long as the
    /// render context.
    pub drm_render_fd: Option<OwnedFd>,
}

/// How one frame is rendered.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderOptions {
    /// `MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME`: let mpv sleep until the
    /// frame's display time. Off, the caller paces.
    pub block_for_target_time: bool,
}

/// What [`RenderContext::update`] asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateFlags {
    /// `MPV_RENDER_UPDATE_FRAME`: render a frame now.
    pub frame: bool,
}

/// The next frame, from `MPV_RENDER_PARAM_NEXT_FRAME_INFO`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    /// Display time in nanoseconds of `mpv_get_time_ns`
    /// ([`Core::clock_ns`](crate::Core::clock_ns)), if mpv set one.
    ///
    /// `render.h` documents `target_time` in `mpv_get_time_us` units,
    /// but mpv 0.42 fills it with the frame's pts in `mp_time_ns` units
    /// (`vo_libmpv.c`: `info->target_time = frame->pts`): nanoseconds.
    /// Spike S5e measured it (read as microseconds, the target was ~1000x
    /// too far); the GPU tests that play a file (`gpu_tests.rs`,
    /// `play_and_read_back`) pin it against [`Core::clock_ns`](crate::Core::clock_ns).
    pub target_time_ns: Option<i64>,
    /// A redraw, not a new frame.
    pub redraw: bool,
}

/// An `mpv_render_context` for OpenGL.
pub struct RenderContext {
    rc: Ptr,
    ctx: Rc<ContextInner>,
    /// Dropped only after `rc` is freed (see Drop): the core must
    /// outlive the render context, the eventfd the callback writes to
    /// must stay open while mpv can call it, and so must the render node
    /// mpv's VA-API display uses.
    mpv: ManuallyDrop<Arc<Handle>>,
    signal: ManuallyDrop<UpdateSignal>,
    drm_fd: ManuallyDrop<Option<OwnedFd>>,
}

impl std::fmt::Debug for RenderContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderContext").finish_non_exhaustive()
    }
}

impl RenderContext {
    /// Creates the render context for `mpv` on `context` and sets its
    /// update callback at once (advanced control needs it set "soon
    /// enough").
    ///
    /// # Errors
    /// The context cannot be made current, or mpv refuses (an OpenGL it
    /// does not support, or a second render context on one core).
    pub fn new(mpv: &Core, context: &Context, params: RenderParams) -> Result<Self, Error> {
        context.make_current()?;
        let signal = UpdateSignal::new()?;
        let mut init = sys::mpv_opengl_init_params {
            get_proc_address: Some(get_proc_address),
            get_proc_address_ctx: null_mut(),
        };
        let mut advanced: c_int = params.advanced_control.into();
        let mut drm = sys::mpv_opengl_drm_params_v2 {
            fd: -1,
            crtc_id: 0,
            connector_id: 0,
            atomic_request_ptr: null_mut(),
            render_fd: params.drm_render_fd.as_ref().map_or(-1, AsRawFd::as_raw_fd),
        };
        let mut list = vec![
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_API_TYPE,
                data: c"opengl".as_ptr().cast_mut().cast(),
            },
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&raw mut init).cast(),
            },
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_ADVANCED_CONTROL,
                data: (&raw mut advanced).cast(),
            },
        ];
        if params.drm_render_fd.is_some() {
            list.push(sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_DRM_DISPLAY_V2,
                data: (&raw mut drm).cast(),
            });
        }
        list.push(sys::mpv_render_param {
            kind: sys::MPV_RENDER_PARAM_INVALID,
            data: null_mut(),
        });
        let mut rc: Ptr = null_mut();
        // SAFETY: the GL context mpv will use is current; the parameter
        // list is terminated and every pointer in it lives for the call
        // (mpv copies what it keeps; the render fd is kept open by self).
        let r =
            unsafe { sys::mpv_render_context_create(&raw mut rc, mpv.handle.0, list.as_mut_ptr()) };
        if r < 0 {
            return Err(mpv_error("mpv_render_context_create", r));
        }
        let fd_as_ptr = usize::try_from(signal.fd.as_raw_fd()).unwrap_or(0) as Ptr;
        // SAFETY: rc is live; on_update only writes to that fd, which
        // outlives rc (see Drop).
        unsafe { sys::mpv_render_context_set_update_callback(rc, Some(on_update), fd_as_ptr) };
        Ok(Self {
            rc,
            ctx: Rc::clone(&context.inner),
            mpv: ManuallyDrop::new(Arc::clone(&mpv.handle)),
            signal: ManuallyDrop::new(signal),
            drm_fd: ManuallyDrop::new(params.drm_render_fd),
        })
    }

    /// Readable when [`RenderContext::update`] is due.
    #[must_use]
    pub fn signal(&self) -> &UpdateSignal {
        &self.signal
    }

    /// `mpv_render_context_update`: what to do after a signal.
    ///
    /// # Errors
    /// The GL context cannot be made current.
    pub fn update(&mut self) -> Result<UpdateFlags, Error> {
        self.ctx.make_current()?;
        // SAFETY: a live render context with its GL context current, on
        // the one thread that may use it.
        let flags = unsafe { sys::mpv_render_context_update(self.rc) };
        Ok(UpdateFlags {
            frame: flags & sys::MPV_RENDER_UPDATE_FRAME != 0,
        })
    }

    /// The frame the next render will draw, if one is queued.
    ///
    /// # Errors
    /// The GL context cannot be made current.
    pub fn next_frame_info(&mut self) -> Result<Option<FrameInfo>, Error> {
        self.ctx.make_current()?;
        let mut info = sys::mpv_render_frame_info {
            flags: 0,
            target_time: 0,
        };
        let param = sys::mpv_render_param {
            kind: sys::MPV_RENDER_PARAM_NEXT_FRAME_INFO,
            data: (&raw mut info).cast(),
        };
        // SAFETY: NEXT_FRAME_INFO writes an mpv_render_frame_info.
        let r = unsafe { sys::mpv_render_context_get_info(self.rc, param) };
        if r < 0 || info.flags & sys::MPV_RENDER_FRAME_INFO_PRESENT == 0 {
            return Ok(None);
        }
        Ok(Some(FrameInfo {
            target_time_ns: (info.target_time != 0).then_some(info.target_time),
            redraw: info.flags & sys::MPV_RENDER_FRAME_INFO_REDRAW != 0,
        }))
    }

    /// Renders the current frame into `target`.
    ///
    /// # Errors
    /// The target is from another GL context, or mpv fails.
    pub fn render(&mut self, target: &RenderTarget, options: RenderOptions) -> Result<(), Error> {
        if !Rc::ptr_eq(&self.ctx, &target.ctx) {
            return Err(Error::Buffer("a render target of another GL context"));
        }
        self.ctx.make_current()?;
        let layout = target.layout();
        let mut fbo = sys::mpv_opengl_fbo {
            fbo: c_int::try_from(target.framebuffer())
                .map_err(|_| Error::Buffer("a framebuffer name over i32"))?,
            w: c_int::try_from(layout.width).map_err(|_| Error::Buffer("a width over i32"))?,
            h: c_int::try_from(layout.height).map_err(|_| Error::Buffer("a height over i32"))?,
            internal_format: c_int::try_from(target.internal_format()).unwrap_or(0),
        };
        let mut flip: c_int = 0;
        let mut block: c_int = options.block_for_target_time.into();
        let mut list = [
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&raw mut fbo).cast(),
            },
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_FLIP_Y,
                data: (&raw mut flip).cast(),
            },
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&raw mut block).cast(),
            },
            sys::mpv_render_param {
                kind: sys::MPV_RENDER_PARAM_INVALID,
                data: null_mut(),
            },
        ];
        // SAFETY: the GL context is current and the framebuffer belongs to
        // it (checked above); the list is terminated and lives for the call.
        let r = unsafe { sys::mpv_render_context_render(self.rc, list.as_mut_ptr()) };
        if r < 0 {
            return Err(mpv_error("mpv_render_context_render", r));
        }
        Ok(())
    }

    /// Tells mpv the frame was shown (`mpv_render_context_report_swap`),
    /// for its timing: when the consumer presented it, or at once.
    pub fn report_swap(&mut self) {
        // SAFETY: a live render context on its thread; touches no GL.
        unsafe { sys::mpv_render_context_report_swap(self.rc) };
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // mpv_render_context_free uses GL: make the context current. If
        // that fails, the render context, the core and the fds are all
        // leaked: destroying the core under a live render context, or
        // closing an fd mpv may still use, would be worse.
        if let Err(e) = self.ctx.make_current() {
            tracing::warn!("leaking the mpv render context and core: {e}");
            return;
        }
        // SAFETY: the GL context is current; after this mpv calls the
        // update callback no more.
        unsafe { sys::mpv_render_context_free(self.rc) };
        // SAFETY: each is dropped once, here, and never used again.
        unsafe {
            ManuallyDrop::drop(&mut self.signal);
            ManuallyDrop::drop(&mut self.drm_fd);
            ManuallyDrop::drop(&mut self.mpv);
        }
    }
}
