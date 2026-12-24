// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the media to be played needs: the files to read and the stream
//! ports to reach. On Linux the sandbox grants exactly that
//! (`sandbox::Granted`); on Windows, without a sandbox, it only travels
//! with the launch.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use crate::ipc::Target;

/// What the media mpv is to play needs to read, and the stream ports it
/// connects to. Built from what the player checked before loading.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Access {
    pub(crate) files: BTreeSet<PathBuf>,
    pub(crate) folders: BTreeSet<PathBuf>,
    pub(crate) ports: BTreeSet<u16>,
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Paths name what plays: counts only.
        f.debug_struct("Access")
            .field("files", &self.files.len())
            .field("folders", &self.folders.len())
            .field("ports", &self.ports)
            .finish()
    }
}

impl Access {
    /// Nothing: no media.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A file to play or add as a track, absolute and canonical. It is
    /// granted, and so are the video, audio and subtitle files beside it
    /// when their folder is safe.
    #[must_use]
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.files.insert(path.into());
        self
    }

    /// A fonts folder, absolute and canonical: its font files are
    /// granted where the folder is safe; else it is left out.
    #[must_use]
    pub fn folder(mut self, path: impl Into<PathBuf>) -> Self {
        self.folders.insert(path.into());
        self
    }

    /// A TCP port to connect to (the stream server's, on loopback).
    #[must_use]
    pub fn port(mut self, port: u16) -> Self {
        self.ports.insert(port);
        self
    }

    /// A file to play or add as a track, or a loopback URL.
    pub(crate) fn target(&mut self, target: &Target) {
        if let Some(path) = target.local_path() {
            self.files.insert(path.to_path_buf());
        }
        if let Some(port) = target.port() {
            self.ports.insert(port);
        }
    }

    #[cfg(unix)]
    pub(crate) fn ports(&self) -> &BTreeSet<u16> {
        &self.ports
    }
}
