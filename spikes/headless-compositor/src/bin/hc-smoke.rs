// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end check of the path the player will use, on the headless
//! compositor: a toplevel with a grey `wl_shm` buffer, and on it a
//! subsurface showing an NVIDIA GBM dmabuf (64x64 `AB24` LINEAR, top half
//! red, bottom half green), scaled to 128x128 with `wp_viewport`,
//! imported with `create` (never `create_immed`). It waits for
//! `wp_presentation` to report the frame presented, captures the output
//! with grim (wlr-screencopy) as PPM, and checks the pixels: about
//! 128x64 red above about 128x64 green.
//!
//! `--skip-child` leaves the subsurface without a buffer, so the pixel
//! check must fail: proof that the check can see a missing video frame.
//!
//! Run it through `run.sh`, never against a session someone is using.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::process::Command;
use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_registry::WlRegistry, wl_shm,
    wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation,
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

// ------------------------------------------------------------------ GBM

#[allow(non_camel_case_types)]
type gbm_device = c_void;
#[allow(non_camel_case_types)]
type gbm_bo = c_void;

const GBM_BO_USE_LINEAR: u32 = 1 << 4;
const GBM_BO_TRANSFER_WRITE: u32 = 1 << 1;
const AB24: u32 = u32::from_le_bytes(*b"AB24");

#[link(name = "gbm")]
unsafe extern "C" {
    fn gbm_create_device(fd: c_int) -> *mut gbm_device;
    fn gbm_bo_create(dev: *mut gbm_device, w: u32, h: u32, format: u32, flags: u32) -> *mut gbm_bo;
    fn gbm_bo_map(
        bo: *mut gbm_bo,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        flags: u32,
        stride: *mut u32,
        map_data: *mut *mut c_void,
    ) -> *mut c_void;
    fn gbm_bo_unmap(bo: *mut gbm_bo, map_data: *mut c_void);
    fn gbm_bo_get_fd(bo: *mut gbm_bo) -> c_int;
    fn gbm_bo_get_stride(bo: *mut gbm_bo) -> u32;
    fn gbm_bo_get_offset(bo: *mut gbm_bo, plane: c_int) -> u32;
    fn gbm_bo_get_modifier(bo: *mut gbm_bo) -> u64;
}

struct DmaBuf {
    fd: OwnedFd,
    stride: u32,
    offset: u32,
    modifier: u64,
}

/// A `w`x`h` LINEAR AB24 buffer on `node`, top half red, bottom half
/// green. The device and bo are leaked: the process is short-lived and
/// the exported fd keeps the memory alive.
fn nvidia_buffer(node: &str, w: u32, h: u32) -> DmaBuf {
    let file = File::options()
        .read(true)
        .write(true)
        .open(node)
        .expect("open render node");
    // SAFETY: plain GBM calls on a device we just opened; the mapping is
    // written only within `stride * h` bytes and unmapped before export.
    unsafe {
        let dev = gbm_create_device(file.as_raw_fd());
        assert!(!dev.is_null(), "gbm_create_device");
        std::mem::forget(file);
        let bo = gbm_bo_create(dev, w, h, AB24, GBM_BO_USE_LINEAR);
        assert!(!bo.is_null(), "gbm_bo_create LINEAR");
        let mut stride = 0u32;
        let mut map_data = std::ptr::null_mut();
        let ptr = gbm_bo_map(
            bo,
            0,
            0,
            w,
            h,
            GBM_BO_TRANSFER_WRITE,
            &mut stride,
            &mut map_data,
        );
        assert!(!ptr.is_null(), "gbm_bo_map");
        let px = std::slice::from_raw_parts_mut(ptr as *mut u8, (stride * h) as usize);
        for y in 0..h {
            // AB24 is DRM_FORMAT_ABGR8888: bytes R, G, B, A in memory.
            let rgba = if y < h / 2 {
                [255, 0, 0, 255]
            } else {
                [0, 255, 0, 255]
            };
            for x in 0..w {
                let i = (y * stride + x * 4) as usize;
                px[i..i + 4].copy_from_slice(&rgba);
            }
        }
        gbm_bo_unmap(bo, map_data);
        let fd = gbm_bo_get_fd(bo);
        assert!(fd >= 0, "gbm_bo_get_fd");
        DmaBuf {
            fd: OwnedFd::from_raw_fd(fd),
            stride: gbm_bo_get_stride(bo),
            offset: gbm_bo_get_offset(bo, 0),
            modifier: gbm_bo_get_modifier(bo),
        }
    }
}

/// A solid grey XRGB8888 `wl_shm` buffer.
fn shm_buffer(shm: &WlShm, qh: &QueueHandle<St>, w: i32, h: i32) -> WlBuffer {
    let stride = w * 4;
    let size = (stride * h) as usize;
    let name = c"hc-smoke";
    // SAFETY: memfd + mmap of exactly `size` bytes, unmapped before return.
    let fd = unsafe {
        let fd = libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0, "memfd_create");
        assert_eq!(libc::ftruncate(fd, size as i64), 0, "ftruncate");
        let p = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        assert_ne!(p, libc::MAP_FAILED, "mmap");
        std::ptr::write_bytes(p as *mut u8, 0x40, size);
        libc::munmap(p, size);
        OwnedFd::from_raw_fd(fd)
    };
    let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, stride, wl_shm::Format::Xrgb8888, qh, ());
    pool.destroy();
    buf
}

// ------------------------------------------------------------- Wayland

#[derive(Default)]
struct St {
    configured: Option<(i32, i32)>,
    created: Option<Result<WlBuffer, ()>>,
    presented: Option<Result<(u64, u32), ()>>,
}

impl Dispatch<WlRegistry, GlobalListContents> for St {
    fn event(
        _: &mut St,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
    }
}

delegate_noop!(St: WlCompositor);
delegate_noop!(St: WlSubcompositor);
delegate_noop!(St: WlSubsurface);
delegate_noop!(St: WlShmPool);
delegate_noop!(St: WpViewporter);
delegate_noop!(St: WpViewport);
delegate_noop!(St: ignore WpPresentation);
delegate_noop!(St: ignore WlSurface);
delegate_noop!(St: ignore WlShm);
delegate_noop!(St: ignore WlBuffer);
delegate_noop!(St: ignore ZwpLinuxDmabufV1);

impl Dispatch<XdgWmBase, ()> for St {
    fn event(
        _: &mut St,
        wm: &XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for St {
    fn event(
        st: &mut St,
        xs: &XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xs.ack_configure(serial);
            st.configured.get_or_insert((0, 0));
        }
    }
}

impl Dispatch<XdgToplevel, ()> for St {
    fn event(
        st: &mut St,
        _: &XdgToplevel,
        ev: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = ev {
            st.configured = Some((width, height));
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for St {
    fn event(
        st: &mut St,
        _: &ZwpLinuxBufferParamsV1,
        ev: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        match ev {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => st.created = Some(Ok(buffer)),
            zwp_linux_buffer_params_v1::Event::Failed => st.created = Some(Err(())),
            _ => {}
        }
    }

    event_created_child!(St, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<WpPresentationFeedback, ()> for St {
    fn event(
        st: &mut St,
        _: &WpPresentationFeedback,
        ev: wp_presentation_feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        match ev {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                ..
            } => {
                let sec = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                st.presented = Some(Ok((sec, tv_nsec)));
            }
            wp_presentation_feedback::Event::Discarded => st.presented = Some(Err(())),
            _ => {}
        }
    }
}

fn dispatch_until(
    q: &mut wayland_client::EventQueue<St>,
    st: &mut St,
    what: &str,
    done: impl Fn(&St) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(st) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        q.blocking_dispatch(st)
            .unwrap_or_else(|e| panic!("{what}: {e}"));
    }
}

// --------------------------------------------------------------- pixels

struct Frame {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

fn capture() -> Frame {
    let out = Command::new("grim")
        .args(["-t", "ppm", "-"])
        .output()
        .expect("run grim");
    assert!(
        out.status.success(),
        "grim failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse_ppm(&out.stdout)
}

/// Binary PPM (P6, maxval 255), as grim writes it.
fn parse_ppm(b: &[u8]) -> Frame {
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while b[i].is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while !b[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(std::str::from_utf8(&b[s..i]).unwrap().to_string());
    }
    assert_eq!(fields[0], "P6");
    assert_eq!(fields[3], "255");
    let (w, h): (usize, usize) = (fields[1].parse().unwrap(), fields[2].parse().unwrap());
    let rgb = b[i + 1..].to_vec();
    assert_eq!(rgb.len(), w * h * 3, "PPM size");
    Frame { w, h, rgb }
}

/// Pixel count and mean y of the pixels matching `pred`.
fn region(f: &Frame, pred: impl Fn(u8, u8, u8) -> bool) -> (usize, f64) {
    let (mut n, mut ysum) = (0usize, 0f64);
    for y in 0..f.h {
        for x in 0..f.w {
            let p = &f.rgb[(y * f.w + x) * 3..][..3];
            if pred(p[0], p[1], p[2]) {
                n += 1;
                ysum += y as f64;
            }
        }
    }
    (n, if n > 0 { ysum / n as f64 } else { f64::NAN })
}

fn main() {
    let mut node = "/dev/dri/renderD128".to_string();
    let mut skip_child = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--node" => node = args.next().expect("--node PATH"),
            "--skip-child" => skip_child = true,
            _ => {
                eprintln!("usage: hc-smoke [--node /dev/dri/renderD128] [--skip-child]");
                std::process::exit(2);
            }
        }
    }

    let conn = Connection::connect_to_env().expect("connect to WAYLAND_DISPLAY");
    let (globals, mut q) = registry_queue_init::<St>(&conn).expect("registry");
    let qh = q.handle();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).expect("wl_compositor");
    let subcomp: WlSubcompositor = globals.bind(&qh, 1..=1, ()).expect("wl_subcompositor");
    let wm: XdgWmBase = globals.bind(&qh, 1..=6, ()).expect("xdg_wm_base");
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ()).expect("wp_viewporter");
    let presentation: WpPresentation = globals.bind(&qh, 1..=2, ()).expect("wp_presentation");
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 4..=5, ()).expect("dmabuf v4+");
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).expect("wl_shm");
    let mut st = St::default();

    // Parent: a toplevel with a grey buffer of the configured size.
    let parent = compositor.create_surface(&qh, ());
    let xs = wm.get_xdg_surface(&parent, &qh, ());
    let top = xs.get_toplevel(&qh, ());
    top.set_title("hc-smoke".into());
    parent.commit();
    dispatch_until(&mut q, &mut st, "configure", |s| s.configured.is_some());
    let (mut pw, mut ph) = st.configured.unwrap();
    if pw <= 0 || ph <= 0 {
        (pw, ph) = (400, 300);
    }
    eprintln!("toplevel configured {pw}x{ph}");

    // Child: a subsurface at (32, 32), its 64x64 dmabuf shown at 128x128.
    let child = compositor.create_surface(&qh, ());
    let sub = subcomp.get_subsurface(&child, &parent, &qh, ());
    sub.set_position(32, 32);
    let vp = viewporter.get_viewport(&child, &qh, ());
    vp.set_destination(128, 128);
    if !skip_child {
        let b = nvidia_buffer(&node, 64, 64);
        eprintln!(
            "dmabuf: stride {} offset {} modifier {:#x}",
            b.stride, b.offset, b.modifier
        );
        let params = dmabuf.create_params(&qh, ());
        params.add(
            b.fd.as_fd(),
            0,
            b.offset,
            b.stride,
            (b.modifier >> 32) as u32,
            b.modifier as u32,
        );
        params.create(64, 64, AB24, zwp_linux_buffer_params_v1::Flags::empty());
        dispatch_until(&mut q, &mut st, "created/failed", |s| s.created.is_some());
        let buf = st
            .created
            .take()
            .unwrap()
            .expect("compositor answered `failed`");
        child.attach(Some(&buf), 0, 0);
        child.damage_buffer(0, 0, 64, 64);
    }
    child.commit();

    let pbuf = shm_buffer(&shm, &qh, pw, ph);
    parent.attach(Some(&pbuf), 0, 0);
    parent.damage_buffer(0, 0, pw, ph);
    let _fb = presentation.feedback(&parent, &qh, ());
    parent.commit();
    dispatch_until(&mut q, &mut st, "presentation feedback", |s| {
        s.presented.is_some()
    });
    match st.presented {
        Some(Ok((s, ns))) => eprintln!("presented at {s}.{ns:09}"),
        _ => panic!("frame discarded"),
    }
    // Let the compositor finish the frame before reading the output back.
    std::thread::sleep(Duration::from_millis(200));
    q.roundtrip(&mut st).expect("roundtrip");

    let f = capture();
    let (red, red_y) = region(&f, |r, g, b| r > 200 && g < 60 && b < 60);
    let (green, green_y) = region(&f, |r, g, b| g > 200 && r < 60 && b < 60);
    let (grey, _) = region(&f, |r, g, b| (0x38..=0x48).contains(&r) && r == g && g == b);
    println!(
        "frame {}x{}: red {red} px (mean y {red_y:.1}), green {green} px (mean y {green_y:.1}), grey {grey} px",
        f.w, f.h
    );
    let expect = 128 * 64;
    let near = |n: usize| n * 100 >= expect * 90 && n * 100 <= expect * 110;
    let ok = near(red) && near(green) && red_y < green_y && grey > 0;
    println!("{}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}
