// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A folder of page images.

#[cfg(unix)]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::natural::natural_cmp;
use crate::source::{check_index, is_hidden, is_image_name};
use crate::{BookLimits, Page, PageSource, ReaderError};

/// A folder whose image files are the pages, in natural order.
///
/// Only the folder's own files count: subfolders, hidden files, archives
/// and other files are ignored. Symbolic links and names that are not
/// UTF-8 are never read either; those that look like pages are counted in
/// [`PageSource::skipped`], so the UI can say some pages were left out.
/// The folder path itself may be a link: it is the user's choice. The
/// folder is held open, and pages are opened relative to it, so moving
/// or swapping the folder after it was opened cannot redirect a read.
/// On Windows, which has no opens relative to a folder, pages are opened
/// by path instead, and the folder is held without delete sharing, so
/// it cannot be moved, deleted or swapped while it is held.
pub struct FolderSource {
    /// The folder, held open.
    dir: File,
    /// Page file names, in page order.
    names: Vec<String>,
    /// The folder's path, which the held folder pins (see above).
    #[cfg(not(unix))]
    path: PathBuf,
    pages: Vec<Page>,
    skipped: usize,
    limits: BookLimits,
}

impl FolderSource {
    /// Lists the folder at `path`.
    ///
    /// # Errors
    ///
    /// I/O errors, [`ReaderError::TooManyEntries`],
    /// [`ReaderError::EntryTooLarge`] or [`ReaderError::NoPages`].
    pub fn open(path: &Path, limits: BookLimits) -> Result<Self, ReaderError> {
        Self::open_with(path, limits, true, || {})
    }

    /// Opens the folder at `path`, following a link there only when
    /// `follow` is set, lists it, and checks that the path still names
    /// the folder that was opened. `between` runs after the open and
    /// before the listing, so tests can swap the folder there.
    pub(crate) fn open_with(
        path: &Path,
        limits: BookLimits,
        follow: bool,
        between: impl FnOnce(),
    ) -> Result<Self, ReaderError> {
        let dir = open_dir(path, follow)?;
        between();
        let mut source = Self::list(path, limits, dir)?;
        let now = if follow {
            fs::metadata(path)?
        } else {
            fs::symlink_metadata(path)?
        };
        if !now.is_dir() || !same_folder(&source.dir, &now, path, follow)? {
            return Err(io::Error::other("the folder changed while it was read").into());
        }
        source.limits = limits;
        Ok(source)
    }

    fn list(path: &Path, limits: BookLimits, dir: File) -> Result<Self, ReaderError> {
        let mut found: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut count: u64 = 0;
        let mut skipped = 0;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            count += 1;
            if count > limits.max_entries {
                return Err(ReaderError::TooManyEntries {
                    count,
                    limit: limits.max_entries,
                });
            }
            let raw = entry.file_name();
            // `file_type` does not follow links, unlike `metadata`.
            let kind = entry.file_type()?;
            let Some(name) = raw.to_str().filter(|_| !kind.is_symlink()) else {
                let lossy = raw.to_string_lossy();
                if !is_hidden(&lossy) && is_image_name(&lossy) {
                    skipped += 1;
                }
                continue;
            };
            if !kind.is_file() || is_hidden(name) || !is_image_name(name) {
                continue;
            }
            let size = entry.metadata()?.len();
            if size > limits.max_entry_size {
                return Err(ReaderError::EntryTooLarge {
                    name: name.to_owned(),
                    size,
                    limit: limits.max_entry_size,
                });
            }
            found.push((name.to_owned(), entry.path(), size));
        }
        if found.is_empty() {
            return Err(ReaderError::NoPages);
        }
        found.sort_by(|a, b| natural_cmp(&a.0, &b.0));
        let pages = found
            .iter()
            .map(|(name, _, size)| Page {
                name: Arc::from(name.as_str()),
                size: Some(*size),
            })
            .collect();
        let names = found.into_iter().map(|(name, _, _)| name).collect();
        Ok(Self {
            dir,
            names,
            #[cfg(not(unix))]
            path: path.to_owned(),
            pages,
            skipped,
            limits,
        })
    }
}

impl std::fmt::Debug for FolderSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderSource")
            .field("pages", &self.pages.len())
            .field("skipped", &self.skipped)
            .finish_non_exhaustive()
    }
}

impl PageSource for FolderSource {
    fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn skipped(&self) -> usize {
        self.skipped
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        check_index(index, self.pages.len())?;
        // The file may have been swapped since the folder was listed.
        let file = self.open_page_at(index).map_err(|e| {
            if is_loop(&e) {
                ReaderError::Symlink {
                    name: self.pages[index].name.to_string(),
                }
            } else {
                ReaderError::Io(e)
            }
        })?;
        if !file.metadata()?.is_file() {
            return Err(ReaderError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{:?} is no longer a regular file", self.pages[index].name),
            )));
        }
        let limit = self.limits.max_entry_size;
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(ReaderError::EntryTooLarge {
                name: self.pages[index].name.to_string(),
                size: bytes.len() as u64,
                limit,
            });
        }
        Ok(bytes)
    }
}

impl FolderSource {
    /// Opens page `index` relative to the held folder.
    #[cfg(unix)]
    fn open_page_at(&self, index: usize) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = openat(&self.dir, self.names[index].as_str(), flags, Mode::empty())?;
        Ok(File::from(fd))
    }

    #[cfg(not(unix))]
    fn open_page_at(&self, index: usize) -> io::Result<File> {
        open_page(&self.path.join(&self.names[index]))
    }
}

/// Opens a folder, following a link at `path` only when `follow` is set.
#[cfg(unix)]
fn open_dir(path: &Path, follow: bool) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let nofollow = if follow { 0 } else { libc::O_NOFOLLOW };
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK | nofollow)
        .open(path)
}

/// Opens a folder, following a link at `path` only when `follow` is set,
/// and holds it so that it cannot be moved or deleted
/// ([`platform::fs::open_dir`]). `File::open` cannot open a folder on
/// Windows at all.
#[cfg(not(unix))]
fn open_dir(path: &Path, follow: bool) -> io::Result<File> {
    platform::fs::open_dir(path, follow)
}

/// Whether the folder at `path` now, which `now` describes, is the one
/// held in `dir`.
#[cfg(unix)]
fn same_folder(dir: &File, now: &fs::Metadata, _: &Path, _: bool) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = dir.metadata()?;
    Ok((held.dev(), held.ino()) == (now.dev(), now.ino()))
}

/// Whether the folder at `path` now is the one held in `dir`: the same
/// volume and file index.
#[cfg(not(unix))]
fn same_folder(dir: &File, _: &fs::Metadata, path: &Path, follow: bool) -> io::Result<bool> {
    let now = open_dir(path, follow)?;
    let (held, now) = (platform::fs::identity(dir)?, platform::fs::identity(&now)?);
    Ok((held.volume, held.index) == (now.volume, now.index))
}

/// Opens a page without following a link and without blocking on a FIFO
/// or a device, so a file swapped after listing cannot hang the reader.
#[cfg(unix)]
pub(crate) fn open_page(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Opens a page without following a link at its name
/// ([`platform::fs::open_no_follow`]).
#[cfg(not(unix))]
pub(crate) fn open_page(path: &Path) -> io::Result<File> {
    platform::fs::open_no_follow(path)
}

/// Whether opening failed because the path is a link.
fn is_loop(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        platform::fs::is_link_refused(error)
    }
}
