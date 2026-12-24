// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Streams of a download's files, for the player (ADR 0026).

use domain::ids::DownloadId;
use torrent::StreamHandle;

use super::{DownloadError, DownloadService};

impl DownloadService {
    /// A stream of file `file` (its index in the torrent) of download
    /// `id`, served on the loopback stream server while the handle
    /// lives. The engine is started for it if needed; the file must be
    /// one the download fetches.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`]; what the engine failed with
    /// ([`torrent::EngineError::InvalidSelection`] for a file it does not
    /// fetch).
    pub fn stream(&self, id: DownloadId, file: usize) -> Result<StreamHandle, DownloadError> {
        let mut handle = None;
        self.act(|this, inner, after| {
            let hash = inner.rows.get(&id).ok_or(DownloadError::NotFound)?.hash();
            let engine = this.ensure_engine(inner, after)?;
            handle = Some(engine.stream(hash, file)?);
            Ok(())
        })?;
        handle.ok_or(DownloadError::NotFound)
    }
}
