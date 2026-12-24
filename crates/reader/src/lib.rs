// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Page providers for CBZ, EPUB, PDF and folders: decoding and prefetch.
//! No UI.
//!
//! A book is opened as a [`PageSource`], which lists its pages in reading
//! order and reads the bytes of one page. [`decode`] turns those bytes into
//! RGBA, and a [`PageLoader`] adds a byte-bounded cache and background
//! prefetch around the page on screen.
//!
//! Every file is untrusted: archives and folders are checked against
//! [`BookLimits`] (PDFs against [`PdfLimits`] within it) and images against
//! [`ImageLimits`], and every failure is a typed [`ReaderError`].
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
mod pdf;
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
pub use limits::{BookLimits, ImageLimits, PdfLimits};
pub use loader::{LoaderConfig, PageLoader, ReadyCallback};
pub use natural::natural_cmp;
pub use pdf::{MAX_RENDERS, MAX_RENDERS_IN_ALL, PdfSource, is_pdf};
pub use source::{Direction, Page, PageSource};

/// Opens a regular file for reading without following a link at the
/// last component and without blocking on a FIFO or a device: paths come
/// from folders and databases the user does not fully control.
///
/// # Errors
///
/// The open fails, or `path` is not a regular file.
pub fn open_file(path: &Path) -> std::io::Result<File> {
    let file = folder::open_page(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Opens a folder, CBZ/ZIP, EPUB or PDF, choosing by what `path` is.
///
/// A folder is read as a folder of images. A file is read as a PDF when
/// its first kilobyte holds the PDF header or it ends in `.pdf`; as an
/// EPUB when it starts with the EPUB `mimetype` entry or ends in `.epub`;
/// and as a ZIP of images otherwise. A link is never followed, and
/// anything that is neither a folder nor a regular file is refused.
///
/// # Errors
///
/// [`ReaderError::MalformedArchive`] for a file that is neither a ZIP
/// archive nor a PDF, and any error of the source it opens as.
pub fn open(path: &Path, limits: BookLimits) -> Result<Box<dyn PageSource>, ReaderError> {
    // `symlink_metadata` does not follow a link, unlike `is_dir`.
    if std::fs::symlink_metadata(path)?.is_dir() {
        return Ok(Box::new(open_folder(path, limits, || {})?));
    }
    let mut head = Vec::with_capacity(1024);
    open_file(path)?.take(1024).read_to_end(&mut head)?;
    let pdf_extension = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    if !head.starts_with(b"PK\x03\x04") && (pdf_extension || is_pdf(&head)) {
        return Ok(Box::new(PdfSource::open(path, limits)?));
    }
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

/// Opens `path` as a folder of images without following a link there.
/// `between` runs after the open and before the listing, for tests.
fn open_folder(
    path: &Path,
    limits: BookLimits,
    between: impl FnOnce(),
) -> Result<FolderSource, ReaderError> {
    FolderSource::open_with(path, limits, false, between)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_folder_swapped_for_a_link_while_opening_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("book");
        let other = dir.path().join("other");
        for d in [&book, &other] {
            std::fs::create_dir(d).unwrap();
            let png = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255]));
            png.save(d.join("1.png")).unwrap();
        }
        assert!(open_folder(&book, BookLimits::default(), || {}).is_ok());
        let swap = || {
            std::fs::rename(&book, dir.path().join("moved")).unwrap();
            std::os::unix::fs::symlink(&other, &book).unwrap();
        };
        assert!(open_folder(&book, BookLimits::default(), swap).is_err());
    }
}
