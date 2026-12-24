// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The private folder one mpv process writes to:
//! `$XDG_RUNTIME_DIR/<binary>/player/<random>/`, 0700, removed when the
//! process is done.

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use domain::product;

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The folder and what goes in it.
#[derive(Debug)]
pub(crate) struct RunDir {
    path: PathBuf,
}

impl RunDir {
    /// Creates a new folder under `runtime_dir`, which must be a folder
    /// of this user's that no one else can enter (the XDG base
    /// directory spec requires 0700). The `<binary>` and `player`
    /// folders on the way are created 0700, or checked to be this
    /// user's real folders and narrowed to 0700. The last one is new:
    /// 128 random bits, created with `mkdir`, which fails if it exists.
    pub(crate) fn create(runtime_dir: &Path) -> io::Result<Self> {
        if !runtime_dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the runtime folder is not absolute",
            ));
        }
        check_private(runtime_dir, false)?;
        let product = runtime_dir.join(product::BINARY);
        ensure_private(&product)?;
        let player = product.join("player");
        ensure_private(&player)?;

        let mut bits = [0u8; 16];
        getrandom::fill(&mut bits).map_err(|_| io::Error::other("no random source"))?;
        let name: String = bits
            .iter()
            .flat_map(|b| [HEX[usize::from(b >> 4)], HEX[usize::from(b & 0xf)]])
            .map(char::from)
            .collect();
        let path = player.join(name);
        DirBuilder::new().mode(0o700).create(&path)?;
        let dir = Self { path };
        for sub in [dir.config_dir(), dir.watch_later_dir()] {
            DirBuilder::new().mode(0o700).create(sub)?;
        }
        Ok(dir)
    }

    /// The folder itself.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// An empty folder given as `--config-dir`, so that no mpv
    /// configuration anywhere is read.
    pub(crate) fn config_dir(&self) -> PathBuf {
        self.path.join("config")
    }

    /// Where the `Q` key writes the position.
    pub(crate) fn watch_later_dir(&self) -> PathBuf {
        self.path.join("watch-later")
    }

    /// Where mpv would keep its watch history (it is turned off).
    pub(crate) fn watch_history_file(&self) -> PathBuf {
        self.path.join("watch-history.jsonl")
    }

    /// mpv's log, when asked for.
    pub(crate) fn log_file(&self) -> PathBuf {
        self.path.join("mpv.log")
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        // `remove_dir_all` does not follow links mpv may have left.
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Creates `path` 0700, or checks the folder already there.
fn ensure_private(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => check_private(path, true),
        Err(e) => Err(e),
    }
}

/// `path` is a real folder (not a link) owned by this user. When `fix`
/// is set, a wider mode is narrowed to 0700; otherwise it is refused.
fn check_private(path: &Path, fix: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the player's run folder is not a folder",
        ));
    }
    if meta.uid() != rustix::process::getuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the player's run folder belongs to another user",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        if !fix {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the runtime folder is open to other users",
            ));
        }
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
    }
    Ok(())
}
