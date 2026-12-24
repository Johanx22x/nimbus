// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Conversions between domain values and SQLite columns.

use std::path::{Component, Path, PathBuf};

use domain::library::{ContentHash, Number};

use crate::error::{Error, Result};

/// Paths are stored as their raw bytes, so names that are not UTF-8 survive.
#[cfg(unix)]
pub fn path_to_blob(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

/// The inverse of [`path_to_blob`].
#[cfg(unix)]
pub fn blob_to_path(blob: Vec<u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(blob))
}

/// Paths are stored as UTF-8 (Windows names are UTF-16, and an unpaired
/// surrogate is replaced). A path inside a library folder is stored with
/// `/` between its parts, as on Unix, so stored rows have one spelling
/// on every system; a library folder (`C:\...`) is stored as spelled.
#[cfg(not(unix))]
pub fn path_to_blob(path: &Path) -> Vec<u8> {
    if is_inside(path) {
        platform::path::slashed(path).into_bytes()
    } else {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

/// The inverse of [`path_to_blob`]: a path inside a library folder comes
/// back in the system's spelling, so it joins to a folder held as
/// `\\?\C:\...`, where `/` is not a separator.
#[cfg(not(unix))]
pub fn blob_to_path(blob: Vec<u8>) -> PathBuf {
    let text = String::from_utf8(blob)
        .unwrap_or_else(|bad| String::from_utf8_lossy(bad.as_bytes()).into_owned());
    let path = PathBuf::from(text);
    if is_inside(&path) {
        path.components().collect()
    } else {
        path
    }
}

/// Neither a drive, a share nor a leading separator: a path to join to a
/// folder.
#[cfg(not(unix))]
fn is_inside(path: &Path) -> bool {
    !path.has_root() && !matches!(path.components().next(), Some(Component::Prefix(_)))
}

/// The canonical spelling of a library folder: absolute, with `.` and
/// repeated or trailing separators removed, so `/lib`, `/lib/` and
/// `/lib/./` are one folder. `..` is rejected rather than resolved: with
/// symbolic links, `/a/../lib` is not always `/lib`, and storage does not
/// read the file system to find out. Symbolic links are kept as written;
/// a caller that wants them resolved canonicalises the path first.
pub fn normalize_folder(path: &Path) -> Result<PathBuf> {
    let invalid = || {
        Error::Invalid(format!(
            "library folder {} must be an absolute path without `..`",
            path.display()
        ))
    };
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(invalid()),
        }
    }
    Ok(out)
}

/// The canonical spelling of a path inside a library folder: relative,
/// without `.`, `..` or trailing separators.
pub fn normalize_relative(path: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => {
                return Err(Error::Invalid(format!(
                    "{} is not a path inside the library folder",
                    path.display()
                )));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Error::Invalid("empty path in the scan".into()));
    }
    Ok(out)
}

pub fn hash_from_blob(blob: &[u8]) -> Result<ContentHash> {
    <[u8; 32]>::try_from(blob)
        .map(ContentHash::from_bytes)
        .map_err(|_| Error::Invalid(format!("stored hash has {} bytes", blob.len())))
}

pub fn number_to_sql(n: Option<Number>) -> Option<i64> {
    n.map(|n| i64::from(n.thousandths()))
}

pub fn number_from_sql(v: Option<i64>) -> Result<Option<Number>> {
    v.map(|v| to_u32(v, "number").map(Number::from_thousandths))
        .transpose()
}

pub fn to_u32(v: i64, what: &str) -> Result<u32> {
    u32::try_from(v).map_err(|_| Error::Invalid(format!("stored {what} {v} is out of range")))
}

pub fn size_to_sql(size: u64) -> Result<i64> {
    i64::try_from(size).map_err(|_| Error::Invalid(format!("file size {size} is too large")))
}

pub fn size_from_sql(v: i64) -> Result<u64> {
    u64::try_from(v).map_err(|_| Error::Invalid(format!("stored file size {v} is negative")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_inside_a_library_folder_are_stored_with_forward_slashes() {
        let rel = Path::new("Example Show").join("Season 1").join("01.mkv");
        assert_eq!(path_to_blob(&rel), b"Example Show/Season 1/01.mkv");
        // Read back in the system's own spelling, so it joins to a root.
        let back = blob_to_path(b"Example Show/Season 1/01.mkv".to_vec());
        assert_eq!(back.as_os_str(), rel.as_os_str());
    }

    #[test]
    fn library_folders_are_stored_as_spelled() {
        let root = std::env::temp_dir().join("Example Library");
        let blob = path_to_blob(&root);
        assert_eq!(blob, root.to_str().unwrap().as_bytes());
        assert_eq!(blob_to_path(blob).as_os_str(), root.as_os_str());
    }
}
