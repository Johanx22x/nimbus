// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sets the mode of the headless labwc's one output (wlr-output-management)
//! before niri starts in it, so the stack runs at another refresh rate:
//! `hc-mode 1280x720@165`. Run by `inner.sh` for `run.sh --labwc-mode`,
//! with `WAYLAND_DISPLAY` set to labwc's socket. Prints the mode the head
//! reports after the change.

use std::time::{Duration, Instant};

use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry::WlRegistry,
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

#[derive(Default)]
struct State {
    heads: Vec<(ZwlrOutputHeadV1, String)>,
    serial: Option<u32>,
    result: Option<bool>,
    /// (width, height, refresh mHz) of the current mode, as reported.
    current: Option<(i32, i32, i32)>,
    modes: Vec<(ZwlrOutputModeV1, (i32, i32, i32))>,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("hc-mode: {e}");
        std::process::exit(1);
    }
}

fn parse(spec: &str) -> Option<(i32, i32, f64)> {
    let (size, hz) = spec.split_once('@')?;
    let (w, h) = size.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, hz.parse().ok()?))
}

fn roundtrip(
    q: &mut EventQueue<State>,
    st: &mut State,
    until: impl Fn(&State) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !until(st) {
        if Instant::now() > deadline {
            return Err("timed out".into());
        }
        q.roundtrip(st).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let spec = std::env::args().nth(1).ok_or("usage: hc-mode WxH@HZ")?;
    let (w, h, hz) = parse(&spec).ok_or("usage: hc-mode WxH@HZ")?;
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut q) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = q.handle();
    let mgr: ZwlrOutputManagerV1 = globals
        .bind(&qh, 1..=4, ())
        .map_err(|e| format!("no zwlr_output_manager_v1: {e}"))?;
    let mut st = State::default();
    roundtrip(&mut q, &mut st, |s| s.serial.is_some()).map_err(|e| format!("heads: {e}"))?;
    let (head, name) = st.heads.first().cloned().ok_or("no output head")?;
    let cfg = mgr.create_configuration(st.serial.unwrap(), &qh, ());
    let ch = cfg.enable_head(&head, &qh, ());
    ch.set_custom_mode(w, h, (hz * 1000.0).round() as i32);
    cfg.apply();
    roundtrip(&mut q, &mut st, |s| s.result.is_some()).map_err(|e| format!("apply: {e}"))?;
    if st.result != Some(true) {
        return Err(format!("labwc refused {spec} on {name}"));
    }
    // The head reports its new mode after the change, if it does.
    st.serial = None;
    let _ = roundtrip(&mut q, &mut st, |s| s.serial.is_some());
    println!("{name}: {:?}", st.current);
    Ok(())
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

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ZwlrOutputManagerV1,
        ev: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwlr_output_manager_v1::Event::Head { head } => st.heads.push((head, String::new())),
            zwlr_output_manager_v1::Event::Done { serial } => st.serial = Some(serial),
            _ => {}
        }
    }
    event_created_child!(State, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for State {
    fn event(
        st: &mut Self,
        head: &ZwlrOutputHeadV1,
        ev: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwlr_output_head_v1::Event::Name { name } => {
                if let Some(h) = st.heads.iter_mut().find(|(h, _)| h == head) {
                    h.1 = name;
                }
            }
            zwlr_output_head_v1::Event::CurrentMode { mode } => {
                st.current = st.modes.iter().find(|(m, _)| *m == mode).map(|(_, v)| *v);
            }
            _ => {}
        }
    }
    event_created_child!(State, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for State {
    fn event(
        st: &mut Self,
        mode: &ZwlrOutputModeV1,
        ev: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let entry = match st.modes.iter_mut().find(|(m, _)| m == mode) {
            Some(e) => e,
            None => {
                st.modes.push((mode.clone(), (0, 0, 0)));
                st.modes.last_mut().unwrap()
            }
        };
        match ev {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                (entry.1.0, entry.1.1) = (width, height)
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => entry.1.2 = refresh,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        ev: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwlr_output_configuration_v1::Event::Succeeded => st.result = Some(true),
            zwlr_output_configuration_v1::Event::Failed
            | zwlr_output_configuration_v1::Event::Cancelled => {
                st.result = Some(false);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwlrOutputConfigurationHeadV1,
        _: <ZwlrOutputConfigurationHeadV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
