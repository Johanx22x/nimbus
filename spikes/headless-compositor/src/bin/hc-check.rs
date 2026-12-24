// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Lists the compositor's globals and its default dmabuf feedback, and
//! fails unless the globals the player-isolation spikes need are there:
//! `zwp_linux_dmabuf_v1` v4 or later (feedback), `wl_subcompositor`,
//! `wp_viewporter` and `wp_presentation`, with the feedback's main
//! device being `--expect-main` (default `/dev/dri/renderD128`).
//!
//! Run it through `run.sh`, never against a session someone is using.

use std::fs::File;
use std::os::unix::fs::FileExt;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

#[derive(Default)]
struct St {
    table_len: usize,
    main: u64,
    tranches: Vec<(u64, usize)>,
    cur_target: u64,
    cur_pairs: usize,
    done: bool,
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

fn dev_t(bytes: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    let n = bytes.len().min(8);
    a[..n].copy_from_slice(&bytes[..n]);
    u64::from_ne_bytes(a)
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
                // Read one byte to prove the table fd is real.
                let mut b = [0u8; 1];
                let _ = File::from(fd).read_exact_at(&mut b, 0);
                st.table_len = size as usize / 16;
            }
            E::MainDevice { device } => st.main = dev_t(&device),
            E::TrancheTargetDevice { device } => st.cur_target = dev_t(&device),
            E::TrancheFormats { indices } => st.cur_pairs += indices.len() / 2,
            E::TrancheDone => {
                st.tranches.push((st.cur_target, st.cur_pairs));
                st.cur_pairs = 0;
            }
            E::Done => st.done = true,
            _ => {}
        }
    }
}

/// `/dev/dri/<name>` for a character device number, from sysfs.
fn node_for(dev: u64) -> String {
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    std::fs::read_to_string(format!("/sys/dev/char/{major}:{minor}/uevent"))
        .ok()
        .and_then(|u| {
            u.lines()
                .find_map(|l| l.strip_prefix("DEVNAME=").map(|n| format!("/dev/{n}")))
        })
        .unwrap_or_else(|| format!("{major}:{minor}"))
}

fn main() {
    let mut expect_main = "/dev/dri/renderD128".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--expect-main" => expect_main = args.next().expect("--expect-main PATH"),
            _ => {
                eprintln!("usage: hc-check [--expect-main /dev/dri/renderD128]");
                std::process::exit(2);
            }
        }
    }

    let conn = Connection::connect_to_env().expect("connect to WAYLAND_DISPLAY");
    let (globals, mut q) = registry_queue_init::<St>(&conn).expect("registry");
    let qh = q.handle();
    let list = globals.contents().clone_list();
    let mut names: Vec<_> = list
        .iter()
        .map(|g| (g.interface.clone(), g.version))
        .collect();
    names.sort();
    println!("globals:");
    for (i, v) in &names {
        println!("  {i} v{v}");
    }
    let version = |iface: &str| {
        list.iter()
            .filter(|g| g.interface == iface)
            .map(|g| g.version)
            .max()
    };

    let mut ok = true;
    let mut need = |iface: &str, min: u32| match version(iface) {
        Some(v) if v >= min => println!("ok   {iface} v{v} (need v{min}+)"),
        Some(v) => {
            println!("FAIL {iface} v{v} (need v{min}+)");
            ok = false;
        }
        None => {
            println!("FAIL {iface} missing");
            ok = false;
        }
    };
    need("zwp_linux_dmabuf_v1", 4);
    need("wl_subcompositor", 1);
    need("wp_viewporter", 1);
    need("wp_presentation", 1);
    need("wl_compositor", 4);
    need("xdg_wm_base", 1);

    if version("zwp_linux_dmabuf_v1").unwrap_or(0) >= 4 {
        let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 4..=5, ()).expect("bind dmabuf");
        let _fb = dmabuf.get_default_feedback(&qh, ());
        let mut st = St::default();
        while !st.done {
            q.blocking_dispatch(&mut st).expect("feedback");
        }
        let main = node_for(st.main);
        println!(
            "feedback: main device {:#x} ({main}), {} pairs in the table",
            st.main, st.table_len
        );
        for (t, n) in &st.tranches {
            println!("  tranche on {:#x} ({}): {n} pairs", t, node_for(*t));
        }
        if main == expect_main {
            println!("ok   main device is {expect_main}");
        } else {
            println!("FAIL main device is {main}, expected {expect_main}");
            ok = false;
        }
    }
    std::process::exit(if ok { 0 } else { 1 });
}
