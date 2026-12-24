// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The subsurface and its connection: [`VideoSurface`] on GPUI's thread,
//! a [`FrameSink`] for each helper session, and one thread of our own
//! for the Wayland events and the timers. What to do is the
//! [`Machine`]'s; this module only carries it out.
//!
//! Threads:
//!
//! - GPUI's: [`VideoSurface::place`] and [`VideoSurface::painted`], the
//!   only calls that use GPUI's own surface.
//! - the helper's frame session ([`player::frames::run`]): the sink's
//!   frames.
//! - `video-events`: our event queue on GPUI's display (dmabuf feedback,
//!   `created` and `failed`, `wl_buffer.release`, presentation), and the
//!   machine's ticks.
//!
//! Every Wayland request is made under one lock, in the machine's order.

use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use frame::{Feedback, FormatPair, Size, Tranche, ValidatedFrame};
use player::process::HelperKill;
use player::{FrameRelease, FrameSink, is_readable};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation,
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

use crate::machine::{Action, Machine, POOL, Rect, Stats};
use crate::{AttachError, buffer_size};

/// How long to wait for the compositor's dmabuf feedback at attach.
const FEEDBACK_WAIT: Duration = Duration::from_secs(2);

/// How often the event thread wakes with nothing to read: the machine's
/// timers (the hold, the watchdog) run at this grain.
const TICK: Duration = Duration::from_millis(20);

/// A frame the machine holds: its fds stay open, and its slot goes back
/// to the helper when this is dropped.
struct Held {
    frame: ValidatedFrame<OwnedFd>,
    _release: FrameRelease,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("slot", &self.frame.slot())
            .field("sequence", &self.frame.sequence())
            .finish_non_exhaustive()
    }
}

fn held_readable(held: &Held) -> bool {
    is_readable(&held.frame)
}

/// The Wayland objects: dropped at [`VideoSurface::shutdown`], with the
/// last clone of the connection (ADR 0035).
struct Wl {
    conn: Connection,
    qh: QueueHandle<State>,
    compositor: WlCompositor,
    dmabuf: ZwpLinuxDmabufV1,
    presentation: WpPresentation,
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    parent: WlSurface,
    buffers: [Option<WlBuffer>; POOL],
    /// Bumped each time the buffers are destroyed: events for older
    /// ones are ignored.
    pool: u64,
}

struct Ctl {
    machine: Machine<Held>,
    /// `None` once shut down.
    wl: Option<Wl>,
    /// The current helper session, and its helper.
    session: u64,
    kill: Option<HelperKill>,
    /// The size for the next session's buffers.
    size: Size,
    /// `mapped` and `live` as GPUI was last told ([`VideoSurface::changes`]).
    told: (bool, bool),
    changed: async_channel::Sender<()>,
}

pub(crate) struct Inner {
    ctl: Mutex<Ctl>,
    feedback: Feedback,
    render_node: PathBuf,
    stop: AtomicBool,
    /// The event thread has ended.
    stopped: AtomicBool,
    /// Shut down: by [`VideoSurface::shutdown`] or the panic hook.
    shut_down: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
    changes: async_channel::Receiver<()>,
}

impl Inner {
    fn new(wl: Option<Wl>, feedback: Feedback, render_node: PathBuf) -> Arc<Self> {
        let (tell, told) = async_channel::bounded(1);
        Arc::new(Self {
            ctl: Mutex::new(Ctl {
                machine: Machine::default(),
                wl,
                session: 0,
                kill: None,
                size: buffer_size(1280),
                told: (false, false),
                changed: tell,
            }),
            feedback,
            render_node,
            stop: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            shut_down: AtomicBool::new(false),
            thread: Mutex::new(None),
            changes: told,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Ctl> {
        self.ctl.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Joins the event thread and drops every Wayland object and the
    /// connection, as [`VideoSurface::shutdown`] says.
    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let thread = inner_thread(self).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        let mut ctl = self.lock();
        let actions = ctl.machine.end();
        run(&mut ctl, actions);
        ctl.kill = None;
        if let Some(wl) = ctl.wl.take() {
            wl.destroy();
        }
        // Under the lock: no sink starts a session after this.
        self.shut_down.store(true, Ordering::SeqCst);
    }

    /// The panic hook's shutdown, on the thread that panicked, which may
    /// hold the lock: nothing here may wait for long. The event thread
    /// stops within a tick unless it waits for that lock, and the
    /// Wayland objects go only if the lock can be had.
    pub(crate) fn shutdown_in_panic(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let until = Instant::now() + PANIC_WAIT;
        while !self.stopped.load(Ordering::SeqCst) && inner_thread_running(self) {
            if Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        loop {
            let locked = match self.ctl.try_lock() {
                Ok(ctl) => Some(ctl),
                Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            if let Some(mut ctl) = locked {
                let _ = ctl.machine.end();
                ctl.kill = None;
                if let Some(wl) = ctl.wl.take() {
                    wl.destroy();
                }
                self.shut_down.store(true, Ordering::SeqCst);
                return;
            }
            if Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The globals the subsurface needs.
struct Globals {
    compositor: WlCompositor,
    subcompositor: WlSubcompositor,
    viewporter: WpViewporter,
    presentation: WpPresentation,
    dmabuf: ZwpLinuxDmabufV1,
}

impl Globals {
    /// Binds them all, or none: each is checked before any is bound.
    fn bind(
        globals: &[(u32, String, u32)],
        registry: &WlRegistry,
        qh: &QueueHandle<State>,
    ) -> Result<Self, AttachError> {
        let find = |interface: &'static str, low: u32, high: u32, missing: &'static str| {
            globals
                .iter()
                .find(|g| g.1 == interface && g.2 >= low)
                .map(|g| (g.0, g.2.min(high)))
                .ok_or(AttachError::Missing(missing))
        };
        let compositor = find("wl_compositor", 4, 6, "wl_compositor")?;
        let subcompositor = find("wl_subcompositor", 1, 1, "wl_subcompositor")?;
        let viewporter = find("wp_viewporter", 1, 1, "wp_viewporter")?;
        let presentation = find("wp_presentation", 1, 2, "wp_presentation")?;
        // Version 4 at least: per-surface feedback (ADR 0032).
        let dmabuf = find("zwp_linux_dmabuf_v1", 4, 5, "zwp_linux_dmabuf_v1 version 4")?;
        Ok(Self {
            compositor: registry.bind(compositor.0, compositor.1, qh, ()),
            subcompositor: registry.bind(subcompositor.0, subcompositor.1, qh, ()),
            viewporter: registry.bind(viewporter.0, viewporter.1, qh, ()),
            presentation: registry.bind(presentation.0, presentation.1, qh, ()),
            dmabuf: registry.bind(dmabuf.0, dmabuf.1, qh, ()),
        })
    }
}

/// The longest the panic hook waits for the event thread and the lock.
const PANIC_WAIT: Duration = Duration::from_millis(500);

fn inner_thread(inner: &Inner) -> MutexGuard<'_, Option<JoinHandle<()>>> {
    inner.thread.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether an event thread was started (and so `stopped` will be set).
fn inner_thread_running(inner: &Inner) -> bool {
    inner
        .thread
        .try_lock()
        .map_or(true, |t| t.as_ref().is_some_and(|t| !t.is_finished()))
}

impl Wl {
    /// Destroys every object made on GPUI's display and flushes; the
    /// connection goes when this is dropped.
    fn destroy(self) {
        for buffer in self.buffers.iter().flatten() {
            buffer.destroy();
        }
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
        self.dmabuf.destroy();
        let _ = self.conn.flush();
    }
}

/// One round trip, waiting no later than `deadline`: a compositor that
/// does not answer cannot hold GPUI's thread.
fn bounded_roundtrip(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> Result<(), AttachError> {
    let done = Arc::new(AtomicBool::new(false));
    let _callback = conn.display().sync(&queue.handle(), Arc::clone(&done));
    loop {
        queue
            .dispatch_pending(state)
            .map_err(|_| AttachError::Connection)?;
        if done.load(Ordering::SeqCst) {
            return Ok(());
        }
        queue.flush().map_err(|_| AttachError::Connection)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(AttachError::Timeout);
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let fd = guard.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let wait = Timespec {
            tv_sec: 0,
            tv_nsec: i64::from(left.min(Duration::from_millis(50)).subsec_nanos()),
        };
        match poll(&mut fds, Some(&wait)) {
            Ok(n) if n > 0 => {
                guard.read().map_err(|_| AttachError::Connection)?;
            }
            _ => drop(guard),
        }
    }
}

/// The video's subsurface under one GPUI window (spike S2), fed with
/// the helper's frames (spike S5b). Cloning gives another handle to the
/// same subsurface.
#[derive(Clone)]
pub struct VideoSurface {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for VideoSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoSurface")
            .field("render_node", &self.inner.render_node)
            .finish_non_exhaustive()
    }
}

/// What the dmabuf feedback events build up.
#[derive(Default)]
struct Collect {
    table: Vec<FormatPair>,
    main: u64,
    current: Tranche,
    tranches: Vec<Tranche>,
    done: bool,
}

struct State {
    inner: Option<Arc<Inner>>,
    collect: Collect,
    /// The registry's globals: name, interface, version.
    globals: Vec<(u32, String, u32)>,
}

impl VideoSurface {
    /// Makes the video's subsurface under `window`'s surface: below it,
    /// desync, taking no input, unmapped until a frame comes. Blocks
    /// for one round trip to the compositor, for its dmabuf feedback.
    ///
    /// The app must call [`VideoSurface::shutdown`] before GPUI's
    /// Wayland connection goes: when the window closes and when the app
    /// quits (ADR 0035).
    ///
    /// # Errors
    ///
    /// [`AttachError`]: not a Wayland window, a global missing, no
    /// feedback, or a main device that is not a render node.
    pub fn attach<W: HasWindowHandle + HasDisplayHandle>(window: &W) -> Result<Self, AttachError> {
        let foreign = crate::ffi::borrow(window)?;
        let conn = foreign.conn;
        let mut queue = conn.new_event_queue::<State>();
        let qh = queue.handle();
        let mut state = State {
            inner: None,
            collect: Collect::default(),
            globals: Vec::new(),
        };
        let registry = conn.display().get_registry(&qh, ());
        let deadline = Instant::now() + FEEDBACK_WAIT;
        bounded_roundtrip(&conn, &mut queue, &mut state, deadline)?;
        let Globals {
            compositor,
            subcompositor,
            viewporter,
            presentation,
            dmabuf,
        } = Globals::bind(&state.globals, &registry, &qh)?;
        let parent = foreign.parent;
        let surface = compositor.create_surface(&qh, ());
        let empty = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let subsurface = subcompositor.get_subsurface(&surface, &parent, &qh, ());
        subsurface.place_below(&parent);
        subsurface.set_desync();
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        let feedback_object = dmabuf.get_surface_feedback(&surface, &qh, ());
        subcompositor.destroy();
        viewporter.destroy();
        let wl = Wl {
            conn: conn.clone(),
            qh,
            compositor,
            dmabuf,
            presentation,
            surface,
            subsurface,
            viewport,
            parent,
            buffers: Default::default(),
            pool: 0,
        };
        // Every error from here on destroys what was made on GPUI's
        // surface, so that a failed attach leaves nothing behind.
        let fail = |wl: Wl, e: AttachError| {
            feedback_object.destroy();
            wl.destroy();
            e
        };
        let mut collected = false;
        while !collected {
            if let Err(e) = bounded_roundtrip(&conn, &mut queue, &mut state, deadline) {
                return Err(fail(wl, e));
            }
            collected = state.collect.done;
            if !collected && Instant::now() >= deadline {
                return Err(fail(wl, AttachError::NoFeedback));
            }
        }
        let main_device = state.collect.main;
        let Some(render_node) = render_node(Path::new("/sys"), main_device) else {
            return Err(fail(wl, AttachError::NotARenderNode));
        };
        feedback_object.destroy();
        // The registry has no destructor request; it goes with the
        // connection.
        drop(registry);
        let feedback = Feedback {
            interface_version: wl.dmabuf.version(),
            main_device,
            main_exporter: frame::channel::main_exporter(main_device),
            tranches: std::mem::take(&mut state.collect.tranches),
        };
        let inner = Inner::new(Some(wl), feedback, render_node);
        state.inner = Some(Arc::clone(&inner));
        let _ = conn.flush();
        drop(conn);
        let thread = std::thread::Builder::new()
            .name("video-events".into())
            .spawn(move || events(queue, state));
        let thread = match thread {
            Ok(thread) => thread,
            Err(e) => {
                let surface = Self { inner };
                surface.shutdown();
                return Err(AttachError::Thread(e));
            }
        };
        *inner_thread(&inner) = Some(thread);
        crate::panic::watch(&inner);
        Ok(Self { inner })
    }

    /// The compositor's main device: the render node the helper must
    /// render on.
    #[must_use]
    pub fn render_node(&self) -> &Path {
        &self.inner.render_node
    }

    /// A sink for a new helper session, for
    /// [`player::HelperPlayer::new`]'s factory. The session before it,
    /// if any, ends.
    #[must_use]
    pub fn sink(&self) -> Box<dyn FrameSink> {
        let mut ctl = self.inner.lock();
        ctl.session += 1;
        ctl.kill = None;
        // Shut down: an inert sink, whose frames go straight back, and
        // no session.
        if !self.inner.shut_down.load(Ordering::SeqCst) {
            let actions = ctl.machine.begin();
            run(&mut ctl, actions);
        }
        Box::new(Sink {
            inner: Arc::clone(&self.inner),
            session: ctl.session,
            size: ctl.size,
        })
    }

    /// From the window's drawing: the video goes at `rect`, in the
    /// window's logical pixels, at `scale` physical pixels to one. The
    /// scale sets the buffer size of the next helper session.
    pub fn place(&self, rect: Rect, scale: f32) {
        let mut ctl = self.inner.lock();
        if !rect.is_empty() {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss,
                reason = "a width in pixels, clamped by buffer_size"
            )]
            let physical = (rect.width as f32 * scale.max(1.0)).round().max(0.0) as u32;
            ctl.size = buffer_size(physical);
        }
        let actions = ctl.machine.place(rect, Instant::now(), &held_readable);
        run(&mut ctl, actions);
    }

    /// From the window's drawing: GPUI is drawing a frame (the
    /// watchdog's clock).
    pub fn painted(&self) {
        let mut ctl = self.inner.lock();
        let actions = ctl.machine.painted(Instant::now());
        run(&mut ctl, actions);
    }

    /// Whether a helper session is on: a sink is out and its helper has
    /// not been killed.
    #[must_use]
    pub fn live(&self) -> bool {
        self.inner.lock().machine.live()
    }

    /// Kills the current session's helper, as the watchdog does, and
    /// stops showing its frames. Nothing without a live session.
    pub fn kill_helper(&self) {
        let mut ctl = self.inner.lock();
        if ctl.kill.is_some() && ctl.machine.live() {
            let actions = ctl.machine.kill();
            run(&mut ctl, actions);
        }
    }

    /// Whether `other` is a handle to the same subsurface.
    #[must_use]
    pub fn same(&self, other: &VideoSurface) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Whether a video frame is on the subsurface.
    #[must_use]
    pub fn showing(&self) -> bool {
        self.inner.lock().machine.mapped()
    }

    /// The counters so far.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.inner.lock().machine.stats()
    }

    /// The protocol error that ended our connection, if one did.
    #[must_use]
    pub fn protocol_error(&self) -> Option<String> {
        let ctl = self.inner.lock();
        let e = ctl.wl.as_ref()?.conn.protocol_error()?;
        Some(format!(
            "{}@{} error {}: {}",
            e.object_interface, e.object_id, e.code, e.message
        ))
    }

    /// Unmaps and destroys the subsurface, stops the event thread and
    /// drops the connection. Sinks still out take no more frames. Safe
    /// to call more than once.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// Whether the subsurface is shut down, by
    /// [`VideoSurface::shutdown`] or by a panic on the thread that made
    /// it (ADR 0035).
    #[must_use]
    pub fn is_shut_down(&self) -> bool {
        self.inner.shut_down.load(Ordering::SeqCst)
    }

    /// Ready each time a frame starts or stops showing, or a session
    /// starts or ends: GPUI draws again then, so that the hole is never
    /// left open over nothing.
    #[must_use]
    pub fn changes(&self) -> async_channel::Receiver<()> {
        self.inner.changes.clone()
    }

    /// A copy of the newest buffer on screen's first plane, for tests
    /// that make it unreadable.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn on_screen_dmabuf(&self) -> Option<OwnedFd> {
        let ctl = self.inner.lock();
        let held = ctl.machine.on_screen()?;
        held.frame.planes().first()?.fd().try_clone().ok()
    }

    /// A surface with no Wayland behind it, for tests: sessions start
    /// and end, frames go straight back, nothing is shown.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn without_wayland() -> Self {
        let inner = Inner::new(
            None,
            Feedback::default(),
            PathBuf::from("/dev/dri/renderD128"),
        );
        crate::panic::watch(&inner);
        Self { inner }
    }
}

/// `/dev/dri/renderD*` for a device number, from `sysfs`: the device
/// itself, or the render node of the same GPU when the compositor names
/// its primary node (`card*`).
fn render_node(sysfs: &Path, device: u64) -> Option<PathBuf> {
    let (major, minor) = (rustix::fs::major(device), rustix::fs::minor(device));
    let dev = sysfs.join(format!("dev/char/{major}:{minor}"));
    let uevent = std::fs::read_to_string(dev.join("uevent")).ok()?;
    let name = uevent.lines().find_map(|l| l.strip_prefix("DEVNAME="))?;
    let file = name.strip_prefix("dri/")?;
    if is_render_name(file) {
        return Some(Path::new("/dev/dri").join(file));
    }
    if !file.starts_with("card") {
        return None;
    }
    let mut renders: Vec<String> = std::fs::read_dir(dev.join("device/drm"))
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| is_render_name(n))
        .collect();
    renders.sort();
    renders.first().map(|n| Path::new("/dev/dri").join(n))
}

fn is_render_name(name: &str) -> bool {
    name.strip_prefix("renderD")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether an event about a buffer of pool `tag.pool` is for the buffers
/// there are now (`pool`; `None` once shut down).
fn for_current_pool(pool: Option<u64>, tag: Tag) -> bool {
    pool == Some(tag.pool)
}

/// Carries out `actions`, in order.
fn run(ctl: &mut Ctl, actions: Vec<Action<Held>>) {
    let now = (ctl.machine.mapped(), ctl.machine.live());
    if now != ctl.told {
        ctl.told = now;
        let _ = ctl.changed.try_send(());
    }
    if actions.is_empty() {
        return;
    }
    let mut kill = false;
    let Ctl { machine, wl, .. } = ctl;
    for action in actions {
        let Some(wl) = wl.as_mut() else {
            // Shut down: only hand-backs are left to do.
            drop(action);
            continue;
        };
        match action {
            Action::Import(slot) => {
                if let Some(held) = machine.waiting(slot) {
                    import(wl, slot, &held.frame);
                }
            }
            Action::Show(slot) => {
                if let Some(buffer) = &wl.buffers[slot] {
                    wl.surface.attach(Some(buffer), 0, 0);
                    wl.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                    wl.surface.commit();
                }
            }
            Action::Unmap => {
                wl.surface.attach(None, 0, 0);
                wl.surface.commit();
            }
            Action::SetSync => wl.subsurface.set_sync(),
            Action::SetDesync => wl.subsurface.set_desync(),
            Action::Place(rect) => {
                wl.subsurface.set_position(rect.x, rect.y);
                // The destination only, never a source: a source outside
                // the buffer is the fatal `out_of_buffer`.
                wl.viewport.set_destination(rect.width, rect.height);
                let region = wl.compositor.create_region(&wl.qh, ());
                region.add(0, 0, rect.width, rect.height);
                wl.surface.set_opaque_region(Some(&region));
                region.destroy();
                wl.surface.commit();
            }
            Action::Hide { x, y } => {
                wl.subsurface.set_position(x, y);
                wl.surface.attach(None, 0, 0);
                wl.surface.commit();
            }
            Action::AppliedFeedback(generation) => {
                wl.presentation
                    .feedback(&wl.parent, &wl.qh, Kind::Applied(generation));
            }
            Action::ParentFeedback => {
                wl.presentation.feedback(&wl.parent, &wl.qh, Kind::Parent);
            }
            Action::DestroyBuffers => {
                for buffer in wl.buffers.iter_mut().filter_map(Option::take) {
                    buffer.destroy();
                }
                wl.pool += 1;
            }
            Action::Release(held) => drop(held),
            Action::Kill => kill = true,
        }
    }
    if let Some(wl) = wl.as_ref() {
        let _ = wl.conn.flush();
    }
    if kill && let Some(helper) = ctl.kill.take() {
        tracing::warn!("stopping the player helper: the watchdog, or asked to");
        // Waiting for the process takes a moment: not under the lock.
        let _ = std::thread::Builder::new()
            .name("video-kill".into())
            .spawn(move || helper.kill());
    }
}

/// One params object per buffer, `create` only: a buffer the compositor
/// cannot import is then `failed`, never a protocol error.
fn import(wl: &Wl, slot: usize, frame: &ValidatedFrame<OwnedFd>) {
    let tag = Tag {
        slot,
        pool: wl.pool,
    };
    let params = wl.dmabuf.create_params(&wl.qh, tag);
    let (hi, lo) = frame.modifier_hi_lo();
    for (i, plane) in (0u32..).zip(frame.planes()) {
        params.add(
            plane.fd().as_fd(),
            i,
            plane.offset(),
            plane.stride(),
            hi,
            lo,
        );
    }
    params.create(
        frame.width(),
        frame.height(),
        frame.fourcc(),
        zwp_linux_buffer_params_v1::Flags::empty(),
    );
}

/// Which buffer: its slot, in which pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tag {
    slot: usize,
    pool: u64,
}

/// A buffer's tag, set once `created` names it.
#[derive(Debug, Default)]
struct BufferTag(AtomicU64);

impl BufferTag {
    const UNSET: u64 = u64::MAX;

    fn set(&self, tag: Tag) {
        // Slots are below 4; pools count up from 0.
        let packed = (tag.pool << 8) | tag.slot as u64;
        self.0.store(packed, Ordering::SeqCst);
    }

    fn get(&self) -> Option<Tag> {
        let packed = self.0.load(Ordering::SeqCst);
        (packed != Self::UNSET).then_some(Tag {
            slot: (packed & 0xff) as usize,
            pool: packed >> 8,
        })
    }
}

/// A sink for one helper session.
struct Sink {
    inner: Arc<Inner>,
    session: u64,
    size: Size,
}

impl Sink {
    /// The lock, if this sink's session is still the current one.
    fn current(&self) -> Option<MutexGuard<'_, Ctl>> {
        let ctl = self.inner.lock();
        let on = ctl.session == self.session && !self.inner.shut_down.load(Ordering::SeqCst);
        on.then_some(ctl)
    }
}

impl FrameSink for Sink {
    fn feedback(&self) -> Feedback {
        self.inner.feedback.clone()
    }

    fn size(&self) -> Size {
        self.size
    }

    fn frame(&mut self, frame: ValidatedFrame<OwnedFd>, release: FrameRelease) {
        // Polled before the lock: a zero-timeout poll per plane.
        let readable = is_readable(&frame);
        let Some(mut ctl) = self.current() else {
            return;
        };
        let slot = frame.slot() as usize;
        let held = Held {
            frame,
            _release: release,
        };
        let actions = ctl.machine.frame(slot, held, readable);
        run(&mut ctl, actions);
    }

    fn reset(&mut self) {
        if let Some(mut ctl) = self.current() {
            let actions = ctl.machine.reset();
            run(&mut ctl, actions);
        }
    }

    fn helper(&mut self, helper: HelperKill) {
        if let Some(mut ctl) = self.current() {
            ctl.kill = Some(helper);
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if let Some(mut ctl) = self.current() {
            ctl.kill = None;
            let actions = ctl.machine.end();
            run(&mut ctl, actions);
        }
    }
}

/// The event thread: our queue, and the machine's timers.
fn events(queue: EventQueue<State>, state: State) {
    let Some(inner) = state.inner.clone() else {
        return;
    };
    serve(queue, state, &inner);
    inner.stopped.store(true, Ordering::SeqCst);
}

fn serve(mut queue: EventQueue<State>, mut state: State, inner: &Inner) {
    while !inner.stop.load(Ordering::SeqCst) {
        if queue.dispatch_pending(&mut state).is_err() {
            tracing::warn!("the video surface's connection failed");
            return;
        }
        let _ = queue.flush();
        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            let tick = Timespec {
                tv_sec: 0,
                tv_nsec: i64::from(TICK.subsec_nanos()),
            };
            let n = poll(&mut fds, Some(&tick)).unwrap_or(0);
            if n > 0 {
                if guard.read().is_err() {
                    tracing::warn!("the video surface's connection failed");
                    return;
                }
            } else {
                drop(guard);
            }
        }
        let mut ctl = inner.lock();
        let actions = ctl.machine.tick(Instant::now(), &held_readable);
        run(&mut ctl, actions);
    }
}

/// What a presentation feedback is for.
#[derive(Clone, Copy, Debug)]
enum Kind {
    /// The watchdog's: GPUI's frame.
    Parent,
    /// The hold's: GPUI's commit with this geometry change.
    Applied(u64),
}

fn dev_t(bytes: &[u8]) -> u64 {
    let mut raw = [0u8; 8];
    let n = bytes.len().min(8);
    raw[..n].copy_from_slice(&bytes[..n]);
    u64::from_ne_bytes(raw)
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_linux_dmabuf_feedback_v1::Event as E;
        let c = &mut state.collect;
        match event {
            E::FormatTable { fd, size } => c.table = format_table(fd, size),
            E::MainDevice { device } => c.main = dev_t(&device),
            E::TrancheTargetDevice { device } => c.current.target_device = dev_t(&device),
            E::TrancheFormats { indices } => {
                for pair in indices.as_chunks::<2>().0 {
                    let i = usize::from(u16::from_ne_bytes(*pair));
                    if let Some(p) = c.table.get(i) {
                        c.current.pairs.push(*p);
                    }
                }
            }
            E::TrancheDone => c.tranches.push(std::mem::take(&mut c.current)),
            E::Done => c.done = true,
            _ => {}
        }
    }
}

/// The feedback's format table: 16 bytes a pair (fourcc, padding,
/// modifier), at most 64 KiB of it read.
fn format_table(fd: OwnedFd, size: u32) -> Vec<FormatPair> {
    use std::os::unix::fs::FileExt;
    const MAX: u32 = 64 * 1024;
    let file = std::fs::File::from(fd);
    let mut bytes = vec![0u8; size.min(MAX) as usize];
    if file.read_exact_at(&mut bytes, 0).is_err() {
        return Vec::new();
    }
    bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|c| {
            let mut fourcc = [0u8; 4];
            fourcc.copy_from_slice(&c[0..4]);
            let mut modifier = [0u8; 8];
            modifier.copy_from_slice(&c[8..16]);
            FormatPair {
                fourcc: u32::from_ne_bytes(fourcc),
                modifier: u64::from_ne_bytes(modifier),
            }
        })
        .collect()
}

impl Dispatch<ZwpLinuxBufferParamsV1, Tag> for State {
    fn event(
        state: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        tag: &Tag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        params.destroy();
        let Some(inner) = &state.inner else {
            return;
        };
        let mut ctl = inner.lock();
        let current = for_current_pool(ctl.wl.as_ref().map(|wl| wl.pool), *tag);
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                if !current {
                    buffer.destroy();
                    return;
                }
                if let Some(t) = buffer.data::<BufferTag>() {
                    t.set(*tag);
                }
                if let Some(wl) = ctl.wl.as_mut()
                    && let Some(old) = wl.buffers[tag.slot].replace(buffer)
                {
                    old.destroy();
                }
                let actions = ctl.machine.created(tag.slot, &held_readable);
                run(&mut ctl, actions);
            }
            zwp_linux_buffer_params_v1::Event::Failed if current => {
                tracing::warn!("the compositor refused a player helper buffer");
                let actions = ctl.machine.failed(tag.slot);
                run(&mut ctl, actions);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, BufferTag(AtomicU64::new(BufferTag::UNSET))),
    ]);
}

impl Dispatch<WlBuffer, BufferTag> for State {
    fn event(
        state: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        tag: &BufferTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (wl_buffer::Event::Release, Some(inner), Some(tag)) = (event, &state.inner, tag.get())
        else {
            return;
        };
        let mut ctl = inner.lock();
        if for_current_pool(ctl.wl.as_ref().map(|wl| wl.pool), tag) {
            let actions = ctl.machine.released(tag.slot);
            run(&mut ctl, actions);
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
        let done = matches!(
            event,
            wp_presentation_feedback::Event::Presented { .. }
                | wp_presentation_feedback::Event::Discarded
        );
        let (true, Some(inner)) = (done, &state.inner) else {
            return;
        };
        let mut ctl = inner.lock();
        match *kind {
            Kind::Parent => ctl.machine.parent_presented(),
            Kind::Applied(generation) => {
                let actions = ctl.machine.applied(generation);
                run(&mut ctl, actions);
            }
        }
    }

    wayland_client::event_created_child!(State, WpPresentationFeedback, []);
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => state.globals.push((name, interface, version)),
            wl_registry::Event::GlobalRemove { name } => {
                state.globals.retain(|g| g.0 != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, Arc<AtomicBool>> for State {
    fn event(
        _: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            done.store(true, Ordering::SeqCst);
        }
    }
}

/// Objects whose events the importer does not need.
macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(
                _: &mut Self,
                _: &$t,
                _: <$t as Proxy>::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

no_events!(
    WlCompositor,
    WlSubcompositor,
    WlSubsurface,
    WlRegion,
    WlSurface,
    WpViewporter,
    WpViewport,
    WpPresentation,
    ZwpLinuxDmabufV1
);

#[cfg(test)]
mod tests;
