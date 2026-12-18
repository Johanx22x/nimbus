// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Page providers for CBZ, EPUB and folders: decoding and prefetch. No UI.
//!
//! A book is opened as a [`PageSource`], which lists its pages in reading
//! order and reads the bytes of one page. [`decode`] turns those bytes into
//! RGBA, and a [`PageLoader`] adds a byte-bounded cache and background
//! prefetch around the page on screen.
//!
//! Every file is untrusted: archives and folders are checked against
//! [`BookLimits`] and images against [`ImageLimits`], and every failure is a
//! typed [`ReaderError`].
//!
//! ```no_run
//! use std::sync::Arc;
//! use reader::{BookLimits, LoaderConfig, PageLoader};
//!
//! let book = reader::open("volume.cbz".as_ref(), BookLimits::default())?;
//! let loader = PageLoader::new(Arc::from(book), LoaderConfig::default())?;
//! loader.focus(0);
//! let page = loader.get(0)?;
//! println!("{}x{}", page.width, page.height);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod archive;
mod cache;
mod decode;
mod epub;
mod error;
mod folder;
mod limits;
mod loader;
mod natural;
mod source;

use std::fs::File;
use std::io::Read;
use std::path::Path;

pub use archive::{ArchiveSource, ReadSeek};
pub use cache::PageCache;
pub use decode::{DecodedPage, TargetSize, decode};
pub use epub::EpubSource;
pub use error::{DecodeError, ReaderError};
pub use folder::FolderSource;
pub use limits::{BookLimits, ImageLimits};
pub use loader::{LoaderConfig, PageLoader, ReadyCallback};
pub use natural::natural_cmp;
pub use source::{Direction, Page, PageSource};

/// Opens a folder, CBZ/ZIP or EPUB, choosing by what `path` is.
///
/// A folder is read as a folder of images. A file is read as an EPUB when
/// it starts with the EPUB `mimetype` entry or ends in `.epub`, and as a
/// ZIP of images otherwise.
///
/// # Errors
///
/// [`ReaderError::MalformedArchive`] for a file that is not a ZIP archive,
/// and any error of the source it opens as.
pub fn open(path: &Path, limits: BookLimits) -> Result<Box<dyn PageSource>, ReaderError> {
    if path.is_dir() {
        return Ok(Box::new(FolderSource::open(path, limits)?));
    }
    let mut head = Vec::with_capacity(58);
    File::open(path)?.take(58).read_to_end(&mut head)?;
    if !head.starts_with(b"PK\x03\x04") {
        return Err(ReaderError::MalformedArchive("not a ZIP archive".into()));
    }
    // The EPUB container puts an uncompressed `mimetype` entry first, so its
    // content sits at a fixed offset (EPUB OCF 3, section 4.2.3).
    let epub_magic = head.get(30..58) == Some(b"mimetypeapplication/epub+zip".as_slice());
    let epub_extension = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("epub"));
    if epub_magic || epub_extension {
        Ok(Box::new(EpubSource::open(path, limits)?))
    } else {
        Ok(Box::new(ArchiveSource::open(path, limits)?))
    }
}
