// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Work a quit starts that must end before the process does.
//!
//! GPUI waits for the futures of the `on_app_quit` handlers no longer
//! than its `SHUTDOWN_TIMEOUT` (200 ms in GPUI 0.3.0), then logs
//! `timed out waiting on app_will_quit`, leaves the event loop, and the process
//! exits with whatever still runs. Stopping the download engine takes
//! longer, and so may quitting mpv, whose end is what saves the last
//! position. So a handler starts that work on a thread of its own and
//! keeps a [`Pending`] for it ([`QuitWork::begin`]), and its future is
//! ready at once. Once the event loop is over and the window gone,
//! `shell::run` waits for every [`Pending`] to be dropped
//! ([`QuitWork::wait`]), no longer than [`QUIT_WAIT`], and only then lets
//! go of the library's writer lock.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The longest the process waits, once the window is gone, for the work
/// its quit started: past it, what still runs is cut short, as a crash
/// would cut it, and the database stays as its last transaction left
/// it. It covers mpv's two seconds to quit before it is killed, with the
/// engine's stop, under a tenth of a second, beside it.
pub const QUIT_WAIT: Duration = Duration::from_secs(5);

/// Work under way, by name: each ends when its sender is dropped.
type Under = Vec<(&'static str, mpsc::Receiver<()>)>;

/// The work a quit started and the process waits for; one per app, a
/// global.
#[derive(Clone, Default)]
pub struct QuitWork(Arc<Mutex<Under>>);

impl gpui::Global for QuitWork {}

/// Work under way: it is over when this is dropped.
#[must_use = "the work counts as over once this is dropped"]
#[derive(Debug)]
pub struct Pending {
    _over: mpsc::Sender<()>,
}

impl QuitWork {
    /// Notes work called `name` under way, until the returned
    /// [`Pending`] is dropped.
    pub fn begin(&self, name: &'static str) -> Pending {
        let (over, waited) = mpsc::channel();
        self.lock().push((name, waited));
        Pending { _over: over }
    }

    /// Waits for the work begun so far, all of it together no longer
    /// than `within`. Returns the names of what was still under way.
    #[must_use]
    pub fn wait(&self, within: Duration) -> Vec<&'static str> {
        let deadline = Instant::now() + within;
        let work = std::mem::take(&mut *self.lock());
        let mut late = Vec::new();
        for (name, waited) in work {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(RecvTimeoutError::Timeout) = waited.recv_timeout(left) {
                late.push(name);
            }
        }
        late
    }

    fn lock(&self) -> MutexGuard<'_, Under> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Work that ends in time is waited for until it ends, and none is
    /// late.
    #[test]
    fn work_that_ends_is_waited_for() {
        let work = QuitWork::default();
        for name in ["one", "two"] {
            let pending = work.begin(name);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                drop(pending);
            });
        }
        let started = Instant::now();
        assert_eq!(work.wait(Duration::from_secs(10)), Vec::<&str>::new());
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(100), "{took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    /// Work that never ends is waited for no longer than asked, and named.
    #[test]
    fn work_that_hangs_is_given_up_on_in_time() {
        let work = QuitWork::default();
        let _hangs = work.begin("hangs");
        drop(work.begin("done"));
        let started = Instant::now();
        assert_eq!(work.wait(Duration::from_millis(150)), ["hangs"]);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(150), "{took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }
}
