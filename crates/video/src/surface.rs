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
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_registry::WlRegistry,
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
}

struct Inner {
    ctl: Mutex<Ctl>,
    feedback: Feedback,
    render_node: PathBuf,
    stop: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Ctl> {
        self.ctl.lock().unwrap_or_else(PoisonError::into_inner)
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
        let (globals, mut queue) =
            registry_queue_init::<State>(&conn).map_err(|_| AttachError::Connection)?;
        let qh = queue.handle();
        let missing = |name: &'static str| move |_| AttachError::Missing(name);
        let compositor: WlCompositor = globals
            .bind(&qh, 4..=6, ())
            .map_err(missing("wl_compositor"))?;
        let subcompositor: WlSubcompositor = globals
            .bind(&qh, 1..=1, ())
            .map_err(missing("wl_subcompositor"))?;
        let viewporter: WpViewporter = globals
            .bind(&qh, 1..=1, ())
            .map_err(missing("wp_viewporter"))?;
        let presentation: WpPresentation = globals
            .bind(&qh, 1..=2, ())
            .map_err(missing("wp_presentation"))?;
        // Version 4 at least: per-surface feedback (ADR 0032).
        let dmabuf: ZwpLinuxDmabufV1 = globals
            .bind(&qh, 4..=5, ())
            .map_err(missing("zwp_linux_dmabuf_v1 version 4"))?;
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

        let mut state = State {
            inner: None,
            collect: Collect::default(),
        };
        let deadline = Instant::now() + FEEDBACK_WAIT;
        while !state.collect.done {
            if Instant::now() > deadline {
                return Err(AttachError::NoFeedback);
            }
            queue
                .roundtrip(&mut state)
                .map_err(|_| AttachError::Connection)?;
        }
        feedback_object.destroy();
        let main_device = state.collect.main;
        let feedback = Feedback {
            interface_version: dmabuf.version(),
            main_device,
            main_exporter: frame::channel::main_exporter(main_device),
            tranches: std::mem::take(&mut state.collect.tranches),
        };
        let render_node = render_node(main_device).ok_or(AttachError::NotARenderNode)?;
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
        let inner = Arc::new(Inner {
            ctl: Mutex::new(Ctl {
                machine: Machine::default(),
                wl: Some(wl),
                session: 0,
                kill: None,
                size: buffer_size(1280),
            }),
            feedback,
            render_node,
            stop: AtomicBool::new(false),
            thread: Mutex::new(None),
        });
        state.inner = Some(Arc::clone(&inner));
        let _ = conn.flush();
        drop(conn);
        let thread = std::thread::Builder::new()
            .name("video-events".into())
            .spawn(move || events(queue, state))
            .map_err(AttachError::Thread)?;
        *inner.thread.lock().unwrap_or_else(PoisonError::into_inner) = Some(thread);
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
        let actions = ctl.machine.begin();
        run(&mut ctl, actions);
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
        self.inner.stop.store(true, Ordering::SeqCst);
        let thread = self
            .inner
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        let mut ctl = self.inner.lock();
        let actions = ctl.machine.end();
        run(&mut ctl, actions);
        ctl.kill = None;
        if let Some(wl) = ctl.wl.take() {
            for buffer in wl.buffers.iter().flatten() {
                buffer.destroy();
            }
            wl.viewport.destroy();
            wl.subsurface.destroy();
            wl.surface.destroy();
            wl.dmabuf.destroy();
            let _ = wl.conn.flush();
        }
    }
}

/// `/dev/dri/renderD*` for a device number, from sysfs.
fn render_node(device: u64) -> Option<PathBuf> {
    let (major, minor) = (rustix::fs::major(device), rustix::fs::minor(device));
    let uevent = std::fs::read_to_string(format!("/sys/dev/char/{major}:{minor}/uevent")).ok()?;
    let name = uevent.lines().find_map(|l| l.strip_prefix("DEVNAME="))?;
    let node = Path::new("/dev").join(name);
    let ok = node.parent() == Some(Path::new("/dev/dri"))
        && node
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("renderD"));
    ok.then_some(node)
}

/// Carries out `actions`, in order.
fn run(ctl: &mut Ctl, actions: Vec<Action<Held>>) {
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
            Action::Place { rect, reattach } => {
                wl.subsurface.set_position(rect.x, rect.y);
                // The destination only, never a source: a source outside
                // the buffer is the fatal `out_of_buffer`.
                wl.viewport.set_destination(rect.width, rect.height);
                let region = wl.compositor.create_region(&wl.qh, ());
                region.add(0, 0, rect.width, rect.height);
                wl.surface.set_opaque_region(Some(&region));
                region.destroy();
                if let Some(buffer) = reattach.and_then(|s| wl.buffers[s].as_ref()) {
                    wl.surface.attach(Some(buffer), 0, 0);
                    wl.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                }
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
        tracing::warn!("the compositor is waiting on the player helper's buffer; stopping it");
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
        (ctl.session == self.session && ctl.wl.is_some()).then_some(ctl)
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
fn events(mut queue: EventQueue<State>, mut state: State) {
    let Some(inner) = state.inner.clone() else {
        return;
    };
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
        let current = ctl.wl.as_ref().is_some_and(|wl| wl.pool == tag.pool);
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
        if ctl.wl.as_ref().is_some_and(|wl| wl.pool == tag.pool) {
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
