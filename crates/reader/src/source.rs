// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page-source trait shared by every book format.

use std::ops::Range;
use std::sync::Arc;

use crate::{ReaderError, TargetSize};

/// One page of a book, in reading order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The page's name inside the book: an entry path in an archive or
    /// a file name in a folder. For display and debugging only. Shared,
    /// not copied, between pages that show the same entry.
    pub name: Arc<str>,
    /// The size the book declares for the page bytes, if known.
    pub size: Option<u64>,
}

/// The direction pages turn, when the book states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Left to right.
    LeftToRight,
    /// Right to left, the usual order for manga.
    RightToLeft,
}

/// A book whose pages can be listed and read.
///
/// Implementations are cheap to share between threads: page reads take
/// `&self`, so a prefetch thread and the UI thread can use one source.
pub trait PageSource: Send + Sync {
    /// The pages in reading order. Never empty: opening a book without
    /// pages fails with [`ReaderError::NoPages`].
    fn pages(&self) -> &[Page];

    /// Reads the encoded bytes of page `index`, within the size limits the
    /// source was opened with.
    ///
    /// # Errors
    ///
    /// [`ReaderError::PageOutOfRange`] for a bad index; I/O, size and
    /// archive errors otherwise.
    fn read_page(&self, index: usize) -> Result<Vec<u8>, ReaderError>;

    /// Reads page `index` for display within `target`. A source that draws
    /// its pages (a PDF page that is not one scanned image) renders it at
    /// that size, so a zoomed page can be drawn sharper; every other
    /// source returns the stored bytes, as [`PageSource::read_page`] does.
    ///
    /// # Errors
    ///
    /// As [`PageSource::read_page`].
    fn read_page_at(&self, index: usize, target: TargetSize) -> Result<Vec<u8>, ReaderError> {
        let _ = target;
        self.read_page(index)
    }

    /// Whether page `index` was drawn from vector content when it was
    /// last read, so that [`PageSource::read_page_at`] gives it sharper
    /// at a larger size. Answers from what is known without reading:
    /// false until the page has been read, and always for sources that
    /// return stored images.
    fn renders_page(&self, index: usize) -> bool {
        let _ = index;
        false
    }

    /// Tells the source which pages the reader still wants. A source that
    /// renders pages drops work it has not started for the others once
    /// asked for them before this call; they fail with
    /// [`ReaderError::Cancelled`]. Nothing for other sources.
    fn want(&self, pages: Range<usize>) {
        let _ = pages;
    }

    /// The page direction the book declares, if any.
    fn direction(&self) -> Option<Direction> {
        None
    }

    /// Files that looked like pages but were left out, such as symbolic
    /// links or names that are not UTF-8 in a folder. Zero for archives,
    /// which refuse such entries instead.
    fn skipped(&self) -> usize {
        0
    }

    /// The number of pages.
    fn len(&self) -> usize {
        self.pages().len()
    }

    /// Whether the book has no pages; always false for an opened source.
    fn is_empty(&self) -> bool {
        self.pages().is_empty()
    }
}

/// File extensions that hold page images, in lowercase.
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "avif"];

/// Whether `name` looks like a page image, by extension.
pub(crate) fn is_image_name(name: &str) -> bool {
    extension(name).is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.as_str()))
}

/// The lowercase extension of the last path component, if any.
pub(crate) fn extension(name: &str) -> Option<String> {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (stem, ext) = file.rsplit_once('.')?;
    (!stem.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// Whether `name` is a hidden or metadata file that is never a page,
/// such as `.DS_Store` or anything under `__MACOSX/`.
pub(crate) fn is_hidden(name: &str) -> bool {
    // `.` and empty components, as in `./001.jpg`, are not hidden.
    name.split(['/', '\\'])
        .any(|part| (part.starts_with('.') && part != ".") || part == "__MACOSX")
}

/// Checks a page index against the page count.
pub(crate) fn check_index(index: usize, count: usize) -> Result<(), ReaderError> {
    if index < count {
        Ok(())
    } else {
        Err(ReaderError::PageOutOfRange { index, count })
    }
}
