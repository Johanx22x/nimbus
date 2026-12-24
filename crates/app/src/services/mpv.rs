// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which mpv Play would start, and whether it can (ADR 0022; M3 plan,
//! G9): the state Settings → Player shows on its mpv row, and the "mpv
//! is needed" dialog Play opens when there is none or it is too old.
//!
//! The services look for mpv at start, and again when it matters
//! ([`super::Services::player_state`]); [`MpvState::from_player`] reads
//! that. A new mpv chosen in the settings is checked with `mpv
//! --version`, which may take seconds: off the UI thread, through the
//! [`MpvProbe`] global the app sets at start. Without the global nothing
//! is checked, so tests never start a program unless they set a fake.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::Global;
use player::process::{FindError, MIN_VERSION, MpvBinary, Version};

use super::PlayerState;

/// What is known of the mpv Play would start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MpvState {
    /// Not checked yet.
    Unchecked,
    /// Being checked.
    Checking,
    /// It can be started.
    Ready {
        /// Its absolute, canonical path.
        path: PathBuf,
        /// The version it reported.
        version: Version,
    },
    /// No mpv at the chosen path, or none on `PATH`.
    Missing,
    /// Older than [`MIN_VERSION`].
    TooOld {
        /// Where it is.
        path: Option<PathBuf>,
        /// The version it reported.
        version: Version,
    },
    /// Found and checked, and it would not start.
    Failed {
        /// Where it is.
        path: Option<PathBuf>,
    },
    /// Found, and this system cannot sandbox it (ADR 0031): it is not
    /// started.
    NoSandbox {
        /// Where it is.
        path: Option<PathBuf>,
    },
    /// Found, and refused by a check: who may change it, its execute
    /// bit, or a version it would not say.
    Refused {
        /// Where it is.
        path: Option<PathBuf>,
        /// The check that failed.
        problem: FindError,
    },
}

impl MpvState {
    /// The state a check gave: `found` from [`MpvBinary::find_in`], and
    /// `candidate`, the file it checked ([`MpvBinary::candidate`]), to
    /// show where a refused one is.
    #[must_use]
    pub fn from_check(found: Result<MpvBinary, FindError>, candidate: Option<PathBuf>) -> Self {
        match found {
            Ok(binary) => Self::Ready {
                path: binary.path().to_path_buf(),
                version: binary.version(),
            },
            Err(FindError::NotFound) => Self::Missing,
            Err(FindError::TooOld(version)) => Self::TooOld {
                path: candidate,
                version,
            },
            Err(problem) => Self::Refused {
                path: candidate,
                problem,
            },
        }
    }

    /// The state of the mpv the services looked for
    /// ([`super::Services::player_state`]); one not ready is shown at
    /// `candidate`, the file their check took
    /// ([`super::Services::mpv_candidate`]). One that was found but
    /// would not start counts as refused.
    #[must_use]
    pub fn from_player(state: &PlayerState, candidate: Option<PathBuf>) -> Self {
        match state {
            PlayerState::NotStarted => Self::Unchecked,
            PlayerState::Checking => Self::Checking,
            PlayerState::Ready { version, path, .. } => Self::Ready {
                path: path.clone(),
                version: *version,
            },
            PlayerState::Missing(e) => Self::from_check(Err(*e), candidate),
            PlayerState::Failed => Self::Failed { path: candidate },
            PlayerState::NoSandbox(_) => Self::NoSandbox { path: candidate },
        }
    }

    /// Whether Play can start it.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Whether it is known that Play cannot start it: what opens the
    /// "mpv is needed" dialog. Not while unchecked or checking.
    #[must_use]
    pub fn blocks_play(&self) -> bool {
        matches!(
            self,
            Self::Missing
                | Self::TooOld { .. }
                | Self::Refused { .. }
                | Self::Failed { .. }
                | Self::NoSandbox { .. }
        )
    }

    /// The file it is about, if any.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Ready { path, .. } => Some(path),
            Self::TooOld { path, .. }
            | Self::Refused { path, .. }
            | Self::Failed { path }
            | Self::NoSandbox { path } => path.as_deref(),
            Self::Unchecked | Self::Checking | Self::Missing => None,
        }
    }

    /// The oldest version that is started.
    #[must_use]
    pub fn needed() -> Version {
        MIN_VERSION
    }
}

/// Checks the mpv at a chosen path (`None`: the first on `PATH`). It
/// may block for seconds: call it off the UI thread.
pub type ProbeFn = dyn Fn(Option<&Path>) -> MpvState + Send + Sync;

/// The check the app uses, as a GPUI global; tests set a fake.
#[derive(Clone)]
pub struct MpvProbe(pub Arc<ProbeFn>);

impl Global for MpvProbe {}

impl MpvProbe {
    /// The real check, on this process's `PATH`: it starts the binary
    /// with `--version` ([`MpvBinary::find_in`]).
    #[must_use]
    pub fn system() -> Self {
        Self::on_path(std::env::var_os("PATH"))
    }

    /// The real check with `search_path` as `PATH`.
    #[must_use]
    pub fn on_path(search_path: Option<OsString>) -> Self {
        Self(Arc::new(move |configured: Option<&Path>| {
            let search = search_path.as_deref();
            let candidate = MpvBinary::candidate(configured, search).ok();
            MpvState::from_check(MpvBinary::find_in(configured, search), candidate)
        }))
    }

    /// Checks `configured`.
    #[must_use]
    pub fn check(&self, configured: Option<&Path>) -> MpvState {
        (self.0)(configured)
    }
}

#[cfg(test)]
mod tests;
