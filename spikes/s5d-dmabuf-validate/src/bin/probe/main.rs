// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Spike S5d probe: sends a matrix of `zwp_linux_buffer_params_v1`
//! requests to the running compositor, each on its own throwaway
//! connection, and records whether the compositor answered `created`,
//! `failed`, nothing (create_immed success), or killed the connection
//! with a protocol error. It also asks the validator about every case.
//!
//! It creates no surface and no window: the buffers are only imported,
//! never attached. A connection killed by a protocol error is this
//! probe's own.
//!
//! WARNING: on 2026-12-23 one run of this probe was followed within
//! 25 s by the compositor itself aborting inside Mesa's Intel driver
//! (docs/spikes/s5d.md, "Incident"). Never run it on a session someone
//! is using; it refuses to start without `--may-crash-compositor`.
//!
//! Usage: probe --may-crash-compositor [--nv /dev/dri/renderD128]
//!              [--intel /dev/dri/renderD129] [--case ID] [--mode M]
//!        probe --list
//! Output: a Markdown table on stdout, details on stderr.
//!
//! `--case ID` runs one case, `--mode create|immed` one of its two
//! requests, so that `headless-matrix.sh` can give
//! every request a fresh compositor. Intel buffers (a12, a13) are only
//! allocated with an explicit `--intel`: cross-device imports onto the
//! iGPU are what preceded the incident, and they are not run again.

mod alloc;

use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;

use alloc::{Buf, GBM_BO_USE_LINEAR, GBM_BO_USE_RENDERING, Gbm, facts, fdinfo};
use s5d_dmabuf_validate::validate::{
    self, AB24, AB30, Feedback, I915_X_TILED, MOD_INVALID, MOD_LINEAR, Policy, Tranche, XB24,
};
use s5d_dmabuf_validate::wire::{self, FrameMsg, WirePlane};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_registry::WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle, event_created_child};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

// ---------------------------------------------------------------- Wayland

#[derive(Default)]
struct St {
    table: Vec<(u32, u64)>,
    main: u64,
    cur: Tranche,
    tranches: Vec<Tranche>,
    fb_done: bool,
    outcome: Option<&'static str>,
}

fn dev_t(bytes: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    let n = bytes.len().min(8);
    a[..n].copy_from_slice(&bytes[..n]);
    u64::from_ne_bytes(a)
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

impl Dispatch<ZwpLinuxDmabufV1, ()> for St {
    fn event(
        _: &mut St,
        _: &ZwpLinuxDmabufV1,
        _: <ZwpLinuxDmabufV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
    }
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for St {
    fn event(
        st: &mut St,
        _: &ZwpLinuxDmabufFeedbackV1,
        ev: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        use zwp_linux_dmabuf_feedback_v1::Event as E;
        match ev {
            E::FormatTable { fd, size } => {
                let f = File::from(fd);
                let mut bytes = vec![0u8; size as usize];
                f.read_exact_at(&mut bytes, 0).expect("format table");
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
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                buffer.destroy();
                st.outcome = Some("created");
            }
            zwp_linux_buffer_params_v1::Event::Failed => st.outcome = Some("failed"),
            _ => {}
        }
    }

    event_created_child!(St, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<WlBuffer, ()> for St {
    fn event(
        _: &mut St,
        _: &WlBuffer,
        _: <WlBuffer as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
    }
}

fn read_feedback() -> Feedback {
    let conn = Connection::connect_to_env().expect("connect");
    let (globals, mut q) = registry_queue_init::<St>(&conn).expect("registry");
    let qh = q.handle();
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 4..=5, ()).expect("bind dmabuf v4+");
    let version = wayland_client::Proxy::version(&dmabuf);
    let _fb = dmabuf.get_default_feedback(&qh, ());
    let mut st = St::default();
    while !st.fb_done {
        q.blocking_dispatch(&mut st).expect("feedback");
    }
    Feedback {
        interface_version: version,
        main_device: st.main,
        tranches: st.tranches,
    }
}

// ------------------------------------------------------------------ cases

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Create,
    Immed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Extra {
    None,
    CreateTwice,
    AddAfterCreate,
}

struct Add {
    buf: usize,
    idx: u32,
    offset: u32,
    stride: u32,
    modifier: u64,
}

struct Case {
    id: &'static str,
    what: String,
    adds: Vec<Add>,
    w: i32,
    h: i32,
    fourcc: u32,
    flags: u32,
    extra: Extra,
}

fn run(case: &Case, mode: Mode, bufs: &[Option<Buf>]) -> String {
    let conn = Connection::connect_to_env().expect("connect");
    let (globals, mut q) = registry_queue_init::<St>(&conn).expect("registry");
    let qh = q.handle();
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 4..=5, ()).expect("bind");
    let params = dmabuf.create_params(&qh, ());
    let add = |a: &Add| {
        let b = bufs[a.buf].as_ref().expect("buffer");
        params.add(
            b.fd.as_fd(),
            a.idx,
            a.offset,
            a.stride,
            (a.modifier >> 32) as u32,
            a.modifier as u32,
        );
    };
    for a in &case.adds {
        add(a);
    }
    let flags = zwp_linux_buffer_params_v1::Flags::from_bits_retain(case.flags);
    let create = || match mode {
        Mode::Create => params.create(case.w, case.h, case.fourcc, flags),
        Mode::Immed => {
            let b = params.create_immed(case.w, case.h, case.fourcc, flags, &qh, ());
            drop(b);
        }
    };
    create();
    match case.extra {
        Extra::None => {}
        Extra::CreateTwice => create(),
        Extra::AddAfterCreate => add(&case.adds[0]),
    }
    let mut st = St::default();
    let r = q.roundtrip(&mut st).and_then(|_| q.roundtrip(&mut st));
    match r {
        Ok(_) => match (st.outcome, mode) {
            (Some(o), _) => o.to_string(),
            (None, Mode::Immed) => "ok (no event)".to_string(),
            (None, Mode::Create) => "no event".to_string(),
        },
        Err(e) => match conn.protocol_error() {
            Some(p) => {
                eprintln!("  {} {:?}: {}", case.id, mode_name(mode), p.message);
                format!("**FATAL** {}", error_name(&p.object_interface, p.code))
            }
            None => format!("**connection error** {e}"),
        },
    }
}

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Create => "create",
        Mode::Immed => "create_immed",
    }
}

fn error_name(interface: &str, code: u32) -> String {
    if interface != "zwp_linux_buffer_params_v1" {
        return format!("{interface}#{code}");
    }
    [
        "already_used",
        "plane_idx",
        "plane_set",
        "incomplete",
        "invalid_format",
        "invalid_dimensions",
        "out_of_bounds",
        "invalid_wl_buffer",
        "invalid_dev_t_size",
    ]
    .get(code as usize)
    .map(|s| s.to_string())
    .unwrap_or_else(|| format!("#{code}"))
}

/// What the validator says, if the case can be expressed in the wire
/// format at all (it cannot express plane indices, repeated or missing
/// planes, per-plane modifiers, flags or a second create: Teno generates
/// those itself).
fn verdict(case: &Case, bufs: &[Option<Buf>], fb: &Feedback) -> String {
    let n = case.adds.len();
    let consecutive = case.adds.iter().enumerate().all(|(i, a)| a.idx == i as u32);
    let one_mod = case.adds.windows(2).all(|w| w[0].modifier == w[1].modifier);
    if n == 0 || n > wire::MAX_PLANES || !consecutive || !one_mod || case.flags != 0 {
        return "n/a (not expressible)".into();
    }
    if case.extra != Extra::None {
        return "n/a (importer's own bug)".into();
    }
    let mut planes = [WirePlane::default(); wire::MAX_PLANES];
    for (p, a) in planes.iter_mut().zip(&case.adds) {
        *p = WirePlane {
            offset: a.offset,
            stride: a.stride,
        };
    }
    let msg = FrameMsg {
        slot: 0,
        width: case.w as u32,
        height: case.h as u32,
        fourcc: case.fourcc,
        modifier: case.adds[0].modifier,
        n_planes: n as u32,
        planes,
    };
    // Round-trip through the wire format, as Teno would receive it.
    let msg = wire::parse(&wire::encode(&msg)).expect("encode/parse");
    let fds: Vec<_> = case
        .adds
        .iter()
        .map(|a| facts(bufs[a.buf].as_ref().unwrap().fd.as_fd()))
        .collect();
    match validate::validate(&msg, &fds, false, fb, &Policy::default()) {
        Ok(_) => "**accept**".into(),
        Err(r) => format!("reject: {r:?}"),
    }
}

fn niri_pid() -> Option<u32> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let pid: u32 = e.file_name().to_str()?.parse().ok()?;
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        (comm.trim() == "niri").then_some(pid)
    })
}

fn fourcc_str(f: u32) -> String {
    f.to_le_bytes().iter().map(|&b| b as char).collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut nv = "/dev/dri/renderD128".to_string();
    let mut intel: Option<String> = None;
    let mut armed = false;
    let mut only_case: Option<String> = None;
    let mut only_mode: Option<Mode> = None;
    let mut list = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--may-crash-compositor" => armed = true,
            "--nv" => nv = args.next().expect("--nv PATH"),
            "--intel" => intel = Some(args.next().expect("--intel PATH")),
            "--case" => only_case = Some(args.next().expect("--case ID")),
            "--mode" => {
                only_mode = Some(match args.next().as_deref() {
                    Some("create") => Mode::Create,
                    Some("immed") => Mode::Immed,
                    m => panic!("--mode create|immed, not {m:?}"),
                })
            }
            "--list" => list = true,
            _ => panic!("unknown argument {a}"),
        }
    }
    if !armed && !list {
        eprintln!("refusing to run: this probe can take the compositor down; see the module docs");
        std::process::exit(2);
    }

    let fb = read_feedback();
    eprintln!(
        "dmabuf v{} main device {:#x}, {} tranches",
        fb.interface_version,
        fb.main_device,
        fb.tranches.len()
    );
    for t in &fb.tranches {
        let mut ab24: Vec<String> = t
            .pairs
            .iter()
            .filter(|p| p.0 == AB24)
            .map(|p| format!("{:#018x}", p.1))
            .collect();
        ab24.sort();
        eprintln!(
            "  tranche device {:#x} flags {} pairs {}; AB24 modifiers: {}",
            t.target_device,
            t.flags,
            t.pairs.len(),
            ab24.join(" ")
        );
    }

    // --- buffers
    const NV_BL: u64 = 0x0300_0000_00e0_8014;
    let g_nv = Gbm::open(&nv).expect("nv gbm");
    let g_in = intel.as_deref().and_then(|p| Gbm::open(p).ok());
    let mut bufs: Vec<Option<Buf>> = Vec::new();
    let mut push = |r: Result<Buf, String>| match r {
        Ok(b) => bufs.push(Some(b)),
        Err(e) => {
            eprintln!("alloc: {e}");
            bufs.push(None)
        }
    };
    // 0..=3
    push(g_nv.alloc("nv4k", 3840, 2160, AB24, &[NV_BL], GBM_BO_USE_RENDERING));
    push(g_nv.alloc("nv1080", 1920, 1080, AB24, &[NV_BL], GBM_BO_USE_RENDERING));
    push(g_nv.alloc(
        "nv4320x1920",
        4320,
        1920,
        AB24,
        &[NV_BL],
        GBM_BO_USE_RENDERING,
    ));
    push(g_nv.alloc("nvlinear", 3840, 2160, AB24, &[], GBM_BO_USE_LINEAR));
    // 4..=5
    match &g_in {
        Some(g) => {
            push(g.alloc(
                "intel-linear",
                3840,
                2160,
                AB24,
                &[MOD_LINEAR],
                GBM_BO_USE_RENDERING,
            ));
            push(g.alloc(
                "intel-x",
                3840,
                2160,
                AB24,
                &[I915_X_TILED],
                GBM_BO_USE_RENDERING,
            ));
        }
        None => {
            push(Err("no --intel node".into()));
            push(Err("no --intel node".into()));
        }
    }
    // 6..=8
    let raw = |name: &str, fd: Result<OwnedFd, String>, w, h, stride| {
        fd.map(|fd| Buf {
            name: name.into(),
            fd,
            width: w,
            height: h,
            fourcc: AB24,
            modifier: MOD_LINEAR,
            planes: 1,
            stride,
            offset: 0,
        })
    };
    push(raw(
        "udmabuf-exact4k",
        alloc::udmabuf(15360 * 2160),
        3840,
        2160,
        15360,
    ));
    push(raw("udmabuf-4k", alloc::udmabuf(4096), 32, 32, 128));
    push(raw(
        "memfd-4k",
        alloc::memfd(15360 * 2160),
        3840,
        2160,
        15360,
    ));

    for b in bufs.iter().flatten() {
        let f = facts(b.fd.as_fd());
        eprintln!(
            "buf {}: {}x{} {} mod {:#018x} planes {} stride {} offset {} | fstat type {:#o} fs_magic {:#x} seek_end {:?} | {}",
            b.name,
            b.width,
            b.height,
            fourcc_str(b.fourcc),
            b.modifier,
            b.planes,
            b.stride,
            b.offset,
            f.file_type,
            f.fs_magic,
            f.seek_end,
            fdinfo(b.fd.as_fd())
        );
    }
    let have = |i: usize| bufs[i].is_some();
    let nv_mod = bufs[0].as_ref().map(|b| b.modifier).unwrap_or(NV_BL);
    // Another NVIDIA modifier the compositor lists for AB24, if any.
    let nv_other = fb
        .tranches
        .iter()
        .flat_map(|t| t.pairs.iter())
        .find(|p| p.0 == AB24 && p.1 >> 56 == 3 && p.1 != nv_mod)
        .map(|p| p.1);
    // A real fourcc the compositor does not list at all.
    let unlisted = [b"C8  ", b"NV12", b"YUYV", b"RG16", b"AB48", b"R8  "]
        .iter()
        .map(|s| u32::from_le_bytes(**s))
        .find(|f| {
            !fb.tranches
                .iter()
                .any(|t| t.pairs.iter().any(|p| p.0 == *f))
        });

    let p = |buf, offset, stride, modifier| Add {
        buf,
        idx: 0,
        offset,
        stride,
        modifier,
    };
    let pi = |buf, idx, offset, stride, modifier| Add {
        buf,
        idx,
        offset,
        stride,
        modifier,
    };
    let c = |id, what: &str, adds, w, h, fourcc| Case {
        id,
        what: what.to_string(),
        adds,
        w,
        h,
        fourcc,
        flags: 0,
        extra: Extra::None,
    };
    let s = 15360u32;
    let mut cases: Vec<Case> = Vec::new();

    // Structure: never reaches the driver.
    cases.push(c(
        "s1",
        "plane_idx 4",
        vec![pi(0, 4, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "s2",
        "plane 0 twice",
        vec![p(0, 0, s, nv_mod), p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "s3",
        "only plane 1",
        vec![pi(0, 1, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c("s4", "no plane at all", vec![], 3840, 2160, AB24));
    cases.push(c(
        "s5",
        "planes 0 and 1 with different modifiers",
        vec![p(0, 0, s, nv_mod), pi(0, 1, 0, s, MOD_LINEAR)],
        3840,
        2160,
        AB24,
    ));
    let mut twice = c(
        "s6",
        "create sent twice",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    );
    twice.extra = Extra::CreateTwice;
    cases.push(twice);
    let mut after = c(
        "s7",
        "add after create",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    );
    after.extra = Extra::AddAfterCreate;
    cases.push(after);
    cases.push(c(
        "f1",
        "fourcc 0x20202020 (not a DRM format)",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        0x2020_2020,
    ));
    if let Some(f) = unlisted {
        cases.push(c(
            "f2",
            &format!("real fourcc {} not advertised", fourcc_str(f)),
            vec![p(0, 0, s, nv_mod)],
            3840,
            2160,
            f,
        ));
    }
    cases.push(c("d1", "width 0", vec![p(0, 0, s, nv_mod)], 0, 2160, AB24));
    cases.push(c("d2", "height 0", vec![p(0, 0, s, nv_mod)], 3840, 0, AB24));
    cases.push(c(
        "d3",
        "height -1",
        vec![p(0, 0, s, nv_mod)],
        3840,
        -1,
        AB24,
    ));
    cases.push(c(
        "b1",
        "offset past the end",
        vec![p(0, 40 << 20, s, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "b2",
        "stride*height past the end (h 4000)",
        vec![p(0, 0, s, nv_mod)],
        3840,
        4000,
        AB24,
    ));
    cases.push(c(
        "b3",
        "stride*height overflows u32",
        vec![p(0, 0, 0x1000_0000, nv_mod)],
        3840,
        16,
        AB24,
    ));
    if have(7) {
        cases.push(c(
            "b4",
            "4 KiB udmabuf claimed as 4K LINEAR",
            vec![p(7, 0, s, MOD_LINEAR)],
            3840,
            2160,
            AB24,
        ));
    }

    // Accepted by the validator (if the pair is advertised).
    cases.push(c(
        "a1",
        "NVIDIA 4K block-linear, as allocated",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    if have(1) {
        cases.push(c(
            "a2",
            "NVIDIA 1080p block-linear, as allocated",
            vec![p(1, 0, 7680, nv_mod)],
            1920,
            1080,
            AB24,
        ));
    }
    cases.push(c(
        "a3",
        "4K buffer claimed as 1920x1080, same stride",
        vec![p(0, 0, s, nv_mod)],
        1920,
        1080,
        AB24,
    ));
    cases.push(c(
        "a4",
        "4K buffer claimed as 1x1",
        vec![p(0, 0, s, nv_mod)],
        1,
        1,
        AB24,
    ));
    cases.push(c(
        "a5",
        "4K AB24 buffer claimed as XB24",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        XB24,
    ));
    cases.push(c(
        "a6",
        "4K AB24 buffer claimed as AB30",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB30,
    ));
    cases.push(c(
        "a7",
        "block-linear buffer claimed as LINEAR",
        vec![p(0, 0, s, MOD_LINEAR)],
        3840,
        2160,
        AB24,
    ));
    if let Some(m) = nv_other {
        cases.push(c(
            "a8",
            &format!("block-linear claimed with another NVIDIA modifier {m:#x}"),
            vec![p(0, 0, s, m)],
            3840,
            2160,
            AB24,
        ));
    }
    cases.push(c(
        "a9",
        "block-linear, wrong but aligned stride 15424, h 2000",
        vec![p(0, 0, s + 64, nv_mod)],
        3840,
        2000,
        AB24,
    ));
    if have(2) {
        let b = bufs[2].as_ref().unwrap();
        cases.push(c(
            "a10",
            "NVIDIA 4320x1920, as allocated",
            vec![p(2, 0, b.stride, nv_mod)],
            4320,
            1920,
            AB24,
        ));
        cases.push(c(
            "r1",
            "4320x1920 buffer claimed as 3840x2160 (fits stride*h, not the padded rows)",
            vec![p(2, 0, s, nv_mod)],
            3840,
            2160,
            AB24,
        ));
    }
    if have(3) {
        let b = bufs[3].as_ref().unwrap();
        cases.push(c(
            "a11",
            "NVIDIA GBM LINEAR, as allocated",
            vec![p(3, b.offset, b.stride, b.modifier)],
            3840,
            2160,
            AB24,
        ));
    }
    if have(4) {
        let b = bufs[4].as_ref().unwrap();
        cases.push(c(
            "a12",
            "Intel LINEAR (other GPU), as allocated",
            vec![p(4, 0, b.stride, MOD_LINEAR)],
            3840,
            2160,
            AB24,
        ));
    }
    if have(5) {
        let b = bufs[5].as_ref().unwrap();
        cases.push(c(
            "a13",
            "Intel X-tiled (other GPU), as allocated",
            vec![p(5, 0, b.stride, I915_X_TILED)],
            3840,
            2160,
            AB24,
        ));
    }
    if have(6) {
        cases.push(c(
            "a14",
            "udmabuf exactly 15360x2160, LINEAR 4K",
            vec![p(6, 0, s, MOD_LINEAR)],
            3840,
            2160,
            AB24,
        ));
        cases.push(c(
            "a15",
            "udmabuf LINEAR, offset 15360, h 2159",
            vec![p(6, s, s, MOD_LINEAR)],
            3840,
            2159,
            AB24,
        ));
        cases.push(c(
            "r2",
            "udmabuf exactly 15360x2160 claimed as block-linear 4K",
            vec![p(6, 0, s, nv_mod)],
            3840,
            2160,
            AB24,
        ));
    }
    if have(7) {
        cases.push(c(
            "a16",
            "4 KiB udmabuf as 32x32 LINEAR",
            vec![p(7, 0, 128, MOD_LINEAR)],
            32,
            32,
            AB24,
        ));
    }

    // Rejected by the validator, pass smithay's checks: reach the driver.
    cases.push(c(
        "r3",
        "planes 0 and 1 (same fd) for one-plane AB24",
        vec![p(0, 0, s, nv_mod), pi(0, 1, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "r4",
        "Intel X-tiled modifier on the NVIDIA buffer",
        vec![p(0, 0, s, I915_X_TILED)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "r5",
        "DRM_FORMAT_MOD_INVALID",
        vec![p(0, 0, s, MOD_INVALID)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "r6",
        "stride 0",
        vec![p(0, 0, 0, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "r7",
        "stride 64 for width 3840",
        vec![p(0, 0, 64, nv_mod)],
        3840,
        2160,
        AB24,
    ));
    cases.push(c(
        "r8",
        "width 100000, stride 15360, h 1",
        vec![p(0, 0, s, nv_mod)],
        100_000,
        1,
        AB24,
    ));
    cases.push(c(
        "r9",
        "block-linear, offset 15360*128, h 1920",
        vec![p(0, s * 128, s, nv_mod)],
        3840,
        1920,
        AB24,
    ));
    cases.push(c(
        "r10",
        "block-linear, stride 15364 (not 64-aligned), h 2000",
        vec![p(0, 0, s + 4, nv_mod)],
        3840,
        2000,
        AB24,
    ));
    if have(8) {
        cases.push(c(
            "r11",
            "memfd (not a dmabuf), LINEAR 4K",
            vec![p(8, 0, s, MOD_LINEAR)],
            3840,
            2160,
            AB24,
        ));
    }
    let mut yinv = c(
        "x1",
        "flags y_invert",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    );
    yinv.flags = 1;
    cases.push(yinv);
    let mut unk = c(
        "x2",
        "flags 0xff00 (unknown bits)",
        vec![p(0, 0, s, nv_mod)],
        3840,
        2160,
        AB24,
    );
    unk.flags = 0xff00;
    cases.push(unk);

    if list {
        for case in &cases {
            println!("{}\t{}", case.id, case.what);
        }
        return;
    }
    if let Some(id) = &only_case {
        cases.retain(|c| c.id == id);
        if cases.is_empty() {
            eprintln!("no case {id} (with the buffers that could be allocated)");
            std::process::exit(3);
        }
    }

    let niri = niri_pid();
    eprintln!("compositor pid {niri:?}");
    println!("| id | case | validator | create | create_immed |");
    println!("|---|---|---|---|---|");
    let skip = || "not run".to_string();
    for case in &cases {
        let v = verdict(case, &bufs, &fb);
        let a = if only_mode != Some(Mode::Immed) {
            run(case, Mode::Create, &bufs)
        } else {
            skip()
        };
        let b = if only_mode != Some(Mode::Create) {
            run(case, Mode::Immed, &bufs)
        } else {
            skip()
        };
        println!("| {} | {} | {} | {} | {} |", case.id, case.what, v, a, b);
        if let Some(pid) = niri
            && !std::path::Path::new(&format!("/proc/{pid}")).exists()
        {
            eprintln!("compositor {pid} is gone; stopping");
            std::process::exit(2);
        }
    }
}
