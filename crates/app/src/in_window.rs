// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video in the window (M4, ADR 0035): the main window's video
//! subsurface, the player helper beside Nimbus's executable, and the GPU
//! they share. When any of the three is missing, video plays in mpv's
//! own window, as in M3. Linux only: elsewhere `in_window_none.rs`
//! stands in.

use std::path::{Path, PathBuf};
use std::time::Duration;

use player::process::{
    Gpu, HelperGrants, HelperLaunch, HelperOptions, LaunchOptions, MpvBinary, Sound,
};

/// The window's video subsurface (the other systems' module has a type
/// of this name with no values).
pub type Surface = video::VideoSurface;

/// The helper's file name, beside Nimbus's executable (ADR 0034).
pub const HELPER: &str = "helper";

/// What playing in the window needs, found once the main window opens.
#[derive(Clone, Debug)]
pub struct InWindow {
    /// The window's video subsurface.
    pub surface: video::VideoSurface,
    /// The helper binary, absolute.
    pub helper: PathBuf,
    /// The compositor's main device, which the helper renders on.
    pub gpu: Gpu,
}

impl PartialEq for InWindow {
    fn eq(&self, other: &Self) -> bool {
        self.surface.same(&other.surface) && self.helper == other.helper && self.gpu == other.gpu
    }
}

impl Eq for InWindow {}

impl InWindow {
    /// The window's video subsurface.
    #[must_use]
    pub fn surface(&self) -> &Surface {
        &self.surface
    }

    /// Attaches the video subsurface to `window` and finds the helper
    /// and the GPU. `None`, with the reason logged, when video cannot
    /// play in the window here.
    #[must_use]
    pub fn attach(window: &gpui::Window) -> Option<Self> {
        let helper = helper_beside(std::env::current_exe().ok()?.as_path())?;
        Self::attach_with(window, helper)
    }

    /// As [`InWindow::attach`], with the helper at `helper`.
    #[must_use]
    pub fn attach_with(window: &gpui::Window, helper: PathBuf) -> Option<Self> {
        let surface = match video::VideoSurface::attach(window) {
            Ok(surface) => surface,
            Err(e) => {
                tracing::info!("video plays in mpv's window: {e}");
                return None;
            }
        };
        match Gpu::for_render_node(surface.render_node()) {
            Ok(gpu) => Some(Self {
                surface,
                helper,
                gpu,
            }),
            Err(e) => {
                tracing::info!("video plays in mpv's window: {e}");
                surface.shutdown();
                None
            }
        }
    }
}

/// How often the watchdog's clock ticks while a session is on, drawn or
/// not (ADR 0035).
pub const WATCH_EVERY: Duration = Duration::from_millis(250);

/// Keeps the window in step with `surface` for as long as the app runs.
///
/// - Each time a frame starts or stops showing, or a session starts or
///   ends, every window is drawn again, so the hole opens and closes with
///   it: after a kill, nothing of the desktop shows through.
/// - While a session is on, every [`WATCH_EVERY`] the watchdog starts
///   watching GPUI's next frame ([`video::VideoSurface::painted`]), even
///   if GPUI draws nothing: a helper whose buffer stalls on screen is
///   found while the window is idle too.
pub fn keep_in_step(surface: &video::VideoSurface, cx: &mut gpui::App) {
    let changes = surface.changes();
    cx.spawn(async move |cx| {
        while changes.recv().await.is_ok() {
            cx.refresh();
        }
    })
    .detach();
    let surface = surface.clone();
    cx.spawn(async move |cx| {
        while !surface.is_shut_down() {
            cx.background_executor().timer(WATCH_EVERY).await;
            if surface.live() {
                surface.painted();
            }
        }
    })
    .detach();
}

impl InWindow {
    /// The player on the helper, its frames to this subsurface, with
    /// `fallback` (mpv in its own window) standing in when the helper
    /// cannot start or is stopped (ADR 0034, ADR 0035). Its run folders
    /// go under `runtime_dir`; with `sound`, it gets the sound server.
    ///
    /// # Errors
    /// When the player's thread cannot start.
    pub fn player(
        &self,
        runtime_dir: &Path,
        hwdec: bool,
        sound: bool,
        fallback: Option<(MpvBinary, LaunchOptions)>,
    ) -> std::io::Result<player::HelperPlayer> {
        let sound = if sound { Sound::PipeWire } else { Sound::Off };
        let grants = HelperGrants::new(self.gpu.clone()).sound(sound);
        let launch = HelperLaunch::new(&self.helper, HelperOptions::new(runtime_dir, grants))
            .hardware_decoding(hwdec);
        let surface = self.surface.clone();
        player::HelperPlayer::new(launch, move || surface.sink(), fallback)
    }
}

/// The helper beside the executable `exe`, if it is there.
fn helper_beside(exe: &Path) -> Option<PathBuf> {
    let helper = exe.parent()?.join(HELPER);
    if helper.is_file() {
        Some(helper)
    } else {
        tracing::info!("video plays in mpv's window: no player helper beside the executable");
        None
    }
}

/// The main window's [`InWindow`], once it is open; `None` inside when
/// video cannot play in the window.
#[derive(Default)]
pub struct InWindowGlobal(pub Option<InWindow>);

impl gpui::Global for InWindowGlobal {}

/// A video subsurface for the views' tests, without the helper and the
/// GPU that [`InWindow`] needs: the root shows the video area over it.
#[cfg(test)]
pub struct TestSurface(pub video::VideoSurface);

#[cfg(test)]
impl gpui::Global for TestSurface {}

#[cfg(test)]
mod tests {
    use super::{WATCH_EVERY, helper_beside, keep_in_step};
    use gpui::TestAppContext;

    #[gpui::test]
    fn an_idle_window_still_runs_the_watchdog(cx: &mut TestAppContext) {
        let surface = video::VideoSurface::without_wayland();
        cx.update(|cx| keep_in_step(&surface, cx));
        // No session: nothing to watch.
        cx.executor().advance_clock(WATCH_EVERY * 2);
        cx.run_until_parked();
        assert_eq!(surface.stats().watches, 0);
        // A session, and GPUI draws nothing at all.
        let _sink = surface.sink();
        assert!(surface.live());
        cx.executor().advance_clock(WATCH_EVERY);
        cx.run_until_parked();
        assert_eq!(surface.stats().watches, 1, "the timer started a watch");
        // Once shut down, the timer stops.
        surface.shutdown();
        cx.executor().advance_clock(WATCH_EVERY * 4);
        cx.run_until_parked();
        assert_eq!(surface.stats().watches, 1);
    }

    /// Counts its renders.
    struct Drawn(std::rc::Rc<std::cell::Cell<u32>>);

    impl gpui::Render for Drawn {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            self.0.set(self.0.get() + 1);
            gpui::div()
        }
    }

    #[gpui::test]
    fn a_session_starting_or_ending_redraws_the_window(cx: &mut TestAppContext) {
        let surface = video::VideoSurface::without_wayland();
        let drawn = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = drawn.clone();
        let _window = cx.add_window(move |_, _| Drawn(count));
        cx.update(|cx| keep_in_step(&surface, cx));
        cx.run_until_parked();
        let before = drawn.get();
        let sink = surface.sink();
        cx.run_until_parked();
        assert!(drawn.get() > before, "a session start draws the window");
        let before = drawn.get();
        drop(sink);
        cx.run_until_parked();
        assert!(drawn.get() > before, "and so does its end");
        let before = drawn.get();
        cx.run_until_parked();
        assert_eq!(drawn.get(), before, "nothing changed, nothing drawn");
    }

    #[test]
    fn the_helper_is_looked_for_beside_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(domain::product::BINARY);
        assert_eq!(helper_beside(&exe), None);
        std::fs::write(dir.path().join(super::HELPER), b"").unwrap();
        assert_eq!(helper_beside(&exe), Some(dir.path().join(super::HELPER)));
        // A folder by that name is not a helper.
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join(super::HELPER)).unwrap();
        assert_eq!(
            helper_beside(&other.path().join(domain::product::BINARY)),
            None
        );
    }
}
