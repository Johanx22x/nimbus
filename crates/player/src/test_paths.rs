// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Absolute paths for tests that need one but never touch it.

use std::path::PathBuf;

/// `unix`, an absolute Unix path, as an absolute path of this platform:
/// itself on Unix, and on drive `C:` with backslashes on Windows.
pub(crate) fn abs(unix: &str) -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from(unix)
    }
    #[cfg(windows)]
    {
        PathBuf::from(format!("C:{}", unix.replace('/', "\\")))
    }
}
