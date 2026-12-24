// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video in the window, where there is none: video in the window is a
//! Wayland subsurface (ADR 0035), so on other systems video always plays
//! in mpv's own window, as in M3.
//!
//! The names match the Linux module's, but [`InWindow`] and [`Surface`]
//! have no values: the code that handles video in the window builds
//! everywhere and never runs here. [`InWindowGlobal`] always holds
//! `None`, so Settings → Player offers only the separate window.

/// The window's video subsurface: none here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Surface {}

impl Surface {
    /// Whether a frame is on screen.
    #[must_use]
    pub fn showing(&self) -> bool {
        match *self {}
    }

    /// Whether a session is on.
    #[must_use]
    pub fn live(&self) -> bool {
        match *self {}
    }

    /// Drops the subsurface.
    pub fn shutdown(&self) {
        match *self {}
    }
}

/// What playing in the window needs: never found here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InWindow {}

impl InWindow {
    /// Always `None`: video cannot play in the window here.
    #[must_use]
    pub fn attach(_window: &gpui::Window) -> Option<Self> {
        tracing::info!("video plays in mpv's window");
        None
    }

    /// The window's video subsurface.
    #[must_use]
    pub fn surface(&self) -> &Surface {
        match *self {}
    }
}

/// Keeps the window in step with `surface`: there is none.
pub fn keep_in_step(surface: &Surface, _cx: &mut gpui::App) {
    match *surface {}
}

/// The main window's [`InWindow`]: always `None` here.
#[derive(Default)]
pub struct InWindowGlobal(pub Option<InWindow>);

impl gpui::Global for InWindowGlobal {}

/// A video subsurface for the views' tests: none here.
#[cfg(test)]
pub struct TestSurface(pub Surface);

#[cfg(test)]
impl gpui::Global for TestSurface {}
