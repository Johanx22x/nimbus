// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video in the window (M4, ADR 0035): the main window's video
//! subsurface, the player helper beside Teno's executable, and the GPU
//! they share. When any of the three is missing, video plays in mpv's
//! own window, as in M3.

use std::path::{Path, PathBuf};

use player::process::{
    Gpu, HelperGrants, HelperLaunch, HelperOptions, LaunchOptions, MpvBinary, Sound,
};

/// The helper's file name, beside Teno's executable (ADR 0034).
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

#[cfg(test)]
mod tests {
    use super::helper_beside;

    #[test]
    fn the_helper_is_looked_for_beside_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("teno");
        assert_eq!(helper_beside(&exe), None);
        std::fs::write(dir.path().join(super::HELPER), b"").unwrap();
        assert_eq!(helper_beside(&exe), Some(dir.path().join(super::HELPER)));
        // A folder by that name is not a helper.
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join(super::HELPER)).unwrap();
        assert_eq!(helper_beside(&other.path().join("teno")), None);
    }
}
