// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop application: the GPUI shell, its screens and the desktop
//! integration. The binary in `main.rs` only calls [`shell::run`].
//!
//! Where other crates plug in:
//! - **storage**: the library screen ([`ui::library`]) lists placeholder
//!   entries until it reads works from the database; [`nav::WorkKey`]
//!   stands in for its identifier.
//! - **reader**: opens chapter files; the reader ([`reader_view`]) hands
//!   their page bytes to [`images::ImageCache`] and draws them, and a
//!   reading session ([`ui::reading`]) saves the progress.
//! - **tracker**: [`account::Account`] takes login redirects from
//!   [`links::LinkInbox`] and checks them with the tracker crate's login
//!   functions.
//! - **design**: the approved tokens replace the placeholders in
//!   [`theme::Theme`].

pub mod account;
pub mod cli;
pub mod desktop;
pub mod feeds;
pub mod i18n;
pub mod images;
// Video in the window is a Wayland subsurface (ADR 0035). Elsewhere the
// same names stand for nothing, and video plays in mpv's own window.
#[cfg(target_os = "linux")]
pub mod in_window;
#[cfg(not(target_os = "linux"))]
#[path = "in_window_none.rs"]
pub mod in_window;
pub mod licences;
pub mod links;
pub mod logfile;
// The Teno to Nimbus move (ADR 0036): there was never a Teno on Windows.
#[cfg(unix)]
pub mod migrate;
pub mod nav;
pub mod prefs;
pub mod reader_view;
pub mod scroll;
pub mod services;
pub mod settings;
pub mod shell;
pub mod theme;
pub mod ui;

/// The generated, fictional test book, shared by the tests.
#[cfg(test)]
#[path = "../tests/fixtures/cbz.rs"]
pub(crate) mod cbz;

/// Absolute paths for tests, spelled for the system they run on.
#[cfg(test)]
pub(crate) mod test_paths {
    use std::path::PathBuf;

    /// `unix`, an absolute Unix path such as `/srv/shows`: itself on
    /// Unix, on drive `C:` (`C:\srv\shows`) on Windows, so a test means
    /// the same folder on both.
    pub(crate) fn abs(unix: &str) -> PathBuf {
        debug_assert!(unix.starts_with('/'), "{unix:?}");
        #[cfg(unix)]
        {
            PathBuf::from(unix)
        }
        #[cfg(not(unix))]
        {
            PathBuf::from(format!("C:{}", unix.replace('/', "\\")))
        }
    }
}
