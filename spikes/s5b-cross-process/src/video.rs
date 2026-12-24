// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! S2's video subsurface, fed by another process: the helper renders,
//! this side only validates, imports, attaches and forwards releases.
//!
//! Threads:
//! - GPUI main thread: places the subsurface from the layout (`place`).
//! - receive thread: reads the helper's socket; validates and imports
//!   each pool buffer once (`create`, never `create_immed`), and for each
//!   "frame ready" waits on its fence (unless told not to), then
//!   attaches and commits the slot's `wl_buffer`.
//! - Wayland event thread: our own queue on GPUI's `wl_display`:
//!   feedback, `created`/`failed`, presentation, and `wl_buffer.release`,
//!   which it forwards to the helper at once.
//!
//! Geometry: the pool has a fixed size (the video's), and the
//! compositor scales it with `wp_viewport`. A geometry change is S2's
//! sync/hold: sync mode, new position and viewport destination committed
//! on the subsurface (cached), GPUI's next commit applies both with its
//! own content, and until that commit is presented no video frame is
//! committed (each frame that arrives meanwhile is released straight back
//! to the helper). The helper is not on that path at all.
//!
//! Helper death (EOF, a malformed message, a rejected buffer): the
//! subsurface is unmapped, every `wl_buffer` destroyed, the helper killed
//! by PID if it still runs. GPUI's window and connection carry on.

use std::{
    ffi::c_void,
    os::fd::{AsFd, OwnedFd},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
use s5b_cross_process::proto::{self, FromHelper};
use s5d_dmabuf_validate::validate::{self, FdFacts, Feedback, Policy, Tranche};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::WlCompositor,
        wl_region::WlRegion,
        wl_registry::WlRegistry,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
        zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    },
    presentation_time::client::{
        wp_presentation::{self, WpPresentation},
        wp_presentation_feedback::{self, WpPresentationFeedback},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

const HOLD_LIMIT: Duration = Duration::from_millis(100);
const POOL_MAX: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Geometry {
    fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// How to start the helper.
#[derive(Clone, Debug)]
pub struct HelperSpec {
    pub exe: PathBuf,
    pub file: String,
    pub size: (u32, u32),
    pub pool: u32,
    pub hwdec: String,
    pub ignore_release: bool,
    pub report: Option<String>,
    /// S5e: passed to the helper as they are (`--swap present`, `--mpv
    /// K=V`, ...).
    pub extra: Vec<String>,
}

/// One presented video frame, all times CLOCK_MONOTONIC ns.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rec {
    pub seq: u64,
    pub rendered: u64,
    pub received: u64,
    pub fenced: u64,
    pub committed: u64,
    pub presented: u64,
}

#[derive(Default)]
pub struct Stats {
    pub clock_id: u32,
    pub presented: Vec<Rec>,
    pub discarded: u64,
    pub zero_copy: u64,
    pub parent_presented: Vec<u64>,
    pub received: u64,
    pub committed: u64,
    pub held_drops: u64,
    pub unmapped_drops: u64,
    /// Fence already signalled when the frame message arrived.
    pub fence_signalled_at_receive: u64,
    pub fence_wait_ms: Vec<f64>,
    pub fence_timeouts: u64,
    pub releases_forwarded: u64,
    pub buffers_created: u64,
    pub buffers_failed: u64,
    pub rejected: Vec<String>,
    pub geometry_changes: u64,
    pub hold_ms: Vec<f64>,
    pub hold_timeouts: u64,
    pub helper_pid: Option<u32>,
    pub helper_gone: Option<(Instant, String)>,
    pub spawned: Option<Instant>,
    pub spawned_ns: u64,
    /// Frames that arrived for a slot the compositor had not released
    /// yet: the helper rendered into a buffer that may be on screen.
    pub early_reuse: u64,
    /// Mitigation counters: frames not committed because their buffer
    /// was not ready, and geometry changes done without sync mode
    /// because the buffer on screen was not ready.
    pub not_ready_drops: u64,
    pub sync_skipped: u64,
    /// Frames whose buffer was not ready when they arrived, mitigation
    /// or not.
    pub not_ready_at_receive: u64,
    /// S5e: frames shown again at the helper's request (`TNRP`).
    pub repeats: u64,
    pub errors: Vec<String>,
}

#[derive(Default)]
struct Slot {
    buffer: Option<WlBuffer>,
    failed: bool,
    /// Sequence number of the frame last attached from this slot.
    seq: u64,
    /// Attached and not yet released by the compositor.
    held: bool,
    /// The plane fds, kept to check readiness (no pending write fence).
    fds: Vec<OwnedFd>,
}

impl Slot {
    /// The dmabuf has no unsignalled write fence: what niri's dmabuf
    /// blocker waits for before it applies a commit (`POLLIN` on the
    /// dmabuf fd).
    fn ready(&self, timeout_ms: i64) -> bool {
        let Some(fd) = self.fds.first() else {
            return false;
        };
        let mut pf = [PollFd::new(fd, PollFlags::IN)];
        let t = Timespec {
            tv_sec: 0,
            tv_nsec: timeout_ms * 1_000_000,
        };
        poll(&mut pf, Some(&t)).unwrap_or(0) > 0
    }
}

#[derive(Default)]
struct Ctl {
    slots: [Slot; POOL_MAX],
    geometry: Option<Geometry>,
    geometry_gen: u64,
    hold_since: Option<Instant>,
    /// A buffer is on the subsurface: only then is there anything a
    /// geometry change could tear.
    ready: bool,
    /// The slot last attached, to re-attach after an unmap.
    current: Option<usize>,
    gone: bool,
    quit: bool,
}

struct Shared {
    ctl: Mutex<Ctl>,
    cv: Condvar,
    stats: Mutex<Stats>,
    sock: OwnedFd,
}

impl Shared {
    fn release_hold(&self, subsurface: &WlSubsurface, conn: &Connection, by_timeout: bool) {
        let mut ctl = self.ctl.lock().unwrap();
        let Some(since) = ctl.hold_since.take() else {
            return;
        };
        subsurface.set_desync();
        let _ = conn.flush();
        drop(ctl);
        let mut s = self.stats.lock().unwrap();
        s.hold_ms.push(since.elapsed().as_secs_f64() * 1000.0);
        if by_timeout {
            s.hold_timeouts += 1;
        }
    }

    /// S5e: tells the helper what became of frame `seq`, so it can
    /// report the swap to mpv at the real presentation.
    fn forward_fate(&self, fate: u32, seq: u64, presented_ns: u64, refresh_ns: u32) {
        let p = proto::Presented {
            fate,
            seq,
            presented_ns,
            refresh_ns,
        };
        let _ = proto::send_presented(self.sock.as_fd(), &p);
    }

    fn forward_release(&self, slot: u32) {
        let seq = {
            let mut ctl = self.ctl.lock().unwrap();
            ctl.slots[slot as usize].held = false;
            ctl.slots[slot as usize].seq
        };
        if proto::send_release(self.sock.as_fd(), slot, seq).is_ok() {
            self.stats.lock().unwrap().releases_forwarded += 1;
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Video(Rec),
    Parent,
    Applied(u64),
}

struct State {
    shared: Arc<Shared>,
    subsurface: WlSubsurface,
    // Feedback being collected.
    table: Vec<(u32, u64)>,
    main: u64,
    cur: Tranche,
    tranches: Vec<Tranche>,
    fb_done: bool,
}

/// `--trace-place`: one stderr line per geometry change.
pub static TRACE_PLACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct VideoSurface {
    conn: Connection,
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    region_source: WlCompositor,
    parent: WlSurface,
    presentation: WpPresentation,
    qh: QueueHandle<State>,
    shared: Arc<Shared>,
    current: Mutex<Option<Geometry>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    stop: Arc<AtomicBool>,
    down: AtomicBool,
    helper: Arc<Mutex<Option<Child>>>,
    readiness_check: bool,
    pub node: String,
}

fn dev_t(bytes: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    let n = bytes.len().min(8);
    a[..n].copy_from_slice(&bytes[..n]);
    u64::from_ne_bytes(a)
}

/// `/dev/dri/<name>` for a device number, from sysfs.
fn node_for(dev: u64) -> Option<String> {
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    let u = std::fs::read_to_string(format!("/sys/dev/char/{major}:{minor}/uevent")).ok()?;
    u.lines()
        .find_map(|l| l.strip_prefix("DEVNAME=").map(|n| format!("/dev/{n}")))
}

fn facts(fd: &OwnedFd) -> FdFacts {
    let st = rustix::fs::fstat(fd).ok();
    let sfs = rustix::fs::fstatfs(fd).ok();
    let seek_end = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0)).ok();
    let _ = rustix::fs::seek(fd, rustix::fs::SeekFrom::Start(0));
    FdFacts {
        file_type: st.map(|s| s.st_mode & libc::S_IFMT).unwrap_or(0),
        fs_magic: sfs.map(|s| s.f_type as u64).unwrap_or(0),
        seek_end,
    }
}

impl VideoSurface {
    pub fn new(
        window: &gpui::Window,
        spec: HelperSpec,
        fence_wait: bool,
        readiness_check: bool,
    ) -> Result<Self, String> {
        let (display_ptr, surface_ptr) = raw_handles(window)?;
        // SAFETY: GPUI's wl_display stays connected until GPUI quits;
        // `shutdown()` stops both our threads before that (S2's rule).
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        // SAFETY: GPUI's live wl_surface proxy for this window.
        let parent_id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface_ptr.cast()) }
            .map_err(|_| "GPUI's window handle is not a wl_surface")?;
        let parent = WlSurface::from_id(&conn, parent_id).map_err(|e| e.to_string())?;

        let (globals, mut queue) =
            registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).map_err(|e| e.to_string())?;
        let subcompositor: WlSubcompositor =
            globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let presentation: WpPresentation =
            globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let dmabuf: ZwpLinuxDmabufV1 = globals
            .bind(&qh, 4..=5, ())
            .map_err(|e| format!("zwp_linux_dmabuf_v1 v4+ is required: {e}"))?;

        let surface = compositor.create_surface(&qh, ());
        let empty = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let subsurface = subcompositor.get_subsurface(&surface, &parent, &qh, ());
        subsurface.place_below(&parent);
        subsurface.set_desync();
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        // The subsurface's own feedback: what the compositor wants for
        // buffers on this surface (S5d: validate against it).
        let fb_obj = dmabuf.get_surface_feedback(&surface, &qh, ());

        let (ours, theirs) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| e.to_string())?;
        let shared = Arc::new(Shared {
            ctl: Mutex::new(Ctl::default()),
            cv: Condvar::new(),
            stats: Mutex::new(Stats::default()),
            sock: ours,
        });
        let mut state = State {
            shared: shared.clone(),
            subsurface: subsurface.clone(),
            table: Vec::new(),
            main: 0,
            cur: Tranche::default(),
            tranches: Vec::new(),
            fb_done: false,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !state.fb_done {
            if Instant::now() > deadline {
                return Err("no dmabuf feedback for the subsurface".into());
            }
            queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
        }
        let feedback = Feedback {
            interface_version: dmabuf.version(),
            main_device: state.main,
            tranches: std::mem::take(&mut state.tranches),
        };
        let node = node_for(feedback.main_device)
            .ok_or_else(|| format!("no node for device {:#x}", feedback.main_device))?;
        // This spike only ever renders and imports on the NVIDIA GPU, on
        // a render node: refuse anything else rather than fall back.
        let dev = feedback.main_device;
        let driver = std::fs::read_link(format!(
            "/sys/dev/char/{}:{}/device/driver",
            libc::major(dev),
            libc::minor(dev)
        ))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        if driver.as_deref() != Some("nvidia") || !node.starts_with("/dev/dri/renderD") {
            return Err(format!(
                "the compositor's main device is {node} (driver {driver:?}); this spike only runs on the NVIDIA render node"
            ));
        }

        // The helper renders on the compositor's main device.
        let mut cmd = Command::new(&spec.exe);
        cmd.args([
            "--node",
            &node,
            "--file",
            &spec.file,
            "--size",
            &format!("{}x{}", spec.size.0, spec.size.1),
            "--pool",
            &spec.pool.to_string(),
            "--hwdec",
            &spec.hwdec,
        ]);
        if spec.ignore_release {
            cmd.arg("--ignore-release");
        }
        if let Some(r) = &spec.report {
            cmd.args(["--report", r]);
        }
        cmd.args(&spec.extra);
        let child = cmd
            .stdin(Stdio::from(theirs))
            .spawn()
            .map_err(|e| format!("spawn helper: {e}"))?;
        {
            let mut s = shared.stats.lock().unwrap();
            s.helper_pid = Some(child.id());
            s.spawned = Some(Instant::now());
            s.spawned_ns = proto::monotonic_ns();
        }
        let helper = Arc::new(Mutex::new(Some(child)));

        let stop = Arc::new(AtomicBool::new(false));
        let events = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("wl-events".into())
                .spawn(move || event_loop(queue, state, &stop))
                .map_err(|e| e.to_string())?
        };
        let recv = Receiver {
            conn: conn.clone(),
            surface: surface.clone(),
            subsurface: subsurface.clone(),
            presentation: presentation.clone(),
            dmabuf,
            qh: qh.clone(),
            shared: shared.clone(),
            feedback,
            policy: Policy {
                expected_size: Some(spec.size),
                pool_slots: spec.pool.min(POOL_MAX as u32),
                ..Policy::default()
            },
            fence_wait,
            readiness_check,
            helper: helper.clone(),
        };
        let recv_thread = std::thread::Builder::new()
            .name("video-recv".into())
            .spawn(move || recv.run())
            .map_err(|e| e.to_string())?;
        let _ = fb_obj;
        conn.flush().map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            surface,
            subsurface,
            viewport,
            region_source: compositor,
            parent,
            presentation,
            qh,
            shared,
            current: Mutex::new(None),
            threads: Mutex::new(vec![recv_thread, events]),
            stop,
            down: AtomicBool::new(false),
            helper,
            readiness_check,
            node,
        })
    }

    pub fn stats(&self) -> std::sync::MutexGuard<'_, Stats> {
        self.shared.stats.lock().unwrap()
    }

    /// Whether GPUI's connection is still healthy (no protocol error).
    pub fn connection_error(&self) -> Option<String> {
        self.conn.protocol_error().map(|e| {
            format!(
                "{}@{} code {}: {}",
                e.object_interface, e.object_id, e.code, e.message
            )
        })
    }

    /// From GPUI's paint: the video element's bounds, logical px.
    pub fn place(&self, g: Geometry) {
        if self.down.load(Ordering::Relaxed) {
            return;
        }
        let mut current = self.current.lock().unwrap();
        if *current == Some(g) {
            return;
        }
        *current = Some(g);
        drop(current);
        let mut ctl = self.shared.ctl.lock().unwrap();
        if ctl.gone {
            return;
        }
        // Sync mode makes GPUI's next commit wait for the subsurface's
        // state. If the buffer on screen is not ready (a write fence that
        // has not signalled), that wait could be forever: then change the
        // geometry in desync mode and accept a frame of mismatch.
        let mut sync = ctl.ready;
        if sync
            && self.readiness_check
            && let Some(s) = ctl.current
            && !ctl.slots[s].ready(0)
        {
            sync = false;
            self.shared.stats.lock().unwrap().sync_skipped += 1;
        }
        if TRACE_PLACE.load(Ordering::Relaxed) {
            let cur = ctl.current;
            let ready = cur.map(|s| ctl.slots[s].ready(0));
            let seq = cur.map(|s| ctl.slots[s].seq);
            eprintln!(
                "place t={} current={cur:?} seq={seq:?} ready={ready:?} sync={sync}",
                proto::monotonic_ns()
            );
        }
        if sync {
            self.subsurface.set_sync();
            ctl.hold_since = Some(Instant::now());
        }
        self.subsurface.set_position(g.x, g.y);
        if g.is_empty() {
            // A zero-size viewport is a protocol error: unmap instead.
            self.surface.attach(None, 0, 0);
        } else {
            // Destination only, never a source rectangle: a source that
            // does not fit the buffer is the fatal out_of_buffer error,
            // and the buffer size is the helper's to choose.
            self.viewport.set_destination(g.w, g.h);
            let region = self.region_source.create_region(&self.qh, ());
            region.add(0, 0, g.w, g.h);
            self.surface.set_opaque_region(Some(&region));
            region.destroy();
            let was_empty = ctl.geometry.is_none_or(|o| o.is_empty());
            if was_empty
                && let Some(s) = ctl.current
                && let Some(b) = &ctl.slots[s].buffer
            {
                self.surface.attach(Some(b), 0, 0);
            }
        }
        self.surface.commit();
        ctl.geometry = Some(g);
        ctl.geometry_gen += 1;
        if sync {
            self.presentation
                .feedback(&self.parent, &self.qh, Kind::Applied(ctl.geometry_gen));
        }
        let _ = self.conn.flush();
        drop(ctl);
        self.shared.stats.lock().unwrap().geometry_changes += 1;
    }

    /// Feedback on GPUI's next commit (the overlay's frame rate, and proof
    /// that the window still presents after the helper died).
    pub fn parent_feedback(&self) {
        if !self.down.load(Ordering::Relaxed) {
            self.presentation
                .feedback(&self.parent, &self.qh, Kind::Parent);
        }
    }

    /// Test hook: ask the helper for a frame whose buffer stays not
    /// ready for `ms`.
    pub fn send_hostile(&self, ms: u32, mode: proto::HostileMode) -> bool {
        proto::send_hostile(self.shared.sock.as_fd(), ms, mode).is_ok()
    }

    /// Kills the helper by the PID we started it with.
    pub fn kill_helper(&self) -> Option<u32> {
        let mut h = self.helper.lock().unwrap();
        let child = h.as_mut()?;
        let pid = child.id();
        let _ = child.kill();
        let _ = child.wait();
        *h = None;
        Some(pid)
    }

    /// Waits for the helper to exit on its own (end of file).
    pub fn wait_helper(&self, timeout: Duration) -> Option<String> {
        let t = Instant::now();
        while t.elapsed() < timeout {
            let mut h = self.helper.lock().unwrap();
            match h.as_mut().map(|c| c.try_wait()) {
                Some(Ok(Some(st))) => {
                    *h = None;
                    return Some(st.to_string());
                }
                None => return Some("already gone".into()),
                _ => {}
            }
            drop(h);
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    pub fn shutdown(&self) {
        if self.down.swap(true, Ordering::SeqCst) {
            return;
        }
        // Tell the helper first (it sees EOF and writes its report), then
        // kill it if it has not gone within 500 ms.
        self.shared.ctl.lock().unwrap().quit = true;
        self.shared.cv.notify_all();
        let _ = rustix::net::shutdown(&self.shared.sock, rustix::net::Shutdown::Both);
        self.wait_helper(Duration::from_millis(1000));
        self.kill_helper();
        let mut threads = self.threads.lock().unwrap();
        if !threads.is_empty() {
            let _ = threads.remove(0).join();
        }
        {
            let mut ctl = self.shared.ctl.lock().unwrap();
            for s in ctl.slots.iter_mut() {
                if let Some(b) = s.buffer.take() {
                    b.destroy();
                }
            }
        }
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
        let _ = self.conn.flush();
        self.stop.store(true, Ordering::SeqCst);
        for th in threads.drain(..) {
            let _ = th.join();
        }
    }
}

impl Drop for VideoSurface {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Receiver {
    readiness_check: bool,
    conn: Connection,
    surface: WlSurface,
    subsurface: WlSubsurface,
    presentation: WpPresentation,
    dmabuf: ZwpLinuxDmabufV1,
    qh: QueueHandle<State>,
    shared: Arc<Shared>,
    feedback: Feedback,
    policy: Policy,
    fence_wait: bool,
    helper: Arc<Mutex<Option<Child>>>,
}

impl Receiver {
    fn run(&self) {
        let why = self.serve();
        self.end_session(&why);
    }

    /// The helper session ends: unmap, drop every buffer, kill the
    /// helper if it still runs. The window is untouched.
    fn end_session(&self, why: &str) {
        let mut ctl = self.shared.ctl.lock().unwrap();
        if !ctl.quit {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
        }
        for s in ctl.slots.iter_mut() {
            if let Some(b) = s.buffer.take() {
                b.destroy();
            }
            s.fds.clear();
        }
        ctl.gone = true;
        ctl.ready = false;
        let quitting = ctl.quit;
        let _ = self.conn.flush();
        drop(ctl);
        // On shutdown, `shutdown()` gives the helper time to exit itself.
        if !quitting && let Some(mut c) = self.helper.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.shared.stats.lock().unwrap().helper_gone = Some((Instant::now(), why.to_string()));
    }

    fn serve(&self) -> String {
        loop {
            if self.shared.ctl.lock().unwrap().quit {
                return "shutdown".into();
            }
            // Ends a hold whose feedback never came.
            let since = self.shared.ctl.lock().unwrap().hold_since;
            if since.is_some_and(|s| s.elapsed() > HOLD_LIMIT) {
                self.shared.release_hold(&self.subsurface, &self.conn, true);
            }
            let mut pf = [PollFd::new(&self.shared.sock, PollFlags::IN)];
            let ready = poll(
                &mut pf,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 20_000_000,
                }),
            );
            match ready {
                Ok(0) => continue,
                Ok(_) => {}
                Err(e) => return format!("poll: {e}"),
            }
            let msg = match proto::recv_from_helper(self.shared.sock.as_fd()) {
                Ok(Some(m)) => m,
                Ok(None) => return "helper closed the socket".into(),
                // A helper that dies with data unread on its side resets
                // the connection: that is the same "gone", not a bad message.
                Err(proto::ProtoError::Io(rustix::io::Errno::CONNRESET)) => {
                    return "helper closed the socket (reset)".into();
                }
                Err(e) => return format!("bad message: {e}"),
            };
            match msg {
                FromHelper::Buffer {
                    msg,
                    fds,
                    fds_truncated,
                } => {
                    let fd_facts: Vec<FdFacts> = fds.iter().map(facts).collect();
                    let valid = match validate::validate(
                        &msg,
                        &fd_facts,
                        fds_truncated,
                        &self.feedback,
                        &self.policy,
                    ) {
                        Ok(v) => v,
                        Err(r) => {
                            let why = format!("slot {}: {r:?}", msg.slot);
                            self.shared.stats.lock().unwrap().rejected.push(why.clone());
                            return format!("rejected buffer {why}");
                        }
                    };
                    let slot = valid.slot as usize;
                    if self.shared.ctl.lock().unwrap().slots[slot].buffer.is_some() {
                        return format!("slot {slot} sent twice");
                    }
                    // One params object per buffer, `create` only: an
                    // import failure is then `failed`, never fatal.
                    let params = self.dmabuf.create_params(&self.qh, valid.slot);
                    for (i, p) in valid.planes.iter().enumerate() {
                        params.add(
                            fds[p.fd_index].as_fd(),
                            i as u32,
                            p.offset,
                            p.stride,
                            (valid.modifier >> 32) as u32,
                            valid.modifier as u32,
                        );
                    }
                    params.create(
                        valid.width,
                        valid.height,
                        valid.fourcc,
                        zwp_linux_buffer_params_v1::Flags::empty(),
                    );
                    let _ = self.conn.flush();
                    self.shared.ctl.lock().unwrap().slots[slot].fds = fds;
                }
                FromHelper::Frame { frame, fence } => {
                    let received = proto::monotonic_ns();
                    let slot = frame.slot as usize;
                    if slot >= self.policy.pool_slots as usize {
                        return format!("frame for slot {slot}");
                    }
                    // The buffer may still be on its way back from the
                    // compositor (`created` is asynchronous).
                    {
                        let ctl = self.shared.ctl.lock().unwrap();
                        let (ctl, _) = self
                            .shared
                            .cv
                            .wait_timeout_while(ctl, Duration::from_millis(200), |c| {
                                c.slots[slot].buffer.is_none() && !c.slots[slot].failed && !c.quit
                            })
                            .unwrap();
                        if ctl.slots[slot].failed {
                            return format!("slot {slot} failed to import");
                        }
                        if ctl.slots[slot].buffer.is_none() {
                            return format!("slot {slot} never imported");
                        }
                    }
                    let mut stats_wait = None;
                    let mut signalled = false;
                    if let Some(f) = &fence {
                        let mut pf = [PollFd::new(f, PollFlags::IN)];
                        let zero = Timespec {
                            tv_sec: 0,
                            tv_nsec: 0,
                        };
                        signalled = poll(&mut pf, Some(&zero)).unwrap_or(0) > 0;
                        if self.fence_wait && !signalled {
                            let t = Instant::now();
                            let mut pf = [PollFd::new(f, PollFlags::IN)];
                            let r = poll(
                                &mut pf,
                                Some(&Timespec {
                                    tv_sec: 0,
                                    tv_nsec: 100_000_000,
                                }),
                            )
                            .unwrap_or(0);
                            stats_wait = Some((t.elapsed().as_secs_f64() * 1000.0, r == 0));
                        }
                    }
                    let fenced = proto::monotonic_ns();
                    {
                        let mut s = self.shared.stats.lock().unwrap();
                        s.received += 1;
                        if signalled {
                            s.fence_signalled_at_receive += 1;
                        }
                        if let Some((ms, timed_out)) = stats_wait {
                            s.fence_wait_ms.push(ms);
                            if timed_out {
                                s.fence_timeouts += 1;
                            }
                        }
                    }
                    let mut ctl = self.shared.ctl.lock().unwrap();
                    if ctl.quit {
                        return "shutdown".into();
                    }
                    let unmapped = ctl.geometry.is_none_or(|g| g.is_empty());
                    if ctl.hold_since.is_some() || unmapped {
                        // Not shown: straight back to the helper.
                        drop(ctl);
                        let _ =
                            proto::send_release(self.shared.sock.as_fd(), frame.slot, frame.seq);
                        self.shared
                            .forward_fate(proto::FATE_DROPPED, frame.seq, 0, 0);
                        let mut s = self.shared.stats.lock().unwrap();
                        if unmapped {
                            s.unmapped_drops += 1;
                        } else {
                            s.held_drops += 1;
                        }
                        continue;
                    }
                    let ready_now = ctl.slots[slot].ready(0);
                    if !ready_now {
                        self.shared.stats.lock().unwrap().not_ready_at_receive += 1;
                    }
                    if self.readiness_check && !ready_now && !ctl.slots[slot].ready(2) {
                        drop(ctl);
                        let _ =
                            proto::send_release(self.shared.sock.as_fd(), frame.slot, frame.seq);
                        self.shared
                            .forward_fate(proto::FATE_DROPPED, frame.seq, 0, 0);
                        self.shared.stats.lock().unwrap().not_ready_drops += 1;
                        continue;
                    }
                    let buffer = ctl.slots[slot].buffer.clone().unwrap();
                    let early = ctl.slots[slot].held;
                    ctl.slots[slot].seq = frame.seq;
                    ctl.slots[slot].held = true;
                    self.surface.attach(Some(&buffer), 0, 0);
                    self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                    let committed = proto::monotonic_ns();
                    self.presentation.feedback(
                        &self.surface,
                        &self.qh,
                        Kind::Video(Rec {
                            seq: frame.seq,
                            rendered: frame.rendered_ns,
                            received,
                            fenced,
                            committed,
                            presented: 0,
                        }),
                    );
                    self.surface.commit();
                    ctl.ready = true;
                    ctl.current = Some(slot);
                    let _ = self.conn.flush();
                    drop(ctl);
                    let mut s = self.shared.stats.lock().unwrap();
                    s.committed += 1;
                    if early {
                        s.early_reuse += 1;
                    }
                    // The fence drops here; the compositor never sees it
                    // (niri has no explicit sync).
                }
                FromHelper::Repeat(seq) => {
                    // S5e: the same picture for one more refresh. Re-attach
                    // the buffer on screen with damage, so the compositor
                    // repaints and presentation feedback comes back.
                    let ctl = self.shared.ctl.lock().unwrap();
                    let unmapped = ctl.geometry.is_none_or(|g| g.is_empty());
                    let Some(slot) = ctl
                        .current
                        .filter(|_| !unmapped && ctl.hold_since.is_none())
                    else {
                        drop(ctl);
                        self.shared.forward_fate(proto::FATE_DROPPED, seq, 0, 0);
                        continue;
                    };
                    let buffer = ctl.slots[slot].buffer.clone().unwrap();
                    self.surface.attach(Some(&buffer), 0, 0);
                    self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                    let now = proto::monotonic_ns();
                    self.presentation.feedback(
                        &self.surface,
                        &self.qh,
                        Kind::Video(Rec {
                            seq,
                            rendered: now,
                            received: now,
                            fenced: now,
                            committed: now,
                            presented: 0,
                        }),
                    );
                    self.surface.commit();
                    let _ = self.conn.flush();
                    drop(ctl);
                    self.shared.stats.lock().unwrap().repeats += 1;
                }
            }
        }
    }
}

fn event_loop(mut queue: EventQueue<State>, mut state: State, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        if let Err(e) = queue.dispatch_pending(&mut state) {
            state
                .shared
                .stats
                .lock()
                .unwrap()
                .errors
                .push(format!("wayland: {e}"));
            return;
        }
        let _ = queue.flush();
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let conn_fd = guard.connection_fd();
        let mut pf = [PollFd::new(&conn_fd, PollFlags::IN)];
        let n = poll(
            &mut pf,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            }),
        )
        .unwrap_or(0);
        if n > 0 {
            if let Err(e) = guard.read() {
                state
                    .shared
                    .stats
                    .lock()
                    .unwrap()
                    .errors
                    .push(format!("wayland read: {e}"));
                return;
            }
        } else {
            drop(guard);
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

// ------------------------------------------------------------ dispatch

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

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        ev: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_linux_dmabuf_feedback_v1::Event as E;
        match ev {
            E::FormatTable { fd, size } => {
                use std::os::unix::fs::FileExt;
                let f = std::fs::File::from(fd);
                let mut bytes = vec![0u8; size as usize];
                if f.read_exact_at(&mut bytes, 0).is_ok() {
                    st.table = bytes
                        .chunks_exact(16)
                        .map(|c| {
                            (
                                u32::from_ne_bytes(c[0..4].try_into().unwrap()),
                                u64::from_ne_bytes(c[8..16].try_into().unwrap()),
                            )
                        })
                        .collect();
                }
            }
            E::MainDevice { device } => st.main = dev_t(&device),
            E::TrancheTargetDevice { device } => st.cur.target_device = dev_t(&device),
            E::TrancheFormats { indices } => {
                for c in indices.chunks_exact(2) {
                    let i = u16::from_ne_bytes([c[0], c[1]]) as usize;
                    if let Some(p) = st.table.get(i) {
                        st.cur.pairs.push(*p);
                    }
                }
            }
            E::TrancheFlags { flags } => {
                st.cur.flags = match flags {
                    wayland_client::WEnum::Value(f) => f.bits(),
                    wayland_client::WEnum::Unknown(u) => u,
                }
            }
            E::TrancheDone => st.tranches.push(std::mem::take(&mut st.cur)),
            E::Done => st.fb_done = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, u32> for State {
    fn event(
        st: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        ev: zwp_linux_buffer_params_v1::Event,
        slot: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut ctl = st.shared.ctl.lock().unwrap();
        match ev {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                buffer
                    .data::<Arc<AtomicU32>>()
                    .unwrap()
                    .store(*slot, Ordering::SeqCst);
                ctl.slots[*slot as usize].buffer = Some(buffer);
                st.shared.stats.lock().unwrap().buffers_created += 1;
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                ctl.slots[*slot as usize].failed = true;
                st.shared.stats.lock().unwrap().buffers_failed += 1;
            }
            _ => return,
        }
        params.destroy();
        drop(ctl);
        st.shared.cv.notify_all();
    }

    wayland_client::event_created_child!(State, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, Arc::new(AtomicU32::new(u32::MAX))),
    ]);
}

impl Dispatch<WlBuffer, Arc<AtomicU32>> for State {
    fn event(
        st: &mut Self,
        _: &WlBuffer,
        ev: wl_buffer::Event,
        slot: &Arc<AtomicU32>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            let s = slot.load(Ordering::SeqCst);
            if (s as usize) < POOL_MAX {
                st.shared.forward_release(s);
            }
        }
    }
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(
        st: &mut Self,
        _: &WpPresentation,
        ev: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = ev {
            st.shared.stats.lock().unwrap().clock_id = clk_id;
        }
    }
}

impl Dispatch<WpPresentationFeedback, Kind> for State {
    fn event(
        st: &mut Self,
        _: &WpPresentationFeedback,
        ev: wp_presentation_feedback::Event,
        kind: &Kind,
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let done = matches!(
            ev,
            wp_presentation_feedback::Event::Presented { .. }
                | wp_presentation_feedback::Event::Discarded
        );
        if let Kind::Applied(generation) = *kind {
            let latest = st.shared.ctl.lock().unwrap().geometry_gen == generation;
            if done && latest {
                st.shared.release_hold(&st.subsurface, conn, false);
            }
            return;
        }
        let mut s = st.shared.stats.lock().unwrap();
        match ev {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                flags,
                ..
            } => {
                let t = (((tv_sec_hi as u64) << 32) | tv_sec_lo as u64) * 1_000_000_000
                    + tv_nsec as u64;
                match *kind {
                    Kind::Video(mut r) => {
                        r.presented = t;
                        st.shared
                            .forward_fate(proto::FATE_PRESENTED, r.seq, t, refresh);
                        s.presented.push(r);
                        if let wayland_client::WEnum::Value(f) = flags
                            && f.contains(wp_presentation_feedback::Kind::ZeroCopy)
                        {
                            s.zero_copy += 1;
                        }
                    }
                    _ => s.parent_presented.push(t),
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                if let Kind::Video(r) = *kind {
                    s.discarded += 1;
                    st.shared.forward_fate(proto::FATE_DISCARDED, r.seq, 0, 0);
                }
            }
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
    WlRegion,
    WlSurface,
    WpViewporter,
    WpViewport,
    ZwpLinuxDmabufV1
);
