// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An opt-in event trace for debugging timing: set `S2_TRACE=path` and the
//! bench writes every traced event there, with ms since start, at the end.

use std::{
    sync::{Mutex, OnceLock},
    time::Instant,
};

/// Start time and the events, as (ms since start, text).
type Log = (Instant, Mutex<Vec<(f64, String)>>);

static TRACE: OnceLock<Option<Log>> = OnceLock::new();

fn trace() -> &'static Option<Log> {
    TRACE.get_or_init(|| {
        std::env::var_os("S2_TRACE").map(|_| (Instant::now(), Mutex::new(Vec::new())))
    })
}

pub fn event(msg: impl FnOnce() -> String) {
    if let Some((start, log)) = trace() {
        let t = start.elapsed().as_secs_f64() * 1000.0;
        log.lock().unwrap().push((t, msg()));
    }
}

pub fn dump() {
    let (Some((_, log)), Some(path)) = (trace(), std::env::var_os("S2_TRACE")) else {
        return;
    };
    let text: String = log
        .lock()
        .unwrap()
        .iter()
        .map(|(t, m)| format!("{t:10.2} {m}\n"))
        .collect();
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!("trace: {e}");
    }
}
