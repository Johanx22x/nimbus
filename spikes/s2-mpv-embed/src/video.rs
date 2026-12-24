// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//! sync mode, the render thread commits one buffer at the new size (cached
//! by the compositor), and GPUI's next commit of the parent applies position,
//! size and the parent's own content together. Until that commit is
//! presented the render thread commits nothing more ("hold"): in sync mode
//! every further buffer would wait in the compositor's cache, and with no
//! buffer released `eglSwapBuffers` blocks. When the presentation feedback
//! for that parent commit arrives, the subsurface goes back to desync mode
//! and video frames stop waiting for GPUI.
//!
//! Shutdown: `shutdown()` must run before GPUI disconnects the `wl_display`
//! (window close or quit). It stops and joins both threads and destroys our
//! Wayland objects.

use std::{
    ffi::{c_char, c_void},
    os::fd::AsRawFd,
    ptr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use khronos_egl as egl;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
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

use crate::{
    mpv::{self, Mpv},
    trace,
};

/// The longest the render thread holds video frames back after a geometry
/// change, if the parent's presentation feedback never comes (for example a
/// hidden window). Then it restores desync mode itself.
const HOLD_LIMIT: Duration = Duration::from_millis(100);
/// The longest GPUI's thread waits for the buffer at a new size.
const SYNC_WAIT: Duration = Duration::from_millis(50);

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
    fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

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
    /// How long video frames were held back after each geometry change, and
    /// how many holds ended by the time limit instead of the feedback.
    pub hold_ms: Vec<f64>,
    pub hold_timeouts: u64,
    pub clock_id: u32,
    /// Outputs the video surface is on (wl_surface enter/leave), and the
    /// time it was on at least one: whether the compositor shows it at all.
    pub outputs: i32,
    pub visible: Duration,
    pub visible_since: Option<Instant>,
    pub errors: Vec<String>,
}

impl Stats {
    /// Total time the video surface was on an output, up to now.
    pub fn visible_total(&self) -> Duration {
        self.visible + self.visible_since.map_or(Duration::ZERO, |t| t.elapsed())
    }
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
    /// Set from a geometry change until the parent commit carrying it was
    /// presented: no video commits meanwhile, except at a new geometry.
    hold_since: Option<Instant>,
    /// EGL is up and a buffer was committed: only then is there something
    /// on screen that a geometry change could tear.
    ready: bool,
    probe_requested: bool,
    probe: Option<Probe>,
    quit: bool,
}

struct Shared {
    ctl: Mutex<Ctl>,
    cv: Condvar,
}

impl Shared {
    /// Ends a hold: back to desync mode, so video commits apply at once.
    fn release_hold(&self, subsurface: &WlSubsurface, conn: &Connection, by_timeout: bool) {
        let mut ctl = self.ctl.lock().unwrap();
        if ctl.hold_since.take().is_none() {
            return;
        }
        subsurface.set_desync();
        let _ = conn.flush();
        drop(ctl);
        self.cv.notify_all();
        trace::event(|| format!("set_desync (timeout {by_timeout})"));
    }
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
    threads: Mutex<Vec<JoinHandle<()>>>,
    stop_events: Arc<AtomicBool>,
    down: AtomicBool,
}

struct State {
    stats: Arc<Mutex<Stats>>,
    shared: Arc<Shared>,
    subsurface: WlSubsurface,
}

#[derive(Clone, Copy)]
enum Kind {
    Video,
    Parent,
    /// The parent commit that carries geometry generation N.
    Applied(u64),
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

        // SAFETY: the wl_display is GPUI's and stays connected until GPUI
        // quits. `shutdown()` stops every user of this backend (both threads)
        // before that: the view calls it from the window's close hooks and
        // before `cx.quit()`.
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
            shared: shared.clone(),
            subsurface: subsurface.clone(),
        };
        queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
        let stop_events = Arc::new(AtomicBool::new(false));
        let stop = stop_events.clone();
        let events = std::thread::Builder::new()
            .name("wl-events".into())
            .spawn(move || event_loop(queue, state, &stop))
            .map_err(|e| e.to_string())?;

        let render = Render {
            mpv,
            display_ptr: display_ptr as usize,
            conn: conn.clone(),
            surface,
            subsurface: subsurface.clone(),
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
                // Whatever happened, nobody waits on this thread any more.
                let mut ctl = render.shared.ctl.lock().unwrap();
                ctl.committed_gen = u64::MAX;
                ctl.ready = false;
                drop(ctl);
                render.shared.cv.notify_all();
                render.destroy_wayland();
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
            threads: Mutex::new(vec![render_thread, events]),
            stop_events,
            down: AtomicBool::new(false),
        })
    }

    /// Called from GPUI's paint with the video element's bounds. Returns
    /// whether the geometry changed this frame.
    pub fn place(&self, g: Geometry) -> bool {
        if self.down.load(Ordering::Relaxed) {
            return false;
        }
        let mut current = self.current.lock().unwrap();
        if *current == Some(g) {
            return false;
        }
        trace::event(|| format!("place {g:?} (was {:?})", *current));
        *current = Some(g);
        drop(current);

        let start = Instant::now();
        let mut ctl = self.shared.ctl.lock().unwrap();
        let ready = ctl.ready;
        // Position is parent state: it applies on GPUI's next commit, which
        // comes after this paint. Sync mode makes the video buffer wait too.
        // Before the first buffer there is nothing to keep in step.
        if ready {
            self.subsurface.set_sync();
            ctl.hold_since = Some(start);
        }
        self.subsurface.set_position(g.x, g.y);
        ctl.geometry = Some(g);
        ctl.geometry_gen += 1;
        let gen_wanted = ctl.geometry_gen;
        // The feedback for GPUI's next commit tells us when the new geometry
        // is on screen, and so when to leave sync mode.
        if ready && let Some(p) = &self.presentation {
            p.feedback(&self.parent, &self.qh, Kind::Applied(gen_wanted));
        }
        let _ = self.conn.flush();
        self.shared.cv.notify_all();
        if !ready {
            return true;
        }
        let (ctl, timeout) = self
            .shared
            .cv
            .wait_timeout_while(ctl, SYNC_WAIT, |c| c.committed_gen < gen_wanted)
            .unwrap();
        drop(ctl);
        let waited = start.elapsed().as_secs_f64() * 1000.0;
        let mut stats = self.stats.lock().unwrap();
        stats.geometry_changes += 1;
        stats.sync_wait_ms.push(waited);
        if timeout.timed_out() {
            stats.sync_timeouts += 1;
        }
        trace::event(|| {
            format!(
                "place done after {waited:.2} ms, timed out {}",
                timeout.timed_out()
            )
        });
        true
    }

    /// Waits until the render context exists and a first buffer is up.
    /// mpv fails to open `vo=libmpv` if a file loads before that.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let ctl = self.shared.ctl.lock().unwrap();
        let (ctl, _) = self
            .shared
            .cv
            .wait_timeout_while(ctl, timeout, |c| !c.ready && !c.quit)
            .unwrap();
        ctl.ready
    }

    /// The geometry last placed, if any.
    pub fn geometry(&self) -> Option<Geometry> {
        *self.current.lock().unwrap()
    }

    /// Ask for presentation feedback on GPUI's next commit of its surface.
    pub fn parent_feedback(&self) {
        if let Some(p) = &self.presentation
            && !self.down.load(Ordering::Relaxed)
        {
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
            .wait_timeout_while(ctl, Duration::from_secs(2), |c| {
                c.probe.is_none() && !c.quit
            })
            .unwrap();
        ctl.probe.take()
    }

    /// Stops both threads and destroys our Wayland objects. Must run before
    /// GPUI disconnects the display. Idempotent.
    pub fn shutdown(&self) {
        if self.down.swap(true, Ordering::SeqCst) {
            return;
        }
        let t = Instant::now();
        self.shared.ctl.lock().unwrap().quit = true;
        self.shared.cv.notify_all();
        let mut threads = self.threads.lock().unwrap();
        // Render thread first: it tears down EGL and its surface.
        if !threads.is_empty() {
            let _ = threads.remove(0).join();
        }
        self.subsurface.destroy();
        let _ = self.conn.flush();
        self.stop_events.store(true, Ordering::SeqCst);
        for th in threads.drain(..) {
            let _ = th.join();
        }
        trace::dump();
        println!(
            "video surface shut down in {:.1} ms, after {} renders",
            t.elapsed().as_secs_f64() * 1000.0,
            self.stats.lock().unwrap().rendered
        );
    }
}

impl Drop for VideoSurface {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Dispatches our queue until `stop`. Reads the socket through
/// prepare_read/poll with a timeout, so the stop flag is seen within 50 ms
/// (`blocking_dispatch` could block forever).
fn event_loop(mut queue: EventQueue<State>, mut state: State, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        if let Err(e) = queue.dispatch_pending(&mut state) {
            eprintln!("wayland event thread: {e}");
            return;
        }
        let _ = queue.flush();
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut pfd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of the call.
        let n = unsafe { libc::poll(&raw mut pfd, 1, 50) };
        if n > 0 && pfd.revents & libc::POLLIN != 0 {
            if let Err(e) = guard.read() {
                eprintln!("wayland event thread: {e}");
                return;
            }
        } else {
            drop(guard); // cancels the read
        }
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
    conn: Connection,
    surface: WlSurface,
    subsurface: WlSubsurface,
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

fn gl_fn(name: &std::ffi::CStr) -> Result<*mut c_void, String> {
    // SAFETY: valid name; NVIDIA and Mesa return core GL entry points from
    // eglGetProcAddress (EGL 1.5).
    let p = unsafe { eglGetProcAddress(name.as_ptr()) };
    if p.is_null() {
        Err(format!("{} missing", name.to_string_lossy()))
    } else {
        Ok(p)
    }
}

/// EGL objects, torn down in Drop on every path out of `run`.
struct Egl {
    api: egl::Instance<egl::Static>,
    display: egl::Display,
    context: Option<egl::Context>,
    surface: Option<egl::Surface>,
}

impl Drop for Egl {
    fn drop(&mut self) {
        let _ = self.api.make_current(self.display, None, None, None);
        if let Some(s) = self.surface.take() {
            let _ = self.api.destroy_surface(self.display, s);
        }
        if let Some(c) = self.context.take() {
            let _ = self.api.destroy_context(self.display, c);
        }
    }
}

/// The mpv render context, freed in Drop. Declared after `Egl` in `run`, so
/// it drops first, while the GL context is still current, and always before
/// the core (render.h:123).
struct RenderContext(*mut mpv::MpvRenderContext);

impl Drop for RenderContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: valid context, freed once, GL context still current.
            unsafe { mpv::mpv_render_context_free(self.0) };
        }
    }
}

impl Render {
    fn destroy_wayland(&self) {
        self.viewport.destroy();
        self.surface.destroy();
        let _ = self.conn.flush();
    }

    /// Waits until there is a non-empty geometry. Empty ones are
    /// acknowledged at once: nothing is mapped yet.
    fn wait_first_geometry(&self) -> Option<(Geometry, u64)> {
        let mut ctl = self.shared.ctl.lock().unwrap();
        loop {
            if ctl.quit {
                return None;
            }
            if let Some(g) = ctl.geometry
                && !g.is_empty()
            {
                return Some((g, ctl.geometry_gen));
            }
            ctl.committed_gen = ctl.geometry_gen;
            self.shared.cv.notify_all();
            ctl = self.shared.cv.wait(ctl).unwrap();
        }
    }

    fn run(&self) -> Result<(), String> {
        let Some((first, first_gen)) = self.wait_first_geometry() else {
            return Ok(());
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
        let mut egl = Egl {
            api,
            display,
            context: None,
            surface: None,
        };
        egl.api
            .bind_api(egl::OPENGL_API)
            .map_err(|e| format!("eglBindAPI: {e}"))?;
        let config = egl
            .api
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
        egl.context = Some(
            egl.api
                .create_context(display, config, None, &[egl::NONE])
                .map_err(|e| format!("eglCreateContext: {e}"))?,
        );

        let mut size = first.physical();
        let egl_window = wayland_egl::WlEglSurface::new(self.surface.id(), size.0, size.1)
            .map_err(|e| format!("wl_egl_window: {e}"))?;
        let result = self.run_with_window(
            &mut egl,
            config,
            &egl_window,
            (first, first_gen),
            &mut size,
            (major, minor),
        );
        // The EGL surface must go before the wl_egl_window it draws to.
        drop(egl);
        drop(egl_window);
        result
    }

    fn run_with_window(
        &self,
        egl: &mut Egl,
        config: egl::Config,
        egl_window: &wayland_egl::WlEglSurface,
        (first, first_gen): (Geometry, u64),
        size: &mut (i32, i32),
        (major, minor): (i32, i32),
    ) -> Result<(), String> {
        let display = egl.display;
        // SAFETY: the wl_egl_window outlives the EGL surface (see `run`).
        let egl_surface = unsafe {
            egl.api.create_window_surface(
                display,
                config,
                egl_window.ptr() as egl::NativeWindowType,
                None,
            )
        }
        .map_err(|e| format!("eglCreateWindowSurface: {e}"))?;
        egl.surface = Some(egl_surface);
        egl.api
            .make_current(display, Some(egl_surface), Some(egl_surface), egl.context)
            .map_err(|e| format!("eglMakeCurrent: {e}"))?;
        // Never block in eglSwapBuffers on vsync: mpv paces the frames, and
        // GPUI's main thread may be waiting for this thread during a resize.
        egl.api
            .swap_interval(display, 0)
            .map_err(|e| format!("eglSwapInterval: {e}"))?;
        if self.log {
            println!(
                "egl {major}.{minor}, vendor {}",
                egl.api
                    .query_string(Some(display), egl::VENDOR)
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            );
        }
        // SAFETY: the pointers are the GL functions of these signatures.
        let gl_read_pixels: GlReadPixels =
            unsafe { std::mem::transmute::<*mut c_void, GlReadPixels>(gl_fn(c"glReadPixels")?) };
        // SAFETY: as above.
        let gl_finish: GlFinish =
            unsafe { std::mem::transmute::<*mut c_void, GlFinish>(gl_fn(c"glFinish")?) };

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
        let mut rctx = RenderContext(ptr::null_mut());
        // SAFETY: params is a valid INVALID-terminated array; the GL context
        // is current on this thread.
        let r = unsafe {
            mpv::mpv_render_context_create(&raw mut rctx.0, self.mpv.raw, params.as_mut_ptr())
        };
        if r < 0 {
            return Err(format!(
                "mpv_render_context_create: {}",
                mpv::error_string(r)
            ));
        }
        // SAFETY: Shared outlives rctx: rctx drops at the end of this fn,
        // and self.shared lives as long as self.
        unsafe {
            mpv::mpv_render_context_set_update_callback(
                rctx.0,
                Some(on_update),
                Arc::as_ptr(&self.shared) as *mut c_void,
            )
        };

        self.apply_geometry(first);
        let mut applied_gen = first_gen - 1;
        let mut mapped = true;
        loop {
            let (dirty, geometry, gen_now, probe, quit, hold) = {
                let ctl = self.shared.ctl.lock().unwrap();
                let wake = |c: &mut Ctl| {
                    c.quit
                        || c.probe_requested
                        || c.geometry_gen != applied_gen
                        || (c.dirty && c.hold_since.is_none())
                };
                let (mut ctl, _) = self
                    .shared
                    .cv
                    .wait_timeout_while(ctl, Duration::from_millis(20), |c| !wake(c))
                    .unwrap();
                // A hold whose feedback never came ends by time.
                if let Some(since) = ctl.hold_since
                    && since.elapsed() > HOLD_LIMIT
                {
                    drop(ctl);
                    self.shared.release_hold(&self.subsurface, &self.conn, true);
                    self.stats.lock().unwrap().hold_timeouts += 1;
                    continue;
                }
                if !wake(&mut ctl) {
                    continue;
                }
                let hold = ctl.hold_since.is_some();
                let out = (
                    ctl.dirty && !hold,
                    ctl.geometry,
                    ctl.geometry_gen,
                    ctl.probe_requested,
                    ctl.quit,
                    hold,
                );
                if !hold {
                    ctl.dirty = false;
                }
                ctl.probe_requested = false;
                out
            };
            if quit {
                break;
            }
            let mut draw = probe;
            let mut ack_only = false;
            if gen_now != applied_gen
                && let Some(g) = geometry
            {
                if g.is_empty() {
                    // Nothing to show: unmap. set_destination(0, _) would be
                    // a protocol error that kills GPUI's connection.
                    if mapped {
                        self.surface.attach(None, 0, 0);
                        self.surface.commit();
                        let _ = self.conn.flush();
                        mapped = false;
                    }
                    ack_only = true;
                } else {
                    *size = g.physical();
                    egl_window.resize(size.0, size.1, 0, 0);
                    self.apply_geometry(g);
                    mapped = true;
                    draw = true;
                }
            }
            if dirty {
                // SAFETY: rctx is valid; required after each update callback.
                let flags = unsafe { mpv::mpv_render_context_update(rctx.0) };
                if flags & mpv::RENDER_UPDATE_FRAME != 0 && mapped {
                    draw = true;
                }
            }
            if ack_only || !draw {
                if gen_now != applied_gen {
                    applied_gen = gen_now;
                    self.commit_gen(gen_now);
                }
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
            let r = unsafe { mpv::mpv_render_context_render(rctx.0, rparams.as_mut_ptr()) };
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
            let rendered_ms = start.elapsed().as_secs_f64() * 1000.0;
            egl.api
                .swap_buffers(display, egl_surface)
                .map_err(|e| format!("eglSwapBuffers: {e}"))?;
            // SAFETY: valid context; tells mpv a frame reached the screen.
            unsafe { mpv::mpv_render_context_report_swap(rctx.0) };
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            trace::event(|| {
                format!(
                    "render gen {gen_now} size {size:?} hold {hold} render {rendered_ms:.2} ms swap {:.2} ms",
                    ms - rendered_ms
                )
            });
            {
                let mut s = self.stats.lock().unwrap();
                s.rendered += 1;
                s.render_ms.push(ms);
            }
            if gen_now != applied_gen {
                applied_gen = gen_now;
                self.commit_gen(gen_now);
            }
        }
        // rctx drops here, while the GL context is still current.
        Ok(())
    }

    fn apply_geometry(&self, g: Geometry) {
        self.viewport.set_destination(g.w, g.h);
        let region = self.region_source.create_region(&self.qh, ());
        region.add(0, 0, g.w, g.h);
        self.surface.set_opaque_region(Some(&region));
        region.destroy();
    }

    fn commit_gen(&self, generation: u64) {
        let mut ctl = self.shared.ctl.lock().unwrap();
        ctl.committed_gen = generation;
        ctl.ready = true;
        drop(ctl);
        self.shared.cv.notify_all();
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
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Kind::Applied(generation) = *kind {
            let done = matches!(
                event,
                wp_presentation_feedback::Event::Presented { .. }
                    | wp_presentation_feedback::Event::Discarded
            );
            // Only the latest geometry ends the hold: an older one may be on
            // screen while a newer buffer still waits in the cache.
            let latest = state.shared.ctl.lock().unwrap().geometry_gen == generation;
            if done && latest {
                let since = state.shared.ctl.lock().unwrap().hold_since;
                state.shared.release_hold(&state.subsurface, conn, false);
                if let Some(since) = since {
                    state
                        .stats
                        .lock()
                        .unwrap()
                        .hold_ms
                        .push(since.elapsed().as_secs_f64() * 1000.0);
                }
            }
            return;
        }
        let mut stats = state.stats.lock().unwrap();
        let p = match kind {
            Kind::Video => &mut stats.video,
            _ => &mut stats.parent,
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
                if matches!(kind, Kind::Parent) {
                    trace::event(|| "parent presented".into());
                }
                p.refresh_ns = refresh;
                if let wayland_client::WEnum::Value(f) = flags
                    && f.contains(wp_presentation_feedback::Kind::ZeroCopy)
                {
                    p.zero_copy += 1;
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                p.discarded += 1;
                if matches!(kind, Kind::Video) {
                    trace::event(|| "video buffer discarded".into());
                }
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, WpPresentationFeedback, []);
}

impl Dispatch<WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlSurface,
        event: <WlSurface as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_surface::Event;
        let mut s = state.stats.lock().unwrap();
        let before = s.outputs;
        match event {
            Event::Enter { .. } => s.outputs += 1,
            Event::Leave { .. } => s.outputs = (s.outputs - 1).max(0),
            _ => return,
        }
        let outputs = s.outputs;
        if before == 0 && outputs > 0 {
            s.visible_since = Some(Instant::now());
        } else if before > 0
            && outputs == 0
            && let Some(t) = s.visible_since.take()
        {
            s.visible += t.elapsed();
        }
        drop(s);
        trace::event(|| format!("video surface on {outputs} output(s)"));
    }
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
    WlRegion,
    WpViewporter,
    WpViewport
);
