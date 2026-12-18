// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A folder of page images.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::natural::natural_cmp;
use crate::source::{check_index, is_hidden, is_image_name};
use crate::{BookLimits, Page, PageSource, ReaderError};

/// A folder whose image files are the pages, in natural order.
///
/// Only the folder's own files count: subfolders, hidden files, archives
/// and other files are ignored. A symbolic link among the entries, or a
/// name that is not UTF-8, refuses the folder. The folder path itself may
/// be a link: it is the user's choice.
pub struct FolderSource {
    files: Vec<PathBuf>,
    pages: Vec<Page>,
    limits: BookLimits,
}

impl FolderSource {
    /// Lists the folder at `path`.
    ///
    /// # Errors
    ///
    /// I/O errors, [`ReaderError::TooManyEntries`], [`ReaderError::Symlink`],
    /// [`ReaderError::NonUtf8Name`], [`ReaderError::EntryTooLarge`] or
    /// [`ReaderError::NoPages`].
    pub fn open(path: &Path, limits: BookLimits) -> Result<Self, ReaderError> {
        let mut found: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut count: u64 = 0;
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
            let Some(name) = raw.to_str() else {
                return Err(ReaderError::NonUtf8Name {
                    name: raw.to_string_lossy().into_owned(),
                });
            };
            // `file_type` does not follow links, unlike `metadata`.
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(ReaderError::Symlink {
                    name: name.to_owned(),
                });
            }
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
                name: name.clone(),
                size: Some(*size),
            })
            .collect();
        let files = found.into_iter().map(|(_, path, _)| path).collect();
        Ok(Self {
            files,
            pages,
            limits,
        })
    }
}

impl std::fmt::Debug for FolderSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderSource")
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl PageSource for FolderSource {
    fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError> {
        check_index(index, self.pages.len())?;
        let path = &self.files[index];
        // Re-check at read time: the file may have been swapped for a link
        // or grown since the folder was listed.
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(ReaderError::Symlink {
                name: self.pages[index].name.clone(),
            });
        }
        let limit = self.limits.max_entry_size;
        let mut bytes = Vec::new();
        File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(ReaderError::EntryTooLarge {
                name: self.pages[index].name.clone(),
                size: bytes.len() as u64,
                limit,
            });
        }
        Ok(bytes)
    }
}
