// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The core thread: it owns the [`Mpv`] and its events.
//!
//! Teno drives the core over the JSON IPC socket (standard input, which
//! libmpv reads as `input-ipc-client=fd://0`), so this thread has little
//! to do but wait. What it watches for is the end:
//!
//! - **The IPC socket closes** (Teno quit or crashed): libmpv shuts the
//!   core down and sends `MPV_EVENT_SHUTDOWN` (S5f finding 5). The render
//!   thread is told to stop, and the helper exits.
//! - **The render thread ends** (the frame socket closed, Teno sent
//!   shutdown, or rendering failed for good): it wakes this thread,
//!   which stops waiting.
//!
//! It also sets `audio-delay` when the render thread's A/V sync asks for
//! it ([`DelayRequest`], `pacing.rs`): the render thread may not call a
//! property itself, and this thread wakes for it anyway.
//!
//! Either way the render thread is joined before the [`Mpv`] is dropped,
//! because `render.h` wants the render context freed before
//! `mpv_terminate_destroy`; the render context holds a [`render::Core`]
//! of its own, so the order holds even if this one went first.

use std::sync::atomic::{AtomicBool, Ordering};

use render::{Event, Mpv};

use crate::pacing::{DelayRequest, audio_delay_value};

/// Why the core thread stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// libmpv shut down: its IPC socket closed, or a `quit`.
    CoreShutdown,
    /// The render thread ended first.
    RenderEnded,
}

/// What to do after one wait: `None` waits again.
#[must_use]
pub fn step(event: Option<&Event>, render_ended: bool) -> Option<Stop> {
    match event {
        Some(Event::Shutdown) => Some(Stop::CoreShutdown),
        _ if render_ended => Some(Stop::RenderEnded),
        _ => None,
    }
}

/// Waits on `mpv`'s events until [`step`] says stop. The render thread
/// sets `render_ended`, or puts a `delay`, and then wakes the core
/// ([`render::Waker`]).
pub fn run(mpv: &mut Mpv, render_ended: &AtomicBool, delay: &DelayRequest) -> Stop {
    loop {
        let event = mpv.wait_event(None);
        if let Some(stop) = step(event.as_ref(), render_ended.load(Ordering::Acquire)) {
            return stop;
        }
        if let Some(ns) = delay.take() {
            // A refused value changes nothing; the next window asks again.
            let _ = mpv.set_property("audio-delay", &audio_delay_value(ns));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::{MpvOption, OptionSet};
    use std::time::{Duration, Instant};

    #[test]
    fn a_delay_the_render_thread_asks_for_is_set_on_the_core() {
        let mut options = OptionSet::new();
        options.set(MpvOption::text("vo", "null").unwrap());
        options.set(MpvOption::text("ao", "null").unwrap());
        let mut mpv = Mpv::new(&options).unwrap();
        let waker = mpv.waker();
        let ended = AtomicBool::new(false);
        let delay = DelayRequest::default();
        let stop = std::thread::scope(|scope| {
            scope.spawn(|| {
                delay.put(25_300_000);
                waker.wake();
                let deadline = Instant::now() + Duration::from_secs(5);
                while delay.pending() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                ended.store(true, Ordering::Release);
                waker.wake();
            });
            run(&mut mpv, &ended, &delay)
        });
        assert_eq!(stop, Stop::RenderEnded);
        assert_eq!(
            mpv.get_property("audio-delay").unwrap().as_deref(),
            Some("0.025300")
        );
    }

    #[test]
    fn the_core_stops_on_shutdown_or_when_rendering_ends() {
        assert_eq!(
            step(Some(&Event::Shutdown), false),
            Some(Stop::CoreShutdown)
        );
        assert_eq!(step(Some(&Event::Shutdown), true), Some(Stop::CoreShutdown));
        assert_eq!(step(None, true), Some(Stop::RenderEnded));
        assert_eq!(step(Some(&Event::Idle), true), Some(Stop::RenderEnded));
        for event in [
            None,
            Some(Event::Idle),
            Some(Event::FileLoaded),
            Some(Event::EndFile {
                reason: 2,
                error: -13,
            }),
            Some(Event::Other(99)),
        ] {
            assert_eq!(step(event.as_ref(), false), None, "{event:?}");
        }
    }
}
