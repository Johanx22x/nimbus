// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A `wl_subsurface` of the GPUI window, with EGL on it, that libmpv's
//! render API draws into from its own thread.
//!
//! Threads:
//! - GPUI main thread: places the subsurface from the layout (`place`).
//! - render thread: owns the EGL context and the mpv render context; renders
//!   when mpv says a frame is due, or when the geometry changed.
//! - Wayland event thread: dispatches our own event queue (presentation
//!   feedback) on GPUI's `wl_display`.
//!
//! Geometry changes are atomic with GPUI's frame: the subsurface switches to
//! sync mode, the render thread commits a buffer at the new size (cached by
//! the compositor), and GPUI's next commit of the parent applies position,
//! size and the parent's own content together. One frame later the
//! subsurface goes back to desync mode, so video frames never wait for GPUI.

use std::{
    ffi::{c_char, c_void},
    ptr,
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use khronos_egl as egl;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry::WlRegistry,
        wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    presentation_time::client::{
        wp_presentation::{self, WpPresentation},
        wp_presentation_feedback::{self, WpPresentationFeedback},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

use crate::mpv::{self, Mpv};

/// Where the video goes, in logical pixels of the parent surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

impl Geometry {
    fn physical(&self) -> (i32, i32) {
        (
            ((self.w as f32) * self.scale).round().max(1.0) as i32,
            ((self.h as f32) * self.scale).round().max(1.0) as i32,
        )
    }
}

/// Presentation feedback, for the video subsurface and for GPUI's surface.
#[derive(Default)]
pub struct Presented {
    /// Presentation times in ns (compositor clock).
    pub times: Vec<u64>,
    pub discarded: u64,
    /// Feedbacks flagged zero-copy (direct scanout of the client buffer).
    pub zero_copy: u64,
    pub refresh_ns: u32,
}

#[derive(Default)]
pub struct Stats {
    pub video: Presented,
    pub parent: Presented,
    /// Renders done by the render thread, and how long each took.
    pub rendered: u64,
    pub render_ms: Vec<f64>,
    /// Geometry changes, how long GPUI waited for the matching video buffer,
    /// and how many waits ran out (a frame that may show a mismatch).
    pub geometry_changes: u64,
    pub sync_wait_ms: Vec<f64>,
    pub sync_timeouts: u64,
    pub clock_id: u32,
    pub errors: Vec<String>,
}

/// A request to read the rendered pixels back, to prove what mpv drew.
pub struct Probe {
    pub w: i32,
    pub h: i32,
    pub rgba: Vec<u8>,
}

#[derive(Default)]
struct Ctl {
    /// mpv's update callback fired.
    dirty: bool,
    geometry: Option<Geometry>,
    geometry_gen: u64,
    committed_gen: u64,
    probe_requested: bool,
    probe: Option<Probe>,
    quit: bool,
}

struct Shared {
    ctl: Mutex<Ctl>,
    cv: Condvar,
}

/// Owned by the GPUI view.
pub struct VideoSurface {
    conn: Connection,
    subsurface: WlSubsurface,
    shared: Arc<Shared>,
    pub stats: Arc<Mutex<Stats>>,
    presentation: Option<WpPresentation>,
    parent: WlSurface,
    qh: QueueHandle<State>,
    current: Mutex<Option<Geometry>>,
    pending_desync: Mutex<bool>,
    render_thread: Mutex<Option<JoinHandle<()>>>,
}

struct State {
    stats: Arc<Mutex<Stats>>,
}

#[derive(Clone, Copy)]
enum Kind {
    Video,
    Parent,
}

impl VideoSurface {
    /// `above`: place the video above GPUI's surface instead of below it.
    pub fn new(
        window: &gpui::Window,
        mpv: Arc<Mpv>,
        above: bool,
        render_log: bool,
    ) -> Result<Self, String> {
        let (display_ptr, surface_ptr) = raw_handles(window)?;

        // SAFETY: GPUI owns the wl_display for the life of the process (the
        // spike never closes its window before exiting).
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        // SAFETY: the pointer is GPUI's live wl_surface proxy for this window.
        let parent_id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface_ptr.cast()) }
            .map_err(|_| "GPUI's window handle is not a wl_surface")?;
        let parent = WlSurface::from_id(&conn, parent_id).map_err(|e| e.to_string())?;

        let (globals, mut queue) =
            registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).map_err(|e| e.to_string())?;
        let subcompositor: WlSubcompositor =
            globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let viewporter: WpViewporter = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| format!("wp_viewporter is required: {e}"))?;
        let presentation: Option<WpPresentation> = globals.bind(&qh, 1..=1, ()).ok();

        let surface = compositor.create_surface(&qh, ());
        // Input goes to GPUI: an empty input region makes the subsurface
        // transparent to pointer events.
        let empty = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let subsurface = subcompositor.get_subsurface(&surface, &parent, &qh, ());
        if above {
            subsurface.place_above(&parent);
        } else {
            subsurface.place_below(&parent);
        }
        subsurface.set_desync();
        let viewport = viewporter.get_viewport(&surface, &qh, ());

        let stats = Arc::new(Mutex::new(Stats::default()));
        let shared = Arc::new(Shared {
            ctl: Mutex::new(Ctl::default()),
            cv: Condvar::new(),
        });

        let mut state = State {
            stats: stats.clone(),
        };
        queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("wl-events".into())
            .spawn(move || {
                loop {
                    if let Err(e) = queue.blocking_dispatch(&mut state) {
                        eprintln!("wayland event thread: {e}");
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let render = Render {
            mpv,
            display_ptr: display_ptr as usize,
            surface,
            region_source: compositor,
            viewport,
            presentation: presentation.clone(),
            qh: qh.clone(),
            shared: shared.clone(),
            stats: stats.clone(),
            log: render_log,
        };
        let render_thread = std::thread::Builder::new()
            .name("video-render".into())
            .spawn(move || {
                if let Err(e) = render.run() {
                    eprintln!("render thread: {e}");
                    render.stats.lock().unwrap().errors.push(e);
                }
            })
            .map_err(|e| e.to_string())?;

        conn.flush().map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            subsurface,
            shared,
            stats,
            presentation,
            parent,
            qh,
            current: Mutex::new(None),
            pending_desync: Mutex::new(false),
            render_thread: Mutex::new(Some(render_thread)),
        })
    }

    /// Called from GPUI's paint with the video element's bounds. Returns
    /// whether the geometry changed this frame.
    pub fn place(&self, g: Geometry) -> bool {
        let mut current = self.current.lock().unwrap();
        if *current == Some(g) {
            if std::mem::take(&mut *self.pending_desync.lock().unwrap()) {
                // GPUI committed the parent with the new geometry last
                // frame: the cached state is applied, so go back to desync.
                self.subsurface.set_desync();
                let _ = self.conn.flush();
            }
            return false;
        }
        *current = Some(g);
        drop(current);
        // Position is parent state: it applies on GPUI's next commit, which
        // comes after this paint. Sync mode makes the video buffer wait too.
        self.subsurface.set_sync();
        self.subsurface.set_position(g.x, g.y);
        let _ = self.conn.flush();

        let start = Instant::now();
        let mut ctl = self.shared.ctl.lock().unwrap();
        ctl.geometry = Some(g);
        ctl.geometry_gen += 1;
        let gen_wanted = ctl.geometry_gen;
        self.shared.cv.notify_all();
        let (ctl, timeout) = self
            .shared
            .cv
            .wait_timeout_while(ctl, Duration::from_millis(50), |c| {
                c.committed_gen < gen_wanted
            })
            .unwrap();
        drop(ctl);
        let mut stats = self.stats.lock().unwrap();
        stats.geometry_changes += 1;
        stats
            .sync_wait_ms
            .push(start.elapsed().as_secs_f64() * 1000.0);
        if timeout.timed_out() {
            stats.sync_timeouts += 1;
        }
        *self.pending_desync.lock().unwrap() = true;
        true
    }

    /// The geometry last placed, if any.
    pub fn geometry(&self) -> Option<Geometry> {
        *self.current.lock().unwrap()
    }

    /// True while a desync is still owed: GPUI must draw one more frame.
    pub fn needs_frame(&self) -> bool {
        *self.pending_desync.lock().unwrap()
    }

    /// Ask for presentation feedback on GPUI's next commit of its surface.
    pub fn parent_feedback(&self) {
        if let Some(p) = &self.presentation {
            p.feedback(&self.parent, &self.qh, Kind::Parent);
        }
    }

    /// Render the current frame and read it back (blocking, ~ms).
    pub fn probe(&self) -> Option<Probe> {
        let mut ctl = self.shared.ctl.lock().unwrap();
        ctl.probe = None;
        ctl.probe_requested = true;
        self.shared.cv.notify_all();
        let (mut ctl, _) = self
            .shared
            .cv
            .wait_timeout_while(ctl, Duration::from_secs(2), |c| c.probe.is_none())
            .unwrap();
        ctl.probe.take()
    }

    pub fn shutdown(&self) {
        self.shared.ctl.lock().unwrap().quit = true;
        self.shared.cv.notify_all();
        if let Some(t) = self.render_thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for VideoSurface {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn raw_handles(window: &gpui::Window) -> Result<(*mut c_void, *mut c_void), String> {
    let display = match window.display_handle().map_err(|e| e.to_string())?.as_raw() {
        RawDisplayHandle::Wayland(h) => h.display.as_ptr(),
        other => return Err(format!("not a Wayland display: {other:?}")),
    };
    let surface = match HasWindowHandle::window_handle(window)
        .map_err(|e| e.to_string())?
        .as_raw()
    {
        RawWindowHandle::Wayland(h) => h.surface.as_ptr(),
        other => return Err(format!("not a Wayland window: {other:?}")),
    };
    Ok((display, surface))
}

struct Render {
    mpv: Arc<Mpv>,
    display_ptr: usize,
    surface: WlSurface,
    region_source: WlCompositor,
    viewport: WpViewport,
    presentation: Option<WpPresentation>,
    qh: QueueHandle<State>,
    shared: Arc<Shared>,
    stats: Arc<Mutex<Stats>>,
    log: bool,
}

unsafe extern "C" {
    fn eglGetProcAddress(name: *const c_char) -> *mut c_void;
}

unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: mpv passes a valid NUL-terminated name.
    unsafe { eglGetProcAddress(name) }
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    // SAFETY: ctx is the Shared that outlives the render context (the render
    // context is freed before the render thread drops its Arc).
    let shared = unsafe { &*(ctx as *const Shared) };
    shared.ctl.lock().unwrap().dirty = true;
    shared.cv.notify_all();
}

type GlReadPixels = unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void);
type GlFinish = unsafe extern "C" fn();

impl Render {
    fn run(&self) -> Result<(), String> {
        // Wait for the first geometry: the EGL window needs a size.
        let first = {
            let ctl = self.shared.ctl.lock().unwrap();
            let ctl = self
                .shared
                .cv
                .wait_while(ctl, |c| c.geometry.is_none() && !c.quit)
                .unwrap();
            if ctl.quit {
                return Ok(());
            }
            ctl.geometry.unwrap()
        };

        let api = egl::Instance::new(egl::Static);
        // SAFETY: display_ptr is GPUI's live wl_display.
        let display = unsafe {
            api.get_platform_display(
                0x31D8, // EGL_PLATFORM_WAYLAND_KHR
                self.display_ptr as *mut c_void,
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(|e| format!("eglGetPlatformDisplay: {e}"))?;
        let (major, minor) = api
            .initialize(display)
            .map_err(|e| format!("eglInitialize: {e}"))?;
        api.bind_api(egl::OPENGL_API)
            .map_err(|e| format!("eglBindAPI: {e}"))?;
        let config = api
            .choose_first_config(
                display,
                &[
                    egl::SURFACE_TYPE,
                    egl::WINDOW_BIT,
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_BIT,
                    egl::RED_SIZE,
                    8,
                    egl::GREEN_SIZE,
                    8,
                    egl::BLUE_SIZE,
                    8,
                    // No alpha: the buffer is XRGB, so the compositor treats
                    // the video as opaque.
                    egl::ALPHA_SIZE,
                    0,
                    egl::NONE,
                ],
            )
            .map_err(|e| format!("eglChooseConfig: {e}"))?
            .ok_or("no EGL config")?;
        let context = api
            .create_context(display, config, None, &[egl::NONE])
            .map_err(|e| format!("eglCreateContext: {e}"))?;

        let (pw, ph) = first.physical();
        let egl_window = wayland_egl::WlEglSurface::new(self.surface.id(), pw, ph)
            .map_err(|e| format!("wl_egl_window: {e}"))?;
        // SAFETY: the wl_egl_window outlives the EGL surface (destroyed below).
        let egl_surface = unsafe {
            api.create_window_surface(
                display,
                config,
                egl_window.ptr() as egl::NativeWindowType,
                None,
            )
        }
        .map_err(|e| format!("eglCreateWindowSurface: {e}"))?;
        api.make_current(display, Some(egl_surface), Some(egl_surface), Some(context))
            .map_err(|e| format!("eglMakeCurrent: {e}"))?;
        // Never block in eglSwapBuffers: mpv paces the frames, and GPUI's
        // main thread may be waiting for this thread during a resize.
        api.swap_interval(display, 0)
            .map_err(|e| format!("eglSwapInterval: {e}"))?;
        if self.log {
            println!(
                "egl {major}.{minor}, vendor {}",
                api.query_string(Some(display), egl::VENDOR)
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            );
        }

        // SAFETY: names are valid; NVIDIA and Mesa return core GL entry
        // points from eglGetProcAddress (EGL 1.5).
        let gl_read_pixels: GlReadPixels = unsafe {
            let p = eglGetProcAddress(c"glReadPixels".as_ptr());
            if p.is_null() {
                return Err("glReadPixels missing".into());
            }
            std::mem::transmute::<*mut c_void, GlReadPixels>(p)
        };
        // SAFETY: as above.
        let gl_finish: GlFinish = unsafe {
            let p = eglGetProcAddress(c"glFinish".as_ptr());
            if p.is_null() {
                return Err("glFinish missing".into());
            }
            std::mem::transmute::<*mut c_void, GlFinish>(p)
        };

        // mpv render context, OpenGL, on this thread's current context.
        let mut init = mpv::MpvOpenglInitParams {
            get_proc_address,
            get_proc_address_ctx: ptr::null_mut(),
        };
        let mut one: i32 = 1;
        let mut params = [
            mpv::MpvRenderParam {
                kind: mpv::RENDER_PARAM_API_TYPE,
                data: c"opengl".as_ptr() as *mut c_void,
            },
            mpv::MpvRenderParam {
                kind: mpv::RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&raw mut init).cast(),
            },
            // Lets hwdec interops that need the display (VA-API) use it.
            mpv::MpvRenderParam {
                kind: mpv::RENDER_PARAM_WL_DISPLAY,
                data: self.display_ptr as *mut c_void,
            },
            mpv::MpvRenderParam {
                kind: mpv::RENDER_PARAM_ADVANCED_CONTROL,
                data: (&raw mut one).cast(),
            },
            mpv::MpvRenderParam {
                kind: mpv::RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        let mut rctx: *mut mpv::MpvRenderContext = ptr::null_mut();
        // SAFETY: params is a valid INVALID-terminated array; the GL context
        // is current on this thread.
        let r = unsafe {
            mpv::mpv_render_context_create(&raw mut rctx, self.mpv.raw, params.as_mut_ptr())
        };
        if r < 0 {
            return Err(format!(
                "mpv_render_context_create: {}",
                mpv::error_string(r)
            ));
        }
        // SAFETY: Shared outlives rctx: rctx is freed before this fn returns
        // and self.shared is alive for all of it.
        unsafe {
            mpv::mpv_render_context_set_update_callback(
                rctx,
                Some(on_update),
                Arc::as_ptr(&self.shared) as *mut c_void,
            )
        };

        let mut applied_gen = 0u64;
        let mut size = (pw, ph);
        loop {
            let (dirty, geometry, gen_now, probe, quit) = {
                let ctl = self.shared.ctl.lock().unwrap();
                let mut ctl = self
                    .shared
                    .cv
                    .wait_while(ctl, |c| {
                        !c.dirty && c.geometry_gen == applied_gen && !c.probe_requested && !c.quit
                    })
                    .unwrap();
                let out = (
                    ctl.dirty,
                    ctl.geometry,
                    ctl.geometry_gen,
                    ctl.probe_requested,
                    ctl.quit,
                );
                ctl.dirty = false;
                ctl.probe_requested = false;
                out
            };
            if quit {
                break;
            }
            let mut draw = probe;
            if gen_now != applied_gen
                && let Some(g) = geometry
            {
                size = g.physical();
                egl_window.resize(size.0, size.1, 0, 0);
                self.viewport.set_destination(g.w, g.h);
                let region = self.region_source.create_region(&self.qh, ());
                region.add(0, 0, g.w, g.h);
                self.surface.set_opaque_region(Some(&region));
                region.destroy();
                draw = true;
            }
            if dirty {
                // SAFETY: rctx is valid; required after each update callback.
                let flags = unsafe { mpv::mpv_render_context_update(rctx) };
                if flags & mpv::RENDER_UPDATE_FRAME != 0 {
                    draw = true;
                }
            }
            if !draw {
                continue;
            }
            if let Some(p) = &self.presentation {
                p.feedback(&self.surface, &self.qh, Kind::Video);
            }
            let start = Instant::now();
            let mut fbo = mpv::MpvOpenglFbo {
                fbo: 0,
                w: size.0,
                h: size.1,
                internal_format: 0,
            };
            let mut flip: i32 = 1;
            let mut rparams = [
                mpv::MpvRenderParam {
                    kind: mpv::RENDER_PARAM_OPENGL_FBO,
                    data: (&raw mut fbo).cast(),
                },
                mpv::MpvRenderParam {
                    kind: mpv::RENDER_PARAM_FLIP_Y,
                    data: (&raw mut flip).cast(),
                },
                mpv::MpvRenderParam {
                    kind: mpv::RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];
            // SAFETY: valid context and INVALID-terminated params; the GL
            // context is current.
            let r = unsafe { mpv::mpv_render_context_render(rctx, rparams.as_mut_ptr()) };
            if r < 0 {
                self.stats
                    .lock()
                    .unwrap()
                    .errors
                    .push(format!("render: {}", mpv::error_string(r)));
            }
            if probe {
                let mut rgba = vec![0u8; (size.0 * size.1 * 4) as usize];
                // SAFETY: the buffer holds w*h RGBA bytes; GL_RGBA,
                // GL_UNSIGNED_BYTE from the back buffer just drawn.
                unsafe {
                    gl_finish();
                    gl_read_pixels(
                        0,
                        0,
                        size.0,
                        size.1,
                        0x1908,
                        0x1401,
                        rgba.as_mut_ptr().cast(),
                    );
                }
                let mut ctl = self.shared.ctl.lock().unwrap();
                ctl.probe = Some(Probe {
                    w: size.0,
                    h: size.1,
                    rgba,
                });
                self.shared.cv.notify_all();
            }
            api.swap_buffers(display, egl_surface)
                .map_err(|e| format!("eglSwapBuffers: {e}"))?;
            // SAFETY: valid context; tells mpv a frame reached the screen.
            unsafe { mpv::mpv_render_context_report_swap(rctx) };
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            {
                let mut s = self.stats.lock().unwrap();
                s.rendered += 1;
                s.render_ms.push(ms);
            }
            if gen_now != applied_gen {
                applied_gen = gen_now;
                let mut ctl = self.shared.ctl.lock().unwrap();
                ctl.committed_gen = gen_now;
                self.shared.cv.notify_all();
            }
        }

        // SAFETY: free the render context before the GL context and before
        // the mpv core (which outlives this thread through its Arc).
        unsafe { mpv::mpv_render_context_free(rctx) };
        let _ = api.make_current(display, None, None, None);
        let _ = api.destroy_surface(display, egl_surface);
        let _ = api.destroy_context(display, context);
        drop(egl_window);
        Ok(())
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.stats.lock().unwrap().clock_id = clk_id;
        }
    }
}

impl Dispatch<WpPresentationFeedback, Kind> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        kind: &Kind,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut stats = state.stats.lock().unwrap();
        let p = match kind {
            Kind::Video => &mut stats.video,
            Kind::Parent => &mut stats.parent,
        };
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                flags,
                ..
            } => {
                let secs = ((tv_sec_hi as u64) << 32) | tv_sec_lo as u64;
                p.times.push(secs * 1_000_000_000 + tv_nsec as u64);
                p.refresh_ns = refresh;
                if let wayland_client::WEnum::Value(f) = flags
                    && f.contains(wp_presentation_feedback::Kind::ZeroCopy)
                {
                    p.zero_copy += 1;
                }
            }
            wp_presentation_feedback::Event::Discarded => p.discarded += 1,
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, WpPresentationFeedback, []);
}

macro_rules! ignore_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(
                _: &mut Self,
                _: &$t,
                _: <$t as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}
ignore_events!(
    WlCompositor,
    WlSubcompositor,
    WlSubsurface,
    WlSurface,
    WlRegion,
    WpViewporter,
    WpViewport
);
