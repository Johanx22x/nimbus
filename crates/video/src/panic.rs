// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The panic hook of ADR 0035's safety model. A panic on the thread
//! that made a subsurface (GPUI's) unwinds through GPUI, which then
//! disconnects its `wl_display`, while our event thread may still be
//! using it. So, before the unwinding starts, the hook shuts down every
//! subsurface that thread made. It is chained to the hook before it, and
//! does nothing for panics on other threads or when no subsurface
//! exists.

use std::sync::{Arc, Mutex, Once, PoisonError, Weak};
use std::thread::ThreadId;

use crate::surface::Inner;

/// The subsurfaces to shut down, with the thread that made each.
static WATCHED: Mutex<Vec<(ThreadId, Weak<Inner>)>> = Mutex::new(Vec::new());

static HOOK: Once = Once::new();

/// Watches `inner`, made on this thread; the hook is installed the first
/// time.
pub(crate) fn watch(inner: &Arc<Inner>) {
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            on_panic();
            before(info);
        }));
    });
    let mut watched = WATCHED.lock().unwrap_or_else(PoisonError::into_inner);
    watched.retain(|(_, w)| w.strong_count() > 0);
    watched.push((std::thread::current().id(), Arc::downgrade(inner)));
}

/// Shuts down what this thread made. Never blocks on the list: a panic
/// while it is held (here, on another thread) skips it.
fn on_panic() {
    let me = std::thread::current().id();
    let mine: Vec<Arc<Inner>> = match WATCHED.try_lock() {
        Ok(watched) => watched
            .iter()
            .filter(|(thread, _)| *thread == me)
            .filter_map(|(_, w)| w.upgrade())
            .collect(),
        Err(_) => return,
    };
    for inner in mine {
        inner.shutdown_in_panic();
    }
}

#[cfg(test)]
mod tests {
    use crate::VideoSurface;

    #[test]
    fn a_panic_on_the_thread_that_made_it_shuts_the_surface_down() {
        let surface = VideoSurface::without_wayland();
        assert!(!surface.is_shut_down());
        let other = std::thread::spawn(|| {
            let surface = VideoSurface::without_wayland();
            let s = surface.clone();
            // A panic on another thread leaves this thread's alone.
            let _ = std::thread::spawn(|| panic!("elsewhere")).join();
            assert!(!s.is_shut_down());
            surface
        })
        .join()
        .unwrap();
        let caught = std::panic::catch_unwind(|| panic!("deliberate"));
        assert!(caught.is_err());
        assert!(surface.is_shut_down(), "the hook shut it down");
        assert!(!other.is_shut_down(), "made on another thread");
        // And it is inert from then on.
        let _sink = surface.sink();
        assert!(!surface.live());
    }

    #[test]
    fn a_panic_with_no_surface_alive_is_left_alone() {
        let surface = VideoSurface::without_wayland();
        drop(surface);
        let caught = std::panic::catch_unwind(|| panic!("no surface"));
        assert!(caught.is_err());
    }
}
