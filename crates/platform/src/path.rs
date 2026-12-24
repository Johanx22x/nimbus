// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! How a path inside a folder is written for people and for comparing:
//! with `/` between its parts on every system, as torrents and stored
//! rows write them.

use std::path::Path;

/// `rel`, a path inside a folder, with `/` between its parts. On Unix
/// that is the path itself (names that are not UTF-8 are replaced); on
/// Windows its `\` separators become `/`.
#[must_use]
pub fn slashed(rel: &Path) -> String {
    #[cfg(unix)]
    {
        rel.to_string_lossy().into_owned()
    }
    #[cfg(not(unix))]
    {
        let parts: Vec<_> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        parts.join("/")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::slashed;

    #[test]
    fn parts_are_joined_by_forward_slashes() {
        let rel = Path::new("Example Show").join("Subs").join("01.en.ass");
        assert_eq!(slashed(&rel), "Example Show/Subs/01.en.ass");
        assert_eq!(slashed(Path::new("01.mkv")), "01.mkv");
    }
}
