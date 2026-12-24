// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the app keeps its files.
//!
//! - Unix: the XDG folders, as `directories` gives them for the binary's
//!   name (`~/.config/nimbus`, `~/.local/share/nimbus`,
//!   `~/.cache/nimbus`), as before this module; the logs under the state
//!   folder (`~/.local/state/nimbus/logs`), or the local data folder where
//!   there is none.
//! - Windows: the settings roam with the user (`%APPDATA%\Nimbus`); the
//!   database and the caches stay on this machine
//!   (`%LOCALAPPDATA%\Nimbus\data`, `\cache`, `\logs`), since SQLite
//!   files, caches and logs should not roam.

use std::path::PathBuf;

/// The app's folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    /// Settings and feeds.
    pub config: PathBuf,
    /// The library database.
    pub data: PathBuf,
    /// Caches: covers, the catalog, the stream cache.
    pub cache: PathBuf,
    /// The log files.
    pub logs: PathBuf,
}

impl AppDirs {
    /// The folders of the app whose binary is `binary` and whose name
    /// people see is `name`. `None` without a home folder.
    #[must_use]
    pub fn new(binary: &str, name: &str) -> Option<Self> {
        #[cfg(unix)]
        {
            let _ = name;
            let dirs = directories::ProjectDirs::from_path(PathBuf::from(binary))?;
            Some(Self {
                config: dirs.config_dir().to_owned(),
                data: dirs.data_dir().to_owned(),
                cache: dirs.cache_dir().to_owned(),
                logs: dirs
                    .state_dir()
                    .unwrap_or_else(|| dirs.data_local_dir())
                    .join("logs"),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = binary;
            let base = directories::BaseDirs::new()?;
            let local = base.data_local_dir().join(name);
            Some(Self {
                config: base.config_dir().join(name),
                data: local.join("data"),
                cache: local.join("cache"),
                logs: local.join("logs"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AppDirs;

    #[cfg(unix)]
    #[test]
    fn unix_folders_are_the_xdg_ones_of_the_binary() {
        let dirs = AppDirs::new("example-app", "Example App").unwrap();
        let xdg = directories::ProjectDirs::from_path("example-app".into()).unwrap();
        assert_eq!(dirs.config, xdg.config_dir());
        assert_eq!(dirs.data, xdg.data_dir());
        assert_eq!(dirs.cache, xdg.cache_dir());
        let state = xdg.state_dir().unwrap_or_else(|| xdg.data_local_dir());
        assert_eq!(dirs.logs, state.join("logs"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_settings_roam_and_the_rest_stays_local() {
        let dirs = AppDirs::new("example-app", "Example App").unwrap();
        let base = directories::BaseDirs::new().unwrap();
        assert_eq!(dirs.config, base.config_dir().join("Example App"));
        assert_eq!(
            dirs.data,
            base.data_local_dir().join("Example App").join("data")
        );
        assert_eq!(
            dirs.cache,
            base.data_local_dir().join("Example App").join("cache")
        );
        assert_eq!(
            dirs.logs,
            base.data_local_dir().join("Example App").join("logs")
        );
        assert_ne!(
            base.config_dir(),
            base.data_local_dir(),
            "roaming and local differ"
        );
    }
}
