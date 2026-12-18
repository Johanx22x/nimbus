// SPDX-FileCopyrightText: 2026 The Teno contributors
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

/// Paths are stored as their raw bytes, so names that are not UTF-8 survive.
#[cfg(not(unix))]
pub fn path_to_blob(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

/// The inverse of [`path_to_blob`].
#[cfg(not(unix))]
pub fn blob_to_path(blob: Vec<u8>) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(&blob).into_owned())
}

/// Checks that a path from a scan stays inside its library folder.
pub fn check_relative(path: &Path) -> Result<()> {
    let inside = !path.as_os_str().is_empty()
        && path.components().all(|c| matches!(c, Component::Normal(_)));
    if inside {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{} is not a path inside the library folder",
            path.display()
        )))
    }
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
